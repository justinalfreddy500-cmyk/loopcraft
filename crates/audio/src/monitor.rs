//! Input monitoring: the live audio inputs, passed on to the output through mixer tracks, so their
//! effects, faders and meters apply. Each input has a ring of its own, and may go into any number
//! of tracks.
//!
//! Two audio callbacks meet here, the input's and the output's, and neither may wait or allocate.
//! The ring between them is a fixed row of atomics, one per sample (an `f32` kept as its bits),
//! with one count the input alone moves and one the output alone moves: no lock, no `unsafe`, and
//! nothing either side can be held up by. (A `Mutex<VecDeque>` taken with `try_lock` would drop a
//! whole block whenever the two callbacks met; this drops nothing for meeting.)
//!
//! What can be heard of it:
//! - **Latency.** Playing starts once two blocks of the output wait in the ring and then takes
//!   one a block, so one block rests there: monitoring is late by one output buffer on top of the
//!   input's and the output's own latency.
//! - **Underrun.** When the input falls behind and the ring runs dry, the rest of that block is
//!   silence (a gap) and playing waits for two blocks again.
//! - **Overflow.** When the output falls behind (two devices whose clocks drift apart, a stalled
//!   output), the input writes over the oldest sound, which is skipped (a click): the monitor
//!   never falls further behind than the ring is long ([`RING_FRAMES`]).
//! - **Outage.** What the input handed over while there was no output is let go when one opens
//!   again ([`Monitor::restart`]), or all that came after would be late by it.
//! - **Rate.** Frames are passed on as they come: the input must run at the output's rate. An
//!   output that comes back at another rate plays none of them ([`MonitorRing::set_rate`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Frames the ring holds: two of the longest buffer the audio settings offer.
pub const RING_FRAMES: usize = 16384;

/// The ring from the input's callback to the output's: stereo frames, oldest first.
pub struct MonitorRing {
    /// Interleaved samples as `f32` bits; a power of two of them, so the counts may wrap.
    slots: Vec<AtomicU32>,
    /// Samples ever written (the input's) and ever read (the output's).
    written: AtomicUsize,
    read: AtomicUsize,
    /// The rate of the input's frames in Hz (0: not said).
    rate: AtomicU32,
}

impl MonitorRing {
    pub fn new(frames: usize) -> Self {
        let slots = frames.max(1).next_power_of_two() * 2;
        MonitorRing { slots: (0..slots).map(|_| AtomicU32::new(0)).collect(), written: AtomicUsize::new(0), read: AtomicUsize::new(0), rate: AtomicU32::new(0) }
    }

    /// The input's frames are at `rate` Hz: an output at another rate does not play them.
    pub fn set_rate(&self, rate: u32) {
        self.rate.store(rate, Ordering::Relaxed);
    }

    fn slot(&self, sample: usize) -> Option<&AtomicU32> {
        self.slots.get(sample & (self.slots.len() - 1))
    }

    /// The input's: one more frame. Never waits; in a full ring it takes the oldest frame's place.
    pub fn push(&self, left: f32, right: f32) {
        let at = self.written.load(Ordering::Relaxed);
        for (n, sample) in [left, right].into_iter().enumerate() {
            if let Some(slot) = self.slot(at.wrapping_add(n)) {
                slot.store(sample.to_bits(), Ordering::Relaxed);
            }
        }
        self.written.store(at.wrapping_add(2), Ordering::Release);
    }

    /// Frames waiting to be played.
    pub fn len(&self) -> usize {
        self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Relaxed)).min(self.slots.len()) / 2
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The output's: the oldest frame, made safe to play (inside full scale, silence for what is
    /// no number). What the input has written over is passed by.
    pub fn pop(&self) -> Option<(f32, f32)> {
        (self.settle() > 0).then(|| {
            let frame = self.peek(0);
            self.advance(1);
            frame
        })
    }

    /// The output's: passes by what the input has written over, and answers how many frames wait.
    fn settle(&self) -> usize {
        let written = self.written.load(Ordering::Acquire);
        let waiting = written.wrapping_sub(self.read.load(Ordering::Relaxed));
        if waiting > self.slots.len() {
            self.read.store(written.wrapping_sub(self.slots.len()), Ordering::Relaxed);
        }
        waiting.min(self.slots.len()) / 2
    }

    /// The output's: the waiting frame `n` after the oldest, left where it is.
    fn peek(&self, n: usize) -> (f32, f32) {
        let at = self.read.load(Ordering::Relaxed).wrapping_add(n * 2);
        let sample = |at: usize| {
            let sample = self.slot(at).map_or(0.0, |slot| f32::from_bits(slot.load(Ordering::Relaxed)));
            if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 }
        };
        (sample(at), sample(at.wrapping_add(1)))
    }

    /// The output's: the oldest `frames` have been played.
    fn advance(&self, frames: usize) {
        self.read.store(self.read.load(Ordering::Relaxed).wrapping_add(frames * 2), Ordering::Relaxed);
    }

    /// The reader's, where the ring is recorded and not played: all that waits, as it came (no
    /// limit at full scale), added to `out` interleaved. What was written over is silence there, so
    /// what follows is still in its place.
    pub fn drain(&self, out: &mut Vec<f32>) {
        let (written, read) = (self.written.load(Ordering::Acquire), self.read.load(Ordering::Relaxed));
        let lost = written.wrapping_sub(read).saturating_sub(self.slots.len());
        out.extend(std::iter::repeat_n(0.0, lost));
        let from = read.wrapping_add(lost);
        let samples = (0..written.wrapping_sub(from)).filter_map(|n| self.slot(from.wrapping_add(n)));
        out.extend(samples.map(|slot| f32::from_bits(slot.load(Ordering::Relaxed))));
        self.read.store(written, Ordering::Relaxed);
    }

    /// The output's: lets go of what waits.
    pub fn clear(&self) {
        self.read.store(self.written.load(Ordering::Acquire), Ordering::Relaxed);
    }
}

/// One live input and the mixer tracks it is mixed into (the master for one that is not there).
pub struct LiveInput {
    pub ring: Arc<MonitorRing>,
    pub tracks: Vec<usize>,
    /// Two blocks have waited: the ring is being played.
    primed: bool,
    /// Its frames that go into the block being played, the same ones for each of its tracks.
    ready: usize,
    /// The frames left waiting when the last block was done: how late the ring makes the input.
    rest: usize,
}

impl LiveInput {
    pub fn new(ring: Arc<MonitorRing>, tracks: Vec<usize>) -> Self {
        LiveInput { ring, tracks, primed: false, ready: 0, rest: 0 }
    }

    /// Lets go of what waits in the ring: playing begins with what comes from now on.
    fn restart(&mut self) {
        self.ring.clear();
        (self.primed, self.ready) = (false, 0);
    }
}

/// The renderer's end of the rings.
pub(crate) struct Monitor {
    /// The ring of a host that has one input, whether it is heard or not.
    pub spare: Arc<MonitorRing>,
    inputs: Vec<LiveInput>,
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor { spare: Arc::new(MonitorRing::new(RING_FRAMES)), inputs: Vec::new() }
    }
}

impl Monitor {
    pub fn ring(&self) -> Arc<MonitorRing> {
        self.inputs.first().map_or(&self.spare, |input| &input.ring).clone()
    }

    /// Hears `inputs` from now on, and answers those it heard. What waited in a ring that was not
    /// being heard is not played.
    pub fn set(&mut self, mut inputs: Vec<LiveInput>) -> Vec<LiveInput> {
        for input in &mut inputs {
            match self.inputs.iter().find(|was| Arc::ptr_eq(&was.ring, &input.ring)) {
                Some(was) => (input.primed, input.rest) = (was.primed, was.rest),
                None => input.restart(),
            }
        }
        std::mem::replace(&mut self.inputs, inputs)
    }

    /// Every ring begins again with what comes from now on.
    pub fn restart(&mut self) {
        self.inputs.iter_mut().for_each(LiveInput::restart);
    }

    /// A block of `frames` at `rate` begins: how much of each input goes into it. This, [`Self::mix`]
    /// and [`Self::end`] allocate nothing and wait for nothing.
    pub fn begin(&mut self, frames: usize, rate: f32) {
        for input in &mut self.inputs {
            let at = input.ring.rate.load(Ordering::Relaxed);
            if at != 0 && at != rate as u32 {
                input.restart();
                continue;
            }
            let waiting = input.ring.settle();
            if !input.primed && waiting < (frames * 2).min(input.ring.slots.len() / 2) {
                input.ready = 0;
                continue;
            }
            input.ready = waiting.min(frames);
            input.primed = input.ready == frames;
        }
    }

    /// Mixer track `track`'s turn, of `inserts`: adds the inputs that go into it to `buf`, which is
    /// all else that plays into it.
    pub fn mix(&self, track: usize, inserts: usize, [left, right]: &mut [Vec<f32>; 2]) {
        let here = |at: &usize| *at == track || (track == 0 && *at >= inserts);
        for input in self.inputs.iter().filter(|input| input.tracks.iter().any(here)) {
            for (n, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate().take(input.ready) {
                let (a, b) = input.ring.peek(n);
                *l += a;
                *r += b;
            }
        }
    }

    /// The block is done: what went into it is let go.
    pub fn end(&mut self) {
        for input in &mut self.inputs {
            input.ring.advance(std::mem::take(&mut input.ready));
            input.rest = input.ring.len();
        }
    }

    /// The frames by which mixer track `track` plays its live input later than it was handed over.
    pub fn late(&self, track: usize) -> usize {
        self.inputs.iter().filter(|input| input.tracks.contains(&track)).map(|input| input.rest).max().unwrap_or(0)
    }
}
