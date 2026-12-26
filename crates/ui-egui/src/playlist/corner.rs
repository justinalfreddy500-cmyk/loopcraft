//! The playlist's top left corner, over the track headers: add a track, the kind of clip in focus,
//! and the three keys of audio clips.

use craft::ui::buttons::{IconButton, ToggleButton};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::layout_components::Row;
use craft::ui::menu::{Menu, MenuItem};
use egui::Ui;
use loopcraft_engine::arrange::Focus;
use serde_json::json;

use crate::glyphs::Icon;
use crate::{LoopcraftApp, workspace};

/// The upper row: which kind of clip is in focus.
pub(super) fn focus(app: &mut LoopcraftApp, ui: &mut Ui) {
    let now = app.session.view.arrange.focus;
    Row::new().show(ui, |ui, _| {
        for (kind, name, icon, hint) in [
            (Focus::Audio, "audio", Icon::CornerAudio, "Focus: audio clips"),
            (Focus::Automation, "automation", Icon::CornerAutomation, "Focus: automation clips"),
            (Focus::Pattern, "pattern", Icon::CornerPattern, "Focus: pattern clips"),
        ] {
            let key = ToggleButton::new(hint, Bind::given(now == kind))
                .icon(icon.id())
                .icon_only()
                .tooltip(hint)
                .automation_key(format!("playlist.focus.{name}"))
                .show(ui);
            if key.events.committed().is_some() {
                app.exec("playlist.focus", json!({"kind": name}));
            }
        }
    });
}

/// The lower row: add a track, then the switches of the kind in focus.
pub(super) fn keys(app: &mut LoopcraftApp, ui: &mut Ui) {
    Row::new().show(ui, |ui, _| {
        add(app, ui);
        let view = &app.session.view.arrange;
        let (focus, handles, soft, stretch, step) = (view.focus, !view.hide_handles, view.zero_cross, view.stretch_mode, view.step_draw);
        match focus {
            Focus::Audio => {
                for (on, name, icon, hint, command) in [
                    (handles, "handles", Icon::CornerHandles, "Show fade and gain controls on audio clips", "playlist.hideHandles"),
                    (soft, "soft", Icon::CornerSoft, "Soften cuts: a very short fade at each cut edge so it does not click", "playlist.zeroCross"),
                    (stretch, "stretch", Icon::CornerStretch, "Stretch audio when resizing audio clips", "playlist.stretchMode"),
                ] {
                    let key = ToggleButton::new(hint, Bind::given(on))
                        .icon(icon.id())
                        .icon_only()
                        .tooltip(hint)
                        .automation_key(format!("playlist.corner.{name}"))
                        .show(ui);
                    if key.events.committed().is_some() {
                        app.exec(command, json!({}));
                    }
                }
            }
            Focus::Automation => {
                let key = ToggleButton::new("Step drawing on automation clips", Bind::given(step))
                    .painted("STEP")
                    .tooltip("Step drawing on automation clips")
                    .automation_key("playlist.corner.step")
                    .show(ui);
                if key.events.committed().is_some() {
                    app.exec("playlist.stepDraw", json!({}));
                }
            }
            Focus::Pattern => {}
        }
    });
}

/// The "+" and its menu: an audio track, or a track with a new instrument on it.
fn add(app: &mut LoopcraftApp, ui: &mut Ui) {
    const KEY: &str = "playlist.add";
    let opener = IconButton::new(Icon::CornerAdd.id())
        .label("Add a track")
        .tooltip("Add an audio track or an instrument track")
        .automation_key(KEY)
        .show(ui);
    Menu::new("Add to the playlist").rows_key(Some(KEY.into())).opened_by(&opener, Trigger::Click).show(ui, |ui, _| {
        if MenuItem::new("Add audio track").automation_key(format!("{KEY}.audio")).show(ui).ran {
            add_audio(app);
        }
        Menu::submenu_row_keyed(ui, "Instruments".to_owned(), format!("{KEY}.instrument"), true, None, |ui, _| {
            for kind in loopcraft_engine::workspace::visible_kinds().into_iter().filter(|kind| kind.is_generator()) {
                let label = workspace::kind_label(kind).into_owned();
                if MenuItem::new(label).automation_key(format!("{KEY}.kind.{}", kind.id())).show(ui).ran {
                    add_instrument(app, "channel.add", json!({"kind": kind.id()}));
                }
            }
        });
        let installed: Vec<_> = loopcraft_engine::hosting::offered().into_iter().filter(|(_, found)| found.instrument).collect();
        let any = !installed.is_empty();
        Menu::submenu_row_keyed(ui, "Installed instruments".to_owned(), format!("{KEY}.installed"), any, None, |ui, _| {
            for (n, found) in &installed {
                if MenuItem::new(found.name.clone()).automation_key(format!("{KEY}.installed.{n}")).show(ui).ran {
                    let insert = app.session.insert;
                    add_instrument(app, "plugin.addInstalled", json!({"plugin": n, "insert": insert}));
                }
            }
        });
    });
}

/// The first playlist track with no clips and no link to the mixer.
fn free_track(app: &LoopcraftApp) -> Option<usize> {
    let project = &app.session.project;
    (0..project.tracks.len()).find(|&i| project.tracks[i].insert.is_none() && !project.clips.iter().any(|clip| clip.track == i))
}

fn add_audio(app: &mut LoopcraftApp) {
    let Some(track) = free_track(app) else { return };
    let project = &app.session.project;
    let used = |m: usize| project.channels.iter().any(|c| c.insert == m) || project.tracks.iter().any(|t| t.insert == Some(m));
    let Some(insert) = (1..project.mixer.len()).find(|&m| !used(m)) else { return };
    app.exec("playlist.track", json!({"track": track, "insert": insert, "name": format!("Audio {insert}")}));
}

/// Adds an instrument with `command`, gives it a mixer track of its own and links a playlist track to it.
fn add_instrument(app: &mut LoopcraftApp, command: &str, params: serde_json::Value) {
    let before = app.session.project.channels.len();
    app.exec(command, params);
    if app.session.project.channels.len() <= before {
        return;
    }
    let Some(insert) = app.exec("channel.routeToFree", json!({"channel": before})).and_then(|out| out["insert"].as_u64()) else { return };
    let Some(track) = free_track(app) else { return };
    let name = app.session.project.channels[before].name.clone();
    app.exec("playlist.track", json!({"track": track, "insert": insert, "name": name}));
}
