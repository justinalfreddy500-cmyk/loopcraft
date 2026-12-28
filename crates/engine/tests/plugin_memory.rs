//! What an installed plugin's own editor changed goes with the plugin: another project's plugin never
//! plays in its place, and an undo, a copy or a package has it as it was heard. Its own process: the
//! plugin loader is set once for the process.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Once};

use loopcraft_audio::hosted::{self, Loader, Note, Transport};
use loopcraft_engine::Session;
use loopcraft_project::{EffectSlot, Hosted, Plugin, Project};
use serde_json::{Value, json};

/// What each loaded copy is set to, by the session and uid that loaded it last.
type Knob = Arc<Mutex<Vec<u8>>>;
static KNOBS: LazyLock<Mutex<HashMap<(String, u64), Knob>>> = LazyLock::new(Mutex::default);

struct Loaded(Knob);

impl hosted::Plugin for Loaded {
    fn process(&mut self, _: &[Note], _: &Transport, _: &mut [f32], _: &mut [f32]) {}
    fn save(&mut self) -> Option<Vec<u8>> {
        Some(self.0.lock().unwrap().clone())
    }
}

struct Loads;

impl Loader for Loads {
    fn load(&self, entry: &Hosted, state: &[u8], _: f32, _: usize) -> Result<Box<dyn hosted::Plugin>, String> {
        let knob = Arc::new(Mutex::new(if state.is_empty() { b"default".to_vec() } else { state.to_vec() }));
        KNOBS.lock().unwrap().insert((entry.id.clone(), entry.uid), knob.clone());
        Ok(Box::new(Loaded(knob)))
    }
}

/// The plugin `id` (one a test, so that they do not hear each other), set to `state` in the file.
fn plugin(id: &str, uid: u64, state: &str, instrument: bool) -> Plugin {
    let state = loopcraft_project::hosted::encode(state.as_bytes()).into();
    Plugin::of_hosted(Hosted { id: id.into(), name: id.into(), uid, state, ..Hosted::default() }, instrument)
}

fn with_effect(id: &str, uid: u64, state: &str) -> Project {
    let mut project = Project::default();
    project.mixer[1].effects.push(EffectSlot { plugin: plugin(id, uid, state, false), ..EffectSlot::default() });
    project
}

fn session(project: Project) -> Session {
    static LOADER: Once = Once::new();
    LOADER.call_once(|| drop(hosted::set_loader(Box::new(Loads))));
    Session::new(project)
}

/// Waits until the copies the session plays are its project's.
fn settle(s: &Session) {
    let fits = || s.with_renderer(|r| r.hosts().fits(&s.project, r.sample_rate()));
    assert!((0..500).any(|_| fits() || { std::thread::sleep(std::time::Duration::from_millis(10)); false }), "the plugins load");
}

fn run(s: &mut Session, id: &str, p: Value) -> Value {
    let out = s.execute(id, &p).unwrap_or_else(|e| panic!("{id}: {e}"));
    settle(s);
    out
}

/// Turns the knob of the copy that plays, as its own editor does.
fn turn(id: &str, uid: u64, to: &str) {
    *KNOBS.lock().unwrap()[&(id.to_string(), uid)].lock().unwrap() = to.as_bytes().to_vec();
}

/// What each copy of the project's plugins that plays is set to, in the project's order.
fn heard(s: &Session) -> Vec<String> {
    let hosts = s.with_renderer(|r| r.hosts());
    s.project.hosted().map(|h| String::from_utf8(hosts.get(h.uid).unwrap().lock().unwrap().save().unwrap()).unwrap()).collect()
}

fn uid(s: &Session, n: usize) -> u64 {
    s.project.hosted().nth(n).unwrap().uid
}

fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("loopcraft-plugin-memory-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_opened_project_plays_its_own_plugins_not_those_of_the_one_before() {
    let dir = folder("open");
    let file = |name: &str, state: &str| {
        let path = dir.join(name).to_str().unwrap().to_string();
        std::fs::write(&path, serde_json::to_vec(&with_effect("opened", 1, state)).unwrap()).unwrap();
        path
    };
    let (one, two) = (file("one.loopproj", "one"), file("two.loopproj", "two"));
    let mut s = session(Project::default());
    run(&mut s, "file.open", json!({"path": one}));
    assert_eq!(heard(&s), ["one"]);
    run(&mut s, "file.open", json!({"path": two}));
    assert_eq!(heard(&s), ["two"]);
    // At once, before the copies of the project between are loaded or gone.
    s.execute("file.new", &json!({})).unwrap();
    s.execute("file.open", &json!({"path": one})).unwrap();
    settle(&s);
    assert_eq!(heard(&s), ["one"]);
    assert!(!s.dirty, "a plugin's number is no edit");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_undo_brings_a_plugin_back_as_it_was_when_it_went() {
    let mut s = session(with_effect("undone", 1, "file"));
    settle(&s);
    turn("undone", 1, "tweaked");
    run(&mut s, "mixer.removeEffect", json!({"insert": 1, "slot": 0}));
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(heard(&s), ["tweaked"]);
    // What came after counts too, whichever way the history goes, and at whatever speed.
    turn("undone", uid(&s, 0), "again");
    run(&mut s, "edit.redo", json!({}));
    assert!(s.project.hosted().next().is_none());
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("transport.tempo", &json!({"bpm": 99})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    settle(&s);
    assert_eq!(heard(&s), ["again"]);
}

#[test]
fn undoing_past_the_step_that_added_a_plugin_and_back_keeps_what_was_set() {
    let mut s = session(Project::default());
    run(&mut s, "transport.tempo", json!({"bpm": 90}));
    s.execute("mixer.addEffect", &json!({"insert": 1, "kind": "reverb"})).unwrap();
    let mut project = (*s.project).clone();
    project.mixer[1].effects[0].plugin = plugin("added", 5, "", false);
    // The state it was loaded in is its defaults: the project keeps none.
    let mut s = session(project);
    settle(&s);
    run(&mut s, "transport.tempo", json!({"bpm": 91}));
    turn("added", 5, "set");
    run(&mut s, "mixer.removeEffect", json!({"insert": 1, "slot": 0}));
    // Two steps back at once: the older step never had the state.
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    settle(&s);
    assert_eq!(heard(&s), ["set"]);
}

#[test]
fn a_copy_is_of_the_plugin_as_it_is_now_and_the_original_stays_as_it_is() {
    let mut s = session(with_effect("copied", 1, "file"));
    settle(&s);
    turn("copied", 1, "now");
    run(&mut s, "mixer.copyEffect", json!({"insert": 1, "slot": 0}));
    assert!(!s.can_undo() && !s.dirty, "a copy is no edit");
    turn("copied", 1, "later");
    // Pasted before the original in the mixer's order.
    run(&mut s, "mixer.pasteEffect", json!({"insert": 0}));
    assert_eq!(heard(&s), ["now", "later"]);
    run(&mut s, "mixer.duplicate", json!({"insert": 1, "to": 3}));
    assert_eq!(heard(&s), ["now", "later", "later"]);

    let mut project = Project::default();
    project.channels[0].plugin = plugin("cloned", 1, "file", true);
    let mut s = session(project);
    settle(&s);
    turn("cloned", 1, "now");
    run(&mut s, "channel.clone", json!({"channel": 0}));
    assert_eq!(heard(&s), ["now", "now"]);
}

#[test]
fn track_and_channel_states_and_packages_have_the_plugin_as_it_is_heard() {
    let dir = folder("files");
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let mut project = with_effect("filed", 1, "file");
    project.channels[0].plugin = plugin("filed", 2, "file", true);
    let mut s = session(project);
    settle(&s);
    let (instrument, effect) = (uid(&s, 0), uid(&s, 1));
    turn("filed", effect, "effect");
    turn("filed", instrument, "instrument");
    let track = run(&mut s, "mixer.saveState", json!({"insert": 1, "path": path("track")}))["path"].clone();
    let channel = run(&mut s, "channel.saveState", json!({"channel": 0, "path": path("channel")}))["path"].clone();
    let zip = run(&mut s, "file.exportZip", json!({"path": path("song")}))["path"].clone();
    // Loaded over what plays now, the files have the say.
    turn("filed", effect, "other");
    turn("filed", instrument, "other");
    run(&mut s, "mixer.loadState", json!({"insert": 1, "path": track}));
    run(&mut s, "channel.loadState", json!({"channel": 0, "path": channel}));
    assert_eq!(heard(&s), ["instrument", "effect"]);
    run(&mut s, "file.openZip", json!({"path": zip}));
    assert_eq!(heard(&s), ["instrument", "effect"]);
    let _ = std::fs::remove_dir_all(&dir);
}
