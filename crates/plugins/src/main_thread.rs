//! CLAP asks that a plugin be made, set up, saved and shown on one thread, the host's main
//! thread: in the desktop app the interface's, which names itself with [`claim`] and runs what
//! other threads leave for it with [`pump`] every frame. A worker that loads a plugin (the
//! stretch worker, an offline render) hands the work over with [`run`] and waits for it. Where
//! nothing claimed the main thread (the command line, a test) the work runs where it is asked for.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send>;

static MAIN: OnceLock<ThreadId> = OnceLock::new();
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());

/// How long a copy of a plugin is left to live from when it was made. Some leave what the next copy
/// of them trips over when they are taken down sooner. (Measured with Clarity Vx DeReverb, loaded
/// again every three seconds or so: it crashed in about one load of three, and in one of fifty with
/// this wait. The fault is inside the plugin, and [`crate::guard`] is what contains it.)
const SETTLED: Duration = Duration::from_secs(10);

/// The most copies that wait at once to be let go: past them the oldest goes, for its memory.
const MOST_WAITING: usize = 32;

/// What is to be done once its time comes, first in, first out.
static LATER: Mutex<VecDeque<(Instant, Job)>> = Mutex::new(VecDeque::new());

/// How long a worker waits for the main thread to take its work before it gives up on it.
const PATIENCE: Duration = Duration::from_secs(20);

/// Names the calling thread the main thread, once for the process.
pub fn claim() {
    let _ = MAIN.set(std::thread::current().id());
}

/// Whether the calling thread may make main-thread calls into plugins.
pub fn here() -> bool {
    MAIN.get().is_none_or(|main| *main == std::thread::current().id())
}

/// Runs `f` on the main thread and hands back what it made: at once on the main thread, else
/// once the main thread [`pump`]s. `Err` when the main thread did not get to it in time.
pub fn run<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Result<R, String> {
    if here() {
        return Ok(f());
    }
    let done: Arc<(Mutex<Option<R>>, Condvar)> = Arc::new((Mutex::new(None), Condvar::new()));
    let theirs = done.clone();
    JOBS.lock().unwrap_or_else(PoisonError::into_inner).push_back(Box::new(move || {
        let out = f();
        let (slot, ready) = &*theirs;
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(out);
        ready.notify_all();
    }));
    crate::wake();
    let (slot, ready) = &*done;
    let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut guard, _) = ready.wait_timeout_while(guard, PATIENCE, |out| out.is_none()).unwrap_or_else(PoisonError::into_inner);
    guard.take().ok_or_else(|| "the interface was too busy to load the plugin".to_string())
}

/// Runs `f` on the main thread without waiting for it (letting a plugin go, say).
pub fn post(f: impl FnOnce() + Send + 'static) {
    if here() {
        return f();
    }
    JOBS.lock().unwrap_or_else(PoisonError::into_inner).push_back(Box::new(f));
    crate::wake();
}

/// Lets `copy` of a plugin, made at `made`, go on the main thread: `quiet` (its editor goes) at once,
/// itself once it has lived for [`SETTLED`]. Where there is no main thread to wait, all of it at once.
pub fn retire<T: Send + 'static>(made: Instant, copy: T, quiet: impl FnOnce(&T) + Send + 'static) {
    post(move || {
        let due = made + SETTLED;
        if MAIN.get().is_none() || due <= Instant::now() {
            return drop(copy);
        }
        quiet(&copy);
        let first = {
            let mut later = LATER.lock().unwrap_or_else(PoisonError::into_inner);
            later.push_back((due, Box::new(move || drop(copy))));
            if later.len() > MOST_WAITING { later.pop_front() } else { None }
        };
        if let Some((_, end)) = first {
            end();
        }
    });
}

/// The next of `later` that is due by `now`.
fn take_due(later: &mut VecDeque<(Instant, Job)>, now: Instant) -> Option<Job> {
    let at = later.iter().position(|(due, _)| *due <= now)?;
    later.remove(at).map(|(_, job)| job)
}

/// Runs what other threads left for the main thread, and what has come due. Only the main thread
/// calls it.
pub fn pump() {
    loop {
        let Some(job) = JOBS.lock().unwrap_or_else(PoisonError::into_inner).pop_front() else { break };
        job();
    }
    let now = Instant::now();
    loop {
        // (Taken out first: letting a plugin go may come back here for more.)
        let Some(job) = take_due(&mut LATER.lock().unwrap_or_else(PoisonError::into_inner), now) else { return };
        job();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_just_made_is_let_go_only_once_it_has_settled() {
        let (start, gone) = (Instant::now(), Arc::new(Mutex::new(Vec::new())));
        let mut later: VecDeque<(Instant, Job)> = VecDeque::new();
        for (name, due) in [("late", 10), ("soon", 3), ("next", 4)] {
            let gone = gone.clone();
            later.push_back((start + Duration::from_secs(due), Box::new(move || gone.lock().unwrap().push(name))));
        }
        let mut pass = |after: u64| {
            while let Some(job) = take_due(&mut later, start + Duration::from_secs(after)) {
                job();
            }
            gone.lock().unwrap().clone()
        };
        assert!(pass(2).is_empty());
        assert_eq!(pass(5), ["soon", "next"]);
        assert_eq!(pass(9), ["soon", "next"]);
        assert_eq!(pass(10), ["soon", "next", "late"]);
    }

    #[test]
    fn with_no_main_thread_a_copy_goes_at_once() {
        let copy = Arc::new(());
        let left = Arc::downgrade(&copy);
        retire(Instant::now(), copy, |_| {});
        assert!(left.upgrade().is_none());
    }
}
