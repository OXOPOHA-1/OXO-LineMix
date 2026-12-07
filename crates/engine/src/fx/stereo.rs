//! Channel tools: the small jobs done to the pair of channels itself.
//!
//! A microphone that sits on the left channel only, a headset wired the
//! wrong way round, a pair of speakers at different distances, headphones
//! that pull every sound hard to one ear: each is one switch or one dial
//! here. With everything at rest the signal passes untouched, bit for bit.

use serde::{Deserialize, Serialize};

use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// Longest delay of one channel.
pub const MAX_CHANNEL_DELAY_MS: f32 = 50.0;

/// How long the other ear waits for a sound when crossfeed is on, by
/// default: about the time sound takes to travel round a head; and the
/// range it can be set in.
const CROSSFEED_DELAY_MS: f32 = 0.27;
pub const CROSSFEED_DELAY_RANGE_MS: (f32, f32) = (0.05, 1.5);
/// What reaches the other ear has lost its highs on the way: above this
/// frequency, by default, and the range it can be set in.
const CROSSFEED_CUTOFF_HZ: f32 = 700.0;
pub const CROSSFEED_CUTOFF_RANGE_HZ: (f32, f32) = (200.0, 3000.0);
/// How long the widener holds its copy of the middle back, by default and
/// at most: long enough to be heard as width, short enough not to be heard
/// as an echo.
const WIDEN_MS: f32 = 12.0;
pub const WIDEN_RANGE_MS: (f32, f32) = (1.0, 30.0);
/// The smooth widener's chain of all-pass filters: the share of the
/// widening time each one rings for, and how strongly. Lengths that share
/// no factor keep the ripple they leave on each side irregular, with no
/// comb of evenly spaced notches.
const SMOOTH_SHARES: [f32; 4] = [0.113, 0.229, 0.367, 0.509];
const SMOOTH_GAIN: f32 = 0.6;

/// Which of the incoming channels to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Take {
    /// Both, as they are.
    #[default]
    Both,
    /// The left one, on both sides.
    Left,
    /// The right one, on both sides.
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StereoSpec {
    pub take: Take,
    /// Left and right change places.
    pub swap: bool,
    /// Turn a channel upside down (fixes a pair wired out of phase).
    pub invert_left: bool,
    pub invert_right: bool,
    /// Hold a channel back, ms.
    pub delay_left_ms: f32,
    pub delay_right_ms: f32,
    /// 0 mono, 1 as it came in, 2 twice as wide.
    pub width: f32,
    /// How much of each side leaks into the other ear, 0 to 1. For
    /// headphones: makes hard-panned sound less tiring.
    pub crossfeed: f32,
    /// Left (-1) to right (+1): the far side is turned down.
    pub balance: f32,
    /// Level of the result, dB.
    pub gain_db: f32,
    /// Crossfeed: how long the other ear waits, ms...
    pub crossfeed_delay_ms: f32,
    /// ...and above which frequency it hears less.
    pub crossfeed_hz: f32,
    /// Make a mono sound (or the middle of a stereo one) wide, 0 to 1: a
    /// copy of the middle, held back a little, is added to one side and
    /// taken from the other. The two sides added together are exactly what
    /// they were, so nothing is lost when the result is played in mono.
    pub widen: f32,
    /// How long that copy is held back, ms.
    pub widen_ms: f32,
    /// Hold the copy back through a chain of all-pass filters instead of a
    /// plain delay: each side's sound then has no regular comb of notches.
    pub widen_smooth: bool,
}

impl Default for StereoSpec {
    fn default() -> Self {
        Self {
            take: Take::Both,
            swap: false,
            invert_left: false,
            invert_right: false,
            delay_left_ms: 0.0,
            delay_right_ms: 0.0,
            width: 1.0,
            crossfeed: 0.0,
            balance: 0.0,
            gain_db: 0.0,
            crossfeed_delay_ms: CROSSFEED_DELAY_MS,
            crossfeed_hz: CROSSFEED_CUTOFF_HZ,
            widen: 0.0,
            widen_ms: WIDEN_MS,
            widen_smooth: false,
        }
    }
}

impl StereoSpec {
    pub fn sanitised(self) -> Self {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        Self {
            delay_left_ms: finite(self.delay_left_ms, 0.0).clamp(0.0, MAX_CHANNEL_DELAY_MS),
            delay_right_ms: finite(self.delay_right_ms, 0.0).clamp(0.0, MAX_CHANNEL_DELAY_MS),
            width: finite(self.width, 1.0).clamp(0.0, 2.0),
            crossfeed: finite(self.crossfeed, 0.0).clamp(0.0, 1.0),
            balance: finite(self.balance, 0.0).clamp(-1.0, 1.0),
            gain_db: finite(self.gain_db, 0.0).clamp(-24.0, 24.0),
            crossfeed_delay_ms: finite(self.crossfeed_delay_ms, CROSSFEED_DELAY_MS).clamp(CROSSFEED_DELAY_RANGE_MS.0, CROSSFEED_DELAY_RANGE_MS.1),
            crossfeed_hz: finite(self.crossfeed_hz, CROSSFEED_CUTOFF_HZ).clamp(CROSSFEED_CUTOFF_RANGE_HZ.0, CROSSFEED_CUTOFF_RANGE_HZ.1),
            widen: finite(self.widen, 0.0).clamp(0.0, 1.0),
            widen_ms: finite(self.widen_ms, WIDEN_MS).clamp(WIDEN_RANGE_MS.0, WIDEN_RANGE_MS.1),
            ..self
        }
    }

    /// Whether the setting changes anything at all. The crossfeed's and the
    /// widener's own times do nothing while those are off.
    pub fn is_neutral(&self) -> bool {
        let d = Self::default();
        Self { crossfeed_delay_ms: d.crossfeed_delay_ms, crossfeed_hz: d.crossfeed_hz, widen_ms: d.widen_ms, widen_smooth: d.widen_smooth, ..*self } == d
    }
}

/// A ring holding one channel back by a whole number of frames.
struct Hold {
    ring: Vec<f32>,
    position: usize,
    frames: usize,
}

impl Hold {
    fn new(longest: usize) -> Self {
        Self { ring: vec![0.0; longest.max(1)], position: 0, frames: 0 }
    }

    fn set(&mut self, frames: usize) {
        let frames = frames.min(self.ring.len());
        if frames != self.frames {
            self.frames = frames;
            self.ring.fill(0.0);
            self.position = 0;
        }
    }

    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        if self.frames == 0 {
            return input;
        }
        let output = self.ring[self.position];
        self.ring[self.position] = input;
        self.position += 1;
        if self.position == self.frames {
            self.position = 0;
        }
        output
    }

    fn clear(&mut self) {
        self.ring.fill(0.0);
        self.position = 0;
    }
}

/// One all-pass filter of the smooth widener: every frequency passes at its
/// level, each turned in phase by its own amount.
struct AllPass {
    hold: Hold,
}

impl AllPass {
    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        // v[n] = x[n] + g v[n-D];  y[n] = v[n-D] - g v[n]
        let late = if self.hold.frames == 0 { 0.0 } else { self.hold.ring[self.hold.position] };
        let inner = input + SMOOTH_GAIN * late;
        self.hold.run(inner);
        late - SMOOTH_GAIN * inner
    }
}

pub(crate) struct StereoUnit {
    sample_rate: f32,
    spec: StereoSpec,
    neutral: bool,
    delay: [Hold; CHANNELS],
    /// The path to the other ear: a short wait and a gentle low-pass.
    across: [Hold; CHANNELS],
    across_state: [f32; CHANNELS],
    across_keep: f32,
    /// Which input each side starts from, with its sign.
    pick: [[f32; CHANNELS]; CHANNELS],
    /// Width, balance and level in one: out = mix × picked.
    mix: [[f32; CHANNELS]; CHANNELS],
    feed: f32,
    feed_scale: f32,
    /// The widener: the plain delay, or the chain of all-passes.
    widen: f32,
    smooth: bool,
    widen_delay: Hold,
    widen_chain: [AllPass; SMOOTH_SHARES.len()],
}

impl StereoUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate as f32;
        let frames = |ms: f32| (ms * 0.001 * rate) as usize + 1;
        let longest = frames(MAX_CHANNEL_DELAY_MS);
        // Every line as long as its longest setting, now: changing a time
        // later never asks for memory.
        let across = frames(CROSSFEED_DELAY_RANGE_MS.1);
        let across_lines = [Hold::new(across), Hold::new(across)];
        let widest = frames(WIDEN_RANGE_MS.1);
        let mut unit = Self {
            sample_rate: rate,
            spec: StereoSpec::default(),
            neutral: true,
            delay: [Hold::new(longest), Hold::new(longest)],
            across: across_lines,
            across_state: [0.0; CHANNELS],
            across_keep: 0.0,
            pick: [[1.0, 0.0], [0.0, 1.0]],
            mix: [[1.0, 0.0], [0.0, 1.0]],
            feed: 0.0,
            feed_scale: 1.0,
            widen: 0.0,
            smooth: false,
            widen_delay: Hold::new(widest),
            widen_chain: SMOOTH_SHARES.map(|share| AllPass { hold: Hold::new((widest as f32 * share) as usize + 1) }),
        };
        unit.configure(&StereoSpec::default());
        unit
    }

    fn configure(&mut self, spec: &StereoSpec) {
        let spec = spec.sanitised();
        self.spec = spec;
        self.neutral = spec.is_neutral();
        self.delay[0].set((spec.delay_left_ms * 0.001 * self.sample_rate).round() as usize);
        self.delay[1].set((spec.delay_right_ms * 0.001 * self.sample_rate).round() as usize);

        // Which input each side starts from, with its sign.
        let (from_left, from_right) = match (spec.take, spec.swap) {
            (Take::Left, _) => (0, 0),
            (Take::Right, _) => (1, 1),
            (Take::Both, false) => (0, 1),
            (Take::Both, true) => (1, 0),
        };
        let sign = |inverted: bool| if inverted { -1.0f32 } else { 1.0 };
        let mut pick = [[0.0f32; CHANNELS]; CHANNELS];
        pick[0][from_left] = sign(spec.invert_left);
        pick[1][from_right] = sign(spec.invert_right);
        self.pick = pick;

        let gain = 10f32.powf(spec.gain_db / 20.0);
        let left = gain * (1.0 - spec.balance).min(1.0);
        let right = gain * (1.0 + spec.balance).min(1.0);
        let same = (1.0 + spec.width) * 0.5;
        let other = (1.0 - spec.width) * 0.5;
        self.mix = [[left * same, left * other], [right * other, right * same]];
        self.feed = spec.crossfeed * 0.5;
        // What leaks across is added, so the whole is turned down to match.
        self.feed_scale = 1.0 / (1.0 + self.feed);
        let across = ((spec.crossfeed_delay_ms * 0.001 * self.sample_rate).round() as usize).max(1);
        for line in &mut self.across {
            line.set(across);
        }
        self.across_keep = (-std::f32::consts::TAU * spec.crossfeed_hz / self.sample_rate).exp();
        if self.feed == 0.0 {
            self.across_state = [0.0; CHANNELS];
            for line in &mut self.across {
                line.clear();
            }
        }
        self.widen = spec.widen;
        self.smooth = spec.widen_smooth;
        let widen_frames = (spec.widen_ms * 0.001 * self.sample_rate).round() as usize;
        self.widen_delay.set(widen_frames.max(1));
        for (filter, share) in self.widen_chain.iter_mut().zip(SMOOTH_SHARES) {
            filter.hold.set(((widen_frames as f32 * share).round() as usize).max(1));
        }
        if self.widen == 0.0 {
            self.widen_delay.clear();
            for filter in &mut self.widen_chain {
                filter.hold.clear();
            }
        }
    }
}

impl Processor for StereoUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Stereo(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        if self.neutral {
            return;
        }
        let pick = self.pick;
        let mix = self.mix;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let input = [frame[0], frame[1]];
            let mut left = self.delay[0].run(pick[0][0] * input[0] + pick[0][1] * input[1]);
            let mut right = self.delay[1].run(pick[1][0] * input[0] + pick[1][1] * input[1]);
            let mixed = [mix[0][0] * left + mix[0][1] * right, mix[1][0] * left + mix[1][1] * right];
            left = mixed[0];
            right = mixed[1];
            if self.widen > 0.0 {
                // The middle, held back, added to one side and taken from
                // the other: the sum of the sides does not change.
                let mid = (left + right) * 0.5;
                let late = if self.smooth {
                    self.widen_chain.iter_mut().fold(mid, |sound, filter| filter.run(sound))
                } else {
                    self.widen_delay.run(mid)
                };
                left += late * self.widen;
                right -= late * self.widen;
            }
            if self.feed > 0.0 {
                // Each ear also hears the other side, later and duller.
                let late = [self.across[0].run(left), self.across[1].run(right)];
                self.across_state[0] = late[0] + (self.across_state[0] - late[0]) * self.across_keep;
                self.across_state[1] = late[1] + (self.across_state[1] - late[1]) * self.across_keep;
                let (to_right, to_left) = (self.across_state[0], self.across_state[1]);
                left = (left + to_left * self.feed) * self.feed_scale;
                right = (right + to_right * self.feed) * self.feed_scale;
            }
            frame[0] = left;
            frame[1] = right;
        }
        for value in &mut self.across_state {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }

    fn clear(&mut self) {
        for line in self.delay.iter_mut().chain(&mut self.across).chain([&mut self.widen_delay]) {
            line.clear();
        }
        for filter in &mut self.widen_chain {
            filter.hold.clear();
        }
        self.across_state = [0.0; CHANNELS];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(spec: StereoSpec) -> StereoUnit {
        let mut unit = StereoUnit::new(48000);
        unit.apply(&Effect::Stereo(spec));
        unit
    }

    /// Left carries a ramp upwards, right a different ramp downwards.
    fn ramps(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|n| [0.001 * (n + 1) as f32, -0.002 * (n + 1) as f32]).collect()
    }

    #[test]
    fn at_rest_nothing_changes() {
        let original = ramps(480);
        let mut audio = original.clone();
        unit(StereoSpec::default()).run(&mut audio);
        assert_eq!(audio, original);
        assert!(StereoSpec::default().is_neutral());
    }

    #[test]
    fn channels_are_picked_swapped_and_turned_over() {
        let original = ramps(64);
        let run = |spec: StereoSpec| {
            let mut audio = original.clone();
            unit(spec).run(&mut audio);
            audio
        };
        let swapped = run(StereoSpec { swap: true, ..Default::default() });
        assert_eq!((swapped[10], swapped[11]), (original[11], original[10]));
        let left_only = run(StereoSpec { take: Take::Left, ..Default::default() });
        assert_eq!((left_only[10], left_only[11]), (original[10], original[10]));
        let right_only = run(StereoSpec { take: Take::Right, ..Default::default() });
        assert_eq!((right_only[10], right_only[11]), (original[11], original[11]));
        let turned = run(StereoSpec { invert_right: true, ..Default::default() });
        assert_eq!((turned[10], turned[11]), (original[10], -original[11]));
    }

    #[test]
    fn width_balance_and_gain() {
        let original = ramps(64);
        let run = |spec: StereoSpec| {
            let mut audio = original.clone();
            unit(spec).run(&mut audio);
            audio
        };
        let mono = run(StereoSpec { width: 0.0, ..Default::default() });
        let middle = (original[10] + original[11]) * 0.5;
        assert!((mono[10] - middle).abs() < 1e-6 && (mono[11] - middle).abs() < 1e-6);
        let right = run(StereoSpec { balance: 1.0, ..Default::default() });
        assert_eq!((right[10], right[11]), (0.0, original[11]));
        let half_left = run(StereoSpec { balance: -0.5, ..Default::default() });
        assert!((half_left[10] - original[10]).abs() < 1e-7 && (half_left[11] - original[11] * 0.5).abs() < 1e-7);
        let louder = run(StereoSpec { gain_db: 6.0206, ..Default::default() });
        assert!((louder[10] - original[10] * 2.0).abs() < 1e-5);
        // Twice as wide: the difference between the sides doubles, their sum stays.
        let wide = run(StereoSpec { width: 2.0, ..Default::default() });
        assert!(((wide[10] - wide[11]) - 2.0 * (original[10] - original[11])).abs() < 1e-6);
        assert!(((wide[10] + wide[11]) - (original[10] + original[11])).abs() < 1e-6);
    }

    #[test]
    fn a_channel_is_held_back_by_the_set_time() {
        for rate in [44100u32, 48000, 192000] {
            let mut unit = StereoUnit::new(rate);
            unit.apply(&Effect::Stereo(StereoSpec { delay_right_ms: 10.0, ..Default::default() }));
            let frames = rate as usize / 10;
            let mut audio = vec![0.0f32; frames * CHANNELS];
            audio[0] = 1.0;
            audio[1] = 1.0;
            unit.run(&mut audio);
            let late = (rate as f32 * 0.01).round() as usize;
            assert_eq!(audio[0], 1.0, "{rate}: left is on time");
            assert_eq!(audio[1], 0.0);
            assert_eq!(audio[late * CHANNELS + 1], 1.0, "{rate}: right comes 10 ms later");
        }
    }

    #[test]
    fn crossfeed_brings_one_side_to_the_other_ear_and_keeps_the_level() {
        let rate = 48000u32;
        let mut unit = StereoUnit::new(rate);
        unit.apply(&Effect::Stereo(StereoSpec { crossfeed: 1.0, ..Default::default() }));
        // A low tone on the left only.
        let mut audio = vec![0.0f32; rate as usize * CHANNELS];
        for (n, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            frame[0] = (std::f64::consts::TAU * 150.0 * n as f64 / rate as f64).sin() as f32 * 0.5;
        }
        unit.run(&mut audio);
        let rms = |channel: usize| {
            let tail = &audio[audio.len() / 2..];
            (tail.chunks_exact(CHANNELS).map(|frame| (frame[channel] as f64).powi(2)).sum::<f64>() / (tail.len() / 2) as f64).sqrt()
        };
        let (left, right) = (rms(0), rms(1));
        assert!(right > 0.08 && right < left, "left {left}, right {right}");
        assert!(left < 0.5 * std::f64::consts::FRAC_1_SQRT_2 + 1e-3);

        let nan = f32::NAN;
        let mut unit = StereoUnit::new(rate);
        let wild = StereoSpec { width: nan, balance: 9.0, gain_db: nan, delay_left_ms: 1e9, crossfeed: nan, crossfeed_delay_ms: 1e9, crossfeed_hz: nan, widen: nan, widen_ms: -4.0, ..Default::default() };
        unit.apply(&Effect::Stereo(wild));
        let mut audio = ramps(4800);
        unit.run(&mut audio);
        assert!(audio.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn the_crossfeed_waits_and_dulls_as_set() {
        for rate in [44100u32, 48000, 192000] {
            let mut unit = StereoUnit::new(rate);
            unit.apply(&Effect::Stereo(StereoSpec { crossfeed: 1.0, crossfeed_delay_ms: 1.0, crossfeed_hz: 3000.0, ..Default::default() }));
            let mut audio = vec![0.0f32; rate as usize / 50 * CHANNELS];
            audio[0] = 1.0;
            unit.run(&mut audio);
            let first = audio.chunks_exact(CHANNELS).position(|frame| frame[1] != 0.0).unwrap();
            assert_eq!(first, (rate as f32 * 0.001).round() as usize, "{rate}");
        }
        // A lower cutoff lets less of a high tone across.
        let across = |hz: f32| {
            let rate = 48000u32;
            let mut unit = StereoUnit::new(rate);
            unit.apply(&Effect::Stereo(StereoSpec { crossfeed: 1.0, crossfeed_hz: hz, ..Default::default() }));
            let mut audio: Vec<f32> = (0..rate as usize / 2).flat_map(|n| [(std::f32::consts::TAU * 4000.0 * n as f32 / rate as f32).sin(), 0.0]).collect();
            unit.run(&mut audio);
            audio[audio.len() / 2..].chunks_exact(CHANNELS).map(|frame| frame[1].abs()).fold(0.0f32, f32::max)
        };
        assert!(across(300.0) < across(3000.0) * 0.2, "{} {}", across(300.0), across(3000.0));
        // An old setting without these gets the old fixed values.
        let old: StereoSpec = serde_json::from_str(r#"{"crossfeed":0.5}"#).unwrap();
        assert_eq!((old.crossfeed_delay_ms, old.crossfeed_hz), (CROSSFEED_DELAY_MS, CROSSFEED_CUTOFF_HZ));
        assert!(StereoSpec { crossfeed_hz: 1000.0, widen_ms: 3.0, ..Default::default() }.is_neutral());
    }

    #[test]
    fn widening_a_mono_sound_keeps_it_whole_in_mono() {
        let mut noise = 1u32;
        let mut next = || {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            noise as f32 / u32::MAX as f32 - 0.5
        };
        for rate in [44100u32, 48000, 192000] {
            let original: Vec<f32> = (0..rate as usize / 2).flat_map(|_| {
                let value = next() * 0.5;
                [value, value]
            }).collect();
            for smooth in [false, true] {
                let mut unit = StereoUnit::new(rate);
                unit.apply(&Effect::Stereo(StereoSpec { widen: 1.0, widen_smooth: smooth, ..Default::default() }));
                let mut audio = original.clone();
                unit.run(&mut audio);
                // Added together, the sides are the mono sound, sample for
                // sample: no cancelling, no comb.
                let mut worst = 0.0f32;
                for (out, input) in audio.chunks_exact(CHANNELS).zip(original.chunks_exact(CHANNELS)) {
                    worst = worst.max(((out[0] + out[1]) * 0.5 - input[0]).abs());
                }
                assert!(worst < 1e-6, "{rate} smooth {smooth}: the mono sum is off by {worst}");
                // And the sides are no longer the same: wide.
                let (mut both, mut left, mut right) = (0.0f64, 0.0f64, 0.0f64);
                for frame in audio.chunks_exact(CHANNELS).skip(rate as usize / 10) {
                    both += frame[0] as f64 * frame[1] as f64;
                    left += (frame[0] as f64).powi(2);
                    right += (frame[1] as f64).powi(2);
                }
                let correlation = both / (left * right).sqrt();
                assert!(correlation < 0.2, "{rate} smooth {smooth}: still {correlation:.2} alike");
            }
        }
    }
}
