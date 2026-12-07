//! Voice pitch: the whole sound higher or lower by a number of semitones,
//! at the same speed. For a deeper voice, a giant's or an emperor's, or a
//! lighter one.
//!
//! The sound is written into a short ring and read back out of it at
//! another speed by two read heads half a window apart. Each head glides
//! through the window and jumps back when it reaches the end; it is faded
//! out as it nears the jump and in after it, so that one head is always
//! heard fully while the other is changing places. The window is what is
//! held back: half of it on average, which is the effect's delay.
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
    ring: [Vec<f32>; CHANNELS],
    write: usize,
    /// Where the first head is in its window, 0 to 1; the second is half a
    /// window on.
    phase: f64,
}

impl PitchUnit {
    pub(crate) fn new(rate: u32) -> Self {
        let mut unit = Self {
            rate: rate.max(8000),
            spec: PitchSpec { semitones: f32::NAN, ..PitchSpec::default() },
            window: 2,
            glide: 0.0,
            mix: 1.0,
            ring: [Vec::new(), Vec::new()],
            write: 0,
            phase: 0.0,
        };
        unit.configure(&PitchSpec::default());
        unit
    }

    fn configure(&mut self, spec: &PitchSpec) {
        self.spec = *spec;
        let spec = spec.sanitised();
        let window = ((spec.window_ms / 1000.0 * self.rate as f32) as usize).max(16);
        if window != self.window {
            self.window = window;
            for ring in &mut self.ring {
                ring.clear();
                ring.resize(window + 4, 0.0);
            }
            self.write = 0;
        }
        let ratio = 2f64.powf(f64::from(spec.semitones) / 12.0);
        // Read slower than written (lower) and the heads fall behind, so
        // their delay grows; faster (higher) and it shrinks.
        self.glide = (1.0 - ratio) / (self.window - 2) as f64;
        self.mix = spec.mix;
        if self.glide == 0.0 {
            // Unmoved: one head right in the middle, heard alone.
            self.phase = 0.0;
        }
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
        let span = (self.window - 2) as f64;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            for (ring, sample) in self.ring.iter_mut().zip(frame.iter()) {
                ring[self.write] = *sample;
            }
            // The two heads, half a window apart, each faded by where it is.
            let heads = [self.phase, (self.phase + 0.5) % 1.0];
            let mut wet = [0.0f32; CHANNELS];
            for place in heads {
                let weight = (0.5 - 0.5 * (std::f64::consts::TAU * place).cos()) as f32;
                if weight <= 0.0 {
                    continue;
                }
                let delay = 1.0 + place * span;
                for (channel, out) in wet.iter_mut().enumerate() {
                    *out += weight * self.read(channel, delay);
                }
            }
            for (sample, wet) in frame.iter_mut().zip(wet) {
                *sample = *sample * (1.0 - self.mix) + wet * self.mix;
            }
            self.phase = (self.phase + self.glide).rem_euclid(1.0);
            self.write = (self.write + 1) % self.ring[0].len();
        }
    }

    fn clear(&mut self) {
        for ring in &mut self.ring {
            ring.fill(0.0);
        }
        self.write = 0;
        if self.glide == 0.0 {
            self.phase = 0.0;
        }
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
