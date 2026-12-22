//! A loudness meter: it changes nothing in the sound and tells how loud the
//! sound is at its place in the chain, the way broadcasters and streaming
//! platforms measure it. ITU-R BS.1770-5 (Annex 1) for the loudness and its
//! gating, EBU Tech 3341 (2023) for the momentary and short-term windows,
//! EBU Tech 3342 (2023) for the loudness range; the true peak is found as
//! the limiter finds it ([`super::true_peak`]).
//!
//! The audio thread only adds up: the sound K-weighted, in steps of 100 ms
//! (a quarter of the Recommendation's 400 ms gating block, so that the
//! blocks overlap by the 75 % it asks for), and each block's loudness
//! counted into fixed histograms a tenth of a decibel fine. The gated
//! figures are read off the histograms ten times a second. Nothing is asked
//! of memory once the meter is made, and it measures whether its window is
//! open or not: the figure since the start is right whenever it is looked at.

use serde::{Deserialize, Serialize};

use super::k_weight::{KWeight, LUFS_OFFSET_DB};
use super::true_peak::TruePeak;
use super::{Effect, Loudness, PadAction, Processor, Readings};
use crate::dsp::CHANNELS;

/// A meter has nothing to set: what it shows is in its window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeterSpec {}

/// The step everything is measured in, seconds: BS.1770-5 Annex 1, eq. (3),
/// a 400 ms gating block moved on by a quarter of itself.
const STEP_SECONDS: f64 = 0.1;
/// Steps in the momentary window (EBU Tech 3341 §2.2: 0.4 s; also the
/// gating block of BS.1770) and in the short-term one (3 s).
const MOMENTARY_STEPS: usize = 4;
const SHORT_TERM_STEPS: usize = 30;
/// BS.1770-5 Annex 1, eq. (6) and (7): blocks at or under -70 LKFS are not
/// counted at all, and of the rest only those over the level of the rest
/// less 10 LU.
const ABSOLUTE_GATE: f64 = -70.0;
const RELATIVE_GATE: f64 = -10.0;
/// EBU Tech 3342 §3.1: the loudness range gates its 3 s windows 20 LU under
/// their level and spans the 10th to the 95th percentile of what is left.
const RANGE_GATE: f64 = -20.0;
const RANGE_LOW: f64 = 0.10;
const RANGE_HIGH: f64 = 0.95;
/// The histograms: a tenth of a decibel per bin, from the absolute gate up
/// to +30 LUFS (louder goes in the top bin; its power is still exact).
const BIN_LU: f64 = 0.1;
const BINS: usize = 1000;

/// Loudness of a K-weighted mean square summed over the channels:
/// BS.1770-5 Annex 1, eq. (2), both channels weighted 1.
fn lufs(power: f64) -> f64 {
    f64::from(LUFS_OFFSET_DB) + 10.0 * power.log10()
}

/// Blocks counted by their loudness, with the power of each bin summed, so
/// that the gated level is exact and only which blocks pass a threshold is
/// decided a tenth of a decibel fine.
struct Histogram {
    counts: [u32; BINS],
    powers: [f64; BINS],
    count: u64,
    power: f64,
}

impl Histogram {
    fn new() -> Box<Self> {
        Box::new(Self { counts: [0; BINS], powers: [0.0; BINS], count: 0, power: 0.0 })
    }

    fn clear(&mut self) {
        self.counts.fill(0);
        self.powers.fill(0.0);
        self.count = 0;
        self.power = 0.0;
    }

    fn add(&mut self, power: f64, loudness: f64) {
        if loudness > ABSOLUTE_GATE {
            let bin = (((loudness - ABSOLUTE_GATE) / BIN_LU) as usize).min(BINS - 1);
            self.counts[bin] += 1;
            self.powers[bin] += power;
            self.count += 1;
            self.power += power;
        }
    }

    fn centre(bin: usize) -> f64 {
        ABSOLUTE_GATE + (bin as f64 + 0.5) * BIN_LU
    }

    /// What passes a gate `relative` LU under the level of everything
    /// counted: the first bin that does (its centre over the threshold),
    /// how many blocks, and their power summed.
    fn gated(&self, relative: f64) -> Option<(usize, u64, f64)> {
        if self.count == 0 {
            return None;
        }
        let threshold = lufs(self.power / self.count as f64) + relative;
        let first = (((threshold - ABSOLUTE_GATE) / BIN_LU - 0.5).floor() + 1.0).clamp(0.0, BINS as f64) as usize;
        let count: u64 = self.counts[first..].iter().map(|n| u64::from(*n)).sum();
        let power: f64 = self.powers[first..].iter().sum();
        (count > 0).then_some((first, count, power))
    }

    /// BS.1770-5 Annex 1, eq. (7): the gated loudness.
    fn integrated(&self) -> Option<f64> {
        self.gated(RELATIVE_GATE).map(|(_, count, power)| lufs(power / count as f64))
    }

    /// EBU Tech 3342 §3.1 and its reference code: the spread of the windows
    /// that pass the gate, from the low percentile to the high one.
    fn range(&self) -> Option<f64> {
        let (first, count, _) = self.gated(RANGE_GATE)?;
        let at = |share: f64| {
            // The reference code's rank, counted from 0.
            let rank = ((count - 1) as f64 * share).round() as u64;
            let mut seen = 0u64;
            for (bin, n) in self.counts.iter().enumerate().skip(first) {
                seen += u64::from(*n);
                if seen > rank {
                    return Self::centre(bin);
                }
            }
            Self::centre(BINS - 1)
        };
        Some(at(RANGE_HIGH) - at(RANGE_LOW))
    }
}

pub(crate) struct MeterUnit {
    weights: [KWeight; CHANNELS],
    step_frames: usize,
    /// Frames of the step under way, and their K-weighted squares summed.
    filled: usize,
    sum: f64,
    /// The mean square of each of the last steps, a ring.
    steps: [f64; SHORT_TERM_STEPS],
    at: usize,
    /// Steps since the meter was started over.
    taken: u64,
    /// The gating blocks and the short-term windows.
    blocks: Box<Histogram>,
    windows: Box<Histogram>,
    peak: Box<TruePeak>,
    loudest: f32,
    reading: Loudness,
}

impl MeterUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000) as f32;
        Self {
            weights: [KWeight::new(rate); CHANNELS],
            step_frames: ((f64::from(rate) * STEP_SECONDS).round() as usize).max(1),
            filled: 0,
            sum: 0.0,
            steps: [0.0; SHORT_TERM_STEPS],
            at: 0,
            taken: 0,
            blocks: Histogram::new(),
            windows: Histogram::new(),
            peak: Box::new(TruePeak::new()),
            loudest: 0.0,
            reading: Loudness::default(),
        }
    }

    /// The mean square of the last `count` steps.
    fn mean(&self, count: usize) -> f64 {
        (1..=count).map(|back| self.steps[(self.at + SHORT_TERM_STEPS - back) % SHORT_TERM_STEPS]).sum::<f64>() / count as f64
    }

    fn step(&mut self) {
        let power = self.sum / self.step_frames as f64;
        self.sum = 0.0;
        self.filled = 0;
        for weight in &mut self.weights {
            weight.flush();
        }
        self.steps[self.at] = power;
        self.at = (self.at + 1) % SHORT_TERM_STEPS;
        self.taken += 1;
        let taken = usize::try_from(self.taken).unwrap_or(usize::MAX);
        if taken >= MOMENTARY_STEPS {
            let momentary = self.mean(MOMENTARY_STEPS);
            let loudness = lufs(momentary);
            self.reading.momentary = loudness as f32;
            self.blocks.add(momentary, loudness);
            // A short-term window not yet full shows what it has; only full
            // ones count towards the range.
            let short = self.mean(taken.min(SHORT_TERM_STEPS));
            let loudness = lufs(short);
            self.reading.short_term = loudness as f32;
            if taken >= SHORT_TERM_STEPS {
                self.windows.add(short, loudness);
            }
        }
        self.reading.integrated = self.blocks.integrated().map_or(f32::NEG_INFINITY, |value| value as f32);
        self.reading.range = self.windows.range().map_or(f32::NEG_INFINITY, |value| value as f32);
        self.reading.seconds = (self.taken as f64 * STEP_SECONDS) as f32;
    }

    /// Forget everything measured: the user's Reset.
    fn start_over(&mut self) {
        self.blocks.clear();
        self.windows.clear();
        self.steps = [0.0; SHORT_TERM_STEPS];
        self.at = 0;
        self.taken = 0;
        self.sum = 0.0;
        self.filled = 0;
        self.peak.clear();
        self.loudest = 0.0;
        self.reading = Loudness::default();
    }
}

impl Processor for MeterUnit {
    fn apply(&mut self, _effect: &Effect) {}

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact(CHANNELS) {
            let left = f64::from(self.weights[0].tick(frame[0]));
            let right = f64::from(self.weights[1].tick(frame[1]));
            self.sum += left * left + right * right;
            // Only a peak over the loudest so far can change the reading:
            // under it the rebuilding between samples is skipped.
            let (_, peak) = self.peak.push(frame[0], frame[1], self.loudest);
            self.loudest = self.loudest.max(peak);
            self.filled += 1;
            if self.filled == self.step_frames {
                self.step();
            }
        }
    }

    /// Switched back on, or its line heard again after a mute: the filters
    /// start from silence, but what was measured stays until the user
    /// starts it over.
    fn clear(&mut self) {
        for weight in &mut self.weights {
            weight.clear();
        }
        self.peak.clear();
        self.sum = 0.0;
        self.filled = 0;
    }

    fn readings(&mut self) -> Option<Readings> {
        let true_peak = if self.loudest > 0.0 { 20.0 * self.loudest.log10() } else { f32::NEG_INFINITY };
        Some(Readings { loudness: Some(Loudness { true_peak, ..self.reading }), ..Readings::default() })
    }

    fn event(&mut self, _pad: u64, action: PadAction) {
        if action == PadAction::StartOver {
            self.start_over();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sine on both channels, at a peak level of `dbfs` on each.
    fn tone(rate: u32, hz: f64, dbfs: f64, seconds: f64) -> Vec<f32> {
        let amplitude = 10f64.powf(dbfs / 20.0);
        let frames = (seconds * f64::from(rate)).round() as usize;
        (0..frames).flat_map(|n| [(amplitude * (std::f64::consts::TAU * hz * n as f64 / f64::from(rate)).sin()) as f32; 2]).collect()
    }

    /// EBU Tech 3341 Table 1: 1000 Hz tones of these levels and lengths, one
    /// after the other.
    fn tones(rate: u32, parts: &[(f64, f64)]) -> Vec<f32> {
        parts.iter().flat_map(|&(dbfs, seconds)| tone(rate, 1000.0, dbfs, seconds)).collect()
    }

    /// What the meter reads after `audio`, given in blocks of `block` frames,
    /// with what it read after each block.
    fn measure(rate: u32, audio: &[f32], block: usize) -> (Loudness, Vec<Loudness>) {
        let mut meter = MeterUnit::new(rate);
        let mut audio = audio.to_vec();
        let mut each = Vec::new();
        for part in audio.chunks_mut(block * CHANNELS) {
            meter.run(part);
            each.push(meter.readings().and_then(|readings| readings.loudness).unwrap());
        }
        (*each.last().unwrap(), each)
    }

    fn near(value: f32, wanted: f32, within: f32) -> bool {
        (value - wanted).abs() <= within
    }

    #[test]
    fn a_997_hz_sine_at_minus_23_dbfs_on_both_channels_reads_minus_23_lufs() {
        // BS.1770-5 Annex 1: 0 dBFS at 997 Hz in one channel reads -3.01;
        // two channels at -23 dBFS each read -23.0.
        for rate in [44_100, 48_000, 96_000] {
            let (read, _) = measure(rate, &tone(rate, 997.0, -23.0, 10.0), 480);
            for (name, value) in [("momentary", read.momentary), ("short-term", read.short_term), ("integrated", read.integrated)] {
                assert!(near(value, -23.0, 0.05), "{rate}: {name} {value}");
            }
        }
    }

    #[test]
    fn the_ebu_steady_tones_read_their_level() {
        // EBU Tech 3341 Table 1, cases 1 and 2: M, S and I within 0.1 LU.
        for (level, wanted) in [(-23.0, -23.0f32), (-33.0, -33.0)] {
            let (read, _) = measure(48_000, &tones(48_000, &[(level, 20.0)]), 480);
            for value in [read.momentary, read.short_term, read.integrated] {
                assert!(near(value, wanted, 0.1), "{level} dBFS: {read:?}");
            }
        }
    }

    #[test]
    fn the_ebu_stepped_tones_integrate_to_minus_23_through_both_gates() {
        // EBU Tech 3341 Table 1, cases 3, 4 and 5: I = -23.0 within 0.1 LU.
        let cases: [&[(f64, f64)]; 3] = [
            &[(-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0)],
            &[(-72.0, 10.0), (-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0), (-72.0, 10.0)],
            &[(-26.0, 20.0), (-20.0, 20.1), (-26.0, 20.0)],
        ];
        for (case, parts) in (3..).zip(cases) {
            let (read, _) = measure(48_000, &tones(48_000, parts), 480);
            assert!(near(read.integrated, -23.0, 0.1), "case {case}: {}", read.integrated);
        }
    }

    #[test]
    fn the_ebu_alternating_tones_hold_the_momentary_and_short_term_steady() {
        // EBU Tech 3341 Table 1, case 9: (1.34 s at -20, 1.66 s at -30) five
        // times: S = -23.0 within 0.1, constant after 3 s. Case 12: (0.18 s
        // at -20, 0.22 s at -30) 25 times: M = -23.0, constant after 1 s.
        // Read at every step of 100 ms.
        let rate = 48_000;
        let step = rate as usize / 10;
        let short: Vec<(f64, f64)> = (0..5).flat_map(|_| [(-20.0, 1.34), (-30.0, 1.66)]).collect();
        let (_, each) = measure(rate, &tones(rate, &short), step);
        for (at, read) in each.iter().enumerate().skip(30) {
            assert!(near(read.short_term, -23.0, 0.1), "short-term at {:.1} s: {}", at as f32 / 10.0 + 0.1, read.short_term);
        }
        let momentary: Vec<(f64, f64)> = (0..25).flat_map(|_| [(-20.0, 0.18), (-30.0, 0.22)]).collect();
        let (_, each) = measure(rate, &tones(rate, &momentary), step);
        for (at, read) in each.iter().enumerate().skip(10) {
            assert!(near(read.momentary, -23.0, 0.1), "momentary at {:.1} s: {}", at as f32 / 10.0 + 0.1, read.momentary);
        }
    }

    #[test]
    fn the_ebu_loudness_range_cases_read_their_range() {
        // EBU Tech 3342 Table 1, cases 1 to 4: LRA within 1 LU.
        let cases: [(&[(f64, f64)], f32); 4] = [
            (&[(-20.0, 20.0), (-30.0, 20.0)], 10.0),
            (&[(-20.0, 20.0), (-15.0, 20.0)], 5.0),
            (&[(-40.0, 20.0), (-20.0, 20.0)], 20.0),
            (&[(-50.0, 20.0), (-35.0, 20.0), (-20.0, 20.0), (-35.0, 20.0), (-50.0, 20.0)], 15.0),
        ];
        for (case, (parts, wanted)) in (1..).zip(cases) {
            let (read, _) = measure(48_000, &tones(48_000, parts), 480);
            assert!(near(read.range, wanted, 1.0), "case {case}: {}", read.range);
        }
    }

    #[test]
    fn the_ebu_true_peak_tones_read_their_peak() {
        // EBU Tech 3341 Table 1, cases 15 to 19, at 48 kHz: a sine of a
        // quarter, a sixth or an eighth of the rate, its top between the
        // samples, faded in and out over 10 ms. Within +0.2 / -0.4 dB.
        let rate = 48_000.0;
        let cases = [(4.0, 0.5, 0.0, -6.0f32), (4.0, 0.5, 45.0, -6.0), (6.0, 0.5, 60.0, -6.0), (8.0, 0.5, 67.5, -6.0), (4.0, 1.41, 45.0, 3.0)];
        for (case, (part, amplitude, degrees, wanted)) in (15..).zip(cases) {
            let frames = rate as usize;
            let fade = rate as usize / 100;
            let audio: Vec<f32> = (0..frames)
                .flat_map(|n| {
                    let taper = (n.min(frames - 1 - n) as f64 / fade as f64).min(1.0);
                    let phase = std::f64::consts::TAU * n as f64 / part + f64::to_radians(degrees);
                    [(taper * amplitude * phase.sin()) as f32; 2]
                })
                .collect();
            let (read, _) = measure(48_000, &audio, 480);
            assert!(read.true_peak <= wanted + 0.2 && read.true_peak >= wanted - 0.4, "case {case}: {} dBTP", read.true_peak);
        }
    }

    #[test]
    fn the_sound_passes_bit_for_bit_and_without_delay() {
        let mut meter = MeterUnit::new(48_000);
        let original: Vec<f32> = (0..4800).map(|n| (n as f32 * 0.013).sin() * 0.7).collect();
        let mut audio = original.clone();
        meter.run(&mut audio);
        assert_eq!(audio, original);
        assert_eq!(meter.latency(), 0);
    }

    #[test]
    fn started_over_it_measures_only_what_came_after() {
        let rate = 48_000;
        let mut meter = MeterUnit::new(rate);
        meter.run(&mut tones(rate, &[(-10.0, 5.0)]));
        meter.event(0, PadAction::StartOver);
        assert_eq!(meter.readings().and_then(|readings| readings.loudness), Some(Loudness::default()));
        meter.run(&mut tones(rate, &[(-30.0, 5.0)]));
        let read = meter.readings().and_then(|readings| readings.loudness).unwrap();
        assert!(near(read.integrated, -30.0, 0.1), "{read:?}");
        assert!(near(read.true_peak, -30.0, 0.1), "{read:?}");
        // Cleared (its line heard again after a mute), it keeps what it has.
        meter.clear();
        let kept = meter.readings().and_then(|readings| readings.loudness).unwrap();
        assert_eq!(kept.integrated, read.integrated);
    }

    #[test]
    fn silence_reads_as_nothing_yet() {
        let mut meter = MeterUnit::new(48_000);
        meter.run(&mut vec![0.0; 48_000 * 2 * 5]);
        let read = meter.readings().and_then(|readings| readings.loudness).unwrap();
        assert_eq!(read.integrated, f32::NEG_INFINITY);
        assert_eq!(read.range, f32::NEG_INFINITY);
        assert_eq!(read.true_peak, f32::NEG_INFINITY);
        assert!((read.seconds - 5.0).abs() < 0.01);
    }
}
