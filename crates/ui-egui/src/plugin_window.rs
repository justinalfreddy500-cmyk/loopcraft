//! The plugin windows' menu, the one FL Studio opens from the arrow in a window's corner, and the
//! installed plugins' own windows: which are open, what their menu shows and what a pick does. A
//! built-in plugin's window draws the same rows ([`menu_for`], [`rows`]).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use craft::ui::contract::{Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use loopcraft_project::PluginKind;
use serde_json::{Value, json};

use crate::plugin::{self, Place};
use crate::{LoopcraftApp, MenuEntry, PluginTarget, mixer};

#[derive(Default)]
pub(crate) struct Hosted {
    /// The installed plugins whose windows were opened, by their copy's uid.
    open: Vec<u64>,
    detached: HashSet<u64>,
    spare: HashMap<PluginTarget, String>,
    /// Windows titled without their preset's name.
    unnamed: HashSet<u64>,
    preset: HashMap<u64, String>,
    /// The menu asked of a window: its plugin and what its rows do.
    asked: Option<(u64, Vec<Act>)>,
    /// A window put away while LoopCraft asks for a name, to come back after.
    after_prompt: Option<(u64, u32)>,
}

pub(crate) enum Act {
    Exec(&'static str, Value),
    Replace(Value),
    Delete,
    SavePreset,
    LoadPreset(PathBuf),
    BrowsePresets(PathBuf),
    Store,
    Flip,
    ShowPresetName,
    Rename,
    Detach,
    /// Sends mixer track `from` to the sidechain of the plugin's own track, or stops sending it.
    Sidechain { from: usize, on: bool },
}

/// Rows in the making; a row's id is one more than its place among the things rows do.
#[derive(Default)]
struct Rows {
    acts: Vec<Act>,
}

impl Rows {
    fn item(&mut self, label: impl Into<String>, act: Act) -> MenuEntry {
        self.acts.push(act);
        MenuEntry { id: self.acts.len() as u32, label: label.into(), checked: false, enabled: true, sub: Vec::new() }
    }
}

fn greyed(label: &str) -> MenuEntry {
    MenuEntry { id: 0, label: label.into(), checked: false, enabled: false, sub: Vec::new() }
}

fn line() -> MenuEntry {
    MenuEntry::default()
}

fn opens(label: &str, sub: Vec<MenuEntry>) -> MenuEntry {
    let enabled = !sub.is_empty();
    MenuEntry { id: 0, label: label.into(), checked: false, enabled, sub }
}

fn checked(mut entry: MenuEntry, on: bool) -> MenuEntry {
    entry.checked = on;
    entry
}

/// The parameters that name `place` to a command.
fn address(place: Place) -> Value {
    plugin::param_command(place).1
}

fn with(mut params: Value, key: &str, value: Value) -> Value {
    params[key] = value;
    params
}

const COLOURS: [(&str, &str); 8] = [
    ("Red", "#c0504d"),
    ("Orange", "#d9822b"),
    ("Yellow", "#c9b037"),
    ("Green", "#5a9e6f"),
    ("Teal", "#3f9c9c"),
    ("Blue", "#4a7fc1"),
    ("Purple", "#8a6bbe"),
    ("Grey", "#7d8a92"),
];

/// The menu of the window on `target`, and what each row with an id does.
pub(crate) fn menu_for(app: &LoopcraftApp, target: PluginTarget) -> (Vec<MenuEntry>, Vec<Act>) {
    let mut rows = Rows::default();
    let project = app.session.project.clone();
    let Some((place, plug)) = plugin::located(&project, target) else { return (Vec::new(), Vec::new()) };
    let hosted = plug.hosted.as_deref();
    let mut out = Vec::new();

    let insert = match place {
        Place::Effect(insert, _) => Some(insert),
        Place::Channel(_) => None,
    };
    let replace: Vec<MenuEntry> = crate::plugin_menu::entries(insert)
        .into_iter()
        .filter_map(|(category, list)| {
            let list: Vec<MenuEntry> = list
                .into_iter()
                .filter(|e| e.favorite)
                .map(|e| {
                    let mut params = address(place);
                    for key in ["kind", "plugin"] {
                        if let Some(value) = e.params.get(key) {
                            params[key] = value.clone();
                        }
                    }
                    rows.item(e.name, Act::Replace(params))
                })
                .collect();
            (!list.is_empty()).then(|| opens(category, list))
        })
        .collect();
    out.push(opens("Replace", replace));
    out.push(rows.item("Delete…", Act::Delete));

    out.push(line());
    out.push(greyed("Presets"));
    let mut presets = Vec::new();
    let folder = match hosted {
        Some(h) => loopcraft_engine::hosting::preset_folder(&h.name),
        None => {
            let (_, here) = plugin::param_command(place);
            let factory = loopcraft_engine::presets::of(plug.kind).map(|p| p.name.to_string());
            for name in factory.chain(loopcraft_engine::userpresets::of(plug.kind).iter().cloned()) {
                presets.push(rows.item(name.clone(), Act::Exec("preset.apply", with(here.clone(), "name", json!(name)))));
            }
            None
        }
    };
    if let Some(folder) = &folder {
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "lcstate")).collect();
        files.sort();
        for file in files.into_iter().take(200) {
            let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            presets.push(rows.item(name, Act::LoadPreset(file)));
        }
    }
    out.push(opens("Presets", presets));
    out.push(match folder {
        Some(folder) => rows.item("Browse presets", Act::BrowsePresets(folder)),
        None => greyed("Browse presets"),
    });
    out.push(rows.item("Save preset as…", Act::SavePreset));
    let (favorite, mark) = match hosted {
        Some(h) => {
            let found = loopcraft_engine::hosting::installed_plugins();
            let at = found.iter().position(|f| f.format == h.format && f.path == h.path && f.id == h.id);
            (at.and_then(|n| found.get(n)).is_some_and(loopcraft_engine::hosting::is_favorite), at.map(|n| json!({"installed": n})))
        }
        None => (loopcraft_engine::workspace::is_favorite(plug.kind), Some(json!({"kind": plug.kind.id()}))),
    };
    out.push(match mark {
        Some(mark) => checked(rows.item("Add to plugin database (flag as favorite)", Act::Exec("options.plugins", with(mark, "favorite", json!(!favorite)))), favorite),
        None => greyed("Add to plugin database (flag as favorite)"),
    });
    out.push(match hosted {
        Some(h) => checked(rows.item("Display preset name in preset selector", Act::ShowPresetName), !app.hosted_windows.unnamed.contains(&h.uid)),
        None => checked(greyed("Display preset name in preset selector"), true),
    });

    out.push(line());
    out.push(greyed("Spare state"));
    out.push(rows.item("Store in spare state", Act::Store));
    let kept = if hosted.is_some() { app.hosted_windows.spare.contains_key(&target) } else { app.plugin_spare.contains_key(&target) };
    out.push(if kept { rows.item("Flip with spare state", Act::Flip) } else { greyed("Flip with spare state") });

    out.push(line());
    out.push(greyed("Parameters"));
    out.push(greyed("Link all parameters…"));
    let params = match hosted {
        Some(h) => {
            let hosts = app.session.with_renderer(|r| r.hosts());
            let list: Vec<(u32, String)> =
                hosts.params_of(h).unwrap_or_default().iter().filter(|p| p.automatable).map(|p| (p.id, p.name.clone())).collect();
            list.into_iter()
                .take(300)
                .map(|(id, name)| {
                    let goal = plugin::plugin_param_target(&project, place, id);
                    rows.item(name, Act::Exec("automation.add", json!({"target": goal, "place": true})))
                })
                .collect()
        }
        None => Vec::new(),
    };
    out.push(opens("Browse parameters", params));

    out.push(line());
    out.push(greyed("Sidechain"));
    out.push(sidechain(app, &project, place, plug, &mut rows));

    out.push(line());
    out.push(greyed("CPU"));
    out.push(match hosted {
        Some(h) => checked(rows.item("Allow threaded processing", Act::Exec("plugin.threaded", with(address(place), "on", json!(h.serial)))), !h.serial),
        None => checked(greyed("Allow threaded processing"), true),
    });
    out.push(match place {
        Place::Effect(insert, slot) => {
            let on = project.mixer.get(insert).and_then(|m| m.effects.get(slot)).is_some_and(|e| e.smart_disable);
            checked(rows.item("Smart disable", Act::Exec("mixer.effect", json!({"insert": insert, "slot": slot, "smart_disable": !on}))), on)
        }
        Place::Channel(_) => greyed("Smart disable"),
    });

    out.push(line());
    out.push(greyed("Make editor thumbnail"));
    match place {
        Place::Channel(channel) => {
            out.push(rows.item("Rename, color and icon…", Act::Rename));
            let seed = project.channels.get(channel).map_or(0, |c| c.color.iter().map(|b| usize::from(*b)).sum::<usize>());
            let other = COLOURS.get((seed + 3) % COLOURS.len()).map_or("#4a7fc1", |c| c.1);
            out.push(rows.item("Random color", Act::Exec("channel.set", json!({"channel": channel, "color": other}))));
            let colours = COLOURS.iter().map(|(name, hex)| rows.item(*name, Act::Exec("channel.set", json!({"channel": channel, "color": hex})))).collect();
            out.push(opens("Change color…", colours));
        }
        Place::Effect(..) => {
            out.push(greyed("Rename, color and icon…"));
            out.push(greyed("Random color"));
            out.push(greyed("Change color…"));
        }
    }
    out.push(greyed("Change icon…"));
    out.push(line());
    let detached = match hosted {
        Some(h) => app.hosted_windows.detached.contains(&h.uid),
        None => app.plugin_detached.contains(&target),
    };
    out.push(checked(rows.item("Detached", Act::Detach), detached));
    out.push(greyed("Help"));
    (out, rows.acts)
}

/// The effects of LoopCraft's own that listen to the sidechain of their mixer track.
const KEYED: [PluginKind; 3] = [PluginKind::Compressor, PluginKind::Gate, PluginKind::Vocoder];

/// The row that says which mixer tracks key the plugin: every track there is, ticked while it is
/// sent to the sidechain of the plugin's own.
fn sidechain(app: &LoopcraftApp, project: &loopcraft_project::Project, place: Place, plug: &loopcraft_project::Plugin, rows: &mut Rows) -> MenuEntry {
    let Place::Effect(to, _) = place else { return greyed("Sidechain input: only for effects") };
    if to == 0 {
        return greyed("Sidechain input: not on the master");
    }
    let takes = match plug.hosted.as_deref() {
        Some(h) => app.session.with_renderer(|r| r.hosts()).takes_key(h.uid),
        None => KEYED.contains(&plug.kind),
    };
    if !takes {
        return greyed("Sidechain input: this plugin has none");
    }
    let mut from = Vec::new();
    for (i, insert) in project.mixer.iter().enumerate().skip(1).filter(|(i, _)| *i != to) {
        let keys = insert.sends.iter().any(|send| send.to == to && send.sidechain);
        let name = mixer::insert_name(&app.session, i);
        // A track without a name of its own says what plays into it.
        let plays: Vec<&str> = project.channels.iter().filter(|c| c.insert == i).map(|c| c.name.as_str()).take(3).collect();
        let label = match (insert.name.is_empty(), plays.is_empty()) {
            (false, _) => format!("{i}  {name}"),
            (true, true) => name,
            (true, false) => format!("{name} ({})", plays.join(", ")),
        };
        let mut row = checked(rows.item(label, Act::Sidechain { from: i, on: !keys }), keys);
        row.enabled = keys || !loopcraft_engine::reaches(project, to, i);
        from.push(row);
    }
    opens("Sidechain input", from)
}

/// Draws `entries` as rows of a menu of LoopCraft's own; `picked` is the id of the one clicked.
pub(crate) fn rows(ui: &mut egui::Ui, key: &str, entries: &[MenuEntry], picked: &mut Option<u32>) {
    for (n, entry) in entries.iter().enumerate() {
        if entry.label.is_empty() {
            Divider::horizontal().show(ui);
            continue;
        }
        let label = entry.label.clone();
        if entry.sub.is_empty() {
            let row = MenuItem::new(label).check(entry.checked).enabled(entry.enabled && entry.id != 0).automation_key(format!("{key}.{n}"));
            if row.show(ui).ran {
                *picked = Some(entry.id);
            }
        } else {
            let _ = Menu::submenu_row_keyed(ui, label, format!("{key}.{n}"), entry.enabled, None, |ui, _| rows(ui, &format!("{key}.{n}"), &entry.sub, picked));
        }
    }
}

/// The copy loaded for `uid`, by the name the host knows it by.
fn handle_of(app: &LoopcraftApp, uid: u64) -> Option<u64> {
    let hosts = app.session.with_renderer(|r| r.hosts());
    hosts.get(uid).and_then(|shared| shared.try_lock().ok().map(|p| p.handle())).filter(|h| *h != 0)
}

/// Where the installed plugin of copy `uid` is now.
fn target_of(app: &LoopcraftApp, uid: u64) -> Option<PluginTarget> {
    let project = &app.session.project;
    let is = |p: &loopcraft_project::Plugin| p.hosted.as_deref().is_some_and(|h| h.uid == uid);
    if let Some(channel) = project.channels.iter().find(|c| is(&c.plugin)) {
        return Some(PluginTarget::Channel(channel.id));
    }
    project.mixer.iter().enumerate().find_map(|(i, m)| m.effects.iter().position(|e| is(&e.plugin)).map(|s| PluginTarget::Effect(i, s)))
}

fn uid_of(app: &LoopcraftApp, target: PluginTarget) -> Option<u64> {
    plugin::located(&app.session.project, target).and_then(|(_, p)| p.hosted.as_deref()).map(|h| h.uid)
}

/// Closes the window of the copy `uid`, before another copy takes its place.
fn put_away(app: &mut LoopcraftApp, uid: u64) {
    if let Some(handle) = handle_of(app, uid)
        && let Some(host) = app.plugin_host.as_mut()
    {
        host.close_editor(handle);
    }
    app.hosted_windows.open.retain(|u| *u != uid);
}

/// Swaps the copy for one with `state`, keeping the window's settings.
fn load_state(app: &mut LoopcraftApp, target: PluginTarget, place: Place, state: &str) {
    let Some(was) = uid_of(app, target) else { return };
    put_away(app, was);
    let detached = app.hosted_windows.detached.remove(&was);
    let unnamed = app.hosted_windows.unnamed.remove(&was);
    app.exec("plugin.setState", with(address(place), "state", json!(state)));
    let now = uid_of(app, target);
    if let Some(now) = now {
        if detached {
            app.hosted_windows.detached.insert(now);
        }
        if unnamed {
            app.hosted_windows.unnamed.insert(now);
        }
    }
    app.open_plugin(target);
}

fn current_state(app: &mut LoopcraftApp, place: Place) -> Option<String> {
    app.exec("plugin.state", address(place)).and_then(|answer| answer["state"].as_str().map(str::to_string))
}

pub(crate) fn run(app: &mut LoopcraftApp, target: PluginTarget, act: Act) {
    let project = app.session.project.clone();
    let Some((place, plug)) = plugin::located(&project, target) else { return };
    let uid = plug.hosted.as_deref().map(|h| h.uid);
    match act {
        Act::Exec(command, params) => {
            app.exec(command, params);
        }
        Act::Replace(params) => {
            if let Some(uid) = uid {
                put_away(app, uid);
            }
            app.plugin_windows.retain(|open| *open != target);
            app.exec("plugin.replace", params);
            plugin::follow_windows(app);
            app.open_plugin(target);
        }
        Act::Delete => {
            if let Some(uid) = uid {
                put_away(app, uid);
            }
            match place {
                Place::Channel(channel) => app.exec("channel.remove", json!({"channel": channel})),
                Place::Effect(insert, slot) => app.exec("mixer.removeEffect", json!({"insert": insert, "slot": slot})),
            };
        }
        Act::SavePreset => {
            let command = if uid.is_some() { "plugin.savePreset" } else { "preset.save" };
            hide_for_prompt(app, uid);
            app.ask("Save preset", "", command, address(place));
        }
        Act::Rename => {
            let Place::Channel(channel) = place else { return };
            let name = project.channels.get(channel).map(|c| c.name.clone()).unwrap_or_default();
            hide_for_prompt(app, uid);
            app.ask("Rename", &name, "channel.set", json!({"channel": channel}));
        }
        Act::LoadPreset(file) => match std::fs::read_to_string(&file) {
            Ok(state) => {
                load_state(app, target, place, state.trim());
                if let Some(uid) = uid_of(app, target) {
                    let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    app.hosted_windows.preset.insert(uid, name);
                }
            }
            Err(e) => app.status = e.to_string(),
        },
        Act::BrowsePresets(folder) => {
            if let Err(e) = std::fs::create_dir_all(&folder) {
                app.status = e.to_string();
                return;
            }
            #[cfg(windows)]
            if let Err(e) = std::process::Command::new("explorer").arg(&folder).spawn() {
                app.status = e.to_string();
            }
        }
        Act::Store => {
            if uid.is_some() {
                if let Some(state) = current_state(app, place) {
                    app.hosted_windows.spare.insert(target, state);
                }
            } else {
                app.plugin_spare.insert(target, plug.params.clone());
            }
        }
        Act::Flip => {
            if uid.is_some() {
                let Some(other) = app.hosted_windows.spare.get(&target).cloned() else { return };
                if let Some(now) = current_state(app, place) {
                    app.hosted_windows.spare.insert(target, now);
                    load_state(app, target, place, &other);
                }
            } else if let Some(spare) = app.plugin_spare.insert(target, plug.params.clone()) {
                let (command, here) = plugin::param_command(place);
                let kind: PluginKind = plug.kind;
                for (desc, value) in kind.params().iter().zip(spare) {
                    let mut params = here.clone();
                    params["param"] = json!(desc.id);
                    params["value"] = json!(value);
                    params["drag"] = json!("spare");
                    app.exec(command, params);
                }
            }
        }
        Act::ShowPresetName => {
            if let Some(uid) = uid
                && !app.hosted_windows.unnamed.remove(&uid)
            {
                app.hosted_windows.unnamed.insert(uid);
            }
        }
        Act::Sidechain { from, on } => {
            let Place::Effect(to, _) = place else { return };
            if !on {
                app.exec("mixer.send", json!({"insert": from, "to": to, "level": 0}));
                return;
            }
            app.exec("mixer.sidechain", json!({"insert": from, "to": to, "on": true}));
            // One of our own is told to listen to it too; an installed one is told in its own window.
            if let Some(at) = plug.kind.params().iter().position(|desc| desc.id == "detector")
                && plug.get(at) < 0.5
            {
                let (command, here) = plugin::param_command(place);
                app.exec(command, with(with(here, "param", json!("detector")), "value", json!(1.0)));
            }
        }
        Act::Detach => match uid {
            Some(uid) => {
                if !app.hosted_windows.detached.remove(&uid) {
                    app.hosted_windows.detached.insert(uid);
                }
            }
            None => {
                if app.plugin_detached.contains(&target) {
                    app.plugin_detached.retain(|open| *open != target);
                } else {
                    app.plugin_detached.push(target);
                }
            }
        },
    }
}

/// A plugin's window stays over LoopCraft, so it would cover the question: put it away meanwhile.
fn hide_for_prompt(app: &mut LoopcraftApp, uid: Option<u64>) {
    let Some(uid) = uid else { return };
    put_away(app, uid);
    app.hosted_windows.after_prompt = Some((uid, 0));
}

/// The title of an installed plugin's window: its name, where it is, and the preset loaded.
fn title(app: &LoopcraftApp, target: PluginTarget) -> Option<String> {
    let (place, plug) = plugin::located(&app.session.project, target)?;
    let hosted = plug.hosted.as_deref()?;
    let at = match place {
        Place::Channel(i) => app.session.project.channels.get(i)?.name.clone(),
        Place::Effect(i, _) => mixer::insert_name(&app.session, i),
    };
    let mut title = format!("{} ({at})", hosted.name);
    if !app.hosted_windows.unnamed.contains(&hosted.uid)
        && let Some(preset) = app.hosted_windows.preset.get(&hosted.uid)
    {
        title = format!("{title} - {preset}");
    }
    Some(title)
}

/// Opens the window asked for, keeps the open ones titled and attached or not, and answers their
/// arrows and menus. Every frame.
pub(crate) fn show(app: &mut LoopcraftApp, ctx: &egui::Context) {
    if app.plugin_host.is_none() {
        return;
    }
    // The question was asked a few frames ago and is gone: the window comes back.
    if let Some((uid, frames)) = app.hosted_windows.after_prompt {
        if frames > 3 && app.pending.prompt.is_none() {
            app.hosted_windows.after_prompt = None;
            app.editor_wanted = Some(uid);
        } else {
            app.hosted_windows.after_prompt = Some((uid, frames.saturating_add(1)));
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
    if let Some(uid) = app.editor_wanted {
        open_wanted(app, ctx, uid);
    }

    let picks = app.plugin_host.as_mut().map(|host| host.take_editor_picks()).unwrap_or_default();
    for (handle, id) in picks {
        let Some(uid) = app.hosted_windows.open.iter().copied().find(|uid| handle_of(app, *uid) == Some(handle)) else { continue };
        let Some(target) = target_of(app, uid) else { continue };
        if id == 0 {
            let (entries, acts) = menu_for(app, target);
            app.hosted_windows.asked = Some((uid, acts));
            if let Some(host) = app.plugin_host.as_mut() {
                host.show_editor_menu(handle, entries);
            }
        } else if let Some((asked, mut acts)) = app.hosted_windows.asked.take()
            && asked == uid
            && (id as usize) <= acts.len()
        {
            let act = acts.swap_remove(id as usize - 1);
            run(app, target, act);
            ctx.request_repaint();
        }
    }

    for uid in app.hosted_windows.open.clone() {
        let Some(target) = target_of(app, uid) else {
            app.hosted_windows.open.retain(|u| *u != uid);
            continue;
        };
        let detached = app.hosted_windows.detached.contains(&uid);
        if let (Some(handle), Some(name)) = (handle_of(app, uid), title(app, target))
            && let Some(host) = app.plugin_host.as_mut()
        {
            host.set_editor_window(handle, &name, detached);
        }
    }
}

fn open_wanted(app: &mut LoopcraftApp, ctx: &egui::Context, uid: u64) {
    let Some(target) = target_of(app, uid) else {
        app.editor_wanted = None;
        return;
    };
    let failed = app.session.with_renderer(|r| r.hosts()).failure(uid).is_some();
    let Some(handle) = handle_of(app, uid) else {
        if failed {
            // The desk's window says why.
            app.editor_wanted = None;
            app.show_plugin_panel(target);
        } else {
            ctx.request_repaint();
        }
        return;
    };
    app.editor_wanted = None;
    let Some(name) = title(app, target) else { return };
    let Some(host) = app.plugin_host.as_mut() else { return };
    // The plugin's own name is what its place on screen is remembered by.
    match host.open_editor(handle, &name) {
        Ok(()) => {
            if !app.hosted_windows.open.contains(&uid) {
                app.hosted_windows.open.push(uid);
            }
            ctx.request_repaint();
        }
        Err(why) => {
            app.status = why;
            app.show_plugin_panel(target);
        }
    }
}