//! This stereo reverb comes from the diffuse hall in the author's Rebeat.
//! The first reflections give the room its size. Sixteen slowly drifting
//! delay lines carry the later sound, losing a little treble on each trip.

use std::f32::consts::TAU;

use serde::{Deserialize, Serialize};

use super::{EchoSpec, Effect, Processor};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReverbSpec {
    /// Size scales both the early reflection times and the feedback line lengths.
    pub size: f32,
    /// The low end of the tail falls by about 60 dB in this many seconds.
    pub decay_seconds: f32,
    /// Higher damping takes more treble out of each reflection.
    pub damping: f32,
    pub pre_delay_ms: f32,
    /// At zero both channels hear the same reflections.
    pub width: f32,
    pub wet_db: f32,
    pub dry_db: f32,
}

impl Default for ReverbSpec {
    fn default() -> Self {
        ReverbPreset::Room.spec()
    }
}

impl ReverbSpec {
    pub const OFF_DB: f32 = EchoSpec::OFF_DB;
    pub const SIZE_RANGE: (f32, f32) = (0.25, 2.0);
    pub const DECAY_RANGE: (f32, f32) = (0.1, 30.0);
    pub const MAX_PRE_DELAY_MS: f32 = 250.0;
    pub const LEVEL_RANGE: (f32, f32) = (Self::OFF_DB, 6.0);

    pub fn sanitised(self) -> Self {
        let default = Self::default();
        let within = |value: f32, (min, max), fallback| {
            if value.is_finite() { value.clamp(min, max) } else { fallback }
        };
        Self {
            size: within(self.size, Self::SIZE_RANGE, default.size),
            decay_seconds: within(self.decay_seconds, Self::DECAY_RANGE, default.decay_seconds),
            damping: within(self.damping, (0.0, 1.0), default.damping),
            pre_delay_ms: within(self.pre_delay_ms, (0.0, Self::MAX_PRE_DELAY_MS), default.pre_delay_ms),
            width: within(self.width, (0.0, 1.5), default.width),
            wet_db: within(self.wet_db, Self::LEVEL_RANGE, default.wet_db),
            dry_db: within(self.dry_db, Self::LEVEL_RANGE, default.dry_db),
        }
    }

    /// The wet and dry levels belong to the mix, so changing them keeps the room preset.
    pub fn preset(&self) -> Option<ReverbPreset> {
        ReverbPreset::ALL
            .into_iter()
            .find(|preset| *self == Self { wet_db: self.wet_db, dry_db: self.dry_db, ..preset.spec() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReverbPreset {
    SmallRoom,
    Room,
    Hall,
    BrightPlate,
    Cathedral,
}

impl ReverbPreset {
    pub const ALL: [Self; 5] = [Self::SmallRoom, Self::Room, Self::Hall, Self::BrightPlate, Self::Cathedral];

    pub fn spec(self) -> ReverbSpec {
        let (size, decay_seconds, damping, pre_delay_ms, width) = match self {
            Self::SmallRoom => (0.30, 0.45, 0.60, 3.0, 0.75),
            Self::Room => (0.60, 1.10, 0.45, 10.0, 0.95),
            Self::Hall => (1.20, 2.60, 0.35, 24.0, 1.10),
            Self::BrightPlate => (0.45, 1.80, 0.08, 12.0, 1.20),
            Self::Cathedral => (1.95, 5.80, 0.48, 42.0, 1.25),
        };
        ReverbSpec { size, decay_seconds, damping, pre_delay_ms, width, wet_db: -12.0, dry_db: 0.0 }
    }
}

const LINES: usize = 16;
// Alternating short and long paths gives both output channels a dense tail.
const LINE_MS: [f32; LINES] =
    [30.9, 68.0, 42.0, 93.1, 49.1, 119.9, 33.2, 71.6, 55.4, 124.7, 35.3, 77.9, 56.8, 108.6, 42.9, 91.7];
const SMEAR_MS: [[f32; 4]; 2] = [[4.77, 7.31, 11.13, 16.07], [5.21, 8.17, 12.39, 17.61]];
const REFLECTIONS: [[(f32, f32); 6]; 2] = [
    [(7.3, 0.9), (12.9, -0.75), (19.7, 0.6), (27.1, 0.5), (36.3, -0.4), (46.9, 0.3)],
    [(9.1, 0.85), (15.3, 0.7), (22.3, -0.6), (30.7, 0.45), (40.1, -0.4), (52.3, -0.3)],
];
const DRIFT_HZ: [[f32; 2]; LINES] = [
    [0.13, 0.31],
    [0.17, 0.43],
    [0.21, 0.57],
    [0.11, 0.71],
    [0.19, 0.83],
    [0.23, 0.97],
    [0.15, 1.13],
    [0.27, 1.27],
    [0.12, 0.37],
    [0.16, 0.49],
    [0.22, 0.61],
    [0.14, 0.77],
    [0.18, 0.89],
    [0.24, 1.03],
    [0.26, 1.19],
    [0.29, 0.53],
];
const DRIFT_MS: f32 = 0.35;
const DRIFT_STRIDE: usize = 8;
// Rebeat uses different polarities for injection and feedback to break up repeated patterns.
const INPUT_POLARITY: usize = 0b1010_0110_1011_0100;
const FEEDBACK_POLARITY: usize = 0b0010_1101_0100_0110;
// Keep the balance and diffusion of the original hall with its controls at their defaults.
const EARLY_LEVEL: f32 = 0.32 * 0.35;
const TAIL_LEVEL: f32 = 0.85 * 0.3525;
const ALL_PASS_GAIN: f32 = 0.75 * 0.74;

pub(super) fn flush(value: f32) -> f32 {
    if value.abs() < 1e-30 { 0.0 } else { value }
}

pub(super) struct DelayLine {
    samples: Vec<f32>,
    length: usize,
    write: usize,
}

impl DelayLine {
    pub(super) fn new(longest: f32) -> Self {
        let length = longest.ceil() as usize + 4;
        Self { samples: vec![0.0; length + 3], length, write: 0 }
    }

    pub(super) fn push(&mut self, value: f32) {
        let value = flush(value);
        self.samples[self.write] = value;
        // Mirroring the first three samples keeps all four neighbours together at the wrap.
        if self.write < 3 {
            self.samples[self.length + self.write] = value;
        }
        self.write += 1;
        if self.write == self.length {
            self.write = 0;
        }
    }

    fn index(&self, lag: usize) -> usize {
        if self.write >= lag { self.write - lag } else { self.write + self.length - lag }
    }

    fn linear(&self, tap: Tap) -> f32 {
        let i = self.index(tap.lag);
        let a = self.samples[i];
        a + tap.fraction * (self.samples[i + 1] - a)
    }

    pub(super) fn cubic(&self, delay: f32) -> f32 {
        let whole = delay as usize;
        let fraction = delay - whole as f32;
        let start = self.index(whole + 2);
        let &[oldest, older, here, newer] = self.samples[start..].first_chunk().unwrap();
        here + 0.5
            * fraction
            * ((older - newer)
                + fraction
                    * ((2.0 * newer - 5.0 * here + 4.0 * older - oldest)
                        + fraction * (3.0 * (here - older) + oldest - newer)))
    }

    pub(super) fn clear(&mut self) {
        self.samples.fill(0.0);
        self.write = 0;
    }
}

#[derive(Clone, Copy)]
struct Tap {
    lag: usize,
    fraction: f32,
}

impl Tap {
    fn new(delay: f32) -> Self {
        let lag = delay.ceil();
        Self { lag: lag as usize, fraction: lag - delay }
    }
}

struct AllPass {
    samples: Vec<f32>,
    write: usize,
}

impl AllPass {
    fn run(&mut self, input: f32) -> f32 {
        let held = self.samples[self.write];
        let value = flush(input + ALL_PASS_GAIN * held);
        self.samples[self.write] = value;
        self.write += 1;
        if self.write == self.samples.len() {
            self.write = 0;
        }
        held - ALL_PASS_GAIN * value
    }
}

fn pole(hz: f32, rate: f32) -> f32 {
    1.0 - (-TAU * hz.min(0.49 * rate) / rate).exp()
}

fn low_pass(state: &mut f32, input: f32, coefficient: f32) -> f32 {
    *state = flush(*state + coefficient * (input - *state));
    *state
}

#[derive(Clone, Copy)]
struct Settings {
    pre_delay: f32,
    reflections: [[Tap; 6]; 2],
    length: [f32; LINES],
    feedback: [f32; LINES],
    damping: f32,
    width: f32,
    wet: f32,
    dry: f32,
}

impl Settings {
    fn new(spec: ReverbSpec, rate: f32) -> Self {
        let samples_per_ms = rate * 0.001;
        let pre_delay = (spec.pre_delay_ms * samples_per_ms).max(2.0);
        let length = LINE_MS.map(|ms| ms * spec.size * samples_per_ms);
        let hz = 20_000.0 * 0.06f32.powf(spec.damping);
        let level = |db| if db <= ReverbSpec::OFF_DB { 0.0 } else { 10f32.powf(db / 20.0) };
        Self {
            pre_delay,
            reflections: REFLECTIONS.map(|side| side.map(|(ms, _)| Tap::new(pre_delay + ms * spec.size * samples_per_ms))),
            length,
            feedback: length.map(|samples| 10f32.powf(-3.0 * samples / (rate * spec.decay_seconds))),
            damping: if hz >= 0.45 * rate { 1.0 } else { pole(hz, rate) },
            width: spec.width,
            wet: level(spec.wet_db),
            dry: level(spec.dry_db),
        }
    }
}

struct Drift {
    phase: [f32; 2],
    increment: [f32; 2],
    offset: f32,
    step: f32,
}

impl Drift {
    fn new(line: usize, rate: f32) -> Self {
        Self {
            phase: std::array::from_fn(|k| ((line * 7 + k * 5) % LINES) as f32 / LINES as f32),
            increment: DRIFT_HZ[line].map(|hz| hz * DRIFT_STRIDE as f32 / rate),
            offset: 0.0,
            step: 0.0,
        }
    }

    fn advance(&mut self, depth: f32) {
        for (phase, increment) in self.phase.iter_mut().zip(self.increment) {
            *phase += increment;
            if *phase >= 1.0 {
                *phase -= 1.0;
            }
        }
        let [a, b] = self.phase.map(|phase| {
            let x = if phase < 0.5 { 2.0 * phase } else { 2.0 * phase - 2.0 };
            let y = 4.0 * x * (1.0 - x.abs());
            y + 0.225 * (y * y.abs() - y)
        });
        self.step = (depth * (0.62 * a + 0.38 * b) - self.offset) / DRIFT_STRIDE as f32;
    }
}

pub(crate) struct ReverbUnit {
    rate: f32,
    pre: [DelayLine; 2],
    smear: [[AllPass; 4]; 2],
    lines: [DelayLine; LINES],
    drift: [Drift; LINES],
    drift_clock: usize,
    loss: [f32; LINES],
    cuts: [[f32; 2]; 2],
    cut_coefficients: [f32; 2],
    spec: ReverbSpec,
    current: Settings,
    next: Settings,
    pending: Option<Settings>,
    fade_position: usize,
    fade_length: usize,
    sounding: bool,
}

impl ReverbUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000) as f32;
        let samples_per_ms = 0.001 * rate;
        let spec = ReverbSpec::default();
        let current = Settings::new(spec, rate);
        let max_size = ReverbSpec::SIZE_RANGE.1;
        Self {
            rate,
            pre: REFLECTIONS.map(|side| {
                let last = side.iter().map(|&(ms, _)| ms).fold(0.0, f32::max);
                DelayLine::new((ReverbSpec::MAX_PRE_DELAY_MS + last * max_size) * samples_per_ms)
            }),
            smear: SMEAR_MS.map(|side| {
                side.map(|ms| AllPass { samples: vec![0.0; (ms * samples_per_ms).round() as usize], write: 0 })
            }),
            lines: LINE_MS.map(|ms| DelayLine::new((ms * max_size + DRIFT_MS) * samples_per_ms)),
            drift: std::array::from_fn(|i| Drift::new(i, rate)),
            drift_clock: 0,
            loss: [0.0; LINES],
            cuts: [[0.0; 2]; 2],
            cut_coefficients: [pole(45.0, rate), pole(16_500.0, rate)],
            spec,
            current,
            next: current,
            pending: None,
            fade_position: 0,
            fade_length: (0.035 * rate).round() as usize,
            sounding: false,
        }
    }

    // A size or pre-delay change can move a tap thousands of samples. Fade between
    // stationary taps so a sustained note keeps its pitch. If another edit arrives
    // during the fade, finish it before taking the latest settings.
    fn frame<const FADING: bool>(&mut self, frame: &mut [f32], fade: f32) {
        let old = &self.current;
        let new = &self.next;
        let blend = |a, b| if FADING { a + fade * (b - a) } else { a };
        let input = [frame[0], frame[1]];
        let mut reflections = [0.0; 2];
        let mut smeared = [0.0; 2];
        for c in 0..2 {
            let pre = &mut self.pre[c];
            let read = |settings: &Settings| {
                let early: f32 = settings.reflections[c]
                    .iter()
                    .zip(REFLECTIONS[c])
                    .map(|(&tap, (_, gain))| gain * pre.linear(tap))
                    .sum();
                (early, pre.cubic(settings.pre_delay))
            };
            let (mut early, mut signal) = read(old);
            if FADING {
                let (next_early, next_signal) = read(new);
                early = blend(early, next_early);
                signal = blend(signal, next_signal);
            }
            reflections[c] = early;
            for section in &mut self.smear[c] {
                signal = section.run(signal);
            }
            smeared[c] = signal;
            pre.push(input[c]);
        }

        let damping = blend(old.damping, new.damping);
        let mut back = [0.0; LINES];
        let mut output = [0.0; 2];
        for (i, feedback) in back.iter_mut().enumerate() {
            let drift = &mut self.drift[i];
            if self.drift_clock == 0 {
                drift.advance(DRIFT_MS * 0.001 * self.rate);
            }
            drift.offset += drift.step;
            let mut signal = self.lines[i].cubic(old.length[i] + drift.offset);
            if FADING {
                signal = blend(signal, self.lines[i].cubic(new.length[i] + drift.offset));
            }
            let heard = low_pass(&mut self.loss[i], signal, damping);
            let sign = |negative: bool| if negative { -heard } else { heard };
            *feedback = sign(FEEDBACK_POLARITY & (1 << i) != 0) * blend(old.feedback[i], new.feedback[i]);
            // Orthogonal rows of the same matrix give each ear a different sum of the tail.
            output[0] += sign((i & 5).count_ones() % 2 == 1);
            output[1] += sign((i & 10).count_ones() % 2 == 1);
        }
        self.drift_clock = (self.drift_clock + 1) % DRIFT_STRIDE;
        // The Hadamard matrix spreads each return across all sixteen lines.
        // Dividing its output by four preserves energy before the next trip.
        for span in [8, 4, 2, 1] {
            for group in back.chunks_exact_mut(2 * span) {
                let (left, right) = group.split_at_mut(span);
                for (a, b) in left.iter_mut().zip(right) {
                    (*a, *b) = (*a + *b, *a - *b);
                }
            }
        }
        for (i, line) in self.lines.iter_mut().enumerate() {
            let feed = if INPUT_POLARITY & (1 << i) != 0 { -0.53 } else { 0.53 };
            line.push(feed * smeared[i % 2] + 0.25 * back[i]);
        }
        for c in 0..2 {
            let wet = TAIL_LEVEL * output[c] + EARLY_LEVEL * reflections[c];
            let high = wet - low_pass(&mut self.cuts[c][0], wet, self.cut_coefficients[0]);
            output[c] = low_pass(&mut self.cuts[c][1], high, self.cut_coefficients[1]);
        }
        let mid = 0.5 * (output[0] + output[1]);
        let side = 0.5 * (output[0] - output[1]) * blend(old.width, new.width);
        let wet = blend(old.wet, new.wet);
        let dry = blend(old.dry, new.dry);
        frame[0] = dry * input[0] + wet * (mid + side);
        frame[1] = dry * input[1] + wet * (mid - side);
    }
}

impl Processor for ReverbUnit {
    fn apply(&mut self, effect: &Effect) {
        let Effect::Reverb(spec) = effect else { return };
        let spec = spec.sanitised();
        if self.spec != spec {
            self.spec = spec;
            let settings = Settings::new(spec, self.rate);
            if self.sounding {
                self.pending = Some(settings);
            } else {
                self.current = settings;
            }
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(2) {
            self.sounding = true;
            if self.fade_position == 0 {
                if let Some(next) = self.pending.take() {
                    self.next = next;
                } else {
                    self.frame::<false>(frame, 0.0);
                    continue;
                }
            }
            self.fade_position += 1;
            let t = self.fade_position as f32 / self.fade_length as f32;
            self.frame::<true>(frame, t * t * (3.0 - 2.0 * t));
            if self.fade_position == self.fade_length {
                self.current = self.next;
                self.fade_position = 0;
            }
        }
    }

    fn clear(&mut self) {
        for line in self.pre.iter_mut().chain(&mut self.lines) {
            line.clear();
        }
        for section in self.smear.iter_mut().flatten() {
            section.samples.fill(0.0);
            section.write = 0;
        }
        self.loss.fill(0.0);
        self.cuts = [[0.0; 2]; 2];
        self.drift = std::array::from_fn(|i| Drift::new(i, self.rate));
        self.drift_clock = 0;
        self.current = Settings::new(self.spec, self.rate);
        self.pending = None;
        self.fade_position = 0;
        self.sounding = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn impulse(unit: &mut ReverbUnit, spec: ReverbSpec, frames: usize) -> Vec<f32> {
        unit.apply(&Effect::Reverb(spec));
        let mut audio = vec![0.0; frames * 2];
        audio[..2].fill(1.0);
        unit.run(&mut audio);
        audio
    }

    #[test]
    fn each_presets_tail_falls_by_sixty_decibels_in_its_decay_time() {
        const RATE: u32 = 48_000;
        for preset in ReverbPreset::ALL {
            let spec = ReverbSpec { dry_db: ReverbSpec::OFF_DB, wet_db: 0.0, ..preset.spec() };
            assert_eq!(spec.preset(), Some(preset));
            let mut unit = ReverbUnit::new(RATE);
            let audio = impulse(&mut unit, spec, ((2.0 * spec.decay_seconds + 0.5) * RATE as f32) as usize);
            // Integrating stereo energy backwards smooths out the individual echoes.
            // Starting at -5 dB leaves the pre-delay out of the measurement.
            let mut remaining: Vec<f64> =
                audio.chunks_exact(2).map(|f| f64::from(f[0]).powi(2) + f64::from(f[1]).powi(2)).collect();
            let mut sum = 0.0;
            for energy in remaining.iter_mut().rev() {
                sum += *energy;
                *energy = sum;
            }
            assert!(sum > 0.0);
            let crossing = |db| remaining.partition_point(|energy| *energy > sum * 10f64.powf(db / 10.0));
            let seconds = (crossing(-65.0) - crossing(-5.0)) as f32 / RATE as f32;
            let target = spec.decay_seconds;
            println!("{preset:?}: {seconds:.3} s (target {target:.2} s)");
            assert!((seconds - target).abs() <= 0.30 * target, "{preset:?}: {seconds} s");
        }
    }

    #[test]
    fn wet_off_passes_the_original_stereo_samples() {
        let mut unit = ReverbUnit::new(44_100);
        unit.apply(&Effect::Reverb(ReverbSpec { wet_db: ReverbSpec::OFF_DB, ..ReverbSpec::default() }));
        let original: Vec<_> = (0..44_100).map(|i| (i as f32 * 0.037).sin()).collect();
        let mut audio = original.clone();
        unit.run(&mut audio);
        assert_eq!(audio, original);
    }

    #[test]
    fn width_spreads_a_mono_impulse_across_the_tail() {
        for width in [0.0, 1.5] {
            let mut unit = ReverbUnit::new(48_000);
            let audio =
                impulse(&mut unit, ReverbSpec { width, dry_db: ReverbSpec::OFF_DB, ..ReverbSpec::default() }, 48_000);
            let tail = &audio[24_000..];
            let difference: f32 = tail.chunks_exact(2).map(|f| (f[0] - f[1]).powi(2)).sum();
            let energy: f32 = tail.iter().map(|x| x * x).sum();
            assert!(energy > 0.0);
            if width == 0.0 {
                assert_eq!(difference, 0.0);
            } else {
                assert!(difference > 0.25 * energy);
            }
        }
    }

    #[test]
    fn silence_brings_the_tail_to_exact_zero() {
        let mut unit = ReverbUnit::new(44_100);
        let audio = impulse(&mut unit, ReverbPreset::SmallRoom.spec(), 44_100 * 6);
        assert!(audio[44_100 / 2..44_100].iter().any(|&sample| sample != 0.0));
        assert!(audio[44_100 * 10..].iter().all(|&sample| sample == 0.0));
    }

    #[test]
    fn the_longest_paths_fit_at_each_rate_and_clear_forgets_them() {
        let spec = ReverbSpec {
            size: 2.0,
            pre_delay_ms: 250.0,
            decay_seconds: 30.0,
            dry_db: ReverbSpec::OFF_DB,
            ..ReverbSpec::default()
        };
        for rate in [44_100, 48_000, 96_000, 192_000] {
            let mut unit = ReverbUnit::new(rate);
            let mut audio = impulse(&mut unit, spec, rate as usize);
            let first = audio.chunks_exact(2).position(|f| f[0] != 0.0).unwrap();
            assert!((first as f32 / rate as f32 - 0.2646).abs() < 2.0 / rate as f32);
            unit.clear();
            audio.fill(0.0);
            unit.run(&mut audio);
            assert!(audio.iter().all(|&sample| sample == 0.0));
        }
    }
}
