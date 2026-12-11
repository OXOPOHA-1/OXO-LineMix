//! Parametric equaliser.
//!
//! An equaliser is a preamp followed by up to [`MAX_BANDS`] bands. Most bands
//! are one second-order filter; a steep high-pass or low-pass is a cascade of
//! up to [`MAX_SECTIONS`] of them, kept together as one band so that it is
//! one point to drag and one line in the list. It can sit on a source, on a
//! cable between a source and a sink, or on a sink; all three use the same
//! code.
//!
//! The description ([`EqSpec`]) is plain data; it lives in an effect chain
//! (see the parent module) like every other effect.

use serde::{Deserialize, Serialize};

use super::analyser::{Analyser, SPECTRUM_BANDS};
use super::{Effect, Processor, Readings};
use crate::dsp::CHANNELS;

/// Most bands one equaliser can have.
pub const MAX_BANDS: usize = 32;
/// Most second-order sections one band is made of: a 48 dB per octave cut.
pub const MAX_SECTIONS: usize = 4;
/// The range the interface offers.
pub const MIN_FREQ: f32 = 10.0;
pub const MAX_FREQ: f32 = 20_000.0;
pub const MAX_GAIN_DB: f32 = 30.0;
pub const MIN_Q: f32 = 0.1;
pub const MAX_Q: f32 = 20.0;
/// The steepnesses a high-pass or low-pass can have, dB per octave.
pub const PASS_SLOPES: [u8; 4] = [12, 24, 36, 48];
/// The range of a shelf's steepness, dB per octave, when it is given that way.
pub const MIN_SHELF_SLOPE: f32 = 1.0;
pub const MAX_SHELF_SLOPE: f32 = 24.0;
/// The range the engine accepts: wider, so that settings brought in from
/// other programs keep their values (a shelf at 10 Hz, a 30 dB preamp).
pub const LIMIT_MIN_FREQ: f32 = 1.0;
pub const LIMIT_MAX_FREQ: f32 = 96_000.0;
pub const LIMIT_GAIN_DB: f32 = 40.0;
pub const LIMIT_MIN_Q: f32 = 0.01;
pub const LIMIT_MAX_Q: f32 = 100.0;

/// Shape of one band.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandKind {
    /// Boost or cut around a frequency.
    #[default]
    Peak,
    /// Boost or cut everything below a frequency.
    LowShelf,
    /// Boost or cut everything above a frequency.
    HighShelf,
    /// Remove everything below a frequency (rumble, pops).
    HighPass,
    /// Remove everything above a frequency (hiss).
    LowPass,
    /// Remove one narrow frequency (hum, whistle).
    Notch,
    /// Keep only what is around a frequency.
    BandPass,
    /// Change nothing but the phase around a frequency.
    AllPass,
}

impl BandKind {
    /// Whether the band's gain setting does anything.
    pub fn has_gain(self) -> bool {
        matches!(self, BandKind::Peak | BandKind::LowShelf | BandKind::HighShelf)
    }

    /// Whether the band is a high-pass or a low-pass, which can be made
    /// steeper than one section.
    pub fn is_pass(self) -> bool {
        matches!(self, BandKind::HighPass | BandKind::LowPass)
    }

    pub fn is_shelf(self) -> bool {
        matches!(self, BandKind::LowShelf | BandKind::HighShelf)
    }
}

/// How the sections of a steep high-pass or low-pass are tuned.
///
/// A Butterworth cut is as flat as possible up to its corner and is 3 dB
/// down there. A Linkwitz-Riley cut of order 2n is a Butterworth of order n
/// applied twice: 6 dB down at its corner, so that a low-pass and a
/// high-pass at the same frequency add up flat, which is what a crossover
/// wants. Every one of the four slopes has both: Linkwitz-Riley 12 is two
/// first-order filters in a row, 36 is a third-order Butterworth twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassCharacter {
    #[default]
    Butterworth,
    LinkwitzRiley,
}

/// Which part of a stereo signal a band works on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channels {
    #[default]
    Both,
    Left,
    Right,
    /// What both channels have in common, (L + R) / 2: a voice in the
    /// middle, the bass.
    Mid,
    /// What tells them apart, (L - R) / 2: the width, the room.
    Side,
}

/// The parts of a stereo signal a curve can be drawn for, as the `channel`
/// of [`EqSpec::curve_db`] and its kin: left, right, middle, sides.
pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;
pub const MID: usize = 2;
pub const SIDE: usize = 3;

impl Channels {
    /// Whether the band works on `channel` ([`LEFT`], [`RIGHT`], [`MID`] or
    /// [`SIDE`]). A band on both channels works on all four alike.
    pub fn includes(self, channel: usize) -> bool {
        match self {
            Channels::Both => true,
            Channels::Left => channel == LEFT,
            Channels::Right => channel == RIGHT,
            Channels::Mid => channel == MID,
            Channels::Side => channel == SIDE,
        }
    }

    /// Whether the band works on the middle or the sides.
    pub fn is_mid_side(self) -> bool {
        matches!(self, Channels::Mid | Channels::Side)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Band {
    #[serde(default)]
    pub kind: BandKind,
    /// Centre or corner frequency in Hz.
    pub freq: f32,
    /// Boost (positive) or cut (negative) in dB; ignored by pass and notch bands.
    #[serde(default)]
    pub gain_db: f32,
    /// Sharpness: higher is narrower.
    #[serde(default = "default_q")]
    pub q: f32,
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// Steepness of a high-pass or low-pass, dB per octave: one of
    /// [`PASS_SLOPES`]. At 12 a Butterworth cut is one section shaped by
    /// `q`, as it always was; anything steeper, or a Linkwitz-Riley cut, has
    /// its sections tuned by its character and `q` does not apply.
    #[serde(default = "default_slope", skip_serializing_if = "is_default_slope")]
    pub slope_db: u8,
    #[serde(default, skip_serializing_if = "is_default")]
    pub character: PassCharacter,
    /// Steepness of a shelf in dB per octave; 0 shapes the shelf by `q`
    /// instead. Given as a slope, the shelf keeps its steepness when its
    /// gain changes, which a fixed `q` does not.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shelf_slope_db: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub channels: Channels,
}

fn default_q() -> f32 {
    1.0
}

fn enabled() -> bool {
    true
}

fn default_slope() -> u8 {
    12
}

fn is_default_slope(slope: &u8) -> bool {
    *slope == 12
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

impl Default for Band {
    fn default() -> Self {
        Self {
            kind: BandKind::Peak,
            freq: 1000.0,
            gain_db: 0.0,
            q: default_q(),
            enabled: true,
            slope_db: default_slope(),
            character: PassCharacter::Butterworth,
            shelf_slope_db: 0.0,
            channels: Channels::Both,
        }
    }
}

impl Band {
    pub fn peak(freq: f32, gain_db: f32) -> Self {
        Self { freq, gain_db, ..Self::default() }
    }

    /// One plain second-order band of `kind`.
    pub fn new(kind: BandKind, freq: f32, gain_db: f32, q: f32) -> Self {
        Self { kind, freq, gain_db, q, ..Self::default() }
    }

    /// Whether the width (`q`) shapes this band; a steep or Linkwitz-Riley
    /// cut and a shelf given by its slope have no use for it.
    pub fn uses_q(&self) -> bool {
        if self.kind.is_pass() {
            self.slope_db <= 12 && self.character == PassCharacter::Butterworth
        } else if self.kind.is_shelf() {
            self.shelf_slope_db <= 0.0
        } else {
            true
        }
    }

    fn sanitised(mut self) -> Self {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        self.freq = finite(self.freq, 1000.0).clamp(LIMIT_MIN_FREQ, LIMIT_MAX_FREQ);
        self.gain_db = finite(self.gain_db, 0.0).clamp(-LIMIT_GAIN_DB, LIMIT_GAIN_DB);
        self.q = finite(self.q, 1.0).clamp(LIMIT_MIN_Q, LIMIT_MAX_Q);
        // The nearest slope there is.
        self.slope_db = (((self.slope_db as f32 / 12.0).round() as u8).clamp(1, 4)) * 12;
        let slope = finite(self.shelf_slope_db, 0.0);
        self.shelf_slope_db = if slope <= 0.0 { 0.0 } else { slope.clamp(0.1, 48.0) };
        self
    }

    /// The second-order sections this band is made of, in the order they
    /// run, and how many there are.
    fn sections(&self, sample_rate: f64) -> ([Coefficients; MAX_SECTIONS], usize) {
        let mut out = [UNITY; MAX_SECTIONS];
        let mut count = 0;
        let mut push = |q: f64| {
            let band = Band { q: q as f32, ..*self };
            out[count] = coefficients(&band, sample_rate);
            count += 1;
        };
        if self.kind.is_pass() && !self.uses_q() {
            let mut qs = [0.0; MAX_SECTIONS];
            let n = pass_section_qs(self.slope_db, self.character, &mut qs);
            qs[..n].iter().for_each(|q| push(*q));
        } else if self.kind.is_shelf() && self.shelf_slope_db > 0.0 {
            push(shelf_q(self.shelf_slope_db as f64, self.gain_db as f64));
        } else {
            push(self.q as f64);
        }
        (out, count)
    }
}

/// Q of each second-order section of a high-pass or low-pass of `slope_db`
/// (12, 24, 36 or 48 dB per octave) and `character`, written into `qs`;
/// returns how many there are.
fn pass_section_qs(slope_db: u8, character: PassCharacter, qs: &mut [f64; MAX_SECTIONS]) -> usize {
    let order = (slope_db as usize / 6).clamp(2, 2 * MAX_SECTIONS);
    // The poles of a Butterworth filter of order n lie evenly on the left
    // half of the unit circle, at angles π (2k + n - 1) / 2n; each pair is
    // one section with Q = -1 / (2 cos angle). An odd order has one pole
    // left over on the real axis.
    let butterworth = |n: usize, k: usize| -1.0 / (2.0 * (std::f64::consts::PI * (2 * k + n - 1) as f64 / (2 * n) as f64).cos());
    match character {
        PassCharacter::Butterworth => {
            for k in 1..=order / 2 {
                qs[k - 1] = butterworth(order, k);
            }
            order / 2
        }
        PassCharacter::LinkwitzRiley => {
            // A Butterworth of half the order, twice. Its first-order part,
            // when it has one, twice is exactly one section of Q 1/2.
            let half = order / 2;
            let mut count = 0;
            if half % 2 == 1 {
                qs[count] = 0.5;
                count += 1;
            }
            for k in 1..=half / 2 {
                qs[count] = butterworth(half, k);
                qs[count + 1] = butterworth(half, k);
                count += 2;
            }
            count
        }
    }
}

/// Q of a shelf of `slope_db` dB per octave and a gain of `gain_db`. A slope
/// of 12 dB per octave is the steepest a shelf rises without overshooting.
fn shelf_q(slope_db: f64, gain_db: f64) -> f64 {
    let s = slope_db / 12.0;
    let a = 10f64.powf(gain_db / 40.0);
    (1.0 / ((a + 1.0 / a) * (1.0 / s - 1.0) + 2.0).max(1e-9).sqrt()).clamp(LIMIT_MIN_Q as f64, LIMIT_MAX_Q as f64)
}

/// The width (`q`) of a shelf of `slope_db` dB per octave and `gain_db`:
/// the same shelf given the other way.
pub fn shelf_width(slope_db: f32, gain_db: f32) -> f32 {
    shelf_q(slope_db as f64, gain_db as f64) as f32
}

/// The slope, dB per octave, of a shelf of width `q` and `gain_db`, held
/// to the range a slope can be set in. The inverse of [`shelf_width`].
pub fn shelf_slope(q: f32, gain_db: f32) -> f32 {
    let a = 10f64.powf(gain_db as f64 / 40.0);
    let q = (q as f64).max(LIMIT_MIN_Q as f64);
    let s = 1.0 / ((1.0 / (q * q) - 2.0) / (a + 1.0 / a) + 1.0);
    let slope = 12.0 * s;
    if slope.is_finite() && slope > 0.0 { (slope as f32).clamp(MIN_SHELF_SLOPE, MAX_SHELF_SLOPE) } else { MAX_SHELF_SLOPE }
}

/// A complete equaliser setting.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EqSpec {
    #[serde(default)]
    pub enabled: bool,
    /// Gain applied before the bands, in dB. Lower it when boosting bands,
    /// to leave headroom.
    #[serde(default)]
    pub preamp_db: f32,
    #[serde(default)]
    pub bands: Vec<Band>,
    /// Lower the preamp by as much as the bands boost at most, so that the
    /// equaliser as a whole never raises any frequency above where it went
    /// in. Worked out from the curve, so it holds before the first sound.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prevent_clipping: bool,
}

/// A point on the unit circle, worked out once and shared by every section
/// whose response is wanted there.
#[derive(Clone, Copy)]
struct Place {
    cos1: f64,
    sin1: f64,
    cos2: f64,
    sin2: f64,
}

impl Place {
    fn at(freq: f64, sample_rate: f64) -> Self {
        let w = std::f64::consts::TAU * freq.min(sample_rate * 0.5) / sample_rate;
        let (sin1, cos1) = w.sin_cos();
        let (sin2, cos2) = (2.0 * w).sin_cos();
        Self { cos1, sin1, cos2, sin2 }
    }

    /// The section's response here: (squared magnitude, phase in radians).
    fn response(&self, c: &Coefficients) -> (f64, f64) {
        let (num_re, num_im) = (c[0] + c[1] * self.cos1 + c[2] * self.cos2, -(c[1] * self.sin1 + c[2] * self.sin2));
        let (den_re, den_im) = (1.0 + c[3] * self.cos1 + c[4] * self.cos2, -(c[3] * self.sin1 + c[4] * self.sin2));
        let magnitude = (num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im).max(1e-300);
        (magnitude, num_im.atan2(num_re) - den_im.atan2(den_re))
    }
}

/// The bands of an equaliser as second-order sections at one sample rate:
/// what both the audio and the drawn curve are worked out from. Fixed in
/// size, so that the audio thread can make one without allocating.
#[derive(Clone, Copy)]
struct Curve {
    sample_rate: f64,
    count: usize,
    freqs: [f64; MAX_BANDS],
    channels: [Channels; MAX_BANDS],
    sizes: [usize; MAX_BANDS],
    sections: [[Coefficients; MAX_SECTIONS]; MAX_BANDS],
}

impl Curve {
    /// The switched-on bands among `bands`, checked, up to [`MAX_BANDS`].
    fn new<'a>(bands: impl Iterator<Item = &'a Band>, sample_rate: f64) -> Self {
        let mut curve = Self {
            sample_rate,
            count: 0,
            freqs: [0.0; MAX_BANDS],
            channels: [Channels::Both; MAX_BANDS],
            sizes: [0; MAX_BANDS],
            sections: [[UNITY; MAX_SECTIONS]; MAX_BANDS],
        };
        for band in bands.filter(|band| band.enabled).take(MAX_BANDS) {
            let band = band.sanitised();
            let index = curve.count;
            (curve.sections[index], curve.sizes[index]) = band.sections(sample_rate);
            curve.freqs[index] = band.freq as f64;
            curve.channels[index] = band.channels;
            curve.count += 1;
        }
        curve
    }

    /// The parts whose curves differ: left alone when every band works on
    /// both channels; right too with a one-sided band; middle and sides
    /// with a band on either.
    fn parts(&self) -> impl Iterator<Item = usize> {
        let bands = &self.channels[..self.count];
        let one_sided = bands.iter().any(|channels| matches!(channels, Channels::Left | Channels::Right));
        let mid_side = bands.iter().any(|channels| channels.is_mid_side());
        [Some(LEFT), one_sided.then_some(RIGHT), mid_side.then_some(MID), mid_side.then_some(SIDE)].into_iter().flatten()
    }

    /// The sections that work on `channel` (0 left, 1 right).
    fn on(&self, channel: usize) -> impl Iterator<Item = &Coefficients> {
        (0..self.count).filter(move |&band| self.channels[band].includes(channel)).flat_map(move |band| &self.sections[band][..self.sizes[band]])
    }

    /// Gain of the bands alone at `freq` on `channel`, in dB.
    fn level_db(&self, freq: f64, channel: usize) -> f64 {
        let place = Place::at(freq, self.sample_rate);
        // Multiplied as plain ratios, a logarithm now and then: far cheaper
        // than one per section, and safe from running out of range.
        let mut db = 0.0;
        let mut product = 1.0f64;
        for (index, c) in self.on(channel).enumerate() {
            product *= place.response(c).0;
            if index % 8 == 7 {
                db += 10.0 * product.max(1e-300).log10();
                product = 1.0;
            }
        }
        db + 10.0 * product.max(1e-300).log10()
    }

    /// Phase shift of the bands at `freq` on `channel`, in radians, not wrapped.
    fn phase(&self, freq: f64, channel: usize) -> f64 {
        let place = Place::at(freq, self.sample_rate);
        self.on(channel).map(|c| place.response(c).1).sum()
    }

    /// The most the bands boost at any frequency up to half the sample
    /// rate, on either side, in dB; negative when they only cut.
    fn max_boost_db(&self) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        const POINTS: usize = 320;
        let (low, high) = (2.0f64, self.sample_rate * 0.4999);
        let span = (high / low).ln();
        let freq_at = |t: f64| low * (span * t).exp();
        let mut best = f64::MIN;
        for channel in self.parts() {
            let level = |t: f64| self.level_db(freq_at(t.clamp(0.0, 1.0)), channel);
            // A coarse look over the whole range, and at every band's own
            // frequency, where peaks sit...
            let (mut at, mut top) = (0.0, f64::MIN);
            let grid = (0..=POINTS).map(|i| i as f64 / POINTS as f64);
            let own = (0..self.count).filter(|&band| self.channels[band].includes(channel)).map(|band| (self.freqs[band].clamp(low, high) / low).ln() / span);
            for t in grid.chain(own) {
                let value = level(t);
                if value > top {
                    (at, top) = (t, value);
                }
            }
            // ...then closer in: the highest point between the neighbours of
            // the best one found, by golden section.
            let step = 1.0 / POINTS as f64;
            let (mut a, mut b) = ((at - step).max(0.0), (at + step).min(1.0));
            let golden = 0.618_033_988_749_895;
            let (mut c, mut d) = (b - golden * (b - a), a + golden * (b - a));
            let (mut fc, mut fd) = (level(c), level(d));
            for _ in 0..40 {
                if fc > fd {
                    b = d;
                    (d, fd) = (c, fc);
                    c = b - golden * (b - a);
                    fc = level(c);
                } else {
                    a = c;
                    (c, fc) = (d, fd);
                    d = a + golden * (b - a);
                    fd = level(d);
                }
            }
            best = best.max(top).max(fc).max(fd);
        }
        best
    }
}

/// The preamp in use, given the one set and the most the bands boost.
fn effective_preamp(preamp_db: f32, prevent_clipping: bool, curve: &Curve) -> f32 {
    let preamp = if preamp_db.is_finite() { preamp_db.clamp(-LIMIT_GAIN_DB, LIMIT_GAIN_DB) } else { 0.0 };
    if prevent_clipping { preamp.min(-curve.max_boost_db() as f32).max(-2.0 * LIMIT_GAIN_DB) } else { preamp }
}

impl EqSpec {
    /// A new equaliser as it is added: on, with five bands at 0 dB to take
    /// hold of at once (lows, low mids, mids, presence, air), so that it
    /// changes nothing until a band is moved and never starts out empty.
    pub fn starter() -> Self {
        Self {
            enabled: true,
            bands: vec![
                Band::new(BandKind::LowShelf, 100.0, 0.0, 0.71),
                Band::new(BandKind::Peak, 300.0, 0.0, 1.0),
                Band::new(BandKind::Peak, 1000.0, 0.0, 1.0),
                Band::new(BandKind::Peak, 3500.0, 0.0, 1.0),
                Band::new(BandKind::HighShelf, 10000.0, 0.0, 0.71),
            ],
            ..Self::default()
        }
    }

    /// Whether this setting changes the sound at all.
    pub fn is_active(&self) -> bool {
        self.enabled && (self.preamp_db != 0.0 || self.bands.iter().any(|band| band.enabled))
    }

    /// Whether any band works on one side only.
    pub fn is_one_sided(&self) -> bool {
        self.bands.iter().any(|band| band.enabled && matches!(band.channels, Channels::Left | Channels::Right))
    }

    /// Whether any band works on the middle or the sides.
    pub fn uses_mid_side(&self) -> bool {
        self.bands.iter().any(|band| band.enabled && band.channels.is_mid_side())
    }

    fn curve(&self, sample_rate: f32) -> Curve {
        Curve::new(self.bands.iter(), sample_rate as f64)
    }

    /// Gain of the whole equaliser at `freq` on `channel` ([`LEFT`],
    /// [`RIGHT`], [`MID`] or [`SIDE`]), in dB, as it would be at `sample_rate`, the preamp included. For
    /// drawing the response curve; to draw many points, see [`EqSpec::curve_db`].
    pub fn channel_response_db(&self, freq: f32, sample_rate: f32, channel: usize) -> f32 {
        let curve = self.curve(sample_rate);
        (curve.level_db(freq as f64, channel) + effective_preamp(self.preamp_db, self.prevent_clipping, &curve) as f64) as f32
    }

    /// Gain of the whole equaliser at `freq` on the left channel, which is
    /// both channels unless a band works on one side only.
    pub fn response_db(&self, freq: f32, sample_rate: f32) -> f32 {
        self.channel_response_db(freq, sample_rate, 0)
    }

    /// The gain at each of `freqs` on `channel`, in dB, preamp included:
    /// the bands are worked out once for all of them.
    pub fn curve_db(&self, freqs: &[f32], sample_rate: f32, channel: usize) -> Vec<f32> {
        let curve = self.curve(sample_rate);
        let preamp = effective_preamp(self.preamp_db, self.prevent_clipping, &curve) as f64;
        freqs.iter().map(|freq| (curve.level_db(*freq as f64, channel) + preamp) as f32).collect()
    }

    /// Phase shift of the whole equaliser at each of `freqs` on `channel`,
    /// in degrees from -180 to 180.
    pub fn phase_deg(&self, freqs: &[f32], sample_rate: f32, channel: usize) -> Vec<f32> {
        let curve = self.curve(sample_rate);
        freqs
            .iter()
            .map(|freq| {
                let degrees = curve.phase(*freq as f64, channel).to_degrees();
                (degrees - 360.0 * ((degrees + 180.0) / 360.0).floor()) as f32
            })
            .collect()
    }

    /// The most the bands boost at any frequency up to half `sample_rate`,
    /// on either side, in dB; negative when they only cut.
    pub fn max_boost_db(&self, sample_rate: f32) -> f32 {
        self.curve(sample_rate).max_boost_db() as f32
    }

    /// The preamp in use: as set, or with "prevent clipping" lowered by as
    /// much as the bands boost at most.
    pub fn effective_preamp_db(&self, sample_rate: f32) -> f32 {
        effective_preamp(self.preamp_db, self.prevent_clipping, &self.curve(sample_rate))
    }
}

/// Normalised biquad coefficients `[b0, b1, b2, a1, a2]`.
pub(crate) type Coefficients = [f64; 5];

const UNITY: Coefficients = [1.0, 0.0, 0.0, 0.0, 0.0];

/// One second-order section shaped by the band's kind, frequency, gain and
/// `q`, after Robert Bristow-Johnson's "Audio EQ Cookbook". Slopes are not
/// looked at here; see [`Band::sections`].
pub(crate) fn coefficients(band: &Band, sample_rate: f64) -> Coefficients {
    // Keep the corner safely below Nyquist whatever the stream's rate is.
    let freq = (band.freq as f64).min(sample_rate * 0.49);
    let w0 = std::f64::consts::TAU * freq / sample_rate;
    let (sin, cos) = w0.sin_cos();
    let alpha = sin / (2.0 * band.q as f64);
    let a = 10f64.powf(band.gain_db as f64 / 40.0);
    let shelf = 2.0 * a.sqrt() * alpha;

    let (b0, b1, b2, a0, a1, a2) = match band.kind {
        BandKind::Peak => (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a),
        BandKind::LowShelf => (
            a * ((a + 1.0) - (a - 1.0) * cos + shelf),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
            a * ((a + 1.0) - (a - 1.0) * cos - shelf),
            (a + 1.0) + (a - 1.0) * cos + shelf,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos),
            (a + 1.0) + (a - 1.0) * cos - shelf,
        ),
        BandKind::HighShelf => (
            a * ((a + 1.0) + (a - 1.0) * cos + shelf),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - shelf),
            (a + 1.0) - (a - 1.0) * cos + shelf,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - shelf,
        ),
        BandKind::HighPass => {
            ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
        }
        BandKind::LowPass => ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        BandKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        BandKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        BandKind::AllPass => (1.0 - alpha, -2.0 * cos, 1.0 + alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
    };
    [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0]
}

/// A fixed-size copy of an [`EqSpec`], cheap to hand to a realtime thread.
#[derive(Clone, Copy, PartialEq)]
struct Params {
    active: bool,
    preamp_db: f32,
    prevent_clipping: bool,
    count: usize,
    bands: [Band; MAX_BANDS],
    /// Where each switched-on band sits in the whole list, switched-off
    /// ones counted: its filter memory goes with it there.
    places: [usize; MAX_BANDS],
}

impl Params {
    fn from_spec(spec: &EqSpec) -> Self {
        let mut bands = [Band::default(); MAX_BANDS];
        let mut places = [0usize; MAX_BANDS];
        let mut count = 0;
        for (place, band) in spec.bands.iter().enumerate().filter(|(_, band)| band.enabled).take(MAX_BANDS) {
            bands[count] = band.sanitised();
            // Past the room for memories (more than twice the bands, most
            // switched off), a band keeps its memory by its count instead.
            places[count] = if place < MEMORY_PLACES { place } else { count };
            count += 1;
        }
        let preamp_db = if spec.preamp_db.is_finite() { spec.preamp_db.clamp(-LIMIT_GAIN_DB, LIMIT_GAIN_DB) } else { 0.0 };
        Self { active: spec.is_active(), preamp_db, prevent_clipping: spec.prevent_clipping, count, bands, places }
    }
}

/// The state of one section on both channels: two values per channel.
type Memory = [f64; 2 * CHANNELS];

/// Places in the list of bands that keep a filter memory of their own.
const MEMORY_PLACES: usize = 2 * MAX_BANDS;

/// Scale interleaved stereo by a gain going evenly from `from` to `to`
/// over it (reaching `to` on the last frame).
fn glide(stereo: &mut [f32], from: f32, to: f32) {
    let frames = stereo.len() / CHANNELS;
    if frames == 0 {
        return;
    }
    let step = (to - from) / frames as f32;
    for (n, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
        let gain = from + step * (n + 1) as f32;
        for sample in frame {
            *sample *= gain;
        }
    }
}

/// How long the coefficients take to reach a new setting, s: stepped at
/// once, a filter rings (a sharp turn of a narrow band clicked).
const GLIDE_SECONDS: f32 = 0.01;
/// How many frames go through with the same coefficients while they glide.
const GLIDE_STRETCH: usize = 4;

/// The coefficients `along` the way (0 to 1) from `from` to `to`. Any point
/// on the way is a stable filter when both ends are: the region of stable
/// second-order sections is convex.
fn between(from: &Coefficients, to: &Coefficients, along: f64) -> Coefficients {
    std::array::from_fn(|k| from[k] + (to[k] - from[k]) * along)
}

/// Run the bands of `curve`, with the coefficients `sections`, over
/// interleaved stereo, each with its memory at its place.
fn filter(stereo: &mut [f32], curve: &Curve, sections: &[[Coefficients; MAX_SECTIONS]; MAX_BANDS], places: &[usize; MAX_BANDS], memory: &mut [[Memory; MAX_SECTIONS]; MEMORY_PLACES]) {
    for band in 0..curve.count {
        let channels = curve.channels[band];
        for section in 0..curve.sizes[band] {
            let c = &sections[band][section];
            let memory = &mut memory[places[band]][section];
            // Transposed direct form II: well behaved when coefficients
            // change. A one-sided band runs on its side alone, so it
            // costs half of one that works on both.
            match channels {
                Channels::Both => {
                    let (mut l1, mut l2, mut r1, mut r2) = (memory[0], memory[1], memory[2], memory[3]);
                    for frame in stereo.chunks_exact_mut(CHANNELS) {
                        let x = frame[0] as f64;
                        let y = c[0] * x + l1;
                        l1 = c[1] * x - c[3] * y + l2;
                        l2 = c[2] * x - c[4] * y;
                        frame[0] = y as f32;

                        let x = frame[1] as f64;
                        let y = c[0] * x + r1;
                        r1 = c[1] * x - c[3] * y + r2;
                        r2 = c[2] * x - c[4] * y;
                        frame[1] = y as f32;
                    }
                    *memory = [l1, l2, r1, r2];
                }
                Channels::Mid | Channels::Side => {
                    // Into middle and sides, the one part through the
                    // filter, and back. The sums are exact in double
                    // precision, so the part left alone comes back as it
                    // was: a mono signal through a band on the sides is
                    // the same, bit for bit.
                    let on_side = channels == Channels::Side;
                    let (mut z1, mut z2) = (memory[0], memory[1]);
                    for frame in stereo.chunks_exact_mut(CHANNELS) {
                        let (left, right) = (frame[0] as f64, frame[1] as f64);
                        let (mid, side) = ((left + right) * 0.5, (left - right) * 0.5);
                        let x = if on_side { side } else { mid };
                        let y = c[0] * x + z1;
                        z1 = c[1] * x - c[3] * y + z2;
                        z2 = c[2] * x - c[4] * y;
                        let (mid, side) = if on_side { (mid, y) } else { (y, side) };
                        frame[0] = (mid + side) as f32;
                        frame[1] = (mid - side) as f32;
                    }
                    memory[0] = z1;
                    memory[1] = z2;
                }
                Channels::Left | Channels::Right => {
                    let side = if channels == Channels::Left { 0 } else { 1 };
                    let (mut z1, mut z2) = (memory[2 * side], memory[2 * side + 1]);
                    for frame in stereo.chunks_exact_mut(CHANNELS) {
                        let x = frame[side] as f64;
                        let y = c[0] * x + z1;
                        z1 = c[1] * x - c[3] * y + z2;
                        z2 = c[2] * x - c[4] * y;
                        frame[side] = y as f32;
                    }
                    memory[2 * side] = z1;
                    memory[2 * side + 1] = z2;
                }
            }
            // Flush denormals so a decaying tail cannot slow the CPU down.
            for value in memory.iter_mut() {
                if value.abs() < 1e-30 {
                    *value = 0.0;
                }
            }
        }
    }
}

/// One equaliser running on one stream.
pub(crate) struct EqUnit {
    params: Params,
    preamp: f32,
    /// The preamp as last applied: a new one is glided to over a block
    /// (none before any sound has gone through: then it is simply taken).
    preamp_now: f32,
    sounding: bool,
    curve: Curve,
    /// Each band's filter memory, by its place in the list (see
    /// [`Params::places`]), and how many sections the band there had.
    memory: [[Memory; MAX_SECTIONS]; MEMORY_PLACES],
    held: [usize; MEMORY_PLACES],
    /// The coefficients each place glides from, and how many frames of the
    /// glide are left, of how many.
    from: [[Coefficients; MAX_SECTIONS]; MEMORY_PLACES],
    glide_left: u32,
    glide_len: u32,
    /// Loudest sample put out since the window last asked.
    peak_out: f32,
    /// The spectrum of what comes out, for the window; built the first
    /// time the window is opened.
    analyser: Option<Box<Analyser>>,
    watched: bool,
}

impl EqUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            params: Params::from_spec(&EqSpec::default()),
            preamp: 1.0,
            preamp_now: 1.0,
            sounding: false,
            curve: Curve::new([].iter(), sample_rate as f64),
            memory: [[[0.0; 2 * CHANNELS]; MAX_SECTIONS]; MEMORY_PLACES],
            held: [0; MEMORY_PLACES],
            from: [[UNITY; MAX_SECTIONS]; MEMORY_PLACES],
            glide_left: 0,
            glide_len: ((GLIDE_SECONDS * sample_rate as f32) as u32).max(1),
            peak_out: 0.0,
            analyser: None,
            watched: false,
        }
    }

    /// Take a new setting. Never allocates.
    pub(crate) fn configure(&mut self, spec: &EqSpec) {
        let params = Params::from_spec(spec);
        if params == self.params {
            return;
        }
        let curve = Curve::new(params.bands[..params.count].iter(), self.curve.sample_rate);
        self.preamp = 10f32.powf(effective_preamp(params.preamp_db, params.prevent_clipping, &curve) / 20.0);
        // What each place plays now, partway through a glide or not.
        let along = 1.0 - f64::from(self.glide_left) / f64::from(self.glide_len);
        let mut now = [[UNITY; MAX_SECTIONS]; MEMORY_PLACES];
        for index in 0..self.curve.count {
            let place = self.params.places[index];
            let size = self.curve.sizes[index];
            for ((now, from), to) in now[place].iter_mut().zip(&self.from[place]).zip(&self.curve.sections[index]).take(size) {
                *now = between(from, to, along);
            }
        }
        // A band keeps its memory where it sits in the list: one that only
        // moved, or whose neighbour was switched off, goes on as it was, so
        // nothing clicks. (By its count among the switched-on bands, every
        // band after one switched off took its neighbour's memory.) Its
        // coefficients glide from where they are; a section it did not have
        // (a band switched on, or made steeper) starts from silence as a
        // filter that changes nothing, and glides from there.
        let mut held = [0usize; MEMORY_PLACES];
        for index in 0..curve.count {
            let place = params.places[index];
            let kept = self.held[place];
            for (section, (from, memory)) in self.from[place].iter_mut().zip(&mut self.memory[place]).enumerate().take(curve.sizes[index]) {
                if section < kept {
                    *from = now[place][section];
                } else {
                    *from = UNITY;
                    *memory = [0.0; 2 * CHANNELS];
                }
            }
            held[place] = curve.sizes[index];
        }
        self.held = held;
        // Before any sound, a setting is simply taken.
        self.glide_left = if self.sounding { self.glide_len } else { 0 };
        self.curve = curve;
        self.params = params;
    }

    pub(crate) fn reset(&mut self) {
        self.memory = [[[0.0; 2 * CHANNELS]; MAX_SECTIONS]; MEMORY_PLACES];
        self.sounding = false;
        self.glide_left = 0;
    }

    /// Equalise interleaved stereo samples in place.
    pub(crate) fn process(&mut self, stereo: &mut [f32]) {
        if !self.params.active {
            // Switched off, it passes the sound as it is: back to unity
            // from where the preamp was, over the block.
            if self.sounding && self.preamp_now != 1.0 {
                glide(stereo, self.preamp_now, 1.0);
            }
            self.preamp_now = 1.0;
            self.sounding = true;
            self.note_peak(stereo);
            return;
        }
        // A new preamp is reached over the block, not stepped to: a step in
        // the level is a click.
        let frames = stereo.len() / CHANNELS;
        if !self.sounding {
            self.preamp_now = self.preamp;
            self.sounding = true;
        }
        if self.preamp_now != self.preamp && frames > 0 {
            glide(stereo, self.preamp_now, self.preamp);
            self.preamp_now = self.preamp;
        } else if self.preamp != 1.0 {
            for sample in stereo.iter_mut() {
                *sample *= self.preamp;
            }
        }
        if self.glide_left == 0 {
            filter(stereo, &self.curve, &self.curve.sections, &self.params.places, &mut self.memory);
        } else {
            // Gliding to new coefficients: a short stretch at a time, each
            // with coefficients a step further along.
            let mut rest = &mut *stereo;
            while !rest.is_empty() {
                let frames = (rest.len() / CHANNELS).min(GLIDE_STRETCH);
                let (part, next) = rest.split_at_mut(frames * CHANNELS);
                self.glide_left = self.glide_left.saturating_sub(frames as u32);
                let along = 1.0 - f64::from(self.glide_left) / f64::from(self.glide_len.max(1));
                let mut sections = self.curve.sections;
                for ((band, place), size) in sections.iter_mut().zip(&self.params.places).zip(&self.curve.sizes).take(self.curve.count) {
                    for (now, from) in band.iter_mut().zip(&self.from[*place]).take(*size) {
                        *now = between(from, now, along);
                    }
                }
                filter(part, &self.curve, &sections, &self.params.places, &mut self.memory);
                if self.glide_left == 0 {
                    filter(next, &self.curve, &self.curve.sections, &self.params.places, &mut self.memory);
                    break;
                }
                rest = next;
            }
        }
        self.note_peak(stereo);
    }

    fn note_peak(&mut self, stereo: &[f32]) {
        self.peak_out = stereo.iter().fold(self.peak_out, |peak, sample| peak.max(sample.abs()));
    }
}

impl Processor for EqUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Eq(spec) = effect {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        self.process(stereo);
        if self.watched
            && let Some(analyser) = &mut self.analyser
        {
            analyser.push(stereo);
        }
    }

    fn clear(&mut self) {
        self.reset();
        self.peak_out = 0.0;
        if let Some(analyser) = &mut self.analyser {
            analyser.clear();
        }
    }

    fn readings(&mut self) -> Option<Readings> {
        Some(Readings { output: std::mem::take(&mut self.peak_out), ..Readings::default() })
    }

    fn watch(&mut self, on: bool) {
        self.watched = on;
        if on && self.analyser.is_none() {
            let rate = self.curve.sample_rate.round() as u32;
            self.analyser = Some(Box::new(Analyser::new(rate)));
        }
    }

    fn spectrum(&mut self) -> Option<&[f32; SPECTRUM_BANDS]> {
        self.analyser.as_mut()?.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_block(rate: f32, hz: f32, start: usize, frames: usize) -> Vec<f32> {
        (start..start + frames)
            .flat_map(|n| {
                let v = 0.3 * (std::f32::consts::TAU * hz * n as f32 / rate).sin();
                [v, v]
            })
            .collect()
    }

    #[test]
    fn switching_off_a_band_leaves_the_others_their_memory() {
        // Memory went by a band's count among the switched-on ones: switch
        // one off and every band after it took its neighbour's memory, a
        // click. Each band keeps its own now.
        let rate = 48_000;
        let mut spec = EqSpec {
            enabled: true,
            bands: vec![Band::peak(200.0, 6.0), Band::peak(1000.0, -6.0), Band::new(BandKind::HighShelf, 4000.0, 4.0, 0.7)],
            ..EqSpec::default()
        };
        let mut unit = EqUnit::new(rate);
        unit.configure(&spec);
        for block in 0..20 {
            let mut audio = sine_block(rate as f32, 3000.0, block * 480, 480);
            unit.process(&mut audio);
        }
        let shelf_before = unit.memory[2];
        spec.bands[1].enabled = false;
        unit.configure(&spec);
        assert_eq!(unit.memory[2], shelf_before, "the shelf lost its memory");
    }

    #[test]
    fn a_new_preamp_is_glided_to() {
        let rate = 48_000;
        let mut spec = EqSpec { enabled: true, preamp_db: -12.0, bands: vec![Band::peak(1000.0, 0.5)], ..EqSpec::default() };
        let mut unit = EqUnit::new(rate);
        unit.configure(&spec);
        let mut audio = vec![0.25f32; 960];
        unit.process(&mut audio);
        spec.preamp_db = 12.0;
        unit.configure(&spec);
        // A steady level: no step from one sample to the next bigger than
        // the glide's share of the change.
        let mut audio = vec![0.25f32; 960];
        unit.process(&mut audio);
        let steepest = audio.chunks_exact(CHANNELS).map(|f| f[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(steepest < 0.01, "the level stepped by {steepest}");
        let last = audio[audio.len() - 1];
        assert!((last / 0.25 - 10f32.powf(12.0 / 20.0)).abs() < 0.1, "did not get there: {last}");
    }

    /// Level in dB that a sine of `freq` comes out at on each channel,
    /// measured by running it.
    fn measure_sides(spec: &EqSpec, freq: f64, rate: u32) -> [f64; 2] {
        let mut state = EqUnit::new(rate);
        state.configure(spec);
        let mut phase = 0.0f64;
        // RMS rather than peak: at some frequencies the samples never land
        // on the crest of the wave, and a peak reading would come up short.
        // Long enough for a steep cut at 20 Hz to settle.
        let block = 1024;
        let blocks = (rate as usize * 2 / block).max(40);
        let (mut energy, mut count) = ([0.0f64; 2], 0u64);
        for index in 0..blocks {
            let mut audio = vec![0.0f32; block * CHANNELS];
            for frame in audio.chunks_exact_mut(CHANNELS) {
                phase += std::f64::consts::TAU * freq / rate as f64;
                frame[0] = phase.sin() as f32 * 0.25;
                frame[1] = frame[0];
            }
            state.process(&mut audio);
            if index >= blocks / 2 {
                for frame in audio.chunks_exact(CHANNELS) {
                    energy[0] += (frame[0] as f64).powi(2);
                    energy[1] += (frame[1] as f64).powi(2);
                }
                count += block as u64;
            }
        }
        energy.map(|energy| 20.0 * ((energy / count as f64).sqrt() / (0.25 / std::f64::consts::SQRT_2)).log10())
    }

    fn measure(spec: &EqSpec, freq: f64, rate: u32) -> f64 {
        measure_sides(spec, freq, rate)[0]
    }

    fn eq(bands: Vec<Band>) -> EqSpec {
        EqSpec { enabled: true, bands, ..EqSpec::default() }
    }

    fn cut(kind: BandKind, freq: f32, slope_db: u8, character: PassCharacter) -> Band {
        Band { slope_db, character, ..Band::new(kind, freq, 0.0, std::f32::consts::FRAC_1_SQRT_2) }
    }

    #[test]
    fn disabled_is_bit_transparent() {
        let mut state = EqUnit::new(48000);
        state.configure(&EqSpec { enabled: false, preamp_db: 6.0, bands: vec![Band::peak(1000.0, 12.0)], ..EqSpec::default() });
        let original: Vec<f32> = (0..512).map(|i| (i as f32 * 0.37).sin()).collect();
        let mut audio = original.clone();
        state.process(&mut audio);
        assert_eq!(audio, original);
    }

    #[test]
    fn peak_boosts_its_frequency_and_leaves_the_rest() {
        let spec = eq(vec![Band { q: 2.0, ..Band::peak(1000.0, 9.0) }]);
        assert!((measure(&spec, 1000.0, 48000) - 9.0).abs() < 0.1);
        assert!(measure(&spec, 60.0, 48000).abs() < 0.3);
        assert!(measure(&spec, 12000.0, 48000).abs() < 0.3);
    }

    #[test]
    fn the_drawn_curve_matches_what_is_heard() {
        let spec = EqSpec {
            enabled: true,
            preamp_db: -3.0,
            bands: vec![
                Band::new(BandKind::LowShelf, 120.0, 6.0, 0.7),
                Band { q: 3.0, ..Band::peak(2500.0, -8.0) },
                Band::new(BandKind::HighShelf, 8000.0, 4.0, 0.7),
                Band::new(BandKind::HighPass, 40.0, 0.0, 0.7),
                cut(BandKind::LowPass, 16000.0, 36, PassCharacter::LinkwitzRiley),
                Band { shelf_slope_db: 6.0, ..Band::new(BandKind::LowShelf, 300.0, -4.0, 1.0) },
            ],
            ..EqSpec::default()
        };
        for rate in [44100u32, 48000, 96000, 192000] {
            for freq in [30.0, 80.0, 400.0, 2500.0, 6000.0, 15000.0, 19000.0] {
                let heard = measure(&spec, freq, rate);
                let drawn = spec.response_db(freq as f32, rate as f32) as f64;
                assert!((heard - drawn).abs() < 0.15, "{freq} Hz at {rate}: heard {heard:.2}, drawn {drawn:.2}");
            }
        }
    }

    #[test]
    fn pass_and_notch_bands_remove_what_they_should() {
        let high_pass = eq(vec![Band::new(BandKind::HighPass, 200.0, 0.0, 0.707)]);
        assert!(measure(&high_pass, 25.0, 48000) < -30.0);
        assert!(measure(&high_pass, 2000.0, 48000).abs() < 0.2);
        let notch = eq(vec![Band::new(BandKind::Notch, 50.0, 0.0, 8.0)]);
        assert!(measure(&notch, 50.0, 48000) < -40.0);
        assert!(measure(&notch, 500.0, 48000).abs() < 0.2);
    }

    #[test]
    fn steep_cuts_fall_by_their_slope_per_octave() {
        // Far below a high-pass corner (and far above a low-pass one) every
        // octave takes the slope away; the corner is 3 dB down for a
        // Butterworth cut and 6 dB down for a Linkwitz-Riley one.
        for rate in [44100u32, 48000, 192000] {
            for slope in PASS_SLOPES {
                // The octave measured: far enough from the corner for the
                // slope to have settled, near enough to stay well above the
                // noise of the test signal itself.
                let away = match slope {
                    12 => 8.0,
                    24 => 4.0,
                    _ => 2.0,
                };
                for (character, at_corner) in [(PassCharacter::Butterworth, -3.01), (PassCharacter::LinkwitzRiley, -6.02)] {
                    let high_pass = eq(vec![cut(BandKind::HighPass, 1000.0, slope, character)]);
                    let corner = measure(&high_pass, 1000.0, rate);
                    assert!((corner - at_corner).abs() < 0.1, "{rate} HP {slope} {character:?}: corner {corner:.2}");
                    let (upper, lower) = (measure(&high_pass, 1000.0 / away, rate), measure(&high_pass, 1000.0 / away / 2.0, rate));
                    let per_octave = upper - lower;
                    assert!((per_octave - slope as f64).abs() < 0.3, "{rate} HP {slope} {character:?}: {per_octave:.2} dB/oct");
                    // Drawn and heard agree down there too.
                    let drawn = high_pass.response_db((1000.0 / away) as f32, rate as f32) as f64;
                    assert!((upper - drawn).abs() < 0.15, "{rate} HP {slope}: heard {upper:.2}, drawn {drawn:.2}");

                    // Low enough that the top of the spectrum, where every
                    // digital filter grows steeper, stays out of it.
                    let low_pass = eq(vec![cut(BandKind::LowPass, 200.0, slope, character)]);
                    let (upper, lower) = (measure(&low_pass, 200.0 * away, rate), measure(&low_pass, 400.0 * away, rate));
                    let per_octave = upper - lower;
                    assert!((per_octave - slope as f64).abs() < 0.4, "{rate} LP {slope} {character:?}: {per_octave:.2} dB/oct");
                    assert!((measure(&low_pass, 200.0, rate) - at_corner).abs() < 0.1);
                    assert!(measure(&low_pass, 20.0, rate).abs() < 0.1);
                }
            }
        }
    }

    #[test]
    fn linkwitz_riley_low_and_high_add_up_flat() {
        // The same signal through a low-pass and through a high-pass of the
        // same Linkwitz-Riley kind, added: flat at every frequency, at least
        // in level (the even orders are also in phase).
        for rate in [44100.0f32, 48000.0, 192000.0] {
            for slope in PASS_SLOPES {
                let low = eq(vec![cut(BandKind::LowPass, 1200.0, slope, PassCharacter::LinkwitzRiley)]);
                let high = eq(vec![cut(BandKind::HighPass, 1200.0, slope, PassCharacter::LinkwitzRiley)]);
                for freq in [100.0f32, 600.0, 1000.0, 1200.0, 1500.0, 3000.0, 10000.0] {
                    let place = Place::at(freq as f64, rate as f64);
                    let sum = |spec: &EqSpec| {
                        let (mut re, mut im) = (1.0, 0.0);
                        for c in spec.curve(rate).on(0) {
                            let (magnitude, phase) = place.response(c);
                            let (r, i) = (magnitude.sqrt() * phase.cos(), magnitude.sqrt() * phase.sin());
                            (re, im) = (re * r - im * i, re * i + im * r);
                        }
                        (re, im)
                    };
                    let (a, b) = (sum(&low), sum(&high));
                    // Odd pairs (12 and 36 dB per octave) are in opposite
                    // phase; the crossover then takes the difference.
                    let sign = if slope % 24 == 12 { -1.0 } else { 1.0 };
                    let total = ((a.0 + sign * b.0).powi(2) + (a.1 + sign * b.1).powi(2)).sqrt();
                    let db = 20.0 * total.log10();
                    assert!(db.abs() < 0.01, "{rate} LR{slope} at {freq} Hz: {db:.4} dB");
                }
            }
        }
    }

    #[test]
    fn a_shelf_given_by_slope_is_as_steep_as_its_slope_says() {
        // Steepness at the middle of the shelf, dB per octave, on the curve.
        let steepness = |spec: &EqSpec, freq: f32, rate: f32| {
            let half = 2f32.powf(0.01);
            (spec.response_db(freq * half, rate) - spec.response_db(freq / half, rate)).abs() as f64 * 50.0
        };
        for rate in [48000u32, 192000] {
            for gain in [-12.0f32, 6.0, 12.0] {
                let shelf = |slope: f32| eq(vec![Band { shelf_slope_db: slope, ..Band::new(BandKind::HighShelf, 1000.0, gain, 1.0) }]);
                let gentle = shelf(6.0);
                assert!((measure(&gentle, 16000.0, rate) - gain as f64).abs() < 0.5, "{rate} {gain}");
                assert!(measure(&gentle, 40.0, rate).abs() < 0.3);
                // Twice the slope is twice as steep, whatever the gain.
                let ratio = steepness(&shelf(12.0), 1000.0, rate as f32) / steepness(&gentle, 1000.0, rate as f32);
                assert!((ratio - 2.0).abs() < 0.05, "{rate} {gain}: {ratio:.3}");
                // It is the same shelf as the one given the matching width.
                let q = shelf_q(6.0, gain as f64) as f32;
                let by_q = eq(vec![Band::new(BandKind::HighShelf, 1000.0, gain, q)]);
                assert!((by_q.response_db(3000.0, rate as f32) - gentle.response_db(3000.0, rate as f32)).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn a_shelf_turned_from_width_to_slope_and_back_is_the_same_shelf() {
        for gain in [-15.0f32, -3.0, 4.0, 12.0] {
            for q in [0.4f32, 0.6, 0.707] {
                let slope = shelf_slope(q, gain);
                assert!((shelf_width(slope, gain) - q).abs() < 1e-3, "{gain} {q}: {slope} -> {}", shelf_width(slope, gain));
            }
        }
        // A width no slope can give is held to the steepest slope there is.
        assert_eq!(shelf_slope(50.0, 12.0), MAX_SHELF_SLOPE);
    }

    #[test]
    fn a_band_on_one_side_leaves_the_other_alone() {
        let mut band = Band { q: 1.5, ..Band::peak(1000.0, 9.0) };
        band.channels = Channels::Left;
        let mut cut_right = cut(BandKind::HighPass, 500.0, 24, PassCharacter::Butterworth);
        cut_right.channels = Channels::Right;
        let spec = eq(vec![band, cut_right]);
        assert!(spec.is_one_sided());
        for rate in [44100u32, 192000] {
            let [left, right] = measure_sides(&spec, 1000.0, rate);
            assert!((left - 9.0).abs() < 0.1 && right.abs() < 0.3, "{rate}: {left:.2} / {right:.2}");
            let [left, right] = measure_sides(&spec, 100.0, rate);
            assert!(left.abs() < 0.5 && right < -40.0, "{rate}: {left:.2} / {right:.2}");
            // The curves drawn for each side say the same.
            assert!((spec.channel_response_db(1000.0, rate as f32, 0) - 9.0).abs() < 0.05);
            assert!(spec.channel_response_db(100.0, rate as f32, 1) < -40.0);
        }
        // Both sides, the default, still runs on both.
        let both = eq(vec![Band::peak(1000.0, 6.0)]);
        let [left, right] = measure_sides(&both, 1000.0, 48000);
        assert!((left - 6.0).abs() < 0.1 && (right - 6.0).abs() < 0.1);
        assert!(!both.is_one_sided());
    }

    /// A tone on the left and a different one on the right, at 0.25 each.
    fn two_tones(rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let t = n as f64 / rate as f64;
                [((std::f64::consts::TAU * 1000.0 * t).sin() * 0.25) as f32, ((std::f64::consts::TAU * 300.0 * t).sin() * 0.25) as f32]
            })
            .collect()
    }

    #[test]
    fn a_band_on_the_sides_leaves_a_mono_signal_untouched_bit_for_bit() {
        for rate in [44100u32, 48000, 192000] {
            let side_cut = eq(vec![Band { channels: Channels::Side, ..Band::new(BandKind::HighShelf, 200.0, -12.0, 0.7) }, Band { channels: Channels::Side, ..Band::peak(3000.0, 9.0) }]);
            assert!(side_cut.uses_mid_side() && !side_cut.is_one_sided());
            let mut unit = EqUnit::new(rate);
            unit.configure(&side_cut);
            let original: Vec<f32> = (0..rate as usize / 4).flat_map(|n| {
                let value = ((n as f32 * 0.0137).sin() * 0.3 + (n as f32 * 0.31).sin() * 0.2) * if n % 97 == 0 { -1.0 } else { 1.0 };
                [value, value]
            }).collect();
            let mut audio = original.clone();
            unit.process(&mut audio);
            assert_eq!(audio, original, "{rate}");
        }
    }

    #[test]
    fn mid_and_side_bands_work_on_what_the_channels_share_and_what_tells_them_apart() {
        let rate = 48000u32;
        // A tone only on the left is half middle, half side: a band on the
        // middle that removes it everywhere leaves the side part, which is
        // +L on the left and -L on the right, each half as loud.
        let mut unit = EqUnit::new(rate);
        unit.configure(&eq(vec![Band { channels: Channels::Mid, ..Band::new(BandKind::Notch, 1000.0, 0.0, 2.0) }]));
        let mut audio = two_tones(rate, rate as usize);
        for frame in audio.chunks_exact_mut(CHANNELS) {
            frame[1] = 0.0;
        }
        unit.process(&mut audio);
        let tail = &audio[audio.len() / 2..];
        for frame in tail.chunks_exact(CHANNELS) {
            assert!((frame[0] + frame[1]).abs() < 2e-3, "the middle is gone: {frame:?}");
        }
        let peak = tail.chunks_exact(CHANNELS).map(|frame| frame[0].abs()).fold(0.0f32, f32::max);
        assert!((peak - 0.125).abs() < 0.005, "{peak}");

        // A cut on the sides of a stereo pair: the sum stays as it was.
        let mut unit = EqUnit::new(rate);
        unit.configure(&eq(vec![Band { channels: Channels::Side, ..Band::new(BandKind::LowPass, 50.0, 0.0, 0.7) }]));
        let original = two_tones(rate, rate as usize);
        let mut audio = original.clone();
        unit.process(&mut audio);
        for (out, input) in audio.chunks_exact(CHANNELS).zip(original.chunks_exact(CHANNELS)).skip(rate as usize / 2) {
            assert!(((out[0] + out[1]) - (input[0] + input[1])).abs() < 1e-5);
            // With the sides gone, both channels are the middle.
            assert!((out[0] - out[1]).abs() < 0.01, "{out:?}");
        }

        // The curves drawn for the middle and the sides say the same.
        let spec = eq(vec![Band { channels: Channels::Mid, ..Band::peak(1000.0, 6.0) }, Band { channels: Channels::Side, ..Band::peak(1000.0, -9.0) }, Band::peak(1000.0, 1.0)]);
        assert!((spec.channel_response_db(1000.0, 48000.0, MID) - 7.0).abs() < 0.05);
        assert!((spec.channel_response_db(1000.0, 48000.0, SIDE) + 8.0).abs() < 0.05);
        // Prevent clipping looks at the middle and the sides too.
        let boost = EqSpec { prevent_clipping: true, ..eq(vec![Band { channels: Channels::Mid, ..Band::peak(1000.0, 6.0) }]) };
        assert!((boost.effective_preamp_db(48000.0) + 6.0).abs() < 0.05);
        // Saved and read back.
        let text = serde_json::to_string(&spec).unwrap();
        assert!(text.contains("\"mid\"") && text.contains("\"side\""));
        assert_eq!(serde_json::from_str::<EqSpec>(&text).unwrap(), spec);
    }

    #[test]
    fn prevent_clipping_lowers_the_preamp_by_the_highest_boost() {
        let boosted = EqSpec {
            enabled: true,
            preamp_db: 2.0,
            bands: vec![Band { q: 4.0, ..Band::peak(3150.0, 7.5) }, Band::new(BandKind::LowShelf, 100.0, 4.0, 0.7)],
            prevent_clipping: true,
        };
        for rate in [44100.0f32, 48000.0, 192000.0] {
            // The narrow peak is the highest point: 7.5 dB, so -7.5 is used.
            let max = boosted.max_boost_db(rate);
            assert!((max - 7.5).abs() < 0.01, "{rate}: {max}");
            assert!((boosted.effective_preamp_db(rate) - -7.5).abs() < 0.01);
            // Nothing on the drawn curve rises above 0 dB, and its top touches it.
            let top = (0..2000).map(|i| boosted.response_db(10.0 * 2000f32.powf(i as f32 / 1999.0), rate)).fold(f32::MIN, f32::max);
            assert!(top <= 0.005 && top > -0.05, "{rate}: {top}");
        }
        // A preamp low enough already is left as it is.
        let quiet = EqSpec { preamp_db: -12.0, ..boosted.clone() };
        assert_eq!(quiet.effective_preamp_db(48000.0), -12.0);
        // Bands that only cut leave nothing to take back but the preamp's
        // own boost.
        let cuts = EqSpec { preamp_db: 3.0, bands: vec![Band::peak(1000.0, -6.0)], ..boosted.clone() };
        assert!(cuts.effective_preamp_db(48000.0).abs() < 0.01);
        // Switched off, the preamp is the preamp.
        assert_eq!(EqSpec { prevent_clipping: false, ..boosted.clone() }.effective_preamp_db(48000.0), 2.0);
        // And it is heard that way.
        let heard = measure(&boosted, 3150.0, 48000);
        assert!(heard.abs() < 0.1, "{heard}");
    }

    #[test]
    fn the_phase_of_an_all_pass_turns_through_its_frequency() {
        let spec = eq(vec![Band::new(BandKind::AllPass, 1000.0, 0.0, 0.7)]);
        for rate in [48000.0f32, 192000.0] {
            let phase = spec.phase_deg(&[20.0, 1000.0], rate, 0);
            assert!(phase[0].abs() < 5.0, "{phase:?}");
            // A second-order all-pass is half way, 180 degrees, at its frequency.
            assert!((phase[1].abs() - 180.0).abs() < 0.5, "{phase:?}");
            assert!(spec.response_db(1000.0, rate).abs() < 1e-3);
        }
        // A flat equaliser turns nothing.
        assert_eq!(eq(Vec::new()).phase_deg(&[1000.0], 48000.0, 1), [0.0]);
    }

    #[test]
    fn nonsense_values_cannot_break_the_audio() {
        let spec = eq(vec![
            Band::new(BandKind::Peak, f32::NAN, f32::INFINITY, 0.0),
            Band::new(BandKind::LowPass, 1e9, 0.0, -5.0),
            Band { slope_db: 200, character: PassCharacter::LinkwitzRiley, ..Band::new(BandKind::HighPass, 10.0, 0.0, 1.0) },
            Band { shelf_slope_db: f32::NAN, ..Band::new(BandKind::LowShelf, 100.0, 30.0, 1.0) },
            Band { shelf_slope_db: 1e9, ..Band::new(BandKind::HighShelf, 100.0, -30.0, 1.0) },
        ]);
        let level = measure(&spec, 1000.0, 44100);
        assert!(level.is_finite(), "{level}");
        assert!(spec.response_db(1000.0, 44100.0).is_finite());
        assert!(spec.phase_deg(&[1000.0], 44100.0, 0)[0].is_finite());
        let clipped = EqSpec { prevent_clipping: true, ..spec };
        assert!(clipped.effective_preamp_db(44100.0).is_finite());
    }

    #[test]
    fn changes_are_picked_up_while_running() {
        let mut state = EqUnit::new(48000);
        let mut audio = vec![0.5f32; 256];
        state.process(&mut audio);
        assert_eq!(audio[0], 0.5);
        state.configure(&EqSpec { enabled: true, preamp_db: -6.0, ..EqSpec::default() });
        state.process(&mut audio);
        // Glided to over the block: it starts near where it was and ends
        // where it was asked to be.
        assert!((audio[0] - 0.5).abs() < 0.01, "{}", audio[0]);
        assert!((audio[audio.len() - 1] - 0.2506).abs() < 0.001, "{}", audio[audio.len() - 1]);
        state.process(&mut audio[..2]);
    }

    #[test]
    fn the_meter_reads_the_loudest_sample_put_out() {
        let mut state = EqUnit::new(48000);
        state.configure(&EqSpec { enabled: true, preamp_db: -6.0, ..EqSpec::default() });
        let mut audio: Vec<f32> = (0..960).map(|i| (i as f32 * 0.05).sin() * 0.8).collect();
        state.run(&mut audio);
        let reading = state.readings().unwrap();
        assert!((reading.output - 0.8 * 0.501).abs() < 0.01, "{}", reading.output);
        // Read and reset.
        assert_eq!(state.readings().unwrap().output, 0.0);
    }

    #[test]
    fn old_settings_read_back_unchanged_and_new_ones_round_trip() {
        let old: Band = serde_json::from_str(r#"{"kind":"high_pass","freq":80.0,"q":0.7}"#).unwrap();
        assert_eq!(old, Band::new(BandKind::HighPass, 80.0, 0.0, 0.7));
        // Nothing new is written for a band that uses nothing new.
        assert!(!serde_json::to_string(&old).unwrap().contains("slope"));
        let new = Band { slope_db: 48, character: PassCharacter::LinkwitzRiley, channels: Channels::Right, ..old };
        assert_eq!(serde_json::from_str::<Band>(&serde_json::to_string(&new).unwrap()).unwrap(), new);
        let spec: EqSpec = serde_json::from_str(r#"{"enabled":true,"preamp_db":-2.0,"bands":[]}"#).unwrap();
        assert!(!spec.prevent_clipping);
    }
}
