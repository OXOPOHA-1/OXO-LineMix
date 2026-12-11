//! Voice pitch: the whole sound higher or lower by a number of semitones,
//! at the same speed. For a deeper voice, a giant's or an emperor's, or a
//! lighter one.
//!
//! The sound is written into a short ring and read back out of it at
//! another speed by a read head that glides through the window. Before it
//! reaches the end, a second head is set down near the far end and the
//! sound is passed over to it in a short crossfade; then the second glides
//! on alone, and so on. The window is what is held back: about half of it
//! on average, which is the effect's delay.
//!
//! The new head is set down where the sound matches what the old one is
//! playing: for a voice, a whole number of its periods from it, so that
//! the two play the same thing while they cross. Set down anywhere, they
//! play the voice twice over, out of step: an echo, and a flutter as often
//! as the heads change, which on a held vowel is heard as a buzz, a
//! robot's.
//!
//! The method is classical signal processing, written for this project.

use serde::{Deserialize, Serialize};

use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// The most the pitch moves either way, semitones (an octave and a half).
pub const MAX_SEMITONES: f32 = 18.0;
/// The window the heads glide through, ms: shorter holds the sound back
/// less, longer sounds smoother.
pub const MIN_WINDOW_MS: f32 = 15.0;
pub const MAX_WINDOW_MS: f32 = 100.0;
/// How far from the far end of the window a jumping head may land, as a
/// share of the window: room to find a match (a period of a low voice,
/// 80 Hz, in a window of 40 ms).
const LANDING_SHARE: f64 = 0.35;
/// How much sound a landing is matched on, ms.
const MATCH_MS: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PitchSpec {
    /// How far the pitch moves, semitones: below zero lower, above higher.
    pub semitones: f32,
    /// How much of the moved voice is heard, 0 to 1; the rest is the voice
    /// as it was.
    pub mix: f32,
    /// The window the read heads glide through, ms.
    pub window_ms: f32,
}

impl Default for PitchSpec {
    fn default() -> Self {
        Self { semitones: -4.0, mix: 1.0, window_ms: 40.0 }
    }
}

impl PitchSpec {
    pub fn sanitised(self) -> Self {
        let semitones = if self.semitones.is_finite() { self.semitones.clamp(-MAX_SEMITONES, MAX_SEMITONES) } else { 0.0 };
        let mix = if self.mix.is_finite() { self.mix.clamp(0.0, 1.0) } else { 1.0 };
        let window_ms = if self.window_ms.is_finite() { self.window_ms.clamp(MIN_WINDOW_MS, MAX_WINDOW_MS) } else { 40.0 };
        Self { semitones, mix, window_ms }
    }

    /// What the voice is held back by, ms: half the window.
    pub fn latency_ms(&self) -> f32 {
        self.sanitised().window_ms / 2.0
    }
}

pub(crate) struct PitchUnit {
    rate: u32,
    spec: PitchSpec,
    /// The window, frames, and how fast the heads glide through it.
    window: usize,
    glide: f64,
    mix: f32,
    /// The mix as it is now: a new one is glided to over a block.
    mix_now: f32,
    ring: [Vec<f32>; CHANNELS],
    write: usize,
    /// How far behind the newest sound the head heard reads, frames (from 1
    /// to the window's span); the one it took over from, while they cross;
    /// how many frames of the crossing are left, and how long one is.
    head: f64,
    leaving: f64,
    crossing: usize,
    cross: usize,
    /// How many frames a landing is matched on, and room to match in: the
    /// sound near the far end, what the old head is playing, and the running
    /// power of the first.
    matched: usize,
    near: Vec<f32>,
    playing: Vec<f32>,
    power: Vec<f32>,
}

impl PitchUnit {
    pub(crate) fn new(rate: u32) -> Self {
        let mut unit = Self {
            rate: rate.max(8000),
            spec: PitchSpec { semitones: f32::NAN, ..PitchSpec::default() },
            window: 2,
            glide: 0.0,
            mix: 1.0,
            mix_now: f32::NAN,
            ring: [Vec::new(), Vec::new()],
            write: 0,
            head: 1.0,
            leaving: 1.0,
            crossing: 0,
            cross: 0,
            matched: 0,
            near: Vec::new(),
            playing: Vec::new(),
            power: Vec::new(),
        };
        unit.configure(&PitchSpec::default());
        unit
    }

    fn configure(&mut self, spec: &PitchSpec) {
        self.spec = *spec;
        let spec = spec.sanitised();
        let fresh = self.ring[0].is_empty();
        if fresh {
            // Room for the longest window, and for a head leaving it while
            // the sound crosses over: a new window keeps the sound (made
            // anew, the ring dropped it, a hole).
            self.matched = (MATCH_MS / 1000.0 * self.rate as f32) as usize;
            let most = ((MAX_WINDOW_MS / 1000.0 * self.rate as f32) as usize).max(16);
            let crossing = (0.015 * self.rate as f32) as usize;
            for ring in &mut self.ring {
                ring.resize(most + self.matched + crossing + 4, 0.0);
            }
            let room = most + 2 * self.matched + 8;
            for buffer in [&mut self.near, &mut self.playing, &mut self.power] {
                buffer.reserve(room);
            }
        }
        let window = ((spec.window_ms / 1000.0 * self.rate as f32) as usize).max(16);
        let resized = window != self.window;
        let was_still = self.glide == 0.0;
        self.window = window;
        let ratio = 2f64.powf(f64::from(spec.semitones) / 12.0);
        // Read slower than written (lower) and the heads fall behind, so
        // their delay grows; faster (higher) and it shrinks.
        self.glide = 1.0 - ratio;
        self.mix = spec.mix;
        // A crossing half the shortest a head can glide alone, at most 15 ms.
        let shortest = (1.0 - LANDING_SHARE) * self.span() / self.glide.abs().max(1e-9);
        self.cross = (0.5 * shortest).min(0.015 * f64::from(self.rate)).max(16.0) as usize;
        if fresh {
            self.start();
        } else if self.glide == 0.0 && (resized || !was_still) {
            // Unmoved: one head right in the middle, heard alone; the sound
            // crosses over to it from where it was.
            self.hand_over(1.0 + 0.5 * self.span());
        } else if self.glide != 0.0 && resized {
            let to = self.landing(self.head);
            self.hand_over(to);
        }
    }

    /// The sound passed over to a head at `to`, from the one heard now.
    fn hand_over(&mut self, to: f64) {
        self.leaving = self.head;
        self.head = to;
        self.crossing = self.cross;
    }

    /// The window's span, frames: how far behind a head can read.
    fn span(&self) -> f64 {
        (self.window - 2) as f64
    }

    /// One head in the middle of the window, nothing crossing.
    fn start(&mut self) {
        self.head = 1.0 + 0.5 * self.span();
        self.leaving = self.head;
        self.crossing = 0;
    }

    /// Where a new head is set down near the far end of the window: the
    /// delay, a whole number of frames from the other head's,
    /// at which the last of the sound matches what that head is playing
    /// best, leaning to the far end.
    fn landing(&mut self, other: f64) -> f64 {
        let span = self.span();
        let room = LANDING_SHARE * span;
        // Higher, the heads close in on the newest sound and land far back;
        // lower, the other way.
        let (low, high, ideal) = if self.glide < 0.0 { (1.0 + span - room, 1.0 + span, 1.0 + span) } else { (1.0, 1.0 + room, 1.0) };
        let first = (low - other).ceil() as i64;
        let last = (high - other).floor() as i64;
        if first > last {
            return ideal;
        }
        // The sound laid out once, in order: from the nearest landing back,
        // and what the old head plays (every read through the ring's wrap
        // was most of the cost).
        let len = self.ring[0].len() as i64;
        let newest = self.write as i64;
        let base = other.round() as i64;
        let count = (last - first) as usize + 1;
        let matched = self.matched;
        let ring = &self.ring;
        let mid = |delay: i64| {
            let at = (newest - delay).rem_euclid(len) as usize;
            ring[0][at] + ring[1][at]
        };
        self.near.clear();
        self.near.extend((0..count + matched).map(|i| mid(base + first + i as i64)));
        self.playing.clear();
        self.playing.extend((0..matched).map(|j| mid(base + j as i64)));
        self.power.clear();
        let mut sum = 0.0f32;
        self.power.push(0.0);
        for value in &self.near {
            sum += value * value;
            self.power.push(sum);
        }
        let playing_power: f32 = self.playing.iter().map(|v| v * v).sum();
        let (near, playing, power) = (&self.near, &self.playing, &self.power);
        let score = |index: usize, step: usize| {
            let cross: f32 = (0..matched).step_by(step).map(|j| near[index + j] * playing[j]).sum::<f32>() * step as f32;
            let here = power[index + matched] - power[index];
            let delay = other + (first + index as i64) as f64;
            let lean = 0.05 * ((delay - ideal).abs() / room) as f32;
            if here * playing_power > 1e-12 { cross / (here * playing_power).sqrt() - lean } else { -lean }
        };
        // Every fourth place on every fourth frame, then every place near the
        // best on every frame.
        let mut best = (0usize, f32::MIN);
        for index in (0..count).step_by(4) {
            let value = score(index, 4);
            if value > best.1 {
                best = (index, value);
            }
        }
        let around = best.0;
        best.1 = f32::MIN;
        for index in around.saturating_sub(4)..(around + 5).min(count) {
            let value = score(index, 1);
            if value > best.1 {
                best = (index, value);
            }
        }
        other + (first + best.0 as i64) as f64
    }

    /// The sound `delay` frames (fractional) behind the newest, of `channel`.
    #[inline]
    fn read(&self, channel: usize, delay: f64) -> f32 {
        let ring = &self.ring[channel];
        let len = ring.len();
        let at = self.write as f64 - delay;
        let at = at.rem_euclid(len as f64);
        let index = at as usize;
        let fraction = (at - index as f64) as f32;
        let a = ring[index % len];
        let b = ring[(index + 1) % len];
        a + (b - a) * fraction
    }
}

impl Processor for PitchUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Pitch(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let span = self.span();
        if !self.mix_now.is_finite() {
            self.mix_now = self.mix;
        }
        let mix_step = (self.mix - self.mix_now) / (stereo.len() / CHANNELS).max(1) as f32;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            self.mix_now += mix_step;
            let mix = self.mix_now;
            for (ring, sample) in self.ring.iter_mut().zip(frame.iter()) {
                ring[self.write] = *sample;
            }
            let wet: [f32; CHANNELS] = if self.crossing > 0 {
                let x = 1.0 - self.crossing as f32 / self.cross as f32;
                let fade_in = 0.5 - 0.5 * (std::f32::consts::PI * x).cos();
                std::array::from_fn(|channel| fade_in * self.read(channel, self.head) + (1.0 - fade_in) * self.read(channel, self.leaving))
            } else {
                std::array::from_fn(|channel| self.read(channel, self.head))
            };
            for (sample, wet) in frame.iter_mut().zip(wet) {
                *sample = *sample * (1.0 - mix) + wet * mix;
            }
            if self.crossing > 0 {
                // The head left may run out of a window just made shorter:
                // it stays inside the ring.
                self.leaving = (self.leaving + self.glide).clamp(1.0, (self.ring[0].len() - 2) as f64);
                self.crossing -= 1;
            }
            if self.glide != 0.0 {
                self.head += self.glide;
                if self.crossing == 0 {
                    // Near the end, with room for a whole crossing: a new
                    // head is set down and the sound passed over to it.
                    let left = if self.glide < 0.0 { self.head - 1.0 } else { 1.0 + span - self.head };
                    if left <= self.cross as f64 * self.glide.abs() + 1.0 {
                        self.leaving = self.head;
                        self.head = self.landing(self.leaving);
                        self.crossing = self.cross;
                    }
                }
            }
            self.write = (self.write + 1) % self.ring[0].len();
        }
        self.mix_now = self.mix;
    }

    fn clear(&mut self) {
        for ring in &mut self.ring {
            ring.fill(0.0);
        }
        self.write = 0;
        self.start();
    }

    fn latency(&self) -> usize {
        self.window / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .flat_map(|n| {
                let value = 0.5 * (std::f32::consts::TAU * hz * n as f32 / rate as f32).sin();
                [value, value]
            })
            .collect()
    }

    /// The pitch of the left channel, from how often it crosses zero going up.
    fn pitch_of(stereo: &[f32], rate: u32) -> f32 {
        let left: Vec<f32> = stereo.chunks_exact(CHANNELS).map(|frame| frame[0]).collect();
        let crossings = left.windows(2).filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count();
        crossings as f32 / (left.len() as f32 / rate as f32)
    }

    fn through(spec: PitchSpec, rate: u32, input: &[f32]) -> Vec<f32> {
        let mut unit = PitchUnit::new(rate);
        unit.apply(&Effect::Pitch(spec));
        let mut audio = input.to_vec();
        for block in audio.chunks_mut(480 * CHANNELS) {
            unit.run(block);
        }
        audio
    }

    #[test]
    fn a_tone_moves_by_the_semitones_asked_for() {
        for rate in [48_000u32, 96_000] {
            let input = tone(rate, 440.0, 1.0);
            for (semitones, expected) in [(-12.0f32, 220.0f32), (-5.0, 329.6), (7.0, 659.3), (12.0, 880.0)] {
                let output = through(PitchSpec { semitones, ..PitchSpec::default() }, rate, &input);
                // After the window has filled.
                let heard = pitch_of(&output[(rate as usize / 5) * CHANNELS..], rate);
                assert!((heard - expected).abs() / expected < 0.03, "{rate} Hz, {semitones} semitones: {heard:.1} Hz, wanted {expected}");
            }
        }
    }

    #[test]
    fn unmoved_it_is_the_voice_held_back_by_half_a_window() {
        let rate = 48_000;
        let input = tone(rate, 440.0, 0.5);
        let mut unit = PitchUnit::new(rate);
        unit.apply(&Effect::Pitch(PitchSpec { semitones: 0.0, ..PitchSpec::default() }));
        let delay = unit.latency();
        let mut output = input.clone();
        unit.run(&mut output);
        // Within a frame of the delay it says.
        let best = (delay.saturating_sub(2)..=delay + 2)
            .min_by(|a, b| {
                let error = |d: usize| (rate as usize / 10..rate as usize / 4).map(|n| (output[(n + d) * CHANNELS] - input[n * CHANNELS]).abs()).sum::<f32>();
                error(*a).partial_cmp(&error(*b)).unwrap()
            })
            .unwrap();
        assert!(best.abs_diff(delay) <= 1, "held back by {best}, says {delay}");
        let error: f32 = (rate as usize / 10..rate as usize / 4).map(|n| (output[(n + best) * CHANNELS] - input[n * CHANNELS]).abs()).fold(0.0, f32::max);
        assert!(error < 0.02, "not a clean delay: {error}");
    }

    /// A held vowel: a low voice's harmonics, steady.
    fn vowel(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let value: f32 = (1..=12).map(|k| 0.08 / k as f32 * (std::f32::consts::TAU * hz * k as f32 * t + k as f32).sin()).sum();
                [value, value]
            })
            .collect()
    }

    /// How much of a sound's power, 0 to 1, lies on the harmonics of `hz`
    /// (within 3 Hz, up to 2.5 kHz): a held vowel moved cleanly keeps nearly all of it
    /// there; played twice over out of step, or fluttering, it spreads
    /// between them.
    fn on_harmonics(stereo: &[f32], rate: u32, hz: f32) -> f32 {
        let left: Vec<f64> = stereo.chunks_exact(CHANNELS).map(|frame| f64::from(frame[0])).collect();
        let n = left.len();
        let window = |i: usize| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos();
        let (mut on, mut all) = (0.0f64, 0.0f64);
        // Every 1 Hz up to 2.5 kHz, by hand: a second of sound, no FFT needed.
        for bin in 1..2500usize {
            let f = bin as f64 * rate as f64 / n as f64;
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (i, v) in left.iter().enumerate().step_by(6) {
                let phase = std::f64::consts::TAU * f * i as f64 / rate as f64;
                re += v * window(i) * phase.cos();
                im += v * window(i) * phase.sin();
            }
            let power = re * re + im * im;
            all += power;
            let k = (f / f64::from(hz)).round();
            if k >= 1.0 && (f - k * f64::from(hz)).abs() <= 3.0 {
                on += power;
            }
        }
        (on / all) as f32
    }

    #[test]
    fn a_held_vowel_moved_stays_on_its_harmonics() {
        let rate = 48_000;
        let input = vowel(rate, 110.0, 1.6);
        for semitones in [5.0f32, 12.0, 18.0, -7.0] {
            let output = through(PitchSpec { semitones, ..PitchSpec::default() }, rate, &input);
            let hz = 110.0 * 2f32.powf(semitones / 12.0);
            let share = on_harmonics(&output[(rate as usize / 2) * CHANNELS..(rate as usize / 2 + rate as usize) * CHANNELS], rate, hz);
            assert!(share > 0.9, "{semitones} semitones: only {share:.2} on its harmonics");
        }
    }

    #[test]
    fn the_level_stays_and_nonsense_settings_do_no_harm() {
        let rate = 48_000;
        let input = tone(rate, 300.0, 1.0);
        let output = through(PitchSpec { semitones: -7.0, ..PitchSpec::default() }, rate, &input);
        let power = |audio: &[f32]| audio[rate as usize / 5 * CHANNELS..].iter().map(|v| v * v).sum::<f32>();
        let change = 10.0 * (power(&output) / power(&input)).log10();
        assert!(change.abs() < 2.0, "level changed by {change:.1} dB");
        let wild = PitchSpec { semitones: f32::NAN, mix: 9.0, window_ms: -3.0 };
        let output = through(wild, rate, &input);
        assert!(output.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
    }
}
