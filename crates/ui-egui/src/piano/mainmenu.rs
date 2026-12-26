//! The two keys at the top left of the piano roll, where FL Studio has them: the piano roll menu
//! (Edit, Tools, Stamp, View, Snap, Select, Zoom) and the tools (wrench) menu, in FL's order.

use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _,Show as _, ShowContainer as _, Trigger};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::Ui;
use loopcraft_engine::pianoroll::{CHORDS, SCALES, STAMP_RUN};
use loopcraft_engine::views::Snap;
use serde_json::{Value, json};

use super::{Lane, NOTE_NAMES, Pick, indexes_of, run, title, zoom};
use crate::{LoopcraftApp, glyphs::Icon, widgets};

/// What one pass of either menu picked.
pub(super) enum Chosen {
    Roll(Pick),
    Clipboard(&'static str),
    Stamp(String),
    Snap(Option<Snap>),
    Zoom(bool),
    Keys(f32),
    Ghosts,
    Shading,
    SelectMuted,
    /// One note at random, or (`true`) more notes added at random to the selection.
    SelectRandom(bool),
    /// Every other note, in time order.
    SelectOdd,
    /// The time selection around the selected notes.
    TimeAround,
    /// The time selection one length back or forward.
    TimeStep(i64),
    Channel(usize),
    ImportMidi,
    GhostLock,
    Root(u8),
    Scale(String),
    SnapScale,
    ScaleLock,
    DetectKey,
    Range(super::ViewPick),
}

/// A row with the shortcut FL Studio prints beside it.
fn row(ui: &mut Ui, key: &str, label: &str, keys: &str, chosen: &mut Option<Chosen>, pick: Chosen) {
    let mut item = MenuItem::new(label.to_owned()).automation_key(format!("piano.main.{key}"));
    if !keys.is_empty() {
        item = item.shortcut(keys.to_owned());
    }
    if item.show(ui).ran {
        *chosen = Some(pick);
    }
}

fn sub(ui: &mut Ui, key: &str, label: &'static str, mut add: impl FnMut(&mut Ui)) {
    Menu::submenu_row_keyed(ui, label, format!("piano.main.{key}"), true, None, |ui, _| add(ui));
}

/// The tools of the wrench menu, in FL Studio's order.
fn tools_rows(ui: &mut Ui, grid: u32, scale: Option<(u8, &str)>, chosen: &mut Option<Chosen>) {
    let on_grid = json!({"grid": grid});
    let cmd = |id: &'static str, params: Value| Chosen::Roll(Pick::Run(id, params));
    let dialog = |id: &'static str| Chosen::Roll(Pick::Dialog(id));
    row(ui, "riff", "Riff machine…", "Alt+E", chosen, Chosen::Roll(Pick::Open("tools.riffMachine")));
    row(ui, "progression", "Generate chord progression…", "Alt+P", chosen, Chosen::Roll(Pick::Open("tools.chordProgression")));
    Divider::horizontal().show(ui);
    row(ui, "legato", "Quick legato", "Ctrl+L", chosen, cmd("note.legato", json!({})));
    row(ui, "staccato", "Articulate (staccato)…", "", chosen, dialog("staccato"));
    Divider::horizontal().show(ui);
    row(ui, "quantize", "Quick quantize", "Ctrl+Q", chosen, cmd("note.quantize", on_grid.clone()));
    row(ui, "quantizeDialog", "Quantize…", "Alt+Q", chosen, dialog("quantize"));
    Divider::horizontal().show(ui);
    row(ui, "chop", "Quick chop", "Ctrl+U", chosen, cmd("note.chop", on_grid));
    row(ui, "chopDialog", "Chop…", "Alt+U", chosen, dialog("chop"));
    Divider::horizontal().show(ui);
    row(ui, "glue", "Glue", "Ctrl+G", chosen, cmd("note.glue", json!({})));
    Divider::horizontal().show(ui);
    row(ui, "arpeggiate", "Arpeggiate…", "Alt+A", chosen, dialog("arpeggiate"));
    row(ui, "strum", "Strum…", "", chosen, dialog("strum"));
    row(ui, "flam", "Flam…", "Alt+F", chosen, dialog("flam"));
    row(ui, "claw", "Claw machine…", "Alt+W", chosen, dialog("claw"));
    if let Some((root, kind)) = scale {
        row(ui, "limit", "Limit to scale", "", chosen, cmd("note.limit", json!({"key": root, "scale": kind})));
    }
    sub(ui, "flip", "Flip", |ui| {
        row(ui, "flipTime", "In time", "", chosen, cmd("note.flip", json!({"axis": "time"})));
        row(ui, "flipPitch", "In pitch", "", chosen, cmd("note.flip", json!({"axis": "pitch"})));
    });
    row(ui, "randomize", "Randomize…", "Alt+R", chosen, dialog("randomize"));
    Divider::horizontal().show(ui);
    row(ui, "scaleLevels", "Scale levels…", "Alt+X", chosen, dialog("scaleLevels"));
    row(ui, "lfo", "LFO…", "Alt+O", chosen, dialog("lfo"));
    Divider::horizontal().show(ui);
    row(ui, "humanize", "Humanize…", "Ctrl+Alt+H", chosen, dialog("humanize"));
}

/// The rows of the piano roll menu, in FL Studio's order.
fn main_rows(app: &LoopcraftApp, ui: &mut Ui, grid: u32, chosen: &mut Option<Chosen>) {
    let set = &app.session.view.piano;
    let scale = set.highlighted().map(|(kind, _)| (set.root, kind));
    let cmd = |id: &'static str, params: Value| Chosen::Roll(Pick::Run(id, params));
    let time = |id: &'static str, params: Value| Chosen::Roll(Pick::Time(id, params));
    sub(ui, "file", "File", |ui| {
        row(ui, "importMidi", "Import MIDI file…", "", chosen, Chosen::ImportMidi);
        row(ui, "exportMidi", "Export as MIDI file…", "", chosen, Chosen::Roll(Pick::ExportMidi));
    });
    sub(ui, "edit", "Edit", |ui| {
        row(ui, "cut", "Cut", "Ctrl+X", chosen, Chosen::Clipboard("edit.cut"));
        row(ui, "copy", "Copy", "Ctrl+C", chosen, Chosen::Clipboard("edit.copy"));
        row(ui, "paste", "Paste", "Ctrl+V", chosen, Chosen::Clipboard("edit.paste"));
        row(ui, "duplicate", "Duplicate", "Ctrl+B", chosen, Chosen::Roll(Pick::Duplicate));
        row(ui, "delete", "Delete", "Del", chosen, Chosen::Roll(Pick::Erase));
        Divider::horizontal().show(ui);
        row(ui, "shiftLeft", "Shift left", "Shift+Left", chosen, cmd("note.edit", json!({"dstart": -i64::from(grid)})));
        row(ui, "shiftRight", "Shift right", "Shift+Right", chosen, cmd("note.edit", json!({"dstart": i64::from(grid)})));
        row(ui, "rotateLeft", "Rotate left", "Ctrl+Shift+Left", chosen, Chosen::Roll(Pick::Rotate(-i64::from(grid))));
        row(ui, "rotateRight", "Rotate right", "Ctrl+Shift+Right", chosen, Chosen::Roll(Pick::Rotate(i64::from(grid))));
        row(ui, "up", "Transpose up", "Shift+Up", chosen, cmd("note.transpose", json!({"semitones": 1})));
        row(ui, "down", "Transpose down", "Shift+Down", chosen, cmd("note.transpose", json!({"semitones": -1})));
        row(ui, "octaveUp", "Transpose one octave up", "Ctrl+Up", chosen, cmd("note.transpose", json!({"semitones": 12})));
        row(ui, "octaveDown", "Transpose one octave down", "Ctrl+Down", chosen, cmd("note.transpose", json!({"semitones": -12})));
        Divider::horizontal().show(ui);
        row(ui, "color", "Change color", "Alt+C", chosen, Chosen::Roll(Pick::ChangeColor));
        row(ui, "mute", "Mute", "Alt+M", chosen, cmd("note.mute", json!({"muted": true})));
        row(ui, "unmute", "Unmute", "Shift+Alt+M", chosen, cmd("note.mute", json!({"muted": false})));
        if set.range.is_some() {
            Divider::horizontal().show(ui);
            row(ui, "insertSpace", "Insert space", "", chosen, time("pianoRoll.insertSpace", json!({})));
            row(ui, "sliceSpace", "Slice and insert space", "", chosen, time("pianoRoll.insertSpace", json!({"slice": true})));
            row(ui, "deleteSpace", "Delete space", "", chosen, time("pianoRoll.deleteSpace", json!({})));
        }
    });
    sub(ui, "tools", "Tools", |ui| tools_rows(ui, grid, scale, chosen));
    sub(ui, "stamp", "Stamp", |ui| {
        let stamps = [""].into_iter().chain(CHORDS.iter().map(|c| c.0)).chain([STAMP_RUN]);
        for (n, kind) in stamps.enumerate() {
            let label = match kind {
                "" => "(none)".to_owned(),
                STAMP_RUN => "Scale run".to_owned(),
                chord => title(chord),
            };
            let item = MenuItem::new(label).radio_mark(set.stamp == kind).automation_key(format!("piano.main.stamp{n}"));
            if item.show(ui).ran {
                *chosen = Some(Chosen::Stamp(kind.to_owned()));
            }
        }
    });
    sub(ui, "view", "View", |ui| {
        if MenuItem::new("Ghost channels").check(set.ghosts).automation_key("piano.main.ghosts").show(ui).ran {
            *chosen = Some(Chosen::Ghosts);
        }
        if MenuItem::new("Velocity shading").check(set.velocity_shade).automation_key("piano.main.shading").show(ui).ran {
            *chosen = Some(Chosen::Shading);
        }
        if MenuItem::new("Ghost lock").check(set.ghost_lock).automation_key("piano.main.ghostLock").show(ui).ran {
            *chosen = Some(Chosen::GhostLock);
        }
        Divider::horizontal().show(ui);
        sub(ui, "scaleRoot", "Scale root", |ui| {
            for (n, name) in NOTE_NAMES.iter().enumerate() {
                if MenuItem::new(*name).radio_mark(usize::from(set.root) == n).automation_key(format!("piano.main.root{n}")).show(ui).ran {
                    *chosen = Some(Chosen::Root(n as u8));
                }
            }
        });
        sub(ui, "scale", "Scale highlighting", |ui| {
            let kinds = std::iter::once("").chain(SCALES.iter().map(|s| s.0));
            for (n, kind) in kinds.enumerate() {
                let label = if kind.is_empty() { "Off".to_owned() } else { title(kind) };
                if MenuItem::new(label).radio_mark(set.scale == kind).automation_key(format!("piano.main.scale{n}")).show(ui).ran {
                    *chosen = Some(Chosen::Scale(kind.to_owned()));
                }
            }
        });
        if MenuItem::new("Snap to scale").check(set.snap_to_scale).automation_key("piano.main.snapScale").show(ui).ran {
            *chosen = Some(Chosen::SnapScale);
        }
        if MenuItem::new("Scale lock").check(set.scale_lock).automation_key("piano.main.scaleLock").show(ui).ran {
            *chosen = Some(Chosen::ScaleLock);
        }
        row(ui, "detectKey", "Detect key", "", chosen, Chosen::DetectKey);
        Divider::horizontal().show(ui);
        if let Some(pick) = super::keyboard_range_menu(ui, set.keyboard_range) {
            *chosen = Some(Chosen::Range(pick));
        }
        if set.range.is_some() {
            row(ui, "clearRange", "Clear the time selection", "", chosen, Chosen::Range(super::ViewPick::ClearRange));
        }
        row(ui, "taller", "Taller keys", "", chosen, Chosen::Keys(super::KEY_ZOOM));
        row(ui, "shorter", "Shorter keys", "", chosen, Chosen::Keys(1.0 / super::KEY_ZOOM));
    });
    sub(ui, "snap", "Snap", |ui| {
        let mut snap_row = |ui: &mut Ui, n: usize, label: &str, value: Option<Snap>| {
            let item = MenuItem::new(label.to_owned()).radio_mark(set.snap == value).automation_key(format!("piano.main.snap{n}"));
            if item.show(ui).ran {
                *chosen = Some(Chosen::Snap(value));
            }
        };
        snap_row(ui, 0, "Main", None);
        for (n, snap) in widgets::SNAPS.iter().enumerate() {
            snap_row(ui, n + 1, snap.label(), Some(*snap));
        }
    });
    sub(ui, "select", "Select", |ui| {
        row(ui, "deselect", "Deselect", "Ctrl+D", chosen, Chosen::Roll(Pick::Deselect));
        row(ui, "selectAll", "Select all", "Ctrl+A", chosen, Chosen::Roll(Pick::SelectAll));
        row(ui, "selectColor", "Select by color", "Shift+C", chosen, Chosen::Roll(Pick::SelectColor));
        row(ui, "selectMuted", "Select muted", "", chosen, Chosen::SelectMuted);
        row(ui, "selectStacked", "Select overlapping notes", "", chosen, Chosen::Roll(Pick::Stacked));
        row(ui, "invert", "Invert selection", "Shift+I", chosen, Chosen::Roll(Pick::Invert));
        Divider::horizontal().show(ui);
        row(ui, "oneRandom", "Select one at random", "", chosen, Chosen::SelectRandom(false));
        row(ui, "moreRandom", "Select more at random", "", chosen, Chosen::SelectRandom(true));
        row(ui, "odd", "Select odd notes", "", chosen, Chosen::SelectOdd);
        Divider::horizontal().show(ui);
        row(ui, "timeAround", "Select time around selection", "", chosen, Chosen::TimeAround);
        if set.range.is_some() {
            row(ui, "timePrevious", "Select previous time", "", chosen, Chosen::TimeStep(-1));
            row(ui, "timeNext", "Select next time", "", chosen, Chosen::TimeStep(1));
        }
    });
    sub(ui, "zoom", "Zoom", |ui| {
        row(ui, "zoomSelection", "Zoom on selection", "Shift+5", chosen, Chosen::Zoom(false));
        row(ui, "zoomAll", "Zoom out to pattern", "Shift+4", chosen, Chosen::Zoom(true));
    });
    Divider::horizontal().show(ui);
    sub(ui, "channel", "Target channel", |ui| {
        for (n, channel) in app.session.project.channels.iter().enumerate() {
            let item = MenuItem::new(channel.name.clone()).radio_mark(app.session.channel == n).automation_key(format!("piano.main.channel{n}"));
            if item.show(ui).ran {
                *chosen = Some(Chosen::Channel(n));
            }
        }
    });
    sub(ui, "control", "Target control", |ui| {
        for (n, lane) in Lane::ALL.into_iter().enumerate() {
            let item = MenuItem::new(lane.names().0).radio_mark(app.piano.lane == lane).automation_key(format!("piano.main.lane{n}"));
            if item.show(ui).ran {
                *chosen = Some(Chosen::Roll(Pick::Lane(lane)));
            }
        }
    });
}

/// Start, end and key of each note of the channel being edited, in their stored order.
fn channel_notes(app: &LoopcraftApp) -> Vec<(u32, u32, u8)> {
    let session = &app.session;
    session.project.channels.get(session.channel)
        .and_then(|ch| session.project.patterns.get(session.pattern)?.notes.get(&ch.id))
        .map(|notes| notes.iter().map(|n| (n.start, n.start.saturating_add(n.len), n.key)).collect())
        .unwrap_or_default()
}

pub(super) fn apply(app: &mut LoopcraftApp, chosen: Chosen) {
    match chosen {
        Chosen::Roll(pick) => run(app, pick),
        Chosen::Clipboard(command) => {
            let mut params = json!({});
            if command != "edit.paste"
                && let Some(indexes) = app.note_targets()
            {
                params["indexes"] = json!(indexes);
            }
            if let Some(result) = app.exec(command, params) {
                match command {
                    "edit.paste" => app.piano.select(indexes_of(&result), &app.session.project),
                    "edit.cut" => app.piano.selected.clear(),
                    _ => {}
                }
            }
        }
        Chosen::Stamp(kind) => app.session.view.piano.stamp = kind,
        Chosen::Snap(snap) => drop(app.exec("piano.snap", json!({"snap": snap}))),
        Chosen::Zoom(whole) => zoom(app, whole),
        Chosen::Keys(by) => {
            let piano = &mut app.session.view.piano;
            let (low, high) = (*loopcraft_engine::pianoroll::KEY_HEIGHTS.start(), *loopcraft_engine::pianoroll::KEY_HEIGHTS.end());
            piano.keyboard_range = None;
            piano.key_height = (piano.key_height.clamp(low, high) * by).clamp(low, high);
        }
        Chosen::Channel(n) => drop(app.exec("channel.select", json!({"channel": n}))),
        // The File menu's own import, which asks for the file.
        Chosen::ImportMidi => app.invoke("file.importMidi"),
        Chosen::Ghosts =>app.session.view.piano.ghosts ^= true,
        Chosen::Shading => app.session.view.piano.velocity_shade ^= true,
        Chosen::GhostLock => app.session.view.piano.ghost_lock ^= true,
        Chosen::Root(root) => app.session.view.piano.root = root,
        Chosen::Scale(kind) => {
            let piano = &mut app.session.view.piano;
            piano.scale_lock &= !kind.is_empty();
            piano.scale = kind;
        }
        Chosen::SnapScale => app.session.view.piano.snap_to_scale ^= true,
        Chosen::ScaleLock => {
            let lock = !app.session.view.piano.scale_lock;
            app.exec("piano.scale", json!({"lock": lock}));
        }
        Chosen::DetectKey => {
            let mut params = json!({});
            if let Some(notes) = app.note_targets() {
                params["indexes"] = json!(notes);
            }
            if let Some(result) = app.exec("piano.detectKey", params) {
                app.status = if result["detected"] == true {
                    let root = NOTE_NAMES[usize::from(app.session.view.piano.root)];
                    format!("Suggested key: {root} {}", title(&app.session.view.piano.scale))
                } else if result["reason"] == "notenough" {
                    "Select MIDI notes with at least four distinct pitch classes to estimate the key.".into()
                } else {
                    "The MIDI notes fit several keys. Choose a root and scale manually.".into()
                };
            }
        }
        Chosen::Range(super::ViewPick::Keyboard(range)) => {
            app.session.view.piano.keyboard_range = range;
            if let Some((low, high)) = range
                && !(low..=high).contains(&app.piano.cursor.1)
            {
                app.piano.cursor.1 = app.piano.cursor.1.clamp(low, high);
                app.piano.anchor = None;
            }
        }
        Chosen::Range(super::ViewPick::ClearRange) => app.session.view.piano.range = None,
        Chosen::SelectRandom(more) => {
            let notes = channel_notes(app);
            let mut free: Vec<usize> = (0..notes.len()).filter(|i| !more || !app.piano.selected.contains(i)).collect();
            // A small shuffle seeded by the clock: no random crate needed for a picking tool.
            let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
            let mut next = move |bound: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % bound.max(1) as u64) as usize
            };
            let take = if more { free.len().div_ceil(4) } else { 1 };
            if !more {
                app.piano.selected.clear();
            }
            for _ in 0..take {
                if free.is_empty() {
                    break;
                }
                let at = next(free.len());
                app.piano.selected.push(free.swap_remove(at));
            }
        }
        Chosen::SelectOdd => {
            let notes = channel_notes(app);
            let mut order: Vec<usize> = (0..notes.len()).collect();
            order.sort_by_key(|&i| (notes[i].0, notes[i].2));
            app.piano.selected = order.into_iter().step_by(2).collect();
        }
        Chosen::TimeAround => {
            let notes = channel_notes(app);
            let chosen = app.piano.selected.iter().filter_map(|&i| notes.get(i));
            let from = chosen.clone().map(|n| n.0).min();
            let to = chosen.map(|n| n.1).max();
            match from.zip(to) {
                Some(range) => app.session.view.piano.range = Some(range),
                None => app.status = "Select some notes first".into(),
            }
        }
        Chosen::TimeStep(by) => {
            if let Some((from, to)) = app.session.view.piano.range {
                let len = to.saturating_sub(from);
                let start = if by < 0 { from.saturating_sub(len) } else { from.saturating_add(len) };
                app.session.view.piano.range = Some((start, start.saturating_add(len)));
            }
        }
        Chosen::SelectMuted => {
            let session = &app.session;
            let muted = session.project.channels.get(session.channel)
                .and_then(|ch| session.project.patterns.get(session.pattern)?.notes.get(&ch.id))
                .map(|notes| notes.iter().enumerate().filter(|(_, n)| n.muted).map(|(i, _)| i).collect());
            app.piano.selected = muted.unwrap_or_default();
        }
    }
}

/// The two keys; what their menus picked, for [`apply`].
pub(super) fn show(app: &mut LoopcraftApp, ui: &mut Ui, grid: u32) -> Option<Chosen> {
    let mut chosen = None;
    let opener = IconButton::new(Icon::Right.id())
        .label("Piano roll options")
        .tooltip("Piano roll options")
        .automation_key("piano.main")
        .show(ui);
    Menu::new("Piano roll options").rows_key(Some("piano.main".into())).opened_by(&opener, Trigger::Click).show(ui, |ui, _| {
        main_rows(app, ui, grid, &mut chosen);
    });
    let opener = IconButton::new(Icon::Settings.id())
        .label("Tools")
        .tooltip("Tools: they act on the selection, else every note")
        .automation_key("piano.wrench")
        .show(ui);
    Menu::new("Tools").rows_key(Some("piano.wrench".into())).opened_by(&opener, Trigger::Click).show(ui, |ui, _| {
        let set = &app.session.view.piano;
        let scale = set.highlighted().map(|(kind, _)| (set.root, kind));
        tools_rows(ui, grid, scale, &mut chosen);
    });
    chosen
}
