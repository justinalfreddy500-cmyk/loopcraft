//! What an audio clip's menu does beyond cutting and crossfading (`clips.rs`): hears it, shows one
//! region of its sample, chops it by time or at its regions, repeats its start, gives it a sample
//! file of its own, fits it to the song's tempo, and puts a pitch corrector on its mixer track.

use std::sync::Arc;

use loopcraft_dsp::edit::{self, Edit};
use loopcraft_project::{CLIP_STRETCH, Clip, ClipSource, MAX_TICK, PPQ, PluginKind, Tick, sampler};
use serde_json::{Value, json};

use crate::arrange::clip_at;
use crate::audioedit::edit_stem;
use crate::bounce::sub;
use crate::clips::{MAX_PARTS, forwards, parts};
use crate::commands::{Command, cmd, flag, missing, no_history, num, whole};
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[
    no_history(cmd("playlist.previewClip", "Preview clip", "", "", "clip (an audio clip: what it plays of its sample, once), stop?", preview)),
    cmd("playlist.selectRegion", "Select region", "", "", "clip (an audio clip), region (0: the full sample; n: from its marker n-1 to its marker n)", select_region),
    cmd(
        "playlist.chopEvery",
        "Chop clip",
        "",
        "",
        "clip (an audio clip); beats (the length of a part) | bars | regions (true: at the sample's markers)",
        chop_every,
    ),
    cmd("playlist.repeatStart", "Repeat the clip's start", "", "", "clip (an audio clip), parts (2–64): its first 1/parts, over and over for as long as it is", repeat_start),
    cmd("playlist.uniqueSample", "Make unique as sample", "", "", "clip (an audio clip): the part it plays becomes a file and a channel of its own", unique_sample),
    cmd(
        "playlist.fitTempo",
        "Fit to tempo",
        "",
        "",
        "clip (an audio clip); bpm? | beats? (how many its sample lasts) | from? (its tempo is detected, in the octave from this one up); with none, detected; reset? (true: no tempo)",
        fit_tempo,
    ),
    cmd(
        "playlist.pitchCorrect",
        "Pitch-correct sample",
        "",
        "",
        "clip (an audio clip), plugin (as plugin.addInstalled takes): the clip's channel gets a mixer track of its own, with the plugin on it",
        pitch_correct,
    ),
];

/// The part of its sample `clip` plays, as frames.
fn played(s: &Session, i: usize, clip: &Clip) -> Result<(Arc<loopcraft_dsp::AudioBuffer>, usize, usize)> {
    let audio = s.clip_audio(clip).ok_or_else(|| not_audio(i))?;
    let frame = |tick: f64| audio.frame(tick).min(audio.span.1).round().max(0.0) as usize;
    let (from, to) = (frame(f64::from(clip.offset)), frame(f64::from(clip.offset) + f64::from(clip.len)));
    if from >= to {
        return Err(Error::BadParam(format!("clip {i} lies past the end of its sample: it plays nothing")));
    }
    Ok((audio.buf.clone(), from, to))
}

fn not_audio(i: usize) -> Error {
    Error::BadParam(format!("clip {i} is not an audio clip with a sample loaded"))
}

/// The place in the rack of the channel `clip` plays.
fn channel_of(s: &Session, i: usize, clip: &Clip) -> Result<usize> {
    let ClipSource::Audio { channel } = clip.source else { return Err(not_audio(i)) };
    s.project.channels.iter().position(|c| c.id == channel).ok_or_else(|| missing("channel", channel as usize))
}

fn preview(s: &mut Session, p: &Value) -> Result<Value> {
    if flag(p, "stop")? == Some(true) {
        s.with_renderer(|r| r.preview(None));
        return Ok(json!({"playing": false}));
    }
    let (i, clip) = clip_at(s, p)?;
    let (buf, from, to) = played(s, i, &clip)?;
    let mut part = edit::cut(&buf, from, to);
    if clip.audio.reversed {
        part = edit::apply(&part, Edit::Reverse, 0, to - from);
    }
    if clip.audio.gain != 0.0 {
        part = edit::apply(&part, Edit::Gain(clip.audio.gain), 0, to - from);
    }
    s.with_renderer(|r| r.preview(Some(Arc::new(part))));
    Ok(json!({"playing": true, "from": from, "to": to}))
}

impl Session {
    /// The frames at which the markers of the sample `clip` plays cut it into regions: in order,
    /// inside the part its sampler plays.
    pub fn clip_markers(&self, clip: &Clip) -> Vec<usize> {
        let (Some(audio), ClipSource::Audio { channel }) = (self.clip_audio(clip), &clip.source) else { return Vec::new() };
        let sample = self.project.channels.iter().find(|c| c.id == *channel).map(|c| c.plugin.sample.as_str());
        let markers = sample.and_then(|name| self.bank.markers.get(name));
        markers.map_or_else(Vec::new, |at| at.iter().copied().filter(|at| *at as f64 > audio.span.0 && (*at as f64) < audio.span.1).collect())
    }
}

fn select_region(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip) = clip_at(s, p)?;
    let region = p.get("region").and_then(whole).ok_or_else(|| Error::BadParam("'region' (0 for the full sample) is required".into()))?;
    let audio = s.clip_audio(&clip).ok_or_else(|| not_audio(i))?;
    let markers = s.clip_markers(&clip);
    // The sample's two ends and the markers between them: region n lies from one to the next.
    let bounds: Vec<f64> = std::iter::once(audio.span.0).chain(markers.iter().map(|at| *at as f64)).chain([audio.span.1]).collect();
    let (from, to) = match region.checked_sub(1) {
        None => audio.span,
        Some(n) => bounds.get(n).copied().zip(bounds.get(region).copied()).ok_or_else(|| missing("region", region))?,
    };
    let tick = |frame: f64| ((frame - audio.span.0) / audio.per_tick).round().clamp(0.0, f64::from(MAX_TICK)) as Tick;
    let (offset, len) = (tick(from), tick(to).saturating_sub(tick(from)).max(1));
    if let Some(clip) = s.edit().clips.get_mut(i) {
        (clip.offset, clip.len) = (offset, len);
        (clip.audio.fade_in, clip.audio.fade_out) = (clip.audio.fade_in.min(len), clip.audio.fade_out.min(len));
    }
    Ok(json!({"clip": i, "offset": offset, "len": len}))
}

fn chop_every(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip, audio) = forwards(s, p, "chop it")?;
    let inside = |at: &f64| *at > f64::from(clip.start) && *at < f64::from(clip.end());
    let cuts: Vec<Tick> = if flag(p, "regions")? == Some(true) {
        let at = |frame: usize| ((frame as f64 - audio.span.0) / audio.per_tick - f64::from(clip.offset)).round() + f64::from(clip.start);
        s.clip_markers(&clip).into_iter().map(at).filter(inside).map(|at| at as Tick).collect()
    } else {
        let bar = f64::from(s.project.bars().at(clip.start).len);
        let step = num(p, "beats").map(|n| n * f64::from(PPQ)).or(num(p, "bars").map(|n| n * bar));
        let step = step.filter(|step| step.is_finite() && *step >= 1.0).ok_or_else(|| Error::BadParam("'beats', 'bars' or 'regions' says where to chop".into()))?;
        if f64::from(clip.len) / step > MAX_PARTS as f64 {
            return Err(Error::BadParam(format!("that would cut the clip into more than {MAX_PARTS} parts")));
        }
        (1..=MAX_PARTS).map(|n| (n as f64 * step).round() + f64::from(clip.start)).take_while(inside).map(|at| at as Tick).collect()
    };
    if cuts.is_empty() {
        return Err(Error::BadParam("the clip has nowhere to be chopped there: it is no longer than one part".into()));
    }
    parts(s, i, cuts)
}

fn repeat_start(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip, _) = forwards(s, p, "repeat it")?;
    let count = p.get("parts").and_then(whole).filter(|n| (2..=64).contains(n)).ok_or_else(|| Error::BadParam("'parts' is 2 to 64".into()))? as u32;
    if clip.len < count {
        return Err(Error::BadParam(format!("clip {i} is too short for {count} parts")));
    }
    let edge = |n: u32| (u64::from(clip.len) * u64::from(n) / u64::from(count)) as Tick;
    let made = (0..count).map(|n| {
        let mut part = Clip { start: clip.start.saturating_add(edge(n)).min(MAX_TICK), len: (edge(n + 1) - edge(n)).max(1), ..clip.clone() };
        // The clip's fades stay at its two ends.
        part.audio.fade_in = if n == 0 { part.audio.fade_in.min(part.len) } else { 0 };
        part.audio.fade_out = if n + 1 == count { part.audio.fade_out.min(part.len) } else { 0 };
        part
    });
    let mut made = made.collect::<Vec<_>>().into_iter();
    let clips = &mut s.edit().clips;
    if let (Some(first), Some(head)) = (clips.get_mut(i), made.next()) {
        *first = head;
    }
    let from = clips.len();
    clips.extend(made);
    Ok(json!({"clips": std::iter::once(i).chain(from..clips.len()).collect::<Vec<_>>()}))
}

fn unique_sample(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip) = clip_at(s, p)?;
    if clip.audio.frozen != 0 {
        return Err(Error::BadParam("unfreeze the track before making its clip unique".into()));
    }
    let (buf, from, to) = played(s, i, &clip)?;
    // Refused before anything is written: a full rack leaves no file behind.
    crate::commands::room_in_rack(s, 1)?;
    let file = s.project.channels.get(channel_of(s, i, &clip)?).map(|c| c.plugin.sample.clone()).unwrap_or_default();
    let stem = edit_stem(&file).to_string();
    let part = edit::cut(&buf, from, to);
    let path = s.keep_wav(&part, |n| format!("{stem} part {n}.wav"))?;
    let made = match sub(s, "playlist.makeUnique", &json!({"clip": i})) {
        Ok(made) => made,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
    };
    s.add_sample(&path, part);
    let channel = s.channel;
    let project = s.edit();
    if let Some(channel) = project.channels.get_mut(channel) {
        channel.plugin.sample.clone_from(&path);
        // The file holds the part alone: all of it plays.
        for (param, value) in [(sampler::START, 0.0), (sampler::END, 1.0), (sampler::LOOP_START, 0.0), (sampler::LOOP_END, 1.0)] {
            channel.plugin.set(param, value);
        }
    }
    if let Some(clip) = project.clips.get_mut(i) {
        clip.offset = 0;
    }
    Ok(json!({"channel": made["channel"], "path": path, "frames": to - from}))
}

fn fit_tempo(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip) = clip_at(s, p)?;
    let channel = channel_of(s, i, &clip)?;
    let plugin = s.project.channels.get(channel).map(|c| &c.plugin).filter(|plugin| plugin.kind == PluginKind::Sampler).ok_or_else(|| not_audio(i))?;
    // A sampler that follows the song's tempo by itself is told its sample's; else the clip is stretched.
    let follows = plugin.get(sampler::STRETCH) >= 0.5;
    if flag(p, "reset")? == Some(true) {
        if follows && let Some(ch) = s.edit().channels.get_mut(channel) {
            ch.plugin.set(sampler::STRETCH, 0.0);
        }
        return sub(s, "playlist.clipProps", &json!({"clip": i, "reset_stretch": true}));
    }
    let audio = s.clip_audio(&clip).ok_or_else(|| not_audio(i))?;
    let secs = (audio.span.1 - audio.span.0) / f64::from(audio.buf.sample_rate.max(1));
    let song = f64::from(s.project.tempo).max(1.0);
    let given = |key: &str| num(p, key).filter(|n| n.is_finite() && *n > 0.0);
    let bpm = match (given("bpm"), given("beats").filter(|_| secs > 0.0)) {
        (Some(bpm), _) => bpm,
        (None, Some(beats)) => beats * 60.0 / secs,
        (None, None) => {
            let part = edit::cut(audio.buf, audio.span.0.max(0.0) as usize, audio.span.1.max(0.0) as usize);
            let found = loopcraft_dsp::tempo(&part).ok_or_else(|| Error::BadParam("no steady beat was found: type its tempo instead".into()))?;
            // A loop lasts whole beats: the tempo at which it does is the exact one.
            let beats = found * secs / 60.0;
            let exact = beats.round().max(1.0) * 60.0 / secs;
            let found = if (exact / found - 1.0).abs() < 0.015 { exact } else { found };
            // The octave asked for, else the one nearest to the song's tempo.
            let low = given("from").unwrap_or(song / std::f64::consts::SQRT_2);
            found * 2f64.powf((low / found).log2().ceil())
        }
    };
    let (least, most) = (10.0, 522.0);
    if !(least..=most).contains(&bpm) {
        return Err(Error::BadParam(format!("{bpm:.1} BPM is outside {least}–{most}")));
    }
    if follows {
        if let Some(ch) = s.edit().channels.get_mut(channel) {
            ch.plugin.set(sampler::TEMPO, bpm as f32);
        }
        return Ok(json!({"clip": i, "bpm": bpm, "stretch": 1.0}));
    }
    let stretch = bpm / song;
    if !(f64::from(CLIP_STRETCH.0)..=f64::from(CLIP_STRETCH.1)).contains(&stretch) {
        return Err(Error::BadParam(format!("{bpm:.1} BPM is too far from the song's {song:.1} to stretch the clip to it")));
    }
    let stretch = if (stretch - 1.0).abs() < 0.0005 { 1.0 } else { stretch };
    sub(s, "playlist.clipProps", &json!({"clip": i, "stretch": stretch}))?;
    Ok(json!({"clip": i, "bpm": bpm, "stretch": stretch}))
}

fn pitch_correct(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip) = clip_at(s, p)?;
    let channel = channel_of(s, i, &clip)?;
    let track = s.project.channels.get(channel).map_or(0, |c| c.insert);
    let shared = s.project.channels.iter().enumerate().any(|(n, c)| n != channel && c.insert == track);
    // On the master, or on a track others play through, it would correct them too.
    let insert = if track == 0 || shared {
        sub(s, "channel.routeToFree", &json!({"channel": channel}))?["insert"].as_u64().map_or(track, |n| n as usize)
    } else {
        track
    };
    let plugin = p.get("plugin").cloned().ok_or_else(|| Error::BadParam("'plugin' is required".into()))?;
    let added = sub(s, "plugin.addInstalled", &json!({"plugin": plugin, "insert": insert}))?;
    s.insert = insert;
    Ok(json!({"insert": insert, "slot": added["slot"], "uid": added["uid"]}))
}

#[cfg(test)]
mod tests {
    use loopcraft_dsp::AudioBuffer;
    use loopcraft_project::{AudioProps, PPQ};

    use super::*;

    /// A song at 120 BPM with one clip of an eight-beat click loop at `bpm`, marked at its beats 2 and 6.
    fn session(name: &str, bpm: f32) -> (Session, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("loopcraft-clipmenu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session { path: Some(dir.join("song.loopproj").to_str().unwrap().to_string()), ..Session::default() };
        s.execute("transport.tempo", &json!({"bpm": 120})).unwrap();
        let beat = (8000.0 * 60.0 / bpm) as usize;
        let wave = (0..beat * 8).map(|n| if n % beat < 200 { 0.8 - (n % beat) as f32 * 0.004 } else { 0.0 }).collect();
        s.add_marked_sample("loop.wav", AudioBuffer { sample_rate: 8000, channels: vec![wave] }, vec![beat * 2, beat * 6]);
        s.execute("channel.add", &json!({"kind": "sampler", "sample": "loop.wav"})).unwrap();
        let id = s.project.channels[s.channel].id;
        let len = (f64::from(PPQ) * 8.0 * 120.0 / f64::from(bpm)).round() as Tick;
        s.edit().clips.push(Clip { track: 0, start: 0, len, offset: 0, source: ClipSource::Audio { channel: id }, muted: false, group: 0, audio: AudioProps::default() });
        (s, dir)
    }

    #[test]
    fn a_clip_shows_a_region_of_its_sample_and_is_chopped_at_them_or_by_time() {
        let (mut s, _) = session("regions", 120.0);
        let shown = |s: &Session| (s.project.clips[0].offset, s.project.clips[0].len);
        let mut region = |n: usize| s.execute("playlist.selectRegion", &json!({"clip": 0, "region": n})).map(|_| shown(&s));
        assert_eq!(region(1).unwrap(), (0, 2 * PPQ));
        assert_eq!(region(2).unwrap(), (2 * PPQ, 4 * PPQ));
        assert_eq!(region(3).unwrap(), (6 * PPQ, 2 * PPQ));
        assert!(region(4).is_err());
        assert_eq!(region(0).unwrap(), (0, 8 * PPQ));
        let lens = |s: &Session| s.project.clips.iter().map(|c| (c.start, c.offset, c.len)).collect::<Vec<_>>();
        s.execute("playlist.chopEvery", &json!({"clip": 0, "regions": true})).unwrap();
        assert_eq!(lens(&s), [(0, 0, 2 * PPQ), (2 * PPQ, 2 * PPQ, 4 * PPQ), (6 * PPQ, 6 * PPQ, 2 * PPQ)]);
        s.execute("edit.undo", &json!({})).unwrap();
        s.execute("playlist.chopEvery", &json!({"clip": 0, "beats": 0.5})).unwrap();
        assert_eq!(s.project.clips.len(), 16);
        s.execute("edit.undo", &json!({})).unwrap();
        for bad in [json!({"clip": 0}), json!({"clip": 0, "beats": 8}), json!({"clip": 0, "beats": 0.0001}), json!({"clip": 0, "beats": -1})] {
            assert!(s.execute("playlist.chopEvery", &bad).is_err(), "{bad}");
        }
        s.execute("playlist.repeatStart", &json!({"clip": 0, "parts": 4})).unwrap();
        assert_eq!(lens(&s), [(0, 0, 2 * PPQ), (2 * PPQ, 0, 2 * PPQ), (4 * PPQ, 0, 2 * PPQ), (6 * PPQ, 0, 2 * PPQ)]);
    }

    #[test]
    fn a_part_becomes_a_sample_of_its_own_that_sounds_the_same() {
        let (mut s, dir) = session("unique", 120.0);
        s.execute("playlist.selectRegion", &json!({"clip": 0, "region": 2})).unwrap();
        let render = |s: &Session| loopcraft_audio::render_offline(s.project.clone(), s.bank(), 8000, loopcraft_audio::PlayMode::Song, 0.0);
        let before = render(&s);
        let channels = s.project.channels.len();
        let made = s.execute("playlist.uniqueSample", &json!({"clip": 0})).unwrap();
        assert_eq!((made["frames"].as_u64(), s.project.channels.len()), (Some(16000), channels + 1));
        assert!(std::path::Path::new(made["path"].as_str().unwrap()).exists());
        assert_eq!((s.project.clips[0].offset, s.project.clips[0].len), (0, 4 * PPQ));
        let after = render(&s);
        assert!(before.peak() > 0.1);
        // Past the clip's end the whole file rang on into what follows the cut: the part has nothing there.
        let apart = before.channels[0].iter().zip(&after.channels[0]).take(16000).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(apart < 1e-3, "{apart}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.project.channels.len(), channels, "one step takes it back");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_loop_is_fitted_to_the_song_at_the_tempo_detected_typed_or_none() {
        let (mut s, _) = session("tempo", 100.0);
        let out = s.execute("playlist.fitTempo", &json!({"clip": 0})).unwrap();
        assert!((out["bpm"].as_f64().unwrap() - 100.0).abs() < 0.5, "{out}");
        assert_eq!(s.project.clips[0].len, 8 * PPQ, "eight beats of the song");
        s.execute("playlist.fitTempo", &json!({"clip": 0, "reset": true})).unwrap();
        assert_eq!(s.project.clips[0].audio.stretch, 1.0);
        s.execute("playlist.fitTempo", &json!({"clip": 0, "beats": 4})).unwrap();
        assert_eq!(s.project.clips[0].len, 4 * PPQ);
        let slow = s.execute("playlist.fitTempo", &json!({"clip": 0, "from": 150})).unwrap();
        assert!((slow["bpm"].as_f64().unwrap() - 200.0).abs() < 1.0, "{slow}");
        for bad in [json!({"clip": 0, "bpm": 5}), json!({"clip": 0, "bpm": 500.1}), json!({"clip": 7})] {
            assert!(s.execute("playlist.fitTempo", &bad).is_err(), "{bad}");
        }
        s.execute("playlist.previewClip", &json!({"clip": 0})).unwrap();
        let mut block = vec![0.0f32; 2048];
        s.with_renderer(|r| r.render(&mut block));
        assert!(block.iter().any(|x| x.abs() > 0.05));
        assert_eq!(s.execute("playlist.previewClip", &json!({"stop": true})).unwrap()["playing"], false);
    }
}
