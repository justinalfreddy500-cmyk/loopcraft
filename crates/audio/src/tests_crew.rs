//! A block shared out among threads ([`crew`]): the same to the bit as one that is not, whichever
//! thread does which part and in whatever order, and no less so for what goes on around it.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::bench::{bank, looping, stress};
use super::tests_hosted::{entry, project};
use super::*;
use loopcraft_project::{Channel, EffectSlot, Insert, Note as Placed, Plugin, Send as Routed};

const SR: u32 = 48000;

/// Four threads, made for each piece of work, that take its parts from the last to the first.
#[derive(Default)]
struct Backwards {
    pieces: AtomicUsize,
    most: AtomicUsize,
}

impl Crew for Backwards {
    fn run(&self, parts: usize, job: &(dyn Fn(usize) + Sync)) {
        self.pieces.fetch_add(1, Ordering::Relaxed);
        self.most.fetch_max(parts, Ordering::Relaxed);
        let left = AtomicUsize::new(parts);
        let take = || while let Ok(n) = left.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)) { job(n - 1) };
        std::thread::scope(|s| (0..4).for_each(|_| drop(s.spawn(take))));
    }
}

/// What `r` makes of `secs` in blocks of `block`, to the bit, with its meters after each block.
fn heard(r: &mut Renderer, block: usize, secs: f64) -> Vec<u32> {
    let (mut out, mut all) = (vec![0.0f32; 2 * block], Vec::new());
    for _ in 0..(secs * f64::from(SR)) as usize / block {
        // As busy as can be, whatever this computer makes of it.
        r.load.average = 0.9;
        r.render(&mut out);
        all.extend(out.iter().map(|x| x.to_bits()));
        all.extend(r.peaks.iter().flatten().chain(&r.route_peaks).filter(|x| **x != 0.0).map(|x| x.to_bits()));
    }
    all
}

/// Plays what `make` makes with and without a crew, and answers the most parts it was handed at once.
fn alike(what: &str, block: usize, secs: f64, make: impl Fn() -> Renderer) -> usize {
    let alone = heard(&mut make(), block, secs);
    let crew = Arc::new(Backwards::default());
    let mut r = make();
    r.crew = Some(crew.clone());
    let shared = heard(&mut r, block, secs);
    assert!(alone.iter().any(|x| f32::from_bits(*x).abs() > 1e-3), "{what}: it sounds");
    let first = alone.iter().zip(&shared).position(|(a, b)| a != b);
    assert!(alone.len() == shared.len() && first.is_none(), "{what}, blocks of {block}: other from {first:?} of {}", alone.len());
    assert!(crew.pieces.load(Ordering::Relaxed) > 0, "{what}: it was shared out");
    crew.most.load(Ordering::Relaxed)
}

/// The stress project, a third of its sidechains taken out so that more of its tracks are ready at
/// once, with a loop of sends closed in it (which only a file made by hand has).
fn tangled(closed: bool) -> Arc<Project> {
    let mut p = (*stress()).clone();
    for insert in p.mixer.iter_mut().step_by(3) {
        insert.sends.retain(|s| !s.sidechain);
    }
    if closed {
        p.mixer[9].sends.push(Routed { to: 5, level: 0.4, sidechain: false });
        p.mixer[5].sends.push(Routed { to: 9, level: 0.4, sidechain: false });
    }
    Arc::new(p)
}

#[test]
fn a_mixer_shared_out_sounds_the_same_to_the_bit() {
    let bank = bank();
    for (block, closed) in [(64, false), (480, true)] {
        let p = tangled(closed);
        let most = alike("the stress project", block, 1.5, || looping(&p, &bank, SR));
        assert!(most > 8, "{most} tracks at once");
    }
    let (song, tones) = super::tests_realtime::busy();
    let mut song = (*song).clone();
    song.mixer[2].effects = song.mixer[1].effects.clone();
    let song = Arc::new(song);
    alike("the busy song", 256, 3.0, || looping(&song, &tones, SR));
}

#[test]
fn a_project_with_one_of_everything_does_too() {
    let (mut p, bank) = super::tests_fuzz::everything();
    p.mixer.iter_mut().skip(1).for_each(|insert| insert.effects.push(EffectSlot { plugin: Plugin::new(PluginKind::Delay), ..EffectSlot::default() }));
    let p = Arc::new(p);
    alike("everything", 333, 1.5, || looping(&p, &bank, SR));
}

/// Six installed instruments, each on a track of its own with an installed effect that is late,
/// two of the tracks sending on to a third.
fn hosted_rack() -> Arc<Project> {
    let mut p = project();
    p.channels.clear();
    p.mixer = vec![Insert::default(); 8];
    for n in 0..6u32 {
        let id = if n % 3 == 2 { "pulse" } else { "held" };
        let ch = Channel { plugin: Plugin::of_hosted(entry(id, 500 + u64::from(n)), true), insert: 1 + n as usize, volume: 0.3, ..Channel::default() };
        let ch = p.add_channel(ch).unwrap();
        let notes = (0..16).map(|i| Placed { start: i * STEP, len: STEP / 2 + n * 3, key: 48 + n as u8, vel: 0.3 + 0.1 * n as f32, ..Placed::default() });
        p.patterns[0].notes.insert(p.channels[ch].id, notes.collect());
        let effect = if n % 2 == 0 { "late" } else { "half" };
        p.mixer[1 + n as usize].effects.push(EffectSlot { plugin: Plugin::of_hosted(entry(effect, 600 + u64::from(n)), false), ..EffectSlot::default() });
    }
    for from in [1, 2] {
        p.mixer[from].sends.push(Routed { to: 7, level: 0.5, sidechain: false });
    }
    Arc::new(p)
}

#[test]
fn installed_instruments_and_effects_shared_out_play_every_note_as_before() {
    let p = hosted_rack();
    for block in [64, 1000] {
        let most = alike("installed plugins", block, 2.0, || looping(&p, &Arc::new(SampleBank::new()), SR));
        assert_eq!(most, 6);
    }
}

#[test]
fn installed_effects_keyed_from_other_tracks_are_handed_the_same_shared_out() {
    // Three late tracks each key the effect of another: what that one puts out is its sidechain.
    let mut p = (*hosted_rack()).clone();
    for n in 1..=3 {
        p.mixer[n].to_master = false;
        p.mixer[n].sends = vec![Routed { to: n + 3, level: 0.8, sidechain: true }];
        p.mixer[n + 3].effects = vec![EffectSlot { plugin: Plugin::of_hosted(entry("keyed", 650 + n as u64), false), ..EffectSlot::default() }];
    }
    let p = Arc::new(p);
    for block in [64, 1000] {
        // The mixer's work alone: the instruments would be shared out as six parts.
        let mixer = || {
            let mut r = looping(&p, &Arc::new(SampleBank::new()), SR);
            r.spread = Spread { generators: false, mixer: true };
            r
        };
        assert_eq!(alike("keyed plugins", block, 2.0, mixer), 3, "the three keyed tracks at once");
    }
}

#[test]
fn a_live_input_and_a_take_of_a_track_are_the_same_shared_out() {
    let p = tangled(false);
    let take = |crew: Option<Arc<dyn Crew>>| {
        let mut r = looping(&p, &bank(), SR);
        let (live, ring) = (Arc::new(MonitorRing::new(RING_FRAMES)), Arc::new(MonitorRing::new(1 << 17)));
        drop(r.set_live_inputs(vec![LiveInput::new(live.clone(), vec![4, 6])]));
        drop(r.set_record_tap(Some(RecordTap { ring: ring.clone(), instance: p.mixer[4].instance, point: RecordPoint::Effects, rate: SR as f32, waits: false })));
        r.crew = crew;
        let mut all = Vec::new();
        for block in 0..150 {
            (0..256).for_each(|n| live.push(((block * 256 + n) as f32 * 0.05).sin() * 0.3, 0.1));
            all.extend(heard(&mut r, 256, 256.0 / f64::from(SR) + 1e-6));
        }
        let mut taken = Vec::new();
        ring.drain(&mut taken);
        assert!(taken.len() == 2 * 150 * 256 && taken.iter().any(|x| x.abs() > 1e-3), "{}", taken.len());
        (all, taken.iter().map(|x| x.to_bits()).collect::<Vec<_>>())
    };
    assert!(take(None) == take(Some(Arc::new(Backwards::default()))));
}

#[test]
fn a_plugin_kept_to_the_audio_thread_is_played_there_and_sounds_the_same() {
    let mut p = (*hosted_rack()).clone();
    p.channels[1].plugin = Plugin::of_hosted(loopcraft_project::Hosted { serial: true, ..entry("where", 701) }, true);
    p.mixer[4].effects.push(EffectSlot { plugin: Plugin::of_hosted(loopcraft_project::Hosted { serial: true, ..entry("where", 702) }, false), ..EffectSlot::default() });
    let p = Arc::new(p);
    alike("two kept to the audio thread", 256, 1.0, || looping(&p, &Arc::new(SampleBank::new()), SR));
    let seen = super::tests_hosted::WHERE.lock().unwrap();
    assert!(seen.iter().filter(|(_, thread)| *thread == std::thread::current().id()).count() > 100);
    assert!(seen.iter().all(|(uid, thread)| ![701, 702].contains(uid) || *thread == std::thread::current().id()));
}

#[test]
fn each_kind_of_work_is_shared_out_only_where_it_is_asked_for_and_worth_it() {
    let p = hosted_rack();
    let pieces = |spread: Spread, load: f32| {
        let (mut r, crew) = (looping(&p, &Arc::new(SampleBank::new()), SR), Arc::new(Backwards::default()));
        r.crew = Some(crew.clone());
        (r.spread, r.load.average) = (spread, load);
        r.render(&mut [0.0; 512]);
        crew.pieces.load(Ordering::Relaxed)
    };
    let (none, both) = (Spread { generators: false, mixer: false }, Spread::default());
    assert_eq!(pieces(both, 0.5), 2, "the instruments, then the tracks: no built-in one plays");
    assert_eq!(pieces(Spread { generators: true, ..none }, 0.5), 1);
    assert_eq!(pieces(Spread { mixer: true, ..none }, 0.5), 1);
    assert_eq!((pieces(none, 0.5), pieces(both, 0.01)), (0, 0));
    // Once shared out it stays so while it takes any time at all, and is not switched back and forth.
    assert!(crew::busy(true, 0.03) && !crew::busy(false, 0.03) && !crew::busy(true, 0.01));
}

#[test]
fn a_block_shared_out_allocates_nothing() {
    // Built-in instruments on two tracks beside the installed ones.
    let mut p = (*hosted_rack()).clone();
    for insert in [1, 7] {
        let ch = p.add_channel(Channel { plugin: Plugin::new(PluginKind::TripleOsc), insert, ..Channel::default() }).unwrap();
        p.patterns[0].notes.insert(p.channels[ch].id, (0..8).map(|n| Placed { start: n * PPQ / 2, ..Placed::default() }).collect());
    }
    let p = Arc::new(p);
    let mut r = looping(&p, &Arc::new(SampleBank::new()), SR);
    r.crew = Some(Arc::new(Backwards::default()));
    heard(&mut r, 512, 4.0);
    let warm = (r.load.allocations, r.held());
    heard(&mut r, 512, 4.0);
    assert_eq!((r.load.allocations, r.held()), warm);
}