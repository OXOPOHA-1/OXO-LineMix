//! Channel strip: a voice from any microphone brought to a broadcast
//! finish, in the order a radio studio's voice processor works:
//!
//! 1. A slow level rider (an AGC) brings the voice to one working level,
//!    whatever the microphone's gain, and stands still in pauses (riding up
//!    a pause only raises the room's noise). Everything after it works at
//!    a known level, so a quiet microphone gets the same treatment as a
//!    loud one.
//! 2. The low cut, and the microphone fitted to a voice as it should be:
//!    the strip listens to the voice for a few seconds, measures it in
//!    eleven bands against the long-term average spectrum of speech (what
//!    a voice sounds like on the whole, Byrne et al. 1994) and evens out
//!    what the microphone and the room add or lack (a cheap condenser's
//!    boxy 400-500 Hz and harsh 3 kHz, a dip at 1 kHz), at most 6 dB each,
//!    gliding. This is the part an owner would turn equaliser knobs for.
//!    All before any compressor hears it.
//! 3. Two compressors one after the other, each working moderately rather
//!    than one working hard: a fast one that takes the peaks of loud
//!    syllables, then a slow, soft one that holds the voice together (the
//!    "1176 into LA-2A" of studios). These are LineMix's own compressors.
//! 4. The de-esser, on the band of "s" and "sh" alone.
//! 5. The colour, added after the compressors so they do not react to it:
//!    body, presence and air, then a tube.
//! 6. The level out: as loud as the voice came in, as the ear hears it, so
//!    a character changes how the voice sounds, not how loud it is.
//!
//! Each setting has a starting point among a few characters; every knob
//! glides, so none of them clicks.

use serde::{Deserialize, Serialize};

use super::dynamics::{CompressorSpec, CompressorUnit};
use super::eq::{self, Band, BandKind, Coefficients};
use super::k_weight::KWeight;
use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use std::sync::Arc;
use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// The most body, presence, mud taken out or air, dB either way.
pub const MAX_TONE_DB: f32 = 10.0;
/// The most body, dB either way.
pub const MAX_BODY_DB: f32 = 10.0;
/// The highest the low cut goes, Hz.
pub const MAX_LOW_CUT_HZ: f32 = 250.0;
/// Where the low cut sits when it is off, Hz: below anything heard.
const LOW_CUT_OFF_HZ: f32 = 10.0;
/// The most air added, dB (taken away, as much as [`MAX_TONE_DB`]).
pub const MAX_AIR_DB: f32 = 10.0;
/// The most the level is moved at the end, dB either way.
pub const MAX_STRIP_GAIN_DB: f32 = 12.0;

/// Where the voicing works, Hz, and how wide. The mud of a voice close to a
/// small capsule in a small room sits at 200-500 Hz; warmth (the chest)
/// below it; presence, where words become clear, at 2-5 kHz; air above
/// 10 kHz.
const MUD_HZ: f32 = 320.0;
const MUD_Q: f32 = 1.0;
const BODY_HZ: f32 = 150.0;
const PRESENCE_HZ: f32 = 4000.0;
const PRESENCE_Q: f32 = 0.8;
const AIR_HZ: f32 = 12_000.0;

/// The level rider: the working level it brings the voice to (its power as
/// the ear hears it, dB), how long it measures over, s, how far it moves at
/// most, dB, and how quickly the gain follows, s. A moment quieter than the
/// voice's level by more than the gate, dB (a pause, a breath), is not
/// counted, and the gain stands still. For its first second of voice it
/// learns quickly.
/// The working level is where the author's own voice stood when he judged
/// the strip by ear: the level was then taken some 13 dB too low on his
/// recordings (see [`AGC_STEP_SECONDS`]), so the voice went into the
/// compressors that much hotter than the -20 dB written here at the time,
/// and that density is what he heard and kept. Taken rightly, the level
/// that gives his recordings the same density is this one.
const AGC_LEVEL_DB: f32 = -10.0;
const AGC_SECONDS: f32 = 3.0;
const AGC_LEARN_SECONDS: f32 = 0.3;
const AGC_MOST_DB: f32 = 24.0;
const AGC_GLIDE_SECONDS: f32 = 0.5;
const AGC_GATE_DB: f32 = 18.0;
const AGC_QUIETEST: f32 = 1e-9;
/// The short level the gate looks at, s.
const AGC_MOMENT_SECONDS: f32 = 0.05;
/// The voice's level is taken in steps this long, s, whatever the length of
/// the blocks the sound comes in, and only from steps in which the voice is
/// still sounding: its power in the step no further under the short level
/// than this (a quarter: 6 dB). The gate goes by the short level, which
/// takes a fifth of a second to fall away after a word: those stretches
/// passed the gate with nothing in them but the room, or nothing at all,
/// and, averaged in dB, pulled the level down by as much as the room is
/// quieter than the voice. On the author's own recordings the voice at
/// -27 dB was taken for one at -41, and with silence between the words
/// (a gate before the strip) the gain stood at its limit.
const AGC_STEP_SECONDS: f32 = 0.02;
const AGC_SOUNDING: f64 = 0.25;
/// What the gate compares with lets go after this long without a voice, s,
/// by so much a second, dB, at most so far, dB: a voice that has dropped
/// (the microphone turned down, the speaker further away) is found again.
/// Only the gate's memory: the level the gain is set by stays, or the voice
/// would come back louder after every pause.
const AGC_LOST_SECONDS: f32 = 3.0;
const AGC_LEAK_DB_PER_SECOND: f32 = 3.0;
const AGC_MOST_LEAK_DB: f32 = 12.0;

/// The compressors at full density, at the working level (a voice's peaks
/// there are some 10-14 dB over it). The fast one, peaks: threshold, dB
/// (at no density, out of reach), ratio, attack and release, ms. The slow
/// one: threshold, ratio, soft knee, attack, release (let go more slowly the
/// harder it holds, as an optical cell does), and the level it hears,
/// averaged over, ms.
const PEAK_THRESHOLD_DB: (f32, f32) = (-4.0, -16.0);
const PEAK_RATIO: f32 = 4.0;
const PEAK_ATTACK_MS: f32 = 0.8;
const PEAK_RELEASE_MS: f32 = 80.0;
const PEAK_KNEE_DB: f32 = 4.0;
const LEVEL_THRESHOLD_DB: (f32, f32) = (-12.0, -30.0);
const LEVEL_RATIO: f32 = 3.0;
const LEVEL_KNEE_DB: f32 = 10.0;
const LEVEL_ATTACK_MS: f32 = 10.0;
const LEVEL_RELEASE_MS: f32 = 120.0;
const LEVEL_RMS_MS: f32 = 10.0;
/// How long the density takes to go from none to full, s: the compressors
/// are set afresh every block on the way (set at once, their gain jumped, a
/// click).
const DENSITY_GLIDE_SECONDS: f32 = 0.5;

/// The de-esser, a compressor on the part above this, Hz (a man's "s" from
/// 4-5 kHz; above 5.5 kHz it missed most of the author's). It turns that
/// part down only while it is nearly as strong as the rest of the voice, as
/// in an "s" or "sh": closer than this, dB, by the strength times how much
/// closer (at most so far, dB). In a vowel the top is 15-30 dB under the
/// rest and is left alone: measured against the voice's usual level
/// instead, the de-esser took 4-9 dB off the whole top, vowels and all, and
/// the voice went dull. A sound further than this under the voice's usual
/// level, dB (a breath, the room), is not a hiss to tame.
const HISS_HZ: f32 = 4500.0;
const HISS_FROM_DB: f32 = 8.0;
const MOST_HISS_CUT_DB: f32 = 12.0;
const HISS_HEARD_DB: f32 = 30.0;
const HISS_POWER_SECONDS: f32 = 0.002;
const HISS_ATTACK_SECONDS: f32 = 0.001;
const HISS_RELEASE_SECONDS: f32 = 0.06;
/// Below this power the de-esser hears nothing: silence is not hiss.
const HISS_QUIETEST: f32 = 1e-8;
/// How slowly the voice's usual level (the loudest it has been lately)
/// lets go of a loud moment, s.
const VOICE_LEVEL_SECONDS: f32 = 2.0;
/// How long a voicing filter takes to reach a new setting, s.
const TONE_GLIDE_SECONDS: f32 = 0.01;

/// The fit to a voice as it should be. The voice is measured in thirds of
/// an octave, the way the long-term average spectrum of speech is given
/// (Byrne et al. 1994, J. Acoust. Soc. Am. 96, Table II, male talkers, dB; only its shape counts), from a
/// transform of about 85 ms every half of that, while a voice is heard; the
/// corrections are made every two thirds of an octave (every other third),
/// each from its third and half of the two beside it. How wide each
/// correction is, Q; how long the voice is measured over, s (its first
/// seconds learnt quickly); the most it corrects either way, dB; how
/// quickly a correction follows, s.
const THIRDS: usize = 23;
const THIRD_HZ: [f32; THIRDS] = [
    80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0,
    6300.0, 8000.0, 10_000.0, 12_500.0,
];
const SPEECH_DB: [f32; THIRDS] = [
    43.5, 54.4, 57.7, 56.8, 58.2, 59.7, 60.0, 62.4, 62.6, 60.6, 55.7, 53.1, 53.7, 52.3, 48.7, 48.9, 47.0, 46.0, 44.4, 43.3, 42.4, 41.9, 39.8,
];
pub const FIT_BANDS: usize = 11;
/// The third each correction sits on.
const FIT_THIRD: [usize; FIT_BANDS] = [1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21];
const FIT_FRAME_SECONDS: f64 = 0.085;
const FIT_Q: f32 = 1.4;
const FIT_SECONDS: f32 = 10.0;
const FIT_LEARN_SECONDS: f32 = 1.5;
const FIT_LEARN_FRAMES_SECONDS: f32 = 4.0;
const FIT_MOST_DB: f32 = 6.0;
/// The most the bands at 160 Hz and below are lifted, dB: the table is a
/// man's voice, and a higher voice has little there to lift but hum.
const FIT_MOST_LOW_LIFT_DB: f32 = 3.0;
const FIT_LOW_BANDS: usize = 2;
const FIT_GLIDE_SECONDS: f32 = 1.0;
/// How much voice a fit is made from when it is to be kept or measured
/// afresh, s; and how often a followed fit is handed to the settings to be
/// kept for the next start, s of voice, if it has moved more than this, dB.
const FIT_MEASURE_SECONDS: f32 = 10.0;
const FIT_REPORT_SECONDS: f32 = 30.0;
const FIT_REPORT_DB: f32 = 1.0;
/// The fit hears only the voice itself: moments within this of the voice's
/// level, dB (a breath, a mouth noise or the room between words, counted,
/// moved the fit, and the voice came back boomy after a pause).
const FIT_GATE_DB: f32 = 10.0;
/// The most frames of one block whose being voice is remembered between
/// the level rider and the level out (longer blocks count as their last).
const MOST_BLOCK: usize = 8192;

/// A fit kept, and the levels found with it (the level rider's gain and the
/// level out's hold, dB).
type Kept = ([f32; FIT_BANDS], [f32; 2]);
/// The thirds the voice's own level is read from (400 Hz to 2.5 kHz, the
/// middle of speech): the fit moves the rest against them.
const FIT_MIDDLE: std::ops::Range<usize> = 7..16;
/// How much of each band's correction is made: the corrections of bands
/// side by side overlap and add up.
const FIT_SHARE: f32 = 1.0;

/// The tube: how hard it is driven at full (the drive grows with the square
/// of the setting: gentle through the middle, plainly heard at the top), and
/// how far off its middle it sits (off the middle, it bends one half of the
/// wave more than the other: the even harmonics a tube is known for).
const MOST_DRIVE: f32 = 5.0;
const TUBE_BIAS: f32 = 0.1;
/// The level the voice is brought to inside the tube, its usual loud
/// moments' (a hardware tube is worked at a level its maker chose: a quiet
/// microphone and a loud one bend the same), and back to its own level
/// after. Against the tube's bias, so that the vintage character adds what
/// it did on the author's voice when he chose it (5% of the sound) and the
/// tube character twice that. How quickly that level follows the voice up and down,
/// s (for its first second of voice it lets go as quickly as it rises: it is
/// learning the microphone); below what it is not followed (silence is not a
/// quiet voice); and how far the voice is brought up or down at most.
const TUBE_LEVEL: f32 = 0.032;
const TUBE_LEVEL_SECONDS: (f32, f32) = (0.3, 3.0);
const TUBE_QUIETEST: f32 = 1e-7;
const TUBE_LIFT: (f32, f32) = (1.0 / 64.0, 16.0);
/// The corner of the filter after the tube that takes off what its bias
/// leaves standing (a direct current), Hz.
const TUBE_DC_HZ: f32 = 8.0;


/// Past this level, dBFS, what comes out is rounded off softly, never over
/// full scale.
const CEILING_FROM: f32 = 0.891;

/// The strip keeps the voice as loud as it came in, as the ear hears it
/// (K-weighted, as LUFS): a quieter sound always seems the worse one, and a
/// character is to change how the voice sounds, not how loud. The level in
/// and out are measured over this long, s, while a voice is heard (above
/// this power), and the level out follows over this long, s, at most so far
/// either way, dB.
const HOLD_SECONDS: f32 = 1.5;
const HOLD_GLIDE_SECONDS: f32 = 1.0;
const HOLD_MOST_DB: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StripSpec {
    /// Everything below this taken away, Hz (0: nothing): rumble and the
    /// boom that turns to mud on small speakers and in a poor codec.
    pub low_cut_hz: f32,
    /// Body: the warmth of the chest, dB, a shelf from 150 Hz down, either
    /// way.
    pub body_db: f32,
    /// Mud taken out around 320 Hz, dB, beyond what the fit does: the
    /// boxiness of a small room and a small capsule close up.
    pub clean_db: f32,
    /// How much of the fit to a voice as it should be is made, 0 to 1.
    pub fit: f32,
    /// Whether the fit goes on following the voice (a microphone moved
    /// closer or further away) or keeps the one it found.
    pub fit_mode: FitMode,
    /// The fit last found, dB in each band before the amount: the strip
    /// starts from it, so the voice is evened out from the first word.
    #[serde(rename = "fit_db", skip_serializing_if = "Option::is_none")]
    pub fit_curve: Option<[f32; FIT_BANDS]>,
    /// The level rider's gain and the level out's hold, dB, found with the
    /// fit: kept, they make the strip stand still (nothing in it follows
    /// the voice any more).
    #[serde(rename = "fit_levels_db", skip_serializing_if = "Option::is_none")]
    pub fit_levels: Option<[f32; 2]>,
    /// Asked to measure the fit afresh; cleared when it is found.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fit_measure: bool,
    /// Presence around 4 kHz, dB either way: words clear and forward, or
    /// (below zero) a smoother voice.
    pub presence_db: f32,
    /// Air above 12 kHz, dB: an open top (below zero, a darker one).
    pub air_db: f32,
    /// How much the hiss of "s", "sh" and "ch" is tamed, 0 to 1.
    pub sibilance: f32,
    /// How hard the tube is driven, 0 (clean) to 1.
    pub tube: f32,
    /// How much the two compressors hold the voice together, 0 to 1.
    pub density: f32,
    /// The level out, dB either way.
    pub gain_db: f32,
}

impl Default for StripSpec {
    fn default() -> Self {
        StripPreset::Plain.spec()
    }
}

impl StripSpec {
    pub fn sanitised(self) -> Self {
        let within = |value: f32, low: f32, high: f32| if value.is_finite() { value.clamp(low, high) } else { 0.0 };
        let low_cut_hz = within(self.low_cut_hz, 0.0, MAX_LOW_CUT_HZ);
        Self {
            // Below 20 Hz there is nothing to cut.
            low_cut_hz: if low_cut_hz < 20.0 { 0.0 } else { low_cut_hz },
            body_db: within(self.body_db, -MAX_BODY_DB, MAX_BODY_DB),
            clean_db: within(self.clean_db, 0.0, MAX_TONE_DB),
            fit: within(self.fit, 0.0, 1.0),
            fit_mode: self.fit_mode,
            fit_curve: self.fit_curve.filter(|curve| curve.iter().all(|db| db.is_finite())).map(|curve| curve.map(|db| db.clamp(-FIT_MOST_DB, FIT_MOST_DB))),
            fit_levels: self.fit_levels.filter(|levels| levels.iter().all(|db| db.is_finite())).map(|levels| levels.map(|db| db.clamp(-AGC_MOST_DB, AGC_MOST_DB))),
            fit_measure: self.fit_measure,
            presence_db: within(self.presence_db, -MAX_TONE_DB, MAX_TONE_DB),
            air_db: within(self.air_db, -MAX_TONE_DB, MAX_AIR_DB),
            sibilance: within(self.sibilance, 0.0, 1.0),
            tube: within(self.tube, 0.0, 1.0),
            density: within(self.density, 0.0, 1.0),
            gain_db: within(self.gain_db, -MAX_STRIP_GAIN_DB, MAX_STRIP_GAIN_DB),
        }
    }

    /// The strip's voicing as an equaliser, for drawing: the low cut, the
    /// mud, the fit as last found (times its amount), body, presence and air.
    pub fn voicing(&self) -> super::eq::EqSpec {
        let spec = self.sanitised();
        let mut bands = Vec::with_capacity(5 + FIT_BANDS);
        if spec.low_cut_hz > 0.0 {
            bands.push(Band::new(BandKind::HighPass, spec.low_cut_hz, 0.0, std::f32::consts::FRAC_1_SQRT_2));
        }
        bands.push(Band::new(BandKind::Peak, MUD_HZ, -spec.clean_db, MUD_Q));
        if let Some(curve) = spec.fit_curve {
            for (db, third) in curve.iter().zip(FIT_THIRD) {
                bands.push(Band::new(BandKind::Peak, THIRD_HZ[third], db * spec.fit, FIT_Q));
            }
        }
        bands.push(Band::new(BandKind::LowShelf, BODY_HZ, spec.body_db, 0.7));
        bands.push(Band::new(BandKind::Peak, PRESENCE_HZ, spec.presence_db, PRESENCE_Q));
        bands.push(Band::new(BandKind::HighShelf, AIR_HZ, spec.air_db, 0.7));
        super::eq::EqSpec { enabled: true, bands, ..super::eq::EqSpec::default() }
    }

    /// The preset these settings are, if they are one, whatever the level
    /// out.
    pub fn preset(&self) -> Option<StripPreset> {
        let own = (self.body_db, self.presence_db, self.air_db, self.tube);
        StripPreset::ALL.into_iter().find(|preset| preset.colour() == own)
    }

    /// A colour chosen: its body, presence, air and tube; everything else
    /// as it was.
    pub fn with_preset(&self, preset: StripPreset) -> StripSpec {
        let (body_db, presence_db, air_db, tube) = preset.colour();
        StripSpec { body_db, presence_db, air_db, tube, ..*self }
    }
}

/// How the fit to a voice as it should be is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitMode {
    /// Goes on listening and follows slowly: a microphone moved closer or
    /// further away is evened out again within a quarter of a minute.
    #[default]
    Follow,
    /// Keeps the fit found once; measured afresh only when asked.
    Keep,
}

/// The colour of the voice, if any, laid over the strip's work: not an
/// imitation of another microphone, only a lean of a few dB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripPreset {
    /// None: the voice evened out, as it is.
    Plain,
    /// Clearer: more presence and air.
    Bright,
    /// Fuller: more body, a softer top, a tube.
    Warm,
}

impl StripPreset {
    pub const ALL: [StripPreset; 3] = [StripPreset::Plain, StripPreset::Bright, StripPreset::Warm];

    /// Body, presence, air (dB) and tube.
    pub fn colour(self) -> (f32, f32, f32, f32) {
        match self {
            StripPreset::Plain => (0.0, 0.0, 0.0, 0.0),
            StripPreset::Bright => (0.0, 2.5, 4.0, 0.15),
            StripPreset::Warm => (4.0, -1.0, -1.0, 0.6),
        }
    }

    pub fn spec(self) -> StripSpec {
        // The strip's own work as broadcast engineers do it: the microphone
        // fitted to a voice as it should be, a low cut at 80 Hz (under it
        // lies only rumble, and the boom a codec turns to mumbling), the "s"
        // tamed, two compressors holding some 4-8 dB between them. Then the
        // colour.
        let (body_db, presence_db, air_db, tube) = self.colour();
        StripSpec {
            low_cut_hz: 80.0,
            body_db,
            clean_db: 0.0,
            fit: 1.0,
            fit_mode: FitMode::Follow,
            fit_curve: None,
            fit_levels: None,
            fit_measure: false,
            presence_db,
            air_db,
            sibilance: 0.9,
            tube,
            density: 0.6,
            gain_db: 0.0,
        }
    }
}

/// One second-order filter on both channels whose coefficients glide to a
/// new setting rather than step (stepped, a filter rings: a click).
#[derive(Clone, Copy)]
struct Section {
    c: Coefficients,
    step: Coefficients,
    gliding: u32,
    state: [[f64; 2]; CHANNELS],
}

impl Section {
    const UNITY: Coefficients = [1.0, 0.0, 0.0, 0.0, 0.0];

    fn new() -> Self {
        Self { c: Self::UNITY, step: [0.0; 5], gliding: 0, state: [[0.0; 2]; CHANNELS] }
    }

    fn aim(&mut self, c: Coefficients, samples: u32, at_once: bool) {
        if at_once || samples == 0 {
            self.c = c;
            self.gliding = 0;
        } else if c != self.c {
            self.step = std::array::from_fn(|k| (c[k] - self.c[k]) / f64::from(samples));
            self.gliding = samples;
        }
    }

    /// One frame through, both channels.
    #[inline]
    fn run(&mut self, frame: &mut [f64; CHANNELS]) {
        if self.gliding > 0 {
            for (c, step) in self.c.iter_mut().zip(self.step) {
                *c += step;
            }
            self.gliding -= 1;
        }
        let c = &self.c;
        for (x, s) in frame.iter_mut().zip(&mut self.state) {
            let y = c[0] * *x + s[0];
            s[0] = c[1] * *x - c[3] * y + s[1];
            s[1] = c[2] * *x - c[4] * y;
            *x = y;
        }
    }

    fn flush(&mut self) {
        for value in self.state.iter_mut().flatten() {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
}

/// A half-band filter of two all-pass branches, for going up to twice the
/// rate and back with next to no delay. From the author's Rebeat; its six
/// pairs of coefficients are the steep twelfth-order set (104 dB of
/// rejection, a transition band of 0.01) of "Polyphase Filters", C++ source
/// by Dave from Muon Software, in the musicdsp.org archive (2002).
#[derive(Clone, Copy, Default)]
struct HalfBand {
    state: [[f64; 2]; 6],
}

impl HalfBand {
    #[inline]
    fn pair(&mut self, mut x: [f64; 2]) -> [f64; 2] {
        const POLES: [[f64; 2]; 6] = [
            [0.036681502163648, 0.136547624631957],
            [0.274631759379454, 0.423138617436567],
            [0.561098969787919, 0.677540049974162],
            [0.769741833862266, 0.839889624849638],
            [0.892260818003879, 0.931541959963184],
            [0.962094548378084, 0.987816370732897],
        ];
        for (z, a) in self.state.iter_mut().zip(POLES) {
            for i in 0..2 {
                let y = a[i] * x[i] + z[i];
                z[i] = x[i] - a[i] * y;
                x[i] = y;
            }
        }
        x
    }

    fn flush(&mut self) {
        for value in self.state.iter_mut().flatten() {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
}

/// The integral of tanh, log(cosh(x)), without overflow: bending a wave by
/// the difference of this over the step (rather than by tanh of each
/// sample) leaves far less of the harmonics folded back below. The idea is
/// the author's Rebeat's (which reads it from a table).
#[inline]
fn log_cosh(x: f64) -> f64 {
    let a = x.abs();
    a + (-2.0 * a).exp().ln_1p() - std::f64::consts::LN_2
}

/// A tube stage for one channel, at twice the rate.
#[derive(Clone, Copy, Default)]
struct Tube {
    up: HalfBand,
    down: HalfBand,
    previous: f64,
    previous_integral: f64,
    /// The filter that takes the direct current off, its last in and out.
    dc_in: f64,
    dc_out: f64,
}

impl Tube {
    /// One sample through, brought up by `lift` to the tube's working
    /// level, bent by `drive` around `bias` and brought back down: `dc` and
    /// `scale` put the middle back at nothing and a small sound at the level
    /// it came in, and `mix` is how much of the bent sound is heard.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn run(&mut self, input: f64, lift: f64, drive: f64, dc: f64, scale: f64, mix: f64, dc_pole: f64) -> f64 {
        let scale = scale / lift;
        let [even, odd] = self.up.pair([input; 2]).map(|sample| {
            let x = (sample * lift + f64::from(TUBE_BIAS)) * drive;
            let integral = log_cosh(x);
            let step = x - self.previous;
            let bent = if step.abs() < 1e-6 { (0.5 * (x + self.previous)).tanh() } else { (integral - self.previous_integral) / step };
            self.previous = x;
            self.previous_integral = integral;
            sample + mix * ((bent - dc) * scale - sample)
        });
        let [a, b] = self.down.pair([odd, even]);
        let out = 0.5 * (a + b);
        // The bias leaves a little direct current where the wave is bent
        // unevenly: taken off by a gentle high-pass.
        let y = out - self.dc_in + dc_pole * self.dc_out;
        self.dc_in = out;
        self.dc_out = y;
        y
    }

    fn flush(&mut self) {
        self.up.flush();
        self.down.flush();
        if self.dc_out.abs() < 1e-30 {
            self.dc_out = 0.0;
        }
    }
}

pub(crate) struct StripUnit {
    rate: f32,
    spec: StripSpec,
    /// Before the compressors: the low cut and the mud.
    cuts: [Section; 2],
    /// The fit: the transform it hears the voice through (its window, the
    /// last frame of the voice, a ring, where the next sample goes, how
    /// much of the frame since the last look was voice), the power in each
    /// third, how much voice it has heard, frames, the correction it makes
    /// now in each band, dB, and the filters that make it.
    fit_fft: Arc<dyn RealToComplex<f32>>,
    fit_window: Vec<f32>,
    fit_ring: Vec<f32>,
    fit_frame: Vec<f32>,
    fit_spectrum: Vec<Complex<f32>>,
    fit_scratch: Vec<Complex<f32>>,
    fit_bins: [(usize, usize); THIRDS],
    fit_at: usize,
    fit_since: usize,
    fit_voiced: usize,
    fit_power: [f32; THIRDS],
    fit_heard: u32,
    fit_db: [f32; FIT_BANDS],
    fit_filters: [Section; FIT_BANDS],
    /// Measuring afresh (asked to, or to keep a fit when none is kept yet);
    /// the fit last handed to the settings, and how much voice had been
    /// heard then; a fit found and waiting to be handed over.
    fit_measuring: bool,
    fit_sent: Option<[f32; FIT_BANDS]>,
    fit_sent_at: u32,
    fit_found: Option<[f32; FIT_BANDS]>,
    /// What the strip stands at when its fit is kept: the fit and the
    /// levels found with it. And whether it is the strip's own finding that
    /// the settings have not shown back yet: until they do, they go on
    /// repeating what was kept before, and must not be taken for news.
    /// (The strip once waited for the settings to tell it what it had just
    /// found itself: a measurement ended with a jump back to the old levels
    /// and another to the new ones, and one made without being asked for
    /// was never stood at at all until something else changed.)
    kept: Option<Kept>,
    kept_own: bool,
    /// Which frames of the block were voice: the level out is measured on
    /// the same ones as the level in (measured on the room between words
    /// too, it drifted in every pause, and the voice came back louder).
    voiced_at: Vec<bool>,
    /// The live spectrum of what comes out, while the window is open (made
    /// the first time it is).
    watched: bool,
    analyser: Option<Box<super::analyser::Analyser>>,
    /// After them: body, presence, air.
    colour: [Section; 3],
    /// The level rider: the ear's weighting of the sound in (shared with the
    /// level out's measure), the level of the moment, the voice's level,
    /// how much voice it has heard, frames, and its gain.
    weights_in: [KWeight; CHANNELS],
    agc_moment: f32,
    /// The voice's level: the average of its level in dB (of its power, a
    /// cough or a knock ten times louder than the voice took the average
    /// with it, and the voice, far under it, was no longer heard as one).
    agc_power: f32,
    agc_log: f32,
    agc_heard: u32,
    agc_gain: f32,
    /// The gain the level asks for; frames since a voice was heard, and how
    /// far the gate's memory has let go since, dB.
    agc_wanted: f32,
    agc_quiet: u32,
    agc_leaked_db: f32,
    /// The step being taken: its frames so far, those of them the gate let
    /// through, and over these the sums of the power and of the short level.
    agc_step: (u32, u32, f64, f64),
    /// The two compressors, fast then slow, and the density they are set
    /// for now (gliding to the setting).
    peak: CompressorUnit,
    level: CompressorUnit,
    density: f32,
    /// The de-esser: the sound split at [`HISS_HZ`] into a low and a high
    /// part that add back up whole (a Linkwitz-Riley crossover: two
    /// Butterworth sections each), the power of the high part and of
    /// the low one (the voice), the cut it makes now, dB, and its strength as now.
    split_low: [Section; 2],
    split_high: [Section; 2],
    hiss_power: f32,
    all_power: f32,
    /// The voice's usual level, as power: quick to rise, slow to let go.
    voice_power: f32,
    hiss_cut_db: f32,
    sibilance: f32,
    tubes: [Tube; CHANNELS],
    /// The voice's level at the tube, as power (see [`TUBE_LEVEL`]), and
    /// how much of the voice it has heard, frames.
    tube_power: f32,
    tube_heard: u32,
    /// The tube's drive, how much of it is heard and the level out, as they
    /// are now (each glides to its setting over a block).
    drive: f32,
    mix: f32,
    gain_db: f32,
    deepest_db: f32,
    sounding: bool,
    /// The level out: the ear's weighting of it, its power and the level
    /// in's as heard, how much voice it has heard, frames, and the gain that
    /// keeps the one as loud as the other.
    weights_out: [KWeight; CHANNELS],
    power_in: f32,
    power_out: f32,
    hold_heard: u32,
    hold: f32,
    /// Off only in the tests of the other parts, which measure what each
    /// does to the level of a tone: the level rider stands still at no
    /// gain, and the level out is not held.
    holds: bool,
}

impl StripUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000);
        let fit_size = super::stft::frame_size(rate, FIT_FRAME_SECONDS);
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(fit_size);
        let mut unit = Self {
            rate: rate as f32,
            spec: StripSpec { gain_db: f32::NAN, ..StripSpec::default() },
            cuts: [Section::new(); 2],
            fit_fft: Arc::clone(&fft),
            fit_window: (0..fit_size).map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / fit_size as f32).cos()).collect(),
            fit_ring: vec![0.0; fit_size],
            fit_frame: vec![0.0; fit_size],
            fit_spectrum: vec![Complex::default(); fit_size / 2 + 1],
            fit_scratch: vec![Complex::default(); fft.get_scratch_len()],
            fit_bins: std::array::from_fn(|third| {
                let bin_hz = rate as f32 / fit_size as f32;
                let edge = |hz: f32| ((hz / bin_hz).round() as usize).clamp(1, fit_size / 2);
                let (low, high) = (edge(THIRD_HZ[third] * 2f32.powf(-1.0 / 6.0)), edge(THIRD_HZ[third] * 2f32.powf(1.0 / 6.0)));
                (low, high.max(low + 1))
            }),
            fit_at: 0,
            fit_since: 0,
            fit_voiced: 0,
            fit_power: [0.0; THIRDS],
            fit_heard: 0,
            fit_db: [0.0; FIT_BANDS],
            fit_filters: [Section::new(); FIT_BANDS],
            fit_measuring: false,
            fit_sent: None,
            fit_sent_at: 0,
            fit_found: None,
            kept: None,
            kept_own: false,
            voiced_at: vec![false; MOST_BLOCK],
            watched: false,
            analyser: None,
            colour: [Section::new(); 3],
            weights_in: [KWeight::new(rate as f32); CHANNELS],
            agc_moment: 0.0,
            agc_power: 0.0,
            agc_log: 0.0,
            agc_heard: 0,
            agc_gain: 1.0,
            agc_wanted: 1.0,
            agc_quiet: 0,
            agc_leaked_db: 0.0,
            agc_step: (0, 0, 0.0, 0.0),
            peak: CompressorUnit::new(rate),
            level: CompressorUnit::new(rate),
            density: f32::NAN,
            split_low: [Section::new(); 2],
            split_high: [Section::new(); 2],
            hiss_power: 0.0,
            all_power: 0.0,
            voice_power: 0.0,
            hiss_cut_db: 0.0,
            sibilance: 0.0,
            tubes: [Tube::default(); CHANNELS],
            tube_power: TUBE_LEVEL * TUBE_LEVEL,
            tube_heard: 0,
            drive: 1.0,
            mix: 0.0,
            gain_db: 0.0,
            deepest_db: 0.0,
            sounding: false,
            weights_out: [KWeight::new(rate as f32); CHANNELS],
            power_in: 0.0,
            power_out: 0.0,
            hold_heard: 0,
            hold: 1.0,
            holds: true,
        };
        unit.configure(&StripSpec::default());
        unit
    }

    fn configure(&mut self, spec: &StripSpec) {
        // Asked to measure afresh: the request newly made (it stays set
        // until the settings have taken what was found).
        let before = self.spec.sanitised();
        let asked_to_measure = spec.fit_measure && !self.spec.fit_measure;
        // The request withdrawn before it was answered: nothing is handed
        // over, and what was kept is stood at again.
        if !spec.fit_measure && self.spec.fit_measure && self.fit_measuring {
            self.fit_measuring = false;
        }
        self.spec = *spec;
        let spec = spec.sanitised();
        let settings_keep = |spec: &StripSpec| spec.fit_curve.zip(spec.fit_levels);
        if self.sounding && spec.fit > 0.0 && before.fit_mode == FitMode::Follow && spec.fit_mode == FitMode::Keep {
            // Followed until now and to be kept from now: kept as it sounds
            // at this moment, not as it was when the settings last heard of
            // it (a level from before the microphone was moved, or from
            // another day), and the settings are told.
            let enough = self.fit_heard as f32 >= FIT_MEASURE_SECONDS * self.rate;
            let now = if enough { self.measured_fit().or(spec.fit_curve) } else { spec.fit_curve };
            self.kept = now.map(|curve| (curve, self.levels_now()));
            self.kept_own = self.kept.is_some();
            self.fit_found = now;
            self.fit_sent = now.or(self.fit_sent);
        } else if settings_keep(&spec) != settings_keep(&before) || !self.kept_own {
            // What the settings keep, when they say something new or the
            // strip has nothing of its own.
            self.kept = settings_keep(&spec);
            self.kept_own = false;
        }
        let rate = f64::from(self.rate);
        let samples = (TONE_GLIDE_SECONDS * self.rate) as u32;
        let at_once = !self.sounding;
        let shape = |kind: BandKind, hz: f32, gain_db: f32, q: f32| eq::coefficients(&Band::new(kind, hz, gain_db, q), rate);
        // A fit kept from before is there from the first word.
        if at_once && let Some(curve) = spec.fit_curve {
            self.fit_db = curve.map(|db| db * spec.fit);
            self.fit_sent = Some(curve);
            for (filter, (db, third)) in self.fit_filters.iter_mut().zip(self.fit_db.iter().zip(FIT_THIRD)) {
                filter.aim(shape(BandKind::Peak, THIRD_HZ[third], *db, FIT_Q), 0, true);
            }
        }
        // Measured afresh: what was heard before is forgotten.
        if asked_to_measure || (spec.fit_mode == FitMode::Keep && self.kept.is_none() && !self.fit_measuring && self.fit_found.is_none()) {
            self.fit_power = [0.0; THIRDS];
            self.fit_heard = 0;
            self.fit_measuring = true;
        }
        // Off is a cut far below hearing rather than no filter: turned off,
        // the filter glides down, the same kind all the way (gliding into
        // another kind of filter, it rang: a click).
        let low_cut_hz = if spec.low_cut_hz > 0.0 { spec.low_cut_hz } else { LOW_CUT_OFF_HZ };
        let cuts = [
            shape(BandKind::HighPass, low_cut_hz, 0.0, std::f32::consts::FRAC_1_SQRT_2),
            shape(BandKind::Peak, MUD_HZ, -spec.clean_db, MUD_Q),
        ];
        for (section, c) in self.cuts.iter_mut().zip(cuts) {
            section.aim(c, samples, at_once);
        }
        let colour = [
            shape(BandKind::LowShelf, BODY_HZ, spec.body_db, 0.7),
            shape(BandKind::Peak, PRESENCE_HZ, spec.presence_db, PRESENCE_Q),
            shape(BandKind::HighShelf, AIR_HZ, spec.air_db, 0.7),
        ];
        for (section, c) in self.colour.iter_mut().zip(colour) {
            section.aim(c, samples, at_once);
        }
        let (low, high) = (
            shape(BandKind::LowPass, HISS_HZ, 0.0, std::f32::consts::FRAC_1_SQRT_2),
            shape(BandKind::HighPass, HISS_HZ, 0.0, std::f32::consts::FRAC_1_SQRT_2),
        );
        for section in &mut self.split_low {
            section.aim(low, 0, true);
        }
        for section in &mut self.split_high {
            section.aim(high, 0, true);
        }
        if at_once || self.density.is_nan() {
            self.set_density(spec.density);
        }
        if at_once {
            self.sibilance = spec.sibilance;
            let (drive, mix) = Self::tube(&spec);
            (self.drive, self.mix, self.gain_db) = (drive, mix, spec.gain_db);
        }
    }

    /// Take the last frame of the voice, if most of what came since the last
    /// look was voice, into the powers of the thirds.
    fn hear_fit(&mut self, learning_frames: u32) {
        let hop = self.fit_since;
        let mostly_voice = self.fit_voiced * 10 >= hop * 7;
        self.fit_since = 0;
        self.fit_voiced = 0;
        if !mostly_voice {
            return;
        }
        let size = self.fit_ring.len();
        for (n, (out, window)) in self.fit_frame.iter_mut().zip(&self.fit_window).enumerate() {
            *out = self.fit_ring[(self.fit_at + n) % size] * window;
        }
        if self.fit_fft.process_with_scratch(&mut self.fit_frame, &mut self.fit_spectrum, &mut self.fit_scratch).is_err() {
            return;
        }
        let learning = self.fit_heard < learning_frames;
        self.fit_heard = self.fit_heard.saturating_add(hop as u32);
        let seconds = if learning { FIT_LEARN_SECONDS } else { FIT_SECONDS };
        let speed = (hop as f32 / (seconds * self.rate)).min(1.0);
        for ((low, high), power) in self.fit_bins.iter().zip(&mut self.fit_power) {
            let sum: f32 = self.fit_spectrum[*low..*high].iter().map(|bin| bin.norm_sqr()).sum();
            *power = if *power == 0.0 { sum } else { *power + speed * (sum - *power) };
        }
    }

    /// What the voice heard so far asks of the fit, before the amount: in
    /// each third, how far the voice is from speech as it should be,
    /// against the middle of the voice; each band from its third and half
    /// of the two beside it, at most FIT_MOST_DB.
    fn measured_fit(&self) -> Option<[f32; FIT_BANDS]> {
        if self.fit_heard == 0 || self.fit_power.iter().any(|power| *power <= 1e-20) {
            return None;
        }
        let off: [f32; THIRDS] = std::array::from_fn(|i| SPEECH_DB[i] - 10.0 * self.fit_power[i].log10());
        let middle = off[FIT_MIDDLE].iter().sum::<f32>() / FIT_MIDDLE.len() as f32;
        let mut band = 0;
        Some(FIT_THIRD.map(|third| {
            let here = 0.25 * off[third - 1] + 0.5 * off[third] + 0.25 * off[third + 1] - middle;
            let most_lift = if band < FIT_LOW_BANDS { FIT_MOST_LOW_LIFT_DB } else { FIT_MOST_DB };
            band += 1;
            (FIT_SHARE * here).clamp(-FIT_MOST_DB, most_lift)
        }))
    }

    /// Move the fit's corrections toward what it should make now, gliding,
    /// and hand a fit worth keeping to the settings.
    fn aim_fit(&mut self, spec: &StripSpec, frames: f32) {
        let measured = self.measured_fit();
        let enough = self.fit_heard as f32 >= FIT_MEASURE_SECONDS * self.rate;
        let target = match (spec.fit_mode, spec.fit_curve) {
            // Measuring afresh, or nothing kept yet: what is heard so far.
            _ if self.fit_measuring => measured,
            (FitMode::Keep, _) => self.kept.map(|(curve, _)| curve).or(measured),
            // Following: what was kept until enough has been heard anew.
            (FitMode::Follow, Some(curve)) if !enough => Some(curve),
            (FitMode::Follow, _) => measured,
        };
        if let Some(found) = measured
            && enough
        {
            let moved = self.fit_sent.is_none_or(|sent| sent.iter().zip(&found).any(|(a, b)| (a - b).abs() > FIT_REPORT_DB));
            // The first fit as soon as there is enough to make it from.
            let due = self.fit_sent.is_none() || self.fit_heard.saturating_sub(self.fit_sent_at) as f32 >= FIT_REPORT_SECONDS * self.rate;
            if self.fit_measuring || (spec.fit_mode == FitMode::Follow && moved && due) {
                self.fit_found = Some(found);
                self.fit_sent = Some(found);
                self.fit_sent_at = self.fit_heard;
                self.fit_measuring = false;
                // To be kept: stood at from this block on.
                if spec.fit_mode == FitMode::Keep {
                    self.kept = Some((found, self.levels_now()));
                    self.kept_own = true;
                }
            }
        }
        let wanted = target.unwrap_or([0.0; FIT_BANDS]).map(|db| db * spec.fit);
        let glide = (frames / (FIT_GLIDE_SECONDS * self.rate)).min(1.0);
        let rate = f64::from(self.rate);
        let samples = frames as u32;
        for ((now, want), (filter, third)) in self.fit_db.iter_mut().zip(wanted).zip(self.fit_filters.iter_mut().zip(FIT_THIRD)) {
            *now += glide * (want - *now);
            filter.aim(eq::coefficients(&Band::new(BandKind::Peak, THIRD_HZ[third], *now, FIT_Q), rate), samples, false);
        }
    }

    /// Whether the strip stands still: the fit kept, and the levels found
    /// with it, and nothing being measured afresh.
    fn frozen(&self, spec: &StripSpec) -> bool {
        spec.fit > 0.0 && spec.fit_mode == FitMode::Keep && self.kept.is_some() && !self.fit_measuring
    }

    /// The level rider's gain and the level out's hold as they are, dB.
    fn levels_now(&self) -> [f32; 2] {
        [20.0 * self.agc_gain.max(1e-6).log10(), 20.0 * self.hold.max(1e-6).log10()]
    }

    fn set_density(&mut self, density: f32) {
        self.density = density;
        let (peak, level) = Self::compressors(density);
        self.peak.apply(&Effect::Compressor(peak));
        self.level.apply(&Effect::Compressor(level));
    }

    /// The tube's drive and mix for a setting.
    fn tube(spec: &StripSpec) -> (f32, f32) {
        (MOST_DRIVE.powf(spec.tube * spec.tube), spec.tube)
    }

    /// The fast and the slow compressor at a density.
    fn compressors(density: f32) -> (CompressorSpec, CompressorSpec) {
        let between = |(none, full): (f32, f32)| none + (full - none) * density;
        // From no density up to a fifth of it the ratios grow from none
        // (1:1, the compressors out of the way) to their own.
        let ratio = |own: f32| 1.0 + (own - 1.0) * (density / 0.2).min(1.0);
        let peak = CompressorSpec {
            threshold_db: between(PEAK_THRESHOLD_DB),
            ratio: ratio(PEAK_RATIO),
            knee_db: PEAK_KNEE_DB,
            attack_ms: PEAK_ATTACK_MS,
            release_ms: PEAK_RELEASE_MS,
            rms_ms: 0.0,
            auto_release: false,
            classic_attack: false,
            ..CompressorSpec::default()
        };
        let level = CompressorSpec {
            threshold_db: between(LEVEL_THRESHOLD_DB),
            ratio: ratio(LEVEL_RATIO),
            knee_db: LEVEL_KNEE_DB,
            attack_ms: LEVEL_ATTACK_MS,
            release_ms: LEVEL_RELEASE_MS,
            rms_ms: LEVEL_RMS_MS,
            auto_release: true,
            classic_attack: true,
            ..CompressorSpec::default()
        };
        (peak, level)
    }
}

/// A sample rounded off softly past [`CEILING_FROM`], towards full scale.
#[inline]
fn ceiling(value: f32) -> f32 {
    let size = value.abs();
    if size <= CEILING_FROM {
        return value;
    }
    let room = 1.0 - CEILING_FROM;
    (CEILING_FROM + room * ((size - CEILING_FROM) / room).tanh()).copysign(value)
}

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// The factor a one-pole smoother keeps of where it was, each sample.
fn keep(seconds: f32, rate: f32) -> f32 {
    (-1.0 / (seconds * rate).max(1e-3)).exp()
}

impl Processor for StripUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Strip(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let spec = self.spec.sanitised();
        self.sounding = true;
        let rate = self.rate;
        let frames = (stereo.len() / CHANNELS).max(1) as f32;

        // The level rider and the cuts.
        let agc_level = 10f32.powf(AGC_LEVEL_DB / 10.0);
        let gate = 10f32.powf(-AGC_GATE_DB / 10.0);
        let most = db_to_gain(AGC_MOST_DB);
        let (moment_keep, measure_keep, learn_keep, agc_glide) = (
            keep(AGC_MOMENT_SECONDS, rate),
            keep(AGC_SECONDS, rate),
            keep(AGC_LEARN_SECONDS, rate),
            1.0 - keep(AGC_GLIDE_SECONDS, rate),
        );
        let (hold_measure, hold_learn, hold_glide) = (1.0 - keep(HOLD_SECONDS, rate), 1.0 - keep(AGC_LEARN_SECONDS, rate), 1.0 - keep(HOLD_GLIDE_SECONDS, rate));
        let learning_frames = rate as u32;
        let fit_learning_frames = (FIT_LEARN_FRAMES_SECONDS * rate) as u32;
        // Kept as found, the strip follows nothing: the level rider and the
        // level out stand where they were found.
        let frozen = self.frozen(&spec);
        if let (true, Some((_, [agc_db, hold_db]))) = (frozen, self.kept) {
            self.agc_gain = db_to_gain(agc_db);
            self.hold = db_to_gain(hold_db);
        }
        let adapting = self.holds && !frozen;
        let fit_gate = 10f32.powf(-FIT_GATE_DB / 10.0);
        // What the gate compares with: the voice's level, less what it has
        // let go of since a voice was last heard.
        let gate_from = |unit: &Self| unit.agc_power * gate * 10f32.powf(-unit.agc_leaked_db / 10.0);
        let mut gate_at = gate_from(self);
        let step_frames = ((AGC_STEP_SECONDS * rate) as u32).max(1);
        for (index, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
            let heard: f32 = frame.iter().zip(&mut self.weights_in).map(|(value, weight)| weight.tick(*value).powi(2)).sum::<f32>() / CHANNELS as f32;
            self.agc_moment = heard + (self.agc_moment - heard) * moment_keep;
            let voiced = self.agc_moment > AGC_QUIETEST && self.agc_moment > gate_at;
            self.voiced_at[index.min(MOST_BLOCK - 1)] = voiced;
            self.agc_step.0 += 1;
            if adapting && voiced {
                // A voice: the gain moves toward what its level asks for.
                self.agc_step.1 += 1;
                self.agc_step.2 += f64::from(heard);
                self.agc_step.3 += f64::from(self.agc_moment);
                self.agc_gain += agc_glide * (self.agc_wanted - self.agc_gain);
                let speed = if self.hold_heard < 2 * learning_frames { hold_learn } else { hold_measure };
                self.power_in += speed * (heard - self.power_in);
            }
            // The voice's level, from the step's voice.
            if self.agc_step.0 >= step_frames {
                let (_, voice_frames, power, moment) = std::mem::take(&mut self.agc_step);
                if voice_frames > 0 {
                    if power >= AGC_SOUNDING * moment {
                        let learning = self.agc_heard < learning_frames;
                        self.agc_heard = self.agc_heard.saturating_add(voice_frames);
                        let log = ((power / f64::from(voice_frames)).max(1e-20) as f32).ln();
                        let kept = if learning { learn_keep } else { measure_keep }.powi(voice_frames as i32);
                        self.agc_log = if self.agc_power == 0.0 { log } else { log + (self.agc_log - log) * kept };
                        self.agc_power = self.agc_log.exp();
                        self.agc_wanted = (agc_level / self.agc_power.max(1e-20)).sqrt().clamp(1.0 / most, most);
                    }
                    self.agc_quiet = 0;
                    self.agc_leaked_db = 0.0;
                } else if adapting && self.agc_power > 0.0 {
                    self.agc_quiet = self.agc_quiet.saturating_add(step_frames);
                    if self.agc_quiet as f32 > AGC_LOST_SECONDS * rate {
                        self.agc_leaked_db = (self.agc_leaked_db + AGC_LEAK_DB_PER_SECOND * step_frames as f32 / rate).min(AGC_MOST_LEAK_DB);
                    }
                }
                gate_at = gate_from(self);
            }
            let mut sound = [f64::from(frame[0] * self.agc_gain), f64::from(frame[1] * self.agc_gain)];
            // The fit hears the voice through its transform, before the cuts
            // the user set (heard after them, it took a low cut for a
            // microphone short of lows and lifted them back).
            self.fit_ring[self.fit_at] = (0.5 * (sound[0] + sound[1])) as f32;
            self.fit_at = (self.fit_at + 1) % self.fit_ring.len();
            self.fit_since += 1;
            self.fit_voiced += usize::from(voiced && self.agc_moment > self.agc_power * fit_gate);
            if self.fit_since * 2 >= self.fit_ring.len() {
                self.hear_fit(fit_learning_frames);
            }
            for section in &mut self.cuts {
                section.run(&mut sound);
            }
            for section in &mut self.fit_filters {
                section.run(&mut sound);
            }
            frame[0] = sound[0] as f32;
            frame[1] = sound[1] as f32;
        }
        self.aim_fit(&spec, frames);

        // The fast compressor, then the slow one.
        if self.density != spec.density {
            let most = frames / (DENSITY_GLIDE_SECONDS * rate);
            let density = self.density + (spec.density - self.density).clamp(-most, most);
            self.set_density(density);
        }
        self.peak.run(stereo);
        self.level.run(stereo);
        self.deepest_db = self.deepest_db.max(self.peak.reduction_db() + self.level.reduction_db());

        // The de-esser, the colour, the tube and the level out.
        let step = |from: f32, to: f32| (to - from) / frames;
        let sibilance_step = step(self.sibilance, spec.sibilance);
        let (drive_to, mix_to) = Self::tube(&spec);
        let (drive_step, mix_step, gain_step) = (step(self.drive, drive_to), step(self.mix, mix_to), step(self.gain_db, spec.gain_db));
        let (hiss_power_keep, hiss_attack, hiss_release) =
            (keep(HISS_POWER_SECONDS, rate), keep(HISS_ATTACK_SECONDS, rate), keep(HISS_RELEASE_SECONDS, rate));
        let voice_keep = keep(VOICE_LEVEL_SECONDS, rate);
        let hiss_heard = 10f32.powf(-HISS_HEARD_DB / 10.0);
        let dc_pole = f64::from((-std::f32::consts::TAU * TUBE_DC_HZ / rate).exp());
        let (tube_rise, tube_fall) = (keep(TUBE_LEVEL_SECONDS.0, rate), keep(TUBE_LEVEL_SECONDS.1, rate));
        let hold_most = db_to_gain(HOLD_MOST_DB);
        for (index, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
            self.sibilance += sibilance_step;
            self.drive += drive_step;
            self.mix += mix_step;
            self.gain_db += gain_step;
            let mut sound = [f64::from(frame[0]), f64::from(frame[1])];

            // The de-esser: when the part above HISS_HZ comes near the
            // level of everything (an "s", a "sh"), that part is turned
            // down. The sound always goes through the split, so that
            // turning it on and off moves nothing else.
            let (mut low, mut high) = (sound, sound);
            for section in &mut self.split_low {
                section.run(&mut low);
            }
            for section in &mut self.split_high {
                section.run(&mut high);
            }
            let hiss = (high[0] * high[0]).max(high[1] * high[1]) as f32;
            let all = (low[0] * low[0]).max(low[1] * low[1]) as f32;
            self.hiss_power = hiss + (self.hiss_power - hiss) * hiss_power_keep;
            self.all_power = all + (self.all_power - all) * hiss_power_keep;
            let whole = self.hiss_power + self.all_power;
            self.voice_power = if whole > self.voice_power { whole } else { whole + (self.voice_power - whole) * voice_keep };
            let heard = whole > self.voice_power * hiss_heard;
            let wanted = if self.voice_power > HISS_QUIETEST && self.sibilance > 0.0 && heard {
                let to_rest_db = 10.0 * (self.hiss_power.max(1e-20) / self.all_power.max(1e-20)).log10();
                ((to_rest_db + HISS_FROM_DB) * self.sibilance).clamp(0.0, MOST_HISS_CUT_DB)
            } else {
                0.0
            };
            let toward = if wanted > self.hiss_cut_db { hiss_attack } else { hiss_release };
            self.hiss_cut_db = wanted + (self.hiss_cut_db - wanted) * toward;
            let kept = f64::from(db_to_gain(-self.hiss_cut_db));
            for ((value, low), high) in sound.iter_mut().zip(low).zip(high) {
                *value = low + high * kept;
            }

            // The colour.
            for section in &mut self.colour {
                section.run(&mut sound);
            }

            // The tube, small sounds kept at their level. The sound goes
            // through it even with none of it heard: its filters turn the
            // phase a little, and going round them as the tube is turned
            // off would be a jump, a click.
            let square = (sound[0] * sound[0]).max(sound[1] * sound[1]) as f32;
            if square > TUBE_QUIETEST {
                let learning = self.tube_heard < rate as u32;
                self.tube_heard = self.tube_heard.saturating_add(1);
                let keep = if square > self.tube_power || learning { tube_rise } else { tube_fall };
                self.tube_power = square + (self.tube_power - square) * keep;
            }
            let lift = f64::from((TUBE_LEVEL / self.tube_power.sqrt()).clamp(TUBE_LIFT.0, TUBE_LIFT.1));
            let drive = f64::from(self.drive);
            let dc = (f64::from(TUBE_BIAS) * drive).tanh();
            let scale = 1.0 / (drive * (1.0 - dc * dc));
            for (value, tube) in sound.iter_mut().zip(&mut self.tubes) {
                *value = tube.run(*value, lift, drive, dc, scale, f64::from(self.mix), dc_pole);
            }

            // The level out, as heard, kept as loud as the level in.
            let heard: f32 = sound.iter().zip(&mut self.weights_out).map(|(value, weight)| weight.tick(*value as f32).powi(2)).sum::<f32>() / CHANNELS as f32;
            if adapting && self.voiced_at[index.min(MOST_BLOCK - 1)] && self.power_in > 0.0 {
                let learning = self.hold_heard < 2 * learning_frames;
                self.hold_heard = self.hold_heard.saturating_add(1);
                let speed = if learning { hold_learn } else { hold_measure };
                self.power_out += speed * (heard - self.power_out);
                if self.power_out > 0.0 {
                    let wanted = (self.power_in / self.power_out).sqrt().clamp(1.0 / hold_most, hold_most);
                    let glide = if learning { hold_learn } else { hold_glide };
                    self.hold += glide * (wanted - self.hold);
                }
            }
            let out = f64::from(if self.holds { self.hold } else { 1.0 } * db_to_gain(self.gain_db));
            frame[0] = ceiling((sound[0] * out) as f32);
            frame[1] = ceiling((sound[1] * out) as f32);
        }
        self.sibilance = spec.sibilance;
        (self.drive, self.mix, self.gain_db) = (drive_to, mix_to, spec.gain_db);
        self.flush();
        if self.watched
            && let Some(analyser) = &mut self.analyser
        {
            analyser.push(stereo);
        }
    }

    fn clear(&mut self) {
        for section in self.cuts.iter_mut().chain(&mut self.colour).chain(&mut self.split_low).chain(&mut self.split_high).chain(&mut self.fit_filters) {
            section.state = [[0.0; 2]; CHANNELS];
        }
        self.fit_ring.fill(0.0);
        self.fit_at = 0;
        self.fit_since = 0;
        self.fit_voiced = 0;
        self.fit_power = [0.0; THIRDS];
        self.fit_heard = 0;
        for weight in self.weights_in.iter_mut().chain(&mut self.weights_out) {
            weight.clear();
        }
        self.agc_moment = 0.0;
        self.agc_power = 0.0;
        self.agc_log = 0.0;
        self.agc_heard = 0;
        self.agc_gain = 1.0;
        self.agc_wanted = 1.0;
        self.agc_quiet = 0;
        self.agc_leaked_db = 0.0;
        self.agc_step = (0, 0, 0.0, 0.0);
        self.fit_sent_at = 0;
        self.peak.clear();
        self.level.clear();
        self.hiss_power = 0.0;
        self.all_power = 0.0;
        self.voice_power = 0.0;
        self.hiss_cut_db = 0.0;
        self.tubes = [Tube::default(); CHANNELS];
        self.tube_power = TUBE_LEVEL * TUBE_LEVEL;
        self.tube_heard = 0;
        self.deepest_db = 0.0;
        self.power_in = 0.0;
        self.power_out = 0.0;
        self.hold_heard = 0;
        self.hold = 1.0;
    }

    fn reduction_db(&mut self) -> f32 {
        std::mem::take(&mut self.deepest_db)
    }

    fn watch(&mut self, on: bool) {
        self.watched = on;
        if on && self.analyser.is_none() {
            self.analyser = Some(Box::new(super::analyser::Analyser::new(self.rate as u32)));
        }
    }

    fn spectrum(&mut self) -> Option<&[f32; super::analyser::SPECTRUM_BANDS]> {
        self.analyser.as_mut()?.take()
    }

    /// A fit found, to be kept in the settings for the next start.
    fn has_finding(&self) -> bool {
        self.fit_found.is_some()
    }

    /// The fit's bands, then the level rider's gain and the level out's
    /// hold, dB. (Thirteen numbers in a list made here, on the audio
    /// thread: when a fit is asked for, or at most every half minute while
    /// a followed one moves; the settings are a list by their nature.)
    fn finding(&mut self) -> Option<Vec<f32>> {
        // Kept: the levels it was kept with (a block may have passed).
        let levels = match self.kept {
            Some((_, levels)) if self.kept_own => levels,
            _ => self.levels_now(),
        };
        self.fit_found.take().map(|curve| curve.iter().chain(&levels).copied().collect())
    }
}

impl StripUnit {
    /// Let decaying values reach exact zero, so that silence costs nothing.
    fn flush(&mut self) {
        for section in self.cuts.iter_mut().chain(&mut self.colour).chain(&mut self.split_low).chain(&mut self.split_high).chain(&mut self.fit_filters) {
            section.flush();
        }
        for weight in self.weights_in.iter_mut().chain(&mut self.weights_out) {
            weight.flush();
        }
        if self.all_power < 1e-20 {
            self.all_power = 0.0;
            self.hiss_power = 0.0;
        }
        if self.voice_power < 1e-20 {
            self.voice_power = 0.0;
        }
        if self.agc_moment < 1e-30 {
            self.agc_moment = 0.0;
        }
        for tube in &mut self.tubes {
            tube.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f32, amplitude: f32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .flat_map(|n| {
                let v = amplitude * (std::f32::consts::TAU * hz * n as f32 / rate as f32).sin();
                [v, v]
            })
            .collect()
    }

    fn run(spec: StripSpec, input: &[f32]) -> Vec<f32> {
        let mut unit = StripUnit::new(48_000);
        unit.holds = false;
        unit.apply(&Effect::Strip(spec));
        let mut audio = input.to_vec();
        for block in audio.chunks_mut(480 * CHANNELS) {
            unit.run(block);
        }
        audio
    }

    /// The level of a tone in `audio` (left), over its second half.
    fn level_of(audio: &[f32], rate: u32, hz: f32) -> f32 {
        let left: Vec<f32> = audio.iter().step_by(2).copied().collect();
        let part = &left[left.len() / 2..];
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (n, v) in part.iter().enumerate() {
            let a = std::f64::consts::TAU * f64::from(hz) * n as f64 / f64::from(rate);
            re += f64::from(*v) * a.cos();
            im += f64::from(*v) * a.sin();
        }
        (2.0 * (re * re + im * im).sqrt() / part.len() as f64) as f32
    }

    #[test]
    fn all_off_it_leaves_the_sound_as_it_was() {
        let flat = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        for hz in [100.0f32, 1000.0, 8000.0] {
            let out = run(flat, &sine(48_000, hz, 0.3, 0.5));
            let level = level_of(&out, 48_000, hz);
            assert!((level / 0.3 - 1.0).abs() < 0.01, "{hz} Hz: {level}");
        }
    }

    #[test]
    fn the_voicing_lifts_and_cuts_where_it_says() {
        let rate = 48_000;
        let spec = StripSpec { low_cut_hz: 0.0, body_db: 6.0, clean_db: 6.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: -6.0, air_db: 6.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        for (hz, wanted_db) in [(60.0f32, 6.0f32), (320.0, -6.0), (4000.0, -6.0), (18000.0, 6.0)] {
            let level = level_of(&run(spec, &sine(rate, hz, 0.1, 0.5)), rate, hz);
            let db = 20.0 * (level / 0.1).log10();
            assert!((db - wanted_db).abs() < 1.5, "{hz} Hz: {db:+.1} dB, wanted {wanted_db:+.1}");
        }
    }

    #[test]
    fn the_tube_adds_even_harmonics_gently_and_keeps_the_level() {
        let rate = 48_000;
        let tone = sine(rate, 220.0, 0.25, 0.5);
        let clean = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        let mut distortion = Vec::new();
        for tube in [0.15f32, 0.5, 1.0] {
            let out = run(StripSpec { tube, ..clean }, &tone);
            let first = level_of(&out, rate, 220.0);
            let second = level_of(&out, rate, 440.0);
            let third = level_of(&out, rate, 660.0);
            assert!((first / 0.25 - 1.0).abs() < 0.1, "tube {tube}: level {first}");
            assert!(second > third, "tube {tube}: the second harmonic {second} under the third {third}");
            distortion.push(second / first);
        }
        // More drive, more harmonics: next to none at the least, a touch
        // through the middle, plainly heard at full.
        assert!(distortion[0] < 0.002, "{distortion:?}");
        assert!(distortion[0] < distortion[1] && distortion[1] < distortion[2], "{distortion:?}");
        assert!(distortion[2] > 0.03 && distortion[2] < 0.15, "{distortion:?}");
    }

    #[test]
    fn the_tube_bends_a_quiet_microphone_as_much_as_a_loud_one() {
        let rate = 48_000;
        let spec = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 1.0, density: 0.0, gain_db: 0.0 };
        let share = |level: f32| {
            let out = run(spec, &sine(rate, 220.0, level, 4.0));
            level_of(&out, rate, 440.0) / level_of(&out, rate, 220.0)
        };
        let (quiet, loud) = (share(0.01), share(0.5));
        assert!((quiet / loud - 1.0).abs() < 0.15, "a quiet microphone {quiet}, a loud one {loud}");
    }

    #[test]
    fn density_evens_loud_and_quiet_syllables() {
        // Loud and quiet in turn, 200 ms each, 12 dB apart: syllables.
        let rate = 48_000;
        let input: Vec<f32> = (0..rate as usize * 4)
            .flat_map(|n| {
                let loud = (n / (rate as usize / 5)).is_multiple_of(2);
                let v = if loud { 0.5 } else { 0.125 } * (std::f32::consts::TAU * 300.0 * n as f32 / rate as f32).sin();
                [v, v]
            })
            .collect();
        let off = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        // Over the last two seconds: how far the loud parts and the quiet
        // ones are apart, 20 ms in from each edge, and how loud the voice
        // is as a whole (the middle of the two, in dB, as the ear takes
        // speech).
        let measure = |audio: &[f32]| {
            let part = rate as usize / 5;
            let (mut loud, mut quiet) = ((0.0f64, 0usize), (0.0f64, 0usize));
            for n in rate as usize * 2..rate as usize * 4 {
                let at = n % part;
                if at < rate as usize / 50 || at > part - rate as usize / 50 {
                    continue;
                }
                let v = f64::from(audio[n * 2]).powi(2);
                let sum = if (n / part).is_multiple_of(2) { &mut loud } else { &mut quiet };
                sum.0 += v;
                sum.1 += 1;
            }
            let db = |sum: (f64, usize)| 10.0 * (sum.0 / sum.1 as f64).log10();
            (db(loud) - db(quiet), 0.5 * (db(loud) + db(quiet)))
        };
        let (before, level_before) = measure(&run(off, &input));
        let (after, level_after) = measure(&run(StripSpec { density: 0.8, ..off }, &input));
        assert!((before - 12.04).abs() < 0.3, "{before}");
        assert!(after < before - 4.0, "loud and quiet {after:.1} dB apart, were {before:.1}");
        // Turned down here: the level out is held in the whole strip (see
        // every_character_keeps_the_voice_as_loud_as_it_came).
        assert!(level_after < level_before, "the voice {level_after:.1} dB, was {level_before:.1}");
    }

    #[test]
    fn the_low_cut_takes_the_boom_and_leaves_the_voice() {
        let rate = 48_000;
        let flat = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        let cut = StripSpec { low_cut_hz: 90.0, ..flat };
        let db = |hz: f32| 20.0 * (level_of(&run(cut, &sine(rate, hz, 0.2, 0.5)), rate, hz) / 0.2).log10();
        assert!(db(40.0) < -10.0, "40 Hz: {:.1} dB", db(40.0));
        assert!(db(300.0) > -0.6, "300 Hz: {:.1} dB", db(300.0));
    }

    #[test]
    fn the_hiss_of_an_s_is_turned_down_and_a_vowel_left_alone() {
        // A vowel (a low tone with some harmonics), then an "s" (noise from
        // 5 to 10 kHz), each on its own.
        let rate = 48_000;
        let flat = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        let vowel: Vec<f32> = (0..rate as usize / 2)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let v = 0.3 * (std::f32::consts::TAU * 180.0 * t).sin() + 0.1 * (std::f32::consts::TAU * 900.0 * t).sin() + 0.02 * (std::f32::consts::TAU * 3000.0 * t).sin();
                [v, v]
            })
            .collect();
        let mut seed = 7u32;
        let mut band = super::Section::new();
        band.aim(eq::coefficients(&Band::new(BandKind::BandPass, 7000.0, 0.0, 1.0), f64::from(rate)), 0, true);
        let hiss: Vec<f32> = (0..rate as usize / 2)
            .flat_map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let mut v = [f64::from(seed as f32 / u32::MAX as f32 - 0.5); 2];
                band.run(&mut v);
                [v[0] as f32 * 0.6, v[1] as f32 * 0.6]
            })
            .collect();
        let power = |audio: &[f32]| audio[audio.len() / 2..].iter().map(|v| v * v).sum::<f32>();
        let change = |input: &[f32]| 10.0 * (power(&run(StripSpec { sibilance: 1.0, ..flat }, input)) / power(&run(flat, input))).log10();
        let (on_hiss, on_vowel) = (change(&hiss), change(&vowel));
        assert!(on_hiss < -6.0, "the s: {on_hiss:.1} dB");
        assert!(on_vowel > -0.3, "the vowel: {on_vowel:.1} dB");
    }

    #[test]
    fn every_preset_is_read_back_as_itself() {
        for preset in StripPreset::ALL {
            assert_eq!(preset.spec().preset(), Some(preset));
            assert_eq!(preset.spec().sanitised(), preset.spec());
        }
        assert_eq!(StripSpec::default().preset(), Some(StripPreset::Plain));
    }

    #[test]
    fn every_character_keeps_the_voice_as_loud_as_it_came() {
        // A voice-like sound: a buzz at 140 Hz with a vowel's ringing, loud
        // and quiet syllables in turn, and a hiss now and then.
        let rate = 48_000u32;
        let mut seed = 5u32;
        let input: Vec<f32> = (0..rate as usize * 8)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let syllable = if ((t * 4.0) as u32).is_multiple_of(2) { 0.2 } else { 0.06 };
                let mut v = 0.0;
                for k in 1..40 {
                    let f = 140.0 * k as f32;
                    let ring = 1.0 + 3.0 * (-((f - 700.0) / 250.0).powi(2)).exp() + 2.0 * (-((f - 2500.0) / 500.0).powi(2)).exp();
                    v += ring / k as f32 * (std::f32::consts::TAU * f * t).sin();
                }
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let hiss = if ((t * 1.5) as u32).is_multiple_of(3) { 0.05 * ((seed >> 8) as f32 / 8388608.0 - 1.0) } else { 0.0 };
                let s = syllable * 0.15 * v + hiss;
                [s, s]
            })
            .collect();
        let heard = |audio: &[f32]| {
            let mut weights = [super::super::k_weight::KWeight::new(rate as f32); 2];
            let tail = &audio[audio.len() / 2..];
            let power: f64 = tail.chunks_exact(2).map(|f| f64::from(weights[0].tick(f[0]).powi(2) + weights[1].tick(f[1]).powi(2))).sum();
            10.0 * (power / (tail.len() / 2) as f64).log10()
        };
        for preset in StripPreset::ALL {
            let mut unit = StripUnit::new(rate);
            unit.apply(&Effect::Strip(preset.spec()));
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            let difference = heard(&audio) - heard(&input);
            assert!(difference.abs() < 1.0, "{preset:?}: {difference:+.1} dB as heard");
        }
    }

    #[test]
    fn the_fit_evens_out_a_boxy_microphone() {
        // A voice-like buzz whose pitch wanders between 90 and 200 Hz (so
        // its harmonics fill every band, as speech does over a while),
        // falling as speech does, through two microphones: one even, one
        // that lifts 450 Hz by 8 dB (a small capsule close up in a small
        // room). Fitted, the two should come out much closer.
        let rate = 48_000u32;
        let voice = |box_db: f32| {
            let mut boxy = Section::new();
            boxy.aim(eq::coefficients(&Band::new(BandKind::Peak, 450.0, box_db, 0.9), f64::from(rate)), 0, true);
            let mut phase = 0.0f64;
            (0..rate as usize * 12)
                .flat_map(|n| {
                    let t = n as f64 / f64::from(rate);
                    let pitch = 145.0 + 55.0 * (std::f64::consts::TAU * 0.37 * t).sin();
                    phase = (phase + pitch / f64::from(rate)).fract();
                    let v: f64 = (1..80).filter(|k| pitch * f64::from(*k) < 16_000.0).map(|k| (std::f64::consts::TAU * phase * f64::from(k)).sin() / f64::from(k).powf(0.8)).sum();
                    let mut frame = [0.03 * v; 2];
                    boxy.run(&mut frame);
                    [frame[0] as f32, frame[1] as f32]
                })
                .collect::<Vec<f32>>()
        };
        let (even, boxy) = (voice(0.0), voice(8.0));
        let flat = StripSpec { low_cut_hz: 0.0, body_db: 0.0, clean_db: 0.0, fit: 0.0, fit_mode: FitMode::Follow, fit_curve: None, fit_levels: None, fit_measure: false, presence_db: 0.0, air_db: 0.0, sibilance: 0.0, tube: 0.0, density: 0.0, gain_db: 0.0 };
        // The box against the middle of the voice, dB: the power around
        // 450 Hz against that around 1.2 kHz, over the last half.
        let boxiness = |spec: StripSpec, input: &[f32]| {
            let out = run(spec, input);
            let band = |hz: f32| {
                let mut filter = Section::new();
                filter.aim(eq::coefficients(&Band::new(BandKind::BandPass, hz, 0.0, 2.0), f64::from(rate)), 0, true);
                let mut power = 0.0f64;
                for (n, frame) in out.chunks_exact(2).enumerate() {
                    let mut v = [f64::from(frame[0]); 2];
                    filter.run(&mut v);
                    if n > out.len() / 4 {
                        power += v[0] * v[0];
                    }
                }
                power
            };
            10.0 * (band(450.0) / band(1200.0)).log10()
        };
        let fitted = StripSpec { fit: 1.0, ..flat };
        let before = boxiness(flat, &boxy) - boxiness(flat, &even);
        let after = boxiness(fitted, &boxy) - boxiness(fitted, &even);
        assert!(after < before - 3.0, "the boxy microphone {after:.1} dB over the even one, was {before:.1}");
    }

    /// A voice-like buzz with a wandering pitch, `seconds` long.
    fn wandering_voice(rate: u32, seconds: f32) -> Vec<f32> {
        let mut phase = 0.0f64;
        (0..(rate as f32 * seconds) as usize)
            .flat_map(|n| {
                let t = n as f64 / f64::from(rate);
                let pitch = 145.0 + 55.0 * (std::f64::consts::TAU * 0.37 * t).sin();
                phase = (phase + pitch / f64::from(rate)).fract();
                let v: f64 = (1..80).filter(|k| pitch * f64::from(*k) < 16_000.0).map(|k| (std::f64::consts::TAU * phase * f64::from(k)).sin() / f64::from(k).powf(0.8)).sum();
                [(0.03 * v) as f32; 2]
            })
            .collect()
    }

    #[test]
    fn a_kept_fit_is_there_from_the_start_and_a_found_one_is_handed_over() {
        let rate = 48_000u32;
        let voice = wandering_voice(rate, 13.0);
        let spec = StripSpec { fit_mode: FitMode::Keep, ..StripPreset::Plain.spec() };
        // Kept, with nothing kept yet: measured over some ten seconds of
        // voice, then handed over once.
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(spec));
        let mut audio = voice.clone();
        let mut found = None;
        for block in audio.chunks_mut(480 * CHANNELS) {
            unit.run(block);
            if unit.has_finding() {
                assert!(found.is_none(), "handed over twice");
                found = unit.finding();
            }
        }
        let found = found.expect("no fit handed over");
        let curve: [f32; FIT_BANDS] = found[..FIT_BANDS].try_into().unwrap();
        let levels: [f32; 2] = found[FIT_BANDS..].try_into().unwrap();
        assert!(curve.iter().any(|db| db.abs() > 0.5), "{curve:?}");
        // Started again with it kept: the correction is made from the first
        // block, and nothing new is handed over.
        let mut again = StripUnit::new(rate);
        // With the levels found, the strip stands still: the level rider and
        // the level out where they were found, whatever is heard.
        again.apply(&Effect::Strip(StripSpec { fit_curve: Some(curve), fit_levels: Some(levels), ..spec }));
        let mut first = voice[..480 * CHANNELS].to_vec();
        again.run(&mut first);
        for (made, kept) in again.fit_db.iter().zip(curve) {
            assert!((made - kept).abs() < 0.01, "{:?} against {curve:?}", again.fit_db);
        }
        let mut rest: Vec<f32> = voice.iter().map(|v| v * 0.2).collect();
        for block in rest.chunks_mut(480 * CHANNELS) {
            again.run(block);
            assert!(!again.has_finding());
        }
        assert!((20.0 * again.agc_gain.log10() - levels[0]).abs() < 0.01 && (20.0 * again.hold.log10() - levels[1]).abs() < 0.01);
        // Asked to measure afresh: handed over again.
        again.apply(&Effect::Strip(StripSpec { fit_curve: Some(curve), fit_levels: Some(levels), fit_measure: true, ..spec }));
        let mut audio = voice.clone();
        let mut handed = false;
        for block in audio.chunks_mut(480 * CHANNELS) {
            again.run(block);
            handed |= again.finding().is_some();
        }
        assert!(handed, "not measured afresh");
    }

    #[test]
    fn a_knock_does_not_make_it_lose_the_voice() {
        // A quiet voice, a knock thirty decibels over it for a third of a
        // second, the voice again: it is still heard as a voice (the knock
        // took the level it compares with so far up that it was not).
        let rate = 48_000u32;
        let mut voice = wandering_voice(rate, 12.0);
        for v in &mut voice {
            *v *= 0.1;
        }
        let from = rate as usize * 2 * 5;
        let mut seed = 3u32;
        for v in &mut voice[from..from + rate as usize * 2 / 3] {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = 0.3 * ((seed >> 8) as f32 / 8_388_608.0 - 1.0);
        }
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(StripSpec::default()));
        let mut heard_after = 0;
        for (n, block) in voice.chunks_mut(480 * CHANNELS).enumerate() {
            unit.run(block);
            if n > 800 {
                heard_after += usize::from(unit.voiced_at[..480].iter().any(|voiced| *voiced));
            }
        }
        assert!(heard_after > 300, "a voice in {heard_after} of 400 blocks after the knock");
    }

    #[test]
    fn the_fit_does_not_undo_the_low_cut() {
        // The lowest band's correction is the same whether the user cuts
        // the low end or not: the fit hears the voice before the cuts.
        let rate = 48_000u32;
        let voice = wandering_voice(rate, 12.0);
        let lowest = |low_cut_hz: f32| {
            let mut unit = StripUnit::new(rate);
            unit.apply(&Effect::Strip(StripSpec { low_cut_hz, ..StripSpec::default() }));
            let mut audio = voice.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            unit.fit_db[0]
        };
        let (open, cut) = (lowest(0.0), lowest(200.0));
        assert!((open - cut).abs() < 0.5, "{open:.1} dB with no cut, {cut:.1} dB with one");
    }

    /// Words with pauses between them: `voice` let through for the first
    /// `said` seconds of every `every`, and `between` in its place the rest
    /// of the time.
    fn words(voice: &[f32], rate: u32, said: f32, every: f32, mut between: impl FnMut(usize) -> f32) -> Vec<f32> {
        voice
            .chunks_exact(CHANNELS)
            .enumerate()
            .flat_map(|(n, frame)| {
                let t = n as f32 / rate as f32;
                // Soft edges, 10 ms: a voice does not start at full level.
                let within = t % every;
                let edge = (within / 0.01).min((said - within) / 0.01).clamp(0.0, 1.0);
                let quiet = between(n);
                [frame[0] * edge + quiet * (1.0 - edge), frame[1] * edge + quiet * (1.0 - edge)]
            })
            .collect()
    }

    /// The level rider's gain, dB, after `audio` in blocks of `frames`.
    fn rider_after(audio: &[f32], rate: u32, frames: usize) -> f32 {
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(StripSpec::default()));
        let mut audio = audio.to_vec();
        for block in audio.chunks_mut(frames * CHANNELS) {
            unit.run(block);
        }
        20.0 * unit.agc_gain.log10()
    }

    #[test]
    fn the_level_is_the_voices_whatever_lies_between_the_words() {
        // The same voice said without a pause, in words with the room
        // between them, and in words with nothing at all between them (a
        // gate before the strip, a program's sound): the gain it is given
        // is the same. (The stretch after each word, still let through by
        // the gate, was averaged in with it: the quieter the room, the
        // lower the level was taken to be, and with silence the gain stood
        // at its limit.)
        let rate = 48_000u32;
        let voice: Vec<f32> = wandering_voice(rate, 24.0).iter().map(|v| v * 0.3).collect();
        let mut seed = 5u32;
        let mut room = |level: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            level * ((seed >> 8) as f32 / 8_388_608.0 - 1.0)
        };
        let without_a_pause = rider_after(&voice, rate, 480);
        let in_a_room = rider_after(&words(&voice, rate, 0.35, 0.6, |_| room(3e-4)), rate, 480);
        let in_silence = words(&voice, rate, 0.35, 0.6, |_| 0.0);
        let with_silence = rider_after(&in_silence, rate, 480);
        assert!((in_a_room - without_a_pause).abs() < 2.0, "{in_a_room:+.1} dB with the room between the words, {without_a_pause:+.1} dB without a pause");
        assert!((with_silence - without_a_pause).abs() < 2.0, "{with_silence:+.1} dB with silence between the words, {without_a_pause:+.1} dB without a pause");
        // And whatever the length of the blocks it comes in.
        for frames in [64, 128, 441, 2048, 4800] {
            let other = rider_after(&in_silence, rate, frames);
            assert!((other - with_silence).abs() < 0.5, "{other:+.1} dB in blocks of {frames}, {with_silence:+.1} dB in blocks of 480");
        }
    }

    /// Run `audio` through `unit`, giving the finding it hands over, if any.
    fn run_for_finding(unit: &mut StripUnit, audio: &[f32]) -> Option<Vec<f32>> {
        let mut audio = audio.to_vec();
        let mut found = None;
        for block in audio.chunks_mut(480 * CHANNELS) {
            unit.run(block);
            if unit.has_finding() {
                found = unit.finding();
            }
        }
        found
    }

    #[test]
    fn a_fit_to_be_kept_is_stood_at_as_soon_as_it_is_found() {
        // Kept with nothing kept yet: the strip measures by itself, and
        // from then on stands still, though the settings have not yet said
        // the fit back to it (they did only when something else changed,
        // and until then the strip went on riding the level).
        let rate = 48_000u32;
        let voice = wandering_voice(rate, 13.0);
        let spec = StripSpec { fit_mode: FitMode::Keep, ..StripPreset::Plain.spec() };
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(spec));
        let found = run_for_finding(&mut unit, &voice).expect("no fit handed over");
        let levels: [f32; 2] = found[FIT_BANDS..].try_into().unwrap();
        let quieter: Vec<f32> = voice.iter().map(|v| v * 0.2).collect();
        assert!(run_for_finding(&mut unit, &quieter).is_none());
        assert!((20.0 * unit.agc_gain.log10() - levels[0]).abs() < 0.01, "the gain moved from {:+.1} dB to {:+.1} dB", levels[0], 20.0 * unit.agc_gain.log10());
        // Settings that change something else, still without the fit, do
        // not take it away.
        unit.apply(&Effect::Strip(StripSpec { gain_db: 1.0, ..spec }));
        assert!(run_for_finding(&mut unit, &quieter).is_none());
        assert!((20.0 * unit.agc_gain.log10() - levels[0]).abs() < 0.01);
        // The settings come with the fit: nothing changes.
        let curve: [f32; FIT_BANDS] = found[..FIT_BANDS].try_into().unwrap();
        let kept = StripSpec { fit_curve: Some(curve), fit_levels: Some(levels), gain_db: 1.0, ..spec };
        unit.apply(&Effect::Strip(kept));
        assert!(run_for_finding(&mut unit, &quieter).is_none());
        assert!((20.0 * unit.agc_gain.log10() - levels[0]).abs() < 0.01);
        // And with other levels (another profile chosen): those are taken.
        unit.apply(&Effect::Strip(StripSpec { fit_levels: Some([3.0, -2.0]), ..kept }));
        run_for_finding(&mut unit, &quieter[..rate as usize]);
        assert!((20.0 * unit.agc_gain.log10() - 3.0).abs() < 0.01);
    }

    #[test]
    fn measured_again_it_goes_from_the_old_levels_to_the_new_without_a_jump_back() {
        // Kept at one level; the voice is now five times quieter and it is
        // measured again. When the measurement ends, the settings still say
        // the old levels for a moment: the strip must not jump back to them.
        let rate = 48_000u32;
        let voice: Vec<f32> = wandering_voice(rate, 13.0).iter().map(|v| v * 0.2).collect();
        let kept = StripSpec { fit_mode: FitMode::Keep, fit_curve: Some([0.0; FIT_BANDS]), fit_levels: Some([0.0, 0.0]), ..StripPreset::Plain.spec() };
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(kept));
        unit.apply(&Effect::Strip(StripSpec { fit_measure: true, ..kept }));
        let mut audio = voice.clone();
        let mut at_the_end = None;
        for block in audio.chunks_mut(480 * CHANNELS) {
            unit.run(block);
            if at_the_end.is_none() && unit.has_finding() {
                at_the_end = Some(20.0 * unit.agc_gain.log10());
            } else if let Some(found) = at_the_end {
                // The blocks after it, the settings unchanged.
                let now = 20.0 * unit.agc_gain.log10();
                assert!((now - found).abs() < 0.01, "found at {found:+.1} dB, then {now:+.1} dB");
            }
        }
        let found = at_the_end.expect("not measured");
        assert!(found > 6.0, "a voice five times quieter was given {found:+.1} dB");
    }

    #[test]
    fn a_measurement_called_off_hands_nothing_over() {
        let rate = 48_000u32;
        let voice = wandering_voice(rate, 13.0);
        let kept = StripSpec { fit_mode: FitMode::Keep, fit_curve: Some([1.0; FIT_BANDS]), fit_levels: Some([2.0, -1.0]), ..StripPreset::Plain.spec() };
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(kept));
        unit.apply(&Effect::Strip(StripSpec { fit_measure: true, ..kept }));
        assert!(run_for_finding(&mut unit, &voice[..rate as usize * 2 * 3]).is_none());
        // Called off after three seconds: what was kept is stood at again.
        unit.apply(&Effect::Strip(kept));
        assert!(run_for_finding(&mut unit, &voice).is_none(), "a measurement called off was handed over");
        assert!((20.0 * unit.agc_gain.log10() - 2.0).abs() < 0.01);
    }

    #[test]
    fn followed_and_then_kept_it_is_kept_as_it_sounds_now() {
        // Followed, with levels in the settings from some earlier day, then
        // set to be kept: it stands at the levels of this moment and hands
        // them over, not at the old ones (the voice jumped to them).
        let rate = 48_000u32;
        let voice = wandering_voice(rate, 13.0);
        let followed = StripSpec { fit_mode: FitMode::Follow, fit_curve: Some([0.0; FIT_BANDS]), fit_levels: Some([-9.0, 4.0]), ..StripPreset::Plain.spec() };
        let mut unit = StripUnit::new(rate);
        unit.apply(&Effect::Strip(followed));
        run_for_finding(&mut unit, &voice);
        let riding = 20.0 * unit.agc_gain.log10();
        assert!((riding + 9.0).abs() > 3.0, "the test's voice happens to sit at the old level");
        unit.apply(&Effect::Strip(StripSpec { fit_mode: FitMode::Keep, ..followed }));
        let found = run_for_finding(&mut unit, &voice[..rate as usize]).expect("the settings were not told");
        assert!((found[FIT_BANDS] - riding).abs() < 0.01, "kept at {:+.1} dB, it was at {riding:+.1} dB", found[FIT_BANDS]);
        assert!((20.0 * unit.agc_gain.log10() - riding).abs() < 0.01);
    }
}
