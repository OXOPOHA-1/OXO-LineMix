//! Noise suppressor for steady background noise: fans, hiss, hum, room tone.
//!
//! The signal is split into narrow frequency bands (about 47 Hz wide at any
//! sample rate), the noise level in each band is tracked continuously, and
//! every band is turned down by as much as it is noise. Nothing is resampled:
//! at 192 kHz the suppressor simply uses more bands and treats the whole
//! spectrum up to 96 kHz.
//!
//! Latency is the price of looking at frequencies at all, and it is kept low
//! by using windows of different lengths for analysis and for output: each
//! spectrum is taken over 21 ms for sharp frequency resolution, but only the
//! last 5 ms of every processed frame are used, so the audio is delayed by
//! 5 ms rather than 21.
//!
//! The method is classical signal processing, written for this project:
//! speech-presence-driven noise tracking with a minimum-tracking safety net,
//! and a decision-directed Wiener gain. It does not know what a voice is, so
//! it removes steady noise without colouring speech, and it does not remove
//! sudden sounds (keyboard clicks, a door).
//!
//! It never guesses: for the first moments of a stream, before it has heard
//! a quiet instant in every band, it lets everything through. Starting to
//! talk the moment the microphone opens cannot make it mistake the voice for
//! noise.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};

use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// Delay added, to within a fraction of a millisecond at every common rate.
pub(crate) const LATENCY_MS: f32 = 5.3;

/// A noise print has one point every this many Hz, starting at 0 Hz...
pub const PRINT_STEP_HZ: f32 = 50.0;
/// ...and this many of them: up to 24 kHz, where it simply continues level.
pub const PRINT_POINTS: usize = 481;
/// How long the noise is listened to when a print is taken.
pub const PRINT_SECONDS: f32 = 1.5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DenoiseSpec {
    /// How far noise is turned down, dB. More is quieter between words;
    /// past 25 dB or so the voice starts to sound processed.
    pub reduction_db: f32,
    /// Treat the noise as this much louder than measured, dB. Positive
    /// removes more of it and thins the voice; negative is gentler.
    pub bias_db: f32,
    /// Turn everything down by this much more while nobody is speaking, dB.
    /// The suppressor tells speech from noise by the shape of the spectrum,
    /// not by loudness, so a quiet voice still opens it.
    pub pause_db: f32,
    /// How long it stays open after speech was last heard.
    pub hold_ms: f32,
    /// Take the noise from the print below instead of following it. A print
    /// is exact for a noise that does not change (a fan, a hum) and blind to
    /// one that does.
    pub use_print: bool,
    /// Measure a print right now, from what comes in. Never saved: it is a
    /// request, and the answer arrives as a finding of the chain.
    #[serde(skip)]
    pub learn: bool,
    /// The measured noise: its power per Hz in dB at [`PRINT_POINTS`] points
    /// [`PRINT_STEP_HZ`] apart, which does not depend on the sample rate.
    /// Empty when none was taken.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub print: Vec<f32>,
}

impl Default for DenoiseSpec {
    fn default() -> Self {
        Self { reduction_db: 18.0, bias_db: 0.0, pause_db: 6.0, hold_ms: 250.0, use_print: false, learn: false, print: Vec::new() }
    }
}

impl DenoiseSpec {
    pub const MAX_REDUCTION_DB: f32 = 40.0;

    /// Whether there is a print that can be used.
    pub fn has_print(&self) -> bool {
        self.print.len() == PRINT_POINTS && self.print.iter().all(|value| value.is_finite())
    }

    /// The four dials, each within its range.
    fn dials(&self) -> [f32; 4] {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        [
            finite(self.reduction_db, 18.0).clamp(0.0, Self::MAX_REDUCTION_DB),
            finite(self.bias_db, 0.0).clamp(-6.0, 12.0),
            finite(self.pause_db, 6.0).clamp(0.0, Self::MAX_REDUCTION_DB),
            finite(self.hold_ms, 250.0).clamp(0.0, 5000.0),
        ]
    }

    pub fn sanitised(&self) -> Self {
        let [reduction_db, bias_db, pause_db, hold_ms] = self.dials();
        let print = if self.has_print() { self.print.clone() } else { Vec::new() };
        Self { reduction_db, bias_db, pause_db, hold_ms, use_print: self.use_print && !print.is_empty(), learn: self.learn, print }
    }
}

/// Length of the analysis window.
const FRAME_SECONDS: f64 = 0.02;
/// A-priori signal-to-noise ratio assumed when speech is present (15 dB).
const SPEECH_SNR: f32 = 31.6;
/// Time constants of the trackers, in seconds.
const NOISE_SECONDS: f64 = 0.072;
const PRESENCE_SECONDS: f64 = 0.152;
const PRIOR_SECONDS: f64 = 0.495;
const POWER_SECONDS: f64 = 0.03;
/// The safety net looks for the quietest moment in two windows of this length.
const MINIMUM_SECONDS: f64 = 1.5;
/// The very first window is shorter, so that suppression starts soon.
const FIRST_LOOK_SECONDS: f64 = 0.4;
/// Gain reduction is reported for the part of the spectrum a voice lives in.
const METER_LIMIT_HZ: f64 = 8000.0;
/// Speech is looked for between these frequencies: vowels to sibilants.
const SPEECH_FROM_HZ: f64 = 150.0;
const SPEECH_TO_HZ: f64 = 8000.0;
/// Share of that range that has to stand out of the noise for a frame to
/// count as speech. Steady noise alone reaches about 0.11.
const SPEECH_EVIDENCE: f32 = 0.25;
/// A quiet voice only stands out where its strongest harmonics are, below
/// this frequency; there a larger share is asked for, since fewer bands
/// make a noisier count.
const VOICED_TO_HZ: f64 = 2000.0;
const VOICED_EVIDENCE: f32 = 0.35;
/// How quickly the evidence fades, and how quickly the pause attenuation
/// lets go and comes back, in seconds.
const EVIDENCE_SECONDS: f64 = 0.04;
const OPENING_SECONDS: f64 = 0.003;
const CLOSING_SECONDS: f64 = 0.1;
/// How the gain of each band may move. Worked out anew every 2.7 ms for
/// bands 47 Hz wide, a gain left free jumps about wherever a quiet voice
/// is close to the noise: its weaker harmonics come and go, heard as a
/// rasp, and a band that leaps up from the floor at once ticks. So a gain
/// comes up within a few milliseconds (a word keeps its start), goes down
/// slowly, and keeps close to its neighbours (each pass spreads it over one
/// band more on either side).
const GAIN_RISE_SECONDS: f64 = 0.003;
const GAIN_FALL_SECONDS: f64 = 0.12;
const GAIN_SPREAD_PASSES: usize = 4;

pub(crate) struct DenoiseUnit {
    spec: DenoiseSpec,
    /// Analysis length, output window length and step between frames.
    size: usize,
    tail: usize,
    hop: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    analysis: Vec<f32>,
    synthesis: Vec<f32>,

    /// The last `size` input samples per channel, as a ring.
    input: [Vec<f32>; CHANNELS],
    write: usize,
    /// Output still being added to.
    overlap: [Vec<f32>; CHANNELS],
    /// Finished output waiting to be handed out.
    ready: [Vec<f32>; CHANNELS],
    ready_position: usize,
    pending: usize,
    /// Consecutive frames in which both channels were identical / silent.
    equal_run: usize,
    silent_run: usize,

    time: Vec<f32>,
    spectrum: [Vec<Complex<f32>>; CHANNELS],
    scratch: Vec<Complex<f32>>,

    noise: Vec<f32>,
    presence: Vec<f32>,
    /// Estimated clean power of the previous frame.
    clean: Vec<f32>,
    power: Vec<f32>,
    smoothed: Vec<f32>,
    minimum_now: Vec<f32>,
    minimum_before: Vec<f32>,
    gain: Vec<f32>,
    /// The gains as applied: each falls no faster than `fall_keep` lets it,
    /// and none stands far apart from its neighbours.
    applied: Vec<f32>,
    spread: Vec<f32>,
    /// Kept from where a gain was, per frame, when it rises and when it falls.
    fall_keep: f32,
    rise_keep: f32,
    smooth_passes: usize,
    frames: u64,
    /// Frame at which the quietest-moment windows next change over.
    next_rotation: u64,
    first_look_frames: u64,
    minimum_frames: u64,

    floor: f32,
    bias: f32,
    /// Speech detection: the bins looked at, the evidence so far, and how
    /// many more frames the suppressor stays open.
    speech_bins: (usize, usize),
    voiced_to: usize,
    evidence: f32,
    voiced_evidence: f32,
    hold: u32,
    hold_frames: u32,
    frame_seconds: f64,
    /// Gain applied on top while nobody speaks, and where it is right now.
    pause_floor: f32,
    pause: f32,
    evidence_keep: f32,
    opening_keep: f32,
    closing_keep: f32,
    noise_keep: f32,
    presence_keep: f32,
    prior_keep: f32,
    power_keep: f32,
    meter_bins: usize,
    lowest_gain: f32,

    /// Width of one bin in Hz, and what turns power per Hz into the power
    /// one bin shows.
    bin_hz: f32,
    density_to_power: f32,
    /// The noise print laid over this unit's bins, and whether it is in use.
    print_bins: Vec<f32>,
    print_active: bool,
    /// Taking a print: the sum so far, frames summed and frames to go.
    learn_sum: Vec<f32>,
    learn_count: u32,
    learn_left: u32,
    learn_frames: u32,
    /// A finished print waiting to be collected.
    finding: Vec<f32>,
    finding_ready: bool,
}

impl DenoiseUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000) as f64;
        let size = ((rate * FRAME_SECONDS) as usize).next_power_of_two();
        let tail = size / 4;
        let hop = tail / 2;
        let bins = size / 2 + 1;

        // Analysis: a long rise and a short fall. Output: only the last
        // `tail` samples, shaped so that analysis times output is a Hann
        // window, which sums to one when frames overlap by half.
        let rise = size - hop;
        let mut analysis = vec![0.0f32; size];
        for (n, value) in analysis.iter_mut().enumerate() {
            *value = if n < rise {
                (std::f64::consts::PI * n as f64 / (2.0 * rise as f64)).sin() as f32
            } else {
                (std::f64::consts::PI * (n - (size - tail)) as f64 / tail as f64).sin() as f32
            };
        }
        let mut synthesis = vec![0.0f32; tail];
        for (j, value) in synthesis.iter_mut().enumerate() {
            let hann_root = (std::f64::consts::PI * j as f64 / tail as f64).sin();
            *value = if j < hop {
                (hann_root * hann_root / analysis[size - tail + j] as f64) as f32
            } else {
                hann_root as f32
            };
        }

        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch_len = forward.get_scratch_len().max(inverse.get_scratch_len());

        let frame_seconds = hop as f64 / rate;
        let keep = |seconds: f64| (-frame_seconds / seconds).exp() as f32;
        // White noise of power 1 per sample shows this much in every bin,
        // spread over half the sample rate.
        let window_power: f64 = analysis.iter().map(|value| (*value as f64).powi(2)).sum();
        let mut unit = Self {
            spec: DenoiseSpec::default(),
            size,
            tail,
            hop,
            forward,
            inverse,
            analysis,
            synthesis,
            input: [vec![0.0; size], vec![0.0; size]],
            write: 0,
            overlap: [vec![0.0; tail], vec![0.0; tail]],
            ready: [vec![0.0; hop], vec![0.0; hop]],
            ready_position: 0,
            pending: 0,
            equal_run: 0,
            silent_run: size,
            time: vec![0.0; size],
            spectrum: [vec![Complex::default(); bins], vec![Complex::default(); bins]],
            scratch: vec![Complex::default(); scratch_len],
            noise: vec![0.0; bins],
            presence: vec![0.0; bins],
            clean: vec![0.0; bins],
            power: vec![0.0; bins],
            smoothed: vec![0.0; bins],
            minimum_now: vec![f32::MAX; bins],
            minimum_before: vec![f32::MAX; bins],
            gain: vec![1.0; bins],
            applied: vec![1.0; bins],
            spread: vec![1.0; bins],
            fall_keep: keep(GAIN_FALL_SECONDS),
            rise_keep: keep(GAIN_RISE_SECONDS),
            smooth_passes: GAIN_SPREAD_PASSES,
            frames: 0,
            next_rotation: (FIRST_LOOK_SECONDS / frame_seconds).ceil() as u64,
            first_look_frames: (FIRST_LOOK_SECONDS / frame_seconds).ceil() as u64,
            minimum_frames: (MINIMUM_SECONDS / frame_seconds).ceil() as u64,
            floor: 1.0,
            bias: 1.0,
            speech_bins: (
                ((SPEECH_FROM_HZ / rate * size as f64) as usize).clamp(1, bins - 1),
                ((SPEECH_TO_HZ / rate * size as f64) as usize).clamp(2, bins),
            ),
            voiced_to: ((VOICED_TO_HZ / rate * size as f64) as usize).clamp(2, bins),
            evidence: 1.0,
            voiced_evidence: 1.0,
            hold: 0,
            hold_frames: 0,
            frame_seconds,
            pause_floor: 1.0,
            pause: 1.0,
            evidence_keep: keep(EVIDENCE_SECONDS),
            opening_keep: keep(OPENING_SECONDS),
            closing_keep: keep(CLOSING_SECONDS),
            noise_keep: keep(NOISE_SECONDS),
            presence_keep: keep(PRESENCE_SECONDS),
            prior_keep: keep(PRIOR_SECONDS),
            power_keep: keep(POWER_SECONDS),
            meter_bins: ((METER_LIMIT_HZ / rate * size as f64) as usize).clamp(1, bins),
            lowest_gain: 1.0,
            bin_hz: (rate / size as f64) as f32,
            density_to_power: (window_power * rate * 0.5) as f32,
            print_bins: vec![0.0; bins],
            print_active: false,
            learn_sum: vec![0.0; bins],
            learn_count: 0,
            learn_left: 0,
            learn_frames: (PRINT_SECONDS as f64 / frame_seconds).ceil() as u32,
            finding: Vec::with_capacity(PRINT_POINTS),
            finding_ready: false,
        };
        unit.configure(&DenoiseSpec::default());
        unit
    }

    fn configure(&mut self, spec: &DenoiseSpec) {
        let asked_to_learn = spec.learn && !self.spec.learn;
        let print_changed = spec.print != self.spec.print;
        // Kept exactly as given, so that the same setting is recognised; the
        // print's memory is reused.
        self.spec.clone_from(spec);
        let [reduction_db, bias_db, pause_db, hold_ms] = spec.dials();
        self.floor = 10f32.powf(-reduction_db / 20.0);
        // The bias applies to power.
        self.bias = 10f32.powf(bias_db / 10.0);
        self.pause_floor = 10f32.powf(-pause_db / 20.0);
        self.hold_frames = (hold_ms as f64 * 0.001 / self.frame_seconds).ceil() as u32;

        if print_changed && spec.has_print() {
            // Lay the print over this unit's bins.
            for (k, bin) in self.print_bins.iter_mut().enumerate() {
                let at = k as f32 * self.bin_hz / PRINT_STEP_HZ;
                let below = (at as usize).min(PRINT_POINTS - 1);
                let above = (below + 1).min(PRINT_POINTS - 1);
                let db = spec.print[below] + (spec.print[above] - spec.print[below]) * (at - below as f32).clamp(0.0, 1.0);
                *bin = 10f32.powf(db.clamp(-300.0, 60.0) / 10.0) * self.density_to_power;
            }
        }
        self.print_active = spec.use_print && spec.has_print();

        if asked_to_learn {
            self.learn_sum.fill(0.0);
            self.learn_count = 0;
            self.learn_left = self.learn_frames;
            self.finding_ready = false;
            if self.finding.capacity() < PRINT_POINTS {
                // The previous print was collected and took its memory along.
                self.finding = Vec::with_capacity(PRINT_POINTS);
            }
        } else if !spec.learn {
            self.learn_left = 0;
        }
    }

    /// Add the frame just analysed to the print being taken, and finish the
    /// print when enough has been heard.
    fn learn(&mut self) {
        for (sum, power) in self.learn_sum.iter_mut().zip(&self.power) {
            *sum += *power;
        }
        self.learn_count += 1;
        self.learn_left -= 1;
        if self.learn_left > 0 {
            return;
        }
        let last = self.learn_sum.len() - 1;
        let scale = 1.0 / (self.learn_count as f32 * self.density_to_power);
        self.finding.clear();
        for point in 0..PRINT_POINTS {
            let at = point as f32 * PRINT_STEP_HZ / self.bin_hz;
            let below = (at as usize).min(last);
            let above = (below + 1).min(last);
            let mean = self.learn_sum[below] + (self.learn_sum[above] - self.learn_sum[below]) * (at - below as f32).clamp(0.0, 1.0);
            self.finding.push(10.0 * (mean * scale).max(1e-30).log10());
        }
        self.finding_ready = true;
    }

    /// Copy the last `size` samples of a channel out of its ring, windowed,
    /// and take their spectrum.
    fn analyse(&mut self, channel: usize) {
        let (older, newer) = self.input[channel].split_at(self.write);
        let split = newer.len();
        for ((out, sample), window) in self.time[..split].iter_mut().zip(newer).zip(&self.analysis[..split]) {
            *out = sample * window;
        }
        for ((out, sample), window) in self.time[split..].iter_mut().zip(older).zip(&self.analysis[split..]) {
            *out = sample * window;
        }
        let _ = self.forward.process_with_scratch(&mut self.time, &mut self.spectrum[channel], &mut self.scratch);
    }

    /// Apply the gains to a channel's spectrum and add the result to its output.
    fn synthesise(&mut self, channel: usize) {
        let pause = self.pause;
        for (bin, gain) in self.spectrum[channel].iter_mut().zip(&self.applied) {
            *bin *= *gain * pause;
        }
        let _ = self.inverse.process_with_scratch(&mut self.spectrum[channel], &mut self.time, &mut self.scratch);
        let scale = 1.0 / self.size as f32;
        let tail = &self.time[self.size - self.tail..];
        for ((out, sample), window) in self.overlap[channel].iter_mut().zip(tail).zip(&self.synthesis) {
            *out += sample * window * scale;
        }
    }

    /// Hand out the finished part of a channel's output and make room.
    fn advance(&mut self, channel: usize) {
        let overlap = &mut self.overlap[channel];
        self.ready[channel].copy_from_slice(&overlap[..self.hop]);
        overlap.copy_within(self.hop.., 0);
        overlap[self.tail - self.hop..].fill(0.0);
    }

    /// Update the noise estimate from this frame's power and work out how
    /// much of each band to keep.
    fn estimate(&mut self) {
        let first = self.frames == 0;
        let rotate = self.frames + 1 == self.next_rotation;
        if rotate {
            self.next_rotation += self.minimum_frames;
        }
        let exponent_scale = SPEECH_SNR / (1.0 + SPEECH_SNR);
        let mut kept = 0.0f32;
        let mut standing_out = 0.0f32;
        let mut voiced = 0.0f32;
        let (speech_from, speech_to) = self.speech_bins;
        let voiced_to = self.voiced_to.clamp(speech_from + 1, speech_to);
        for k in 0..self.power.len() {
            let power = self.power[k];

            // Safety net: the level a band falls to in its quietest moments
            // is noise, whatever the tracker below believes.
            self.smoothed[k] = if first { power } else { power + (self.smoothed[k] - power) * self.power_keep };
            self.minimum_now[k] = self.minimum_now[k].min(self.smoothed[k]);
            // Not trusted until one whole window has been observed.
            let quietest =
                if self.minimum_before[k] < f32::MAX { self.minimum_now[k].min(self.minimum_before[k]) } else { f32::MAX };
            if rotate {
                self.minimum_before[k] = self.minimum_now[k];
                self.minimum_now[k] = self.smoothed[k];
            }

            // The tracker: where speech is unlikely, the estimate follows the
            // signal; where it is likely, the estimate stays put.
            let noise_now = self.noise[k].max(1e-30);
            let ratio = (power / noise_now * exponent_scale).min(60.0);
            let mut present = 1.0 / (1.0 + (1.0 + SPEECH_SNR) * (-ratio).exp());
            if k >= speech_from && k < speech_to {
                standing_out += present;
                if k < voiced_to {
                    voiced += present;
                }
            }
            self.presence[k] = present + (self.presence[k] - present) * self.presence_keep;
            if self.presence[k] > 0.99 {
                // Never be so sure of speech that the estimate freezes.
                present = present.min(0.99);
            }
            let observed = present * noise_now + (1.0 - present) * power;
            let mut noise = observed + (noise_now - observed) * self.noise_keep;
            if self.print_active {
                // The noise was measured beforehand: nothing to follow.
                noise = self.print_bins[k];
            } else if quietest < f32::MAX {
                noise = noise.max(quietest);
            } else {
                // Nothing is known yet: assume there is no noise at all.
                noise = 0.0;
            }
            self.noise[k] = noise;

            let reference = (noise * self.bias).max(1e-30);
            let posterior = power / reference;
            let prior = self.prior_keep * self.clean[k] / reference + (1.0 - self.prior_keep) * (posterior - 1.0).max(0.0);
            let gain = (prior / (1.0 + prior)).max(self.floor);
            self.clean[k] = gain * gain * power;
            self.gain[k] = gain;
            if k < self.meter_bins {
                kept += gain;
            }
        }
        // What is applied: a gain may rise at once (a word must not lose its
        // start) but falls only so fast, and is evened out with its
        // neighbours.
        // The very first frame has nothing to move from.
        let first = self.frames == 0;
        for (applied, gain) in self.applied.iter_mut().zip(&self.gain) {
            *applied = if first {
                *gain
            } else if *gain > *applied {
                gain + (*applied - gain) * self.rise_keep
            } else {
                gain.max(*applied * self.fall_keep)
            };
        }
        for _ in 0..self.smooth_passes {
            let last = self.applied.len() - 1;
            self.spread[0] = 0.75 * self.applied[0] + 0.25 * self.applied[1];
            for k in 1..last {
                self.spread[k] = 0.25 * self.applied[k - 1] + 0.5 * self.applied[k] + 0.25 * self.applied[k + 1];
            }
            self.spread[last] = 0.25 * self.applied[last - 1] + 0.75 * self.applied[last];
            std::mem::swap(&mut self.applied, &mut self.spread);
        }
        self.frames += 1;

        // Is anybody speaking? Speech makes a good part of the spectrum
        // stand out of the noise at once; noise alone never does. The
        // answer rises at once and fades slowly, the suppressor then stays
        // open for the hold time, and opens far faster than it closes. The
        // frame being judged runs ahead of the audio being finished, so the
        // start of a word is already open when it comes out.
        let evidence = standing_out / speech_to.saturating_sub(speech_from).max(1) as f32;
        self.evidence = evidence.max(evidence + (self.evidence - evidence) * self.evidence_keep);
        let voiced = voiced / (voiced_to - speech_from) as f32;
        self.voiced_evidence = voiced.max(voiced + (self.voiced_evidence - voiced) * self.evidence_keep);
        if self.evidence > SPEECH_EVIDENCE || self.voiced_evidence > VOICED_EVIDENCE {
            self.hold = self.hold_frames.max(1);
        } else if self.hold > 0 {
            self.hold -= 1;
        }
        let target = if self.hold > 0 { 1.0 } else { self.pause_floor };
        let keep = if target > self.pause { self.opening_keep } else { self.closing_keep };
        self.pause = target + (self.pause - target) * keep;
        if (self.pause - target).abs() < 1e-4 {
            self.pause = target;
        }
        self.lowest_gain = self.lowest_gain.min(kept / self.meter_bins as f32 * self.pause);
    }

    /// Process one frame: the newest `hop` samples have just arrived.
    fn transform(&mut self) {
        // Digital silence (a muted microphone): nothing to analyse, and
        // nothing to learn about the room either.
        if self.silent_run >= self.size {
            self.advance(0);
            self.advance(1);
            return;
        }
        // Two identical channels (a mono microphone) need only one transform.
        let mono = self.equal_run >= self.size;

        self.analyse(0);
        if mono {
            for (power, bin) in self.power.iter_mut().zip(&self.spectrum[0]) {
                *power = bin.norm_sqr();
            }
        } else {
            self.analyse(1);
            let (left, right) = self.spectrum.split_at(1);
            for ((power, l), r) in self.power.iter_mut().zip(&left[0]).zip(&right[0]) {
                *power = (l.norm_sqr() + r.norm_sqr()) * 0.5;
            }
        }
        if self.learn_left > 0 {
            self.learn();
        }
        self.estimate();

        self.synthesise(0);
        if mono {
            let (left, right) = self.overlap.split_at_mut(1);
            right[0].copy_from_slice(&left[0]);
        } else {
            self.synthesise(1);
        }
        self.advance(0);
        self.advance(1);
    }
}

impl Processor for DenoiseUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Denoise(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let (left, right) = (frame[0], frame[1]);
            self.input[0][self.write] = left;
            self.input[1][self.write] = right;
            self.write += 1;
            if self.write == self.size {
                self.write = 0;
            }
            self.equal_run = if left == right { self.equal_run.saturating_add(1) } else { 0 };
            self.silent_run = if left == 0.0 && right == 0.0 { self.silent_run.saturating_add(1) } else { 0 };

            self.pending += 1;
            if self.pending == self.hop {
                self.pending = 0;
                self.transform();
                self.ready_position = 0;
            }
            frame[0] = self.ready[0][self.ready_position];
            frame[1] = self.ready[1][self.ready_position];
            self.ready_position += 1;
        }
    }

    fn clear(&mut self) {
        for channel in 0..CHANNELS {
            self.input[channel].fill(0.0);
            self.overlap[channel].fill(0.0);
            self.ready[channel].fill(0.0);
        }
        self.write = 0;
        self.ready_position = 0;
        self.pending = 0;
        self.equal_run = 0;
        self.silent_run = self.size;
        self.noise.fill(0.0);
        self.presence.fill(0.0);
        self.clean.fill(0.0);
        self.smoothed.fill(0.0);
        self.minimum_now.fill(f32::MAX);
        self.minimum_before.fill(f32::MAX);
        self.gain.fill(1.0);
        self.applied.fill(1.0);
        self.evidence = 1.0;
        self.voiced_evidence = 1.0;
        self.hold = 0;
        self.pause = 1.0;
        self.frames = 0;
        self.next_rotation = self.first_look_frames;
        self.lowest_gain = 1.0;
    }

    fn has_finding(&self) -> bool {
        self.finding_ready
    }

    fn finding(&mut self) -> Option<Vec<f32>> {
        if !self.finding_ready {
            return None;
        }
        self.finding_ready = false;
        Some(std::mem::take(&mut self.finding))
    }

    fn latency(&self) -> usize {
        self.tail - 1
    }

    fn reduction_db(&mut self) -> f32 {
        let reduction = -20.0 * self.lowest_gain.max(1e-9).log10();
        self.lowest_gain = 1.0;
        reduction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Noise(u32);

    impl Noise {
        /// Roughly Gaussian white noise with an RMS of `level`.
        fn next(&mut self, level: f32) -> f32 {
            let mut sum = 0.0f32;
            for _ in 0..4 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 17;
                self.0 ^= self.0 << 5;
                sum += self.0 as f32 / u32::MAX as f32 - 0.5;
            }
            // Four uniform values have a variance of 4/12.
            sum * level * 3f32.sqrt()
        }
    }

    fn rms(samples: impl Iterator<Item = f32>) -> f32 {
        let (mut sum, mut count) = (0.0f64, 0usize);
        for sample in samples {
            sum += (sample as f64).powi(2);
            count += 1;
        }
        (sum / count.max(1) as f64).sqrt() as f32
    }

    fn db(ratio: f32) -> f32 {
        20.0 * ratio.max(1e-12).log10()
    }

    fn run(unit: &mut DenoiseUnit, audio: &mut [f32]) {
        // Odd block sizes, as a device would deliver.
        for block in audio.chunks_mut(441 * CHANNELS) {
            unit.run(block);
        }
    }

    #[test]
    fn with_no_reduction_it_is_a_pure_delay() {
        for rate in [44100u32, 48000, 96000, 192000] {
            let mut unit = DenoiseUnit::new(rate);
            unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 0.0, bias_db: 0.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() }));
            let delay = unit.latency();
            assert!((delay as f32 * 1000.0 / rate as f32 - LATENCY_MS).abs() < 0.6, "{rate}: {delay} frames");

            let mut noise = Noise(7);
            let frames = rate as usize / 2;
            let mut original = vec![0.0f32; frames * CHANNELS];
            for frame in original.chunks_exact_mut(CHANNELS) {
                frame[0] = noise.next(0.1);
                frame[1] = noise.next(0.1);
            }
            let mut audio = original.clone();
            run(&mut unit, &mut audio);
            let mut worst = 0.0f32;
            for index in (unit.size + delay) * CHANNELS..audio.len() {
                worst = worst.max((audio[index] - original[index - delay * CHANNELS]).abs());
            }
            assert!(worst < 2e-5, "{rate}: output differs from delayed input by {worst}");
        }
    }

    #[test]
    fn steady_noise_is_turned_down_by_the_requested_amount() {
        for rate in [48000u32, 192000] {
            let mut unit = DenoiseUnit::new(rate);
            unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 20.0, bias_db: 0.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() }));
            let mut noise = Noise(99);
            let frames = rate as usize * 3;
            let mut audio = vec![0.0f32; frames * CHANNELS];
            for frame in audio.chunks_exact_mut(CHANNELS) {
                frame[0] = noise.next(0.01);
                frame[1] = noise.next(0.01);
            }
            let before = rms(audio[frames * CHANNELS * 2 / 3..].iter().copied());
            run(&mut unit, &mut audio);
            let after = rms(audio[frames * CHANNELS * 2 / 3..].iter().copied());
            let change = db(after / before);
            assert!((-21.0..-15.0).contains(&change), "{rate}: noise changed by {change:.1} dB");
            assert!(unit.reduction_db() > 14.0);
        }
    }

    /// Bursts of a harmonic tone, like syllables, over steady noise.
    fn syllables(rate: u32, seconds: usize, noise_level: f32) -> (Vec<f32>, Vec<bool>) {
        let mut noise = Noise(1234);
        let frames = rate as usize * seconds;
        let mut audio = vec![0.0f32; frames * CHANNELS];
        let mut voiced = vec![false; frames];
        for (index, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            let t = index as f64 / rate as f64;
            let in_syllable = (t * 4.0).fract() < 0.6;
            let mut voice = 0.0f64;
            if in_syllable {
                for harmonic in 1..=8 {
                    voice += (std::f64::consts::TAU * 150.0 * harmonic as f64 * t).sin() / harmonic as f64;
                }
                voice *= 0.1;
            }
            // Leave the edges of each burst out of the measurement.
            voiced[index] = (0.1..0.5).contains(&(t * 4.0).fract());
            let hiss = noise.next(noise_level);
            frame[0] = voice as f32 + hiss;
            frame[1] = voice as f32 + hiss;
        }
        (audio, voiced)
    }

    #[test]
    fn a_voice_over_noise_keeps_its_level_while_the_gaps_go_quiet() {
        for rate in [48000u32, 192000] {
            let mut unit = DenoiseUnit::new(rate);
            unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 24.0, bias_db: 0.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() }));
            let (original, voiced) = syllables(rate, 4, 0.003);
            let mut audio = original.clone();
            run(&mut unit, &mut audio);
            let delay = unit.latency();
            let start = rate as usize * 2;

            let level = |audio: &[f32], shift: usize, wanted: bool| {
                rms((start..voiced.len() - shift).filter(|i| voiced[*i] == wanted).map(|i| audio[(i + shift) * CHANNELS]))
            };
            let voice_change = db(level(&audio, delay, true) / level(&original, 0, true));
            assert!(voice_change.abs() < 1.0, "{rate}: the voice changed by {voice_change:.2} dB");

            // Gaps: only frames well inside a pause.
            let gap = |audio: &[f32], shift: usize| {
                rms((start..voiced.len() - shift)
                    .filter(|i| (0.75..0.95).contains(&((*i as f64 / rate as f64) * 4.0).fract()))
                    .map(|i| audio[(i + shift) * CHANNELS]))
            };
            let gap_change = db(gap(&audio, delay) / gap(&original, 0));
            assert!(gap_change < -12.0, "{rate}: the gaps changed by only {gap_change:.1} dB");
        }
    }

    #[test]
    fn identical_channels_stay_identical_and_silence_stays_silent() {
        let mut unit = DenoiseUnit::new(48000);
        unit.apply(&Effect::Denoise(DenoiseSpec::default()));
        let (mut audio, _) = syllables(48000, 1, 0.003);
        run(&mut unit, &mut audio);
        assert!(audio.chunks_exact(CHANNELS).all(|frame| frame[0] == frame[1]));

        let mut silence = vec![0.0f32; 48000 * CHANNELS];
        run(&mut unit, &mut silence);
        assert!(silence[24000 * CHANNELS..].iter().all(|sample| *sample == 0.0));
        // The room was not forgotten while the microphone was muted.
        assert!(unit.noise.iter().skip(4).take(100).all(|noise| *noise > 0.0));
    }

    #[test]
    fn talking_from_the_very_first_moment_is_not_mistaken_for_noise() {
        let rate = 48000u32;
        let mut unit = DenoiseUnit::new(rate);
        unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 30.0, bias_db: 0.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() }));
        // The stream opens in the middle of a word.
        let (original, voiced) = syllables(rate, 1, 0.003);
        let mut audio = original.clone();
        run(&mut unit, &mut audio);
        let delay = unit.latency();
        let level = |audio: &[f32], shift: usize| {
            rms((unit.size..voiced.len() - shift).filter(|i| voiced[*i]).map(|i| audio[(i + shift) * CHANNELS]))
        };
        let change = db(level(&audio, delay) / level(&original, 0));
        assert!(change.abs() < 1.0, "the first second of voice changed by {change:.2} dB");
    }

    /// A second of syllables, a second of nothing but noise, and so on.
    fn phrases(rate: u32, seconds: usize, noise_level: f32, voice_level: f64) -> (Vec<f32>, Vec<f32>) {
        let mut noise = Noise(4321);
        let frames = rate as usize * seconds;
        let mut noisy = vec![0.0f32; frames * CHANNELS];
        let mut clean = vec![0.0f32; frames];
        for (index, frame) in noisy.chunks_exact_mut(CHANNELS).enumerate() {
            let t = index as f64 / rate as f64;
            let talking = t.fract() < 1.0 && (t as usize).is_multiple_of(2);
            let mut voice = 0.0f64;
            if talking && (t * 4.0).fract() < 0.7 {
                // A gliding pitch, as in speech, with a soft start to each
                // syllable.
                let pitch = 130.0 + 40.0 * (t * 1.7).sin();
                let swell = ((t * 4.0).fract() / 0.05).min(1.0);
                for harmonic in 1..=12 {
                    voice += (std::f64::consts::TAU * pitch * harmonic as f64 * t).sin() / harmonic as f64;
                }
                voice *= voice_level * swell;
            }
            clean[index] = voice as f32;
            let hiss = noise.next(noise_level);
            frame[0] = voice as f32 + hiss;
            frame[1] = voice as f32 + hiss;
        }
        (noisy, clean)
    }

    /// RMS of the left channel over the frames, from `start`, for which
    /// `wanted` holds of the time in seconds; `shift` is the output's delay.
    fn level_where(audio: &[f32], rate: u32, start: usize, shift: usize, wanted: impl Fn(f64) -> bool) -> f32 {
        let frames = audio.len() / CHANNELS;
        rms((start..frames - shift).filter(|i| wanted(*i as f64 / rate as f64)).map(|i| audio[(i + shift) * CHANNELS]))
    }

    #[test]
    fn pauses_go_quieter_still_and_words_start_whole() {
        for rate in [48000u32, 192000] {
            let (original, _) = phrases(rate, 8, 0.003, 0.08);
            let run_with = |pause_db: f32| {
                let mut unit = DenoiseUnit::new(rate);
                unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 12.0, bias_db: 0.0, pause_db, hold_ms: 200.0, ..Default::default() }));
                let mut audio = original.clone();
                run(&mut unit, &mut audio);
                (audio, unit.latency())
            };
            let (plain, delay) = run_with(0.0);
            let (deeper, _) = run_with(15.0);
            let start = rate as usize * 2;

            // Well inside a pause, after the hold time: 15 dB further down.
            let in_pause = |t: f64| (t as usize) % 2 == 1 && (0.5..0.95).contains(&t.fract());
            let extra = db(level_where(&deeper, rate, start, delay, in_pause) / level_where(&plain, rate, start, delay, in_pause));
            assert!((-16.5..-12.0).contains(&extra), "{rate}: pauses changed by {extra:.1} dB");

            // While talking, nothing is different, the short gaps between
            // syllables included: they are shorter than the hold time.
            let talking = |t: f64| (t as usize).is_multiple_of(2) && t.fract() > 0.3;
            let voice = db(level_where(&deeper, rate, start, delay, talking) / level_where(&plain, rate, start, delay, talking));
            assert!(voice.abs() < 0.3, "{rate}: speech changed by {voice:.2} dB");

            // The first 40 ms of a phrase, coming straight out of a pause.
            let onset = |t: f64| (t as usize).is_multiple_of(2) && t.fract() < 0.04;
            let first = db(level_where(&deeper, rate, start, delay, onset) / level_where(&original, rate, start, 0, onset));
            assert!(first > -1.5, "{rate}: the start of a phrase lost {first:.2} dB");
        }
    }

    #[test]
    fn a_quiet_voice_still_opens_the_pause() {
        // 20 dB quieter than before, only 10 dB above the hiss.
        let rate = 48000u32;
        let (original, _) = phrases(rate, 8, 0.003, 0.008);
        let run_with = |pause_db: f32| {
            let mut unit = DenoiseUnit::new(rate);
            unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 12.0, bias_db: 0.0, pause_db, hold_ms: 200.0, ..Default::default() }));
            let mut audio = original.clone();
            run(&mut unit, &mut audio);
            (audio, unit.latency())
        };
        let (plain, delay) = run_with(0.0);
        let (deeper, _) = run_with(20.0);
        let talking = |t: f64| (t as usize).is_multiple_of(2) && t.fract() > 0.3;
        let start = rate as usize * 2;
        let voice = db(level_where(&deeper, rate, start, delay, talking) / level_where(&plain, rate, start, delay, talking));
        assert!(voice.abs() < 1.0, "a quiet voice changed by {voice:.2} dB");
    }

    #[test]
    fn a_noise_that_gets_louder_is_followed() {
        let rate = 48000u32;
        let mut unit = DenoiseUnit::new(rate);
        unit.apply(&Effect::Denoise(DenoiseSpec { reduction_db: 20.0, bias_db: 0.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() }));
        let mut noise = Noise(5);
        let mut quiet = vec![0.0f32; rate as usize * CHANNELS];
        quiet.iter_mut().for_each(|sample| *sample = noise.next(0.001));
        run(&mut unit, &mut quiet);
        // A fan switches on: 20 dB more noise, for eight seconds.
        let frames = rate as usize * 8;
        let mut loud = vec![0.0f32; frames * CHANNELS];
        loud.iter_mut().for_each(|sample| *sample = noise.next(0.01));
        let before = rms(loud[frames * CHANNELS * 7 / 8..].iter().copied());
        run(&mut unit, &mut loud);
        let after = rms(loud[frames * CHANNELS * 7 / 8..].iter().copied());
        let change = db(after / before);
        assert!(change < -12.0, "the new noise is only {change:.1} dB quieter after eight seconds");
    }

    fn hum_and_hiss(rate: u32, seconds: usize, seed: u32) -> Vec<f32> {
        let mut noise = Noise(seed);
        let mut audio = vec![0.0f32; rate as usize * seconds * CHANNELS];
        for (index, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            let t = index as f64 / rate as f64;
            let hum = (std::f64::consts::TAU * 100.0 * t).sin() * 0.02 + (std::f64::consts::TAU * 300.0 * t).sin() * 0.01;
            let value = hum as f32 + noise.next(0.004);
            frame[0] = value;
            frame[1] = value;
        }
        audio
    }

    /// Runs the unit over noise with `learn` on and returns the print.
    fn take_print(unit: &mut DenoiseUnit, rate: u32, spec: &DenoiseSpec) -> Vec<f32> {
        unit.apply(&Effect::Denoise(DenoiseSpec { learn: true, ..spec.clone() }));
        assert!(!unit.has_finding());
        let mut audio = hum_and_hiss(rate, 2, 5);
        run(unit, &mut audio);
        assert!(unit.has_finding(), "{rate}: no print after two seconds");
        let print = unit.finding().unwrap();
        assert_eq!(print.len(), PRINT_POINTS);
        assert!(!unit.has_finding());
        print
    }

    #[test]
    fn a_noise_print_shows_the_noise_and_is_the_same_at_every_rate() {
        let spec = DenoiseSpec::default();
        let prints: Vec<Vec<f32>> =
            [44100u32, 48000, 96000, 192000].into_iter().map(|rate| take_print(&mut DenoiseUnit::new(rate), rate, &spec)).collect();
        for print in &prints {
            // The hum at 100 Hz (point 2) stands far above the hiss at 5 kHz (point 100).
            assert!(print[2] - print[100] > 20.0, "hum {} against hiss {}", print[2], print[100]);
        }
        // White noise of 0.004 RMS... the generator is uniform, so only
        // compare rates with each other: the same room gives the same print.
        // The hiss is white up to each rate's own limit, so its density
        // differs by the ratio of the rates; allow for exactly that.
        let hiss = |print: &[f32]| print[40..200].iter().sum::<f32>() / 160.0;
        let expected = |rate: f32| 10.0 * (48000.0 / rate).log10();
        for (print, rate) in prints.iter().zip([44100.0f32, 48000.0, 96000.0, 192000.0]) {
            let difference = hiss(print) - hiss(&prints[1]) - expected(rate);
            assert!(difference.abs() < 1.0, "{rate}: off by {difference:.2} dB");
        }
        let hum = |print: &[f32]| print[1..4].iter().copied().fold(f32::MIN, f32::max);
        for (print, rate) in prints.iter().zip([44100, 48000, 96000, 192000]) {
            assert!((hum(print) - hum(&prints[1])).abs() < 2.0, "{rate}: hum {} against {}", hum(print), hum(&prints[1]));
        }
    }

    #[test]
    fn with_a_print_the_noise_is_gone_from_the_first_moment() {
        let rate = 48000u32;
        let dials = DenoiseSpec { reduction_db: 24.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() };
        let print = take_print(&mut DenoiseUnit::new(rate), rate, &dials);

        // Without a print the suppressor needs a moment to learn the room...
        let level_of_start = |spec: DenoiseSpec| {
            let mut unit = DenoiseUnit::new(rate);
            unit.apply(&Effect::Denoise(spec));
            let original = hum_and_hiss(rate, 1, 77);
            let mut audio = original.clone();
            run(&mut unit, &mut audio);
            // From 50 ms to 300 ms: before the automatic estimate exists.
            let part = |audio: &[f32]| rms(audio[rate as usize / 20 * CHANNELS..rate as usize * 3 / 10 * CHANNELS].iter().copied());
            db(part(&audio) / part(&original))
        };
        let automatic = level_of_start(dials.clone());
        let printed = level_of_start(DenoiseSpec { use_print: true, print: print.clone(), ..dials.clone() });
        assert!(automatic > -3.0, "automatic removed {automatic:.1} dB already");
        assert!(printed < -18.0, "the print removed only {printed:.1} dB");

        // ...and a print taken at one rate works at another.
        let mut unit = DenoiseUnit::new(192000);
        unit.apply(&Effect::Denoise(DenoiseSpec { use_print: true, print, ..dials }));
        let original = hum_and_hiss(192000, 1, 78);
        let mut audio = original.clone();
        run(&mut unit, &mut audio);
        // Only the hum is the same room at both rates (the test hiss is not), so judge by the whole.
        let change = db(rms(audio[audio.len() / 2..].iter().copied()) / rms(original[original.len() / 2..].iter().copied()));
        assert!(change < -15.0, "at 192 kHz the print removed only {change:.1} dB");
    }

    #[test]
    fn a_print_keeps_the_voice_and_a_broken_one_is_ignored() {
        let rate = 48000u32;
        let dials = DenoiseSpec { reduction_db: 24.0, pause_db: 0.0, hold_ms: 0.0, ..Default::default() };
        let print = take_print(&mut DenoiseUnit::new(rate), rate, &dials);
        let mut unit = DenoiseUnit::new(rate);
        unit.apply(&Effect::Denoise(DenoiseSpec { use_print: true, print, ..dials.clone() }));
        // A loud 1 kHz tone over the noise passes at its level.
        let mut audio = hum_and_hiss(rate, 2, 9);
        for (index, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            let value = (std::f64::consts::TAU * 1000.0 * index as f64 / rate as f64).sin() as f32 * 0.3;
            frame[0] += value;
            frame[1] += value;
        }
        let before = rms(audio[audio.len() / 2..].iter().copied());
        run(&mut unit, &mut audio);
        let after = rms(audio[audio.len() / 2..].iter().copied());
        assert!(db(after / before).abs() < 1.0, "the tone changed by {:.2} dB", db(after / before));

        // A print of the wrong length, or with nonsense in it, is no print.
        for broken in [vec![-90.0; 7], vec![f32::NAN; PRINT_POINTS]] {
            let spec = DenoiseSpec { use_print: true, print: broken, ..dials.clone() };
            assert!(!spec.has_print());
            assert!(!spec.sanitised().use_print);
            let mut unit = DenoiseUnit::new(rate);
            unit.apply(&Effect::Denoise(spec));
            let mut audio = hum_and_hiss(rate, 1, 3);
            run(&mut unit, &mut audio);
            assert!(audio.iter().all(|sample| sample.is_finite()));
        }
        // Saved and read back, the print is there and the request to learn is not.
        let spec = DenoiseSpec { learn: true, use_print: true, print: vec![-100.5; PRINT_POINTS], ..dials };
        let read: DenoiseSpec = serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();
        assert!(read.has_print() && read.use_print && !read.learn);
        assert!(!serde_json::to_string(&DenoiseSpec::default()).unwrap().contains("\"print\":"));
    }
}
