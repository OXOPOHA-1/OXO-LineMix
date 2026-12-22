//! Level-driven effects: gate, compressor, limiter.
//!
//! All three look at the louder of the two channels and apply one gain to
//! both, so the stereo image never moves. Times are in milliseconds and are
//! converted for the stream's own sample rate.

use serde::{Deserialize, Serialize};

use super::eq::{self, Band, BandKind, Coefficients};
use super::oversample::Oversampler;
use super::{Effect, Processor, Readings};
use crate::dsp::CHANNELS;
use crate::keys;
use crate::model::Id;

/// Longest look-ahead a limiter can be given.
pub const MAX_LOOKAHEAD_MS: f32 = 20.0;
/// Longest look-ahead a compressor can be given.
pub const MAX_PRECOMP_MS: f32 = 250.0;

fn db_to_gain(db: f32) -> f32 {
    // 10^(db/20)
    (db * 0.115_129_255).exp()
}

fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-9).log10()
}

/// One-pole smoothing factor that covers 63 % of a step in `ms`.
fn smoothing(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 { 0.0 } else { (-1000.0 / (ms * sample_rate)).exp() }
}

fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn frames_for(ms: f32, sample_rate: f32) -> usize {
    (ms * 0.001 * sample_rate).round() as usize
}

// ---------------------------------------------------------------- gate ----

/// Noise gate: turns the line down while the level is below a threshold.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateSpec {
    /// Level that opens the gate, dBFS.
    pub threshold_db: f32,
    /// How far the line is turned down while closed, dB (negative).
    pub range_db: f32,
    /// How quickly it opens.
    pub attack_ms: f32,
    /// How long it stays open after the level has dropped.
    pub hold_ms: f32,
    /// How slowly it closes.
    pub release_ms: f32,
    /// The gate closes this far below the opening threshold, so a level
    /// hovering around the threshold does not make it chatter.
    pub hysteresis_db: f32,
    /// Open this long before the sound arrives: the audio is delayed so
    /// that the gate is already open for the very start of a word. Adds
    /// this much latency.
    pub lookahead_ms: f32,
    /// Averaging window of the level detector; 0 follows peaks.
    pub rms_ms: f32,
    /// Ignore everything below / above these frequencies when deciding
    /// whether to open; 0 = off. A gate that listens to 150-4000 Hz opens
    /// for a voice and not for a rumble or a hiss.
    pub detector_hp_hz: f32,
    pub detector_lp_hz: f32,
    /// Level of the unprocessed signal mixed in, dB; at the bottom it is off.
    pub dry_db: f32,
    /// Work the other way round: let through while quiet, turn down while
    /// loud (ducking).
    pub invert: bool,
    /// Follow the level of this source instead of the line's own sound.
    /// With `invert` this is ducking by another line: music steps back
    /// while the microphone speaks.
    pub key: Option<Id>,
    /// Put out what the detector hears (the line through its high-pass and
    /// low-pass) instead of the gated sound, to set those filters by ear.
    pub listen_detector: bool,
}

impl Default for GateSpec {
    fn default() -> Self {
        Self {
            threshold_db: -45.0,
            range_db: -60.0,
            attack_ms: 1.5,
            hold_ms: 150.0,
            release_ms: 200.0,
            hysteresis_db: 4.0,
            lookahead_ms: 0.0,
            rms_ms: 0.0,
            detector_hp_hz: 0.0,
            detector_lp_hz: 0.0,
            dry_db: Self::DRY_OFF_DB,
            invert: false,
            key: None,
            listen_detector: false,
        }
    }
}

impl GateSpec {
    pub const MIN_RANGE_DB: f32 = -80.0;
    /// At or below this the unprocessed signal is not mixed in at all.
    pub const DRY_OFF_DB: f32 = -60.0;

    pub fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            threshold_db: finite(self.threshold_db, d.threshold_db).clamp(-90.0, 0.0),
            range_db: finite(self.range_db, d.range_db).clamp(Self::MIN_RANGE_DB, 0.0),
            attack_ms: finite(self.attack_ms, d.attack_ms).clamp(0.0, 200.0),
            hold_ms: finite(self.hold_ms, d.hold_ms).clamp(0.0, 3000.0),
            release_ms: finite(self.release_ms, d.release_ms).clamp(1.0, 3000.0),
            hysteresis_db: finite(self.hysteresis_db, d.hysteresis_db).clamp(0.0, 24.0),
            lookahead_ms: finite(self.lookahead_ms, 0.0).clamp(0.0, MAX_PRECOMP_MS),
            rms_ms: finite(self.rms_ms, 0.0).clamp(0.0, 1000.0),
            detector_hp_hz: finite(self.detector_hp_hz, 0.0).clamp(0.0, 20_000.0),
            detector_lp_hz: finite(self.detector_lp_hz, 0.0).clamp(0.0, 20_000.0),
            dry_db: finite(self.dry_db, d.dry_db).clamp(Self::DRY_OFF_DB, 12.0),
            invert: self.invert,
            key: self.key,
            listen_detector: self.listen_detector,
        }
    }
}

/// How long the level detector remembers a peak: long enough to bridge the
/// zero crossings of a low voice.
const GATE_DETECTOR_MS: f32 = 12.0;

pub(crate) struct GateUnit {
    sample_rate: f32,
    spec: GateSpec,
    /// The level of the source this gate follows, if not its own line.
    key: Option<keys::Follow>,
    open_at: f32,
    close_at: f32,
    floor: f32,
    attack: f32,
    release: f32,
    hold_frames: u32,
    detector_decay: f32,
    envelope: f32,
    open: bool,
    hold_left: u32,
    gain: f32,
    lowest_gain: f32,
    delay: Delay,
    /// Filters on the signal the level is measured from: high-pass, low-pass.
    detector: [Option<[Filter; CHANNELS]>; 2],
    rms: f32,
    power: f32,
    dry: f32,
    /// For the window: the loudest the detector heard since it last looked.
    peak_detector: f32,
    peak_in: f32,
    peak_out: f32,
}

impl GateUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let mut unit = Self {
            sample_rate: sample_rate as f32,
            spec: GateSpec::default(),
            key: None,
            open_at: 0.0,
            close_at: 0.0,
            floor: 0.0,
            attack: 0.0,
            release: 0.0,
            hold_frames: 0,
            detector_decay: smoothing(GATE_DETECTOR_MS, sample_rate as f32),
            envelope: 0.0,
            open: false,
            hold_left: 0,
            gain: 0.0,
            lowest_gain: 1.0,
            delay: Delay::new(frames_for(MAX_PRECOMP_MS, sample_rate as f32)),
            detector: [None, None],
            rms: 0.0,
            power: 0.0,
            dry: 0.0,
            peak_detector: 0.0,
            peak_in: 0.0,
            peak_out: 0.0,
        };
        unit.configure(&GateSpec::default());
        unit.gain = unit.floor;
        unit
    }

    fn configure(&mut self, spec: &GateSpec) {
        let spec = spec.sanitised();
        if spec.key != self.spec.key || spec.key.is_some() != self.key.is_some() {
            self.key = spec.key.map(keys::follow);
        }
        set_detector(&mut self.detector, [self.spec.detector_hp_hz, self.spec.detector_lp_hz], [spec.detector_hp_hz, spec.detector_lp_hz], self.sample_rate);
        self.delay.set_frames(frames_for(spec.lookahead_ms, self.sample_rate));
        self.rms = smoothing(spec.rms_ms, self.sample_rate);
        self.dry = if spec.dry_db > GateSpec::DRY_OFF_DB { db_to_gain(spec.dry_db) } else { 0.0 };
        self.spec = spec;
        self.open_at = db_to_gain(spec.threshold_db);
        self.close_at = db_to_gain(spec.threshold_db - spec.hysteresis_db);
        self.floor = if spec.range_db <= GateSpec::MIN_RANGE_DB { 0.0 } else { db_to_gain(spec.range_db) };
        self.attack = smoothing(spec.attack_ms, self.sample_rate);
        self.release = smoothing(spec.release_ms, self.sample_rate);
        self.hold_frames = frames_for(spec.hold_ms, self.sample_rate) as u32;
    }
}

impl Processor for GateUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Gate(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let mut lowest = self.lowest_gain;
        let invert = self.spec.invert;
        let listen = self.spec.listen_detector;
        let (mut peak_detector, mut peak_in, mut peak_out) = (self.peak_detector, self.peak_in, self.peak_out);
        // Somebody else's level: one reading for the whole block.
        let key = self.key.as_ref().map(|cell| cell.read());
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            peak_in = peak_in.max(frame[0].abs()).max(frame[1].abs());
            let (mut heard_left, mut heard_right) = (frame[0], frame[1]);
            for filters in self.detector.iter_mut().flatten() {
                heard_left = filters[0].run(heard_left);
                heard_right = filters[1].run(heard_right);
            }
            let mut level = key.unwrap_or(heard_left.abs().max(heard_right.abs()));
            if self.rms > 0.0 {
                let square = level * level;
                self.power = square + (self.power - square) * self.rms;
                level = self.power.sqrt();
            }
            self.envelope = level.max(self.envelope * self.detector_decay);
            peak_detector = peak_detector.max(self.envelope);
            if self.envelope >= self.open_at {
                self.open = true;
                self.hold_left = self.hold_frames;
            } else if self.envelope < self.close_at {
                if self.hold_left > 0 {
                    self.hold_left -= 1;
                } else {
                    self.open = false;
                }
            }
            let target = if self.open != invert { 1.0 } else { self.floor };
            let factor = if target > self.gain { self.attack } else { self.release };
            self.gain = target + (self.gain - target) * factor;
            if (self.gain - target).abs() < 1e-6 {
                self.gain = target;
            }
            let (left, right) = self.delay.push(frame[0], frame[1]);
            let applied = self.gain + self.dry;
            if listen {
                // What the detector hears, as it hears it: not delayed, so
                // a look-ahead does not change what is heard.
                frame[0] = heard_left;
                frame[1] = heard_right;
            } else {
                frame[0] = left * applied;
                frame[1] = right * applied;
            }
            peak_out = peak_out.max(frame[0].abs()).max(frame[1].abs());
            lowest = lowest.min(self.gain);
        }
        (self.peak_detector, self.peak_in, self.peak_out) = (peak_detector, peak_in, peak_out);
        if self.envelope < 1e-20 {
            self.envelope = 0.0;
        }
        if self.power < 1e-30 {
            self.power = 0.0;
        }
        for filter in self.detector.iter_mut().flatten().flatten() {
            if filter.z1.abs() < 1e-30 && filter.z2.abs() < 1e-30 {
                filter.clear();
            }
        }
        self.lowest_gain = lowest;
    }

    fn clear(&mut self) {
        self.envelope = 0.0;
        self.open = false;
        self.hold_left = 0;
        self.gain = if self.spec.invert { 1.0 } else { self.floor };
        self.lowest_gain = 1.0;
        self.power = 0.0;
        self.delay.clear();
        self.detector.iter_mut().flatten().flatten().for_each(Filter::clear);
    }

    fn latency(&self) -> usize {
        self.delay.frames
    }

    fn reduction_db(&mut self) -> f32 {
        let reduction = -gain_to_db(self.lowest_gain);
        self.lowest_gain = 1.0;
        reduction.min(-GateSpec::MIN_RANGE_DB)
    }

    fn readings(&mut self) -> Option<Readings> {
        Some(Readings {
            input: std::mem::take(&mut self.peak_in),
            output: std::mem::take(&mut self.peak_out),
            detector: std::mem::take(&mut self.peak_detector),
            ..Readings::default()
        })
    }
}

// ---------------------------------------------------------- delay line ----

/// A stereo delay of a fixed maximum length.
struct Delay {
    buffer: Vec<f32>,
    frames: usize,
    position: usize,
}

impl Delay {
    fn new(max_frames: usize) -> Self {
        Self { buffer: vec![0.0; max_frames.max(1) * CHANNELS], frames: 0, position: 0 }
    }

    fn set_frames(&mut self, frames: usize) {
        let frames = frames.min(self.buffer.len() / CHANNELS);
        if frames != self.frames {
            self.frames = frames;
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.buffer.fill(0.0);
        self.position = 0;
    }

    /// Store a frame and return the one from `frames` ago.
    #[inline]
    fn push(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.frames == 0 {
            return (left, right);
        }
        let index = self.position * CHANNELS;
        let out = (self.buffer[index], self.buffer[index + 1]);
        self.buffer[index] = left;
        self.buffer[index + 1] = right;
        self.position += 1;
        if self.position == self.frames {
            self.position = 0;
        }
        out
    }
}

/// A second-order filter on one channel.
#[derive(Clone, Copy)]
struct Filter {
    c: Coefficients,
    z1: f64,
    z2: f64,
}

impl Filter {
    fn new() -> Self {
        Self { c: [1.0, 0.0, 0.0, 0.0, 0.0], z1: 0.0, z2: 0.0 }
    }

    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        let x = input as f64;
        let y = self.c[0] * x + self.z1;
        self.z1 = self.c[1] * x - self.c[3] * y + self.z2;
        self.z2 = self.c[2] * x - self.c[4] * y;
        y as f32
    }

    fn clear(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Bring the detector's high-pass and low-pass in line with new corner
/// frequencies (`0` switches a filter off), leaving alone what did not change.
fn set_detector(detector: &mut [Option<[Filter; CHANNELS]>; 2], before: [f32; 2], wanted: [f32; 2], sample_rate: f32) {
    for (index, kind) in [BandKind::HighPass, BandKind::LowPass].into_iter().enumerate() {
        let freq = wanted[index];
        if freq == before[index] && (freq > 0.0) == detector[index].is_some() {
            continue;
        }
        detector[index] = (freq > 0.0).then(|| {
            let band = Band::new(kind, freq, 0.0, std::f32::consts::FRAC_1_SQRT_2);
            let mut filter = Filter::new();
            filter.c = eq::coefficients(&band, sample_rate as f64);
            [filter; CHANNELS]
        });
    }
}

// ---------------------------------------------------------- compressor ----

/// Compressor: turns down what is louder than a threshold.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompressorSpec {
    /// Level above which the signal is turned down, dBFS.
    pub threshold_db: f32,
    /// For every `ratio` dB the input rises above the threshold, the output
    /// rises 1 dB.
    pub ratio: f32,
    /// Width of the soft transition around the threshold, dB (0 = hard).
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// Gain applied after compression, dB.
    pub makeup_db: f32,
    /// Add back half of what a full-scale signal would lose.
    pub auto_makeup: bool,
    /// Averaging window of the level detector; 0 follows peaks.
    pub rms_ms: f32,
    /// Delay the audio so the compressor sees peaks before they arrive.
    /// Adds this much latency.
    pub lookahead_ms: f32,
    /// 1 = only the compressed signal, 0 = only the original.
    pub mix: f32,
    /// Ignore everything below this frequency when measuring the level, so
    /// that bass does not pump the voice; 0 = off.
    pub detector_hp_hz: f32,
    /// Ignore everything above this frequency when measuring the level;
    /// 0 = off. Together with the high-pass this makes the compressor react
    /// to one part of the spectrum only: listening to 4-10 kHz turns it
    /// into a de-esser.
    pub detector_lp_hz: f32,
    /// Let go more slowly the harder the compressor is working: the release
    /// time grows with the reduction, and is never shorter than the setting.
    pub auto_release: bool,
    /// Follow the level from silence up, attack time included, instead of
    /// starting the attack at the threshold. Softer, slower onsets.
    pub classic_attack: bool,
    /// Measure the level after the compressor instead of before it.
    pub feedback: bool,
    /// Never let the output past full scale, whatever the make-up gain.
    pub limit_output: bool,
    /// Put out what the detector hears instead of the audio, to tune its
    /// filters by ear.
    pub listen_detector: bool,
    /// Level of the unprocessed signal mixed in, dB; at the bottom it is off.
    pub dry_db: f32,
    /// Measure the level of this source instead of the line's own sound:
    /// the line is turned down by how loud somebody else is.
    pub key: Option<Id>,
    /// Work out the gain at a higher rate, so that fast gain changes do
    /// not fold back as tones that were never there. Adds a little delay.
    pub oversampling: Oversampling,
}

/// How many times the stream's rate a compressor works at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Oversampling {
    #[default]
    Off,
    X2,
    X4,
}

impl Oversampling {
    pub fn factor(self) -> usize {
        match self {
            Oversampling::Off => 1,
            Oversampling::X2 => 2,
            Oversampling::X4 => 4,
        }
    }

    /// Delay it adds, in frames at the stream's own rate: the same number
    /// of frames at every rate, so fewer milliseconds at a higher one.
    pub fn latency_frames(self) -> usize {
        Oversampler::latency_of(self.factor())
    }
}

impl Default for CompressorSpec {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 5.0,
            release_ms: 120.0,
            makeup_db: 0.0,
            auto_makeup: false,
            rms_ms: 0.0,
            lookahead_ms: 0.0,
            mix: 1.0,
            detector_hp_hz: 0.0,
            detector_lp_hz: 0.0,
            auto_release: false,
            classic_attack: false,
            feedback: false,
            limit_output: false,
            listen_detector: false,
            dry_db: Self::DRY_OFF_DB,
            key: None,
            oversampling: Oversampling::Off,
        }
    }
}

impl CompressorSpec {
    pub const MAX_RATIO: f32 = 100.0;
    /// At or below this the unprocessed signal is not mixed in at all.
    pub const DRY_OFF_DB: f32 = -60.0;
    /// With automatic release, the release time is at least this long for
    /// every decibel the compressor is currently taking away.
    pub const AUTO_RELEASE_MS_PER_DB: f32 = 8.0;

    pub fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            threshold_db: finite(self.threshold_db, d.threshold_db).clamp(-70.0, 0.0),
            ratio: finite(self.ratio, d.ratio).clamp(1.0, Self::MAX_RATIO),
            knee_db: finite(self.knee_db, d.knee_db).clamp(0.0, 30.0),
            attack_ms: finite(self.attack_ms, d.attack_ms).clamp(0.0, 500.0),
            release_ms: finite(self.release_ms, d.release_ms).clamp(1.0, 5000.0),
            makeup_db: finite(self.makeup_db, d.makeup_db).clamp(-24.0, 36.0),
            auto_makeup: self.auto_makeup,
            rms_ms: finite(self.rms_ms, d.rms_ms).clamp(0.0, 1000.0),
            lookahead_ms: finite(self.lookahead_ms, d.lookahead_ms).clamp(0.0, MAX_PRECOMP_MS),
            mix: finite(self.mix, d.mix).clamp(0.0, 1.0),
            detector_hp_hz: finite(self.detector_hp_hz, d.detector_hp_hz).clamp(0.0, 20_000.0),
            detector_lp_hz: finite(self.detector_lp_hz, d.detector_lp_hz).clamp(0.0, 20_000.0),
            auto_release: self.auto_release,
            classic_attack: self.classic_attack,
            feedback: self.feedback,
            limit_output: self.limit_output,
            listen_detector: self.listen_detector,
            dry_db: finite(self.dry_db, d.dry_db).clamp(Self::DRY_OFF_DB, 12.0),
            key: self.key,
            oversampling: self.oversampling,
        }
    }

    /// Delay this setting adds, in milliseconds: the look-ahead, and the
    /// trip to the higher rate and back as it is at 48 kHz.
    pub fn latency_ms(&self) -> f32 {
        self.lookahead_ms + self.oversampling.latency_frames() as f32 / 48.0
    }

    /// Gain change in dB (zero or negative) for an input `over` dB above the
    /// threshold. This is the static curve; attack and release shape how
    /// quickly it is followed.
    pub fn curve_db(&self, over: f32) -> f32 {
        let slope = 1.0 / self.ratio.max(1.0) - 1.0;
        let knee = self.knee_db.max(0.0);
        if knee > 0.0 && over.abs() * 2.0 <= knee {
            slope * (over + knee / 2.0).powi(2) / (2.0 * knee)
        } else if over > 0.0 {
            slope * over
        } else {
            0.0
        }
    }

    /// The make-up gain actually applied, dB.
    pub fn total_makeup_db(&self) -> f32 {
        let auto = if self.auto_makeup { -self.curve_db(-self.threshold_db) / 2.0 } else { 0.0 };
        self.makeup_db + auto
    }
}

pub(crate) struct CompressorUnit {
    /// The stream's own rate.
    base_rate: f32,
    /// The rate the compressor works at: the stream's, or a multiple of it.
    sample_rate: f32,
    spec: CompressorSpec,
    /// The level of the source this compressor measures, if not its own line.
    key: Option<keys::Follow>,
    /// Below this linear level the curve is flat and no logarithm is needed.
    curve_start: f32,
    attack: f32,
    release: f32,
    rms: f32,
    makeup: f32,
    delay: Delay,
    /// Filters on the signal the level is measured from: high-pass, low-pass.
    detector: [Option<[Filter; CHANNELS]>; 2],
    power: f32,
    /// The reduction the curve asks for, held through the release time, dB.
    held_db: f32,
    /// The reduction applied right now, dB (zero or positive).
    reduction_db: f32,
    deepest_db: f32,
    /// The followed level, for the classic attack.
    envelope: f32,
    /// What came out last, for the feedback detector.
    last_out: [f32; CHANNELS],
    /// The release factor in use; it moves with the reduction when the
    /// release is automatic.
    release_now: f32,
    dry: f32,
    countdown: u32,
    oversampler: Oversampler,
    /// Loudest sample that went in and came out since the window last asked.
    peak_in: f32,
    peak_out: f32,
}

impl CompressorUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate as f32;
        let mut unit = Self {
            base_rate: rate,
            sample_rate: rate,
            spec: CompressorSpec::default(),
            key: None,
            curve_start: 1.0,
            attack: 0.0,
            release: 0.0,
            rms: 0.0,
            makeup: 1.0,
            // Room for the longest look-ahead at the highest rate.
            delay: Delay::new(frames_for(MAX_PRECOMP_MS, rate) * Oversampling::X4.factor()),
            detector: [None, None],
            power: 0.0,
            held_db: 0.0,
            reduction_db: 0.0,
            deepest_db: 0.0,
            envelope: 0.0,
            last_out: [0.0; CHANNELS],
            release_now: 0.0,
            dry: 0.0,
            countdown: 0,
            oversampler: Oversampler::new(),
            peak_in: 0.0,
            peak_out: 0.0,
        };
        unit.configure(&CompressorSpec::default());
        unit
    }

    fn configure(&mut self, spec: &CompressorSpec) {
        let spec = spec.sanitised();
        if spec.key != self.spec.key || spec.key.is_some() != self.key.is_some() {
            self.key = spec.key.map(keys::follow);
        }
        let factor = spec.oversampling.factor();
        // A new rate: every time constant and filter is worked out afresh,
        // and the state from the old rate means nothing at the new one.
        let rate_changed = factor != self.oversampler.factor();
        if rate_changed {
            self.oversampler.set_factor(factor);
            self.sample_rate = self.base_rate * factor as f32;
            self.forget();
        }
        self.curve_start = db_to_gain(spec.threshold_db - spec.knee_db / 2.0);
        self.attack = smoothing(spec.attack_ms, self.sample_rate);
        self.release = smoothing(spec.release_ms, self.sample_rate);
        self.release_now = self.release;
        self.dry = (1.0 - spec.mix) + if spec.dry_db > CompressorSpec::DRY_OFF_DB { db_to_gain(spec.dry_db) } else { 0.0 };
        self.rms = smoothing(spec.rms_ms, self.sample_rate);
        self.makeup = db_to_gain(spec.total_makeup_db());
        // Whole frames of the stream, so that the delay reported is exact.
        self.delay.set_frames(frames_for(spec.lookahead_ms, self.base_rate) * factor);
        let before = if rate_changed { [-1.0, -1.0] } else { [self.spec.detector_hp_hz, self.spec.detector_lp_hz] };
        set_detector(&mut self.detector, before, [spec.detector_hp_hz, spec.detector_lp_hz], self.sample_rate);
        self.spec = spec;
    }

    /// One frame at the working rate: measure, work out the gain, apply it.
    #[inline]
    fn step(&mut self, left: f32, right: f32, key: Option<f32>) -> (f32, f32) {
        let spec = &self.spec;
        // The detector listens before the compressor, or after it.
        let (mut heard_left, mut heard_right) = if spec.feedback { (self.last_out[0], self.last_out[1]) } else { (left, right) };
        for filters in self.detector.iter_mut().flatten() {
            heard_left = filters[0].run(heard_left);
            heard_right = filters[1].run(heard_right);
        }
        let mut level = key.unwrap_or(heard_left.abs().max(heard_right.abs()));
        if self.rms > 0.0 {
            let square = level * level;
            self.power = square + (self.power - square) * self.rms;
            level = self.power.sqrt();
        }

        // With automatic release, the harder it works the slower it
        // lets go. Recomputed now and then, not for every sample.
        if spec.auto_release {
            if self.countdown == 0 {
                self.countdown = 32;
                let wanted_ms = spec.release_ms.max(CompressorSpec::AUTO_RELEASE_MS_PER_DB * self.reduction_db);
                self.release_now = smoothing(wanted_ms, self.sample_rate);
            }
            self.countdown -= 1;
        }

        if spec.classic_attack {
            // The level itself is followed, from silence up, and the
            // curve is read off the followed level.
            let factor = if level > self.envelope { self.attack } else { self.release_now };
            self.envelope = level + (self.envelope - level) * factor;
            self.reduction_db =
                if self.envelope > self.curve_start { -spec.curve_db(gain_to_db(self.envelope) - spec.threshold_db) } else { 0.0 };
            self.held_db = self.reduction_db;
        } else {
            // What the curve asks for is first held (it falls away with
            // the release time), then approached with the attack time.
            // Holding first makes a steady tone settle exactly on the
            // curve instead of somewhere between its crests and its
            // zero crossings.
            let wanted = if level > self.curve_start { -spec.curve_db(gain_to_db(level) - spec.threshold_db) } else { 0.0 };
            self.held_db = wanted.max(wanted + (self.held_db - wanted) * self.release_now);
            self.reduction_db = self.held_db + (self.reduction_db - self.held_db) * self.attack;
            if self.reduction_db < 1e-4 && wanted == 0.0 && self.held_db < 1e-4 {
                self.held_db = 0.0;
                self.reduction_db = 0.0;
            }
        }
        let gain = if self.reduction_db < 1e-4 { self.makeup } else { db_to_gain(-self.reduction_db) * self.makeup };
        self.deepest_db = self.deepest_db.max(self.reduction_db);

        let (left, right) = self.delay.push(left, right);
        self.last_out = [left * gain, right * gain];
        let applied = self.dry + spec.mix * gain;
        let (mut out_left, mut out_right) = (left * applied, right * applied);
        if spec.limit_output {
            out_left = out_left.clamp(-1.0, 1.0);
            out_right = out_right.clamp(-1.0, 1.0);
        }
        if spec.listen_detector {
            (out_left, out_right) = (heard_left, heard_right);
        }
        (out_left, out_right)
    }

    /// Forget everything heard: the level, the gain, the delayed audio.
    fn forget(&mut self) {
        self.delay.clear();
        self.detector.iter_mut().flatten().flatten().for_each(Filter::clear);
        self.oversampler.clear();
        self.power = 0.0;
        self.held_db = 0.0;
        self.reduction_db = 0.0;
        self.envelope = 0.0;
        self.last_out = [0.0; CHANNELS];
        self.release_now = self.release;
        self.countdown = 0;
    }
}

impl Processor for CompressorUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Compressor(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        // Somebody else's level: one reading for the whole block.
        let key = self.key.as_ref().map(|cell| cell.read());
        let factor = self.oversampler.factor();
        let limit = self.spec.limit_output;
        let (mut peak_in, mut peak_out) = (self.peak_in, self.peak_out);
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let (left, right) = (frame[0], frame[1]);
            peak_in = peak_in.max(left.abs()).max(right.abs());
            let (out_left, out_right) = if factor == 1 {
                self.step(left, right, key)
            } else {
                let mut high = [[0.0; CHANNELS]; 4];
                self.oversampler.up([left, right], &mut high);
                for high in &mut high[..factor] {
                    let (left, right) = self.step(high[0], high[1], key);
                    *high = [left, right];
                }
                let [mut left, mut right] = self.oversampler.down(&high);
                if limit {
                    // The filter on the way down can ring a hair past
                    // what was held at full scale.
                    left = left.clamp(-1.0, 1.0);
                    right = right.clamp(-1.0, 1.0);
                }
                (left, right)
            };
            peak_out = peak_out.max(out_left.abs()).max(out_right.abs());
            frame[0] = out_left;
            frame[1] = out_right;
        }
        (self.peak_in, self.peak_out) = (peak_in, peak_out);
        if self.power < 1e-30 {
            self.power = 0.0;
        }
        if self.envelope < 1e-20 {
            self.envelope = 0.0;
        }
        for filter in self.detector.iter_mut().flatten().flatten() {
            if filter.z1.abs() < 1e-30 && filter.z2.abs() < 1e-30 {
                filter.clear();
            }
        }
    }

    fn clear(&mut self) {
        self.forget();
        self.deepest_db = 0.0;
        self.peak_in = 0.0;
        self.peak_out = 0.0;
    }

    fn latency(&self) -> usize {
        self.delay.frames / self.oversampler.factor() + self.oversampler.latency()
    }

    fn reduction_db(&mut self) -> f32 {
        std::mem::take(&mut self.deepest_db)
    }

    fn readings(&mut self) -> Option<Readings> {
        Some(Readings { input: std::mem::take(&mut self.peak_in), output: std::mem::take(&mut self.peak_out), ..Readings::default() })
    }
}

// ------------------------------------------------------------- limiter ----

/// Limiter: nothing leaves louder than the ceiling, ever.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimiterSpec {
    /// Highest level let through, dBFS.
    pub ceiling_db: f32,
    /// Gain applied before limiting, dB: push the signal into the ceiling to
    /// make it louder.
    pub gain_db: f32,
    pub release_ms: f32,
    /// How far ahead the limiter sees. Longer is cleaner on sharp peaks and
    /// adds this much latency; 0 reacts instantly and adds none.
    pub lookahead_ms: f32,
    /// Hold the true peaks under the ceiling (the wave between samples, as a
    /// player or a codec makes it), not only the samples: two thirds of a
    /// millisecond more delay.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub true_peak: bool,
}

impl Default for LimiterSpec {
    fn default() -> Self {
        Self { ceiling_db: -1.0, gain_db: 0.0, release_ms: 80.0, lookahead_ms: 1.0, true_peak: false }
    }
}

impl LimiterSpec {
    pub fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            ceiling_db: finite(self.ceiling_db, d.ceiling_db).clamp(-40.0, 0.0),
            gain_db: finite(self.gain_db, d.gain_db).clamp(-24.0, 36.0),
            release_ms: finite(self.release_ms, d.release_ms).clamp(1.0, 2000.0),
            lookahead_ms: finite(self.lookahead_ms, d.lookahead_ms).clamp(0.0, MAX_LOOKAHEAD_MS),
            true_peak: self.true_peak,
        }
    }

    /// The delay it adds, ms (the true peaks' at 48 kHz).
    pub fn latency_ms(&self) -> f32 {
        let spec = self.sanitised();
        spec.lookahead_ms + if spec.true_peak { super::true_peak::DELAY as f32 / 48.0 } else { 0.0 }
    }
}

/// The limiter works on a window of `window` frames: the gain a peak needs is
/// held (a running minimum) and then averaged over the window, which turns
/// each step down into a ramp that is complete by the time the delayed peak
/// comes out. The audio is delayed by `window - 1`.
///
/// The gain is held for the window and at least [`HOLD_SECONDS`]: half a
/// period of 50 Hz. Held only as long as a 1 ms look-ahead, it rose between
/// the crests of a bass note and came down again at the next, every period:
/// the gain itself followed the wave and made harmonics of it (an 83 Hz tone
/// pushed 10 dB came out with them at -41 dB). Held across the gap, it stays
/// where the crests need it, and the note comes out clean. The hold needs no
/// look-ahead, so it adds no delay.
const HOLD_SECONDS: f32 = 0.010;
/// A new look-ahead crossfades from the old delay to the new over this long, s.
const LOOKAHEAD_FADE_SECONDS: f32 = 0.005;
/// How often the limiter's running sum is added up afresh, frames.
const RETOTAL_FRAMES: u64 = 4096;
pub(crate) struct LimiterUnit {
    sample_rate: f32,
    spec: LimiterSpec,
    ceiling: f32,
    drive: f32,
    release: f32,
    window: usize,
    /// How long the running minimum holds a peak's gain, frames: the window
    /// or [`HOLD_SECONDS`], the longer.
    hold: usize,
    hold_frames: usize,
    counter: u64,
    /// Delayed audio, a ring as long as the longest window: a new window
    /// reads it at another delay, crossfading from the old one over
    /// `fading` frames more (cleared, the sound dropped out: a click).
    audio: Vec<f32>,
    old_window: usize,
    fading: u32,
    fade_frames: u32,
    /// Candidates for the running minimum, oldest first; values increase.
    minima: Vec<(u64, f32)>,
    minima_head: usize,
    minima_len: usize,
    /// The held gain after release smoothing.
    held: f32,
    /// The last values of `held` (a ring as long as `audio`), and the sum
    /// of the last `window` of them.
    history: Vec<f32>,
    sum: f64,
    lowest_gain: f32,
    /// The true peaks, and whether they are held under the ceiling (the
    /// meter is always there: switching it on asks for no memory).
    true_peak: super::true_peak::TruePeak,
    peaks_true: bool,
}

impl LimiterUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let max_window = frames_for(MAX_LOOKAHEAD_MS, sample_rate as f32) + 1;
        let hold_frames = frames_for(HOLD_SECONDS * 1000.0, sample_rate as f32);
        let mut unit = Self {
            sample_rate: sample_rate as f32,
            spec: LimiterSpec::default(),
            ceiling: 1.0,
            drive: 1.0,
            release: 0.0,
            window: 1,
            hold: hold_frames.max(1),
            hold_frames,
            counter: 0,
            audio: vec![0.0; max_window * CHANNELS],
            old_window: 1,
            fading: 0,
            fade_frames: ((LOOKAHEAD_FADE_SECONDS * sample_rate as f32) as u32).max(1),
            // As many candidates as the longest hold has frames, and the one
            // coming in.
            minima: vec![(0, 1.0); max_window.max(hold_frames) + 1],
            minima_head: 0,
            minima_len: 0,
            held: 1.0,
            history: vec![1.0; max_window],
            sum: 1.0,
            lowest_gain: 1.0,
            true_peak: super::true_peak::TruePeak::new(),
            peaks_true: false,
        };
        unit.configure(&LimiterSpec::default());
        unit
    }

    fn configure(&mut self, spec: &LimiterSpec) {
        let spec = spec.sanitised();
        self.spec = spec;
        self.ceiling = db_to_gain(spec.ceiling_db);
        self.drive = db_to_gain(spec.gain_db);
        self.release = smoothing(spec.release_ms, self.sample_rate);
        // Switched, the delay changes by under a millisecond: what is
        // on its way starts afresh.
        if spec.true_peak != self.peaks_true {
            self.peaks_true = spec.true_peak;
            self.true_peak.clear();
        }
        let window = (frames_for(spec.lookahead_ms, self.sample_rate) + 1).min(self.history.len());
        if window != self.window {
            let capacity = self.history.len() as u64;
            // The sum over the new window, of what is already held.
            self.sum = (0..window as u64).map(|back| f64::from(self.history[((self.counter + capacity - 1 - back) % capacity) as usize])).sum();
            self.old_window = self.window;
            self.window = window;
            self.fading = if self.counter > 0 { self.fade_frames } else { 0 };
        }
        self.hold = window.max(self.hold_frames);
    }
}

impl Processor for LimiterUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Limiter(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let window = self.window;
        let hold = self.hold as u64;
        let capacity = self.minima.len();
        let mut lowest = self.lowest_gain;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let (left, right, peak) = if self.peaks_true {
                let ([left, right], peak) = self.true_peak.push(frame[0] * self.drive, frame[1] * self.drive, self.ceiling);
                (left, right, peak)
            } else {
                let (left, right) = (frame[0] * self.drive, frame[1] * self.drive);
                (left, right, left.abs().max(right.abs()))
            };
            let needed = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };

            // Running minimum of `needed` over the last `hold` frames.
            while self.minima_len > 0 {
                let back = (self.minima_head + self.minima_len - 1) % capacity;
                if self.minima[back].1 >= needed {
                    self.minima_len -= 1;
                } else {
                    break;
                }
            }
            let back = (self.minima_head + self.minima_len) % capacity;
            self.minima[back] = (self.counter, needed);
            self.minima_len += 1;
            while self.minima[self.minima_head].0 + hold <= self.counter {
                self.minima_head = (self.minima_head + 1) % capacity;
                self.minima_len -= 1;
            }
            let minimum = self.minima[self.minima_head].1;

            // Drop at once, recover slowly.
            self.held = minimum.min(minimum + (self.held - minimum) * self.release);

            let ring = self.history.len() as u64;
            let slot = (self.counter % ring) as usize;
            let leaving = ((self.counter + ring - window as u64) % ring) as usize;
            if self.counter.is_multiple_of(RETOTAL_FRAMES) {
                // Re-totalled now and then so rounding cannot build up.
                self.sum = (1..window as u64).map(|back| f64::from(self.history[((self.counter + ring - back) % ring) as usize])).sum::<f64>() + f64::from(self.history[leaving]);
            }
            self.sum += self.held as f64 - self.history[leaving] as f64;
            self.history[slot] = self.held;
            let gain = (self.sum / window as f64) as f32;
            lowest = lowest.min(gain);

            // Write this frame, read the one from `window - 1` frames ago.
            self.audio[slot * CHANNELS] = left;
            self.audio[slot * CHANNELS + 1] = right;
            let read = ((self.counter + ring + 1 - window as u64) % ring) as usize * CHANNELS;
            let (mut out_left, mut out_right) = (self.audio[read], self.audio[read + 1]);
            if self.fading > 0 {
                let old = ((self.counter + ring + 1 - self.old_window as u64) % ring) as usize * CHANNELS;
                let t = 1.0 - self.fading as f32 / self.fade_frames as f32;
                out_left = self.audio[old] + (out_left - self.audio[old]) * t;
                out_right = self.audio[old + 1] + (out_right - self.audio[old + 1]) * t;
                self.fading -= 1;
            }
            frame[0] = (out_left * gain).clamp(-self.ceiling, self.ceiling);
            frame[1] = (out_right * gain).clamp(-self.ceiling, self.ceiling);
            self.counter += 1;
        }
        self.lowest_gain = lowest;
    }

    fn clear(&mut self) {
        self.audio.fill(0.0);
        self.history.fill(1.0);
        self.sum = self.window as f64;
        self.fading = 0;
        self.held = 1.0;
        self.minima_head = 0;
        self.minima_len = 0;
        self.counter = 0;
        self.lowest_gain = 1.0;
        self.true_peak.clear();
    }

    fn latency(&self) -> usize {
        self.window - 1 + if self.peaks_true { super::true_peak::DELAY } else { 0 }
    }

    fn reduction_db(&mut self) -> f32 {
        let reduction = -gain_to_db(self.lowest_gain);
        self.lowest_gain = 1.0;
        reduction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn true_peaks_stay_under_the_ceiling_between_the_samples() {
        // A quarter of the rate, a quarter turn late: every sample sits at
        // 0.707 of the wave's top. Pushed 6 dB into a -3 dB ceiling, the
        // samples are held under it either way; with true peaks, the wave
        // between them is too.
        let rate = 48_000u32;
        let input: Vec<f32> = (0..rate as usize)
            .flat_map(|n| {
                let v = 0.7 * (std::f32::consts::FRAC_PI_2 * n as f32 + std::f32::consts::FRAC_PI_4).sin();
                [v, v]
            })
            .collect();
        let highest_between = |true_peak: bool| {
            let mut unit = LimiterUnit::new(rate);
            unit.apply(&Effect::Limiter(LimiterSpec { ceiling_db: -3.0, gain_db: 6.0, release_ms: 50.0, lookahead_ms: 2.0, true_peak }));
            let mut audio = input.clone();
            unit.run(&mut audio);
            // The wave between, read back with the same reconstruction.
            let mut meter = crate::fx::true_peak::TruePeak::new();
            let mut most = 0.0f32;
            for (n, frame) in audio.chunks_exact(2).enumerate() {
                let (_, peak) = meter.push(frame[0], frame[1], 0.0);
                if n > rate as usize / 2 {
                    most = most.max(peak);
                }
            }
            20.0 * most.log10()
        };
        let (samples_only, true_peaks) = (highest_between(false), highest_between(true));
        assert!(samples_only > -1.0, "held by its samples, the wave reaches {samples_only:.2} dB");
        assert!(true_peaks < -2.99, "held by its true peaks, the wave reaches {true_peaks:.2} dB");
    }

    /// Noise that wanders from far under a -1 dB ceiling to well over it
    /// and back, with sudden spikes: `frames` frames, both channels.
    fn wandering_noise(frames: usize, mut seed: u32) -> Vec<f32> {
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        (0..frames)
            .flat_map(|n| {
                // A level that goes from -40 dB to +8 dB and back every
                // 48 000 frames, a spike three times as loud now and then.
                let place = (n % 48_000) as f32 / 48_000.0;
                let level_db = -40.0 + 48.0 * (1.0 - (2.0 * place - 1.0).abs());
                let (left, right) = (next(), next());
                let size = db_to_gain(level_db) * if left.is_multiple_of(211) { 3.0 } else { 1.0 };
                [left, right].map(|value| (value as f32 / u32::MAX as f32 * 2.0 - 1.0) * size)
            })
            .collect()
    }

    #[test]
    fn skipping_the_points_between_under_the_ceiling_changes_not_a_bit() {
        for rate in [44_100u32, 48_000, 192_000] {
            for (lookahead_ms, gain_db) in [(1.0f32, 0.0f32), (0.0, 6.0), (5.0, -6.0)] {
                let spec = LimiterSpec { ceiling_db: -1.0, gain_db, release_ms: 40.0, lookahead_ms, true_peak: true };
                let mut short = LimiterUnit::new(rate);
                let mut long = LimiterUnit::new(rate);
                short.apply(&Effect::Limiter(spec));
                long.apply(&Effect::Limiter(spec));
                long.true_peak.never_skip();
                let mut a = wandering_noise(3 * rate as usize, 0x5eed_1234);
                let mut b = a.clone();
                for (x, y) in a.chunks_mut(512 * CHANNELS).zip(b.chunks_mut(512 * CHANNELS)) {
                    short.run(x);
                    long.run(y);
                }
                let first = a.iter().zip(&b).position(|(x, y)| x.to_bits() != y.to_bits());
                assert_eq!(first, None, "{rate} Hz, look-ahead {lookahead_ms} ms, gain {gain_db} dB: differs from sample {first:?}");
            }
        }
    }

    #[test]
    fn the_gain_is_down_before_each_peak_comes_out_without_the_last_resort_clamp() {
        // The right channel a thousandth of the left: it is never near the
        // ceiling, so what comes out of it is its input times the gain, and
        // the gain can be read from it. The left times that gain must be
        // under the ceiling by itself, at every rate and look-ahead, with the
        // gain held longer than the look-ahead.
        for rate in [44_100u32, 48_000, 96_000, 192_000] {
            for lookahead_ms in [0.0f32, 1.0, 5.0, 20.0] {
                let mut unit = LimiterUnit::new(rate);
                unit.apply(&Effect::Limiter(LimiterSpec { ceiling_db: -3.0, gain_db: 0.0, release_ms: 20.0, lookahead_ms, true_peak: false }));
                let ceiling = db_to_gain(-3.0);
                let delay = unit.latency();
                let input: Vec<f32> = wandering_noise(2 * rate as usize, 0x0dd_ba11).chunks_exact(2).flat_map(|f| [f[0], f[0] * 0.001]).collect();
                let mut audio = input.clone();
                for block in audio.chunks_mut(441 * CHANNELS) {
                    unit.run(block);
                }
                let mut worst = 0.0f32;
                for n in delay..input.len() / 2 {
                    let (left, right) = (input[(n - delay) * 2], input[(n - delay) * 2 + 1]);
                    if right.abs() > 1e-6 {
                        worst = worst.max((left * audio[n * 2 + 1] / right).abs() / ceiling);
                    }
                }
                assert!(worst <= 1.0 + 1e-4, "{rate} Hz, look-ahead {lookahead_ms} ms: {worst} of the ceiling");
                assert!(worst > 0.95, "{rate} Hz, look-ahead {lookahead_ms} ms: turned down too much, {worst}");
            }
        }
    }

    fn sine(rate: u32, freq: f64, amplitude: f32, frames: usize, phase: &mut f64) -> Vec<f32> {
        let mut audio = vec![0.0f32; frames * CHANNELS];
        for frame in audio.chunks_exact_mut(CHANNELS) {
            *phase += std::f64::consts::TAU * freq / rate as f64;
            frame[0] = phase.sin() as f32 * amplitude;
            frame[1] = frame[0];
        }
        audio
    }

    fn peak(audio: &[f32]) -> f32 {
        audio.iter().fold(0.0f32, |a, s| a.max(s.abs()))
    }

    /// Peak of the last quarter of `seconds` of a sine run through `unit`.
    fn settled_peak(unit: &mut dyn Processor, rate: u32, amplitude: f32, seconds: f64) -> f32 {
        let blocks = (seconds * rate as f64 / 480.0) as usize;
        let mut phase = 0.0;
        let mut heard = 0.0f32;
        for block in 0..blocks {
            let mut audio = sine(rate, 440.0, amplitude, 480, &mut phase);
            unit.run(&mut audio);
            if block >= blocks * 3 / 4 {
                heard = heard.max(peak(&audio));
            }
        }
        heard
    }

    #[test]
    fn gate_silences_what_is_below_the_threshold_and_passes_the_rest() {
        for rate in [44100u32, 48000, 192000] {
            let mut gate = GateUnit::new(rate);
            gate.apply(&Effect::Gate(GateSpec { threshold_db: -40.0, range_db: -60.0, ..GateSpec::default() }));
            // -60 dBFS hiss: turned down by the full range.
            let quiet = settled_peak(&mut gate, rate, 0.001, 2.0);
            assert!(quiet < 0.001 * 0.0012, "{rate}: quiet came out at {quiet}");
            // -6 dBFS voice: untouched once open.
            let loud = settled_peak(&mut gate, rate, 0.5, 0.5);
            assert!((loud - 0.5).abs() < 0.001, "{rate}: loud came out at {loud}");
            // The meter shows the deepest reduction since it was last read.
            assert!(gate.reduction_db() > 59.0);
            settled_peak(&mut gate, rate, 0.5, 0.2);
            assert!(gate.reduction_db() < 0.01);
        }
    }

    #[test]
    fn gate_stays_open_through_a_short_pause() {
        let rate = 48000;
        let mut gate = GateUnit::new(rate);
        gate.apply(&Effect::Gate(GateSpec { hold_ms: 300.0, ..GateSpec::default() }));
        settled_peak(&mut gate, rate, 0.5, 0.3);
        // 200 ms of room noise, shorter than the hold time.
        let mut phase = 0.0;
        let mut pause = sine(rate, 440.0, 0.0005, 9600, &mut phase);
        gate.run(&mut pause);
        assert!(peak(&pause[9000 * CHANNELS..]) > 0.0004, "the gate closed during the hold time");
    }

    #[test]
    fn gate_opens_ahead_of_the_sound_and_only_for_what_it_listens_to() {
        let rate = 48000u32;
        // Silence, then a tone that starts at full level at once.
        let burst = |freq: f64| {
            let mut phase = 0.0;
            let mut audio = vec![0.0f32; 4800 * CHANNELS];
            audio.extend(sine(rate, freq, 0.5, 9600, &mut phase));
            audio
        };
        let spec = GateSpec { threshold_db: -30.0, attack_ms: 5.0, ..GateSpec::default() };

        // Without look-ahead the first milliseconds are swallowed by the
        // attack; with it the gate is open before the sound comes out.
        let first_ms = |spec: GateSpec| {
            let mut gate = GateUnit::new(rate);
            gate.apply(&Effect::Gate(spec));
            let mut audio = burst(1000.0);
            gate.run(&mut audio);
            let start = (4800 + gate.latency()) * CHANNELS;
            peak(&audio[start..start + 96 * CHANNELS])
        };
        assert!(first_ms(spec) < 0.4, "{}", first_ms(spec));
        let ahead = GateSpec { lookahead_ms: 20.0, ..spec };
        assert!(first_ms(ahead) > 0.49, "{}", first_ms(ahead));

        // Listening to 150-4000 Hz only, a deep rumble does not keep it
        // open (its sudden start may open it for a moment, so listen once
        // that has passed).
        let voice_only = GateSpec { detector_hp_hz: 150.0, detector_lp_hz: 4000.0, ..spec };
        let heard = |freq: f64| {
            let mut gate = GateUnit::new(rate);
            gate.apply(&Effect::Gate(voice_only));
            let mut phase = 0.0;
            let mut audio = sine(rate, freq, 0.5, rate as usize * 2, &mut phase);
            gate.run(&mut audio);
            peak(&audio[rate as usize * 3 / 2 * CHANNELS..])
        };
        assert!(heard(1000.0) > 0.49, "{}", heard(1000.0));
        assert!(heard(20.0) < 0.01, "{}", heard(20.0));
    }

    #[test]
    fn the_gate_lets_you_hear_its_detector_and_shows_its_level() {
        let rate = 48000u32;
        let listen = GateSpec { detector_hp_hz: 2000.0, threshold_db: -10.0, listen_detector: true, ..GateSpec::default() };
        let through = |spec: GateSpec, freq: f64| {
            let mut gate = GateUnit::new(rate);
            gate.apply(&Effect::Gate(spec));
            let mut phase = 0.0;
            let mut audio = sine(rate, freq, 0.5, rate as usize, &mut phase);
            gate.run(&mut audio);
            (peak(&audio[rate as usize * CHANNELS / 2..]), gate.readings().unwrap())
        };
        // Listening, a low tone is all but gone (the detector's high-pass
        // takes it) and a high one passes, open or closed as the gate is.
        let (low, _) = through(listen, 200.0);
        let (high, readings) = through(listen, 6000.0);
        assert!(low < 0.01 && high > 0.45, "low {low}, high {high}");
        // The detector's level is what decides: here, the high tone itself.
        assert!((0.45..0.6).contains(&readings.detector) && (readings.input - 0.5).abs() < 1e-3, "{readings:?}");
        // Not listening, the same closed gate is silent.
        let (gated, readings) = through(GateSpec { listen_detector: false, ..listen }, 200.0);
        assert!(gated < 1e-3 && readings.detector < 0.05 && readings.output < 1e-3, "{gated} {readings:?}");
    }

    #[test]
    fn gate_can_duck_and_keep_some_of_the_original() {
        let rate = 48000u32;
        // Inverted: loud is turned down, quiet passes.
        let mut duck = GateUnit::new(rate);
        duck.apply(&Effect::Gate(GateSpec { threshold_db: -30.0, range_db: -20.0, invert: true, ..GateSpec::default() }));
        let loud = settled_peak(&mut duck, rate, 0.5, 1.0);
        assert!((gain_to_db(loud / 0.5) - -20.0).abs() < 0.5, "{}", gain_to_db(loud / 0.5));
        let mut duck = GateUnit::new(rate);
        duck.apply(&Effect::Gate(GateSpec { threshold_db: -30.0, range_db: -20.0, invert: true, ..GateSpec::default() }));
        let quiet = settled_peak(&mut duck, rate, 0.003, 1.0);
        assert!((quiet - 0.003).abs() < 1e-5, "{quiet}");

        // Closed to silence, with the original mixed in at -12 dB.
        let mut gate = GateUnit::new(rate);
        gate.apply(&Effect::Gate(GateSpec { threshold_db: -20.0, range_db: GateSpec::MIN_RANGE_DB, dry_db: -12.0, ..GateSpec::default() }));
        let heard = settled_peak(&mut gate, rate, 0.01, 1.0);
        assert!((gain_to_db(heard / 0.01) - -12.0).abs() < 0.3, "{}", gain_to_db(heard / 0.01));
    }

    #[test]
    fn compressor_follows_its_static_curve() {
        for rate in [48000u32, 96000, 192000] {
            let mut unit = CompressorUnit::new(rate);
            let spec = CompressorSpec { threshold_db: -20.0, ratio: 4.0, knee_db: 0.0, ..CompressorSpec::default() };
            unit.apply(&Effect::Compressor(spec));
            // A full-scale sine is 20 dB over; 4:1 leaves 5 dB over.
            let heard = gain_to_db(settled_peak(&mut unit, rate, 1.0, 2.0));
            assert!((heard - -15.0).abs() < 0.6, "{rate}: {heard} dB");
            assert!((unit.reduction_db() - 15.0).abs() < 0.6);
        }
    }

    #[test]
    fn compressor_leaves_quiet_audio_bit_exact() {
        let mut unit = CompressorUnit::new(48000);
        unit.apply(&Effect::Compressor(CompressorSpec::default()));
        let mut phase = 0.0;
        let original = sine(48000, 300.0, 0.01, 4800, &mut phase);
        let mut audio = original.clone();
        unit.run(&mut audio);
        assert_eq!(audio, original);
    }

    #[test]
    fn a_band_limited_detector_makes_a_de_esser() {
        let rate = 48000;
        let spec = CompressorSpec {
            threshold_db: -30.0,
            ratio: 10.0,
            knee_db: 0.0,
            attack_ms: 0.1,
            release_ms: 60.0,
            detector_hp_hz: 4000.0,
            detector_lp_hz: 10000.0,
            ..CompressorSpec::default()
        };
        let run = |freq: f64| {
            let mut unit = CompressorUnit::new(rate);
            unit.apply(&Effect::Compressor(spec));
            let mut phase = 0.0;
            let mut heard = 0.0f32;
            for block in 0..100 {
                let mut audio = sine(rate, freq, 0.25, 480, &mut phase);
                unit.run(&mut audio);
                if block >= 75 {
                    heard = heard.max(peak(&audio));
                }
            }
            gain_to_db(heard / 0.25)
        };
        // A vowel is left alone, a sibilant is turned down hard.
        assert!(run(300.0).abs() < 0.2, "300 Hz changed by {} dB", run(300.0));
        assert!(run(6500.0) < -12.0, "6.5 kHz changed by only {} dB", run(6500.0));
    }

    /// How long, after a loud tone stops and a quiet one goes on, the quiet
    /// one takes to come back to within 1 dB of its own level, in ms.
    fn recovery_ms(spec: CompressorSpec) -> f64 {
        let rate = 48000u32;
        let mut unit = CompressorUnit::new(rate);
        unit.apply(&Effect::Compressor(spec));
        let mut phase = 0.0;
        let mut loud = sine(rate, 440.0, 1.0, rate as usize, &mut phase);
        unit.run(&mut loud);
        let mut quiet = sine(rate, 440.0, 0.01, rate as usize * 2, &mut phase);
        unit.run(&mut quiet);
        // The crest of each cycle (109 frames of 440 Hz at 48 kHz).
        let back = quiet
            .chunks(110 * CHANNELS)
            .position(|cycle| peak(cycle) > 0.01 * 0.891)
            .expect("the compressor never let go");
        back as f64 * 110.0 * 1000.0 / rate as f64
    }

    #[test]
    fn automatic_release_takes_longer_after_heavy_compression() {
        let spec = CompressorSpec { threshold_db: -30.0, ratio: 10.0, knee_db: 0.0, release_ms: 20.0, ..Default::default() };
        let plain = recovery_ms(spec);
        let automatic = recovery_ms(CompressorSpec { auto_release: true, ..spec });
        // 27 dB of reduction asks for a release of over 200 ms instead of 20.
        assert!(plain < 150.0, "plain release took {plain:.0} ms");
        assert!(automatic > plain * 1.8, "automatic {automatic:.0} ms against {plain:.0} ms");
    }

    #[test]
    fn classic_attack_reaches_the_same_level_and_starts_slower() {
        let rate = 48000u32;
        let spec = CompressorSpec { threshold_db: -20.0, ratio: 4.0, knee_db: 0.0, attack_ms: 20.0, ..Default::default() };
        let run = |spec: CompressorSpec| {
            let mut unit = CompressorUnit::new(rate);
            unit.apply(&Effect::Compressor(spec));
            let mut phase = 0.0;
            let mut audio = sine(rate, 440.0, 1.0, rate as usize * 2, &mut phase);
            unit.run(&mut audio);
            // Level over the first 5 ms, and once settled.
            (peak(&audio[..240 * CHANNELS]), peak(&audio[rate as usize * 3 / 2 * CHANNELS..]))
        };
        let (_, settled) = run(spec);
        let (classic_start, classic_settled) = run(CompressorSpec { classic_attack: true, ..spec });
        // Both end up where the curve says: 20 dB over at 4:1 leaves 5.
        assert!((gain_to_db(settled) - -15.0).abs() < 0.6, "{} dB", gain_to_db(settled));
        // The classic follower rides between the crests of the wave, so it
        // settles a little higher.
        assert!((gain_to_db(classic_settled) - -15.0).abs() < 2.5, "{} dB", gain_to_db(classic_settled));
        // And it lets the first milliseconds through nearly untouched.
        assert!(classic_start > 0.8, "classic attack clamped down at once: {classic_start}");
    }

    #[test]
    fn dry_signal_output_limit_and_detector_listening() {
        let rate = 48000u32;
        let squeeze = CompressorSpec { threshold_db: -40.0, ratio: 100.0, knee_db: 0.0, attack_ms: 0.0, ..Default::default() };
        // Crushed to about -40 dB; with the dry signal at -6 dB mixed in,
        // that is what is heard.
        let mut unit = CompressorUnit::new(rate);
        unit.apply(&Effect::Compressor(CompressorSpec { dry_db: -6.0, ..squeeze }));
        let heard = gain_to_db(settled_peak(&mut unit, rate, 1.0, 1.0));
        assert!((heard - -5.9).abs() < 0.3, "{heard} dB");

        // 24 dB of make-up on a signal just under the threshold would reach
        // +4 dB; the limit holds it at full scale.
        let loud = CompressorSpec { threshold_db: -20.0, makeup_db: 24.0, limit_output: true, ..squeeze };
        let mut unit = CompressorUnit::new(rate);
        unit.apply(&Effect::Compressor(loud));
        let heard = settled_peak(&mut unit, rate, 0.099, 1.0);
        assert!((heard - 1.0).abs() < 1e-6, "{heard}");

        // Listening to the detector: a 440 Hz tone is not in a 4-10 kHz
        // detector, so next to nothing is heard.
        let listen = CompressorSpec { detector_hp_hz: 4000.0, detector_lp_hz: 10000.0, listen_detector: true, ..squeeze };
        let mut unit = CompressorUnit::new(rate);
        unit.apply(&Effect::Compressor(listen));
        let heard = gain_to_db(settled_peak(&mut unit, rate, 1.0, 1.0));
        assert!(heard < -30.0, "{heard} dB");
    }

    /// RMS level, dB, of the last quarter of `seconds` of a sine of `freq`
    /// and `amplitude` through a fresh compressor set to `spec`.
    fn settled_rms_db(spec: CompressorSpec, rate: u32, freq: f64, amplitude: f32, seconds: f64) -> f64 {
        let mut unit = CompressorUnit::new(rate);
        unit.apply(&Effect::Compressor(spec));
        let mut phase = 0.0;
        let mut audio = sine(rate, freq, amplitude, (seconds * rate as f64) as usize, &mut phase);
        unit.run(&mut audio);
        let tail = &audio[audio.len() * 3 / 4..];
        let energy: f64 = tail.iter().map(|sample| (*sample as f64).powi(2)).sum();
        10.0 * (energy / tail.len() as f64).log10()
    }

    #[test]
    fn oversampling_keeps_the_level_of_a_steady_tone() {
        let squeeze = CompressorSpec { threshold_db: -20.0, ratio: 4.0, knee_db: 0.0, attack_ms: 2.0, release_ms: 80.0, ..Default::default() };
        for rate in [44100u32, 48000, 192000] {
            for freq in [100.0, 1000.0, 10000.0] {
                // Below the threshold, and well over it.
                for amplitude in [0.05f32, 1.0] {
                    let plain = settled_rms_db(squeeze, rate, freq, amplitude, 1.0);
                    for oversampling in [Oversampling::X2, Oversampling::X4] {
                        let over = settled_rms_db(CompressorSpec { oversampling, ..squeeze }, rate, freq, amplitude, 1.0);
                        assert!((over - plain).abs() < 0.1, "{rate} Hz, {freq} Hz, {amplitude}, {oversampling:?}: {over:.3} against {plain:.3} dB");
                    }
                }
            }
        }
    }

    #[test]
    fn oversampling_adds_the_delay_it_reports() {
        let rate = 48000u32;
        // Nothing reaches the threshold: what comes out is what went in, later.
        let idle = CompressorSpec { threshold_db: 0.0, ratio: 4.0, knee_db: 0.0, ..Default::default() };
        for (oversampling, lookahead_ms) in [(Oversampling::X2, 0.0f32), (Oversampling::X4, 0.0), (Oversampling::X2, 2.0), (Oversampling::X4, 1.0)] {
            let spec = CompressorSpec { oversampling, lookahead_ms, ..idle };
            let mut unit = CompressorUnit::new(rate);
            unit.apply(&Effect::Compressor(spec));
            let delay = unit.latency();
            assert_eq!(delay, oversampling.latency_frames() + frames_for(lookahead_ms, rate as f32), "{oversampling:?}");
            assert!((Effect::Compressor(spec).latency_ms() - (delay as f32 / 48.0)).abs() < 1e-3);
            let input: Vec<f32> = (0..9600)
                .flat_map(|n| {
                    let t = n as f64 / rate as f64;
                    let value = (0.3 * (std::f64::consts::TAU * 440.0 * t).sin() + 0.2 * (std::f64::consts::TAU * 5000.0 * t).sin()) as f32;
                    [value, -value]
                })
                .collect();
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            let worst = (2000..9600).map(|n| (audio[n * CHANNELS] - input[(n - delay) * CHANNELS]).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-3, "{oversampling:?}, {lookahead_ms} ms: {worst}");
            assert!((2000..9600).all(|n| audio[n * CHANNELS] == -audio[n * CHANNELS + 1]));
        }
    }

    #[test]
    fn oversampling_keeps_fast_gain_changes_from_folding_back() {
        // A 9 kHz tone squeezed hard and fast at 44.1 kHz: the gain moves
        // with every half wave, which makes a tone at 27 kHz. At the stream's
        // own rate it folds back to 17.1 kHz, where nothing was played.
        let rate = 44100u32;
        let fast = CompressorSpec { threshold_db: -30.0, ratio: 20.0, knee_db: 0.0, attack_ms: 0.0, release_ms: 1.0, ..Default::default() };
        let folded_db = |spec: CompressorSpec| {
            let mut unit = CompressorUnit::new(rate);
            unit.apply(&Effect::Compressor(spec));
            let mut phase = 0.0;
            let mut audio = sine(rate, 9000.0, 1.0, rate as usize, &mut phase);
            unit.run(&mut audio);
            // The level at 17.1 kHz and at 9 kHz, over the last half second,
            // through a Hann window.
            let tail: Vec<f32> = audio[audio.len() / 2..].iter().step_by(CHANNELS).copied().collect();
            let level = |freq: f64| {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for (n, sample) in tail.iter().enumerate() {
                    let window = 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / tail.len() as f64).cos();
                    let angle = std::f64::consts::TAU * freq * n as f64 / rate as f64;
                    re += *sample as f64 * window * angle.cos();
                    im -= *sample as f64 * window * angle.sin();
                }
                (re * re + im * im).sqrt()
            };
            20.0 * (level(17100.0) / level(9000.0)).log10()
        };
        let plain = folded_db(fast);
        let twice = folded_db(CompressorSpec { oversampling: Oversampling::X2, ..fast });
        let four = folded_db(CompressorSpec { oversampling: Oversampling::X4, ..fast });
        assert!(plain > -50.0, "the test tone made no fold-back to remove: {plain:.1} dB");
        assert!(twice < plain - 20.0 && four < plain - 20.0, "plain {plain:.1}, x2 {twice:.1}, x4 {four:.1} dB");
    }

    #[test]
    fn the_meters_read_what_went_in_and_what_came_out() {
        let rate = 48000u32;
        let spec = CompressorSpec { threshold_db: -20.0, ratio: 4.0, knee_db: 0.0, ..Default::default() };
        for oversampling in [Oversampling::Off, Oversampling::X4] {
            let mut unit = CompressorUnit::new(rate);
            unit.apply(&Effect::Compressor(CompressorSpec { oversampling, ..spec }));
            settled_peak(&mut unit, rate, 0.5, 1.0);
            // What was read while it settled is thrown away.
            unit.readings();
            settled_peak(&mut unit, rate, 0.5, 0.2);
            let readings = unit.readings().unwrap();
            // -6 dB in, 14 dB over at 4:1 leaves -16.5 out.
            assert!((readings.input - 0.5).abs() < 0.01, "{readings:?}");
            assert!((gain_to_db(readings.output) - -16.5).abs() < 0.7, "{oversampling:?}: {readings:?}");
            // Read and reset.
            assert_eq!(unit.readings().unwrap().input, 0.0);
        }
    }

    #[test]
    fn a_feedback_detector_compresses_less_steeply() {
        let rate = 48000u32;
        let spec = CompressorSpec { threshold_db: -30.0, ratio: 8.0, knee_db: 0.0, ..Default::default() };
        let mut forward = CompressorUnit::new(rate);
        forward.apply(&Effect::Compressor(spec));
        let mut feedback = CompressorUnit::new(rate);
        feedback.apply(&Effect::Compressor(CompressorSpec { feedback: true, ..spec }));
        let ahead = gain_to_db(settled_peak(&mut forward, rate, 1.0, 2.0));
        let behind = gain_to_db(settled_peak(&mut feedback, rate, 1.0, 2.0));
        // Measuring its own output, it sees less to compress.
        assert!((ahead - -26.25).abs() < 0.6, "{ahead} dB");
        assert!(behind > ahead + 3.0 && behind < -10.0, "feedback gave {behind} dB against {ahead} dB");
    }

    #[test]
    fn auto_makeup_and_soft_knee_are_consistent() {
        let spec = CompressorSpec { threshold_db: -24.0, ratio: 4.0, knee_db: 12.0, auto_makeup: true, ..Default::default() };
        // The knee joins both straight parts without a step.
        assert!(spec.curve_db(-6.0).abs() < 1e-4);
        assert!((spec.curve_db(6.0) - -4.5).abs() < 1e-4);
        // Full scale would lose 18 dB; half of it comes back.
        assert!((spec.total_makeup_db() - 9.0).abs() < 1e-4);
    }

    #[test]
    fn limiter_never_lets_anything_past_the_ceiling() {
        for (rate, lookahead_ms) in [(48000u32, 0.0f32), (48000, 1.0), (44100, 5.0), (192000, 1.5)] {
            let mut unit = LimiterUnit::new(rate);
            let spec = LimiterSpec { ceiling_db: -3.0, gain_db: 12.0, release_ms: 30.0, lookahead_ms, true_peak: false };
            unit.apply(&Effect::Limiter(spec));
            let ceiling = db_to_gain(-3.0);
            // Noise with sudden spikes, the worst case for a limiter.
            let mut seed = 0x2545_f491u32;
            let mut loudest = 0.0f32;
            for _ in 0..200 {
                let mut audio = vec![0.0f32; 441 * CHANNELS];
                for sample in audio.iter_mut() {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let noise = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
                    *sample = if seed.is_multiple_of(97) { noise * 4.0 } else { noise * 0.2 };
                }
                unit.run(&mut audio);
                loudest = loudest.max(peak(&audio));
            }
            assert!(loudest <= ceiling + 1e-6, "{rate}/{lookahead_ms}: {loudest} > {ceiling}");
            assert!(loudest > ceiling * 0.9, "the limiter is turning down too much: {loudest}");
        }
    }

    #[test]
    fn limiter_only_delays_what_is_below_the_ceiling() {
        let rate = 48000;
        let mut unit = LimiterUnit::new(rate);
        unit.apply(&Effect::Limiter(LimiterSpec { lookahead_ms: 2.0, ..LimiterSpec::default() }));
        let delay = unit.latency();
        assert_eq!(delay, 96);
        let mut phase = 0.0;
        let original = sine(rate, 1000.0, 0.5, 4800, &mut phase);
        let mut audio = original.clone();
        unit.run(&mut audio);
        for frame in delay..4800 {
            assert_eq!(audio[frame * CHANNELS], original[(frame - delay) * CHANNELS]);
        }
    }

    #[test]
    fn nonsense_settings_cannot_break_the_audio() {
        let rate = 48000;
        let nan = f32::NAN;
        let mut units: Vec<Box<dyn Processor>> = vec![
            Box::new(GateUnit::new(rate)),
            Box::new(CompressorUnit::new(rate)),
            Box::new(LimiterUnit::new(rate)),
        ];
        units[0].apply(&Effect::Gate(GateSpec {
            threshold_db: nan,
            range_db: f32::NEG_INFINITY,
            attack_ms: -1.0,
            hold_ms: 1e12,
            release_ms: nan,
            hysteresis_db: nan,
            lookahead_ms: 1e9,
            rms_ms: nan,
            detector_hp_hz: nan,
            detector_lp_hz: -1.0,
            dry_db: nan,
            invert: true,
            key: Some(u64::MAX),
            listen_detector: false,
        }));
        units[1].apply(&Effect::Compressor(CompressorSpec {
            threshold_db: 50.0,
            ratio: 0.0,
            knee_db: nan,
            attack_ms: nan,
            release_ms: -5.0,
            makeup_db: f32::INFINITY,
            auto_makeup: true,
            rms_ms: nan,
            lookahead_ms: 1e9,
            mix: 7.0,
            detector_hp_hz: nan,
            detector_lp_hz: -3.0,
            auto_release: true,
            classic_attack: true,
            feedback: true,
            limit_output: true,
            listen_detector: false,
            dry_db: nan,
            key: None,
            oversampling: Oversampling::X4,
        }));
        units[2].apply(&Effect::Limiter(LimiterSpec { ceiling_db: nan, gain_db: nan, release_ms: 0.0, lookahead_ms: 1e9, true_peak: true }));
        for unit in &mut units {
            let mut phase = 0.0;
            let mut audio = sine(rate, 440.0, 0.8, 4800, &mut phase);
            unit.run(&mut audio);
            assert!(audio.iter().all(|s| s.is_finite()));
        }
    }

    #[test]
    fn a_line_can_follow_the_level_of_another_source() {
        let rate = 48000u32;
        let key = keys::level_of(9_000_001);
        let mut phase = 0.0;
        let rms = |audio: &[f32]| (audio.iter().map(|sample| sample * sample).sum::<f32>() / audio.len() as f32).sqrt();
        let db = |ratio: f32| 20.0 * ratio.max(1e-12).log10();

        // A compressor on quiet music, listening to a microphone.
        let mut duck = CompressorUnit::new(rate);
        let spec = CompressorSpec {
            threshold_db: -30.0,
            ratio: 4.0,
            knee_db: 0.0,
            attack_ms: 1.0,
            release_ms: 50.0,
            key: Some(9_000_001),
            ..CompressorSpec::default()
        };
        duck.apply(&Effect::Compressor(spec));
        // Nobody speaks: the music is untouched, however loud it is itself.
        key.force(0.0);
        let mut music = sine(rate, 440.0, 0.9, 9600, &mut phase);
        let before = rms(&music[4800..]);
        duck.run(&mut music);
        assert!((db(rms(&music[4800..]) / before)).abs() < 0.1);
        // Somebody speaks at -10 dB: 20 dB over at 4:1 takes the music down by 15 dB.
        key.force(10f32.powf(-10.0 / 20.0));
        let mut music = sine(rate, 440.0, 0.05, 19200, &mut phase);
        let before = rms(&music[9600..]);
        duck.run(&mut music);
        let change = db(rms(&music[9600..]) / before);
        assert!((change + 15.0).abs() < 0.5, "the music changed by {change:.1} dB");
        assert!(duck.reduction_db() > 14.0);

        // A gate that opens only while the other source is live.
        let mut gate = GateUnit::new(rate);
        gate.apply(&Effect::Gate(GateSpec { threshold_db: -40.0, range_db: GateSpec::MIN_RANGE_DB, hold_ms: 0.0, key: Some(9_000_001), ..GateSpec::default() }));
        key.force(0.0);
        let mut audio = sine(rate, 440.0, 0.9, 19200, &mut phase);
        gate.run(&mut audio);
        assert!(rms(&audio[9600..]) < 1e-3, "the gate stayed open on its own loud signal");
        key.force(0.5);
        let mut audio = sine(rate, 440.0, 0.01, 19200, &mut phase);
        let before = rms(&audio[9600..]);
        gate.run(&mut audio);
        assert!((db(rms(&audio[9600..]) / before)).abs() < 0.1, "the gate did not open for the other source");
        // Back to its own signal when the key is taken away.
        gate.apply(&Effect::Gate(GateSpec { threshold_db: -40.0, range_db: GateSpec::MIN_RANGE_DB, hold_ms: 0.0, ..GateSpec::default() }));
        let mut audio = sine(rate, 440.0, 0.9, 19200, &mut phase);
        let before = rms(&audio[9600..]);
        gate.run(&mut audio);
        assert!((db(rms(&audio[9600..]) / before)).abs() < 0.1);
    }
}
