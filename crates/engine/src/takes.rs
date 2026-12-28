//! Putting one voice together from several takes.
//!
//! Loop recording leaves a stack: a clip per pass on one track, in one clip group, all muted but
//! one ([`crate::recording`]). `playlist.compTake` picks a stretch of one of them. From the first
//! pick on, the whole takes are kept aside ([`loopcraft_project::AudioProps::take`]: silent and out
//! of the lane) and what plays is clips cut from them, end to end, in the same group; so any choice
//! can be changed later, and no audio is ever written again.
//!
//! Where two pieces meet they cross over for about [`JOIN_SECS`], each playing a little past the
//! join on what its own take holds there: too short to hear as a fade, long enough not to click.
//! Two different takes cross at equal power, a take and itself in a straight line (they are the
//! same sound, and would swell).

use std::collections::BTreeMap;

use loopcraft_audio::ticks_to_secs;
use loopcraft_project::{Clip, ClipSource, FadeCurve, Project, STEP, Tick};
use serde_json::{Value, json};

use crate::arrange::{clip_at, piece, track_at};
use crate::commands::{flag, tick};
use crate::{Error, Result, Session};

/// How long two pieces cross over where they meet.
const JOIN_SECS: f64 = 0.010;

/// One take of a stack: the sampler channel that plays its file, and its clips (one, unless the
/// stack has been cut in two).
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    pub channel: u32,
    pub clips: Vec<usize>,
}

/// The takes of one recording: the clips of one group on one track.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub group: u32,
    pub track: usize,
    /// The takes in the order they were recorded.
    pub lanes: Vec<Lane>,
    /// Pieces of the takes play, and the takes themselves are kept aside.
    pub comped: bool,
}

/// A stretch of the song one take plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub clip: usize,
    pub channel: u32,
    pub from: Tick,
    pub to: Tick,
}

fn channel_of(clip: &Clip) -> Option<u32> {
    if let ClipSource::Audio { channel } = clip.source { Some(channel) } else { None }
}

/// The stacks of takes in the project. Audio clips that a group merely holds together are none:
/// takes lie over one another, and only one of them plays at a time.
pub fn stacks(project: &Project) -> Vec<Stack> {
    let mut places: BTreeMap<(u32, usize), Vec<usize>> = BTreeMap::new();
    for (i, clip) in project.clips.iter().enumerate().filter(|(_, c)| c.group != 0 && channel_of(c).is_some()) {
        places.entry((clip.group, clip.track)).or_default().push(i);
    }
    places.into_iter().filter_map(|((group, track), clips)| stack(project, group, track, clips)).collect()
}

/// The stack clip `clip` is in, if any.
pub fn stack_of(project: &Project, clip: usize) -> Option<Stack> {
    let (group, track) = project.clips.get(clip).filter(|c| c.group != 0).map(|c| (c.group, c.track))?;
    let clips = project.clips.iter().enumerate().filter(|(_, c)| c.group == group && c.track == track && channel_of(c).is_some());
    stack(project, group, track, clips.map(|(i, _)| i).collect())
}

fn stack(project: &Project, group: u32, track: usize, clips: Vec<usize>) -> Option<Stack> {
    let at = |i: &usize| project.clips.get(*i);
    // A frozen track plays one sound: its clips wait as they are.
    if clips.iter().filter_map(at).any(|c| c.audio.frozen != 0) {
        return None;
    }
    let kept: Vec<usize> = clips.iter().copied().filter(|i| at(i).is_some_and(|c| c.audio.take)).collect();
    let comped = !kept.is_empty();
    let takes = if comped { kept } else { clips };
    if !comped {
        let mut order: Vec<&Clip> = takes.iter().filter_map(at).collect();
        order.sort_by_key(|c| c.start);
        // In order of their starts, clips that overlap at all have neighbours that do.
        let over = |list: &[&Clip], same: bool| list.windows(2).any(|w| matches!(w, [a, b] if b.start < a.end() && (same || a.source != b.source)));
        if !over(&order, false) {
            return None;
        }
        order.retain(|c| !c.muted);
        if over(&order, true) {
            return None;
        }
    }
    let mut lanes: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for i in takes {
        if let Some(channel) = at(&i).and_then(channel_of) {
            lanes.entry(channel).or_default().push(i);
        }
    }
    // A later take has a later channel: ids only go up.
    let lanes: Vec<Lane> = lanes.into_iter().map(|(channel, clips)| Lane { channel, clips }).collect();
    (lanes.len() > 1 || comped).then_some(Stack { group, track, lanes, comped })
}

impl Stack {
    /// The clips that play: cut from the takes, or, while none has been cut, the take that is not muted.
    fn pieces(&self, project: &Project) -> Vec<usize> {
        let kept = || self.lanes.iter().flat_map(|lane| &lane.clips).filter_map(|i| project.clips.get(*i));
        let plays = |c: &Clip| {
            c.group == self.group
                && c.track == self.track
                && channel_of(c).is_some()
                && if self.comped { !c.audio.take && kept().any(|take| c.start < take.end() && take.start < c.end()) } else { !c.muted }
        };
        let mut found: Vec<usize> = project.clips.iter().enumerate().filter(|(_, c)| plays(c)).map(|(i, _)| i).collect();
        found.sort_by_key(|i| project.clips.get(*i).map(|c| (c.start, c.end())));
        found
    }

    /// Which take plays where, in the order of the song. Where two cross over, the one gives way to
    /// the other halfway.
    pub fn sections(&self, project: &Project) -> Vec<Section> {
        let clips: Vec<(usize, &Clip)> = self.pieces(project).into_iter().filter_map(|i| Some((i, project.clips.get(i)?))).collect();
        let halfway = |a: &Clip, b: &Clip| if b.start < a.end() { b.start + (a.end() - b.start) / 2 } else { b.start };
        let section = |(n, (i, clip)): (usize, &(usize, &Clip))| {
            let before = n.checked_sub(1).and_then(|n| clips.get(n)).filter(|(_, a)| a.end() > clip.start);
            let after = clips.get(n + 1).filter(|(_, b)| b.start < clip.end());
            let from = before.map_or(clip.start, |(_, a)| halfway(a, clip));
            let to = after.map_or(clip.end(), |(_, b)| halfway(clip, b));
            Some(Section { clip: *i, channel: channel_of(clip)?, from, to }).filter(|s| s.from < s.to)
        };
        clips.iter().enumerate().filter_map(section).collect()
    }
}

/// Whether `b` plays the same take as `a` and in step with it, so that the two are one stretch of
/// it (whatever their gains).
fn runs_on(a: &Clip, b: &Clip) -> bool {
    let sound = |c: &Clip| (c.source.clone(), c.muted, c.audio.stretch, c.audio.resample, c.audio.keep_length, c.audio.transpose, c.audio.fine);
    let began = |c: &Clip| i64::from(c.start) - i64::from(c.offset);
    sound(a) == sound(b) && began(a) == began(b)
}

/// `a` made to run to the end of `b`, which goes on with it.
fn joined(a: Clip, b: &Clip) -> Clip {
    let mut one = Clip { len: b.end().saturating_sub(a.start), ..a };
    (one.audio.fade_out, one.audio.curve_out) = (b.audio.fade_out, b.audio.curve_out);
    one
}

/// What a clip can still play past its end (ticks).
fn room(s: &Session, clip: &Clip) -> Tick {
    s.clip_audio(clip).map_or(0.0, |audio| audio.ticks() - f64::from(clip.offset) - f64::from(clip.len)).max(0.0) as Tick
}

/// Crosses `a` over into `b`, which starts where it ends: `half` ticks each side of the join, more
/// on one side where the other has no sound left. `room` is what `a` holds past its end.
fn cross(a: &mut Clip, b: &mut Clip, half: Tick, room: Tick) {
    let (most_later, most_earlier) = (room.min(b.len / 2), b.offset.min(b.start).min(a.len / 2));
    let earlier = half.max((2 * half).saturating_sub(most_later)).min(most_earlier);
    let later = (2 * half - earlier).min(most_later);
    let curve = if runs_on(a, b) { FadeCurve::Linear } else { FadeCurve::EqualPower };
    a.len += later;
    (b.start, b.offset, b.len) = (b.start - earlier, b.offset - earlier, b.len + earlier);
    // With nothing on either side to cross with, the two edges are softened.
    let fade = (later + earlier).max(1);
    (a.audio.fade_out, a.audio.curve_out) = (fade, curve);
    (b.audio.fade_in, b.audio.curve_in) = (fade, curve);
}

/// Lays `new` among the pieces that play, in place of what they play there.
fn lay(s: &Session, pieces: &mut Vec<Clip>, mut new: Clip, half: Tick) {
    let (from, to) = (new.start, new.end());
    if pieces.iter().any(|c| c.start <= from && c.end() >= to && runs_on(c, &new)) {
        return;
    }
    let (mut before, mut after, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    for clip in pieces.drain(..) {
        if clip.end() < from || clip.start > to {
            rest.push(clip);
            continue;
        }
        before.extend(piece(&clip, 0, from));
        after.extend(piece(&clip, to, Tick::MAX));
    }
    // Of two that crossed over at the very edge, the shorter is the sliver the other covers.
    let left = before.into_iter().min_by_key(|c| c.start);
    let right = after.into_iter().max_by_key(Clip::end);
    match left {
        Some(left) if left.end() < from => rest.push(left),
        Some(left) if runs_on(&left, &new) => new = joined(left, &new),
        Some(mut left) => {
            let past = room(s, &left);
            cross(&mut left, &mut new, half, past);
            rest.push(left);
        }
        None => new.audio.fade_in = new.audio.fade_in.max(if new.offset > 0 { half } else { 0 }),
    }
    match right {
        Some(right) if right.start > to => rest.push(right),
        Some(right) if runs_on(&new, &right) => new = joined(new, &right),
        Some(mut right) => {
            let past = room(s, &new);
            cross(&mut new, &mut right, half, past);
            rest.push(right);
        }
        None => new.audio.fade_out = new.audio.fade_out.max(if room(s, &new) > 0 { half } else { 0 }),
    }
    rest.push(new);
    rest.sort_by_key(|c| (c.start, c.end()));
    *pieces = rest;
}

/// Half the length two pieces cross over for, in ticks at the song's tempo.
fn half_join(project: &Project) -> Tick {
    let ticks = JOIN_SECS / 2.0 / ticks_to_secs(project, 1);
    if ticks.is_finite() { ticks.round().clamp(1.0, f64::from(STEP / 2)) as Tick } else { 1 }
}

fn not_takes(clip: usize) -> Error {
    Error::BadParam(format!("clip {clip} is not one of several takes"))
}

/// Puts `pieces` in the place of what the stack plays, and keeps its takes aside. Answers with
/// where the pieces are among the clips.
fn play(s: &mut Session, stack: &Stack, pieces: Vec<Clip>) -> Vec<usize> {
    let old = stack.pieces(&s.project);
    let kept: Vec<usize> = stack.lanes.iter().flat_map(|lane| lane.clips.iter().copied()).collect();
    let clips = &mut s.edit().clips;
    for i in &kept {
        if let Some(clip) = clips.get_mut(*i) {
            (clip.audio.take, clip.muted) = (true, true);
        }
    }
    if stack.comped {
        let mut at = 0;
        clips.retain(|_| {
            at += 1;
            !old.contains(&(at - 1))
        });
    }
    let first = clips.len();
    clips.extend(pieces);
    (first..clips.len()).collect()
}

/// Plays a stretch of one take: `start` to `end`, or, given a `tick`, the stretch between the joins
/// around it.
pub(crate) fn comp(s: &mut Session, p: &Value) -> Result<Value> {
    let (i, clip) = clip_at(s, p)?;
    let stack = stack_of(&s.project, i).ok_or_else(|| not_takes(i))?;
    let lane = channel_of(&clip).and_then(|channel| stack.lanes.iter().find(|lane| lane.channel == channel)).ok_or_else(|| not_takes(i))?;
    let take = |i: &usize| s.project.clips.get(*i);
    if stack.lanes.iter().flat_map(|lane| &lane.clips).filter_map(take).any(|c| c.audio.reversed) {
        return Err(Error::BadParam("a take plays backwards: play it forwards to use a part of it".into()));
    }
    let sections = stack.sections(&s.project);
    let half = half_join(&s.project);
    let (from, to) = match (crate::arrange::range(p)?, tick(p, "tick")) {
        (Some((from, to)), _) => {
            // Close to a join, the stretch ends at that join: no sliver of a take is left between two.
            let near = |at: Tick| {
                let joins = sections.iter().flat_map(|section| [section.from, section.to]);
                joins.min_by_key(|join| join.abs_diff(at)).filter(|join| join.abs_diff(at) < 4 * half).unwrap_or(at)
            };
            (near(from), near(to))
        }
        (None, Some(at)) => match sections.iter().find(|section| (section.from..section.to).contains(&at)) {
            Some(section) => (section.from, section.to),
            // Nothing plays there: up to what does on either side.
            None => (
                sections.iter().map(|section| section.to).filter(|to| *to <= at).max().unwrap_or(0),
                sections.iter().map(|section| section.from).filter(|from| *from > at).min().unwrap_or(Tick::MAX),
            ),
        },
        (None, None) => return Err(Error::BadParam("'start' and 'end', or a 'tick', are required".into())),
    };
    let whole = |c: &Clip| {
        let mut new = piece(c, from, to)?;
        (new.audio.take, new.muted) = (false, false);
        Some(new)
    };
    let chosen: Vec<Clip> = lane.clips.iter().filter_map(take).filter_map(whole).collect();
    if chosen.is_empty() {
        return Err(Error::BadParam(format!("the take has nothing between {from} and {to}")));
    }
    if chosen.iter().all(|new| new.len < 2 * half) {
        return Err(Error::BadParam("that part is too short: choose a longer one".into()));
    }
    let mut pieces: Vec<Clip> = stack.pieces(&s.project).into_iter().filter_map(|i| s.project.clips.get(i).cloned()).collect();
    let before = pieces.clone();
    for new in chosen {
        lay(s, &mut pieces, new, half);
    }
    // A stretch that take plays already is no edit.
    let made = if pieces == before { stack.pieces(&s.project) } else { play(s, &stack, pieces) };
    Ok(json!({"start": from, "end": to, "pieces": made}))
}

/// `playlist.useTake` and `playlist.deleteOtherTakes` for a stack whose takes are kept aside: the
/// whole of a take in the place of the pieces, or the pieces without the takes. `None` for any other clip.
pub(crate) fn pick(s: &mut Session, clip: usize, step: Option<f64>, alone: bool) -> Option<Result<Value>> {
    let stack = stack_of(&s.project, clip).filter(|stack| stack.comped)?;
    if alone {
        let group = stack.group;
        let lone = stack.pieces(&s.project).len() < 2;
        let clips = &mut s.edit().clips;
        clips.retain(|c| !(c.audio.take && c.group == group && c.track == stack.track));
        if lone {
            clips.iter_mut().filter(|c| c.group == group).for_each(|c| c.group = 0);
        }
        return Some(Ok(json!({"clip": clips.iter().rposition(|c| c.track == stack.track)})));
    }
    let at = s.project.clips.get(clip).and_then(channel_of).and_then(|channel| stack.lanes.iter().position(|lane| lane.channel == channel)).unwrap_or(0);
    let count = stack.lanes.len();
    let at = match step {
        Some(step) if step > 0.0 => (at + 1) % count,
        Some(step) if step < 0.0 => (at + count - 1) % count,
        _ => at,
    };
    let lane = stack.lanes.get(at)?;
    let mut pieces: Vec<Clip> = lane.clips.iter().filter_map(|i| s.project.clips.get(*i).cloned()).collect();
    pieces.iter_mut().for_each(|c| (c.audio.take, c.muted) = (false, false));
    let made = play(s, &stack, pieces);
    Some(Ok(json!({"clip": made.last()})))
}

/// Opens or closes the takes of a playlist track under it (one track at a time).
pub(crate) fn show(s: &mut Session, p: &Value) -> Result<Value> {
    let track = track_at(s, p)?;
    let on = flag(p, "on")?.unwrap_or(s.view.arrange.takes != Some(track));
    if on && !stacks(&s.project).iter().any(|stack| stack.track == track) {
        return Err(Error::BadParam(format!("track {track} has no takes: record it several times round a loop, with Loop record on")));
    }
    if on || s.view.arrange.takes == Some(track) {
        s.view.arrange.takes = on.then_some(track);
    }
    Ok(json!({"takes": s.view.arrange.takes}))
}

/// Lets go of takes kept aside whose pieces are all gone: with nothing left of them in the lane
/// they would stay in the song unseen.
pub(crate) fn tidy(project: &mut Project) {
    if !project.clips.iter().any(|c| c.audio.take) {
        return;
    }
    let played: Vec<(u32, usize)> = project.clips.iter().filter(|c| !c.audio.take).map(|c| (c.group, c.track)).collect();
    project.clips.retain(|c| !c.audio.take || played.contains(&(c.group, c.track)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use loopcraft_dsp::AudioBuffer;
    use loopcraft_project::sampler;

    /// A session at 120 BPM (a tick is 250 frames at 48 kHz) with three takes of 4 beats from beat 1
    /// on, on track 2: each a steady level, 0.1, 0.2 and 0.3, the last one playing.
    fn takes() -> Session {
        let mut s = Session::default();
        run(&mut s, "transport.tempo", json!({"bpm": 120}));
        for n in 0..3u32 {
            let name = format!("take{n}.wav");
            s.add_sample(&name, AudioBuffer { sample_rate: 48000, channels: vec![vec![0.1 * (n + 1) as f32; 384 * 250]] });
            run(&mut s, "channel.add", json!({"kind": "sampler", "sample": name, "name": format!("Take {}", n + 1)}));
            let channel = s.channel;
            s.edit().channels[channel].plugin.set(sampler::ONE_SHOT, 0.0);
            run(&mut s, "playlist.addClip", json!({"audio": channel, "track": 2, "start": 96}));
            let clip = s.edit().clips.last_mut().unwrap();
            (clip.group, clip.muted, clip.len) = (7, n < 2, 384);
        }
        s
    }

    fn run(s: &mut Session, id: &str, p: Value) -> Value {
        s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"))
    }

    /// The stack the session was made with, whatever copies of it there are.
    fn first(s: &Session) -> Stack {
        stacks(&s.project).into_iter().find(|stack| stack.group == 7).unwrap()
    }

    /// What plays: the take (from 0), from and to.
    fn plays(s: &Session) -> Vec<(usize, Tick, Tick)> {
        let stack = first(s);
        let lane = |channel| stack.lanes.iter().position(|lane| lane.channel == channel).unwrap();
        stack.sections(&s.project).into_iter().map(|x| (lane(x.channel), x.from, x.to)).collect()
    }

    /// The clip to name take `n` by.
    fn take(s: &Session, n: usize) -> usize {
        first(s).lanes[n].clips[0]
    }

    fn comp(s: &mut Session, n: usize, start: Tick, end: Tick) -> Value {
        let clip = take(s, n);
        run(s, "playlist.compTake", json!({"clip": clip, "start": start, "end": end}))
    }

    #[test]
    fn parts_of_several_takes_play_one_after_another_and_the_takes_stay() {
        let mut s = takes();
        assert_eq!(plays(&s), [(2, 96, 480)]);
        let steps = s.history().0.len();
        comp(&mut s, 0, 96, 200);
        assert_eq!(plays(&s), [(0, 96, 200), (2, 200, 480)]);
        assert_eq!(s.history().0.len(), steps + 1, "a pick is one undo step");
        comp(&mut s, 1, 300, 400);
        assert_eq!(plays(&s), [(0, 96, 200), (2, 200, 300), (1, 300, 400), (2, 400, 480)]);
        // The takes are whole, silent and out of the lane; the pieces cross over at the joins.
        let kept: Vec<_> = s.project.clips.iter().filter(|c| c.audio.take).map(|c| (c.start, c.len, c.muted, c.hidden())).collect();
        assert_eq!(kept, [(96, 384, true, true); 3]);
        let pieces: Vec<_> = s.project.clips.iter().filter(|c| !c.audio.take).cloned().collect();
        for pair in pieces.windows(2) {
            assert_eq!(pair[0].end() - pair[1].start, 2, "10 ms");
            assert_eq!((pair[0].audio.fade_out, pair[1].audio.fade_in), (2, 2));
            assert_eq!(pair[1].start - 96, pair[1].offset, "each take stays in time with the song");
        }
        assert_eq!((pieces[0].audio.fade_in, pieces[3].audio.fade_out), (0, 0), "the ends of the takes are as recorded");
        // Changed again, over a join: what was there gives way, and one take on both sides is one piece.
        comp(&mut s, 2, 150, 420);
        assert_eq!(plays(&s), [(0, 96, 150), (2, 150, 480)]);
        comp(&mut s, 2, 96, 150);
        assert_eq!(plays(&s), [(2, 96, 480)]);
        assert_eq!(s.project.clips.len(), 4);
        for _ in 0..4 {
            run(&mut s, "edit.undo", json!({}));
        }
        assert!(s.project.clips.len() == 3 && !stacks(&s.project)[0].comped);
    }

    #[test]
    fn a_click_takes_the_part_between_two_joins_and_a_stretch_near_a_join_ends_there() {
        let mut s = takes();
        comp(&mut s, 0, 200, 300);
        let clip = take(&s, 1);
        run(&mut s, "playlist.compTake", json!({"clip": clip, "tick": 250}));
        assert_eq!(plays(&s), [(2, 96, 200), (1, 200, 300), (2, 300, 480)]);
        let steps = s.history().0.len();
        let clip = take(&s, 1);
        run(&mut s, "playlist.compTake", json!({"clip": clip, "tick": 250}));
        assert_eq!(s.history().0.len(), steps, "what plays already is no edit");
        comp(&mut s, 0, 301, 398);
        assert_eq!(plays(&s), [(2, 96, 200), (1, 200, 300), (0, 300, 398), (2, 398, 480)]);
        // A piece taken away leaves its place to be filled.
        let gone = s.project.clips.iter().position(|c| !c.audio.take && c.start < 310 && c.end() > 390).unwrap();
        run(&mut s, "playlist.removeClips", json!({"clips": [gone], "alone": true}));
        let clip = take(&s, 1);
        run(&mut s, "playlist.compTake", json!({"clip": clip, "tick": 350}));
        assert!(plays(&s).iter().any(|x| x.0 == 1 && x.1 == 200 && x.2 > 390), "{:?}", plays(&s));
        for bad in [json!({"clip": clip}), json!({"clip": clip, "start": 0, "end": 50}), json!({"clip": clip, "start": 200, "end": 201}), json!({"clip": 99, "tick": 100})] {
            assert!(s.execute("playlist.compTake", &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn picking_the_same_places_over_and_over_does_not_wander() {
        let mut s = takes();
        for round in 0..12 {
            comp(&mut s, round % 3, 200, 300);
            comp(&mut s, (round + 1) % 3, 300, 400);
            let joins: Vec<Tick> = plays(&s).iter().flat_map(|x| [x.1, x.2]).collect();
            assert!(joins.iter().all(|at| [96, 200, 300, 400, 480].contains(at)), "{joins:?}");
        }
        assert!(s.project.clips.len() <= 3 + 4);
    }

    #[test]
    fn a_whole_take_can_be_used_again_and_the_others_can_go() {
        let mut s = takes();
        comp(&mut s, 0, 96, 200);
        let clip = take(&s, 1);
        run(&mut s, "playlist.useTake", json!({"clip": clip}));
        assert_eq!(plays(&s), [(1, 96, 480)]);
        let playing = s.project.clips.iter().position(|c| !c.audio.take).unwrap();
        run(&mut s, "playlist.useTake", json!({"clip": playing, "step": 1}));
        assert_eq!(plays(&s), [(2, 96, 480)]);
        comp(&mut s, 0, 96, 200);
        let playing = s.project.clips.iter().position(|c| !c.audio.take).unwrap();
        run(&mut s, "playlist.deleteOtherTakes", json!({"clip": playing}));
        assert!(s.project.clips.len() == 2 && s.project.clips.iter().all(|c| !c.audio.take && !c.muted));
        assert!(stacks(&s.project).is_empty(), "pieces alone are no takes");
    }

    #[test]
    fn what_acts_on_the_clip_acts_on_its_takes() {
        let mut s = takes();
        comp(&mut s, 0, 96, 200);
        let playing = |s: &Session| s.project.clips.iter().position(|c| !c.audio.take).unwrap();
        let silent = |s: &Session| s.project.clips.iter().filter(|c| c.audio.take).all(|c| c.muted);
        // Muted and heard again, the takes behind it stay silent.
        let clip = playing(&s);
        run(&mut s, "playlist.muteClips", json!({"clips": [clip]}));
        run(&mut s, "playlist.muteClips", json!({"clips": [clip]}));
        assert!(silent(&s) && s.project.clips.iter().filter(|c| !c.audio.take).all(|c| !c.muted));
        // Moved, copied and cut, each stays with its own.
        run(&mut s, "playlist.moveClips", json!({"clips": [clip], "dstart": 96, "dtrack": 1}));
        assert_eq!(plays(&s), [(0, 192, 296), (2, 296, 576)]);
        run(&mut s, "playlist.duplicateClips", json!({"clips": [clip]}));
        assert_eq!(stacks(&s.project).len(), 2);
        comp(&mut s, 1, 400, 500);
        let copy = stacks(&s.project).into_iter().find(|stack| stack.group != 7).unwrap();
        assert_eq!(copy.sections(&s.project).len(), 2, "the copy is its own");
        let clip = s.project.clips.iter().position(|c| !c.audio.take && c.group == 7).unwrap();
        run(&mut s, "playlist.split", json!({"clips": [clip], "tick": 450}));
        assert!(first(&s).lanes.iter().all(|lane| lane.clips.len() == 2) && silent(&s));
        comp(&mut s, 0, 420, 480);
        assert!(plays(&s).contains(&(0, 420, 450)) && plays(&s).contains(&(0, 450, 480)) || plays(&s).contains(&(0, 420, 480)), "{:?}", plays(&s));
        // Saved and opened again, the choices are there.
        let text = serde_json::to_string(&*s.project).unwrap();
        assert_eq!(serde_json::from_str::<Project>(&text).unwrap().clips, s.project.clips);
        // Deleted, nothing is left behind; ungrouped, the takes are clips like any other.
        let clip = s.project.clips.iter().position(|c| !c.audio.take && c.group == 7).unwrap();
        run(&mut s, "playlist.ungroup", json!({"clips": [clip]}));
        assert_eq!(stacks(&s.project).len(), 1);
        assert!(s.project.clips.iter().filter(|c| c.group == 0).all(|c| !c.audio.take));
        let group = stacks(&s.project)[0].group;
        while let Some(i) = s.project.clips.iter().position(|c| c.group == group && !c.audio.take) {
            run(&mut s, "playlist.removeClips", json!({"clips": [i], "alone": true}));
        }
        assert!(s.project.clips.iter().all(|c| c.group != group));
    }

    #[test]
    fn grouped_clips_that_are_no_takes_are_left_alone() {
        let mut s = takes();
        // Two that play over one another are a layer, not takes.
        s.edit().clips[0].muted = false;
        assert!(stacks(&s.project).is_empty() && s.execute("playlist.compTake", &json!({"clip": 0, "tick": 100})).is_err());
        assert!(s.execute("playlist.showTakes", &json!({"track": 2})).is_err());
        // One after another, they are a row of clips.
        let clips = &mut s.edit().clips;
        clips.iter_mut().zip([0, 384, 768]).for_each(|(c, at)| (c.start, c.muted) = (at, true));
        assert!(stacks(&s.project).is_empty());
    }

    #[test]
    fn the_takes_open_under_one_track_and_follow_it() {
        let mut s = takes();
        assert_eq!(run(&mut s, "playlist.showTakes", json!({"track": 2}))["takes"], 2);
        run(&mut s, "playlist.insertTrack", json!({"track": 0}));
        assert_eq!(s.view.arrange.takes, Some(3));
        assert_eq!(run(&mut s, "playlist.showTakes", json!({"track": 3}))["takes"], Value::Null);
        assert!(!s.checked("playlist.showTakes").unwrap_or(false));
    }

    /// The song's left channel, `secs` long.
    fn sound(s: &Session, secs: f64) -> Vec<f32> {
        let all = loopcraft_audio::render_offline(s.project.clone(), s.bank(), 48000, loopcraft_audio::PlayMode::Song, 0.0);
        all.channels[0].iter().copied().take((secs * 48000.0) as usize).collect()
    }

    #[test]
    fn a_join_is_heard_as_neither_a_click_nor_a_hole() {
        let mut s = takes();
        let alone = {
            let out = sound(&s, 2.5);
            out[200 * 250]
        };
        comp(&mut s, 1, 96, 288);
        let out = sound(&s, 2.5);
        let at = |tick: usize| out[tick * 250];
        // 0.2 before the join and 0.3 after it, at the level the takes have by themselves.
        let level = alone / 0.3;
        assert!((at(200) / level - 0.2).abs() < 2e-3 && (at(400) / level - 0.3).abs() < 2e-3, "{} {}", at(200) / level, at(400) / level);
        let near = &out[280 * 250..296 * 250];
        let step = near.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max) / level;
        assert!(step < 0.004, "the largest step at the join is {step}");
        let (low, high) = near.iter().fold((f32::MAX, 0.0f32), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        assert!(low / level > 0.19 && high / level < 0.3 * 1.25, "{} {}", low / level, high / level);
    }
}
