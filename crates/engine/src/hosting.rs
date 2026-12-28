//! Installed plugins in a project: adding one as a channel's instrument or as a mixer effect,
//! naming the plugins the host found, and keeping each loaded copy's state with the project when
//! it is saved. Loading them, and showing their own editors, is the host's
//! ([`loopcraft_audio::hosted`], the desktop app).

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use loopcraft_project::{Channel, EffectSlot, Format, Hosted, MAX_EFFECTS, Plugin, Project};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{Command, cmd, index, insert_mut, missing};
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[
    cmd(
        "plugin.addInstalled",
        "Add installed plugin",
        "",
        "",
        "plugin ({format, path, id} of one `plugin.installed` lists, or its place there), insert? (an effect goes on this mixer track; the selected one when omitted)",
        add_installed,
    ),
    cmd(
        "plugin.addFolder",
        "Add plugin folder",
        "",
        "",
        "path (a folder to look through for installed plugins; they are looked for again once it is added)",
        add_folder,
    ),
    cmd("plugin.state", "Installed plugin's state", "", "", "channel? — or — insert?, slot (an effect)", state),
    cmd("plugin.setState", "Set installed plugin's state", "", "", "channel? — or — insert?, slot; state (as plugin.state answers)", set_state),
    cmd("plugin.replace", "Replace plugin", "", "", "channel? — or — insert?, slot; kind (a built-in one) or plugin (as plugin.addInstalled takes)", replace),
    cmd(
        "plugin.threaded",
        "Allow threaded processing of installed plugin",
        "",
        "",
        "channel? — or — insert?, slot; on (false: it is played on the audio thread alone, for a plugin that crackles when several processor cores share the work)",
        threaded,
    ),
    cmd("plugin.savePreset", "Save installed plugin's preset", "", "", "channel? — or — insert?, slot; name", save_preset),
    cmd("plugin.installed", "Installed plugins", "", "", "", installed),
    cmd("plugin.rescan", "Look for installed plugins", "", "", "", rescan),
    cmd(
        "plugin.folders",
        "Plugin folders",
        "",
        "",
        "add? (a folder to look through for installed plugins, besides the standard ones), remove? (one of them)",
        folders,
    ),
];

/// An installed plugin as the host found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub format: Format,
    pub path: String,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    /// An instrument (it plays notes); else an effect.
    pub instrument: bool,
    /// What the plugin says it is ("Fx|Reverb", a CLAP's features); empty when it says nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

impl Found {
    /// What the preferences name it by: its format, file and id.
    pub fn key(&self) -> String {
        format!("{}:{}:{}", self.format.label().to_lowercase(), self.path, self.id)
    }
}

/// How the last look for installed plugins went: under way, and the files it left out, and why.
#[derive(Clone, Debug, Default)]
struct Scan {
    busy: bool,
    looked: bool,
    skipped: Vec<String>,
}

static SCAN: Mutex<Scan> = Mutex::new(Scan { busy: false, looked: false, skipped: Vec::new() });

/// What looks for installed plugins, given the folders of one's own: the host's, which answers
/// later with [`finish_scan`].
type Scanner = Box<dyn Fn(Vec<String>) + Send + Sync>;
static SCANNER: OnceLock<Scanner> = OnceLock::new();

/// Sets what looks for installed plugins, once for the process.
pub fn set_scanner(scanner: Scanner) {
    let _ = SCANNER.set(scanner);
}

/// Looks for installed plugins in the standard folders and `folders`, if this build can.
pub fn start_scan(folders: Vec<String>) -> bool {
    let Some(scanner) = SCANNER.get() else { return false };
    SCAN.lock().unwrap_or_else(PoisonError::into_inner).busy = true;
    scanner(folders);
    true
}

/// The host's answer to a look: what it found, and what it left out and why.
pub fn finish_scan(found: Vec<Found>, skipped: Vec<String>) {
    set_installed(found);
    *SCAN.lock().unwrap_or_else(PoisonError::into_inner) = Scan { busy: false, looked: true, skipped };
}

/// How the last look for installed plugins went, for the interface.
#[derive(Clone, Debug, Default)]
pub struct ScanStatus {
    pub busy: bool,
    pub looked: bool,
    pub skipped: Vec<String>,
}

pub fn scan_status() -> ScanStatus {
    let scan = SCAN.lock().unwrap_or_else(PoisonError::into_inner).clone();
    ScanStatus { busy: scan.busy, looked: scan.looked, skipped: scan.skipped }
}

pub(crate) fn scan_state() -> Value {
    let scan = SCAN.lock().unwrap_or_else(PoisonError::into_inner).clone();
    json!({"busy": scan.busy, "looked": scan.looked, "skipped": scan.skipped, "found": installed_plugins().len()})
}

/// Whether the user marked `found` a favourite.
pub fn is_favorite(found: &Found) -> bool {
    crate::prefs::with(|p| p.workspace.favorite_installed.contains(&found.key()))
}
/// The installed plugins the picker offers: all but the hidden ones, the favourites first, each
/// with its place in [`installed_plugins`] (what `plugin.addInstalled` takes).
pub fn offered() -> Vec<(usize, Found)> {
    let (favorite, hidden) = crate::prefs::with(|p| (p.workspace.favorite_installed.clone(), p.workspace.hidden_installed.clone()));
    let mut list: Vec<(usize, Found)> = installed_plugins().into_iter().enumerate().filter(|(_, f)| !hidden.contains(&f.key())).collect();
    preferred(&mut list);
    list.sort_by_key(|(_, f)| !favorite.contains(&f.key()));
    list
}

/// Keeps one of the versions of a plugin installed in several formats: VST3, else CLAP, else VST2.
/// The plugin manager still lists them all.
fn preferred(list: &mut Vec<(usize, Found)>) {
    let rank = |format: Format| match format {
        Format::Vst3 => 2,
        Format::Clap => 1,
        Format::Vst2 => 0,
    };
    let name = |f: &Found| crate::categories::plain(&f.name);
    let mut best = std::collections::HashMap::new();
    for (_, f) in list.iter() {
        let kept = best.entry(name(f)).or_insert(0);
        *kept = rank(f.format).max(*kept);
    }
    list.retain(|(_, f)| best.get(&name(f)) == Some(&rank(f.format)));
}

/// Every installed plugin as the plugin manager lists it.
pub(crate) fn described() -> Value {
    let (favorite, hidden) = crate::prefs::with(|p| (p.workspace.favorite_installed.clone(), p.workspace.hidden_installed.clone()));
    let describe = |f: Found| {
        let key = f.key();
        json!({"name": f.name, "vendor": f.vendor, "format": f.format, "path": f.path, "id": f.id, "instrument": f.instrument, "key": key, "favorite": favorite.contains(&key), "hidden": hidden.contains(&key)})
    };
    installed_plugins().into_iter().map(describe).collect()
}

/// Marks the installed plugin at place `n` a favourite or hidden, as `p` says.
pub(crate) fn mark(s: &mut Session, n: &Value, p: &Value) -> Result<Value> {
    let list = installed_plugins();
    let at = n.as_u64().map(|n| n as usize).filter(|n| *n < list.len()).ok_or_else(|| missing("installed plugin", n.as_u64().unwrap_or(0) as usize))?;
    let key = list.get(at).map(Found::key).unwrap_or_default();
    let mut options = s.prefs().workspace;
    for (flag, keys) in [("favorite", &mut options.favorite_installed), ("hidden", &mut options.hidden_installed)] {
        match crate::commands::flag(p, flag)? {
            Some(true) => drop(keys.insert(key.clone())),
            Some(false) => drop(keys.remove(&key)),
            None => {}
        }
    }
    crate::bounce::sub(s, "options.set", &json!({"favorite_installed": options.favorite_installed, "hidden_installed": options.hidden_installed}))?;
    Ok(json!({"installed": at, "key": key, "favorite": options.favorite_installed.contains(&key), "hidden": options.hidden_installed.contains(&key)}))
}

fn rescan(s: &mut Session, _: &Value) -> Result<Value> {
    if !start_scan(s.prefs().workspace.plugin_folders) {
        return Err(Error::BadParam("this build of LoopCraft does not look for installed plugins".into()));
    }
    Ok(scan_state())
}

fn folders(s: &mut Session, p: &Value) -> Result<Value> {
    let mut folders = s.prefs().workspace.plugin_folders;
    if let Some(add) = crate::commands::text(p, "add").map(str::trim).filter(|f| !f.is_empty()) {
        if !std::path::Path::new(add).is_dir() {
            return Err(Error::BadParam(format!("{add} is no folder")));
        }
        if !folders.iter().any(|f| f == add) {
            folders.push(add.to_string());
        }
    }
    if let Some(remove) = crate::commands::text(p, "remove") {
        folders.retain(|f| f != remove);
    }
    crate::bounce::sub(s, "options.set", &json!({"plugin_folders": folders}))?;
    Ok(json!({"folders": s.prefs().workspace.plugin_folders}))
}

/// Adds the folder `path` to the ones plugins are looked for in, and looks again only once it is added.
fn add_folder(s: &mut Session, p: &Value) -> Result<Value> {
    let path = crate::commands::text(p, "path").ok_or_else(|| Error::BadParam("'path' is required".into()))?;
    let added = crate::bounce::sub(s, "plugin.folders", &json!({"add": path}))?;
    // A build with nothing to look with keeps the folder and reports that it did not look.
    let rescanning = crate::bounce::sub(s, "plugin.rescan", &json!({})).is_ok();
    Ok(json!({"folders": added["folders"], "rescanning": rescanning}))
}

/// Where the host keeps what it found in each plugin file, so that a file it looked at before is not looked at again.
pub fn cache_path() -> Option<std::path::PathBuf> {
    crate::autosave::data_dir().map(|dir| dir.join("plugins.json"))
}

/// What the host found when it last looked, for every session of the process: the desktop app
/// hands it over ([`set_installed`]); a build without a host finds nothing.
static INSTALLED: Mutex<Vec<Found>> = Mutex::new(Vec::new());

static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Changes whenever the list of installed plugins does, for what keeps a view of it.
pub fn revision() -> u64 {
    REVISION.load(std::sync::atomic::Ordering::Acquire)
}

/// Hands over the installed plugins the host found.
pub fn set_installed(found: Vec<Found>) {
    REVISION.fetch_add(1, std::sync::atomic::Ordering::Release);
    *INSTALLED.lock().unwrap_or_else(PoisonError::into_inner) = found;
}

pub fn installed_plugins() -> Vec<Found> {
    INSTALLED.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn installed(_: &mut Session, _: &Value) -> Result<Value> {
    serde_json::to_value(installed_plugins()).map_err(|e| Error::Io(e.to_string()))
}

/// The installed plugin `plugin` names: one the host found, by its place in the list or by its
/// format, path and id.
fn found(p: &Value) -> Result<Found> {
    let list = installed_plugins();
    let named = p.get("plugin").ok_or_else(|| Error::BadParam("'plugin' is required".into()))?;
    match named.as_u64() {
        Some(i) => list.get(i as usize).cloned().ok_or_else(|| missing("installed plugin", i as usize)),
        None => {
            let wanted: Found = serde_json::from_value(
                json!({"instrument": false, "name": "", "format": named.get("format"), "path": named.get("path"), "id": named.get("id")}),
            )
            .map_err(|e| Error::BadParam(format!("'plugin' must name a format, path and id: {e}")))?;
            let same = |f: &&Found| f.format == wanted.format && f.path == wanted.path && f.id == wanted.id;
            list.iter().find(same).cloned().ok_or_else(|| Error::BadParam(format!("no installed plugin {} in {}", wanted.id, wanted.path)))
        }
    }
}

/// Adds the installed plugin `plugin` names: an instrument as a new channel (selected), an
/// effect on the mixer track `insert`.
fn add_installed(s: &mut Session, p: &Value) -> Result<Value> {
    let found = found(p)?;
    if found.instrument {
        crate::commands::room_in_rack(s, 1)?;
    }
    let uid = s.project.fresh_uid(&s.plugin_uids);
    let hosted = Hosted { format: found.format, path: found.path, id: found.id, name: found.name.clone(), vendor: found.vendor, state: Default::default(), uid, serial: false };
    let plugin = Plugin::of_hosted(hosted, found.instrument);
    if found.instrument {
        let name = found.name.chars().take(64).collect();
        let i = s.edit().add_channel(Channel { name, plugin, ..Channel::default() }).ok_or_else(crate::commands::rack_full)?;
        s.channel = i;
        return Ok(json!({"channel": i, "id": s.project.channels.get(i).map(|c| c.id), "uid": uid}));
    }
    let insert = index(p, "insert", s.insert)?;
    let effects = &mut insert_mut(s, p)?.effects;
    if effects.len() >= MAX_EFFECTS {
        return Err(Error::BadParam(format!("a mixer track holds at most {MAX_EFFECTS} effects")));
    }
    effects.push(EffectSlot { plugin, ..EffectSlot::default() });
    Ok(json!({"insert": insert, "slot": effects.len() - 1, "uid": uid}))
}

/// The plugin `p` names: an effect's by `insert` and `slot`, else a channel's instrument.
fn addressed<'a>(s: &'a Session, p: &Value) -> Result<&'a Plugin> {
    if p.get("slot").is_some() {
        let (insert, slot) = (index(p, "insert", s.insert)?, index(p, "slot", 0)?);
        let track = s.project.mixer.get(insert).ok_or_else(|| missing("mixer track", insert))?;
        return Ok(&track.effects.get(slot).ok_or_else(|| missing("effect slot", slot))?.plugin);
    }
    let channel = index(p, "channel", s.channel)?;
    Ok(&s.project.channels.get(channel).ok_or_else(|| missing("channel", channel))?.plugin)
}

fn put(s: &mut Session, p: &Value, plugin: Plugin) -> Result<()> {
    if p.get("slot").is_some() {
        let (insert, slot) = (index(p, "insert", s.insert)?, index(p, "slot", 0)?);
        let effect = insert_mut(s, p)?.effects.get_mut(slot).ok_or_else(|| missing("effect slot", insert))?;
        effect.plugin = plugin;
    } else {
        let channel = index(p, "channel", s.channel)?;
        s.edit().channels.get_mut(channel).ok_or_else(|| missing("channel", channel))?.plugin = plugin;
    }
    Ok(())
}

fn state(s: &mut Session, p: &Value) -> Result<Value> {
    store_states(s);
    let hosted = addressed(s, p)?.hosted.as_deref().ok_or_else(|| Error::BadParam("that is no installed plugin".into()))?;
    Ok(json!({"state": hosted.state, "name": hosted.name}))
}

/// A fresh copy of the plugin takes over, loaded with the state given.
fn set_state(s: &mut Session, p: &Value) -> Result<Value> {
    let state = crate::commands::text(p, "state").ok_or_else(|| Error::BadParam("'state' is required".into()))?.to_string();
    let mut plugin = addressed(s, p)?.clone();
    let uid = s.project.fresh_uid(&s.plugin_uids);
    let hosted = plugin.hosted.as_deref_mut().ok_or_else(|| Error::BadParam("that is no installed plugin".into()))?;
    hosted.state = state.into();
    hosted.uid = uid;
    put(s, p, plugin)?;
    Ok(json!({"uid": uid}))
}

/// Whether the plugin may be played beside others, on any processor core.
fn threaded(s: &mut Session, p: &Value) -> Result<Value> {
    let mut plugin = addressed(s, p)?.clone();
    let hosted = plugin.hosted.as_deref_mut().ok_or_else(|| Error::BadParam("that is no installed plugin".into()))?;
    let on = crate::commands::flag(p, "on")?.unwrap_or(hosted.serial);
    hosted.serial = !on;
    put(s, p, plugin)?;
    Ok(json!({"on": on}))
}

fn replace(s: &mut Session, p: &Value) -> Result<Value> {
    let effect = p.get("slot").is_some();
    let installed = match p.get("plugin") {
        Some(_) => Some(found(p)?),
        None => None,
    };
    let kind = match &installed {
        Some(f) if f.instrument == effect => return Err(Error::BadParam(format!("{} cannot go there", f.name))),
        Some(_) => None,
        None => Some(crate::commands::plugin_kind(p, !effect)?),
    };
    addressed(s, p)?;
    if effect {
        // What an automation clip or a controller held of the old effect goes with it.
        let (insert, slot) = (index(p, "insert", s.insert)?, index(p, "slot", 0)?);
        let through = kind.map_or("reverb", |k| k.id());
        crate::bounce::sub(s, "mixer.replaceEffect", &json!({"insert": insert, "slot": slot, "kind": through}))?;
    }
    let mut uid = 0;
    let plugin = match installed {
        Some(f) => {
            uid = s.project.fresh_uid(&s.plugin_uids);
            let hosted = Hosted { format: f.format, path: f.path, id: f.id, name: f.name, vendor: f.vendor, state: Default::default(), uid, serial: false };
            Plugin::of_hosted(hosted, f.instrument)
        }
        None => Plugin::new(kind.ok_or_else(|| Error::BadParam("'kind' or 'plugin' is required".into()))?),
    };
    put(s, p, plugin)?;
    Ok(json!({"uid": uid}))
}

/// Where the presets of the installed plugin `name` are kept.
pub fn preset_folder(name: &str) -> Option<std::path::PathBuf> {
    crate::autosave::data_dir().map(|dir| dir.join("presets").join("installed").join(file_name(name)))
}

/// `name` as a file name: letters, digits, spaces and a few marks only.
fn file_name(name: &str) -> String {
    let kept: String = name.chars().map(|c| if c.is_alphanumeric() || " -_()+".contains(c) { c } else { '_' }).take(64).collect();
    kept.trim().to_string()
}

fn save_preset(s: &mut Session, p: &Value) -> Result<Value> {
    let name = file_name(crate::commands::text(p, "name").unwrap_or_default());
    if name.is_empty() {
        return Err(Error::BadParam("the preset needs a name".into()));
    }
    let now = state(s, p)?;
    let plugin = now["name"].as_str().unwrap_or_default();
    let folder = preset_folder(plugin).ok_or_else(|| Error::Io("no user data folder to keep presets in".into()))?;
    std::fs::create_dir_all(&folder).map_err(|e| Error::Io(e.to_string()))?;
    std::fs::write(folder.join(format!("{name}.lcstate")), now["state"].as_str().unwrap_or_default()).map_err(|e| Error::Io(e.to_string()))?;
    Ok(json!({"name": name}))
}

/// The commands that copy an installed plugin, or write one to a file: the copy is of the plugin as
/// it is now, not as the project last kept it.
pub(crate) const COPIES: &[&str] = &[
    "channel.clone",
    "channel.saveState",
    "file.exportZip",
    "mixer.copyEffect",
    "mixer.duplicate",
    "mixer.saveState",
    "playlist.duplicateUnique",
    "playlist.makeUnique",
];

/// The uids of the installed plugins `project` has and `next` lacks.
fn lost(project: &Project, next: &Project) -> std::collections::BTreeSet<u64> {
    let mut uids: std::collections::BTreeSet<u64> = project.hosted().map(|h| h.uid).collect();
    if !uids.is_empty() {
        next.hosted().for_each(|h| drop(uids.remove(&h.uid)));
    }
    uids
}

/// Writes the state of each plugin of `project` that `next` lacks into `project`, while its copy is
/// still loaded: the history then brings the plugin back as it was when it went.
pub(crate) fn keep_states(s: &Session, project: &mut Arc<Project>, next: &Project) {
    let lost = lost(project, next);
    if lost.is_empty() {
        return;
    }
    let hosts = s.with_renderer(|r| r.hosts());
    let mut kept = (**project).clone();
    if hosts.store_of(&mut kept, |uid| lost.contains(&uid)) > 0 {
        *project = Arc::new(kept);
    }
}

/// [`keep_states`] for the session's project, before the history puts `next` in its place.
pub(crate) fn keep_lost(s: &mut Session, next: &Project) {
    let mut project = s.project.clone();
    keep_states(s, &mut project, next);
    s.project = project;
}

/// Has the plugins `next` shares with `now` keep the state they have in `now`: the history moves
/// the project, not what a plugin's own editor changed.
pub(crate) fn carry_states(now: &Project, next: &mut Arc<Project>) {
    let known: std::collections::BTreeMap<u64, &loopcraft_project::hosted::State> = now.hosted().map(|h| (h.uid, &h.state)).collect();
    let differs = |h: &Hosted| known.get(&h.uid).is_some_and(|state| **state != h.state);
    if next.hosted().any(differs) {
        for h in Arc::make_mut(next).hosted_mut() {
            if let Some(state) = known.get(&h.uid) {
                h.state = (*state).clone();
            }
        }
    }
}

/// Writes the state each loaded copy has now into the project, so that what is written to disk
/// is what is heard. No undo step: the plugins' own editors changed it, not a command.
pub(crate) fn store_states(s: &mut Session) {
    if s.project.hosted().next().is_none() {
        return;
    }
    let hosts = s.with_renderer(|r| r.hosts());
    let mut project = (*s.project).clone();
    if hosts.store(&mut project) > 0 {
        s.project = Arc::new(project);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loopcraft_project::PluginKind;

    fn found(id: &str, instrument: bool) -> Found {
        Found { format: Format::Clap, path: "c:/plugins/maker.clap".into(), id: id.into(), name: id.to_uppercase(), vendor: "Maker".into(), instrument, hint: String::new() }
    }

    /// The same list for every test: they share the process's.
    fn install() {
        set_installed(vec![found("synth", true), found("verb", false)]);
    }

    #[test]
    fn an_installed_instrument_becomes_a_channel_and_an_effect_a_slot_each_with_a_uid_of_its_own() {
        install();
        let mut s = Session::default();
        let added = s.execute("plugin.addInstalled", &json!({"plugin": 0})).unwrap();
        let channel = &s.project.channels[added["channel"].as_u64().unwrap() as usize];
        assert_eq!((channel.plugin.kind, channel.name.as_str(), channel.plugin.name()), (PluginKind::HostedInstrument, "SYNTH", "SYNTH"));
        let named = json!({"plugin": {"format": "clap", "path": "c:/plugins/maker.clap", "id": "verb"}, "insert": 1});
        let slot = s.execute("plugin.addInstalled", &named).unwrap();
        assert_eq!(slot["slot"], 0);
        assert_eq!(s.project.mixer[1].effects[0].plugin.kind, PluginKind::HostedEffect);
        assert_ne!(added["uid"], slot["uid"]);
        assert!(s.execute("plugin.addInstalled", &json!({"plugin": 9})).is_err());
        assert!(s.execute("plugin.addInstalled", &json!({"plugin": {"format": "vst3", "path": "x", "id": "verb"}})).is_err());
        assert_eq!(s.execute("plugin.installed", &json!({})).unwrap().as_array().unwrap().len(), 2);
        // Kept to the audio thread, and let go again; the copy that plays stays the same one.
        for (given, on) in [(json!({"insert": 1, "slot": 0, "on": false}), false), (json!({"insert": 1, "slot": 0}), true)] {
            assert_eq!(s.execute("plugin.threaded", &given).unwrap(), json!({"on": on}));
            let hosted = s.project.mixer[1].effects[0].plugin.hosted.as_deref().unwrap();
            assert_eq!((hosted.serial, json!(hosted.uid)), (!on, slot["uid"].clone()));
            assert_eq!(serde_json::to_value(hosted).unwrap().get("serial").is_some(), !on, "a project without it reads as before");
            if on {
                (0..2).for_each(|_| drop(s.execute("edit.undo", &json!({})).unwrap()));
            }
        }
        assert!(s.execute("plugin.threaded", &json!({"channel": 0})).is_err(), "a built-in one needs none");
        // Undo takes it away again, like any other edit.
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.project.mixer[1].effects.is_empty());
    }

    #[test]
    fn favourites_come_first_hidden_plugins_are_not_offered_and_folders_are_kept() {
        install();
        let mut s = Session::default();
        // Synth (0) hidden, Verb (1) a favourite: the picker offers Verb alone, at its place in the list.
        s.execute("options.plugins", &json!({"installed": 0, "hidden": true})).unwrap();
        let marked = s.execute("options.plugins", &json!({"installed": 1, "favorite": true})).unwrap();
        assert_eq!((marked["favorite"].clone(), marked["key"].clone()), (json!(true), json!("clap:c:/plugins/maker.clap:verb")));
        let offered: Vec<(usize, String)> = offered().into_iter().map(|(n, f)| (n, f.id)).collect();
        assert_eq!(offered, vec![(1, "verb".to_string())]);
        let listed = s.execute("options.plugins", &json!({"open": true})).unwrap();
        assert_eq!(listed["installed"][0]["hidden"], json!(true));
        assert!(s.execute("options.plugins", &json!({"installed": 7, "hidden": true})).is_err());
        s.execute("options.plugins", &json!({"installed": 0, "hidden": false})).unwrap();
        s.execute("options.plugins", &json!({"installed": 1, "favorite": false})).unwrap();

        let dir = std::env::temp_dir().join(format!("loopcraft-plugin-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_string_lossy().into_owned();
        assert_eq!(s.execute("plugin.folders", &json!({"add": folder})).unwrap()["folders"], json!([folder]));
        assert!(s.execute("plugin.folders", &json!({"add": dir.join("nope").to_string_lossy()})).is_err(), "only a folder that is there");
        assert_eq!(s.execute("plugin.folders", &json!({"remove": folder})).unwrap()["folders"], json!([]));
        // Adding a folder that is not there fails before any look and keeps the list as it was.
        assert!(s.execute("plugin.addFolder", &json!({"path": dir.join("nope").to_string_lossy()})).is_err());
        let added = s.execute("plugin.addFolder", &json!({"path": folder})).unwrap();
        assert_eq!((added["folders"].clone(), added["rescanning"].clone()), (json!([folder]), json!(false)));
        assert_eq!(s.execute("plugin.folders", &json!({"remove": folder})).unwrap()["folders"], json!([]));
        std::fs::remove_dir_all(&dir).unwrap();
        // This build has nothing that looks for plugins, and says so.
        assert!(s.execute("plugin.rescan", &json!({})).is_err());
    }

    #[test]
    fn a_copied_channel_gets_a_copy_of_its_own() {
        install();
        let mut s = Session::default();
        let added = s.execute("plugin.addInstalled", &json!({"plugin": 0})).unwrap();
        s.execute("channel.clone", &json!({"channel": added["channel"]})).unwrap();
        assert!(s.project.uids_given(), "{:?}", s.project.hosted().map(|h| h.uid).collect::<Vec<_>>());
        assert_eq!(s.project.hosted().count(), 2);
    }
}
