//! The app's threads with a mixer to work out: the same sound to the bit, and how much sooner.

use std::sync::Arc;
use std::time::Instant;

use loopcraft_audio::{Crew, PlayMode, Renderer, SampleBank};
use loopcraft_plugins::crew::Threads;
use loopcraft_project::{Channel, EffectSlot, Insert, Note, PPQ, Plugin, PluginKind, Project};

/// A held chord on each of `tracks` mixer tracks, through `effects` heavy effects on each.
fn song(tracks: usize, effects: usize) -> Arc<Project> {
    let mut p = Project { tempo: 128.0, channels: Vec::new(), mixer: vec![Insert::default(); tracks + 1], ..Project::default() };
    let kinds = [PluginKind::Convolution, PluginKind::FreqShifter, PluginKind::Eq, PluginKind::Compressor];
    for n in 1..=tracks {
        let ch = p.add_channel(Channel { plugin: Plugin::new(PluginKind::TripleOsc), insert: n, volume: 0.1, ..Channel::default() }).unwrap();
        p.patterns[0].notes.insert(p.channels[ch].id, vec![Note { key: 40 + n as u8, len: 4 * PPQ, ..Note::default() }]);
        p.mixer[n].effects = (0..effects).map(|i| EffectSlot { plugin: Plugin::new(kinds[i % kinds.len()]), ..EffectSlot::default() }).collect();
    }
    Arc::new(p)
}

/// Plays `secs` of `song` in blocks of `block`: the sound, and what a block and the slowest in a
/// hundred of them take, as shares of the time they play for.
fn played(song: &Arc<Project>, crew: Option<Arc<dyn Crew>>, block: usize, secs: f64) -> (Vec<u32>, f64, f64) {
    let mut r = Renderer::new(song.clone(), Arc::new(SampleBank::new()), 48000.0);
    r.mode = PlayMode::Pattern(0);
    r.crew = crew;
    r.play();
    let (mut buf, mut all, mut took) = (vec![0.0f32; 2 * block], Vec::new(), Vec::new());
    for _ in 0..(secs * 48000.0) as usize / block {
        r.load.average = 0.9;
        let began = Instant::now();
        r.render(&mut buf);
        took.push(began.elapsed().as_secs_f64() * 48000.0 / block as f64);
        all.extend(buf.iter().map(|x| x.to_bits()));
    }
    took.drain(..took.len() / 5);
    took.sort_by(f64::total_cmp);
    (all, took.iter().sum::<f64>() / took.len() as f64, took[took.len() * 99 / 100])
}

#[test]
fn the_threads_of_the_app_play_the_same_to_the_bit() {
    let song = song(9, 4);
    let threads = Threads::start().unwrap();
    for block in [128, 512] {
        let (alone, ..) = played(&song, None, block, 2.0);
        assert!(alone.iter().any(|x| f32::from_bits(*x).abs() > 0.01));
        for _ in 0..3 {
            assert!(played(&song, Some(threads.clone()), block, 2.0).0 == alone, "blocks of {block}");
        }
    }
}

#[test]
#[ignore = "a measurement: run it alone, with --nocapture"]
fn how_much_sooner() {
    println!("a block, and the slowest in a hundred, as shares of the time they play for");
    let crews = [3, 5, 6, 7].map(|n| (n, Threads::with(n).unwrap()));
    for (tracks, effects, block) in [(4, 4, 512), (8, 4, 512), (16, 4, 512), (32, 4, 512), (16, 4, 128)] {
        let song = song(tracks, effects);
        let (_, one, worst) = played(&song, None, block, 4.0);
        let mut line = format!("{tracks:>3} tracks of {effects}, {block:>4}: alone {:>4.0}% {:>4.0}%", one * 100.0, worst * 100.0);
        for (n, crew) in &crews {
            let (_, shared, worst) = played(&song, Some(crew.clone()), block, 4.0);
            line += &format!(" | +{n}: {:>4.0}% {:>4.0}% {:.1}x", shared * 100.0, worst * 100.0, one / shared);
        }
        println!("{line}");
    }
}