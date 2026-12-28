//! Recording inside the mixer: each point hears what it says, muted or not, with the live input and
//! without, to the sample, and capturing allocates nothing.

use super::*;
use loopcraft_project::{EffectSlot, Plugin, PluginKind};

const BLOCK: usize = 256;

/// A renderer that plays nothing, its mixer track 1 with a delay, the low band boosted, half level.
fn strip(change: impl FnOnce(&mut Project)) -> Renderer {
    let mut p = Project::default();
    p.mixer[1].effects = vec![EffectSlot { plugin: Plugin::new(PluginKind::Delay), ..EffectSlot::default() }];
    (p.mixer[1].eq, p.mixer[1].volume) = ([12.0, 0.0, 0.0], 0.5);
    change(&mut p);
    let mut r = Renderer::new(Arc::new(p), Arc::new(SampleBank::new()), 48000.0);
    r.set_monitor(Some(1));
    r
}

fn tap(r: &mut Renderer, point: RecordPoint, waits: bool) -> Arc<MonitorRing> {
    let ring = Arc::new(MonitorRing::new(1 << 17));
    let instance = r.project.mixer[1].instance;
    drop(r.set_record_tap(Some(RecordTap { ring: ring.clone(), instance, point, rate: 48000.0, waits })));
    ring
}

/// Plays `blocks` blocks of a click every `every` frames through track 1, and answers the left side
/// of what the tap took.
fn taken(r: &mut Renderer, ring: &MonitorRing, blocks: usize, input: impl Fn(usize) -> f32) -> Vec<f32> {
    let (live, mut buf, mut out) = (r.monitor_ring(), [0.0f32; BLOCK * 2], Vec::new());
    for frame in 0..blocks * BLOCK {
        let level = input(frame);
        live.push(level, level);
        if frame % BLOCK == BLOCK - 1 {
            r.render(&mut buf);
        }
    }
    ring.drain(&mut out);
    out.as_chunks::<2>().0.iter().map(|f| f[0]).collect()
}

fn peak(audio: &[f32]) -> f32 {
    audio.iter().fold(0.0, |peak, s| peak.max(s.abs()))
}

#[test]
fn each_point_hears_the_track_as_far_as_it_has_come() {
    let click = |frame: usize| if frame == 10 { 0.8 } else { 0.0 };
    let run = |point, change: fn(&mut Project)| {
        let mut r = strip(change);
        let ring = tap(&mut r, point, false);
        let out = taken(&mut r, &ring, 300, click);
        assert_eq!(out.len(), 300 * BLOCK, "every frame from the first block on");
        out
    };
    let at = BLOCK + 10;
    // Ahead of the effects: the input as it came, a block late in its ring, and no echo.
    let mixer = run(RecordPoint::Mixer, |_| {});
    let heard: Vec<(usize, f32)> = mixer.iter().copied().enumerate().filter(|(_, s)| *s != 0.0).take(8).collect();
    assert_eq!(heard, [(at, 0.8)]);
    // After them: its echoes too. After the equalizer: the low end that adds.
    let effects = run(RecordPoint::Effects, |_| {});
    assert!(peak(&effects[at + 1..]) > 1e-3);
    let eq = run(RecordPoint::Eq, |_| {});
    assert!(peak(&effects) > 0.0 && eq.iter().zip(&effects).any(|(a, b)| (a - b).abs() > 1e-3));
    // After the level: half of it, and the same from the track, unless that is muted.
    let half = |out: &[f32], of: &[f32]| out.iter().zip(of).all(|(a, b)| (a - b * 0.5).abs() < 1e-6);
    let (level, track) = (run(RecordPoint::Level, |_| {}), run(RecordPoint::Track, |_| {}));
    assert!(half(&level, &eq) && level == track);
    assert_eq!(run(RecordPoint::Level, |p| p.mixer[1].muted = true), level, "ahead of the mute");
    assert_eq!(peak(&run(RecordPoint::Track, |p| p.mixer[1].muted = true)), 0.0);
}

#[test]
fn a_tap_follows_its_track_waits_with_the_song_and_ends_with_the_rate() {
    let mut r = strip(|_| {});
    let ring = tap(&mut r, RecordPoint::Mixer, false);
    assert_eq!(peak(&taken(&mut r, &ring, 4, |_| 0.25)), 0.25);
    assert_eq!((r.tap_latency(1, RecordPoint::Mixer, true), r.tap_latency(1, RecordPoint::Track, false)), (BLOCK, 0), "a block rests in the ring");
    // The track moves to another place: it is still the one recorded.
    let mut moved = (*r.project).clone();
    moved.mixer.swap(1, 2);
    r.set_project(Arc::new(moved));
    r.set_monitor(Some(2));
    assert_eq!(peak(&taken(&mut r, &ring, 4, |_| 0.25)), 0.25);
    r.set_monitor(Some(1));
    taken(&mut r, &ring, 4, |_| 0.25);
    assert_eq!(peak(&taken(&mut r, &ring, 4, |_| 0.25)), 0.0, "nor what plays where it was");
    // While the song waits to start only a tap that waits for an input goes on.
    r.lead = Some(f64::INFINITY);
    assert!(taken(&mut r, &ring, 4, |_| 0.25).is_empty());
    let waits = tap(&mut r, RecordPoint::Mixer, true);
    assert_eq!(taken(&mut r, &waits, 4, |_| 0.25).len(), 4 * BLOCK);
    r.lead = None;
    // An output at another rate adds nothing.
    r.set_sample_rate(44100.0);
    assert!(taken(&mut r, &waits, 4, |_| 0.25).is_empty());
    assert!(r.set_record_tap(None).is_some());
}

#[test]
fn a_ring_drained_late_keeps_its_place_and_capturing_allocates_nothing() {
    // Twenty frames into room for eight: silence for the twelve written over, louder than full scale as it came.
    let (ring, mut out) = (MonitorRing::new(8), Vec::new());
    (0..20).for_each(|n| ring.push(n as f32, -1.0));
    ring.drain(&mut out);
    let left: Vec<f32> = out.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    assert_eq!(left, [vec![0.0; 12], (12..20).map(|n| n as f32).collect()].concat());
    ring.drain(&mut out);
    assert_eq!(out.len(), 40, "drained, nothing is left");

    let mut r = strip(|_| {});
    let ring = tap(&mut r, RecordPoint::Level, false);
    taken(&mut r, &ring, 64, |frame| (frame as f32 * 0.05).sin() * 0.5);
    let warm = (r.load.allocations, r.held());
    assert!(peak(&taken(&mut r, &ring, 128, |frame| (frame as f32 * 0.05).sin() * 0.5)) > 0.1);
    assert_eq!((r.load.allocations, r.held()), warm);
}
