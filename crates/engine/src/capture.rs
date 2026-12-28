//! A take captured inside the mixer ([`loopcraft_audio::RecordTap`]): at one of a mixer track's
//! record points, on its way to disk while the song plays.
//!
//! The renderer hands the frames over in a ring and waits for nobody; a thread of its own drains
//! that into the take's file ([`TakeFile`]), so neither the audio callback nor the window waits for
//! the disk. The ring holds some ten seconds: a disk that stalls longer leaves silence, not a shift.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use loopcraft_audio::{MonitorRing, RecordTap, Renderer};
use loopcraft_project::RecordPoint;

use crate::recording::TakeFile;
use crate::{Error, Result, Session};

const RING_SECS: usize = 10;
/// How often the ring is drained.
const EVERY: Duration = Duration::from_millis(20);

/// What the writing thread and the app tell each other.
#[derive(Default)]
struct Shared {
    done: AtomicBool,
    /// The loudest sample since it was last asked for, as the bits of an `f32`.
    peak: AtomicU32,
}

/// A take being captured inside the mixer. Let go, it ends, and its file goes with it.
pub struct Capture {
    renderer: Arc<Mutex<Renderer>>,
    shared: Arc<Shared>,
    writer: Option<JoinHandle<TakeFile>>,
    rate: f32,
    /// Where the playhead stood at its first frame, in ticks.
    pub start: f64,
    /// The seconds its sound is late by the way through the mixer.
    pub late: f64,
    /// A live input is in it: it is late by the devices too.
    pub input: bool,
    pub point: RecordPoint,
}

impl Session {
    /// Captures what mixer track `insert` sounds like at `point` into `file`, from now on. `input`:
    /// its live input passes through it; `waiting`: the song waits for that input to start.
    pub fn capture(&self, insert: usize, point: RecordPoint, input: bool, waiting: bool, mut file: TakeFile) -> Result<Capture> {
        let instance = self.project.mixer.get(insert).ok_or_else(|| Error::BadParam(format!("there is no mixer track {insert}")))?.instance;
        let rate = self.with_renderer(|r| r.sample_rate());
        let (ring, shared) = (Arc::new(MonitorRing::new(rate as usize * RING_SECS)), Arc::new(Shared::default()));
        let (from, told) = (ring.clone(), shared.clone());
        let write = move || {
            file.begin(2, rate as u32);
            let mut block = Vec::new();
            loop {
                // (Asked before the ring is drained: what it held when the take ended is in it.)
                let done = told.done.load(Ordering::Acquire);
                block.clear();
                from.drain(&mut block);
                let peak = block.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
                told.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
                file.write(&block);
                if done {
                    return file;
                }
                std::thread::park_timeout(EVERY);
            }
        };
        let writer = std::thread::Builder::new().name("lc-take".into()).spawn(write).map_err(|e| Error::Io(e.to_string()))?;
        let tap = RecordTap { ring, instance, point, rate, waits: input && waiting };
        // Set and the playhead read in one hold: the first frame is the playhead's.
        let (was, start, late) = self.with_renderer(|r| (r.set_record_tap(Some(tap)), r.pos_ticks(), r.tap_latency(insert, point, input)));
        drop(was);
        Ok(Capture { renderer: self.renderer.clone(), shared, writer: Some(writer), rate, start, late: late as f64 / f64::from(rate.max(1.0)), input, point })
    }
}

impl Capture {
    /// The loudest sample since this was last asked.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.shared.peak.swap(0, Ordering::Relaxed))
    }

    /// The output still runs at the rate the take is captured at.
    pub fn current(&self, rate: f32) -> bool {
        self.rate.to_bits() == rate.to_bits()
    }

    fn end(&mut self) -> Option<TakeFile> {
        let writer = self.writer.take()?;
        let was = self.renderer.lock().unwrap_or_else(PoisonError::into_inner).set_record_tap(None);
        drop(was);
        self.shared.done.store(true, Ordering::Release);
        writer.thread().unpark();
        writer.join().ok()
    }

    /// Ends the take: its file, finished but for its head.
    pub fn stop(mut self) -> std::result::Result<TakeFile, String> {
        self.end().ok_or_else(|| "the take could not be written".into())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        drop(self.end());
    }
}

#[cfg(test)]
mod tests {
    use loopcraft_project::{Project, TrackInput};
    use serde_json::{Value, json};

    use super::*;
    use crate::recording::{Take, record_point, recorded_inside};

    fn session(name: &str) -> (Session, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("loopcraft-capture-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Session { path: Some(dir.join("song.loopproj").to_str().unwrap().to_string()), ..Session::default() }, dir)
    }

    fn run(s: &mut Session, id: &str, p: Value) -> Value {
        s.execute(id, &p).unwrap()
    }

    /// Plays `blocks` blocks of 512 frames, `level` coming in on `input` a block ahead of each.
    fn play(s: &mut Session, blocks: usize, input: Option<(TrackInput, f32)>) {
        let ring = input.map(|(input, level)| (s.monitor_ring(input), level));
        let mut out = [0.0f32; 1024];
        for _ in 0..blocks {
            if let Some((ring, level)) = &ring {
                (0..512).for_each(|_| ring.push(*level, *level));
            }
            s.with_renderer(|r| r.render(&mut out));
        }
    }

    #[test]
    fn a_track_says_where_it_is_recorded_from_and_that_is_saved_and_undone() {
        let (mut s, _) = session("points");
        let of = |s: &Session, insert| record_point(&s.project, s.view.arrange.armed, insert);
        // With no input after the equalizer; given one, the input alone, as FL Studio has it.
        assert_eq!(of(&s, 2), RecordPoint::Eq);
        run(&mut s, "playlist.track", json!({"track": 0, "insert": 2}));
        assert_eq!(of(&s, 2), RecordPoint::Eq);
        run(&mut s, "playlist.trackInput", json!({"insert": 2, "channel": 1}));
        assert_eq!((of(&s, 2), recorded_inside(&s.project, 0)), (RecordPoint::External, None));
        for (id, point) in [("mixer", RecordPoint::Mixer), ("effects", RecordPoint::Effects), ("eq", RecordPoint::Eq), ("level", RecordPoint::Level), ("track", RecordPoint::Track)] {
            assert_eq!(run(&mut s, "mixer.record", json!({"insert": 2, "point": id}))["point"], id);
            assert_eq!((of(&s, 2), recorded_inside(&s.project, 0)), (point, Some((2, point))));
        }
        let kept: Project = serde_json::from_str(&serde_json::to_string(&*s.project).unwrap()).unwrap();
        assert_eq!((kept.mixer[2].record, kept.mixer[1].record), (Some(RecordPoint::Track), None));
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(of(&s, 2), RecordPoint::Level);
        // Its input taken away, a track that recorded that records its own sound; given one, that again.
        run(&mut s, "mixer.record", json!({"insert": 2, "point": "external"}));
        run(&mut s, "playlist.trackInput", json!({"insert": 2, "none": true}));
        assert_eq!((of(&s, 2), s.project.tracks[0].input), (RecordPoint::Eq, None));
        run(&mut s, "playlist.armTrack", json!({"track": 0, "on": true}));
        assert_eq!(recorded_inside(&s.project, 0), Some((2, RecordPoint::Eq)), "armed too");
        run(&mut s, "mixer.record", json!({"insert": 2, "point": "effects"}));
        run(&mut s, "playlist.trackInput", json!({"insert": 2, "channel": 0}));
        assert_eq!(of(&s, 2), RecordPoint::External);
        // Another input for the one it has leaves the point as it is.
        run(&mut s, "mixer.record", json!({"insert": 2, "point": "effects"}));
        run(&mut s, "playlist.trackInput", json!({"insert": 2, "channel": 1}));
        assert_eq!(of(&s, 2), RecordPoint::Effects);
        for wrong in [json!({"insert": 0, "point": "eq"}), json!({"insert": 1, "point": "loud"}), json!({"insert": 1}), json!({"insert": 9999, "point": "eq"})] {
            assert!(s.execute("mixer.record", &wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn recorded_from_inside_the_mixer_the_input_passes_through_the_track_even_with_the_monitor_off() {
        let (mut s, _) = session("live");
        s.record_audio = true;
        let voice = TrackInput { channel: 0, stereo: false };
        run(&mut s, "playlist.track", json!({"track": 0, "insert": 1}));
        run(&mut s, "playlist.trackInput", json!({"track": 0, "channel": 0}));
        run(&mut s, "mixer.monitor", json!({"insert": 1, "mode": "off"}));
        assert_eq!(s.live_inputs(), []);
        run(&mut s, "mixer.record", json!({"insert": 1, "point": "effects"}));
        assert_eq!(s.live_inputs(), [(1, voice)], "armed or not");
        // With no input of its own it is the track's sound that is recorded, not the preferences' input.
        run(&mut s, "playlist.trackInput", json!({"track": 0, "none": true}));
        run(&mut s, "playlist.armTrack", json!({"track": 0, "on": true}));
        run(&mut s, "mixer.monitor", json!({"insert": 1, "mode": "armed"}));
        assert_eq!(s.live_inputs(), []);
        // Nor with the input asked for: none is picked, so there is none.
        run(&mut s, "mixer.record", json!({"insert": 1, "point": "external"}));
        assert_eq!((s.live_inputs(), recorded_inside(&s.project, 0)), (Vec::new(), Some((1, RecordPoint::Eq))));
    }

    #[test]
    fn a_capture_is_the_track_at_its_point_and_its_clip_does_not_pass_the_effects_again() {
        let (mut s, dir) = session("take");
        let voice = TrackInput { channel: 0, stereo: false };
        s.record_audio = true;
        s.song_mode = true;
        run(&mut s, "playlist.track", json!({"track": 0, "insert": 1}));
        run(&mut s, "playlist.trackInput", json!({"track": 0, "channel": 0}));
        run(&mut s, "playlist.armTrack", json!({"track": 0, "on": true}));
        run(&mut s, "mixer.set", json!({"insert": 1, "volume": 0.5}));
        for (id, point, level) in [("mixer", RecordPoint::Mixer, 0.25), ("level", RecordPoint::Level, 0.125)] {
            run(&mut s, "mixer.record", json!({"insert": 1, "point": id}));
            play(&mut s, 4, Some((voice, 0.25)));
            let capture = s.capture(1, point, true, false, s.take_file().unwrap()).unwrap();
            assert!((capture.late - 512.0 / 48000.0).abs() < 1e-9 && capture.current(48000.0) && !capture.current(44100.0));
            play(&mut s, 20, Some((voice, 0.25)));
            let mut file = capture.stop().unwrap();
            let audio = file.read().unwrap();
            assert_eq!((audio.channels.len(), audio.frames(), audio.sample_rate), (2, 20 * 512, 48000), "every frame, and no more");
            assert!(audio.channels.iter().flatten().all(|x| (x - level).abs() < 1e-6), "{id}: {}", audio.channels[0][0]);
            // After the stop the renderer captures nothing more.
            play(&mut s, 2, Some((voice, 0.25)));
            let out = s.commit_take(audio, 0, &Take { inside: true, ..Take::default() }).unwrap();
            assert_eq!(s.project.channels.last().unwrap().insert, 0, "{id}");
            run(&mut s, "playlist.removeClips", json!({"clips": [out["clip"]]}));
        }
        // Let go, it leaves nothing behind.
        let file = s.take_file().unwrap();
        let path = file.path().to_path_buf();
        let capture = s.capture(1, RecordPoint::Track, true, false, file).unwrap();
        play(&mut s, 4, Some((voice, 0.25)));
        std::thread::sleep(Duration::from_millis(60));
        assert!(path.exists() && capture.level() > 0.1);
        drop(capture);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
