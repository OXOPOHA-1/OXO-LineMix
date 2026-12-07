//! Running a plugin at 48 kHz on a line that runs at another rate.
//!
//! Some plugins are made for 48 kHz alone (a voice suppressor trained on
//! it, say): at 96 kHz they hear everything an octave too low and misjudge
//! it. For such a plugin, when the user asks for it, the sound is brought
//! down to 48 kHz on its way in and back up on its way out; the rest of
//! the chain keeps the line's own rate.
//!
//! Both directions use the engine's own resampler. A little sound is held
//! between them, so that the way back never runs dry: the plugin gets
//! blocks of whatever length the way down produces.

use std::collections::VecDeque;

use crate::dsp::{CHANNELS, Resampler};

/// The rate the plugin is given.
pub(crate) const PLUGIN_RATE: u32 = 48_000;

/// Sound held between the two directions, beyond what the filters need.
const CUSHION_SECONDS: f64 = 0.002;

pub(crate) struct RateBridge {
    line_rate: u32,
    down: Resampler,
    up: Resampler,
    /// The line's sound waiting to be brought down, and the plugin's
    /// waiting to be brought up; interleaved stereo.
    waiting_in: VecDeque<f32>,
    waiting_out: VecDeque<f32>,
    /// The block the plugin is given.
    middle: Vec<f32>,
    /// Frames of delay, at the line's rate.
    latency: usize,
}

impl RateBridge {
    pub(crate) fn new(line_rate: u32) -> Self {
        let down_ratio = f64::from(line_rate) / f64::from(PLUGIN_RATE);
        let down = Resampler::new(down_ratio);
        let up = Resampler::new(1.0 / down_ratio);
        // Enough held at the plugin's rate for the way up to fill its
        // filter and never wait.
        let cushion = up.taps() + (CUSHION_SECONDS * f64::from(PLUGIN_RATE)).ceil() as usize;
        let mut waiting_out = VecDeque::with_capacity(PLUGIN_RATE as usize * CHANNELS);
        waiting_out.extend(std::iter::repeat_n(0.0, cushion * CHANNELS));
        // Delay: the cushion; each filter reaches ahead of the frame it
        // makes by half its length less one, which takes that much off.
        let latency_seconds = (cushion as f64 - (up.taps() / 2 - 1) as f64) / f64::from(PLUGIN_RATE)
            - (down.taps() / 2 - 1) as f64 / f64::from(line_rate);
        Self {
            line_rate,
            down,
            up,
            waiting_in: VecDeque::with_capacity(line_rate as usize * CHANNELS),
            waiting_out,
            middle: Vec::with_capacity(PLUGIN_RATE as usize / 10 * CHANNELS),
            latency: (latency_seconds * f64::from(line_rate)).round() as usize,
        }
    }

    /// Frames of delay it adds, at the line's rate.
    pub(crate) fn latency(&self) -> usize {
        self.latency
    }

    /// Run interleaved stereo at the line's rate through `plugin`, which
    /// works at 48 kHz, in place.
    pub(crate) fn run(&mut self, stereo: &mut [f32], mut plugin: impl FnMut(&mut [f32])) {
        let frames = stereo.len() / CHANNELS;
        let down_ratio = f64::from(self.line_rate) / f64::from(PLUGIN_RATE);
        self.waiting_in.extend(stereo.iter().copied());

        // Down: as much as what has come in makes.
        let most = (frames as f64 / down_ratio).ceil() as usize + 2;
        self.middle.clear();
        self.middle.resize(most * CHANNELS, 0.0);
        let waiting_in = &mut self.waiting_in;
        let made = self.down.process(down_ratio, &mut self.middle, |into| take(waiting_in, into));
        self.middle.truncate(made * CHANNELS);

        // The plugin, at its own rate.
        if !self.middle.is_empty() {
            plugin(&mut self.middle);
        }
        self.waiting_out.extend(self.middle.iter().copied());

        // Up: exactly the block that came in. Only at the very start, while
        // the filters fill, can there be less: silence makes up for it.
        let waiting_out = &mut self.waiting_out;
        let made = self.up.process(1.0 / down_ratio, stereo, |into| take(waiting_out, into));
        stereo[made * CHANNELS..].fill(0.0);
    }
}

/// Move as many whole frames as fit from `from` into `into`; returns how
/// many.
fn take(from: &mut VecDeque<f32>, into: &mut [f32]) -> usize {
    let frames = (into.len() / CHANNELS).min(from.len() / CHANNELS);
    for (slot, sample) in into[..frames * CHANNELS].iter_mut().zip(from.drain(..frames * CHANNELS)) {
        *slot = sample;
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tones that never line up again: a sound with no period to mistake
    /// one delay for another.
    fn tones(rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let t = n as f64 / f64::from(rate);
                let value = [(331.0, 0.3), (1234.5, 0.5), (2718.3, 0.7), (5003.1, 1.1), (9811.7, 1.3)]
                    .iter()
                    .map(|(hz, phase)| 0.12 * (std::f64::consts::TAU * hz * t + phase).sin())
                    .sum::<f64>() as f32;
                [value, value]
            })
            .collect()
    }

    #[test]
    fn a_tone_comes_back_as_it_went_after_the_delay_it_reports() {
        for rate in [96_000u32, 44_100, 192_000] {
            let mut bridge = RateBridge::new(rate);
            let input = tones(rate, rate as usize);
            let mut output = input.clone();
            let mut seen = 0usize;
            // Blocks of uneven length, as lines give them.
            let mut at = 0;
            for (n, length) in [480usize, 512, 441, 1000, 96].iter().cycle().enumerate() {
                if at >= output.len() / CHANNELS || n > 100_000 {
                    break;
                }
                let end = (at + length).min(output.len() / CHANNELS);
                bridge.run(&mut output[at * CHANNELS..end * CHANNELS], |middle| seen += middle.len() / CHANNELS);
                at = end;
            }
            // The plugin got 48 kHz: half a second of it for half a second.
            let expected = PLUGIN_RATE as usize;
            assert!(seen.abs_diff(expected) < 200, "{rate}: the plugin got {seen} frames for a second");
            // What comes out is the tone, delayed by what it says (to within
            // a frame: at 44.1 kHz the delay is not a whole number of them).
            let delay = bridge.latency();
            let clean = |delay: usize| {
                let (mut error, mut power) = (0.0f64, 0.0f64);
                for n in (rate as usize / 4)..(rate as usize - delay - 4) {
                    let want = input[n * CHANNELS] as f64;
                    let got = output[(n + delay) * CHANNELS] as f64;
                    error += (want - got).powi(2);
                    power += want * want;
                }
                10.0 * (power / error.max(1e-30)).log10()
            };
            let best = (delay.saturating_sub(3)..=delay + 3).max_by(|a, b| clean(*a).partial_cmp(&clean(*b)).unwrap()).unwrap();
            assert!(best.abs_diff(delay) <= 1, "{rate}: it says {delay} frames, the tone comes {best} late");
            let snr = clean(best);
            assert!(snr > 20.0, "{rate}: delayed by {best} frames the tone is only {snr:.1} dB clean");
        }
    }
}
