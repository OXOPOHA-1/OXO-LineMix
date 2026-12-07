//! Equaliser+: lines drawn over the spectrum, for four sections that work
//! together, frequency by frequency, in an order the user chooses.
//!
//! In the **equaliser** the line is the gain at each frequency: any shape
//! at all, as steep as it is drawn, which filters made of a few bands cannot
//! do. In the **gate** the line is a threshold: whatever part of the
//! spectrum is quieter than it goes silent, each frequency on its own. In
//! the **compressor** it is a threshold too: whatever rises above it is
//! pressed back towards it. **Noise reduction** takes a noise print (a
//! measured noise, which can be reshaped by hand) away from each frequency,
//! and its line says how much of it, frequency by frequency.
//!
//! The sound is taken apart into overlapping frames of the spectrum once,
//! and every section that is on works on the same frames, one after another
//! in the chosen order: a gate after the equaliser hears the sound as the
//! equaliser left it. A section that is off costs nothing. How long a frame
//! is is a choice: longer frames tell nearby frequencies apart (a hum at
//! 50 Hz from a voice at 100) and cost delay.

use realfft::num_complex::Complex;
use serde::{Deserialize, Serialize};

use super::analyser::{Analyser, SPECTRUM_BANDS};
use super::denoise::{PRINT_POINTS, PRINT_STEP_HZ};
use super::stft::{MinimumPhase, Shape, Stft, frame_latency, frame_size};
use super::{Effect, Processor};

/// Most points one curve can have.
pub const MAX_CURVE_POINTS: usize = 128;
/// Frequencies a point can sit at.
pub const CURVE_FROM_HZ: f32 = 20.0;
pub const CURVE_TO_HZ: f32 = 24_000.0;
/// A tone shows not in one bin but in a few around it, weaker towards the
/// sides. Each bin is judged by the strongest of its neighbours this far to
/// either side, so that a tone is treated as a whole and not by its edges.
const NEIGHBOURS: usize = 2;
/// The meter looks at the part of the spectrum that matters to the ear.
const METER_LIMIT_HZ: f32 = 8000.0;
/// Noise reduction: a frame's power is averaged over this long, and over at
/// least [`SUBTRACT_AVERAGE_FRAMES`] frames, before the noise is taken from
/// it. Noise in one frame alone strays far from its print, up and down, and
/// taking the print from what strays up would leave chirps behind.
const SUBTRACT_AVERAGE_SECONDS: f32 = 0.03;
const SUBTRACT_AVERAGE_FRAMES: f32 = 6.0;

/// One of the four sections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectralMode {
    /// The line is a gain.
    #[default]
    Eq,
    /// The line is a threshold; what is below it is silenced.
    Gate,
    /// The line is a threshold; what is above it is turned down.
    Compressor,
    /// A noise print is taken away; the line is how much of it.
    Subtract,
}

impl SpectralMode {
    pub const ALL: [SpectralMode; 4] = [SpectralMode::Eq, SpectralMode::Gate, SpectralMode::Compressor, SpectralMode::Subtract];
    /// The order a new effect works in: the noise taken away first, then
    /// the gate, the compressor, and the tone shaped last.
    pub const FIRST_ORDER: [SpectralMode; 4] = [SpectralMode::Subtract, SpectralMode::Gate, SpectralMode::Compressor, SpectralMode::Eq];

    pub fn index(self) -> usize {
        match self {
            SpectralMode::Eq => 0,
            SpectralMode::Gate => 1,
            SpectralMode::Compressor => 2,
            SpectralMode::Subtract => 3,
        }
    }

    /// The range a point's level can take in this section, dB.
    pub fn range_db(self) -> (f32, f32) {
        match self {
            SpectralMode::Eq => (-60.0, 24.0),
            SpectralMode::Gate | SpectralMode::Compressor => (-110.0, 0.0),
            SpectralMode::Subtract => (-24.0, 12.0),
        }
    }

    /// Where a new line of this section starts: doing nothing, or close to it.
    pub fn resting_db(self) -> f32 {
        match self {
            SpectralMode::Eq | SpectralMode::Subtract => 0.0,
            SpectralMode::Gate => -70.0,
            SpectralMode::Compressor => -30.0,
        }
    }

    /// How frames are cut when this is the kind of work done: an equaliser
    /// alone is a fixed filter and is applied exactly, with an eighth of a
    /// frame of delay; anything that judges the spectrum needs the lopsided
    /// window, with a quarter.
    fn shape(self) -> Shape {
        if self == SpectralMode::Eq { Shape::Flat } else { Shape::Lopsided }
    }
}

/// How long a frame of the spectrum is: longer tells nearer frequencies
/// apart, and adds more delay: an eighth of the frame for the equaliser
/// alone, a quarter as soon as another section is on (the delays below are
/// the latter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectralSize {
    /// About 20 ms: bins some 47 Hz apart, 5 ms of delay.
    #[default]
    Ms20,
    /// About 40 ms: 23 Hz apart, 11 ms.
    Ms40,
    /// About 85 ms: 12 Hz apart, 21 ms.
    Ms85,
    /// About 170 ms: 6 Hz apart, 43 ms.
    Ms170,
}

impl SpectralSize {
    pub const ALL: [SpectralSize; 4] = [SpectralSize::Ms20, SpectralSize::Ms40, SpectralSize::Ms85, SpectralSize::Ms170];

    /// The shortest length of sound a frame spans.
    pub fn seconds(self) -> f64 {
        match self {
            SpectralSize::Ms20 => 0.02,
            SpectralSize::Ms40 => 0.04,
            SpectralSize::Ms85 => 0.085,
            SpectralSize::Ms170 => 0.17,
        }
    }

    /// Delay added when the work is of `mode`'s kind (the equaliser alone,
    /// or anything else), at `sample_rate`, ms. The frame is a power of two
    /// long, so this differs a little from rate to rate.
    pub fn latency_ms_at(self, mode: SpectralMode, sample_rate: u32) -> f32 {
        frame_latency(frame_size(sample_rate, self.seconds()), mode.shape()) as f32 * 1000.0 / sample_rate as f32
    }

    /// The same at 48 kHz: what the window shows.
    pub fn latency_ms(self, mode: SpectralMode) -> f32 {
        self.latency_ms_at(mode, 48_000)
    }

    /// Distance between two frequencies the frames tell apart, Hz, at 48 kHz.
    pub fn resolution_hz(self) -> f32 {
        48_000.0 / frame_size(48_000, self.seconds()) as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub hz: f32,
    pub db: f32,
}

/// One section's own settings: whether it works, its line, and the dials
/// that belong to its kind (the others are kept but unused).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpectralSection {
    pub on: bool,
    /// The line, from low to high. Between points it runs straight on a
    /// logarithmic frequency scale (or smoothly, see
    /// [`SpectralSpec::smooth`]); beyond the ends it stays level.
    pub points: Vec<CurvePoint>,
    /// Compressor: how hard what is above the line is pressed down.
    pub ratio: f32,
    /// Gate: how far what is below the line is turned down, dB. Noise
    /// reduction: the furthest any frequency is turned down.
    pub range_db: f32,
    /// How fast the gate opens / the compressor bites / noise reduction
    /// lets a frequency come back, ms.
    pub attack_ms: f32,
    /// How fast the gate closes / the compressor lets go / noise reduction
    /// turns a frequency down, ms.
    pub release_ms: f32,
    /// Gate: how long a frequency stays open after it fell below the line.
    pub hold_ms: f32,
    /// Gate: a frequency closes this far below the line, so that one
    /// hovering at it does not flutter.
    pub hysteresis_db: f32,
    /// Noise reduction: how much of the print is taken away, as a share of
    /// it (1 = the noise as measured), before the line's own amount.
    pub amount: f32,
}

impl Default for SpectralSection {
    fn default() -> Self {
        Self::resting(SpectralMode::Eq)
    }
}

impl SpectralSection {
    /// A section of the given kind that is off and would do nothing (or
    /// nearly) if it were switched on.
    pub fn resting(mode: SpectralMode) -> Self {
        let db = mode.resting_db();
        Self {
            on: false,
            points: [60.0, 250.0, 1000.0, 4000.0, 12_000.0].into_iter().map(|hz| CurvePoint { hz, db }).collect(),
            ratio: 4.0,
            range_db: if mode == SpectralMode::Subtract { -30.0 } else { -40.0 },
            attack_ms: 5.0,
            release_ms: 120.0,
            hold_ms: 0.0,
            hysteresis_db: 0.0,
            amount: 1.0,
        }
    }

    /// The same with every value in range and the points in order.
    fn sanitised(&self, mode: SpectralMode) -> Self {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        let (low, high) = mode.range_db();
        let rest = mode.resting_db();
        let mut points: Vec<CurvePoint> = self
            .points
            .iter()
            .take(MAX_CURVE_POINTS)
            .map(|point| CurvePoint {
                hz: finite(point.hz, 1000.0).clamp(CURVE_FROM_HZ, CURVE_TO_HZ),
                db: finite(point.db, rest).clamp(low, high),
            })
            .collect();
        points.sort_by(|a, b| a.hz.total_cmp(&b.hz));
        if points.is_empty() {
            points.push(CurvePoint { hz: 1000.0, db: rest });
        }
        Self {
            on: self.on,
            points,
            ratio: finite(self.ratio, 4.0).clamp(1.0, 100.0),
            range_db: finite(self.range_db, -40.0).clamp(-100.0, 0.0),
            attack_ms: finite(self.attack_ms, 5.0).clamp(0.0, 500.0),
            release_ms: finite(self.release_ms, 120.0).clamp(1.0, 5000.0),
            hold_ms: finite(self.hold_ms, 0.0).clamp(0.0, 3000.0),
            hysteresis_db: finite(self.hysteresis_db, 0.0).clamp(0.0, 24.0),
            amount: finite(self.amount, 1.0).clamp(0.0, 4.0),
        }
    }

    /// The line's level at a frequency, straight or `smooth` between the
    /// points. Expects the points in order.
    pub fn curve_db(&self, mode: SpectralMode, smooth: bool, hz: f32) -> f32 {
        let points = &self.points;
        let Some(first) = points.first() else { return mode.resting_db() };
        if hz <= first.hz {
            return first.db;
        }
        let last = points.len() - 1;
        // The first point at or above `hz`.
        let next = points.partition_point(|point| point.hz < hz);
        if next > last {
            return points[last].db;
        }
        let (a, b) = (points[next - 1], points[next]);
        if b.hz <= a.hz {
            return b.db;
        }
        let span = (b.hz / a.hz).ln();
        let along = (hz / a.hz).ln() / span;
        if !smooth || points.len() < 3 {
            return a.db + (b.db - a.db) * along;
        }
        // A cubic through the two points, its slope at each found from the
        // neighbours, and flat where the line turns, so that it never rises
        // above or dips below the points it passes.
        let secant = |i: usize| (points[i + 1].db - points[i].db) / (points[i + 1].hz / points[i].hz).ln().max(1e-6);
        let here = secant(next - 1);
        let slope_at = |i: usize| -> f32 {
            let before = if i > 0 { secant(i - 1) } else { secant(i) };
            let after = if i < last { secant(i) } else { secant(i - 1) };
            if before * after <= 0.0 {
                0.0
            } else {
                // The harmonic mean, held to three times the gentler slope.
                let mean = 2.0 / (1.0 / before + 1.0 / after);
                mean.clamp(-3.0 * before.abs().min(after.abs()), 3.0 * before.abs().min(after.abs()))
            }
        };
        let (m0, m1) = if here == 0.0 { (0.0, 0.0) } else { (slope_at(next - 1), slope_at(next)) };
        let t = along;
        let (t2, t3) = (t * t, t * t * t);
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        h00 * a.db + h10 * span * m0 + h01 * b.db + h11 * span * m1
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SpectralFile")]
pub struct SpectralSpec {
    /// The order the sections work in, each named once.
    pub order: [SpectralMode; 4],
    /// The section the window shows. A threshold or a print is about what
    /// comes in, so the live spectrum is taken before the effect while
    /// anything but the equaliser is shown, and after it for the equaliser.
    pub view: SpectralMode,
    pub eq: SpectralSection,
    pub gate: SpectralSection,
    pub compressor: SpectralSection,
    pub subtract: SpectralSection,
    /// Level of the result, dB.
    pub gain_db: f32,
    /// Length of the frames.
    pub size: SpectralSize,
    /// Run every line through its points in a smooth bend instead of
    /// straight lines; it never overshoots a point.
    pub smooth: bool,
    /// Noise reduction: the noise, in the noise suppressor's form (power per
    /// Hz in dB at [`PRINT_POINTS`] points [`PRINT_STEP_HZ`] apart). Empty
    /// until one was taken.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub print: Vec<f32>,
    /// Listening for a print right now. When it is switched off the print
    /// heard until then arrives as a finding of the chain. Never saved.
    #[serde(skip)]
    pub learn: bool,
}

impl Default for SpectralSpec {
    /// A new effect: the equaliser on and level, the rest off.
    fn default() -> Self {
        Self {
            order: SpectralMode::FIRST_ORDER,
            view: SpectralMode::Eq,
            eq: SpectralSection { on: true, ..SpectralSection::resting(SpectralMode::Eq) },
            gate: SpectralSection::resting(SpectralMode::Gate),
            compressor: SpectralSection::resting(SpectralMode::Compressor),
            subtract: SpectralSection::resting(SpectralMode::Subtract),
            gain_db: 0.0,
            size: SpectralSize::Ms20,
            smooth: false,
            print: Vec::new(),
            learn: false,
        }
    }
}

impl SpectralSpec {
    /// An effect with only `mode`'s section on, set as given, and shown.
    pub fn only(mode: SpectralMode, section: SpectralSection) -> Self {
        let mut spec = Self { view: mode, ..Self::default() };
        spec.eq.on = false;
        *spec.section_mut(mode) = SpectralSection { on: true, ..section };
        spec
    }

    pub fn section(&self, mode: SpectralMode) -> &SpectralSection {
        match mode {
            SpectralMode::Eq => &self.eq,
            SpectralMode::Gate => &self.gate,
            SpectralMode::Compressor => &self.compressor,
            SpectralMode::Subtract => &self.subtract,
        }
    }

    pub fn section_mut(&mut self, mode: SpectralMode) -> &mut SpectralSection {
        match mode {
            SpectralMode::Eq => &mut self.eq,
            SpectralMode::Gate => &mut self.gate,
            SpectralMode::Compressor => &mut self.compressor,
            SpectralMode::Subtract => &mut self.subtract,
        }
    }

    /// The sections that are on, in the order they work.
    pub fn working(&self) -> impl Iterator<Item = SpectralMode> + '_ {
        self.order.into_iter().filter(|mode| self.section(*mode).on)
    }

    /// Whether anything but the equaliser is on: then the frames are cut
    /// for judging the spectrum, with more delay.
    fn judges(&self) -> bool {
        self.gate.on || self.compressor.on || self.subtract.on
    }

    /// The kind of work done, for the delay: the equaliser's, or the rest's.
    fn kind(&self) -> SpectralMode {
        if self.judges() { SpectralMode::Gate } else { SpectralMode::Eq }
    }

    /// Whether there is a print that can be used.
    pub fn has_print(&self) -> bool {
        self.print.len() == PRINT_POINTS && self.print.iter().all(|value| value.is_finite())
    }

    /// Noise reduction is on but has nothing to take away yet.
    pub fn waits_for_print(&self) -> bool {
        self.subtract.on && !self.has_print()
    }

    /// Delay added, ms (at 48 kHz; see [`SpectralSize::latency_ms_at`]).
    pub fn latency_ms(&self) -> f32 {
        self.size.latency_ms(self.kind())
    }

    /// The same setting with every value in range, the points in order and
    /// every section named once in the order.
    pub fn sanitised(&self) -> Self {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        let whole = SpectralMode::ALL.iter().all(|mode| self.order.contains(mode));
        Self {
            order: if whole { self.order } else { SpectralMode::FIRST_ORDER },
            view: self.view,
            eq: self.eq.sanitised(SpectralMode::Eq),
            gate: self.gate.sanitised(SpectralMode::Gate),
            compressor: self.compressor.sanitised(SpectralMode::Compressor),
            subtract: self.subtract.sanitised(SpectralMode::Subtract),
            gain_db: finite(self.gain_db, 0.0).clamp(-24.0, 24.0),
            size: self.size,
            smooth: self.smooth,
            print: if self.has_print() { self.print.clone() } else { Vec::new() },
            learn: self.learn,
        }
    }

    /// A section's line at a frequency. Expects the points in order.
    pub fn curve_db(&self, mode: SpectralMode, hz: f32) -> f32 {
        self.section(mode).curve_db(mode, self.smooth, hz)
    }

    /// The print's level at a frequency, dB of power per Hz; `None` without
    /// a print.
    pub fn print_db(&self, hz: f32) -> Option<f32> {
        self.has_print().then(|| print_at(&self.print, hz))
    }
}

/// What a file may hold: this version's sections, or the single curve of
/// one mode that came before them, which becomes that section alone.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SpectralFile {
    order: Option<[SpectralMode; 4]>,
    view: Option<SpectralMode>,
    eq: Option<SpectralSection>,
    gate: Option<SpectralSection>,
    compressor: Option<SpectralSection>,
    subtract: Option<SpectralSection>,
    gain_db: Option<f32>,
    size: Option<SpectralSize>,
    smooth: Option<bool>,
    print: Vec<f32>,
    // Before the sections.
    mode: Option<SpectralMode>,
    points: Option<Vec<CurvePoint>>,
    ratio: Option<f32>,
    range_db: Option<f32>,
    attack_ms: Option<f32>,
    release_ms: Option<f32>,
    hold_ms: Option<f32>,
    hysteresis_db: Option<f32>,
    amount: Option<f32>,
}

impl From<SpectralFile> for SpectralSpec {
    fn from(file: SpectralFile) -> Self {
        let sections_given = file.eq.is_some() || file.gate.is_some() || file.compressor.is_some() || file.subtract.is_some();
        let old = !sections_given && (file.mode.is_some() || file.points.is_some());
        let mut spec = if old {
            let mode = file.mode.unwrap_or_default();
            let rest = SpectralSection::resting(mode);
            SpectralSpec::only(
                mode,
                SpectralSection {
                    on: true,
                    points: file.points.unwrap_or(rest.points),
                    ratio: file.ratio.unwrap_or(rest.ratio),
                    range_db: file.range_db.unwrap_or(rest.range_db),
                    attack_ms: file.attack_ms.unwrap_or(rest.attack_ms),
                    release_ms: file.release_ms.unwrap_or(rest.release_ms),
                    hold_ms: file.hold_ms.unwrap_or(rest.hold_ms),
                    hysteresis_db: file.hysteresis_db.unwrap_or(rest.hysteresis_db),
                    amount: file.amount.unwrap_or(rest.amount),
                },
            )
        } else {
            let mut spec = SpectralSpec::default();
            for (mode, given) in [(SpectralMode::Eq, file.eq), (SpectralMode::Gate, file.gate), (SpectralMode::Compressor, file.compressor), (SpectralMode::Subtract, file.subtract)] {
                if let Some(given) = given {
                    *spec.section_mut(mode) = given;
                }
            }
            if let Some(order) = file.order {
                spec.order = order;
            }
            if let Some(view) = file.view {
                spec.view = view;
            }
            spec
        };
        spec.gain_db = file.gain_db.unwrap_or(0.0);
        spec.size = file.size.unwrap_or_default();
        spec.smooth = file.smooth.unwrap_or(false);
        spec.print = file.print;
        spec
    }
}

/// The level of a print at `hz`, read between its points.
fn print_at(print: &[f32], hz: f32) -> f32 {
    let at = (hz / PRINT_STEP_HZ).max(0.0);
    let below = (at as usize).min(PRINT_POINTS - 1);
    let above = (below + 1).min(PRINT_POINTS - 1);
    print[below] + (print[above] - print[below]) * (at - below as f32).clamp(0.0, 1.0)
}

/// How fast a gain moves towards where it is going, per frame.
#[derive(Clone, Copy, Default)]
struct Keeps {
    /// When it rises.
    up: f32,
    /// When it falls.
    down: f32,
}

/// Move `gain` towards `target`.
fn glide(gain: &mut f32, target: f32, keeps: Keeps) {
    let keep = if target > *gain { keeps.up } else { keeps.down };
    let now = target + (*gain - target) * keep;
    *gain = if (now - target).abs() < 1e-5 { target } else { now };
}

pub(crate) struct SpectralUnit {
    sample_rate: u32,
    stft: Stft,
    /// The setting exactly as given, to recognise it next time.
    spec: SpectralSpec,
    size: SpectralSize,
    /// The frames are cut for judging the spectrum (see [`SpectralSpec::judges`]).
    judging: bool,
    /// The sections in their order, and which of them work (noise reduction
    /// only with a print).
    order: [SpectralMode; 4],
    working: [bool; 4],
    view: SpectralMode,
    /// Equaliser, per bin: its gain, and the same as a response of least
    /// delay (see [`Stft::minimum_phase`]) for when it works alone.
    eq_gain: Vec<f32>,
    response: Vec<Complex<f32>>,
    minimum_phase: MinimumPhase,
    /// Gate and compressor, per bin: the threshold as power. Noise
    /// reduction: the noise power to take away.
    gate_line: Vec<f32>,
    compressor_line: Vec<f32>,
    noise: Vec<f32>,
    /// Per bin: the gain each judging section is at right now.
    gate_gain: Vec<f32>,
    compressor_gain: Vec<f32>,
    subtract_gain: Vec<f32>,
    /// Per bin, this frame: the power as the sections so far have left it,
    /// all their gains together, and the judging ones' alone (for the meter).
    power: Vec<f32>,
    total: Vec<f32>,
    judged: Vec<f32>,
    /// Noise reduction, per bin: the recent average power.
    average: Vec<f32>,
    average_keep: f32,
    /// Gate, per bin: open or closed, and frames left to hold it open.
    open: Vec<bool>,
    hold: Vec<u32>,
    hold_frames: u32,
    /// Gate: what the threshold is multiplied by to close, and how far a
    /// closed frequency goes down.
    close: f32,
    gate_floor: f32,
    /// Noise reduction: the furthest a frequency goes down.
    subtract_floor: f32,
    /// Compressor: gain = (power / threshold) ^ slope.
    slope: f32,
    gate_keeps: Keeps,
    compressor_keeps: Keeps,
    subtract_keeps: Keeps,
    out_gain: f32,
    meter_bins: usize,
    lowest: f32,
    /// Listening for a print: power summed per bin, and frames summed.
    learn_sum: Vec<f64>,
    learn_count: u32,
    finding: Vec<f32>,
    finding_ready: bool,
    /// The live spectrum, built the first time the window is opened.
    analyser: Option<Box<Analyser>>,
    watched: bool,
}

impl SpectralUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let stft = Stft::new(sample_rate, SpectralSize::Ms20.seconds(), Shape::Flat);
        let reserve = |mut section: SpectralSection| {
            section.points.reserve(MAX_CURVE_POINTS);
            section
        };
        let given = SpectralSpec::default();
        let mut unit = Self {
            sample_rate,
            stft,
            spec: SpectralSpec {
                eq: reserve(given.eq.clone()),
                gate: reserve(given.gate.clone()),
                compressor: reserve(given.compressor.clone()),
                subtract: reserve(given.subtract.clone()),
                ..given
            },
            size: SpectralSize::Ms20,
            judging: false,
            order: SpectralMode::FIRST_ORDER,
            working: [false; 4],
            view: SpectralMode::Eq,
            eq_gain: Vec::new(),
            response: Vec::new(),
            minimum_phase: MinimumPhase::new(frame_size(sample_rate, SpectralSize::Ms20.seconds())),
            gate_line: Vec::new(),
            compressor_line: Vec::new(),
            noise: Vec::new(),
            gate_gain: Vec::new(),
            compressor_gain: Vec::new(),
            subtract_gain: Vec::new(),
            power: Vec::new(),
            total: Vec::new(),
            judged: Vec::new(),
            average: Vec::new(),
            average_keep: 0.0,
            open: Vec::new(),
            hold: Vec::new(),
            hold_frames: 0,
            close: 1.0,
            gate_floor: 0.0,
            subtract_floor: 0.0,
            slope: 0.0,
            gate_keeps: Keeps::default(),
            compressor_keeps: Keeps::default(),
            subtract_keeps: Keeps::default(),
            out_gain: 1.0,
            meter_bins: 1,
            lowest: 1.0,
            learn_sum: Vec::new(),
            learn_count: 0,
            finding: Vec::new(),
            finding_ready: false,
            analyser: None,
            watched: false,
        };
        unit.resize();
        unit.configure(&SpectralSpec::default());
        unit
    }

    /// Fit the per-bin memory to the frames of `self.stft`.
    fn resize(&mut self) {
        let bins = self.stft.bins();
        self.eq_gain = vec![1.0; bins];
        self.response = vec![Complex::new(1.0, 0.0); bins];
        self.gate_line = vec![0.0; bins];
        self.compressor_line = vec![0.0; bins];
        self.noise = vec![0.0; bins];
        self.gate_gain = vec![1.0; bins];
        self.compressor_gain = vec![1.0; bins];
        self.subtract_gain = vec![1.0; bins];
        self.power = vec![0.0; bins];
        self.total = vec![1.0; bins];
        self.judged = vec![1.0; bins];
        self.average = vec![0.0; bins];
        let frame = self.stft.frame_seconds();
        self.average_keep = (-frame / SUBTRACT_AVERAGE_SECONDS.max(SUBTRACT_AVERAGE_FRAMES * frame)).exp();
        self.open = vec![false; bins];
        self.hold = vec![0; bins];
        self.learn_sum = vec![0.0; bins];
        self.learn_count = 0;
        self.meter_bins = ((METER_LIMIT_HZ / self.stft.bin_hz()) as usize).clamp(1, bins);
    }

    fn configure(&mut self, given: &SpectralSpec) {
        let stopped_learning = self.spec.learn && !given.learn;
        let started_learning = given.learn && !self.spec.learn;
        let judging = given.judges();
        if given.size != self.size || judging != self.judging {
            // New frames: another length, or another way of cutting them.
            // This is a change the user made, and the only one here that
            // asks for memory.
            self.size = given.size;
            self.judging = judging;
            self.stft = Stft::new(self.sample_rate, given.size.seconds(), given.kind().shape());
            self.minimum_phase = MinimumPhase::new(frame_size(self.sample_rate, given.size.seconds()));
            self.resize();
        }
        let was_working = self.working;
        self.spec.clone_from(given);
        // A checked copy, built for this change: its lists of points and of
        // the print are new memory, taken and given back here on the audio
        // thread. That happens once per change the user makes, never per block.
        let spec = given.sanitised();
        self.order = spec.order;
        self.view = spec.view;
        self.working = [spec.eq.on, spec.gate.on, spec.compressor.on, spec.subtract.on && spec.has_print()];
        let bin_hz = self.stft.bin_hz();
        let full_scale_power = self.stft.full_scale().powi(2);
        let density_to_power = self.stft.density_to_power();
        for k in 0..self.eq_gain.len() {
            let hz = (k as f32 * bin_hz).max(1.0);
            self.eq_gain[k] = 10f32.powf(spec.curve_db(SpectralMode::Eq, hz) / 20.0);
            self.gate_line[k] = 10f32.powf(spec.curve_db(SpectralMode::Gate, hz) / 10.0) * full_scale_power;
            self.compressor_line[k] = 10f32.powf(spec.curve_db(SpectralMode::Compressor, hz) / 10.0) * full_scale_power;
            self.noise[k] = if spec.has_print() {
                let noise = print_at(&spec.print, hz).clamp(-300.0, 60.0);
                10f32.powf((noise + spec.curve_db(SpectralMode::Subtract, hz)) / 10.0) * density_to_power * spec.subtract.amount
            } else {
                0.0
            };
        }
        if spec.eq.on && !judging {
            self.minimum_phase.run(&self.eq_gain, &mut self.response);
        }
        self.gate_floor = if spec.gate.range_db <= -99.5 { 0.0 } else { 10f32.powf(spec.gate.range_db / 20.0) };
        self.subtract_floor = if spec.subtract.range_db <= -99.5 { 0.0 } else { 10f32.powf(spec.subtract.range_db / 20.0) };
        self.slope = -(1.0 - 1.0 / spec.compressor.ratio) * 0.5;
        self.close = 10f32.powf(-spec.gate.hysteresis_db / 10.0);
        let frame = self.stft.frame_seconds();
        self.hold_frames = (spec.gate.hold_ms * 0.001 / frame).round() as u32;
        let keep = |ms: f32| if ms <= 0.0 { 0.0 } else { (-frame / (ms * 0.001)).exp() };
        // A gate opens with its attack; a compressor bites (its gain falls)
        // with its attack; noise reduction lets a frequency back with its attack.
        self.gate_keeps = Keeps { up: keep(spec.gate.attack_ms), down: keep(spec.gate.release_ms) };
        self.compressor_keeps = Keeps { up: keep(spec.compressor.release_ms), down: keep(spec.compressor.attack_ms) };
        self.subtract_keeps = Keeps { up: keep(spec.subtract.attack_ms), down: keep(spec.subtract.release_ms) };
        self.out_gain = 10f32.powf(spec.gain_db / 20.0);
        // A section switched on starts from nothing done.
        if self.working[1] && !was_working[1] {
            self.gate_gain.fill(1.0);
            self.open.fill(false);
            self.hold.fill(0);
        }
        if self.working[2] && !was_working[2] {
            self.compressor_gain.fill(1.0);
        }
        if self.working[3] && !was_working[3] {
            self.subtract_gain.fill(1.0);
            self.average.fill(0.0);
        }
        if started_learning {
            self.learn_sum.fill(0.0);
            self.learn_count = 0;
            self.finding_ready = false;
            if self.finding.capacity() < PRINT_POINTS {
                // The previous print was collected and took its memory along;
                // a click asked for this one.
                self.finding = Vec::with_capacity(PRINT_POINTS);
            }
        }
        if stopped_learning && self.learn_count > 0 {
            self.finish_print();
        }
    }

    /// Turn what was heard while learning into a print.
    fn finish_print(&mut self) {
        let last = self.learn_sum.len() - 1;
        let bin_hz = self.stft.bin_hz();
        let scale = 1.0 / (self.learn_count as f64 * self.stft.density_to_power() as f64);
        self.finding.clear();
        for point in 0..PRINT_POINTS {
            let at = point as f32 * PRINT_STEP_HZ / bin_hz;
            let below = (at as usize).min(last);
            let above = (below + 1).min(last);
            let along = (at - below as f32).clamp(0.0, 1.0) as f64;
            let mean = self.learn_sum[below] + (self.learn_sum[above] - self.learn_sum[below]) * along;
            self.finding.push((10.0 * (mean * scale).max(1e-30).log10()) as f32);
        }
        self.learn_count = 0;
        self.finding_ready = true;
    }
}

/// The strongest power among a bin and its neighbours.
fn around(power: &[f32], k: usize) -> f32 {
    let last = power.len() - 1;
    power[k.saturating_sub(NEIGHBOURS)..=(k + NEIGHBOURS).min(last)].iter().copied().fold(0.0f32, f32::max)
}

/// A section's gains, worked out for every bin, applied to what the next
/// section hears and to the result.
fn take_effect(gains: &[f32], power: &mut [f32], total: &mut [f32], judged: &mut [f32]) {
    for (((gain, power), total), judged) in gains.iter().zip(power.iter_mut()).zip(total.iter_mut()).zip(judged.iter_mut()) {
        *power *= gain * gain;
        *total *= gain;
        *judged *= gain;
    }
}

impl Processor for SpectralUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Spectral(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let watched = self.watched;
        // A threshold or a print is about what comes in; an equaliser's
        // spectrum is shown as it comes out.
        let shown_before = self.view != SpectralMode::Eq;
        if watched
            && shown_before
            && let Some(analyser) = &mut self.analyser
        {
            analyser.push(stereo);
        }
        let learning = self.spec.learn;
        let Self {
            stft,
            judging,
            order,
            working,
            eq_gain,
            response,
            gate_line,
            compressor_line,
            noise,
            gate_gain,
            compressor_gain,
            subtract_gain,
            power,
            total,
            judged,
            average,
            average_keep,
            open,
            hold,
            hold_frames,
            close,
            gate_floor,
            subtract_floor,
            slope,
            gate_keeps,
            compressor_keeps,
            subtract_keeps,
            out_gain,
            meter_bins,
            lowest,
            learn_sum,
            learn_count,
            ..
        } = self;
        let (judging, order, working, out_gain) = (*judging, *order, *working, *out_gain);
        let (average_keep, hold_frames, close, gate_floor, subtract_floor, slope) = (*average_keep, *hold_frames, *close, *gate_floor, *subtract_floor, *slope);
        let (gate_keeps, compressor_keeps, subtract_keeps) = (*gate_keeps, *compressor_keeps, *subtract_keeps);
        stft.run(stereo, |left, mut right| {
            if !judging && !learning {
                // The equaliser alone (or nothing): a fixed filter, exact.
                if working[0] {
                    for (bin, response) in left.iter_mut().zip(response.iter()) {
                        *bin *= response * out_gain;
                    }
                    if let Some(right) = right.as_deref_mut() {
                        for (bin, response) in right.iter_mut().zip(response.iter()) {
                            *bin *= response * out_gain;
                        }
                    }
                } else if out_gain != 1.0 {
                    for bin in left.iter_mut().chain(right.into_iter().flat_map(|right| right.iter_mut())) {
                        *bin *= out_gain;
                    }
                }
                return;
            }
            match right.as_deref() {
                Some(right) => {
                    for ((power, l), r) in power.iter_mut().zip(left.iter()).zip(right) {
                        *power = (l.norm_sqr() + r.norm_sqr()) * 0.5;
                    }
                }
                None => {
                    for (power, l) in power.iter_mut().zip(left.iter()) {
                        *power = l.norm_sqr();
                    }
                }
            }
            if learning {
                // The print is of what comes in, before any section.
                for (sum, power) in learn_sum.iter_mut().zip(power.iter()) {
                    *sum += *power as f64;
                }
                *learn_count = learn_count.saturating_add(1);
            }
            if !judging {
                // Learning while only the equaliser works: the equaliser as
                // a fixed filter, as ever.
                for (bin, response) in left.iter_mut().zip(response.iter()) {
                    *bin *= if working[0] { *response * out_gain } else { Complex::new(out_gain, 0.0) };
                }
                if let Some(right) = right.as_deref_mut() {
                    for (bin, response) in right.iter_mut().zip(response.iter()) {
                        *bin *= if working[0] { *response * out_gain } else { Complex::new(out_gain, 0.0) };
                    }
                }
                return;
            }
            total.fill(1.0);
            judged.fill(1.0);
            for mode in order {
                if !working[mode.index()] {
                    continue;
                }
                match mode {
                    SpectralMode::Eq => {
                        for ((gain, power), total) in eq_gain.iter().zip(power.iter_mut()).zip(total.iter_mut()) {
                            *power *= gain * gain;
                            *total *= gain;
                        }
                    }
                    // Opens with the attack, closes with the release, after
                    // the hold and below the hysteresis.
                    SpectralMode::Gate => {
                        for k in 0..power.len() {
                            let heard = around(power, k);
                            let threshold = gate_line[k];
                            if heard >= threshold {
                                open[k] = true;
                                hold[k] = hold_frames;
                            } else if heard < threshold * close {
                                if hold[k] > 0 {
                                    hold[k] -= 1;
                                } else {
                                    open[k] = false;
                                }
                            }
                            glide(&mut gate_gain[k], if open[k] { 1.0 } else { gate_floor }, gate_keeps);
                        }
                        take_effect(gate_gain, power, total, judged);
                    }
                    // Bites with the attack, lets go with the release.
                    SpectralMode::Compressor => {
                        for k in 0..power.len() {
                            let heard = around(power, k);
                            let threshold = compressor_line[k];
                            let target = if heard > threshold { (heard / threshold).powf(slope) } else { 1.0 };
                            glide(&mut compressor_gain[k], target, compressor_keeps);
                        }
                        take_effect(compressor_gain, power, total, judged);
                    }
                    // What is left of the power once the noise is gone, as
                    // a gain; never below the floor. The noise was measured
                    // coming in: the sections before have changed it as much
                    // as everything else.
                    SpectralMode::Subtract => {
                        for k in 0..power.len() {
                            average[k] = power[k] + (average[k] - power[k]) * average_keep;
                            let noise = noise[k] * total[k] * total[k];
                            let left_over = 1.0 - noise / average[k].max(1e-30);
                            glide(&mut subtract_gain[k], left_over.max(0.0).sqrt().max(subtract_floor), subtract_keeps);
                        }
                        take_effect(subtract_gain, power, total, judged);
                    }
                }
            }
            let kept: f32 = judged[..*meter_bins].iter().sum();
            *lowest = lowest.min(kept / *meter_bins as f32);
            for (bin, total) in left.iter_mut().zip(total.iter()) {
                *bin *= total * out_gain;
            }
            if let Some(right) = right.as_deref_mut() {
                for (bin, total) in right.iter_mut().zip(total.iter()) {
                    *bin *= total * out_gain;
                }
            }
        });
        if watched
            && !shown_before
            && let Some(analyser) = &mut self.analyser
        {
            analyser.push(stereo);
        }
    }

    fn clear(&mut self) {
        self.stft.clear();
        self.gate_gain.fill(1.0);
        self.compressor_gain.fill(1.0);
        self.subtract_gain.fill(1.0);
        self.average.fill(0.0);
        self.open.fill(false);
        self.hold.fill(0);
        self.lowest = 1.0;
        if let Some(analyser) = &mut self.analyser {
            analyser.clear();
        }
    }

    fn latency(&self) -> usize {
        self.stft.latency()
    }

    fn reduction_db(&mut self) -> f32 {
        let lowest = std::mem::replace(&mut self.lowest, 1.0);
        if lowest >= 1.0 { 0.0 } else { -20.0 * lowest.max(1e-6).log10() }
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

    fn watch(&mut self, on: bool) {
        self.watched = on;
        if on && self.analyser.is_none() {
            self.analyser = Some(Box::new(Analyser::new(self.sample_rate)));
        }
    }

    fn spectrum(&mut self) -> Option<&[f32; SPECTRUM_BANDS]> {
        self.analyser.as_mut()?.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::CHANNELS;

    fn tone(rate: u32, hz: f64, db: f32, seconds: f32) -> Vec<f32> {
        let amplitude = 10f64.powf(db as f64 / 20.0);
        let frames = (rate as f32 * seconds) as usize;
        (0..frames)
            .flat_map(|n| {
                let value = ((std::f64::consts::TAU * hz * n as f64 / rate as f64).sin() * amplitude) as f32;
                [value, value]
            })
            .collect()
    }

    fn level_db(audio: &[f32]) -> f32 {
        let tail = &audio[audio.len() / 2..];
        let mean = tail.iter().map(|sample| (*sample as f64).powi(2)).sum::<f64>() / tail.len() as f64;
        (10.0 * (mean * 2.0).max(1e-30).log10()) as f32
    }

    fn through(rate: u32, spec: &SpectralSpec, mut audio: Vec<f32>) -> (Vec<f32>, SpectralUnit) {
        let mut unit = SpectralUnit::new(rate);
        unit.apply(&Effect::Spectral(spec.clone()));
        // In blocks of an awkward size, as a device would deliver.
        for block in audio.chunks_mut(441 * CHANNELS) {
            unit.run(block);
        }
        (audio, unit)
    }

    /// Only `mode`'s section on, its line level at `db`, changed by `change`.
    fn flat_with(mode: SpectralMode, db: f32, change: impl FnOnce(&mut SpectralSection)) -> SpectralSpec {
        let mut section = SpectralSection { points: vec![CurvePoint { hz: 1000.0, db }], ..SpectralSection::resting(mode) };
        change(&mut section);
        SpectralSpec::only(mode, section)
    }

    fn flat(mode: SpectralMode, db: f32) -> SpectralSpec {
        flat_with(mode, db, |_| {})
    }

    /// The equaliser alone with these points.
    fn drawn(points: Vec<CurvePoint>) -> SpectralSpec {
        SpectralSpec::only(SpectralMode::Eq, SpectralSection { points, ..SpectralSection::resting(SpectralMode::Eq) })
    }

    struct Noise(u32);

    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as f32 / u32::MAX as f32 - 0.5
        }
    }

    #[test]
    fn a_level_curve_is_a_pure_delay_at_every_size() {
        // A level equaliser, a compressor that never reaches its line, and
        // nothing switched on at all: both ways of cutting frames.
        let mut nothing = SpectralSpec::default();
        nothing.eq.on = false;
        let level = [SpectralSpec::default(), flat(SpectralMode::Compressor, 0.0), nothing];
        for spec in level {
            for size in SpectralSize::ALL {
                for rate in [44100u32, 48000, 192000] {
                    // Different channels, so that both are really transformed.
                    let mut original = tone(rate, 440.0, -12.0, 0.6);
                    for (n, frame) in original.chunks_exact_mut(CHANNELS).enumerate() {
                        frame[1] = ((n * 7919) % 1000) as f32 / 1000.0 - 0.5;
                    }
                    let (audio, unit) = through(rate, &SpectralSpec { size, ..spec.clone() }, original.clone());
                    let delay = unit.latency();
                    assert!((delay as f32 * 1000.0 / rate as f32 - size.latency_ms_at(spec.kind(), rate)).abs() < 1e-3);
                    let mut worst = 0.0f32;
                    for n in delay + frame_size(rate, size.seconds())..original.len() / CHANNELS {
                        for channel in 0..CHANNELS {
                            worst = worst.max((audio[n * CHANNELS + channel] - original[(n - delay) * CHANNELS + channel]).abs());
                        }
                    }
                    assert!(worst < 2e-4, "{:?} {size:?} at {rate}: differs by {worst}", spec.kind());
                }
            }
        }
    }

    #[test]
    fn longer_frames_cost_a_fraction_of_their_length_and_tell_more_apart() {
        // An eighth of the frame for the equaliser alone, a quarter as soon
        // as anything else is on.
        let expected = [(SpectralSize::Ms20, 2.65, 46.9), (SpectralSize::Ms40, 5.31, 23.4), (SpectralSize::Ms85, 10.65, 11.7), (SpectralSize::Ms170, 21.31, 5.86)];
        for (size, latency, resolution) in expected {
            assert!((size.latency_ms(SpectralMode::Eq) - latency).abs() < 0.01, "{size:?}: {}", size.latency_ms(SpectralMode::Eq));
            let lopsided = size.latency_ms(SpectralMode::Gate);
            assert!((lopsided - 2.0 * latency - 1000.0 / 48000.0).abs() < 0.01, "{size:?}: {lopsided}");
            assert!((size.resolution_hz() - resolution).abs() < 0.1, "{size:?}: {}", size.resolution_hz());
            assert_eq!(Effect::Spectral(SpectralSpec { size, ..SpectralSpec::default() }).latency_ms(), size.latency_ms(SpectralMode::Eq));
            let mut both = SpectralSpec { size, ..SpectralSpec::default() };
            both.subtract.on = true;
            assert_eq!(Effect::Spectral(both).latency_ms(), lopsided);
        }
        // A hum at 60 Hz cut out by a narrow notch, its octave left alone:
        // only frames long enough to tell them apart can do that.
        let notch = |size: SpectralSize| SpectralSpec {
            size,
            ..drawn(vec![
                CurvePoint { hz: 48.0, db: 0.0 },
                CurvePoint { hz: 56.0, db: -40.0 },
                CurvePoint { hz: 64.0, db: -40.0 },
                CurvePoint { hz: 75.0, db: 0.0 },
            ])
        };
        for rate in [44100u32, 48000, 192000] {
            for size in SpectralSize::ALL {
                let hum = level_db(&through(rate, &notch(size), tone(rate, 60.0, -12.0, 3.0)).0) + 12.0;
                let octave = level_db(&through(rate, &notch(size), tone(rate, 120.0, -12.0, 3.0)).0) + 12.0;
                let near = level_db(&through(rate, &notch(size), tone(rate, 100.0, -12.0, 3.0)).0) + 12.0;
                // The shortest frames do not see a notch narrower than their
                // bins at all; the longest cut it deep and nothing else.
                let deepest = match size {
                    SpectralSize::Ms20 => 0.0,
                    SpectralSize::Ms40 => -5.0,
                    SpectralSize::Ms85 => -12.0,
                    SpectralSize::Ms170 => -25.0,
                };
                assert!(hum <= deepest + 0.05, "{rate} {size:?}: the hum is only {hum:.1} dB down");
                assert!(octave.abs() < 0.5 && near.abs() < 1.5, "{rate} {size:?}: 100 Hz {near:.1}, 120 Hz {octave:.1}");
            }
        }
    }

    #[test]
    fn the_equaliser_follows_the_drawn_curve_alone_and_with_others() {
        let rate = 48000u32;
        // Level up to 1 kHz, then down a cliff: 40 dB lower from 2 kHz on.
        let spec = drawn(vec![CurvePoint { hz: 1000.0, db: 0.0 }, CurvePoint { hz: 2000.0, db: -40.0 }]);
        assert!((spec.curve_db(SpectralMode::Eq, 100.0) - 0.0).abs() < 1e-6);
        assert!((spec.curve_db(SpectralMode::Eq, 1414.2) + 20.0).abs() < 0.1);
        assert!((spec.curve_db(SpectralMode::Eq, 9000.0) + 40.0).abs() < 1e-6);
        // Alone, and with a compressor on that never reaches its line (the
        // frames are then cut the other way).
        let mut with_other = spec.clone();
        with_other.compressor = SpectralSection { on: true, points: vec![CurvePoint { hz: 1000.0, db: 0.0 }], ..SpectralSection::resting(SpectralMode::Compressor) };
        for spec in [spec.clone(), with_other] {
            let low = level_db(&through(rate, &spec, tone(rate, 300.0, -12.0, 1.0)).0);
            let high = level_db(&through(rate, &spec, tone(rate, 5000.0, -12.0, 1.0)).0);
            assert!((low + 12.0).abs() < 0.5, "300 Hz came out at {low:.1} dB");
            assert!((high + 52.0).abs() < 2.0, "5 kHz came out at {high:.1} dB");
        }
        // Output gain applies on top.
        let louder = SpectralSpec { gain_db: 6.0, ..spec };
        let low = level_db(&through(rate, &louder, tone(rate, 300.0, -12.0, 1.0)).0);
        assert!((low + 6.0).abs() < 0.5, "{low:.1}");
    }

    #[test]
    fn a_smooth_curve_bends_through_its_points_without_overshooting() {
        let points = vec![
            CurvePoint { hz: 100.0, db: 0.0 },
            CurvePoint { hz: 200.0, db: 6.0 },
            CurvePoint { hz: 400.0, db: 6.0 },
            CurvePoint { hz: 800.0, db: -12.0 },
            CurvePoint { hz: 1600.0, db: -12.5 },
        ];
        let straight = drawn(points.clone());
        let smooth = SpectralSpec { smooth: true, ..straight.clone() };
        let eq = SpectralMode::Eq;
        for point in &points {
            assert!((smooth.curve_db(eq, point.hz) - point.db).abs() < 1e-4, "it misses {point:?}");
        }
        // Between two equal points it stays level, between rising points it
        // rises, and it never leaves the range of the two points around it.
        let mut previous = f32::MIN;
        for step in 0..=400 {
            let hz = 100.0 * 16f32.powf(step as f32 / 400.0);
            let db = smooth.curve_db(eq, hz);
            let pair = points.windows(2).find(|pair| hz <= pair[1].hz).unwrap();
            let (low, high) = (pair[0].db.min(pair[1].db), pair[0].db.max(pair[1].db));
            assert!(db >= low - 1e-4 && db <= high + 1e-4, "{hz:.0} Hz: {db}");
            if hz <= 200.0 {
                assert!(db >= previous - 1e-5);
            }
            previous = db;
        }
        // It differs from the straight line between the points.
        assert!((smooth.curve_db(eq, 141.0) - straight.curve_db(eq, 141.0)).abs() > 0.3);
        // A smooth curve is used by the effect too.
        let (bent, _) = through(48000, &smooth, tone(48000, 141.0, -12.0, 1.0));
        assert!((level_db(&bent) + 12.0 - smooth.curve_db(eq, 141.0)).abs() < 0.6, "{}", level_db(&bent));
    }

    #[test]
    fn the_gate_silences_what_is_under_the_curve_and_only_that() {
        let rate = 48000u32;
        let spec = flat_with(SpectralMode::Gate, -40.0, |gate| {
            gate.range_db = -40.0;
            gate.release_ms = 20.0;
        });
        let (loud, mut unit) = through(rate, &spec, tone(rate, 1500.0, -20.0, 1.0));
        assert!((level_db(&loud) + 20.0).abs() < 1.0, "the loud tone came out at {:.1}", level_db(&loud));
        let _ = unit.reduction_db();
        let (quiet, mut unit) = through(rate, &spec, tone(rate, 1500.0, -60.0, 1.0));
        assert!((level_db(&quiet) + 100.0).abs() < 3.0, "the quiet tone came out at {:.1}", level_db(&quiet));
        assert!(unit.reduction_db() > 30.0);

        // A loud low tone and a quiet high one together: the low one stays,
        // the high one goes, each frequency judged on its own.
        let mut both = tone(rate, 300.0, -20.0, 1.0);
        for (sample, other) in both.iter_mut().zip(tone(rate, 6000.0, -60.0, 1.0)) {
            *sample += other;
        }
        let (out, _) = through(rate, &spec, both);
        assert!((level_db(&out) + 20.0).abs() < 1.0);
        // What is left of the high tone: take the low one away by subtraction of levels.
        let high_only = drawn(vec![CurvePoint { hz: 2000.0, db: -60.0 }, CurvePoint { hz: 3000.0, db: 0.0 }]);
        let (rest, _) = through(rate, &high_only, out);
        assert!(level_db(&rest) < -75.0, "the quiet high tone is still at {:.1}", level_db(&rest));
    }

    /// A tone that stops: how much is left of it in the 100 ms after it stopped.
    fn after_a_stop(spec: &SpectralSpec, rate: u32) -> f32 {
        let mut audio = tone(rate, 1500.0, -20.0, 0.5);
        audio.extend(tone(rate, 1500.0, -46.0, 0.5));
        let (out, unit) = through(rate, spec, audio);
        let start = (rate as usize / 2 + unit.latency() + rate as usize / 20) * CHANNELS;
        let part = &out[start..start + rate as usize / 10 * CHANNELS];
        let mean = part.iter().map(|sample| (*sample as f64).powi(2)).sum::<f64>() / part.len() as f64;
        (10.0 * (mean * 2.0).max(1e-30).log10()) as f32
    }

    #[test]
    fn the_gate_holds_and_does_not_flutter_at_the_line() {
        let rate = 48000u32;
        // The tone drops from 20 dB above the line to 6 dB under it.
        let gate = |change: fn(&mut SpectralSection)| {
            flat_with(SpectralMode::Gate, -40.0, |gate| {
                gate.range_db = -60.0;
                gate.attack_ms = 0.0;
                gate.release_ms = 1.0;
                change(gate);
            })
        };
        let closed = after_a_stop(&gate(|_| {}), rate);
        assert!(closed < -90.0, "without a hold it closes at once: {closed:.1}");
        let held = after_a_stop(&gate(|gate| gate.hold_ms = 300.0), rate);
        assert!((held + 46.0).abs() < 1.5, "a hold of 300 ms keeps it open: {held:.1}");
        // With 10 dB of hysteresis, 6 dB under the line is not yet closed.
        let between = after_a_stop(&gate(|gate| gate.hysteresis_db = 10.0), rate);
        assert!((between + 46.0).abs() < 1.5, "inside the hysteresis it stays open: {between:.1}");
        // A tone that never reached the line does not open it, hysteresis or not.
        let (quiet, _) = through(rate, &gate(|gate| gate.hysteresis_db = 10.0), tone(rate, 1500.0, -46.0, 1.0));
        assert!(level_db(&quiet) < -90.0);
    }

    #[test]
    fn the_compressor_presses_down_what_rises_above_the_curve() {
        for rate in [48000u32, 192000] {
            let spec = flat_with(SpectralMode::Compressor, -30.0, |compressor| {
                compressor.ratio = 4.0;
                compressor.attack_ms = 1.0;
            });
            // 20 dB over at 4:1 leaves 5 dB over: 15 dB down, less whatever
            // the quieter skirts of the tone escape with.
            let (out, mut unit) = through(rate, &spec, tone(rate, 1500.0, -10.0, 1.0));
            let level = level_db(&out);
            assert!((-27.0..=-21.0).contains(&level), "{rate}: came out at {level:.1} dB");
            assert!(unit.reduction_db() > 0.0);
            let (out, _) = through(rate, &spec, tone(rate, 1500.0, -40.0, 1.0));
            assert!((level_db(&out) + 40.0).abs() < 0.5, "{rate}: a tone under the curve changed");
        }
    }

    #[test]
    fn the_order_decides_what_each_section_hears() {
        let rate = 48000u32;
        // A tone at -50 dB, an equaliser lifting it 20 dB and a gate at
        // -40 dB. Gate first: it hears -50, under its line, and closes.
        // Equaliser first: the gate hears -30 and stays open.
        let mut spec = flat_with(SpectralMode::Gate, -40.0, |gate| gate.range_db = -60.0);
        spec.eq = SpectralSection { on: true, points: vec![CurvePoint { hz: 1000.0, db: 20.0 }], ..SpectralSection::resting(SpectralMode::Eq) };
        spec.order = [SpectralMode::Gate, SpectralMode::Eq, SpectralMode::Compressor, SpectralMode::Subtract];
        let gate_first = level_db(&through(rate, &spec, tone(rate, 1500.0, -50.0, 1.0)).0);
        spec.order = [SpectralMode::Eq, SpectralMode::Gate, SpectralMode::Compressor, SpectralMode::Subtract];
        let eq_first = level_db(&through(rate, &spec, tone(rate, 1500.0, -50.0, 1.0)).0);
        // Closed, the gate takes the tone some 40 dB down, and the lift after
        // it brings that much back up: far below the open way round.
        assert!(gate_first < -65.0, "the gate before the lift let it through: {gate_first:.1}");
        assert!((eq_first + 30.0).abs() < 1.0, "the gate after the lift closed: {eq_first:.1}");
        // A section that is off does nothing wherever it stands.
        spec.gate.on = false;
        let off = level_db(&through(rate, &spec, tone(rate, 1500.0, -50.0, 1.0)).0);
        assert!((off + 30.0).abs() < 1.0, "{off:.1}");
    }

    /// White noise of `rms` on both channels alike, with a tone on top.
    fn noise_and_tone(rate: u32, seconds: f32, rms: f32, seed: u32, tone_db: Option<f32>) -> Vec<f32> {
        let mut noise = Noise(seed);
        let frames = (rate as f32 * seconds) as usize;
        let amplitude = tone_db.map_or(0.0, |db| 10f32.powf(db / 20.0));
        (0..frames)
            .flat_map(|n| {
                let value = noise.next() * rms * 12f32.sqrt() + amplitude * (std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin();
                [value, value]
            })
            .collect()
    }

    /// Learn a print from `audio` the way the window does: switch learning
    /// on, run, switch it off, collect.
    fn learn(unit: &mut SpectralUnit, spec: &SpectralSpec, mut audio: Vec<f32>) -> Vec<f32> {
        unit.apply(&Effect::Spectral(SpectralSpec { learn: true, ..spec.clone() }));
        for block in audio.chunks_mut(441 * CHANNELS) {
            unit.run(block);
        }
        assert!(!unit.has_finding(), "a print arrives only when listening stops");
        unit.apply(&Effect::Spectral(SpectralSpec { learn: false, ..spec.clone() }));
        assert!(unit.has_finding());
        unit.finding().unwrap()
    }

    #[test]
    fn noise_reduction_takes_the_print_away_and_leaves_the_tone() {
        for rate in [44100u32, 48000, 192000] {
            for size in SpectralSize::ALL {
                let spec = SpectralSpec { size, ..flat_with(SpectralMode::Subtract, 0.0, |subtract| subtract.range_db = -40.0) };
                let mut unit = SpectralUnit::new(rate);
                let print = learn(&mut unit, &spec, noise_and_tone(rate, 1.0, 0.01, 3, None));
                assert_eq!(print.len(), PRINT_POINTS);
                // The noise is white: its print is level, and the same as the
                // noise suppressor would measure (power per Hz).
                let expected = 10.0 * (0.01f32.powi(2) / (rate as f32 / 2.0)).log10();
                let middle = print[20..200].iter().sum::<f32>() / 180.0;
                assert!((middle - expected).abs() < 1.0, "{rate} {size:?}: print at {middle:.1}, expected {expected:.1}");

                let mut with_print = SpectralSpec { print, ..spec.clone() };
                with_print.subtract.amount = 2.0;
                let noise = noise_and_tone(rate, 1.5, 0.01, 77, None);
                let (out, _) = through(rate, &with_print, noise.clone());
                let change = level_db(&out) - level_db(&noise);
                assert!(change < -10.0, "{rate} {size:?}: the noise went down by only {change:.1} dB");
                // A tone well above the noise keeps its level.
                let (out, _) = through(rate, &with_print, noise_and_tone(rate, 1.5, 0.01, 78, Some(-12.0)));
                assert!((level_db(&out) + 12.0).abs() < 0.7, "{rate} {size:?}: the tone came out at {:.1}", level_db(&out));
                // The line sets the amount frequency by frequency: none at all
                // means nothing is taken away.
                let mut none = with_print.clone();
                none.subtract.points = vec![CurvePoint { hz: 1000.0, db: -24.0 }];
                none.subtract.amount = 0.0;
                let (out, _) = through(rate, &none, noise.clone());
                assert!((level_db(&out) - level_db(&noise)).abs() < 0.5);
            }
        }
        // No print: only the level applies.
        let (out, _) = through(48000, &flat(SpectralMode::Subtract, 0.0), tone(48000, 440.0, -12.0, 0.5));
        assert!((level_db(&out) + 12.0).abs() < 0.1);
    }

    #[test]
    fn a_print_can_be_taken_before_noise_reduction_is_on() {
        let rate = 48000u32;
        let spec = SpectralSpec::default();
        let mut unit = SpectralUnit::new(rate);
        let print = learn(&mut unit, &spec, noise_and_tone(rate, 1.0, 0.01, 5, None));
        let expected = 10.0 * (0.01f32.powi(2) / (rate as f32 / 2.0)).log10();
        let middle = print[20..200].iter().sum::<f32>() / 180.0;
        assert!((middle - expected).abs() < 1.0, "print at {middle:.1}, expected {expected:.1}");
    }

    #[test]
    fn settings_read_back_and_an_old_single_curve_becomes_its_section() {
        let mut spec = flat(SpectralMode::Subtract, 0.0);
        spec.learn = true;
        spec.print = vec![-90.5; PRINT_POINTS];
        spec.order = [SpectralMode::Eq, SpectralMode::Subtract, SpectralMode::Gate, SpectralMode::Compressor];
        let read: SpectralSpec = serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();
        assert!(read.has_print() && !read.learn);
        assert_eq!(read, SpectralSpec { learn: false, ..spec });
        assert!(!serde_json::to_string(&SpectralSpec::default()).unwrap().contains("\"print\""));
        // A curve saved before the sections, in one mode: that section alone,
        // with what was saved and the rest as it was then.
        let old: SpectralSpec =
            serde_json::from_str(r#"{"mode":"gate","points":[{"hz":100.0,"db":-50.0}],"range_db":-30.0,"gain_db":2.0,"size":"ms40"}"#).unwrap();
        assert!(old.gate.on && !old.eq.on && !old.compressor.on && !old.subtract.on);
        assert_eq!(old.view, SpectralMode::Gate);
        assert_eq!(old.gate.points, vec![CurvePoint { hz: 100.0, db: -50.0 }]);
        assert_eq!((old.gate.range_db, old.gate.hold_ms, old.gain_db, old.size), (-30.0, 0.0, 2.0, SpectralSize::Ms40));
        let old_eq: SpectralSpec = serde_json::from_str(r#"{"mode":"eq","points":[{"hz":100.0,"db":3.0}]}"#).unwrap();
        assert!(old_eq.eq.on && !old_eq.judges() && old_eq.eq.points[0].db == 3.0);
        // Nothing at all: a new effect.
        assert_eq!(serde_json::from_str::<SpectralSpec>("{}").unwrap(), SpectralSpec::default());
        // A broken print is no print.
        assert!(!SpectralSpec { print: vec![0.0; 5], ..SpectralSpec::default() }.sanitised().has_print());
    }

    #[test]
    fn the_spectrum_is_worked_out_only_while_watched() {
        let rate = 48000u32;
        let mut unit = SpectralUnit::new(rate);
        unit.apply(&Effect::Spectral(SpectralSpec::default()));
        let mut audio = tone(rate, 1000.0, -6.0, 0.3);
        unit.run(&mut audio);
        assert!(unit.analyser.is_none() && unit.spectrum().is_none());
        unit.watch(true);
        let mut audio = tone(rate, 1000.0, -6.0, 0.3);
        unit.run(&mut audio);
        let bands = *unit.spectrum().expect("a spectrum while watched");
        assert!(bands.iter().copied().fold(0.0, f32::max) > 0.4);
        unit.watch(false);
        let mut audio = tone(rate, 1000.0, -6.0, 0.3);
        unit.run(&mut audio);
        assert!(unit.spectrum().is_none());
    }

    #[test]
    fn nonsense_is_put_right() {
        let nan = f32::NAN;
        let wild_section = SectionOf {
            points: vec![CurvePoint { hz: 9000.0, db: 50.0 }, CurvePoint { hz: nan, db: nan }, CurvePoint { hz: 1.0, db: -900.0 }],
        };
        let wild = |section: &mut SpectralSection| {
            section.on = true;
            section.points.clone_from(&wild_section.points);
            section.ratio = nan;
            section.range_db = 30.0;
            section.attack_ms = -4.0;
            section.release_ms = nan;
            section.hold_ms = nan;
            section.hysteresis_db = -3.0;
            section.amount = nan;
        };
        let mut spec = SpectralSpec { gain_db: 900.0, smooth: true, order: [SpectralMode::Gate; 4], ..SpectralSpec::default() };
        for mode in SpectralMode::ALL {
            wild(spec.section_mut(mode));
        }
        let clean = spec.sanitised();
        assert_eq!(clean.order, SpectralMode::FIRST_ORDER);
        for mode in SpectralMode::ALL {
            let (low, high) = mode.range_db();
            let section = clean.section(mode);
            assert!(section.points.windows(2).all(|pair| pair[0].hz <= pair[1].hz));
            assert!(section.points.iter().all(|point| (CURVE_FROM_HZ..=CURVE_TO_HZ).contains(&point.hz) && (low..=high).contains(&point.db)));
        }
        let mut empty = SpectralSpec::default();
        empty.eq.points.clear();
        assert_eq!(empty.sanitised().eq.points.len(), 1);
        spec.print = vec![-90.0; PRINT_POINTS];
        let (out, _) = through(48000, &spec, tone(48000, 700.0, -6.0, 0.5));
        assert!(out.iter().all(|sample| sample.is_finite()));
        let mut too_many = SpectralSpec::default();
        too_many.eq.points = vec![CurvePoint { hz: 500.0, db: 0.0 }; 300];
        assert_eq!(too_many.sanitised().eq.points.len(), MAX_CURVE_POINTS);
    }

    struct SectionOf {
        points: Vec<CurvePoint>,
    }
}
