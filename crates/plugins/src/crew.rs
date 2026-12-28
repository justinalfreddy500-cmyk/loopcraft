//! The threads that share a block of audio with the audio thread ([`loopcraft_audio::Crew`]), one
//! on each of several processor cores, and the real-time priority they and the audio thread have.
//!
//! [`Threads::run`] hands out the parts of one piece of work and comes back when all are done. The
//! audio thread takes parts itself, so a part never waits for a thread to wake: threads that come
//! late find less left to do. A thread that has nothing to do looks out for the next piece for a
//! moment (a block is several pieces, one after the other) and then sleeps until it is woken.
//!
//! It is here and not in the audio crate for its `unsafe`: the work borrows from the block being
//! rendered, which a thread that outlives the block may only touch while `run` waits for it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};

use loopcraft_audio::Crew;

/// How many threads help at most: past this, one block has not that many parts worth handing out.
const MOST: usize = 7;
/// How often a thread looks for the next piece before it sleeps, and the audio thread for the last
/// part to be done before it does: some tens of microseconds.
const LOOKS: usize = 1500;

type Job = dyn Fn(usize) + Sync + 'static;

/// One piece of work: what does a part, how many there are, and the next one to be taken.
struct Work {
    job: *const Job,
    parts: usize,
    next: AtomicUsize,
}

impl Work {
    /// Takes parts until none is left.
    ///
    /// # Safety
    /// `job` must still be there: whoever posted the work waits until nobody is in here.
    unsafe fn share(&self) {
        loop {
            let part = self.next.fetch_add(1, Ordering::Relaxed);
            if part >= self.parts {
                return;
            }
            // SAFETY: the caller's promise.
            unsafe { (*self.job)(part) };
        }
    }
}

/// What the threads look at to find work.
#[derive(Default)]
struct Board {
    /// The piece being worked on (null for none), and how many pieces there have been.
    work: Option<Posted>,
    count: u64,
}

/// A piece on the audio thread's stack.
#[derive(Clone, Copy)]
struct Posted(*const Work);

// SAFETY: it is followed only by a thread that was counted in while the piece was on the board,
// and `run` does not return (nor unwind) before those are counted out again ([`Clear`]).
unsafe impl Send for Posted {}

#[derive(Default)]
struct Shared {
    board: Mutex<Board>,
    posted: Condvar,
    /// The board's count, to look at without its lock.
    count: AtomicU64,
    /// How many threads are at the piece on the board: changed under the board's lock only.
    inside: AtomicUsize,
    left: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// What each thread does for as long as the program runs.
    fn serve(&self) {
        let mut seen = 0;
        loop {
            for _ in 0..LOOKS {
                if self.count.load(Ordering::Acquire) != seen {
                    break;
                }
                std::hint::spin_loop();
            }
            let board = self.posted.wait_while(lock(&self.board), |board| board.count == seen).unwrap_or_else(PoisonError::into_inner);
            seen = board.count;
            // (One that comes when the piece is done finds nothing on the board.)
            let Some(Posted(work)) = board.work else { continue };
            self.inside.fetch_add(1, Ordering::AcqRel);
            drop(board);
            // SAFETY: the piece was on the board as this thread was counted in, both under its
            // lock, so `run` waits for it to be counted out below. A part that panics is caught
            // here: the thread lives on, and is counted out all the same.
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe { (*work).share() }));
            let board = lock(&self.board);
            if self.inside.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.left.notify_all();
            }
            drop(board);
        }
    }
}

/// Takes the piece off the board and waits for the threads at it, however `run` is left.
struct Clear<'a>(&'a Shared);

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        lock(&self.0.board).work = None;
        for _ in 0..LOOKS {
            if self.0.inside.load(Ordering::Acquire) == 0 {
                break;
            }
            std::hint::spin_loop();
        }
        let board = lock(&self.0.board);
        drop(self.0.left.wait_while(board, |_| self.0.inside.load(Ordering::Acquire) != 0).unwrap_or_else(PoisonError::into_inner));
    }
}

/// The crew of the desktop app.
pub struct Threads {
    shared: Arc<Shared>,
    threads: usize,
    /// One piece at a time: a second render at once does its own work.
    turn: Mutex<()>,
}

impl Threads {
    /// Starts the threads: one for every other thread the processor runs at once, so that the
    /// interface and the rest of the computer keep some. `None` where there are not enough of them.
    pub fn start() -> Option<Arc<Threads>> {
        let at_once = std::thread::available_parallelism().map_or(1, usize::from);
        Self::with((at_once / 2).min(MOST))
    }

    /// As [`Threads::start`], with this many threads.
    pub fn with(threads: usize) -> Option<Arc<Threads>> {
        let shared = Arc::new(Shared::default());
        let started = (0..threads)
            .filter(|n| {
                let shared = shared.clone();
                let serve = move || {
                    promote();
                    shared.serve();
                };
                std::thread::Builder::new().name(format!("lc-audio-{}", n + 1)).spawn(serve).is_ok()
            })
            .count();
        (started > 0).then(|| Arc::new(Threads { shared, threads: started, turn: Mutex::new(()) }))
    }
}

impl Crew for Threads {
    fn run(&self, parts: usize, job: &(dyn Fn(usize) + Sync)) {
        let turn = match self.turn.try_lock() {
            Ok(turn) => Some(turn),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        if parts < 2 || turn.is_none() {
            return (0..parts).for_each(job);
        }
        // SAFETY: only the lifetime is dropped: `clear` below outlasts every use of the pointer.
        let job = unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const Job>(std::ptr::from_ref(job)) };
        let work = Work { job, parts, next: AtomicUsize::new(0) };
        let clear = Clear(&self.shared);
        {
            let mut board = lock(&self.shared.board);
            board.work = Some(Posted(&raw const work));
            board.count += 1;
            self.shared.count.store(board.count, Ordering::Release);
        }
        (0..(parts - 1).min(self.threads)).for_each(|_| self.shared.posted.notify_one());
        // SAFETY: `job` is borrowed for the whole call.
        unsafe { work.share() };
        drop(clear);
    }
}

/// Has the system run the calling thread as one that plays audio, ahead of ordinary work, so that a
/// computer busy with something else does not cut the sound. Whether it does. A thread that has it
/// already (an ASIO driver's own) is left as it is.
#[cfg(windows)]
pub fn promote() -> bool {
    use windows_sys::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, GetThreadPriority, SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL, ThreadPowerThrottling,
    };
    // Never slowed down to save power, as threads of a window that is out of sight may be.
    let full = THREAD_POWER_THROTTLING_STATE { Version: THREAD_POWER_THROTTLING_CURRENT_VERSION, ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED, StateMask: 0 };
    let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
    let mut index = 0;
    // SAFETY: a name that ends in zero, a number and a filled-in structure with its size, all alive for the calls; the thread handle is
    // the one that stands for the calling thread. What the first call answers is not kept: the
    // thread is an audio thread until it ends.
    unsafe {
        let thread = GetCurrentThread();
        // (An older system does without.)
        SetThreadInformation(thread, ThreadPowerThrottling, (&raw const full).cast(), size_of_val(&full) as u32);
        if GetThreadPriority(thread) >= THREAD_PRIORITY_TIME_CRITICAL || !AvSetMmThreadCharacteristicsW(task.as_ptr(), &raw mut index).is_null() {
            return true;
        }
        GetThreadPriority(thread) >= THREAD_PRIORITY_HIGHEST || SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL) != 0
    }
}

/// Elsewhere the threads keep the priority they were given.
#[cfg(not(windows))]
pub fn promote() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_is_done_once_and_by_the_time_run_returns() {
        for threads in [1, 3, MOST] {
            let crew = Threads::with(threads).unwrap();
            for round in 0..3000 {
                let parts = round % 23;
                let done: Vec<AtomicUsize> = (0..parts).map(|_| AtomicUsize::new(0)).collect();
                crew.run(parts, &|n| {
                    done[n].fetch_add(1, Ordering::Relaxed);
                });
                assert!(done.iter().all(|n| n.load(Ordering::Relaxed) == 1), "{threads} threads, round {round}");
                // (Now and then long enough for the threads to fall asleep.)
                if round % 500 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(3));
                }
            }
        }
    }

    #[test]
    fn the_work_is_shared_among_threads() {
        let crew = Threads::with(3).unwrap();
        let seen = Mutex::new(std::collections::HashSet::new());
        crew.run(4, &|_| {
            lock(&seen).insert(std::thread::current().id());
            std::thread::sleep(std::time::Duration::from_millis(40));
        });
        assert!(lock(&seen).len() > 1);
    }

    #[test]
    fn two_renders_at_once_and_a_part_that_panics_leave_the_crew_working() {
        let crew = Threads::with(3).unwrap();
        let count = AtomicUsize::new(0);
        let many = || (0..2000).for_each(|_| crew.run(5, &|_| drop(count.fetch_add(1, Ordering::Relaxed))));
        std::thread::scope(|s| {
            s.spawn(many);
            s.spawn(many);
        });
        assert_eq!(count.load(Ordering::Relaxed), 20_000);
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        for _ in 0..50 {
            let _ = catch_unwind(AssertUnwindSafe(|| crew.run(8, &|n| assert!(n != 3))));
        }
        std::panic::set_hook(hook);
        count.store(0, Ordering::Relaxed);
        crew.run(8, &|_| drop(count.fetch_add(1, Ordering::Relaxed)));
        assert_eq!(count.load(Ordering::Relaxed), 8);
    }
}
