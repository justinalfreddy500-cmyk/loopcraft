//! Recording inside the mixer: a take captured at one point of a mixer track's way, as the renderer
//! plays it, for all of FL Studio's record points but the external input alone (which the host
//! captures by itself).
//!
//! The audio callback hands each block over in a ring of atomics ([`MonitorRing`]): it neither waits
//! nor allocates. Whoever records drains the ring on a thread of its own. The frames begin with the
//! first block after the tap was set and leave none out, so where the playhead stood then is where
//! the take begins, to the sample. What [`Renderer::tap_latency`] answers is how late they are.

use std::sync::Arc;

use loopcraft_project::RecordPoint;

use crate::{MonitorRing, Renderer};

/// Where a take is captured, and what it is handed over in.
pub struct RecordTap {
    pub ring: Arc<MonitorRing>,
    /// The mixer track, whichever place it moves to ([`loopcraft_project::Insert::instance`]).
    pub instance: u64,
    pub point: RecordPoint,
    /// The rate the take is captured at: an output that comes back at another adds nothing to it.
    pub rate: f32,
    /// What plays while the song still waits to start is recorded too: a live input may be what
    /// starts it, and its first sound is not to be missed.
    pub waits: bool,
}

impl RecordTap {
    pub(crate) fn hears(&self, rate: f32, waiting: bool) -> bool {
        self.rate.to_bits() == rate.to_bits() && (self.waits || !waiting)
    }

    pub(crate) fn push(&self, left: &[f32], right: &[f32], [l, r]: [f32; 2]) {
        for (a, b) in left.iter().zip(right) {
            self.ring.push(a * l, b * r);
        }
    }
}

impl Renderer {
    /// Captures at `tap` from the next block on, or no more. Answers the one it replaces, to be let
    /// go of after the renderer.
    #[must_use = "drop what was replaced after letting go of the renderer"]
    pub fn set_record_tap(&mut self, tap: Option<RecordTap>) -> Option<RecordTap> {
        std::mem::replace(&mut self.tap, tap)
    }

    /// The frames by which mixer track `insert` is late at `point`: against the playhead for what the
    /// song plays (the effects that look ahead on the way there), and for a live `input` against the
    /// moment it was handed over (its ring, and the track's own effects).
    pub fn tap_latency(&self, insert: usize, point: RecordPoint, input: bool) -> usize {
        let arrives = self.pdc.direct.get(insert).map_or(0, |hold| hold.len());
        let leaves = self.pdc.output.get(insert).copied().unwrap_or(0);
        let at = if point == RecordPoint::Mixer { arrives } else { leaves };
        if input { self.monitor.late(insert) + at.saturating_sub(arrives) } else { at }
    }
}
