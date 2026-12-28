//! A block shared out among processor cores.
//!
//! What a block spends its time on is the voices of the built-in instruments, other makers' plugins
//! and the effect chains of the mixer tracks. The voices that play into one mixer track do not hear
//! those of another, the installed instruments of a rack do not hear each other, and neither do mixer
//! tracks that are ready at the same time (all that sends to them has been mixed), so each of those can
//! be worked out on a core of its own. What they make is put together afterwards by the audio thread,
//! in the order it always was: a block comes out the same to the bit, however many cores made it
//! and whichever was done first.
//!
//! The threads are the host's ([`Crew`]): this crate starts none, and without a crew (the web, an
//! offline render) everything is worked out where it is asked for, as it is for a song that
//! takes so little time that waking threads would cost more than they save ([`BUSY`]).
//!
//! shortcut: the voices of built-in instruments that play into the same mixer track are played one
//! after the other, as adding them up in another order would round differently. Give each channel
//! a buffer of its own if a song that plays everything into one track ever runs out of time.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use loopcraft_project::Channel;

use crate::MAX_VOICES;
use crate::fx::FxChain;
use crate::hosted::{self, Hosts, Note, Sent, Transport};

/// Threads that do the parts of one piece of work at once.
pub trait Crew: Send + Sync {
    /// Calls `job` once for each number below `parts`, on any threads, and returns when all of
    /// them are done. The calling thread is the audio thread: it takes parts too, allocates
    /// nothing and waits only for parts that were begun.
    fn run(&self, parts: usize, job: &(dyn Fn(usize) + Sync));
}

static CREW: OnceLock<Arc<dyn Crew>> = OnceLock::new();

/// Sets the crew of the app, for what plays live ([`crew`]). The first one stays.
pub fn set_crew(crew: Arc<dyn Crew>) {
    let _ = CREW.set(crew);
}

/// The crew the host has set, if it has any.
pub fn crew() -> Option<Arc<dyn Crew>> {
    CREW.get().cloned()
}

/// What a slot lent to the threads holds, now that none of them is at it. (One whose part
/// panicked is no worse than a glitched block.)
pub(crate) fn own<T>(slot: &mut Mutex<T>) -> &mut T {
    slot.get_mut().unwrap_or_else(PoisonError::into_inner)
}

/// Calls `job` with each of `slots`, shared out by `crew` when there is one and more than one slot.
pub(crate) fn each<T: Send>(crew: Option<&dyn Crew>, slots: &[Mutex<T>], job: impl Fn(&mut T) + Sync) {
    let part = |n: usize| {
        if let Some(slot) = slots.get(n) {
            // Never waited for: each slot is one part's.
            job(&mut slot.lock().unwrap_or_else(PoisonError::into_inner));
        }
    };
    match crew.filter(|_| slots.len() > 1) {
        Some(crew) => crew.run(slots.len(), &part),
        None => (0..slots.len()).for_each(part),
    }
}

/// Which of its work a renderer that has a crew shares out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spread {
    /// The instruments of the channel rack, built in and installed.
    pub generators: bool,
    /// The effects of the mixer tracks.
    pub mixer: bool,
}

impl Default for Spread {
    fn default() -> Self {
        Spread { generators: true, mixer: true }
    }
}

/// The part of a block's time ([`crate::Load::average`]) from which it is shared out, and the
/// lower one under which it no longer is: between them it goes on as it was.
const BUSY: (f32, f32) = (0.08, 0.015);

/// Whether blocks that take `load` of their time are shared out, after ones that were (`was`) or not.
pub(crate) fn busy(was: bool, load: f32) -> bool {
    load > if was { BUSY.1 } else { BUSY.0 }
}

/// Whether `plugin` is played on the audio thread alone ([`loopcraft_project::Hosted::serial`]).
pub(crate) fn serial(plugin: &loopcraft_project::Plugin) -> bool {
    plugin.hosted.as_deref().is_some_and(|hosted| hosted.serial)
}

/// A mixer track on its way through a thread: its own of the block's scratch, moved in and out.
#[derive(Default)]
pub(crate) struct Strip {
    pub track: usize,
    pub buf: [Vec<f32>; 2],
    pub fx: FxChain,
    pub peak: [f32; 2],
    /// Its effect chain had to be made for want of having been staged.
    pub made: bool,
    /// The first of the voices that play into it ([`by_track`]).
    first: usize,
}

/// The fewest frames of a block worth sharing voices out for: a stretch between two notes that start
/// close together is played at once.
pub(crate) const STRETCH: usize = 32;
/// No voice, and no track.
const NONE: usize = usize::MAX;

/// Plays `voices` with `play`, each into the buffer of `bufs` that `track` says, those of one track in
/// their order on one thread. Answers which of them are over; `None` when they were not
/// played, as there is nothing to share out: all of them play into one track. `strips` has a slot
/// for each buffer; `place` is scratch with room for as many. Nothing is allocated.
pub(crate) fn by_track<V: Send>(
    crew: &dyn Crew,
    voices: &mut [V],
    bufs: &mut [[Vec<f32>; 2]],
    strips: &mut [Mutex<Strip>],
    place: &mut Vec<usize>,
    track: impl Fn(&V) -> usize,
    play: impl Fn(&mut V, &mut [Vec<f32>; 2]) -> bool + Sync,
) -> Option<[bool; MAX_VOICES]> {
    place.clear();
    place.resize(bufs.len(), NONE);
    let mut tracks = 0;
    for voice in voices.iter() {
        let at = place.get_mut(track(voice))?;
        if *at == NONE {
            *at = tracks;
            tracks += 1;
        }
    }
    if tracks < 2 || tracks > strips.len() || voices.len() > MAX_VOICES {
        return None;
    }
    // Each voice with the next one of its track, from the last to the first, so that a track's
    // slot is left with its first.
    let slots: [Mutex<Option<(&mut V, usize, bool)>>; MAX_VOICES] = std::array::from_fn(|_| Mutex::new(None));
    for strip in strips.iter_mut().take(tracks) {
        own(strip).first = NONE;
    }
    for (n, voice) in voices.iter_mut().enumerate().rev() {
        let track = track(voice);
        let (Some(at), Some(slot)) = (place.get(track), slots.get(n)) else { continue };
        let Some(strip) = strips.get_mut(*at).map(own) else { continue };
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((voice, strip.first, false));
        (strip.first, strip.track) = (n, track);
    }
    let lend = |strips: &mut [Mutex<Strip>], bufs: &mut [[Vec<f32>; 2]]| {
        for strip in strips.iter_mut().take(tracks).map(own) {
            if let Some(buf) = bufs.get_mut(strip.track) {
                std::mem::swap(&mut strip.buf, buf);
            }
        }
    };
    lend(strips, bufs);
    each(Some(crew), strips.get(..tracks).unwrap_or_default(), |strip| {
        let mut next = strip.first;
        while let Some(slot) = slots.get(next) {
            let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            let Some((voice, after, over)) = slot.as_mut() else { break };
            *over = !play(voice, &mut strip.buf);
            next = *after;
        }
    });
    lend(strips, bufs);
    Some(slots.map(|slot| slot.into_inner().unwrap_or_else(PoisonError::into_inner).is_some_and(|(.., over)| over)))
}

/// How an installed instrument's block went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Turn {
    /// There is no copy of it to play.
    #[default]
    Unloaded,
    /// Something else held its copy: it plays the block's notes with the next one.
    Held,
    Sounded,
}

/// The block of one installed instrument: the notes it is handed and what it makes of them.
#[derive(Default)]
pub(crate) struct Player {
    /// Its place in the channel rack, and whether it keeps to the audio thread ([`serial`]).
    pub channel: usize,
    pub serial: bool,
    pub notes: Vec<Note>,
    pub out: [Vec<f32>; 2],
    pub played: Turn,
}

impl Player {
    pub fn with_room(notes: usize, frames: usize) -> Player {
        Player { notes: Vec::with_capacity(notes), out: [Vec::with_capacity(frames), Vec::with_capacity(frames)], ..Player::default() }
    }

    /// The capacity of what it holds.
    pub fn held(&self) -> usize {
        self.notes.capacity() + self.out.iter().map(Vec::capacity).sum::<usize>()
    }

    /// Plays the block: what automation sends it, then its notes, in blocks no longer than a
    /// plugin is told to expect, each with its own notes and where the song is at its start.
    pub fn play(&mut self, channels: &[Channel], hosts: &Hosts, sent: &Sent, transports: &[(usize, Transport)], still: &Transport, frames: usize) {
        self.played = Turn::Unloaded;
        let Some(entry) = channels.get(self.channel).and_then(|ch| ch.plugin.hosted.as_deref()) else { return };
        let Some(copy) = hosts.get(entry.uid) else { return };
        let Some(mut plugin) = hosted::play(copy) else {
            self.played = Turn::Held;
            return;
        };
        // (Only for the plugin they were meant for: not to one the channel named before under the
        // same uid, which plays on until the new one is loaded.)
        let sent = if hosts.plays(entry) { sent.of(entry.uid) } else { &[] };
        if !sent.is_empty() {
            plugin.automate(sent);
        }
        let [l, r] = &mut self.out;
        for side in [&mut *l, &mut *r] {
            side.clear();
            side.resize(frames, 0.0);
        }
        for (start, end, transport) in hosted::parts(transports, frames, still) {
            let (from, to) = (start as u32, end as u32);
            let first = self.notes.partition_point(|n| n.at < from);
            let count = self.notes.get(first..).map_or(0, |rest| rest.partition_point(|n| n.at < to));
            for n in self.notes.iter_mut().skip(first).take(count) {
                n.at -= from;
            }
            let (Some(bl), Some(br), Some(notes)) = (l.get_mut(start..end), r.get_mut(start..end), self.notes.get(first..first + count)) else {
                break;
            };
            plugin.process(notes, transport, bl, br);
        }
        self.played = Turn::Sounded;
    }
}