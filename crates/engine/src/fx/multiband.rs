//! Multiband compressor: the signal is split into frequency bands, each band
//! has a compressor of its own, and the bands are added back together.
//!
//! The split is a Linkwitz-Riley crossover: at each split frequency a
//! fourth-order low-pass and high-pass pair that are in phase with each
//! other, so that neighbouring bands overlap little and add up without a
//! bump or a dip. Lower bands are additionally turned in phase by the same
//! amount the later splits turn the upper ones; with that, bands that are
//! not compressing add up to the original level at every frequency, at any
//! sample rate. Only the phase is turned, which is not heard.

use serde::{Deserialize, Serialize};

use super::eq::{self, Band, BandKind, Coefficients};
use super::{Effect, Processor, Readings};
use crate::dsp::CHANNELS;

/// Most bands the signal can be split into.
pub const MAX_SPLIT_BANDS: usize = 8;
pub const MIN_SPLIT_BANDS: usize = 2;

/// One band and its compressor.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitBand {
    /// Where this band ends and the next begins, Hz. Not used by the last
    /// band, which takes everything that is left.
    pub top_hz: f32,
    /// Switched off, the band passes through untouched.
    pub enabled: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// Gain applied to the band after compression, dB.
    pub gain_db: f32,
    /// Averaging window of the band's level detector; 0 follows peaks.
    pub rms_ms: f32,
    /// Add back half of what a full-scale signal would lose in this band.
    pub auto_makeup: bool,
    /// Let go more slowly the harder the band is working, as the
    /// compressor's own automatic release does.
    pub auto_release: bool,
    /// Measure the band's level after its compression instead of before.
    pub feedback: bool,
}

impl Default for SplitBand {
    fn default() -> Self {
        Self {
            top_hz: 1000.0,
            enabled: true,
            threshold_db: -24.0,
            ratio: 2.0,
            knee_db: 6.0,
            attack_ms: 10.0,
            release_ms: 120.0,
            gain_db: 0.0,
            rms_ms: 0.0,
            auto_makeup: false,
            auto_release: false,
            feedback: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultibandSpec {
    /// Bands from the lowest to the highest.
    pub bands: Vec<SplitBand>,
    /// Gain applied to the sum of the bands, dB.
    pub gain_db: f32,
    /// Hear this band alone, to tell what is in it.
    pub solo: Option<usize>,
}

impl Default for MultibandSpec {
    fn default() -> Self {
        let band = |top_hz: f32| SplitBand { top_hz, ..SplitBand::default() };
        Self { bands: vec![band(200.0), band(2000.0), band(6000.0), band(20000.0)], gain_db: 0.0, solo: None }
    }
}

/// A [`MultibandSpec`] of fixed size, checked and cheap to hand around.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    count: usize,
    bands: [SplitBand; MAX_SPLIT_BANDS],
    gain_db: f32,
    solo: Option<usize>,
}

impl MultibandSpec {
    /// The same setting with every value in range and the bands in
    /// ascending order of frequency.
    pub fn sanitised(&self) -> Self {
        let layout = self.layout();
        Self { bands: layout.bands[..layout.count].to_vec(), gain_db: layout.gain_db, solo: layout.solo }
    }

    fn layout(&self) -> Layout {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        let default = SplitBand::default();
        let mut bands = [default; MAX_SPLIT_BANDS];
        let count = self.bands.len().clamp(MIN_SPLIT_BANDS, MAX_SPLIT_BANDS);
        let mut floor = 30.0f32;
        for (index, slot) in bands.iter_mut().enumerate().take(count) {
            let band = self.bands.get(index).copied().unwrap_or(default);
            // Each split sits clearly above the one before it.
            let top_hz = finite(band.top_hz, floor * 4.0).clamp(floor, 20_000.0);
            floor = (top_hz * 1.25).min(20_000.0);
            *slot = SplitBand {
                top_hz,
                enabled: band.enabled,
                threshold_db: finite(band.threshold_db, default.threshold_db).clamp(-70.0, 0.0),
                ratio: finite(band.ratio, default.ratio).clamp(1.0, 100.0),
                knee_db: finite(band.knee_db, default.knee_db).clamp(0.0, 30.0),
                attack_ms: finite(band.attack_ms, default.attack_ms).clamp(0.0, 500.0),
                release_ms: finite(band.release_ms, default.release_ms).clamp(1.0, 5000.0),
                gain_db: finite(band.gain_db, 0.0).clamp(-24.0, 24.0),
                rms_ms: finite(band.rms_ms, 0.0).clamp(0.0, 1000.0),
                auto_makeup: band.auto_makeup,
                auto_release: band.auto_release,
                feedback: band.feedback,
            };
        }
        Layout { count, bands, gain_db: finite(self.gain_db, 0.0).clamp(-24.0, 24.0), solo: self.solo.filter(|band| *band < count) }
    }
}

fn db_to_gain(db: f32) -> f32 {
    (db * 0.115_129_255).exp()
}

fn smoothing(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 { 0.0 } else { (-1000.0 / (ms * sample_rate)).exp() }
}

/// A fourth-order filter on one channel: the same second-order section twice.
#[derive(Clone, Copy)]
struct Fourth {
    c: Coefficients,
    state: [f64; 4],
}

const UNITY: Coefficients = [1.0, 0.0, 0.0, 0.0, 0.0];

impl Fourth {
    fn new() -> Self {
        Self { c: UNITY, state: [0.0; 4] }
    }

    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        let c = &self.c;
        let x = input as f64;
        let y = c[0] * x + self.state[0];
        self.state[0] = c[1] * x - c[3] * y + self.state[1];
        self.state[1] = c[2] * x - c[4] * y;
        let z = c[0] * y + self.state[2];
        self.state[2] = c[1] * y - c[3] * z + self.state[3];
        self.state[3] = c[2] * y - c[4] * z;
        z as f32
    }
}

/// A second-order filter on one channel.
#[derive(Clone, Copy)]
struct Second {
    c: Coefficients,
    state: [f64; 2],
}

impl Second {
    fn new() -> Self {
        Self { c: UNITY, state: [0.0; 2] }
    }

    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        let c = &self.c;
        let x = input as f64;
        let y = c[0] * x + self.state[0];
        self.state[0] = c[1] * x - c[3] * y + self.state[1];
        self.state[1] = c[2] * x - c[4] * y;
        y as f32
    }
}

/// Everything that happens at one split frequency, for one channel.
#[derive(Clone, Copy)]
struct Split {
    low: Fourth,
    high: Fourth,
}

fn flush(state: &mut [f64]) {
    for value in state {
        if value.abs() < 1e-30 {
            *value = 0.0;
        }
    }
}

/// The compressor of one band.
#[derive(Clone, Copy)]
struct Squeeze {
    enabled: bool,
    threshold_db: f32,
    slope: f32,
    knee_db: f32,
    /// Below this linear level the band is not compressed.
    curve_start: f32,
    attack: f32,
    release: f32,
    release_ms: f32,
    sample_rate: f32,
    auto_release: bool,
    feedback: bool,
    /// The make-up gain as it is now, and where it is going: a new one is
    /// glided to over a block (stepped at once, a click).
    makeup: f32,
    makeup_to: f32,
    rms: f32,
    power: f32,
    held_db: f32,
    reduction_db: f32,
    /// The release factor in use; it moves with the reduction when the
    /// release is automatic.
    release_now: f32,
    countdown: u32,
    /// What the band put out last, before its make-up gain: what a
    /// feedback detector listens to. Without the make-up, so that turning
    /// the band up does not make it compress harder.
    last_level: f32,
}

impl Squeeze {
    fn new() -> Self {
        Self {
            enabled: false,
            threshold_db: 0.0,
            slope: 0.0,
            knee_db: 0.0,
            curve_start: 1.0,
            attack: 0.0,
            release: 0.0,
            release_ms: 0.0,
            sample_rate: 48000.0,
            auto_release: false,
            feedback: false,
            makeup: 1.0,
            makeup_to: 1.0,
            rms: 0.0,
            power: 0.0,
            held_db: 0.0,
            reduction_db: 0.0,
            release_now: 0.0,
            countdown: 0,
            last_level: 0.0,
        }
    }

    fn configure(&mut self, band: &SplitBand, sample_rate: f32, fresh: bool) {
        self.enabled = band.enabled;
        self.threshold_db = band.threshold_db;
        self.slope = 1.0 - 1.0 / band.ratio;
        self.knee_db = band.knee_db;
        self.curve_start = db_to_gain(band.threshold_db - band.knee_db / 2.0);
        self.attack = smoothing(band.attack_ms, sample_rate);
        self.release = smoothing(band.release_ms, sample_rate);
        self.release_now = self.release;
        self.release_ms = band.release_ms;
        self.sample_rate = sample_rate;
        self.auto_release = band.auto_release;
        self.feedback = band.feedback;
        self.rms = smoothing(band.rms_ms, sample_rate);
        // Automatic make-up: half of what full scale would lose.
        let automatic = if band.auto_makeup { -band.threshold_db * self.slope / 2.0 } else { 0.0 };
        self.makeup_to = db_to_gain(band.gain_db + automatic);
        if fresh {
            self.makeup = self.makeup_to;
        }
    }

    fn forget(&mut self) {
        self.held_db = 0.0;
        self.reduction_db = 0.0;
        self.power = 0.0;
        self.last_level = 0.0;
        self.release_now = self.release;
        self.countdown = 0;
    }

    /// The gain for this band, given the louder of its two channels right
    /// now (`level`), and the band itself so that a feedback detector can
    /// hear what comes out of it.
    #[inline]
    fn gain(&mut self, level: f32) -> f32 {
        if !self.enabled {
            return 1.0;
        }
        let level = if self.feedback { self.last_level } else { level };
        let level = if self.rms > 0.0 {
            let square = level * level;
            self.power = square + (self.power - square) * self.rms;
            self.power.sqrt()
        } else {
            level
        };
        // With automatic release, the harder the band works the slower it
        // lets go. Recomputed now and then, not for every sample.
        if self.auto_release {
            if self.countdown == 0 {
                self.countdown = 32;
                let wanted_ms = self.release_ms.max(AUTO_RELEASE_MS_PER_DB * self.reduction_db);
                self.release_now = smoothing(wanted_ms, self.sample_rate);
            }
            self.countdown -= 1;
        }
        let wanted = if level > self.curve_start && self.slope > 0.0 {
            let over = 20.0 * level.log10() - self.threshold_db;
            if self.knee_db > 0.0 && over.abs() * 2.0 <= self.knee_db {
                self.slope * (over + self.knee_db / 2.0).powi(2) / (2.0 * self.knee_db)
            } else {
                self.slope * over.max(0.0)
            }
        } else {
            0.0
        };
        // Held through the release time, then approached with the attack.
        self.held_db = wanted.max(wanted + (self.held_db - wanted) * self.release_now);
        self.reduction_db = self.held_db + (self.reduction_db - self.held_db) * self.attack;
        if self.reduction_db < 1e-4 {
            if wanted == 0.0 && self.held_db < 1e-4 {
                self.held_db = 0.0;
                self.reduction_db = 0.0;
            }
            self.makeup
        } else {
            db_to_gain(-self.reduction_db) * self.makeup
        }
    }

    /// Remember what the band put out, for the feedback detector.
    #[inline]
    fn heard(&mut self, level: f32, gain: f32) {
        if self.feedback {
            self.last_level = if self.enabled { level * gain / self.makeup } else { level };
        }
    }
}

/// With automatic release, a band's release time is at least this long for
/// every decibel it is currently taking away; the same rule as the
/// compressor's.
const AUTO_RELEASE_MS_PER_DB: f32 = super::CompressorSpec::AUTO_RELEASE_MS_PER_DB;

/// How long a split takes to reach a new frequency, s.
const CROSSOVER_GLIDE_SECONDS: f32 = 0.005;

pub(crate) struct MultibandUnit {
    sample_rate: f32,
    layout: Layout,
    /// The crossover at the top of each band but the last.
    splits: [[Split; CHANNELS]; MAX_SPLIT_BANDS - 1],
    /// `align[band][split]` turns a band's phase the way a later split
    /// turns the bands above it.
    align: [[[Second; CHANNELS]; MAX_SPLIT_BANDS - 1]; MAX_SPLIT_BANDS - 1],
    squeezes: [Squeeze; MAX_SPLIT_BANDS],
    /// A split moved to a new frequency: how much its low-pass, high-pass
    /// and all-pass coefficients change each sample, and for how many
    /// samples more (stepped at once, the crossover rang: a click).
    glides: [([Coefficients; 3], u32); MAX_SPLIT_BANDS - 1],
    /// The overall gain as it is now.
    master_now: f32,
    deepest_db: f32,
    /// The deepest reduction of each band since the window last asked.
    band_deepest_db: [f32; MAX_SPLIT_BANDS],
}

impl MultibandUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let mut unit = Self {
            sample_rate: sample_rate as f32,
            layout: MultibandSpec::default().layout(),
            splits: [[Split { low: Fourth::new(), high: Fourth::new() }; CHANNELS]; MAX_SPLIT_BANDS - 1],
            align: [[[Second::new(); CHANNELS]; MAX_SPLIT_BANDS - 1]; MAX_SPLIT_BANDS - 1],
            squeezes: [Squeeze::new(); MAX_SPLIT_BANDS],
            glides: [([[0.0; 5]; 3], 0); MAX_SPLIT_BANDS - 1],
            master_now: 1.0,
            deepest_db: 0.0,
            band_deepest_db: [0.0; MAX_SPLIT_BANDS],
        };
        unit.configure(MultibandSpec::default().layout(), true);
        unit
    }

    fn configure(&mut self, layout: Layout, fresh: bool) {
        // A different number of bands is a different split altogether: it
        // starts afresh, nothing glided.
        let regrouped = layout.count != self.layout.count;
        let at_once = fresh || regrouped;
        if at_once {
            self.master_now = db_to_gain(layout.gain_db);
        }
        for index in 0..layout.count {
            let band = &layout.bands[index];
            self.squeezes[index].configure(band, self.sample_rate, at_once);
            if index + 1 < layout.count && (at_once || band.top_hz != self.layout.bands[index].top_hz) {
                let shape = |kind: BandKind| {
                    let band = Band::new(kind, band.top_hz, 0.0, std::f32::consts::FRAC_1_SQRT_2);
                    eq::coefficients(&band, self.sample_rate as f64)
                };
                let (low, high, turn) = (shape(BandKind::LowPass), shape(BandKind::HighPass), shape(BandKind::AllPass));
                if at_once {
                    self.glides[index].1 = 0;
                    for split in &mut self.splits[index] {
                        split.low.c = low;
                        split.high.c = high;
                    }
                    for band in &mut self.align {
                        for filter in &mut band[index] {
                            filter.c = turn;
                        }
                    }
                } else {
                    let samples = (CROSSOVER_GLIDE_SECONDS * self.sample_rate).max(1.0) as u32;
                    let step = |to: Coefficients, now: Coefficients| std::array::from_fn(|k| (to[k] - now[k]) / f64::from(samples));
                    let split = &self.splits[index][0];
                    self.glides[index] = ([step(low, split.low.c), step(high, split.high.c), step(turn, self.align[0][index][0].c)], samples);
                }
            }
        }
        self.layout = layout;
        if regrouped {
            // A different number of bands is a different split altogether.
            self.forget();
        }
    }
}

impl MultibandUnit {
    fn forget(&mut self) {
        for split in self.splits.iter_mut().flatten() {
            split.low.state = [0.0; 4];
            split.high.state = [0.0; 4];
        }
        for filter in self.align.iter_mut().flatten().flatten() {
            filter.state = [0.0; 2];
        }
    }
}

impl Processor for MultibandUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Multiband(spec) = effect {
            let layout = spec.layout();
            if layout != self.layout {
                self.configure(layout, false);
            }
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let count = self.layout.count;
        let solo = self.layout.solo;
        let master_to = db_to_gain(self.layout.gain_db);
        let frames = (stereo.len() / CHANNELS).max(1) as f32;
        let master_step = (master_to - self.master_now) / frames;
        let mut makeup_steps = [0.0f32; MAX_SPLIT_BANDS];
        for (step, squeeze) in makeup_steps.iter_mut().zip(&self.squeezes).take(count) {
            *step = (squeeze.makeup_to - squeeze.makeup) / frames;
        }
        let mut deepest = self.band_deepest_db;
        let mut overall = self.deepest_db;
        for (frame_index, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
            let master = self.master_now + master_step * (frame_index + 1) as f32;
            for index in 0..count.saturating_sub(1) {
                let (steps, left) = &mut self.glides[index];
                if *left == 0 {
                    continue;
                }
                *left -= 1;
                let add = |c: &mut Coefficients, step: &Coefficients| c.iter_mut().zip(step).for_each(|(c, step)| *c += step);
                for split in &mut self.splits[index] {
                    add(&mut split.low.c, &steps[0]);
                    add(&mut split.high.c, &steps[1]);
                }
                for band in &mut self.align {
                    for filter in &mut band[index] {
                        add(&mut filter.c, &steps[2]);
                    }
                }
            }
            let mut rest = [frame[0], frame[1]];
            let (mut out_left, mut out_right) = (0.0f32, 0.0f32);
            for (index, deepest) in deepest.iter_mut().enumerate().take(count) {
                let mut band = rest;
                if index + 1 < count {
                    for channel in 0..CHANNELS {
                        let split = &mut self.splits[index][channel];
                        band[channel] = split.low.run(rest[channel]);
                        rest[channel] = split.high.run(rest[channel]);
                        // Keep in step with the bands that go on through
                        // the later splits.
                        for later in index + 1..count - 1 {
                            band[channel] = self.align[index][later][channel].run(band[channel]);
                        }
                    }
                }
                let (left, right) = (band[0], band[1]);
                let squeeze = &mut self.squeezes[index];
                squeeze.makeup += makeup_steps[index];
                let level = left.abs().max(right.abs());
                let gain = squeeze.gain(level);
                squeeze.heard(level, gain);
                *deepest = deepest.max(squeeze.reduction_db);
                overall = overall.max(squeeze.reduction_db);
                if solo.is_none_or(|only| only == index) {
                    out_left += left * gain;
                    out_right += right * gain;
                }
            }
            frame[0] = out_left * master;
            frame[1] = out_right * master;
        }
        for split in self.splits.iter_mut().flatten() {
            flush(&mut split.low.state);
            flush(&mut split.high.state);
        }
        for filter in self.align.iter_mut().flatten().flatten() {
            flush(&mut filter.state);
        }
        self.master_now = master_to;
        for squeeze in &mut self.squeezes[..count] {
            squeeze.makeup = squeeze.makeup_to;
        }
        self.deepest_db = overall;
        self.band_deepest_db = deepest;
    }

    fn clear(&mut self) {
        self.forget();
        self.squeezes.iter_mut().for_each(Squeeze::forget);
        self.deepest_db = 0.0;
        self.band_deepest_db = [0.0; MAX_SPLIT_BANDS];
    }

    fn reduction_db(&mut self) -> f32 {
        std::mem::take(&mut self.deepest_db)
    }

    fn readings(&mut self) -> Option<Readings> {
        Some(Readings { bands: std::mem::take(&mut self.band_deepest_db), ..Readings::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, freq: f64, amplitude: f32, frames: usize) -> Vec<f32> {
        let mut audio = vec![0.0f32; frames * CHANNELS];
        for (index, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            let value = (std::f64::consts::TAU * freq * index as f64 / rate as f64).sin() as f32 * amplitude;
            frame[0] = value;
            frame[1] = value;
        }
        audio
    }

    /// Amplitude of the last quarter, taken from its energy: at high
    /// frequencies the samples of a sine rarely land on its crests.
    fn peak_of_tail(audio: &[f32]) -> f32 {
        let tail = &audio[audio.len() * 3 / 4..];
        let energy: f64 = tail.iter().map(|sample| (*sample as f64).powi(2)).sum();
        ((energy / tail.len() as f64).sqrt() * std::f64::consts::SQRT_2) as f32
    }

    fn unit(rate: u32, spec: &MultibandSpec) -> MultibandUnit {
        let mut unit = MultibandUnit::new(rate);
        unit.apply(&Effect::Multiband(spec.clone()));
        unit
    }

    #[test]
    fn bands_that_do_not_compress_add_up_to_the_original_level() {
        for rate in [44100u32, 48000, 192000] {
            for bands in MIN_SPLIT_BANDS..=MAX_SPLIT_BANDS {
                let tops = [80.0, 150.0, 350.0, 800.0, 1500.0, 3000.0, 6000.0, 20000.0];
                let spec = MultibandSpec {
                    bands: (0..bands).map(|i| SplitBand { top_hz: tops[i], ratio: 1.0, ..SplitBand::default() }).collect(),
                    ..MultibandSpec::default()
                };
                // On the splits themselves, between them and far from them.
                for freq in [40.0, 80.0, 150.0, 240.0, 350.0, 800.0, 1500.0, 3000.0, 6000.0, 9000.0, 16000.0] {
                    let mut unit = unit(rate, &spec);
                    let mut audio = tone(rate, freq, 0.25, rate as usize / 2);
                    unit.run(&mut audio);
                    let change = 20.0 * (peak_of_tail(&audio) / 0.25).log10();
                    assert!(change.abs() < 0.1, "{rate} Hz, {bands} bands, {freq} Hz: {change:.3} dB");
                    assert_eq!(unit.reduction_db(), 0.0);
                }
            }
        }
    }

    #[test]
    fn only_the_band_a_sound_is_in_gets_compressed() {
        // The user's own setting: nothing but 2-6 kHz, squeezed hard.
        let idle = SplitBand { ratio: 1.0, threshold_db: 0.0, ..SplitBand::default() };
        let spec = MultibandSpec {
            bands: vec![
                SplitBand { top_hz: 2000.0, ..idle },
                SplitBand { top_hz: 6000.0, threshold_db: -40.0, ratio: 8.0, knee_db: 4.0, attack_ms: 1.0, release_ms: 75.0, ..idle },
                SplitBand { top_hz: 12000.0, ..idle },
                SplitBand { top_hz: 20000.0, ..idle },
            ],
            ..MultibandSpec::default()
        };
        for rate in [48000u32, 192000] {
            let change = |freq: f64| {
                let mut unit = unit(rate, &spec);
                let mut audio = tone(rate, freq, 0.25, rate as usize);
                unit.run(&mut audio);
                20.0 * (peak_of_tail(&audio) / 0.25).log10()
            };
            // A vowel well below the band is left alone. A sound in the
            // middle of it comes down as far as the neighbouring bands
            // allow: what the 24 dB per octave slopes let through to them
            // is not compressed.
            assert!(change(250.0).abs() < 0.5, "{rate}: 250 Hz changed by {:.2} dB", change(250.0));
            assert!(change(3500.0) < -11.0, "{rate}: 3.5 kHz changed by only {:.2} dB", change(3500.0));
            assert!(change(15000.0).abs() < 1.5, "{rate}: 15 kHz changed by {:.2} dB", change(15000.0));
        }
    }

    #[test]
    fn band_gain_and_switch_work() {
        let mut spec = MultibandSpec { bands: vec![SplitBand { top_hz: 500.0, ..SplitBand::default() }; 2], ..MultibandSpec::default() };
        for band in &mut spec.bands {
            band.ratio = 1.0;
        }
        spec.bands[1].gain_db = -12.0;
        let mut audio = tone(48000, 5000.0, 0.25, 48000);
        unit(48000, &spec).run(&mut audio);
        let change = 20.0 * (peak_of_tail(&audio) / 0.25).log10();
        assert!((change - -12.0).abs() < 0.3, "{change:.2} dB");

        // Switched off, a band passes through whatever its settings say.
        spec.bands[1].enabled = false;
        let mut audio = tone(48000, 5000.0, 0.25, 48000);
        unit(48000, &spec).run(&mut audio);
        let change = 20.0 * (peak_of_tail(&audio) / 0.25).log10();
        assert!(change.abs() < 0.1, "{change:.2} dB");
    }

    #[test]
    fn solo_master_gain_and_automatic_make_up() {
        let flat = SplitBand { ratio: 1.0, ..SplitBand::default() };
        let mut spec = MultibandSpec { bands: vec![SplitBand { top_hz: 1000.0, ..flat }, flat], ..MultibandSpec::default() };
        let change = |spec: &MultibandSpec, freq: f64| {
            let mut audio = tone(48000, freq, 0.25, 48000);
            unit(48000, spec).run(&mut audio);
            20.0 * (peak_of_tail(&audio) / 0.25).log10()
        };
        // Solo on the low band: what belongs to the high band is gone.
        spec.solo = Some(0);
        assert!(change(&spec, 200.0).abs() < 0.2, "{}", change(&spec, 200.0));
        assert!(change(&spec, 8000.0) < -40.0, "{}", change(&spec, 8000.0));
        // Master gain applies to everything.
        spec.solo = None;
        spec.gain_db = -6.0;
        assert!((change(&spec, 200.0) - -6.0).abs() < 0.2);
        assert!((change(&spec, 8000.0) - -6.0).abs() < 0.2);
        // Automatic make-up gives back half of what full scale would lose:
        // -24 dB threshold at 4:1 loses 18 dB at full scale, so +9 dB.
        spec.gain_db = 0.0;
        spec.bands[1] = SplitBand { threshold_db: -24.0, ratio: 4.0, knee_db: 0.0, auto_makeup: true, ..flat };
        let quiet = {
            let mut audio = tone(48000, 8000.0, 0.01, 48000);
            unit(48000, &spec).run(&mut audio);
            20.0 * (peak_of_tail(&audio) / 0.01).log10()
        };
        assert!((quiet - 9.0).abs() < 0.3, "{quiet}");
    }

    /// A two-band split at 1 kHz with the upper band set to `upper`.
    fn upper_band(upper: SplitBand) -> MultibandSpec {
        let idle = SplitBand { ratio: 1.0, threshold_db: 0.0, ..SplitBand::default() };
        MultibandSpec { bands: vec![SplitBand { top_hz: 1000.0, ..idle }, upper], ..MultibandSpec::default() }
    }

    #[test]
    fn a_band_with_a_feedback_detector_compresses_less_steeply() {
        let squeeze = SplitBand { threshold_db: -30.0, ratio: 8.0, knee_db: 0.0, attack_ms: 1.0, ..SplitBand::default() };
        for rate in [48000u32, 192000] {
            let change = |band: SplitBand| {
                let mut audio = tone(rate, 6000.0, 1.0, rate as usize);
                unit(rate, &upper_band(band)).run(&mut audio);
                20.0 * (peak_of_tail(&audio) / 1.0).log10()
            };
            // 30 dB over at 8:1: down by 26.25 dB. Hearing its own output,
            // the band sees less to compress.
            let ahead = change(squeeze);
            let behind = change(SplitBand { feedback: true, ..squeeze });
            assert!((ahead - -26.25).abs() < 0.8, "{rate}: {ahead:.2}");
            assert!(behind > ahead + 3.0 && behind < -10.0, "{rate}: feedback {behind:.2} against {ahead:.2}");
            // Its make-up gain does not change how hard it works.
            let louder = change(SplitBand { feedback: true, gain_db: 6.0, ..squeeze });
            assert!((louder - behind - 6.0).abs() < 0.3, "{rate}: {louder:.2} against {behind:.2}");
        }
    }

    #[test]
    fn a_band_with_automatic_release_lets_go_more_slowly_after_working_hard() {
        let rate = 48000u32;
        let squeeze = SplitBand { threshold_db: -30.0, ratio: 10.0, knee_db: 0.0, attack_ms: 1.0, release_ms: 20.0, ..SplitBand::default() };
        // A loud tone, then a quiet one: how long until the quiet one is
        // back within 1 dB of its own level, in ms.
        let recovery = |band: SplitBand| {
            let mut unit = unit(rate, &upper_band(band));
            let mut loud = tone(rate, 5000.0, 1.0, rate as usize);
            unit.run(&mut loud);
            let mut quiet = tone(rate, 5000.0, 0.01, rate as usize);
            unit.run(&mut quiet);
            // The last stretch still held down; the jump from loud to quiet
            // rings through the crossover for a moment first.
            let window = 480;
            let held = quiet
                .chunks(window * CHANNELS)
                .rposition(|chunk| chunk.iter().fold(0.0f32, |a, s| a.max(s.abs())) < 0.01 * 0.891)
                .expect("the band never held the quiet tone down");
            assert!(held + 1 < quiet.len() / (window * CHANNELS), "the band never let go");
            (held + 1) as f64 * window as f64 * 1000.0 / rate as f64
        };
        let plain = recovery(squeeze);
        let automatic = recovery(SplitBand { auto_release: true, ..squeeze });
        assert!(plain < 150.0, "{plain:.0} ms");
        assert!(automatic > plain * 1.8, "automatic {automatic:.0} ms against {plain:.0} ms");
    }

    #[test]
    fn each_band_reports_its_own_reduction() {
        let rate = 48000u32;
        let squeeze = SplitBand { threshold_db: -30.0, ratio: 4.0, knee_db: 0.0, ..SplitBand::default() };
        let spec = MultibandSpec {
            bands: (0..MAX_SPLIT_BANDS)
                .map(|index| SplitBand { top_hz: [100.0, 200.0, 400.0, 800.0, 1600.0, 3200.0, 6400.0, 20000.0][index], ..squeeze })
                .collect(),
            ..MultibandSpec::default()
        };
        let mut unit = unit(rate, &spec);
        // A loud tone in the middle of the band from 1.6 to 3.2 kHz, given
        // a second to settle; what was read meanwhile is thrown away.
        let mut audio = tone(rate, 2260.0, 0.5, rate as usize);
        unit.run(&mut audio);
        unit.readings();
        unit.reduction_db();
        let mut audio = tone(rate, 2260.0, 0.5, rate as usize / 4);
        unit.run(&mut audio);
        let readings = unit.readings().unwrap();
        // The band hears the tone 3.9 dB down (two crossovers, half an
        // octave away each): -9.9 dB, 20.1 over at 4:1 takes 15.1 away.
        // Its neighbours hear it 14 dB further down.
        assert!((readings.bands[5] - 15.1).abs() < 1.0, "{:?}", readings.bands);
        for (index, reduction) in readings.bands.iter().enumerate() {
            if index != 5 {
                assert!(*reduction < readings.bands[5] - 5.0, "{:?}", readings.bands);
            }
        }
        assert!((unit.reduction_db() - readings.bands[5]).abs() < 1e-6);
        // Read and reset.
        assert_eq!(unit.readings().unwrap().bands, [0.0; MAX_SPLIT_BANDS]);
    }

    #[test]
    fn nonsense_settings_are_put_in_order() {
        let nan = f32::NAN;
        let spec = MultibandSpec {
            bands: vec![
                SplitBand { top_hz: 5000.0, ratio: 0.0, threshold_db: nan, ..SplitBand::default() },
                SplitBand { top_hz: 100.0, attack_ms: -3.0, release_ms: nan, ..SplitBand::default() },
                SplitBand { top_hz: nan, gain_db: 900.0, ..SplitBand::default() },
            ],
            gain_db: nan,
            solo: Some(9),
        };
        let tidy = spec.sanitised();
        assert_eq!(tidy.bands.len(), 3);
        // Splits ascend even when they were given out of order.
        assert!(tidy.bands[0].top_hz < tidy.bands[1].top_hz && tidy.bands[1].top_hz <= tidy.bands[2].top_hz);
        assert_eq!(tidy.bands[0].ratio, 1.0);
        let mut audio = tone(48000, 440.0, 0.8, 4800);
        unit(48000, &spec).run(&mut audio);
        assert!(audio.iter().all(|sample| sample.is_finite()));
        // One band is not a multiband compressor; it becomes two.
        assert_eq!(MultibandSpec { bands: vec![SplitBand::default()], ..MultibandSpec::default() }.sanitised().bands.len(), 2);
        assert_eq!(tidy.solo, None);
        assert_eq!(tidy.gain_db, 0.0);
    }
}
