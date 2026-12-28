//! The desktop app's host for installed plugins: it finds the CLAP and VST3 plugins on the computer
//! ([`scan`]), loads copies of them for the render ([`install`] sets the loader the audio engine
//! asks), and shows their editors ([`open_editor`]).
//!
//! This is the one crate that may use `unsafe`: a plugin is another maker's compiled code, and
//! the only way to it is its C interface. Every call into that code runs under a crash guard
//! ([`guard`]); a copy whose code crashes is stopped, and the app plays on without it.
//!
//! Threads: CLAP wants a plugin made, set up, saved and shown on the host's main thread. The
//! interface's thread names itself with [`claim_main_thread`] and calls [`idle`] every frame;
//! other threads hand their work to it ([`main_thread`]).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod asio;
pub mod clap;
pub mod crew;
mod editor;
pub mod guard;
mod key;
pub mod main_thread;
pub mod open_files;
pub mod scan;
pub mod vst2;
pub mod vst3;

use std::path::Path;
use std::sync::OnceLock;

use loopcraft_audio::hosted::{self, Loader, Plugin};
use loopcraft_project::{Format, Hosted};

pub use editor::set_owner;

/// Loads copies of installed plugins for the render.
struct Host;

impl Loader for Host {
    fn load(&self, entry: &Hosted, state: &[u8], rate: f32, max_block: usize) -> Result<Box<dyn Plugin>, String> {
        match entry.format {
            Format::Clap => clap::load(Path::new(&entry.path), &entry.id, state, rate, max_block),
            Format::Vst3 => vst3::load(Path::new(&entry.path), &entry.id, state, rate, max_block),
            Format::Vst2 => vst2::load(Path::new(&entry.path), &entry.id, state, rate, max_block),
        }
    }
}

/// Makes this crate what loads installed plugins for the render, and gives the render threads to
/// share its blocks out to.
pub fn install() {
    hosted::set_loader(Box::new(Host));
    if let Some(threads) = crew::Threads::start() {
        loopcraft_audio::set_crew(threads);
    }
}

/// Names the calling thread, the interface's, the one plugins are made and shown on.
pub fn claim_main_thread() {
    main_thread::claim();
}

static WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Sets what wakes the interface when a plugin leaves it work (a repaint request).
pub fn set_waker(wake: impl Fn() + Send + Sync + 'static) {
    let _ = WAKER.set(Box::new(wake));
}

/// Ends the program, all of its own work done. On Windows at once: the usual way out runs every
/// loaded plugin's unloading code after its threads were stopped, and one that waits for such a
/// thread keeps the program, and the audio device it holds, from ever ending. Main thread.
pub fn leave(code: i32) -> ! {
    use std::io::Write as _;
    main_thread::pump();
    log::logger().flush();
    let _ = std::io::stdout().flush();
    #[cfg(windows)]
    // SAFETY: ends this process; nothing of it is used after.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code.cast_unsigned());
    }
    std::process::exit(code)
}

static EDITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A plugin says its state is no longer the one the project holds: its user changed something.
pub(crate) fn edited() {
    EDITED.store(true, std::sync::atomic::Ordering::Release);
    wake();
}

/// Whether a plugin was edited in its own editor since last asked.
pub fn take_edited() -> bool {
    EDITED.swap(false, std::sync::atomic::Ordering::AcqRel)
}

static LATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A loaded plugin is late by another number of frames than it was.
pub(crate) fn late() {
    LATE.store(true, std::sync::atomic::Ordering::Release);
    wake();
}

/// Whether a plugin changed how late its sound is since last asked.
pub fn take_late() -> bool {
    LATE.swap(false, std::sync::atomic::Ordering::AcqRel)
}

/// The plugins that crashed and were stopped since last asked, by name.
pub fn take_stopped() -> Vec<String> {
    guard::take_stopped()
}

pub(crate) fn wake() {
    if let Some(wake) = WAKER.get() {
        wake();
    }
}

/// Does what plugins and other threads left for the main thread. The interface calls it every frame.
pub fn idle() {
    main_thread::pump();
    for instance in clap::instances() {
        instance.idle();
    }
    let mut next: Option<std::time::Instant> = None;
    for instance in vst3::instances() {
        if let Some(due) = instance.idle() {
            next = Some(next.map_or(due, |n| n.min(due)));
        }
    }
    for instance in vst2::instances() {
        if let Some(due) = instance.idle() {
            next = Some(next.map_or(due, |n| n.min(due)));
            // A VST2 editor is drawn only when idled: ask for the next frame.
            wake();
        }
    }
    editor::idled(next);
    #[cfg(windows)]
    editor::serve();
}

/// Which of our windows holds the editor of each copy.
#[cfg(windows)]
static WINDOWS_OF: std::sync::Mutex<Vec<(u64, isize)>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
fn window_of(handle: u64) -> Option<isize> {
    WINDOWS_OF.lock().ok()?.iter().find(|(h, _)| *h == handle).map(|(_, w)| *w)
}

/// Puts the editor windows away while the app asks something, and brings them back after.
pub fn put_editors_away(away: bool) {
    #[cfg(windows)]
    editor::put_away(away);
    #[cfg(not(windows))]
    let _ = away;
}

/// Titles the editor window of `handle` and sets whether it is Detached.
pub fn set_editor_window(handle: u64, title: &str, detached: bool) {
    #[cfg(windows)]
    if let Some(window) = window_of(handle) {
        editor::set_bar(window, title, detached);
    }
    #[cfg(not(windows))]
    let _ = (handle, title, detached);
}

/// Shows `menu` under the arrow of the editor window of `handle`.
pub fn show_editor_menu(handle: u64, menu: Vec<hosted::MenuEntry>) {
    #[cfg(windows)]
    if let Some(window) = window_of(handle) {
        editor::show_menu(window, menu);
    }
    #[cfg(not(windows))]
    let _ = (handle, menu);
}

/// What was picked in the editor windows' menus since last asked: the copy, and the row's id
/// (0: its arrow was pressed, and it wants its menu).
pub fn take_editor_picks() -> Vec<(u64, u32)> {
    #[cfg(windows)]
    {
        let picks = editor::take_picks();
        picks.into_iter().filter_map(|(window, id)| WINDOWS_OF.lock().ok()?.iter().find(|(_, w)| *w == window).map(|(h, _)| (*h, id))).collect()
    }
    #[cfg(not(windows))]
    Vec::new()
}

/// Shows the editor of the copy named `handle` ([`Plugin::handle`]), titled `title`. Main thread.
pub fn open_editor(handle: u64, title: &str) -> Result<(), String> {
    #[cfg(windows)]
    let _ = editor::claim_last();
    let shown = show_editor(handle, title);
    #[cfg(windows)]
    if let (Some(window), Ok(mut list)) = (editor::claim_last(), WINDOWS_OF.lock()) {
        list.retain(|(h, w)| *h != handle && *w != window);
        list.push((handle, window));
    }
    shown
}

fn show_editor(handle: u64, title: &str) -> Result<(), String> {
    if let Some(instance) = vst3::instance(handle) {
        if !instance.has_editor() {
            return Err(format!("{} has no editor that can be shown here", instance.name));
        }
        return instance.open_editor(title);
    }
    if let Some(instance) = vst2::instance(handle) {
        if !instance.has_editor() {
            return Err(format!("{} has no editor that can be shown here", instance.name));
        }
        return instance.open_editor(title);
    }
    let instance = clap::instance(handle).ok_or_else(|| "the plugin is not loaded".to_string())?;
    if !instance.has_editor() {
        return Err(format!("{} has no editor that can be shown here", instance.name));
    }
    instance.open_editor(title)
}

/// Takes down the editor of the copy named `handle`. Main thread.
pub fn close_editor(handle: u64) {
    if let Some(instance) = vst3::instance(handle) {
        instance.close_editor();
    } else if let Some(instance) = vst2::instance(handle) {
        instance.close_editor();
    } else if let Some(instance) = clap::instance(handle) {
        instance.close_editor();
    }
}

/// Whether the editor of the copy named `handle` shows.
pub fn editor_open(handle: u64) -> bool {
    vst3::instance(handle).is_some_and(|instance| instance.editor_open()) || vst2::instance(handle).is_some_and(|instance| instance.editor_open()) || clap::instance(handle).is_some_and(|instance| instance.editor_open())
}

/// Why the copy named `handle` was stopped, when it crashed.
pub fn stopped(handle: u64) -> Option<String> {
    let code = vst3::instance(handle).and_then(|instance| instance.crash()).or_else(|| vst2::instance(handle).and_then(|instance| instance.crash())).or_else(|| clap::instance(handle).and_then(|instance| instance.crash()));
    code.map(guard::describe)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_vst3;
