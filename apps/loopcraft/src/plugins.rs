//! Installed plugins in the desktop app: the host crate loads them for the render, the interface's
//! thread makes and shows them, and the computer is looked through for them as the app starts.

use loopcraft_ui_egui::PluginHost;

/// Makes the host what loads installed plugins, and the calling thread (the one eframe runs the
/// interface on) the one they are made on. Before the session is made: a project opened at the
/// start loads its plugins with it. Raises the open-files limit first: a plugin with a big sample
/// library goes past the usual one.
pub fn install() {
    match loopcraft_plugins::open_files::raise() {
        Ok(Some((before, after))) => log::info!("open-files limit raised from {before} to {after}"),
        Ok(None) => {}
        // No log backend is up yet: say it where a launch from a terminal shows it. A stderr that
        // cannot be written to must not stop the start.
        Err(e) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "loopcraft: open-files limit not raised as asked: {e}");
        }
    }
    loopcraft_plugins::claim_main_thread();
    loopcraft_plugins::install();
}

/// Wakes the interface when a plugin leaves it work, and looks for the installed plugins on a
/// thread of its own, each file in a process of its own: the picker lists them once they are
/// found, and Options ▸ Manage plugins looks again (`plugin.rescan`).
pub fn start(wake: craft::host::Wake) {
    let waker = wake.clone();
    loopcraft_plugins::set_waker(move || waker.wake());
    loopcraft_engine::hosting::set_scanner(Box::new(move |folders| {
        let wake = wake.clone();
        let looked = std::thread::Builder::new().name("plugin scan".into()).spawn(move || {
            let exe = std::env::current_exe().unwrap_or_default();
            let more: Vec<std::path::PathBuf> = folders.into_iter().map(std::path::PathBuf::from).collect();
            let (found, skipped) = loopcraft_plugins::scan::scan(&exe, &more, loopcraft_engine::hosting::cache_path().as_deref());
            for why in &skipped {
                log::warn!("plugin left out: {why}");
            }
            loopcraft_engine::hosting::finish_scan(found, skipped);
            wake.wake();
        });
        if let Err(e) = looked {
            loopcraft_engine::hosting::finish_scan(Vec::new(), vec![format!("installed plugins were not looked for: {e}")]);
        }
    }));
    loopcraft_engine::hosting::start_scan(loopcraft_engine::prefs::stored().workspace.plugin_folders);
}

/// The app started only to look inside one plugin file (`--scan-plugin <file>`): prints what it
/// offers as one line of JSON for the app that asked.
pub fn answer(path: &str) {
    println!("{}", loopcraft_plugins::scan::answer(std::path::Path::new(path)));
}

#[derive(Default)]
pub struct Plugins {
    editors: Vec<u64>,
}

impl PluginHost for Plugins {
    fn idle(&mut self) {
        loopcraft_plugins::idle();
    }

    fn put_editors_away(&mut self, away: bool) {
        loopcraft_plugins::put_editors_away(away);
    }

    fn open_editor(&mut self, handle: u64, title: &str) -> Result<(), String> {
        loopcraft_plugins::open_editor(handle, title)?;
        self.editors.retain(|&opened| opened != handle && loopcraft_plugins::editor_open(opened));
        self.editors.push(handle);
        Ok(())
    }

    fn editor_open(&self, handle: u64) -> bool {
        loopcraft_plugins::editor_open(handle)
    }

    fn recent_editor(&self) -> Option<u64> {
        self.editors.iter().rev().copied().find(|&handle| loopcraft_plugins::editor_open(handle))
    }

    fn close_editor(&mut self, handle: u64) {
        loopcraft_plugins::close_editor(handle);
        self.editors.retain(|&opened| opened != handle);
    }

    fn set_editor_window(&mut self, handle: u64, title: &str, detached: bool) {
        loopcraft_plugins::set_editor_window(handle, title, detached);
    }

    fn show_editor_menu(&mut self, handle: u64, menu: Vec<loopcraft_ui_egui::MenuEntry>) {
        loopcraft_plugins::show_editor_menu(handle, menu);
    }

    fn take_editor_picks(&mut self) -> Vec<(u64, u32)> {
        loopcraft_plugins::take_editor_picks()
    }

    fn take_edited(&mut self) -> bool {
        // (What a plugin says while the project loads it, before any editor was shown, is no edit.)
        loopcraft_plugins::take_edited() && !self.editors.is_empty()
    }

    fn take_late(&mut self) -> bool {
        loopcraft_plugins::take_late()
    }

    fn take_stopped(&mut self) -> Vec<String> {
        loopcraft_plugins::take_stopped()
    }

    fn stopped(&self, handle: u64) -> Option<String> {
        loopcraft_plugins::stopped(handle)
    }
}
