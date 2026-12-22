//! Tape: the colour of a sound recorded on magnetic tape and played back.
//!
//! The tape is a magnet. The record head turns the sound into a magnetic
//! field, and what the tape keeps of it, its magnetisation, follows the field
//! along a loop: it bends over as the tape nears saturation, and it lags
//! behind, so that what comes out depends on what the sound just did, not
//! only on how loud it is now. That loop is the Jiles-Atherton model of
//! magnetisation, as J. Chowdhury applied it to tape ("Real-time Physical
//! Modelling for Analog Tape Machines", DAFx-19, 2019: equations 6 to 10 and
//! 18 to 19, constants in section 4.1 and figure 6).
//!
//! The paper's equation 6 is the same as saying that the magnetisation is a
//! share `c` of the smooth (anhysteretic) curve plus the rest of an
//! irreversible part that trails it, `M = c Man + (1 - c) Mirr`, with
//! `dMirr/dH = delta_M (Man - Mirr) / (delta k - alpha (Man - Mirr))`
//! (substitute and the paper's form comes back). Here the smooth curve is
//! read where the field is, once a sample, and only the trailing part, which
//! changes slowly, is stepped along the field: one curve evaluation a sample
//! instead of several, and no error of a solver in the larger share at all.
//!
//! Around the tape, the recorder's own equalisation: the highs are lifted on
//! the way in and lowered by exactly as much on the way out. What the tape
//! leaves straight comes out as it went in, at every frequency; what it
//! saturates, it saturates sooner in the highs than in the lows.
//!
//! How hard the tape is driven is measured from the sound's own level, not
//! from digital full scale: a recorder is lined up so that the programme's
//! average sits a set way under saturation (its operating level), and so is
//! this one, by a slow follower of how loud the programme is (see
//! [`Level`]). A voice peaking at -40 dBFS gets the same colour as one at
//! -1 dBFS, and what comes off the tape is brought back to the level it went
//! in at, made up for the loudness the squashed peaks take away (see
//! `MAKEUP_DB`). How hard the tape is driven changes the colour, not the
//! loudness.
//!
//! The loop bends the wave, and a bent wave has harmonics far above the
//! audible band: worked out at the stream's own rate they would fold back as
//! tones that were never there. The tape therefore runs at some 176 kHz or
//! more whatever the stream's rate (four times at 44.1 and 48 kHz, twice at
//! 88.2 and 96 kHz, as it is at 176.4 and 192 kHz), and what comes off it is
//! averaged between the samples (see [`Pickup`]) before it is taken back down.

use serde::{Deserialize, Serialize};

use super::oversample::{self, Oversampler};
use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// The constants of ferric-oxide tape, from the paper named above (section
/// 4.1 and figure 6): the magnetisation it saturates at, A/m (`Ms`); the
/// width of its loop, its coercivity, A/m (`k`); the field over which its
/// magnetisation bends, A/m (`a`); and how strongly its domains pull on each
/// other (`alpha`).
const SATURATION: f64 = 3.5e5;
const PINNING: f64 = 2.7e4;
const SHAPE: f64 = 2.2e4;
const COUPLING: f64 = 1.6e-3;

/// The share of the magnetisation that follows the smooth curve without
/// lagging (`c`). Ours: the paper's tape has 0.17, but a real recorder adds a
/// strong supersonic bias to the field, which shakes the domains loose and
/// makes the tape follow its smooth curve with only a narrow loop left.
/// Measured on a 1 kHz tone: with 0.17 a tone driven harder comes out louder,
/// by up to 9.7 dB, which tape does not do; from 0.8 to 0.9 it never comes
/// out louder than a quiet one; at 0.8 its harmonics stop growing steadily
/// with its level (at moderate drive -6 dBFS is as clean as -12 dBFS), at 0.9
/// they grow with it, as a tape's do.
const REVERSIBLE: f64 = 0.9;

/// The same constants in the model's own units: magnetisation as a share of
/// saturation, field in units of `a`.
const COUPLING_N: f64 = COUPLING * SATURATION / SHAPE;
const PINNING_N: f64 = PINNING / SHAPE;

/// How much a quiet sound is magnetised per unit of field: the slope of the
/// loop at its middle, where the trailing part does not move (see `TURN`)
/// and the Langevin function rises at a third. The output is divided by it,
/// so that what the tape leaves straight comes out at the level it went in
/// (before the make-up).
const QUIET_SLOPE: f64 = REVERSIBLE / 3.0 / (1.0 - REVERSIBLE * COUPLING_N / 3.0);

/// The field a sound at the programme's level (see [`Level`]) makes at the
/// lightest and the hottest setting, in units of `a`, and how the knob goes
/// between them: the field is `LIGHTEST (HOTTEST / LIGHTEST)^(knob^KNOB_BEND)`,
/// so that each turn multiplies it. Ours, set by blind listening to
/// recorded speech: of fields 0.6, 0.81, 1.5, 3.2 and 8 a listener who did not
/// know which was which scored 1, 1, 2, 3 and 4 (0 nothing, 3 plain to anyone
/// on the first switch, 5 heavily distorted), so the knob's travel was moved
/// up: 0.8, 1.5, 3.2, 7.8 and 20 at 0, a quarter, half, three quarters and
/// all the way, the middle plain to hear. Measured there, on that speech, what
/// the tape changes (what is left of the taped sound once the dry one is
/// taken away) is -24, -17, -11, -7 and -6 dB of it, alike at any level; a
/// 1 kHz tone gets 1.2, 4.4, 12, 20 and 26% of harmonics; a 1 kHz tone 10 dB
/// under a bass of 83 and 166 Hz gets sidebands of -29, -20, -11.5, -7.5 and
/// -6 dB (the buzz of an overdriven tape). The top is not hotter still: at
/// a field of 32 or 50 the harmonics grow by only 2 and 3 per cent, while the
/// voice comes out 1.5 and 3 dB quieter again and the hiss in pauses rises.
const LIGHTEST: f64 = 0.8;
const HOTTEST: f64 = 20.0;
const KNOB_BEND: f64 = 1.2;
/// The tape squashes the loud moments, so the harder it is driven, the
/// quieter it comes out; it is made up for by `MAKEUP_DB ln(1 + MAKEUP_SPREAD
/// field^2)` dB, so that what changes along the knob is the colour, not the
/// loudness. Ours: fitted to how much quieter (K-weighted and gated, as a
/// loudness meter reads it) recorded speech came out at fields of 0.6 to 8
/// (0.3, 0.6, 1.8, 4.7 and 10.1 dB at 0.6, 0.81, 1.5, 3.2 and 8; the fit
/// within 0.25 dB of each). Past a field of `MAKEUP_FULL_FIELD` only
/// `MAKEUP_ABOVE` of the rest is made up: a full make-up at the top would be
/// 17 dB, lifting every quiet sound as much.
///
/// Small sounds are lifted with the voice, and in a pause the hiss would
/// be: so the make-up is whole only while the programme sounds, and in its
/// pauses it is kept to `STATIC_MAKEUP_DB`. From `GATE_DB` under the
/// programme's level (a pause) to `PRESENCE_WIDTH_DB` above that, it goes
/// from the one to the other, eased over `PRESENCE_ATTACK_SECONDS` up and
/// `PRESENCE_RELEASE_SECONDS` down. Up to the middle of the knob the whole
/// make-up is within that bound, and nothing moves at all.
///
/// Measured on recorded speech at 0, a quarter, half, three quarters and
/// all the way: its loudness changes by -0.0, -0.2, -0.1, +0.3 and -2.4 dB;
/// a hiss 42 dB under its peaks comes up in the 0.3 s pauses between the
/// words by 0.5, 1.5, 4.7, 6.8 and 7.9 dB; its hissing sounds (where the
/// sound over 4 kHz outweighs that under it) by 0.5, 1.5, 4.4, 5.2 and
/// 2.8 dB. With the make-up kept whole for 0.2 s after the programme stopped
/// (and let go over 0.15 s) instead, the pauses came up by 9.3 and 12.9 dB
/// at the last two: pauses between words are shorter than that.
const MAKEUP_DB: f64 = 3.65;
const MAKEUP_SPREAD: f64 = 0.24;
const MAKEUP_FULL_FIELD: f64 = 8.0;
const MAKEUP_ABOVE: f64 = 0.6;
const STATIC_MAKEUP_DB: f64 = 6.0;
const PRESENCE_WIDTH_DB: f64 = 10.0;
const PRESENCE_ATTACK_SECONDS: f64 = 0.005;
const PRESENCE_RELEASE_SECONDS: f64 = 0.06;

/// How the programme's level is followed (see [`Level`]), all ours. Its
/// power is averaged over `SHORT_SECONDS`; the level rises to it over
/// `RISE_SECONDS` (over `JUMP_SECONDS` while it is more than `JUMP_DB` over)
/// and falls to it over `FALL_SECONDS`. A sound more than `GATE_DB` under the
/// level is a pause: the level holds through it, letting go over
/// `PAUSE_SECONDS` (0.4 dB a second), and never below `FLOOR_DB`. Over the
/// first `LEARN_SECONDS` of programme the level does not know the programme
/// yet: anything over the floor counts, and it moves faster, over
/// `LEARNING_RISE_SECONDS` and `LEARNING_FALL_SECONDS`. Once learned, the
/// level is kept when the tape is switched off and on (it is a fact about
/// the programme, not about the tape).
///
/// Measured on recorded speech, 19 s of it at -20 dBFS: the level
/// strays from its own average over a second by 0.6 dB (standard deviation;
/// 1.4 dB in the worst twentieth, 1.0 dB at most in 20 ms), so the colour
/// does not breathe with the syllables; a voice suddenly 20 dB louder is met
/// within 3 dB in 0.15 s and within 1 dB in 0.3 s. Switched off and on again
/// in a pause, the tape comes out of the next word within 0.1 dB of one that
/// stayed on (forgetting the level, 2.5 to 6 dB quieter in its first 50 ms).
/// The very first time, as the speech starts: 1.2, 0.3, 0.1 and 0.3 dB
/// quieter in the first four 50 ms than once settled at the middle of the
/// knob, 1.5, 0.5, 0.2 and 0.5 dB at the top, at any level. Starting from a
/// typical voice's level instead was worse: a voice at -40 dBFS came out
/// 11 dB too loud at its first word (driven too lightly, fully made up).
const SHORT_SECONDS: f64 = 0.02;
const RISE_SECONDS: f64 = 0.3;
const JUMP_SECONDS: f64 = 0.01;
const JUMP_DB: f64 = 6.0;
const FALL_SECONDS: f64 = 2.0;
const GATE_DB: f64 = -20.0;
const PAUSE_SECONDS: f64 = 10.0;
const LEARN_SECONDS: f64 = 0.5;
const LEARNING_RISE_SECONDS: f64 = 0.05;
const LEARNING_FALL_SECONDS: f64 = 0.1;
/// Under this the tape is driven less and less: hiss after a long silence
/// is not taken for the programme. Ours: 15 dB under a voice that peaks at
/// -40 dBFS.
const FLOOR_DB: f64 = -70.0;

/// Until the level has caught up with a sound that starts after a silence,
/// or jumps, the tape is referred to the sound's recent peak this far down:
/// a word that comes out of silence is not driven far harder than the rest.
/// Ours: as far as a voice's peaks stand over its level, so that on a phrase
/// it never takes over (measured: the level moved the same with it or
/// without it); while the level is still being learned, closer (4 dB:
/// at 9 dB the first word came out 2.5 dB quieter at the middle of the knob,
/// at 3 dB up to 1.1 dB louder than once settled). The peak is
/// taken in a millisecond and let go over `PEAK_RELEASE_SECONDS`; the sound
/// reaches the tape only after the way up (some 30 frames), so even its
/// first moments are met.
const CREST_DB: f64 = 15.0;
const LEARNING_CREST_DB: f64 = 4.0;
const PEAK_ATTACK_SECONDS: f64 = 0.001;
const PEAK_RELEASE_SECONDS: f64 = 0.3;

/// The record equalisation: the highs lifted by this much on the way in (and
/// lowered by as much on the way out), the shelf rising from this frequency.
/// Ours: a tone of 10 kHz drives the tape some 5 dB harder than one of 1 kHz
/// at the same level, so it saturates that much sooner.
const LIFT: f64 = 2.0;
const SHELF_HZ: f64 = 2000.0;

/// The rate the tape is worked at, at least, Hz: the stream is taken up by
/// as many doublings as it needs to reach it.
const INNER_RATE: u32 = 176_400;

/// The model is stepped along the field in steps no larger than this, in
/// units of `a`, and in no more steps than this for one sample, however fast
/// the field moves: loud bright noise at the hottest setting costs at most
/// four steps, each one reading of the smooth curve, a hard bound on the
/// work of a block. On a voice the bound costs nothing that can be heard:
/// speech worked out in up to 64 steps a sample came out the same to
/// -111 dB at three quarters of the knob and -101 dB at the top. A pure tone
/// of 17 kHz that is the whole programme, at the top, is where it shows: the
/// worst line it puts below 15 kHz is -40 dB with four steps, -56 dB with 64.
const STEP: f64 = 0.25;
const MAX_STEPS: usize = 4;

/// Where the field turns, the trailing part eases out and back in rather
/// than switching off at once: a loop with sharp tips makes harmonics far
/// beyond what any oversampling can hold. Ours: after a turn the field has
/// to travel twice this far, in units of `a`, before the trailing part
/// pulls fully the other way (the domains need some field to come loose, as
/// in the gentle region at the middle of a real loop); in between, its pull
/// fades out along a smooth step and back in. Measured when the tape was
/// first tuned, the worst a tone of 2 to 19 kHz at its middle drive of then
/// folded back below 15 kHz: about -65 dB at 0.05, -76 dB at 0.5, -85 dB at
/// this width. Now, at 0, half and all the way along the knob: a tone of 2
/// to 19 kHz being the whole programme, -84, -67 and -40 dB (the last an
/// 18 kHz tone driven into saturation, see `MAX_STEPS`); a bright vowel on
/// 137 Hz, all that lies between its harmonics below 15 kHz, -94, -89 and
/// -80 dB of it. Eight times the rate at the top (doubling the tape's work)
/// is not needed for a voice.
const TURN: f64 = 1.0;

/// The pace the field moves at, followed over this long, s, sets how many
/// steps the trailing part is solved in: steady through a tone, so that the
/// solver's small error does not change from one sample to the next.
const PACE_SECONDS: f64 = 0.05;

/// The tape's remanence, a slow offset left after a loud passage, is taken
/// away below this frequency, Hz.
const DC_HZ: f64 = 2.0;

/// How long the drive and the mix take to follow their knobs, s.
const GLIDE_SECONDS: f64 = 0.02;

/// A sound this small, before the tape, is silence; once it has been silent
/// for longer than the way through, the tape rests.
const SILENT: f64 = 1e-8;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeSpec {
    /// How hard the tape is driven, 0 (lightly) to 1 (hot).
    pub drive: f32,
    /// How much of the taped sound is heard, 0 to 1.
    pub mix: f32,
}

impl Default for TapeSpec {
    fn default() -> Self {
        Self { drive: 0.5, mix: 1.0 }
    }
}

impl TapeSpec {
    pub fn sanitised(self) -> Self {
        let share = |value: f32, fallback: f32| if value.is_finite() { value.clamp(0.0, 1.0) } else { fallback };
        let default = Self::default();
        Self { drive: share(self.drive, default.drive), mix: share(self.mix, default.mix) }
    }

    /// The delay the tape adds at 48 kHz, ms (as the settings window shows
    /// it); the running chain reports its own rate's.
    pub fn latency_ms(&self) -> f32 {
        latency_at(48_000) as f32 / 48.0
    }

    /// The field a sound at the programme's level makes at this drive, in
    /// units of `a`.
    fn field(&self) -> f64 {
        LIGHTEST * (HOTTEST / LIGHTEST).powf(f64::from(self.sanitised().drive).powf(KNOB_BEND))
    }

    /// What comes off the tape is made up by at this drive, as gains: all
    /// the time, and while the programme sounds (not in its pauses).
    fn makeup(&self) -> [f64; 2] {
        let loss = |field: f64| MAKEUP_DB * MAKEUP_SPREAD.mul_add(field * field, 1.0).ln();
        let field = self.field();
        let db = if field <= MAKEUP_FULL_FIELD { loss(field) } else { loss(MAKEUP_FULL_FIELD) + MAKEUP_ABOVE * (loss(field) - loss(MAKEUP_FULL_FIELD)) };
        let gain = |db: f64| 10f64.powf(db / 20.0);
        [gain(db.min(STATIC_MAKEUP_DB)), gain(db)]
    }
}

/// How loud the programme is: the level the tape is referred to. The tape
/// is driven by the sound over this level, and what comes off it is brought
/// back up by as much, so that a voice peaking at -40 dBFS gets the same
/// colour as one peaking at -1, and comes out as loud as it went in. Like a
/// recorder's operating level: the average sits a set way under saturation,
/// the peaks above it. The level is a mean square, held through pauses and
/// moved slowly, so that the colour does not breathe with the syllables.
#[derive(Clone, Copy, PartialEq)]
struct Level {
    /// The power of the last `SHORT_SECONDS`, the level (a power) and the
    /// recent peak (an amplitude).
    short: f64,
    level: f64,
    peak: f64,
    /// Frames of programme heard so far (pauses not counted), up to as
    /// many as it takes to learn its level.
    heard: usize,
    /// Whether the programme sounds now, 0 (a pause) to 1, eased.
    present: f64,
}

/// The follower's constants at a stream rate: how much of the way each
/// frame goes, and the thresholds as powers.
#[derive(Clone, Copy)]
struct LevelRates {
    short: f64,
    rise: f64,
    learning_rise: f64,
    learning_fall: f64,
    learn: usize,
    jump: f64,
    jump_over: f64,
    fall: f64,
    gate: f64,
    pause: f64,
    floor: f64,
    crest: f64,
    learning_crest: f64,
    attack: f64,
    release: f64,
    present_attack: f64,
    present_release: f64,
    width: f64,
}

impl LevelRates {
    fn new(rate: f64) -> Self {
        let share = |seconds: f64| 1.0 - (-1.0 / (seconds * rate)).exp();
        let power = |db: f64| 10f64.powf(db / 10.0);
        Self {
            short: share(SHORT_SECONDS),
            rise: share(RISE_SECONDS),
            learning_rise: share(LEARNING_RISE_SECONDS),
            learning_fall: share(LEARNING_FALL_SECONDS),
            learn: (LEARN_SECONDS * rate) as usize,
            jump: share(JUMP_SECONDS),
            jump_over: power(JUMP_DB),
            fall: share(FALL_SECONDS),
            gate: power(GATE_DB),
            pause: 1.0 - share(PAUSE_SECONDS),
            floor: power(FLOOR_DB),
            crest: 10f64.powf(-CREST_DB / 20.0),
            learning_crest: 10f64.powf(-LEARNING_CREST_DB / 20.0),
            attack: share(PEAK_ATTACK_SECONDS),
            release: share(PEAK_RELEASE_SECONDS),
            present_attack: share(PRESENCE_ATTACK_SECONDS),
            present_release: share(PRESENCE_RELEASE_SECONDS),
            // So that the natural logarithm of a ratio of powers times this
            // is how many widths it spans.
            width: 10.0 / (PRESENCE_WIDTH_DB * std::f64::consts::LN_10),
        }
    }
}

impl Level {
    /// Nothing heard yet: the level at its floor, and the first sound met
    /// by its peaks.
    fn start(rates: &LevelRates) -> Self {
        Self { short: 0.0, level: rates.floor, peak: 0.0, heard: 0, present: 0.0 }
    }

    /// The tape starts afresh (switched on): what was learned of the
    /// programme's level is kept.
    fn restart(&mut self, rates: &LevelRates) {
        if self.heard < rates.learn {
            *self = Self::start(rates);
        } else {
            (self.short, self.peak, self.present) = (0.0, 0.0, 0.0);
        }
    }

    /// One frame, its louder side `size`: the level the tape is referred to
    /// now, as an amplitude, and whether the programme sounds (see
    /// `present`).
    #[inline]
    fn follow(&mut self, size: f64, rates: &LevelRates) -> [f64; 2] {
        self.short += rates.short * (size * size - self.short);
        let (short, level) = (self.short, self.level);
        let learning = self.heard < rates.learn;
        let programme = short > if learning { rates.floor } else { rates.gate * level };
        self.level = if short > level {
            let rise = if short > rates.jump_over * level {
                rates.jump
            } else if learning {
                rates.learning_rise
            } else {
                rates.rise
            };
            level + rise * (short - level)
        } else if programme {
            level + if learning { rates.learning_fall } else { rates.fall } * (short - level)
        } else {
            level * rates.pause
        }
        .max(rates.floor);
        if learning && programme {
            self.heard += 1;
        }
        // How far the sound stands over the pause gate, 0 to 1 over
        // `rates.width` (powers): from the gate up, the programme sounds.
        let over = (short / (rates.gate * level)).max(1e-12).ln() * rates.width;
        let target = if learning { 1.0 } else { over.clamp(0.0, 1.0) };
        self.present += if target > self.present { rates.present_attack } else { rates.present_release } * (target - self.present);
        self.peak += if size > self.peak { rates.attack } else { rates.release } * (size - self.peak);
        [self.level.sqrt().max(if learning { rates.learning_crest } else { rates.crest } * self.peak), self.present]
    }

    /// After a long silence the averages are left so small that the
    /// processor would slow down on them: nothing, as far as it matters.
    fn flush(&mut self) {
        if self.short < 1e-30 {
            self.short = 0.0;
        }
        if self.peak < 1e-30 {
            self.peak = 0.0;
        }
        if self.present < 1e-30 {
            self.present = 0.0;
        }
    }
}

/// How many times the stream's rate the tape runs at.
fn factor_for(sample_rate: u32) -> usize {
    let mut factor = 1;
    while factor < 4 && sample_rate as usize * factor < INNER_RATE as usize {
        factor *= 2;
    }
    factor
}

/// Inner samples the taped sound is held back by: the field's one sample
/// ahead, the pickup's triangle and its lift (see [`Pickup`]). Four: a whole
/// frame at four times the rate, two at twice.
const PICKUP_DELAY: usize = 4;

/// The delay the tape adds at a stream rate, frames: the way up and down
/// and the pickup's.
fn latency_at(sample_rate: u32) -> usize {
    let factor = factor_for(sample_rate);
    Oversampler::latency_of(factor) + PICKUP_DELAY / factor
}

/// The Langevin function and its slope: the shape of the tape's smooth
/// magnetisation curve (the paper's equations 10 and 19). Near zero, where
/// the closed form loses its digits, the paper takes the first term of its
/// series (equations 23 and 24); here five terms, out to a quarter, exact
/// there to 1e-10 (tested against the closed form): most of a voice lies
/// in that range, and the series needs neither an exponential nor a
/// division. Further out, one exponential gives both.
#[inline]
fn langevin(q: f64) -> (f64, f64) {
    if q.abs() < 0.25 {
        // In pairs of terms (Estrin's scheme): fewer steps that wait on each
        // other than one term after another.
        let x2 = q * q;
        let x4 = x2 * x2;
        let value = q * ((1.0 / 3.0 - x2 / 45.0) + x4 * ((2.0 / 945.0 - x2 / 4725.0) + x4 * (2.0 / 93555.0)));
        let slope = (1.0 / 3.0 - x2 / 15.0) + x4 * ((2.0 / 189.0 - x2 / 675.0) + x4 * (2.0 / 10395.0));
        return (value, slope);
    }
    let fall = (-2.0 * q.abs()).exp();
    let coth = (1.0 + fall) / (1.0 - fall) * q.signum();
    let inverse = 1.0 / q;
    (coth - inverse, inverse * inverse - 4.0 * fall / ((1.0 - fall) * (1.0 - fall)))
}

/// How fast the trailing part `irr` moves with the field, with the smooth
/// curve at `curve`: the classic Jiles-Atherton equation for it (see the
/// head of this file). `heading` is where the field has been going, -1
/// (down) to 1 (up), eased through zero where it turns; the pull is a smooth
/// step of it, full only once the field has gone one way for a while.
#[inline]
fn pull(curve: f64, irr: f64, heading: f64) -> f64 {
    // How far it trails the curve in the direction the field moves: it
    // pulls only while that is more than nothing (the paper's delta_M).
    // With `rising` = 1 or -1, gap / (rising k - alpha gap) is trail /
    // (k - alpha trail); and taken as written, with no branch, a voice that
    // turns back and forth all the time costs no wrong guesses.
    let trail = (curve - irr) * 1f64.copysign(heading);
    let sure = heading.abs();
    sure * sure * (3.0 - 2.0 * sure) * trail.max(0.0) / (PINNING_N - COUPLING_N * trail)
}

/// How far the field truly went where it turns, between three samples `a`,
/// `b`, `c` of which `b` is the highest or the lowest: the top of the
/// parabola through them. What the tape remembers of a turn is how far the
/// field went; drawn straight from sample to sample, the field would turn at
/// `b`, short of the true turn by a different amount each time round, and
/// the tape would remember a different turn each time: tones that were
/// never there.
#[inline]
fn turn(a: f64, b: f64, c: f64) -> f64 {
    let at = 0.5 * (a - c) / (a - 2.0 * b + c);
    b - 0.25 * (a - c) * at
}

/// One channel's tape.
#[derive(Clone, Copy, PartialEq)]
struct Magnet {
    /// The magnetisation, and its trailing part, as shares of saturation.
    m: f64,
    irr: f64,
    /// The field it is at and the sample after it (the field is known one
    /// sample ahead), in units of `a`.
    h: f64,
    after: f64,
    /// Where the field turned last: the field trails it by at most `TURN`
    /// either way (a play, as in a gear with backlash); and whether it was
    /// just moved to where the field truly turned.
    play: f64,
    turned: bool,
    /// Where the field is now: the smooth curve and its slope, the trailing
    /// part's pull, how fast the whole magnetisation moves (the paper's
    /// equation 18 over the field's own speed), and the factor that slope
    /// was divided by, `1 / (1 - c alpha L')`.
    curve: f64,
    curve_slope: f64,
    pulling: f64,
    slope: f64,
    settle: f64,
    /// The field's recent fastest pace, per sample at the inner rate.
    pace: f64,
}

impl Default for Magnet {
    fn default() -> Self {
        let settle = 1.0 / (1.0 - REVERSIBLE * COUPLING_N / 3.0);
        Self {
            m: 0.0,
            irr: 0.0,
            h: 0.0,
            after: 0.0,
            play: 0.0,
            turned: false,
            curve: 0.0,
            curve_slope: 1.0 / 3.0,
            pulling: 0.0,
            slope: QUIET_SLOPE,
            settle,
            pace: 0.0,
        }
    }
}

impl Magnet {
    /// Where the field is heading at `h`, -1 to 1, the play taken along.
    #[inline]
    fn heading(&self, h: f64) -> f64 {
        (h - self.play.max(h - TURN).min(h + TURN)) * (1.0 / TURN)
    }

    /// The next sample of the field is `h`: the field moves on by one
    /// sample (to the one before it), in a straight line; gives the
    /// magnetisation over that sample, integrated plain and weighted by the
    /// time into it (for [`Pickup`]).
    #[inline]
    fn to(&mut self, h: f64, pace_fall: f64) -> [f64; 2] {
        let (from, to) = (self.h, self.after);
        self.after = h;
        let sums = if to == from { [self.m, 0.5 * self.m] } else { self.travel(from, to, pace_fall) };
        // The field turns at this sample: what the tape keeps of the turn is
        // where the field truly turned, between the samples.
        if (to - from) * (h - to) < 0.0 {
            let top = turn(from, to, h);
            self.play = self.play.max(top - TURN).min(top + TURN);
            self.turned = true;
        }
        sums
    }

    #[inline]
    fn travel(&mut self, from: f64, to: f64, pace_fall: f64) -> [f64; 2] {
        let move_by = to - from;
        let speed = move_by.abs();
        // At once up to a faster pace, slowly back down.
        self.pace = speed.max(self.pace + pace_fall * (speed - self.pace));
        let steps = if self.pace <= STEP { 1 } else { ((self.pace * (1.0 / STEP)).ceil() as usize).min(MAX_STEPS) };
        let (step, width) = if steps == 1 { (move_by, 1.0) } else { (move_by / steps as f64, 1.0 / steps as f64) };
        if self.turned {
            // The play moved: the pull where the field is, afresh.
            self.turned = false;
            self.pulling = pull(self.curve, self.irr, self.heading(from));
            self.slope = ((1.0 - REVERSIBLE) * self.pulling + REVERSIBLE * self.curve_slope) * self.settle;
        }
        let mut sums = [0.0; 2];
        if steps == 1 {
            sums = self.advance(to, step);
        } else {
            for index in 0..steps {
                let [part, leaning] = self.advance(from + (index + 1) as f64 * step, step);
                sums[0] += width * part;
                sums[1] += width * (index as f64 * width * part + width * leaning);
            }
        }
        self.play = self.play.max(to - TURN).min(to + TURN);
        self.h = to;
        sums
    }

    /// One step of the field, by `step`, to `at`: the magnetisation over the
    /// step, integrated plain and weighted by the time into the step.
    #[inline]
    fn advance(&mut self, at: f64, step: f64) -> [f64; 2] {
        // Where the step lands: the magnetisation guessed along the slope
        // it has now, and the smooth curve read there.
        let guess = self.m;
        let (curve, curve_slope) = langevin(at + COUPLING_N * guess);
        let heading = self.heading(at);
        // The trailing part, by Heun's method: a step along its pull
        // where the step starts, corrected by the pull where it lands.
        let landing = pull(curve, self.irr + step * self.pulling, heading);
        let irr = self.irr + 0.5 * step * (self.pulling + landing);
        // The whole magnetisation there: on the curve read at the guess,
        // made to agree with itself by one Newton step (the curve hardly
        // moves with it: alpha is small).
        let settle = 1.0 / (1.0 - REVERSIBLE * COUPLING_N * curve_slope);
        let m = guess + (REVERSIBLE * curve + (1.0 - REVERSIBLE) * irr - guess) * settle;
        let pulling = pull(curve, irr, heading);
        let slope = ((1.0 - REVERSIBLE) * pulling + REVERSIBLE * curve_slope) * settle;
        // The magnetisation over the step: the cubic through both ends
        // with these slopes, integrated plain and weighted by the time
        // into the sample.
        let (m0, p0, p1) = (self.m, self.slope * step, slope * step);
        let part = 0.5 * (m0 + m) + (p0 - p1) * (1.0 / 12.0);
        let leaning = 0.15 * m0 + 0.35 * m + p0 * (1.0 / 30.0) - p1 * 0.05;
        self.m = m.clamp(-1.0, 1.0);
        self.irr = irr.clamp(-1.0, 1.0);
        self.curve = curve + curve_slope * COUPLING_N * (m - guess);
        self.curve_slope = curve_slope;
        self.pulling = pulling;
        self.slope = slope;
        self.settle = settle;
        [part, leaning]
    }
}

/// What comes off the tape, taken at the inner rate without folding back
/// what lies above it: the magnetisation, followed between the samples, is
/// averaged over a triangle two samples wide (a B-spline: its response is
/// nil at every multiple of the inner rate, where what folds back lands),
/// which holds it back by exactly one sample. A quiet sound comes out of
/// the field drawn straight between the samples and that triangle as if
/// through two triangles, `sinc^4` of the frequency: at 20 kHz 0.74 dB down
/// at the lowest inner rate. A short symmetric filter lifts that back, two
/// samples more; ours, its taps solved so that it undoes `sinc^4` exactly up
/// to the fourth power of the frequency (within 0.005 dB to 20 kHz; the
/// whole tape is flat within 0.02 dB, tested).
#[derive(Clone, Copy, Default, PartialEq)]
struct Pickup {
    /// The time-weighted part of the last sample.
    moment: f64,
    /// The last four out of the triangle, newest first.
    shaped: [f64; 4],
}

/// The lift: the middle tap, the two beside it, the two outermost.
const LIFT_TAPS: [f64; 3] = [181.0 / 120.0, -17.0 / 60.0, 7.0 / 240.0];

impl Pickup {
    #[inline]
    fn run(&mut self, [whole, moment]: [f64; 2]) -> f64 {
        let triangle = self.moment + whole - moment;
        self.moment = moment;
        let [a, b, c, d] = self.shaped;
        self.shaped = [triangle, a, b, c];
        LIFT_TAPS[0] * b + LIFT_TAPS[1] * (a + c) + LIFT_TAPS[2] * (triangle + d)
    }
}

/// A first-order filter, `(b0 + b1 z^-1) / (1 + a1 z^-1)`, as `[b0, b1, a1]`.
type Section = [f64; 3];

/// The record lift: a first-order shelf, unity at the lowest frequencies and
/// `LIFT` at the highest; and the playback's, its exact inverse (the same
/// polynomials, numerator and denominator swapped). The two in a row give
/// back what went in.
fn shelves(sample_rate: f64) -> (Section, Section) {
    // Corners warped so that they land where they are meant to. At the rate
    // of a telephone (8 kHz, a headset in a call) the upper one would be
    // half the rate itself, where the filter never dies away: kept under it.
    let warp = |hz: f64| 2.0 * sample_rate * (std::f64::consts::PI * hz.min(0.45 * sample_rate) / sample_rate).tan();
    let k = 2.0 * sample_rate;
    let (zero_w, pole_w) = (warp(SHELF_HZ), warp(SHELF_HZ * LIFT));
    // (s + zero_w) / (s + pole_w), times pole_w / zero_w for unity at DC.
    let gain = pole_w / zero_w;
    let (zero, pole) = ([(k + zero_w) * gain, (zero_w - k) * gain], [k + pole_w, pole_w - k]);
    ([zero[0] / pole[0], zero[1] / pole[0], pole[1] / pole[0]], [pole[0] / zero[0], pole[1] / zero[0], zero[1] / zero[0]])
}

/// One first-order filter's memory: its last input and output.
#[derive(Clone, Copy, Default)]
struct Memory {
    x: f64,
    y: f64,
}

impl Memory {
    #[inline]
    fn run(&mut self, x: f64, [b0, b1, a1]: Section) -> f64 {
        let y = b0 * x + b1 * self.x - a1 * self.y;
        self.x = x;
        self.y = y;
        y
    }

    fn flush(&mut self) {
        if self.y.abs() < 1e-30 {
            self.y = 0.0;
        }
        if self.x.abs() < 1e-30 {
            self.x = 0.0;
        }
    }
}

/// Room for the dry sound held back to meet the taped one.
const DRY_ROOM: usize = 128;

#[derive(Clone, Copy)]
struct Channel {
    magnet: Magnet,
    pickup: Pickup,
    record: Memory,
    play: Memory,
    dc: Memory,
    /// The dry sound, held back by the way through the tape.
    dry: [f32; DRY_ROOM],
    /// What came off the tape last, at the stream's rate: while resting,
    /// what keeps coming.
    held: f32,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            magnet: Magnet::default(),
            pickup: Pickup::default(),
            record: Memory::default(),
            play: Memory::default(),
            dc: Memory::default(),
            dry: [0.0; DRY_ROOM],
            held: 0.0,
        }
    }
}

pub(crate) struct TapeUnit {
    spec: TapeSpec,
    over: Oversampler,
    /// The record lift and the playback's fall.
    record: Section,
    play: Section,
    /// The high-pass that takes the remanence's offset away.
    dc: Section,
    channels: [Channel; CHANNELS],
    /// Where the next dry sample goes, and how far back it is read.
    write: usize,
    latency: usize,
    /// The field at the programme's level, the make-up and the mix as they
    /// are now, and how much of the way to their settings they go each
    /// frame.
    field: f64,
    makeup: [f64; 2],
    mix: f64,
    glide: f64,
    /// How loud the programme is, and the level each frame of the chunk on
    /// its way is referred to.
    level: Level,
    level_rates: LevelRates,
    references: [[f64; 2]; CHUNK],
    pace_fall: f64,
    /// Frames the sound before the tape has been silent, and how many make
    /// it rest.
    quiet: usize,
    rest_after: usize,
    /// A chunk on its way: before the tape and after it at the stream's
    /// rate, and at the inner rate.
    lifted: [[f32; CHANNELS]; CHUNK],
    high: [[[f32; CHANNELS]; 4]; CHUNK],
}

/// Frames worked through at a time.
const CHUNK: usize = oversample::BLOCK;

// The dry sound of a whole chunk is written before any of it is read back.
const _: () = assert!(Oversampler::latency_of(4) + 1 + CHUNK <= DRY_ROOM);

impl TapeUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = f64::from(sample_rate.max(1));
        let factor = factor_for(sample_rate);
        let mut over = Oversampler::new();
        over.set_factor(factor);
        let latency = latency_at(sample_rate);
        let pole = (-std::f64::consts::TAU * DC_HZ / rate).exp();
        let spec = TapeSpec::default();
        let (record, play) = shelves(rate);
        let level_rates = LevelRates::new(rate);
        Self {
            spec,
            over,
            record,
            play,
            // y = (x - x1) (1 + p) / 2 + p y1: unity at half the rate.
            dc: [0.5 * (1.0 + pole), -0.5 * (1.0 + pole), -pole],
            channels: [Channel::default(); CHANNELS],
            write: 0,
            latency,
            field: spec.field(),
            makeup: spec.makeup(),
            mix: f64::from(spec.mix),
            glide: 1.0 - (-1.0 / (GLIDE_SECONDS * rate)).exp(),
            level: Level::start(&level_rates),
            level_rates,
            references: [[0.0; 2]; CHUNK],
            pace_fall: 1.0 - (-1.0 / (PACE_SECONDS * rate * factor as f64)).exp(),
            quiet: 0,
            rest_after: 2 * latency + 64,
            lifted: [[0.0; CHANNELS]; CHUNK],
            high: [[[0.0; CHANNELS]; 4]; CHUNK],
        }
    }
}

impl Processor for TapeUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Tape(spec) = effect {
            self.spec = spec.sanitised();
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let factor = self.over.factor();
        let (field_to, makeup_to, mix_to) = (self.spec.field(), self.spec.makeup(), f64::from(self.spec.mix));
        let (record, play, dc) = (self.record, self.play, self.dc);
        let level_rates = self.level_rates;
        // A chunk at a time: all of it up, all of it through the tape, all of
        // it down. The filters' sums for one frame wait on each other, but
        // those of the next frame do not, and the processor overlaps them.
        for chunk in stereo.chunks_mut(CHUNK * CHANNELS) {
            let frames = chunk.len() / CHANNELS;
            let resting = self.quiet >= self.rest_after;
            let mut silent_from = 0;
            for (index, frame) in chunk.chunks_exact_mut(CHANNELS).enumerate() {
                let size = frame.iter().fold(0.0f32, |most, sample| most.max(sample.abs()));
                self.references[index] = self.level.follow(f64::from(size), &level_rates);
                let mut silent = true;
                for (c, channel) in self.channels.iter_mut().enumerate() {
                    channel.dry[(self.write + index) % DRY_ROOM] = frame[c];
                    let lifted = channel.record.run(f64::from(frame[c]), record);
                    silent &= lifted.abs() < SILENT;
                    self.lifted[index][c] = lifted as f32;
                }
                if !silent {
                    silent_from = index + 1;
                }
            }
            // Silent for long enough, nothing on its way through moves: what
            // comes off the tape stays as it is, and the tape rests.
            self.quiet = if silent_from == 0 { self.quiet.saturating_add(frames) } else { frames - silent_from };
            if !(resting && silent_from == 0) {
                self.over.up_block(&self.lifted[..frames], &mut self.high[..frames]);
                // Each frame's field per unit of sound, and what comes off
                // the tape is multiplied by to come out at the level it went
                // in, made up. The level is taken from the sound as it comes
                // in, which reaches the tape only after the way up (some 30
                // frames at 48 kHz): a sudden sound is met by its own level.
                let mut scales = [[0.0f64; 2]; CHUNK];
                for (scale, &[reference, present]) in scales[..frames].iter_mut().zip(&self.references) {
                    self.field += self.glide * (field_to - self.field);
                    for (now, to) in self.makeup.iter_mut().zip(makeup_to) {
                        *now += self.glide * (to - *now);
                    }
                    let makeup = self.makeup[0] + present * (self.makeup[1] - self.makeup[0]);
                    *scale = [self.field / reference, reference * makeup / (QUIET_SLOPE * self.field)];
                }
                // The same sound on both sides (a microphone's, as often as
                // not) into tapes in the same state comes out the same: worked
                // out once, half the work.
                let [left, right] = &self.channels;
                let twins = left.magnet == right.magnet
                    && left.pickup == right.pickup
                    && self.high[..frames].iter().all(|samples| samples[..factor].iter().all(|sample| sample[0].to_bits() == sample[1].to_bits()));
                // One channel through the whole chunk at a time: its tape
                // stays in the processor's registers instead of going back to
                // memory after every sample.
                for (c, channel) in self.channels.iter_mut().enumerate().take(if twins { 1 } else { CHANNELS }) {
                    let (mut magnet, mut pickup) = (channel.magnet, channel.pickup);
                    for (samples, &[field, scale]) in self.high[..frames].iter_mut().zip(&scales) {
                        for sample in samples.iter_mut().take(factor) {
                            let [whole, moment] = magnet.to(f64::from(sample[c]) * field, self.pace_fall);
                            sample[c] = pickup.run([whole * scale, moment * scale]) as f32;
                        }
                    }
                    (channel.magnet, channel.pickup) = (magnet, pickup);
                }
                if twins {
                    let [left, right] = &mut self.channels;
                    (right.magnet, right.pickup) = (left.magnet, left.pickup);
                    for samples in &mut self.high[..frames] {
                        for sample in &mut samples[..factor] {
                            sample[1] = sample[0];
                        }
                    }
                }
                self.over.down_block(&self.high[..frames], &mut self.lifted[..frames]);
            } else {
                let glided = 1.0 - (1.0 - self.glide).powi(frames as i32);
                self.field += glided * (field_to - self.field);
                for (now, to) in self.makeup.iter_mut().zip(makeup_to) {
                    *now += glided * (to - *now);
                }
                for index in 0..frames {
                    self.lifted[index] = [self.channels[0].held, self.channels[1].held];
                }
            }
            for (index, frame) in chunk.chunks_exact_mut(CHANNELS).enumerate() {
                self.mix += self.glide * (mix_to - self.mix);
                let read = (self.write + index + DRY_ROOM - self.latency) % DRY_ROOM;
                for (c, channel) in self.channels.iter_mut().enumerate() {
                    channel.held = self.lifted[index][c];
                    let lowered = channel.play.run(f64::from(channel.held), play);
                    let wet = channel.dc.run(lowered, dc);
                    let dry = f64::from(channel.dry[read]);
                    frame[c] = (dry + self.mix * (wet - dry)) as f32;
                }
            }
            self.write = (self.write + frames) % DRY_ROOM;
        }
        self.level.flush();
        for channel in &mut self.channels {
            channel.record.flush();
            channel.play.flush();
            channel.dc.flush();
        }
    }

    fn clear(&mut self) {
        self.over.clear();
        self.channels = [Channel::default(); CHANNELS];
        self.quiet = 0;
        self.field = self.spec.field();
        self.makeup = self.spec.makeup();
        self.mix = f64::from(self.spec.mix);
        self.level.restart(&self.level_rates);
    }

    fn latency(&self) -> usize {
        self.latency
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::k_weight::KWeight;

    const RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

    /// Interleaved stereo through a tape at `rate`, in blocks as a device
    /// sends them; with `level`, the programme's level learned and pinned
    /// there at first (a power), as if a much louder sound had gone before.
    fn through_at(spec: TapeSpec, rate: u32, input: &[f32], level: Option<f64>) -> Vec<f32> {
        let mut unit = TapeUnit::new(rate);
        unit.apply(&Effect::Tape(spec));
        unit.clear();
        if let Some(level) = level {
            (unit.level.level, unit.level.heard) = (level, unit.level_rates.learn);
        }
        let mut out = input.to_vec();
        for block in out.chunks_mut(2 * (rate as usize / 100)) {
            unit.run(block);
        }
        out
    }

    fn through(spec: TapeSpec, rate: u32, input: &[f32]) -> Vec<f32> {
        through_at(spec, rate, input, None)
    }

    fn tone(hz: f64, size: f64, rate: u32, seconds: f64) -> Vec<f32> {
        (0..(seconds * f64::from(rate)) as usize)
            .flat_map(|n| {
                let v = (size * (std::f64::consts::TAU * hz * n as f64 / f64::from(rate)).sin()) as f32;
                [v, v]
            })
            .collect()
    }

    /// The tone `hz` in the left channel of `audio` over its last half, as
    /// a complex amplitude.
    fn phasor(audio: &[f32], hz: f64, rate: u32, delay: usize) -> (f64, f64) {
        let frames = audio.len() / 2;
        let (mut re, mut im) = (0.0, 0.0);
        for n in frames / 2..frames {
            let angle = std::f64::consts::TAU * hz * (n - delay) as f64 / f64::from(rate);
            re += f64::from(audio[2 * n]) * angle.cos();
            im += f64::from(audio[2 * n]) * angle.sin();
        }
        let count = (frames - frames / 2) as f64;
        (2.0 * re / count, 2.0 * im / count)
    }

    /// How the tape changes a tone, dB: what comes out against what went in,
    /// both taken at the delay the tape says it adds.
    fn gain_db(spec: TapeSpec, hz: f64, size: f64, rate: u32, level: Option<f64>) -> f64 {
        let input = tone(hz, size, rate, 0.5);
        let output = through_at(spec, rate, &input, level);
        let delay = latency_at(rate);
        let (out_re, out_im) = phasor(&output, hz, rate, delay);
        let (in_re, in_im) = phasor(&input, hz, rate, 0);
        // The tone out against the tone in, turned back by the delay: what
        // is left is the change in level and any misalignment.
        let ratio_re = (out_re * in_re + out_im * in_im) / (in_re * in_re + in_im * in_im);
        let ratio_im = (out_im * in_re - out_re * in_im) / (in_re * in_re + in_im * in_im);
        10.0 * (ratio_re * ratio_re + ratio_im * ratio_im).log10() + if ratio_re < 0.0 { -100.0 } else { 0.0 }
    }

    /// The harmonics of a steady 1 kHz tone of peak `size` through the tape,
    /// against the tone, dB.
    fn harmonics_db(drive: f32, size: f64) -> f64 {
        let output = through(TapeSpec { drive, mix: 1.0 }, 48_000, &tone(1000.0, size, 48_000, 1.5));
        let power = |hz: f64| {
            let (re, im) = phasor(&output, hz, 48_000, 0);
            re * re + im * im
        };
        let harmonics: f64 = (2..=20).map(|k| power(1000.0 * f64::from(k))).sum();
        10.0 * (harmonics / power(1000.0)).log10()
    }

    /// Something like a voice: a buzz at 120 Hz through two formants, in
    /// syllables of a quarter of a second, with short pauses between them.
    fn voice(size: f64, seconds: f64) -> Vec<f32> {
        let rate = 48_000.0;
        let (mut f1, mut f2) = ([0.0f64; 2], [0.0f64; 2]);
        let resonate = |state: &mut [f64; 2], hz: f64, x: f64| {
            let r = 0.995f64;
            let c = 2.0 * r * (std::f64::consts::TAU * hz / rate).cos();
            let y = x + c * state[0] - r * r * state[1];
            state[1] = state[0];
            state[0] = y;
            y
        };
        let raw: Vec<f64> = (0..(seconds * rate) as usize)
            .map(|n| {
                let t = n as f64 / rate;
                let buzz = if n % 400 == 0 { 1.0 } else { 0.0 };
                let syllable = (std::f64::consts::PI * (t * 3.0).fract()).sin().max(0.0).powi(2) * if (t * 3.0) as usize % 4 == 3 { 0.0 } else { 1.0 };
                let x = buzz * syllable;
                resonate(&mut f1, 600.0 + 200.0 * (t * 1.3).sin(), x) + 0.5 * resonate(&mut f2, 1800.0 + 500.0 * (t * 0.7).sin(), x)
            })
            .collect();
        let peak = raw.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        raw.iter().flat_map(|v| [(v / peak * size) as f32; 2]).collect()
    }

    /// The loudness of the left channel past its first second, K-weighted,
    /// over its louder moments (each tenth of a second within 10 dB of the
    /// loudest), dB.
    fn loudness_db(audio: &[f32]) -> f64 {
        let mut weight = KWeight::new(48_000.0);
        let weighted: Vec<f64> = audio.iter().step_by(2).map(|v| f64::from(weight.tick(*v))).collect();
        let blocks: Vec<f64> = weighted[48_000..].chunks(4800).map(|b| b.iter().map(|v| v * v).sum::<f64>() / b.len() as f64).collect();
        let loudest = blocks.iter().fold(0.0f64, |m, v| m.max(*v));
        let kept: Vec<f64> = blocks.into_iter().filter(|p| *p > 0.1 * loudest).collect();
        10.0 * (kept.iter().sum::<f64>() / kept.len() as f64).log10()
    }

    #[test]
    fn the_series_near_zero_is_the_closed_form() {
        // The closed form, worked out where it still has its digits.
        let closed = |q: f64| {
            let coth = 1.0 / q.tanh();
            (coth - 1.0 / q, 1.0 / (q * q) - coth * coth + 1.0)
        };
        for step in 1..=100 {
            let q = 0.05 + 0.2 * step as f64 / 100.0 - 1e-12;
            let ((value, slope), (exact, exact_slope)) = (langevin(q), closed(q));
            assert!((value - exact).abs() < 1e-10 && (slope - exact_slope).abs() < 1e-10, "{q}: {value} {exact}, {slope} {exact_slope}");
            assert_eq!(langevin(-q).0, -value);
        }
        // Either side of where the series hands over, the curve does not step.
        let (below, above) = (langevin(0.25 - 1e-12), langevin(0.25 + 1e-12));
        assert!((below.0 - above.0).abs() < 1e-10 && (below.1 - above.1).abs() < 1e-10);
    }

    #[test]
    fn what_the_tape_leaves_straight_comes_out_flat_at_every_drive_and_rate() {
        // A small sound after a loud one (the level pinned at full scale):
        // a pause, so only the make-up kept in pauses, the same at every
        // frequency.
        for rate in RATES {
            for drive in [0.0, 0.5, 1.0] {
                let spec = TapeSpec { drive, mix: 1.0 };
                let makeup = 20.0 * spec.makeup()[0].log10();
                for hz in [100.0, 1000.0, 10_000.0, 20_000.0] {
                    let gain = gain_db(spec, hz, 0.003, rate, Some(1.0)) - makeup;
                    // Within 0.02 dB: at 20 kHz at 44.1 kHz the way up and
                    // down is at the edge of its band.
                    assert!(gain.abs() < 0.02, "{rate} Hz, drive {drive}, {hz} Hz: {gain:+.4} dB");
                }
            }
        }
    }

    #[test]
    fn at_the_rates_of_a_headset_in_a_call_it_is_flat_and_dies_away() {
        for rate in [8_000, 11_025, 16_000, 22_050, 32_000] {
            // Neither filter rings on: with its corner at half the rate the
            // record lift would for ever.
            let (record, playback) = shelves(f64::from(rate));
            assert!(record[2].abs() < 0.8 && playback[2].abs() < 0.8, "{rate} Hz: {record:?}, {playback:?}");
            let spec = TapeSpec { drive: 0.5, mix: 1.0 };
            let makeup = 20.0 * spec.makeup()[0].log10();
            for part in [0.02, 0.1, 0.25, 0.4] {
                let hz = part * f64::from(rate);
                let gain = gain_db(spec, hz, 0.003, rate, Some(1.0)) - makeup;
                assert!(gain.abs() < 0.05, "{rate} Hz, {hz} Hz: {gain:+.4} dB");
            }
            // The fastest sound there is, loud, then nothing: silence.
            let frames = rate as usize;
            let input: Vec<f32> = (0..2 * frames).flat_map(|n| [if n >= frames { 0.0 } else if n % 2 == 0 { 0.9 } else { -0.9 }; 2]).collect();
            let output = through_at(TapeSpec { drive: 1.0, mix: 1.0 }, rate, &input, None);
            let loudest = output.iter().fold(0.0f32, |most, v| most.max(v.abs()));
            assert!(loudest < 4.0, "{rate} Hz: {loudest}");
            let left = output[3 * frames..].iter().fold(0.0f32, |most, v| most.max(v.abs()));
            assert!(left < 1e-4, "{rate} Hz: {left} left half a second later");
        }
    }

    #[test]
    fn half_taped_and_half_dry_lines_up_at_every_rate() {
        // Were the two a fraction of a sample apart, the top would dip.
        for rate in RATES {
            let spec = TapeSpec { drive: 1.0, mix: 0.5 };
            let expected = 20.0 * (0.5 + 0.5 * spec.makeup()[0]).log10();
            for hz in [1000.0, 10_000.0, 20_000.0] {
                let gain = gain_db(spec, hz, 0.003, rate, Some(1.0)) - expected;
                assert!(gain.abs() < 0.05, "{rate} Hz, {hz} Hz: {gain:+.4} dB");
            }
        }
    }

    #[test]
    fn the_colour_is_the_same_at_every_level() {
        // A tone at -40 dBFS is driven as hard as one at -1 dBFS: its
        // harmonics stand as far under it, within a decibel and a half.
        for drive in [0.0, 0.5, 1.0] {
            let readings: Vec<f64> = [-40.0, -30.0, -20.0, -10.0, -1.0].iter().map(|db: &f64| harmonics_db(drive, 10f64.powf(db / 20.0))).collect();
            let (least, most) = readings.iter().fold((f64::MAX, f64::MIN), |(l, m), v| (l.min(*v), m.max(*v)));
            assert!(most - least < 3.0, "drive {drive}: {readings:?}");
        }
    }

    #[test]
    fn each_turn_of_the_knob_colours_more_and_the_top_is_heavy() {
        let readings: Vec<f64> = [0.0, 0.25, 0.5, 0.75, 1.0].iter().map(|drive| harmonics_db(*drive, 0.1)).collect();
        // Every quarter turn adds harmonics; the bottom is light, the middle
        // a tenth of the tone, the top a quarter.
        assert!(readings.windows(2).all(|pair| pair[1] > pair[0] + 1.5), "{readings:?}");
        assert!(readings[0] < -35.0 && readings[2] > -22.0 && readings[4] > -14.0, "{readings:?}");
    }

    #[test]
    fn a_voice_keeps_its_loudness_all_along_the_knob() {
        // This voice is spikier than a real one, so the tape squashes it a
        // little more than the speech the make-up was fitted to (which
        // keeps within 0.3 dB up to three quarters of the knob): within a
        // decibel and a half there, and among those within one; at the top,
        // made up only in part, quieter by no more than 4 dB. The same at
        // -40 dBFS as near full scale.
        for size in [0.01, 0.5] {
            let input = voice(size, 6.0);
            let dry = loudness_db(&input);
            let changes: Vec<f64> = [0.0, 0.25, 0.5, 0.75, 1.0].iter().map(|drive| loudness_db(&through(TapeSpec { drive: *drive, mix: 1.0 }, 48_000, &input)) - dry).collect();
            let (least, most) = changes[..4].iter().fold((f64::MAX, f64::MIN), |(l, m), v| (l.min(*v), m.max(*v)));
            assert!(least > -1.5 && most < 1.5 && most - least < 1.0, "peak {size}: {changes:?}");
            assert!(changes[4] > -4.0 && changes[4] < 0.5, "peak {size}: {changes:?}");
        }
    }

    #[test]
    fn the_highs_saturate_before_the_lows() {
        let squash = |drive: f32, hz: f64| -gain_db(TapeSpec { drive, mix: 1.0 }, hz, 0.5, 48_000, None);
        for drive in [0.5, 1.0] {
            assert!(squash(drive, 8000.0) > squash(drive, 1000.0) + 0.2, "drive {drive}: {} {}", squash(drive, 8000.0), squash(drive, 1000.0));
        }
    }

    #[test]
    fn a_pause_is_not_taken_for_the_programme() {
        // After a voice, hiss far under it for two seconds: the level holds
        // (the voice's last syllables dying away and the pause together take
        // it down by less than 2.5 dB, where following the hiss would take it
        // down by 40), and at the middle of the knob the hiss goes through
        // straight, only made up. (At the top the tape bends even what lies
        // 30 dB under the programme's level: there the hiss is coloured too,
        // as anything that quiet in the programme is.)
        let spec = TapeSpec { drive: 0.5, mix: 1.0 };
        let mut unit = TapeUnit::new(48_000);
        unit.apply(&Effect::Tape(spec));
        let mut talk = voice(0.3, 3.0);
        unit.run(&mut talk);
        let before = unit.level.level;
        // Kept within the band the tape passes untouched: over 20 kHz the
        // way up and down at 48 kHz takes it away, and its remanence filter
        // works under 20 Hz. White noise through two one-pole low-passes at
        // some 800 Hz, and its steps from sample to sample (nothing at 0 Hz):
        // a hiss that is loudest about 800 Hz and falls away either side.
        let (mut seed, mut darker, mut dark, mut last) = (0x2468_ace1u32, 0.0f32, 0.0f32, 0.0f32);
        let hiss: Vec<f32> = (0..2 * 48_000)
            .flat_map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                darker += 0.1 * ((seed as f32 / u32::MAX as f32 - 0.5) * 0.2 - darker);
                dark += 0.1 * (darker - dark);
                let step = dark - last;
                last = dark;
                [step, step]
            })
            .collect();
        let mut out = hiss.clone();
        unit.run(&mut out);
        let held = 10.0 * (unit.level.level / before).log10();
        assert!(held > -2.5, "{held:.2} dB");
        let (makeup, delay) = (spec.makeup()[0], latency_at(48_000));
        let (mut moved, mut all) = (0.0, 0.0);
        for n in 48_000..2 * 48_000 {
            let dry = f64::from(hiss[2 * (n - delay)]) * makeup;
            moved += (f64::from(out[2 * n]) - dry).powi(2);
            all += dry * dry;
        }
        let changed = 10.0 * (moved / all).log10();
        assert!(changed < -30.0, "{changed:.1} dB");
    }

    #[test]
    fn a_sudden_jump_in_level_does_not_click() {
        // A low tone that jumps 20 dB: what comes out has no more of the
        // highest frequencies (where a click lies) as it jumps than it has
        // once settled. A click would put them out all at once.
        let quiet = tone(150.0, 0.01, 48_000, 2.0);
        let loud = tone(150.0, 0.1, 48_000, 2.0);
        // The loud part starts where the quiet one ends, on the same wave.
        let input: Vec<f32> = quiet.iter().copied().chain(loud.iter().copied()).collect();
        for drive in [0.5, 1.0] {
            let out = through(TapeSpec { drive, mix: 1.0 }, 48_000, &input);
            let left: Vec<f64> = out.iter().step_by(2).map(|v| f64::from(*v)).collect();
            // The third difference: a click shows, a 150 Hz tone and its
            // harmonics hardly.
            let edge = |from: usize, to: usize| (from..to).map(|n| (left[n] - 3.0 * left[n - 1] + 3.0 * left[n - 2] - left[n - 3]).abs()).fold(0.0f64, f64::max);
            let jump = 96_000;
            let dry: Vec<f64> = input.iter().step_by(2).map(|v| f64::from(*v)).collect();
            let edge_dry = |from: usize, to: usize| (from..to).map(|n| (dry[n] - 3.0 * dry[n - 1] + 3.0 * dry[n - 2] - dry[n - 3]).abs()).fold(0.0f64, f64::max);
            let (at_jump, settled) = (edge(jump - 480, jump + 4800), edge(jump + 72_000, jump + 96_000));
            // The jump is a kink in the wave going in: coming out, it may be
            // as sharp as that, made up, and no sharper.
            let makeup = TapeSpec { drive, mix: 1.0 }.makeup()[1];
            let kink = edge_dry(jump - 480, jump + 4800);
            assert!(at_jump < 1.5 * makeup * kink + 2.0 * settled, "drive {drive}: {at_jump:.2e} at the jump, {settled:.2e} settled, {kink:.2e} going in");
        }
    }

    #[test]
    fn it_settles_on_a_first_word_without_a_burst() {
        // A voice out of silence, the very first time, against the same
        // voice through a tape that has already heard it: never louder in
        // any tenth of a second by more than 2 dB, and from a third of a
        // second on, within 2 dB. (This voice is peakier than a real one and
        // comes out up to 1.7 dB louder at the top for a tenth of a second;
        // recorded speech came out at most 0.3 dB louder and 1.5 dB quieter,
        // in 50 ms slices.)
        let input = voice(0.3, 3.0);
        for drive in [0.5, 1.0] {
            let spec = TapeSpec { drive, mix: 1.0 };
            let cold = through(spec, 48_000, &input);
            let twice: Vec<f32> = input.iter().chain(&input).copied().collect();
            let warm = through(spec, 48_000, &twice);
            let warm = &warm[input.len()..];
            let power = |audio: &[f32], tenth: usize| audio[tenth * 9600..(tenth + 1) * 9600].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
            for tenth in 0..20 {
                if power(&input, tenth) < 1e-3 * power(&input, 3) {
                    continue;
                }
                let colder = 10.0 * (power(&cold, tenth) / power(warm, tenth)).log10();
                assert!(colder < 2.0 && (tenth < 3 || colder > -2.0), "drive {drive}, tenth {tenth}: {colder:+.2} dB");
            }
        }
    }

    #[test]
    fn clear_starts_the_tape_afresh_and_keeps_a_learned_level() {
        // Before the level is learned, a clear is a new tape to the bit.
        let spec = TapeSpec { drive: 1.0, mix: 1.0 };
        let mut unit = TapeUnit::new(48_000);
        unit.apply(&Effect::Tape(spec));
        let mut loud = tone(300.0, 0.9, 48_000, 0.2);
        unit.run(&mut loud);
        assert!(unit.level.heard < unit.level_rates.learn);
        unit.clear();
        let mut after = voice(0.05, 1.0);
        let fresh = through(spec, 48_000, &after);
        for block in after.chunks_mut(2 * 480) {
            unit.run(block);
        }
        assert!(after.iter().zip(&fresh).all(|(a, b)| a.to_bits() == b.to_bits()));
        // Once learned, the level stays, and only the tape starts afresh.
        let mut talk = voice(0.3, 2.0);
        unit.run(&mut talk);
        let learned = unit.level;
        unit.clear();
        assert!(unit.level.level == learned.level && unit.level.heard == learned.heard);
        assert!(unit.channels.iter().all(|channel| channel.magnet == Magnet::default()));
    }

    #[test]
    fn switched_off_and_on_in_a_pause_the_next_word_comes_out_as_if_it_had_stayed_on() {
        // A voice, then the tape switched off and on (cleared) in a pause,
        // then the voice again: every tenth of a second of it within half a
        // decibel of a tape that stayed on.
        for drive in [0.5, 1.0] {
            let spec = TapeSpec { drive, mix: 1.0 };
            let first = voice(0.3, 3.0);
            let pause = vec![0.0f32; 2 * 24_000];
            let again = voice(0.3, 2.0);
            let mut stayed = TapeUnit::new(48_000);
            let mut switched = TapeUnit::new(48_000);
            let mut outs = Vec::new();
            for (unit, clear) in [(&mut stayed, false), (&mut switched, true)] {
                unit.apply(&Effect::Tape(spec));
                let (mut a, mut b, mut c) = (first.clone(), pause.clone(), again.clone());
                for block in a.chunks_mut(2 * 480) {
                    unit.run(block);
                }
                for block in b.chunks_mut(2 * 480) {
                    unit.run(block);
                }
                if clear {
                    unit.clear();
                }
                for block in c.chunks_mut(2 * 480) {
                    unit.run(block);
                }
                outs.push(c);
            }
            let power = |audio: &[f32], tenth: usize| audio[tenth * 9600..(tenth + 1) * 9600].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
            for tenth in 0..15 {
                if power(&again, tenth) < 1e-3 * power(&again, 3) {
                    continue;
                }
                let moved = 10.0 * (power(&outs[1], tenth) / power(&outs[0], tenth)).log10();
                assert!(moved.abs() < 0.5, "drive {drive}, tenth {tenth}: {moved:+.2} dB");
            }
        }
    }

    #[test]
    fn the_tape_remembers_a_loud_field_and_forgets_a_quiet_one() {
        // A field brought up and back to nothing: driven hard, the tape keeps
        // some magnetisation (and the harder, the more); gently, none.
        let left_after = |top: f64| {
            let mut magnet = Magnet::default();
            let path: Vec<f64> = (0..=400).map(|n| top * (std::f64::consts::PI * n as f64 / 400.0).sin()).chain([0.0; 4]).collect();
            for h in path {
                magnet.to(h, 1e-3);
            }
            magnet.m
        };
        assert!(left_after(0.2).abs() < 1e-6, "{}", left_after(0.2));
        assert!(left_after(3.0) > 1e-3, "{}", left_after(3.0));
        assert!(left_after(6.0) > left_after(3.0));
    }

    #[test]
    fn the_delay_it_reports_is_the_delay_it_adds() {
        for (rate, frames) in [(44_100, 64), (48_000, 64), (88_200, 59), (96_000, 59), (176_400, 4), (192_000, 4)] {
            let unit = TapeUnit::new(rate);
            assert_eq!(unit.latency(), frames, "{rate}");
            let mut click = vec![0.0f32; 2 * 400];
            click[2 * 100] = 0.01;
            let out = through_at(TapeSpec::default(), rate, &click, Some(1.0));
            let peak = (0..400).max_by(|a, b| out[2 * a].abs().total_cmp(&out[2 * b].abs())).unwrap();
            assert_eq!(peak, 100 + frames, "{rate}");
        }
        assert!((Effect::Tape(TapeSpec::default()).latency_ms() - 64.0 / 48.0).abs() < 1e-6);
    }

    #[test]
    fn silence_lets_the_tape_rest_and_sound_wakes_it() {
        let mut unit = TapeUnit::new(48_000);
        unit.apply(&Effect::Tape(TapeSpec { drive: 1.0, mix: 1.0 }));
        let mut loud = tone(300.0, 0.9, 48_000, 0.2);
        unit.run(&mut loud);
        let mut silence = vec![0.0f32; 2 * 48_000];
        unit.run(&mut silence);
        assert!(unit.quiet >= unit.rest_after);
        // Resting, what comes out is the remanence's offset dying away.
        assert!(silence[silence.len() - 2].abs() < 1e-3);
        let mut again = tone(300.0, 0.9, 48_000, 0.2);
        let dry = again.clone();
        unit.run(&mut again);
        assert!(unit.quiet < unit.rest_after);
        let changed = again.iter().zip(&dry).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(changed > 0.01, "{changed}");
    }

    #[test]
    fn loud_noise_at_the_hottest_drive_stays_sound() {
        // Noise far past full scale (as far as a chain lets anything through
        // to an effect), the tape driven as hard as it goes.
        let mut seed = 0x1357_9bdfu32;
        let mut noise: Vec<f32> = (0..2 * 48_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed as f32 / u32::MAX as f32 - 0.5) * 120.0
            })
            .collect();
        let mut unit = TapeUnit::new(48_000);
        unit.apply(&Effect::Tape(TapeSpec { drive: 1.0, mix: 1.0 }));
        unit.run(&mut noise);
        assert!(noise.iter().all(|sample| sample.is_finite() && sample.abs() < 120.0));
    }

    #[test]
    fn the_same_sound_on_both_sides_comes_out_as_if_each_were_worked_out() {
        // A sound the same on both sides is worked out once; one that differs
        // by the least bit, on each side. Either way each side comes out as
        // it would on its own, to the bit.
        let mono = tone(440.0, 0.8, 48_000, 0.3);
        // Nudged the least bit smaller, so that the louder side, which the
        // level is taken from, stays as it was.
        let mut nudged = mono.clone();
        assert!(nudged[2 * 5000 + 1] != 0.0);
        nudged[2 * 5000 + 1] = f32::from_bits(nudged[2 * 5000 + 1].to_bits() - 1);
        let spec = TapeSpec { drive: 1.0, mix: 1.0 };
        let (both, apart) = (through(spec, 48_000, &mono), through(spec, 48_000, &nudged));
        let alone: Vec<f32> = through(spec, 48_000, &mono.iter().step_by(2).flat_map(|v| [*v, 0.0]).collect::<Vec<_>>()).into_iter().step_by(2).collect();
        assert!(both.chunks(2).zip(&alone).all(|(frame, one)| frame[0].to_bits() == one.to_bits() && frame[1].to_bits() == one.to_bits()));
        assert!(apart.chunks(2).zip(&alone).all(|(frame, one)| frame[0].to_bits() == one.to_bits()));
    }

    #[test]
    fn nonsense_settings_are_held_in_range() {
        let wild = TapeSpec { drive: f32::NAN, mix: 7.0 }.sanitised();
        assert_eq!(wild, TapeSpec { drive: 0.5, mix: 1.0 });
        assert_eq!(TapeSpec { drive: -3.0, mix: f32::INFINITY }.sanitised(), TapeSpec { drive: 0.0, mix: 1.0 });
        let read: TapeSpec = serde_json::from_str("{}").unwrap();
        assert_eq!(read, TapeSpec::default());
    }
}
