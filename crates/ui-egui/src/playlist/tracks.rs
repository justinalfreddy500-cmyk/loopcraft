//! Track header data for the playlist's track stack (the tracks and the header rows of their
//! groups), and the commands its events run.

use craft::behavior::EditEvents;
use craft::time::TimeRange;
use craft::timeline::ui::stack::{LOCK, MUTE, TrackEvent};
use craft::timeline::ui::{GroupAction, TrackGroup};
use craft::timeline::{ActionId, ActionKind, TrackAction, TrackId, TrackInfo, TrackKind};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::text::TextField;
use egui::Ui;
use loopcraft_project::{Project, TRACK_HEIGHTS};
use serde_json::{Value, json};

use super::strip::title;
use super::{GroupMenu, TrackMenu};
use crate::{LoopcraftApp, gesture, grid, widgets};

/// The first stack key of the groups' header rows: group `id`'s header row is `GROUP_KEYS + id`, a
/// key no track (keyed by its index) uses.
const GROUP_KEYS: u64 = 1 << 32;

/// The stack key of group `id`'s header row.
fn header_key(id: u32) -> TrackId {
    TrackId(GROUP_KEYS + u64::from(id))
}

/// The group whose header row is stack row `key`, when `key` is one of `groups`' header rows.
pub(super) fn group_at(groups: &[TrackGroup<'_>], key: TrackId) -> Option<u32> {
    TrackGroup::find(groups, key).and_then(|group| u32::try_from(group.key().0.saturating_sub(GROUP_KEYS)).ok())
}

/// What a header shows of a track.
struct Row {
    color: [u8; 3],
    muted: bool,
    locked: bool,
    height: f32,
}

/// What the header row of a group of tracks shows: its fold arrow, name and mute light in the
/// header column, and over the lanes, while it is folded, where its tracks' clips lie.
struct GroupRow {
    id: u32,
    name: String,
    color: [u8; 3],
    folded: bool,
    muted: bool,
    tracks: Vec<TrackId>,
    overview: Vec<TimeRange>,
}

/// Owns the track names and actions that each `craft::timeline::TrackInfo` borrows, and the
/// groups' header rows.
pub(super) struct TrackRows {
    names: Vec<String>,
    routing: Vec<Option<String>>,
    actions: Vec<Vec<TrackAction<'static>>>,
    rows: Vec<Row>,
    groups: Vec<GroupRow>,
}

impl TrackRows {
    /// One `TrackInfo` per track, in the project's track order: the order the stack's cell cursor walks.
    pub(super) fn infos(&self) -> Vec<TrackInfo<'_>> {
        self.rows
            .iter()
            .zip(&self.names)
            .zip(&self.actions)
            .enumerate()
            .map(|(i, ((row, name), actions))| TrackInfo {
                id: TrackId(i as u64),
                kind: TrackKind::Other,
                name,
                height: Some(row.height),
                depth: 0,
                label: None,
                // The padlock shows only while the track is locked, and a click on it unlocks.
                locked: row.locked.then_some(true),
                targeted: None,
                sync_lock: None,
                enabled: None,
                muted: Some(row.muted),
                // Solo is in the track menu, so the header has no Solo column.
                solo: None,
                source_patch: None,
                actions,
                detail: self.routing[i].as_deref(),
                custom: Some(row.color),
            })
            .collect()
    }

    /// The header row of each group, above its first track (keyed `playlist.group<id>` by the row
    /// closure; its parts `.fold`, `.name` and `.mute`). The stack lays out no track of a folded
    /// group, and its cell cursor and drops step over them and over the header rows.
    pub(super) fn groups(&self) -> Vec<TrackGroup<'_>> {
        self.groups
            .iter()
            .map(|group| {
                TrackGroup::new(header_key(group.id), &group.name, &group.tracks)
                    .custom(group.color)
                    .folded(group.folded)
                    .muted(group.muted)
                    .overview(&group.overview)
            })
            .collect()
    }
}

/// Whether track `track` is in sight: not in a folded group.
pub(super) fn in_sight(project: &Project, track: usize) -> bool {
    !project.group_of(track).is_some_and(|group| group.folded)
}

/// The name a track's header shows: its own, or `Track <n>`.
fn shown_name(project: &Project, track: usize) -> String {
    match project.tracks.get(track) {
        Some(row) if !row.name.is_empty() => row.name.clone(),
        _ => format!("Track {}", track + 1),
    }
}

/// The rows of the project's tracks; `armed` is the track armed for recording, `monitored` the
/// mixer tracks a live input is heard through, `takes` the tracks with several takes and `open`
/// the one that shows them.
pub(super) fn rows(project: &Project, armed: Option<usize>, monitored: &[usize], takes: &[usize], open: Option<usize>) -> TrackRows {
    let names = project.tracks.iter().enumerate().map(|(i, track)| {
        // An unnamed track linked to a mixer track goes by that track's name, as in "Insert 1".
        let linked = track.insert.filter(|at| *at != 0 && track.name.is_empty()).and_then(|at| project.mixer.get(at));
        let name = linked.map(|m| m.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| shown_name(project, i));
        // As in FL Studio, the header shows the name alone; the insert's number is in the line under it.
        name
    }).collect();
    let routing = project.tracks.iter().map(|track| track.insert.and_then(|insert| {
        project.mixer.get(insert).map(|target| {
            if insert == 0 { "→ Master".into() }
            else if target.name.is_empty() { format!("→ Mixer {insert}") }
            else { format!("→ {insert} {}", target.name) }
        })
    })).collect();
    let actions = (0..project.tracks.len())
        .map(|i| {
            let insert = project.tracks[i].insert.filter(|at| *at != 0);
            let mut actions = vec![
                TrackAction::new(
                    ActionId::new("more"),
                    "more",
                    "Track menu: rename, colour, mute, mute clips, solo, lock, freeze, height, mixer track, insert, delete, move, group",
                ),
                TrackAction::new(
                    ActionId::new("arm"),
                    if armed == Some(i) { "circle_filled" } else { "circle" },
                    "Arm this track for recording: audio takes land on it, named after it. One track at a time",
                )
                .on(armed == Some(i))
                .kind(ActionKind::Record),
                TrackAction::new(
                    ActionId::new("routing"),
                    "loopcraft-mixer",
                    "Mixer routing: choose this track's audio output or add a normal send",
                ).on(project.tracks[i].insert.is_some()),
            ];
            // An audio track, as FL Studio's: its input, and where it is recorded from and when it is heard, sit on the header.
            if insert.is_some() || armed == Some(i) {
                actions.push(TrackAction::new(
                    ActionId::new("input"),
                    "loopcraft-audio-input",
                    "Audio input source: the microphone or line input recorded onto this track",
                ));
            }
            if let Some(insert) = insert {
                actions.push(TrackAction::new(
                    ActionId::new("monitor"),
                    "loopcraft-monitor",
                    "Record and monitor: select what is included when recording audio, and when this track's input is heard. The same menu as in the mixer. Lit while the input is heard",
                ).on(monitored.contains(&insert)));
            }
            if takes.contains(&i) {
                actions.push(TrackAction::new(
                    ActionId::new("takes"),
                    if open == Some(i) { "loopcraft-up" } else { "loopcraft-down" },
                    "Takes: show every take of this track under it, and drag across the part you want from each",
                ).on(open == Some(i)));
            }
            actions
        })
        .collect();
    let rows = project.tracks.iter().map(|track| Row { color: track.color, muted: track.muted, locked: track.locked, height: track.height }).collect();
    let groups = project
        .track_groups
        .iter()
        .filter_map(|group| {
            let tracks: Vec<TrackId> = project.tracks.iter().enumerate().filter(|(_, track)| track.group == group.id).map(|(i, _)| TrackId(i as u64)).collect();
            if tracks.is_empty() {
                return None;
            }
            // Where the group's clips lie, which its header row shows while the group is folded.
            let overview = if group.folded {
                let on = |track: usize| project.tracks.get(track).is_some_and(|t| t.group == group.id);
                project
                    .clips
                    .iter()
                    .filter(|clip| on(clip.track) && !clip.hidden())
                    .map(|clip| TimeRange::from_bounds(grid::at(clip.start), grid::at(clip.end())))
                    .collect()
            } else {
                Vec::new()
            };
            Some(GroupRow { id: group.id, name: group.name.clone(), color: group.color, folded: group.folded, muted: group.muted, tracks, overview })
        })
        .collect();
    TrackRows { names, routing, actions, rows, groups }
}

/// Runs what group `id`'s header row reported: its fold arrow folds or unfolds the group, and its
/// name opens its menu (rename, colour, ungroup), hung from the name. Its mute light is the
/// stack's `MUTE` toggle ([`toggled`]).
pub(super) fn group_event(app: &mut LoopcraftApp, project: &Project, id: u32, action: GroupAction) {
    let Some(group) = project.track_groups.iter().find(|group| group.id == id) else { return };
    match action {
        GroupAction::Fold => drop(app.exec("playlist.trackGroup", json!({"group": group.id, "folded": !group.folded}))),
        GroupAction::Menu(at) => app.playlist.group_menu = Some(GroupMenu { group: group.id, at }),
        _ => {}
    }
}

/// The menu of a group's header row (`playlist.group<id>.menu.<item>`): rename, its colour,
/// ungroup. The caller keys the menu `playlist.group<id>.menu`.
pub(super) fn group_menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, id: u32) {
    let Some(group) = project.track_groups.iter().find(|group| group.id == id) else { return };
    let menu = format!("playlist.group{id}.menu");
    let rename = MenuItem::new("Rename…").automation_key(format!("{menu}.rename")).show(ui).ran;
    let mut action: Option<(&'static str, Value)> = None;
    if let Some(color) = widgets::color_menu(ui, &menu, group.color) {
        action = Some(("playlist.trackGroup", json!({"group": id, "color": color})));
    }
    Divider::horizontal().show(ui);
    if MenuItem::new("Ungroup").automation_key(format!("{menu}.ungroup")).show(ui).ran {
        action = Some(("playlist.ungroupTracks", json!({"group": id})));
    }
    if rename {
        app.ask("Rename group", &group.name, "playlist.trackGroup", json!({"group": id}));
    }
    if let Some((command, params)) = action {
        app.exec(command, params);
    }
}

/// Runs the command of a track header event.
pub(super) fn events(app: &mut LoopcraftApp, project: &Project, event: &TrackEvent, track: usize) {
    if event.name_activated {
        app.ask("Rename track", &shown_name(project, track), "playlist.track", json!({"track": track}));
    }
    height_turn(app, &event.height_steps, track);
    match &event.action {
        Some((id, rect, _)) if id.0 == "more" => app.playlist.track_menu = Some(TrackMenu { track, at: *rect, colour: false, routing: false, input: false, record: false }),
        Some((id, rect, _)) if id.0 == "input" => app.playlist.track_menu = Some(TrackMenu { track, at: *rect, colour: false, routing: false, input: true, record: false }),
        Some((id, rect, _)) if id.0 == "monitor" => app.playlist.track_menu = Some(TrackMenu { track, at: *rect, colour: false, routing: false, input: false, record: true }),
        Some((id, rect, _)) if id.0 == "routing" => {
            app.playlist.routing_search.clear();
            app.playlist.track_menu = Some(TrackMenu { track, at: *rect, colour: false, routing: true, input: false, record: false });
        }
        Some((id, _, false)) if id.0 == "takes" => {
            app.exec("playlist.showTakes", json!({"track": track}));
        }
        Some((id, _, false)) if id.0 == "arm" => {
            app.exec("playlist.armTrack", json!({"track": track}));
        }
        _ => {}
    }
    if let Some(rect) = event.label_menu {
        app.playlist.track_menu = Some(TrackMenu { track, at: rect, colour: true, routing: false, input: false, record: false });
    }
}

/// One turn of Alt+wheel over a row, for the row or, with Shift, for every track: the turn's whole notches so
/// far, which the engine counts from the heights the turn found under the turn's merge key, so a turn is one
/// undo step and a cancelled turn (its notches back to none) goes back to where it began.
fn height_turn(app: &mut LoopcraftApp, turn: &EditEvents<(f32, bool)>, track: usize) {
    for ((notches, every), drag) in gesture::steps(turn, "trackHeight") {
        // (A fraction of a notch, as a smooth wheel sends, turns nothing.)
        let mut params = json!({"notches": notches.trunc()});
        if !every {
            params["track"] = json!(track);
        }
        if let Some(key) = drag {
            // Every track goes to the pointed track's height as the turn found it, plus the notches.
            if app.playlist.turn.as_ref().is_none_or(|(held, _)| *held != key) {
                let found = app.session.project.tracks.get(track).map_or(0.0, |row| row.height);
                app.playlist.turn = Some((key.clone(), found));
            }
            if every && let Some((_, found)) = &app.playlist.turn {
                params["height"] = json!(found);
            }
            params["drag"] = json!(key);
        }
        app.exec("playlist.trackHeight", params);
    }
}

/// Direct output and parallel sends are separate actions. Meter only the
/// chosen source/destination route, since the destination may receive others.
pub(super) fn routing_menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, track: usize) {
    let Some(row) = project.tracks.get(track) else { return };
    TextField::search("Find mixer track", Bind::bound(&mut app.playlist.routing_search))
        .placeholder("Number or name").automation_key("playlist.routing.search").show(ui);
    let query = app.playlist.routing_search.trim().to_lowercase();
    let name = |insert| format!("{insert} · {}", crate::mixer::insert_name(&app.session, insert));
    let matches = |insert| query.is_empty() || name(insert).to_lowercase().contains(&query);
    let mut action = None;
    let output = row.insert.map_or_else(|| "Per audio channel".into(), name);
    Menu::submenu_row_keyed(ui, format!("Output · {output}"), "playlist.routing.chooseOutput", true, None, |ui, _| {
        if MenuItem::new("Use each audio channel's own route").radio_mark(row.insert.is_none())
            .automation_key("playlist.routing.output.none").show(ui).ran {
            action = Some(("playlist.track", json!({"track":track,"insert":null})));
        }
        for insert in (0..project.mixer.len()).filter(|&insert| matches(insert)) {
            if MenuItem::new(name(insert)).radio_mark(row.insert == Some(insert))
                .automation_key(format!("playlist.routing.output.{insert}")).show(ui).ran {
                action = Some(("playlist.track", json!({"track":track,"insert":insert})));
            }
        }
    });
    if let Some(source) = row.insert {
        let clips_elsewhere = project.clips.iter().filter(|clip| clip.track == track).filter(|clip| {
            matches!(clip.source, loopcraft_project::ClipSource::Audio { channel } if
                project.channels.iter().any(|item| item.id == channel && item.insert != source))
        }).count();
        if clips_elsewhere > 0 {
            let _ = MenuItem::heading(format!("Existing audio clips using a different insert: {clips_elsewhere}")).show(ui);
        }
        if MenuItem::new("Apply linked output to existing audio clips").automation_key("playlist.routing.applyExisting").show(ui).ran {
            action = Some(("playlist.routeExistingAudio", json!({"track":track})));
        }
        if MenuItem::new(format!("Open {} in Mixer", name(source))).automation_key("playlist.routing.openMixer").show(ui).ran {
            action = Some(("mixer.select", json!({"insert":source})));
        }
        if let Some(bus) = project.mixer.get(source).filter(|_| source != 0) {
            Divider::horizontal().show(ui);
            let _ = MenuItem::heading(format!("Sends from {}", name(source))).show(ui);
            for send in bus.sends.iter().filter(|send| send.level > 0.0) {
                let peak = app.heard.route_peak(source, send.to);
                let state = if peak >= 1e-4 { format!("Signal {:+.1} dBFS", 20.0 * peak.log10()) }
                    else if !project.insert_audible(source) { "Source muted".into() }
                    else { "No signal".into() };
                let mode = if send.sidechain { "Sidechain" } else { "Audio" };
                let gain = 20.0 * send.level.log10();
                let label = format!("{} · {mode} {gain:+.1} dB · Connected · {state}", name(send.to));
                let _ = MenuItem::heading(label).automation_key(format!("playlist.routing.signal.{}", send.to)).show(ui);
                let (meter_area, _) = ui.allocate_exact_size(egui::vec2(192.0, 8.0), egui::Sense::hover());
                let dbfs = if peak > 0.0 { 20.0 * peak.log10() } else { -60.0 };
                craft::audio::ui::meter::LevelMeter::new("Send signal", dbfs)
                    .axis(craft::behavior::Axis::X).range(-60.0..=0.0)
                    .automation_key(format!("playlist.routing.meter.{}", send.to)).show_at(ui, meter_area);
                if MenuItem::new(format!("Disconnect {}", name(send.to))).automation_key(format!("playlist.routing.disconnect.{}", send.to)).show(ui).ran {
                    action = Some(("mixer.send", json!({"insert":source,"to":send.to,"level":0})));
                }
            }
            Menu::submenu_row_keyed(ui, "Add normal send at −12 dB", "playlist.routing.addSend", true, None, |ui, _| {
                for to in (1..project.mixer.len()).filter(|&to| to != source && matches(to) && !bus.sends.iter().any(|send| send.to == to && send.level > 0.0)) {
                    if MenuItem::new(name(to)).automation_key(format!("playlist.routing.send.{to}")).show(ui).ran {
                        action = Some(("mixer.send", json!({"insert":source,"to":to,"level":0.25118864})));
                    }
                }
            });
        }
    } else {
        let _ = MenuItem::heading("Select a mixer insert to add parallel sends").show(ui);
    }
    if let Some((command, params)) = action {
        if let Some(result) = app.exec(command, params) {
            match command {
                "mixer.select" => app.show_window(crate::Panel::Mixer),
                "playlist.routeExistingAudio" => {
                    app.status = format!("Audio sources routed: {}. Shared sources kept: {}.", result["changed"], result["shared"]);
                }
                _ => {}
            }
        }
    }
}

/// Runs the mute and lock switch edits that the stack reports as `CollectionEvent::Toggle`: a track's, or the
/// mute of a group's header row (one of `groups`), which mutes or unmutes the group. A sweep across several
/// rows is one undo step.
pub(super) fn toggled(
    app: &mut LoopcraftApp,
    project: &Project,
    groups: &[TrackGroup<'_>],
    edit: &craft::behavior::EditEvent<craft::ui::contract::ToggleEdit<craft::timeline::TrackId>>,
) {
    let mut events = EditEvents::new();
    events.push(edit.clone());
    for (switch, drag) in gesture::steps(&events, "trackSwitch") {
        let field = match &switch.column {
            column if *column == MUTE => "muted",
            column if *column == LOCK => "locked",
            _ => continue,
        };
        let track = switch.key.0 as usize;
        let (command, mut params) = match group_at(groups, switch.key) {
            Some(group) => ("playlist.trackGroup", json!({"group": group, field: switch.on})),
            None if track < project.tracks.len() => ("playlist.track", json!({"track": track, field: switch.on})),
            None => continue,
        };
        if let Some(key) = drag {
            params["drag"] = json!(key);
        }
        app.exec(command, params);
    }
}

/// The record and monitor menu of an audio track's header speaker (`playlist.track<i>.recordMenu`): the
/// mixer track's own.
pub(super) fn record_menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, track: usize) {
    let Some(insert) = project.tracks.get(track).and_then(|row| row.insert).filter(|insert| *insert != 0) else { return };
    let armed = app.session.view.arrange.armed;
    if let Some((command, params)) = crate::settings::record_menu(ui, &format!("playlist.track{track}.recordMenu"), project, armed, insert) {
        app.exec(command, params);
    }
}

/// The input list of an audio track's header button (`playlist.track<i>.inputMenu`).
pub(super) fn input_source_menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, track: usize) {
    let Some(row) = project.tracks.get(track) else { return };
    let choices = crate::settings::input_choices(app);
    let armed = app.session.view.arrange.armed == Some(track);
    let chosen = crate::settings::track_input(project, app.session.view.arrange.armed, track);
    let key = format!("playlist.track{track}.inputMenu");
    let none = MenuItem::new("(none)").radio_mark(chosen.is_none()).automation_key(format!("{key}.none")).show(ui).ran;
    Divider::horizontal().show(ui);
    let picked = crate::settings::input_rows(ui, &key, &choices, chosen);
    if none {
        app.exec("playlist.trackInput", json!({"track": track, "none": true}));
        if armed {
            app.exec("playlist.armTrack", json!({"track": track, "on": false}));
        }
    }
    if let Some(input) = picked
        && app.exec("playlist.trackInput", json!({"track": track, "channel": input.channel, "stereo": input.stereo})).is_some()
        && !armed
        && !row.locked
    {
        app.exec("playlist.armTrack", json!({"track": track}));
    }
}

/// The track's context menu (`playlist.track<i>.menu.<item>`), from a click on its menu key or a secondary
/// click on its header. Opened from the colour strip it holds only the colour rows. The menu is keyed
/// `playlist.track<i>.menu` by the caller that shows it, so a row's own key is its item name.
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, track: usize) {
    let Some(row) = project.tracks.get(track) else { return };
    let colour_only = app.playlist.track_menu.as_ref().is_some_and(|open| open.colour);
    let menu = format!("playlist.track{track}.menu");
    let on = |key: &str, value: Value| json!({"track": track, key: value});
    let mut rename = false;
    let mut action: Option<(&'static str, Value)> = None;
    if !colour_only {
        rename = MenuItem::new("Rename…").automation_key(format!("{menu}.rename")).show(ui).ran;
    }
    if let Some(color) = widgets::color_menu(ui, &menu, row.color) {
        action = Some(("playlist.track", on("color", json!(color))));
    }
    if MenuItem::new("Random color").automation_key(format!("{menu}.randomColor")).show(ui).ran {
        action = Some(("playlist.track", on("color", json!(widgets::random_color(row.color)))));
    }
    if !colour_only {
        let armed = app.session.view.arrange.armed == Some(track);
        let inputs = crate::settings::input_choices(app);
        // An instrument track's insert has a channel that is not one of the audio clips' samplers.
        let audio_channel = |id: u32| project.clips.iter().any(|c| matches!(c.source, loopcraft_project::ClipSource::Audio { channel } if channel == id));
        let instrument = row.insert.filter(|at| *at != 0).and_then(|at| project.channels.iter().position(|ch| ch.insert == at && !audio_channel(ch.id)));
        // FL Studio's "Track mode": Unassigned, Audio track (pick its insert) or Instrument track (pick its instrument).
        Menu::submenu_row_keyed(ui, "Track mode", format!("{menu}.mode"), !row.locked, None, |ui, _| {
            let none = MenuItem::new("Unassigned").radio_mark(row.insert.is_none());
            if none.automation_key(format!("{menu}.mode.unassigned")).show(ui).ran {
                action = Some(("playlist.track", on("insert", Value::Null)));
            }
            Menu::submenu_row_keyed(ui, "Audio track", format!("{menu}.mode.audio"), true, None, |ui, _| {
                for at in 1..project.mixer.len() {
                    let label = format!("{at}. {}", crate::mixer::insert_name(&app.session, at));
                    let item = MenuItem::new(label).radio_mark(instrument.is_none() && row.insert == Some(at));
                    if item.automation_key(format!("{menu}.mode.audio.{at}")).show(ui).ran {
                        action = Some(("playlist.track", on("insert", json!(at))));
                    }
                }
            });
            Menu::submenu_row_keyed(ui, "Instrument track", format!("{menu}.mode.instrument"), true, None, |ui, _| {
                Menu::submenu_row_keyed(ui, "Use existing channel", format!("{menu}.mode.existing"), !project.channels.is_empty(), None, |ui, _| {
                    for (i, channel) in project.channels.iter().enumerate().filter(|(_, ch)| !audio_channel(ch.id)) {
                        let item = MenuItem::new(craft::keymap::mnemonic::literal(&channel.name)).radio_mark(instrument == Some(i));
                        if item.automation_key(format!("{menu}.mode.existing.{i}")).show(ui).ran {
                            action = Some(("playlist.instrumentTrack", json!({"track": track, "channel": i})));
                        }
                    }
                });
                Divider::horizontal().show(ui);
                for kind in loopcraft_engine::workspace::visible_kinds().into_iter().filter(|kind| kind.is_generator()) {
                    let item = MenuItem::new(craft::keymap::mnemonic::literal(&crate::workspace::kind_label(kind)));
                    if item.automation_key(format!("{menu}.mode.instrument.{}", kind.id())).show(ui).ran {
                        action = Some(("playlist.instrumentTrack", json!({"track": track, "kind": kind.id()})));
                    }
                }
            });
            if row.insert.is_some() && instrument.is_none() {
                Divider::horizontal().show(ui);
                let _ = MenuItem::heading("Audio track options").show(ui);
                Menu::submenu_row_keyed(ui, "Select audio input", format!("{menu}.mode.input"), true, None, |ui, _| {
                    let chosen = crate::settings::track_input(project, app.session.view.arrange.armed, track);
                    if let Some(input) = crate::settings::input_rows(ui, &format!("{menu}.mode.input"), &inputs, chosen) {
                        action = Some(("playlist.trackInput", json!({"track": track, "channel": input.channel, "stereo": input.stereo})));
                    }
                });
                let arm = MenuItem::new("Arm recording").radio_mark(armed);
                if arm.automation_key(format!("{menu}.mode.arm")).show(ui).ran && !armed {
                    action = Some(("playlist.armTrack", json!({"track": track})));
                }
                let disarm = MenuItem::new("Disarm recording").enabled(armed);
                if disarm.automation_key(format!("{menu}.mode.disarm")).show(ui).ran {
                    action = Some(("playlist.armTrack", json!({"track": track})));
                }
            }
        });
        // The Mute tool leaves frozen originals alone. Collect the indices only when a command runs.
        let clips = || project.clips.iter().enumerate().filter(|(_, c)| c.track == track && !c.hidden()).map(|(i, _)| i);
        let has_clips = clips().next().is_some();
        // A frozen track plays one audio clip in place of its clips, which wait behind it.
        let frozen = project.clips.iter().any(|c| c.track == track && c.audio.frozen != 0);
        let freeze = if frozen {
            ("unfreeze", "Unfreeze", "playlist.unfreezeTrack", json!({"track": track}))
        } else {
            ("freeze", "Freeze to audio", "playlist.freezeTrack", json!({"track": track, "background": true}))
        };
        // FL Studio's "Consolidate track": the track's sounding clips become one audio clip.
        let span = clips().filter_map(|i| project.clips.get(i)).map(|c| (c.start, c.end())).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
        let (from, to) = span.unwrap_or_default();
        let above_free = track > 0 && project.group_of(track - 1).is_none();
        let groups = [
            vec![
                ("mute", if row.muted { "Unmute" } else { "Mute" }, true, "playlist.track", on("muted", json!(!row.muted))),
                ("muteClips", "Mute all clips", has_clips, "playlist.muteClips", json!({"muted":true, "alone":true})),
                ("unmuteClips", "Unmute all clips", has_clips, "playlist.muteClips", json!({"muted":false, "alone":true})),
                ("solo", "Solo", true, "playlist.soloTrack", json!({"track": track})),
                ("lock", if row.locked { "Unlock from content" } else { "Lock to content" }, true, "playlist.track", on("locked", json!(!row.locked))),
                (freeze.0, freeze.1, true, freeze.2, freeze.3),
                ("consolidate", "Consolidate track", has_clips && !frozen, "playlist.consolidate", json!({"track": track, "start": from, "end": to, "background": true})),
            ],
            vec![
                ("insert", "Insert track above", true, "playlist.insertTrack", json!({"track": track})),
                ("delete", "Delete track", project.tracks.len() > 1, "playlist.deleteTrack", json!({"track": track})),
                ("moveUp", "Move up", track > 0, "playlist.moveTrack", on("to", json!(track.saturating_sub(1)))),
                ("moveDown", "Move down", track + 1 < project.tracks.len(), "playlist.moveTrack", on("to", json!(track + 1))),
            ],
            // A track not in a group starts one with the track below; one in a group takes the track
            // below into it from the group's last track, or leaves the group with all the others.
            match project.group_of(track) {
                None => vec![
                    ("groupAbove", "Group with above track", above_free, "playlist.groupTracks", json!({"from": track.saturating_sub(1), "to": track})),
                    ("group", "Group with the track below", track + 1 < project.tracks.len(), "playlist.groupTracks", json!({"from": track, "to": track + 1})),
                    ("ungroup", "Ungroup", false, "playlist.ungroupTracks", Value::Null),
                ],
                Some(group) => {
                    let ends = project.tracks.get(track + 1).is_some_and(|below| below.group != group.id);
                    vec![
                        (
                            "groupBelow",
                            "Take the track below into the group",
                            ends,
                            "playlist.groupTracks",
                            json!({"from": track + 1, "to": track + 1, "group": group.id}),
                        ),
                        ("ungroup", "Ungroup", true, "playlist.ungroupTracks", json!({"group": group.id})),
                    ]
                }
            },
        ];
        for group in groups {
            Divider::horizontal().show(ui);
            for (item, label, enabled, command, mut params) in group {
                if MenuItem::new(label).enabled(enabled).automation_key(format!("{menu}.{item}")).show(ui).ran {
                    if command == "playlist.muteClips" {
                        params["clips"] = json!(clips().collect::<Vec<_>>());
                    }
                    action = Some((command, params));
                }
            }
        }
        Divider::horizontal().show(ui);
        // The heights by name; Alt+wheel over the track gives any other.
        Menu::submenu_row_keyed(ui, "Height", format!("{menu}.height"), true, None, |ui, _| {
            for (name, points) in TRACK_HEIGHTS {
                let item = MenuItem::new(title(name)).radio_mark(row.height == points).automation_key(format!("{menu}.{name}"));
                if item.show(ui).ran {
                    action = Some(("playlist.trackHeight", json!({"track": track, "height": points})));
                }
            }
        });
    }
    if rename {
        app.ask("Rename track", &shown_name(project, track), "playlist.track", json!({"track": track}));
    }
    // A choice closes the menu, as in FL Studio: left open, it would take the next Space.
    if rename || action.is_some() {
        app.playlist.track_menu = None;
    }
    if let Some((command, params)) = action {
        app.exec(command, params);
    }
}
