//! What is done to a whole sample before it plays: its offset, level, polarity and sides put
//! right, faded, driven, coloured and given room, all at once and once and for all. The copy is
//! as long as the sample, so places in the one are places in the other. It walks the sample from
//! end to end and allocates: make the copy beforehand, never while the audio waits for it.

use crate::{AudioBuffer, Biquad, BiquadKind, Reverb, Svf, db_to_gain, svf_g};

/// How a sample is treated. As it comes ([`Treatment::default`]) nothing is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Treatment {
    /// Takes out what the sample is off its zero line by.
    pub centre: bool,
    /// Brings the loudest sample to full scale.
    pub normalize: bool,
    /// Turns the wave upside down.
    pub invert: bool,
    /// Moves the sound from the left to the right along the sample.
    pub sweep: bool,
    /// Exchanges the left and the right.
    pub swap: bool,
    /// The part of `span` that fades in, and the part that fades out: 0 to 1.
    pub fades: (f32, f32),
    /// The part of the sample the fades and the trim work in, as fractions of it.
    pub span: (f32, f32),
    /// Silences the ends that stay below a level: 0 leaves them, 1 takes all under -12 dB.
    pub trim: f32,
    /// Drives the sample into a soft ceiling, 0 to 1.
    pub boost: f32,
    /// Cuts the peaks off and brings the rest up, 0 to 1.
    pub clip: f32,
    /// Tilts the tone: -1 bass, 1 treble.
    pub tilt: f32,
    /// How much of the sound is ring modulated, and at what frequency in Hz.
    pub ring: (f32, f32),
    /// A low-pass: its frequency from 20 Hz (0) to open (1), and its resonance, 0 to 1.
    pub filter: (f32, f32),
    /// A reverb: its level, 0 to 1, and whether its room is the large one.
    pub reverb: (f32, bool),
    /// Holds one side back: -1 the left, 1 the right, by up to [`HAAS_SECS`].
    pub apart: f32,
    /// Bends the pitch at the start: 1 falls into the pitch from [`BEND_OCTAVES`] above, -1 rises to it.
    pub bend: f32,
}

/// The most one side is held back by.
const HAAS_SECS: f32 = 0.03;
/// How far off its pitch a bent sample starts, and how long it takes to get most of the way back.
const BEND_OCTAVES: f64 = 2.0;
const BEND_SECS: f64 = 0.06;
/// The least a sample is loud to be brought up: under it there is nothing but rounding.
const SILENCE: f32 = 1e-6;

impl Default for Treatment {
    fn default() -> Self {
        Treatment {
            centre: false,
            normalize: false,
            invert: false,
            sweep: false,
            swap: false,
            fades: (0.0, 0.0),
            span: (0.0, 1.0),
            trim: 0.0,
            boost: 0.0,
            clip: 0.0,
            tilt: 0.0,
            ring: (0.0, 440.0),
            filter: (1.0, 0.0),
            reverb: (0.0, false),
            apart: 0.0,
            bend: 0.0,
        }
    }
}

impl Treatment {
    /// Whether the treatment leaves a sample as it is. What only says how something that is off
    /// would sound (the ring's frequency, the room's size, the span nothing is faded in) counts for nothing.
    pub fn is_neutral(&self) -> bool {
        self.settled() == Treatment::default()
    }

    /// The treatment with everything that is off as it comes: two that sound alike are then equal.
    pub fn settled(self) -> Treatment {
        let plain = Treatment::default();
        let ends = self.fades != plain.fades || self.trim > 0.0;
        Treatment {
            span: if ends { self.span } else { plain.span },
            ring: if self.ring.0 > 0.0 { self.ring } else { plain.ring },
            // An open low-pass has nothing to resonate at.
            filter: if self.filter.0 < 1.0 { self.filter } else { plain.filter },
            reverb: if self.reverb.0 > 0.0 { self.reverb } else { plain.reverb },
            ..self
        }
    }

    /// The sample treated: as long as `source` and at its rate, never louder than full scale (or
    /// than `source`, where that is louder). A mono sample whose sides come to differ is made stereo.
    pub fn apply(&self, source: &AudioBuffer) -> AudioBuffer {
        // (A rate no sound has would put the filters' limits the wrong way round.)
        let (frames, rate) = (source.frames(), source.sample_rate.max(1000) as f32);
        let mut out = source.clone();
        if frames == 0 || self.is_neutral() {
            return out;
        }
        let ceiling = source.peak().max(1.0);
        let ceiling = if ceiling.is_finite() { ceiling } else { 1.0 };
        for x in out.channels.iter_mut().flatten().filter(|x| !x.is_finite()) {
            *x = 0.0;
        }
        if out.channels.len() == 1 && (self.sweep || self.apart != 0.0 || self.reverb.0 > 0.0) {
            out.channels.extend(source.channels.first().cloned());
        }
        if self.centre {
            for channel in &mut out.channels {
                let mean = (channel.iter().map(|x| f64::from(*x)).sum::<f64>() / channel.len().max(1) as f64) as f32;
                channel.iter_mut().for_each(|x| *x -= mean);
            }
        }
        if self.normalize {
            let peak = out.peak();
            if peak > SILENCE {
                out.channels.iter_mut().flatten().for_each(|x| *x /= peak);
            }
        }
        for channel in &mut out.channels {
            self.colour(channel, rate);
        }
        self.space(&mut out, rate);
        self.sides(&mut out);
        self.ends(&mut out, rate);
        for x in out.channels.iter_mut().flatten() {
            *x = if x.is_finite() { x.clamp(-ceiling, ceiling) } else { 0.0 };
        }
        out
    }

    /// What each channel goes through on its own.
    fn colour(&self, channel: &mut Vec<f32>, rate: f32) {
        if self.bend != 0.0 {
            bend(channel, f64::from(self.bend.clamp(-1.0, 1.0)), f64::from(rate));
        }
        if self.boost > 0.0 {
            let (drive, mix) = (db_to_gain(self.boost.min(1.0) * 24.0), (self.boost * 4.0).min(1.0));
            channel.iter_mut().for_each(|x| *x += ((*x * drive).tanh() - *x) * mix);
        }
        if self.clip > 0.0 {
            let top = db_to_gain(-24.0 * self.clip.min(1.0));
            channel.iter_mut().for_each(|x| *x = x.clamp(-top, top) / top);
        }
        if self.tilt != 0.0 {
            let (mut low, mut high, by) = (Biquad::default(), Biquad::default(), self.tilt.clamp(-1.0, 1.0) * 12.0);
            low.set(BiquadKind::LowShelf, 250.0, 0.7, -by, rate);
            high.set(BiquadKind::HighShelf, 3000.0, 0.7, by, rate);
            channel.iter_mut().for_each(|x| *x = high.process(low.process(*x)));
        }
        if self.ring.0 > 0.0 {
            let (mix, step) = (self.ring.0.min(1.0), f64::from(self.ring.1.max(0.0)) / f64::from(rate));
            for (i, x) in channel.iter_mut().enumerate() {
                let turn = (i as f64 * step).fract() * std::f64::consts::TAU;
                *x *= 1.0 - mix + mix * turn.sin() as f32;
            }
        }
        if self.filter.0 < 1.0 {
            let (g, k) = (svf_g(20.0 * 1000f32.powf(self.filter.0.max(0.0)), rate), 2.0 - 1.9 * self.filter.1.clamp(0.0, 1.0));
            let (mut svf, coefs) = (Svf::default(), Svf::coefs(g, k));
            channel.iter_mut().for_each(|x| *x = svf.step(*x, k, coefs).0);
        }
    }

    /// The delay between the sides, and the room.
    fn space(&self, out: &mut AudioBuffer, rate: f32) {
        if self.apart != 0.0 {
            let by = (self.apart.abs().min(1.0) * HAAS_SECS * rate) as usize;
            if let Some(late) = out.channels.get_mut(usize::from(self.apart > 0.0)) {
                let by = by.min(late.len());
                late.rotate_right(by);
                late.iter_mut().take(by).for_each(|x| *x = 0.0);
            }
        }
        if self.reverb.0 > 0.0 {
            let (level, large) = (self.reverb.0.min(1.0), self.reverb.1);
            let (size, damp) = if large { (0.85, 0.3) } else { (0.35, 0.6) };
            let mut room = Reverb::new(rate);
            if let [l, r, ..] = out.channels.as_mut_slice() {
                for (l, r) in l.iter_mut().zip(r) {
                    let (a, b) = room.process(*l, *r, size, damp);
                    // The dry sound gives way a little, as the room comes up.
                    let dry = 1.0 - 0.3 * level;
                    (*l, *r) = (*l * dry + a * level * 1.5, *r * dry + b * level * 1.5);
                }
            }
        }
    }

    /// Which side is where.
    fn sides(&self, out: &mut AudioBuffer) {
        let last = out.frames().saturating_sub(1).max(1) as f32;
        if self.sweep
            && let [l, r, ..] = out.channels.as_mut_slice()
        {
            for (i, (l, r)) in l.iter_mut().zip(r).enumerate() {
                let to = i as f32 / last;
                (*l, *r) = (*l * (2.0 * (1.0 - to)).min(1.0), *r * (2.0 * to).min(1.0));
            }
        }
        if self.swap
            && let [l, r, ..] = out.channels.as_mut_slice()
        {
            std::mem::swap(l, r);
        }
        if self.invert {
            out.channels.iter_mut().flatten().for_each(|x| *x = -*x);
        }
    }

    /// The quiet ends silenced, and the fades.
    fn ends(&self, out: &mut AudioBuffer, rate: f32) {
        let frames = out.frames();
        let place = |part: f32| ((f64::from(part.clamp(0.0, 1.0)) * frames as f64).round() as usize).min(frames);
        let (from, to) = (place(self.span.0), place(self.span.1).max(place(self.span.0)));
        if self.trim > 0.0 {
            // From -84 dB, where only noise is, to -12.
            let floor = db_to_gain(-84.0 + 72.0 * self.trim.min(1.0));
            let loud = |i: &usize| out.channels.iter().any(|c| c.get(*i).is_some_and(|x| x.abs() >= floor));
            let first = (from..to).find(loud);
            let last = (from..to).rev().find(loud);
            // A couple of milliseconds either side, so that nothing clicks.
            let ramp = (rate * 0.002).max(1.0);
            for channel in &mut out.channels {
                for (i, x) in channel.iter_mut().enumerate().take(to).skip(from) {
                    let (Some(first), Some(last)) = (first, last) else {
                        *x = 0.0;
                        continue;
                    };
                    let away = first.saturating_sub(i).max(i.saturating_sub(last)) as f32;
                    *x *= (1.0 - away / ramp).max(0.0);
                }
            }
        }
        let len = (to - from) as f32;
        let (rise, fall) = (self.fades.0.clamp(0.0, 1.0) * len, self.fades.1.clamp(0.0, 1.0) * len);
        if rise < 1.0 && fall < 1.0 {
            return;
        }
        for channel in &mut out.channels {
            for (i, x) in channel.iter_mut().enumerate().take(to).skip(from) {
                let (into, left) = ((i - from) as f32, (to - 1 - i) as f32);
                let up = if rise >= 1.0 { (into / rise).min(1.0) } else { 1.0 };
                let down = if fall >= 1.0 { (left / fall).min(1.0) } else { 1.0 };
                *x *= up * down;
            }
        }
    }
}

/// Reads `channel` fast (or slow) at first and at its own speed once it is under way. It stays as
/// long as it was: one that is read past its end is silent there.
fn bend(channel: &mut Vec<f32>, by: f64, rate: f64) {
    let source = std::mem::take(channel);
    let kept = (-1.0 / (BEND_SECS * rate)).exp();
    let (mut octaves, mut at) = (by * BEND_OCTAVES, 0.0f64);
    channel.extend((0..source.len()).map(|_| {
        let i = at as usize;
        let (a, b) = (source.get(i).copied().unwrap_or(0.0), source.get(i + 1).copied().unwrap_or(0.0));
        let x = a + (b - a) * (at - i as f64) as f32;
        at += octaves.exp2();
        octaves *= kept;
        x
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 44100;

    fn tone(hz: f32, level: f32, channels: usize) -> AudioBuffer {
        let wave: Vec<f32> = (0..SR as usize / 2).map(|i| (i as f32 * hz * std::f32::consts::TAU / SR as f32).sin() * level).collect();
        AudioBuffer { sample_rate: SR, channels: vec![wave; channels] }
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Every setting on its own, turned all the way.
    fn each() -> Vec<Treatment> {
        let t = Treatment::default();
        vec![
            Treatment { centre: true, ..t },
            Treatment { normalize: true, ..t },
            Treatment { invert: true, ..t },
            Treatment { sweep: true, ..t },
            Treatment { swap: true, ..t },
            Treatment { fades: (1.0, 0.0), ..t },
            Treatment { fades: (0.0, 1.0), ..t },
            Treatment { trim: 1.0, ..t },
            Treatment { boost: 1.0, ..t },
            Treatment { clip: 1.0, ..t },
            Treatment { tilt: 1.0, ..t },
            Treatment { tilt: -1.0, ..t },
            Treatment { ring: (1.0, 5000.0), ..t },
            Treatment { filter: (0.0, 1.0), ..t },
            Treatment { filter: (0.6, 1.0), ..t },
            Treatment { reverb: (1.0, false), ..t },
            Treatment { reverb: (1.0, true), ..t },
            Treatment { apart: 1.0, ..t },
            Treatment { apart: -1.0, ..t },
            Treatment { bend: 1.0, ..t },
            Treatment { bend: -1.0, ..t },
        ]
    }

    #[test]
    fn nothing_asked_for_is_the_sample_itself() {
        let source = tone(440.0, 0.5, 2);
        assert_eq!(Treatment::default().apply(&source), source);
        // Settings of what is off change nothing, and are told apart from nothing.
        let idle = Treatment { ring: (0.0, 90.0), filter: (1.0, 0.8), reverb: (0.0, true), span: (0.2, 0.7), ..Treatment::default() };
        assert!(idle.is_neutral() && idle.settled() == Treatment::default() && idle.apply(&source) == source);
        assert!(each().iter().all(|t| !t.is_neutral()));
    }

    #[test]
    fn every_treatment_keeps_the_length_and_stays_within_full_scale() {
        let odd = AudioBuffer { sample_rate: SR, channels: vec![vec![f32::NAN, 1.0, -1.0, f32::INFINITY, 0.25]] };
        for source in [tone(440.0, 1.0, 1), tone(3000.0, 1.0, 2), odd, AudioBuffer { sample_rate: 0, channels: vec![vec![0.5; 9]; 2] }] {
            for t in each() {
                let out = t.apply(&source);
                assert_eq!((out.frames(), out.sample_rate), (source.frames(), source.sample_rate), "{t:?}");
                assert!(out.channels.iter().all(|c| c.len() == source.frames()), "{t:?}");
                assert!(out.channels.iter().flatten().all(|x| x.is_finite() && x.abs() <= 1.0), "{t:?}");
            }
        }
        assert_eq!(each().iter().map(|t| t.apply(&AudioBuffer::default()).frames()).sum::<usize>(), 0);
    }

    #[test]
    fn the_wave_is_put_right() {
        let t = Treatment::default();
        let off = AudioBuffer { sample_rate: SR, channels: vec![tone(441.0, 0.2, 1).channels.remove(0).into_iter().map(|x| x + 0.3).collect()] };
        let out = Treatment { centre: true, ..t }.apply(&off);
        assert!((out.channels[0].iter().sum::<f32>() / out.frames() as f32).abs() < 1e-3);
        let out = Treatment { centre: true, normalize: true, ..t }.apply(&off);
        assert!((out.peak() - 1.0).abs() < 1e-3, "{}", out.peak());
        let silent = AudioBuffer { sample_rate: SR, channels: vec![vec![0.0; 100]] };
        assert_eq!(Treatment { normalize: true, ..t }.apply(&silent), silent, "silence stays silent");
        let two = AudioBuffer { sample_rate: SR, channels: vec![vec![0.5, 0.25], vec![-0.125, 0.0]] };
        assert_eq!(Treatment { swap: true, invert: true, ..t }.apply(&two).channels, vec![vec![0.125, 0.0], vec![-0.5, -0.25]]);
    }

    #[test]
    fn the_ends_fade_inside_the_part_that_plays() {
        let flat = AudioBuffer { sample_rate: SR, channels: vec![vec![0.5; 1000]] };
        let out = Treatment { fades: (0.5, 0.25), span: (0.2, 0.8), ..Treatment::default() }.apply(&flat).channels.remove(0);
        assert_eq!((out[100], out[200], out[799], out[900]), (0.5, 0.0, 0.0, 0.5));
        assert!((out[350] - 0.25).abs() < 0.01 && out[550] == 0.5 && (out[725] - 0.25).abs() < 0.01);
        // Noise before and after a hit goes; the hit stays.
        let mut hit = vec![0.001; 3000];
        hit[1000..2000].fill(0.8);
        let out = Treatment { trim: 0.7, ..Treatment::default() }.apply(&AudioBuffer { sample_rate: SR, channels: vec![hit] }).channels.remove(0);
        assert_eq!((out[0], out[1500], out[2999]), (0.0, 0.8, 0.0));
    }

    #[test]
    fn the_colour_goes_the_way_the_knob_does() {
        let t = Treatment::default();
        let (low, high) = (tone(80.0, 0.2, 1), tone(9000.0, 0.2, 1));
        let level = |t: Treatment, of: &AudioBuffer| rms(&t.apply(of).channels[0][4000..]);
        let (bass, treble) = (Treatment { tilt: -1.0, ..t }, Treatment { tilt: 1.0, ..t });
        assert!(level(bass, &low) > level(t, &low) && level(bass, &high) < level(t, &high));
        assert!(level(treble, &low) < level(t, &low) && level(treble, &high) > level(t, &high));
        let dark = Treatment { filter: (0.5, 0.0), ..t };
        assert!(level(dark, &high) < 0.1 * level(t, &high) && level(dark, &low) > 0.8 * level(t, &low));
        assert!(level(Treatment { boost: 1.0, ..t }, &low) > 2.0 * level(t, &low));
        assert!(level(Treatment { clip: 1.0, ..t }, &low) > 2.0 * level(t, &low));
        let ringing = Treatment { ring: (1.0, 440.0), ..t }.apply(&AudioBuffer { sample_rate: SR, channels: vec![vec![0.5; SR as usize]] });
        assert!((rms(&ringing.channels[0]) - 0.5 / 2f32.sqrt()).abs() < 0.01, "a flat line becomes the ring's own sine");
    }

    #[test]
    fn a_mono_sample_opens_up_only_where_its_sides_differ() {
        let t = Treatment::default();
        let mono = tone(440.0, 0.5, 1);
        assert_eq!(Treatment { boost: 0.5, ..t }.apply(&mono).channels.len(), 1);
        let apart = Treatment { apart: 1.0, ..t }.apply(&mono);
        let by = (HAAS_SECS * SR as f32) as usize;
        assert!(apart.channels[1][..by].iter().all(|x| *x == 0.0) && apart.channels[0][..1000] == apart.channels[1][by..by + 1000]);
        let across = Treatment { sweep: true, ..t }.apply(&mono);
        let (l, r) = (&across.channels[0], &across.channels[1]);
        assert!(rms(&l[..2000]) > 5.0 * rms(&r[..2000]) && rms(&r[20000..]) > 5.0 * rms(&l[20000..]));
        // A room goes on after the hit, and the large one for longer.
        let mut hit = vec![0.0; SR as usize];
        hit[..200].fill(0.9);
        let hit = AudioBuffer { sample_rate: SR, channels: vec![hit] };
        let tail = |large: bool| rms(&Treatment { reverb: (1.0, large), ..t }.apply(&hit).channels[0][30000..]);
        assert!(tail(true) > 2.0 * tail(false) && tail(true) > 1e-5);
    }

    #[test]
    fn a_bent_sample_lands_on_its_own_pitch() {
        let turns = |x: &[f32]| x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32;
        // Long enough that what was read fast has not run out where the pitch is measured.
        let source = AudioBuffer { sample_rate: SR, channels: vec![(0..2 * SR as usize).map(|i| (i as f32 * 0.05).sin() * 0.5).collect()] };
        let plain = turns(&source.channels[0][..2000]);
        for (bend, sharp) in [(1.0, true), (-1.0, false)] {
            let out = Treatment { bend, ..Treatment::default() }.apply(&source).channels.remove(0);
            assert_eq!(turns(&out[..2000]) > plain, sharp);
            assert!((turns(&out[40000..60000]) - turns(&source.channels[0][40000..60000])).abs() <= 1.0);
        }
    }
}
