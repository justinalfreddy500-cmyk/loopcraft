//! "What would you like to record?", asked as Record is pressed, as FL Studio asks it. It sets
//! the recording switches for the pick and arms Record; Space then counts in and records. Audio
//! goes to the audio track; with none yet, the input is asked for and an empty track takes it.

use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use egui::Ui;
use loopcraft_project::ClipSource;
use serde_json::json;

use crate::LoopcraftApp;

/// The choices: key, words, whether audio is captured, whether knob moves are written.
const CHOICES: [(&str, &str, bool, bool); 3] = [
    ("audio", "Audio, into the playlist as an audio clip", true, false),
    ("notes", "Notes and automation", false, true),
    ("everything", "Everything", true, true),
];

pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    if !app.record_ask {
        app.record_pick = None;
        return;
    }
    if app.record_pick.is_some() {
        return ask_input(app, ui);
    }
    let (mut open, mut picked, mut silence) = (true, None, false);
    let skip = app.record_no_ask;
    let dialog = crate::widgets::tool_window("recordAsk", "What would you like to record?", &mut open).show(ui, |ui, _| {
        for (key, words, audio, automation) in CHOICES {
            if Button::new(words).automation_key(format!("recordAsk.{key}")).show(ui).clicked() {
                picked = Some((audio, automation));
            }
        }
        let words = if skip { "✔ Don't ask again until LoopCraft restarts" } else { "Don't ask again until LoopCraft restarts" };
        if Button::new(words).automation_key("recordAsk.skip").show(ui).clicked() {
            silence = true;
        }
        Text::new("Right-click the Record button for the recording filter.").show(ui);
    });
    if silence {
        app.record_no_ask = !skip;
    }
    if app.escaped(ui.ctx(), dialog.output.response.id) {
        open = false;
    }
    if let Some((audio, automation)) = picked {
        app.exec("options.recordAudio", json!({"on": audio}));
        app.exec("options.recordAutomation", json!({"on": automation}));
        if !audio {
            app.exec("transport.record", json!({"on": true}));
            open = false;
        } else if let Some(track) = audio_track(app) {
            if app.session.view.arrange.armed != Some(track) {
                app.exec("playlist.armTrack", json!({"track": track}));
            }
            record_now(app);
            open = false;
        } else {
            app.record_pick = Some(automation);
        }
    }
    app.record_ask = open;
}

/// The second question, when there is no audio track yet: which input it records.
fn ask_input(app: &mut LoopcraftApp, ui: &mut Ui) {
    let inputs = crate::settings::input_list(app);
    let (mut open, mut picked) = (true, None);
    let dialog = crate::widgets::tool_window("recordInput", "Audio input source", &mut open).show(ui, |ui, _| {
        if inputs.is_empty() {
            Text::new("No audio input was found: connect one and press Record again.").show(ui);
        }
        for (n, input) in inputs.iter().enumerate() {
            if Button::new(crate::settings::input_name(*input)).automation_key(format!("recordInput.{n}")).show(ui).clicked() {
                picked = Some(*input);
            }
        }
    });
    if app.escaped(ui.ctx(), dialog.output.response.id) {
        open = false;
    }
    if let Some(input) = picked {
        if let Some(track) = empty_track(app)
            && app.exec("playlist.prepareVoiceTrack", json!({"track": track})).is_some()
            && app.exec("playlist.trackInput", json!({"track": track, "channel": input.channel, "stereo": input.stereo})).is_some()
        {
            record_now(app);
        } else if app.status.is_empty() {
            app.status = "There is no empty playlist track to record on".into();
        }
        open = false;
    }
    app.record_ask = open;
}

/// The track that records audio: the armed one, else the first with an input, linked to a mixer track, that holds
/// nothing but audio.
fn audio_track(app: &LoopcraftApp) -> Option<usize> {
    let project = &app.session.project;
    let usable = |track: usize| project.tracks.get(track).is_some_and(|row| !row.locked);
    app.session.view.arrange.armed.filter(|track| usable(*track)).or_else(|| {
        (0..project.tracks.len()).find(|&track| {
            usable(track)
                && project.tracks[track].input.is_some()
                && project.tracks[track].insert.is_some()
                && project.clips.iter().filter(|clip| clip.track == track).all(|clip| matches!(clip.source, ClipSource::Audio { .. }))
        })
    })
}

/// The first track with no clips, no name and no mixer track of its own.
fn empty_track(app: &LoopcraftApp) -> Option<usize> {
    let project = &app.session.project;
    (0..project.tracks.len()).find(|&track| {
        let row = &project.tracks[track];
        !row.locked && row.insert.is_none() && row.name.trim().is_empty() && !project.clips.iter().any(|clip| clip.track == track)
    })
}

/// An audio take lands in the playlist: the song is armed, and Space (Play) counts in and records.
fn record_now(app: &mut LoopcraftApp) {
    if !app.session.song_mode {
        if app.transport.playing {
            app.exec("transport.stop", json!({}));
            app.transport.playing = false;
        }
        app.exec("transport.mode", json!({"mode": "song"}));
    }
    app.exec("transport.record", json!({"on": true, "play": false}));
    if !app.session.with_renderer(|r| r.playing) {
        app.status = "Ready to record: press Space. The metronome counts 3, then it records".into();
    }
}
