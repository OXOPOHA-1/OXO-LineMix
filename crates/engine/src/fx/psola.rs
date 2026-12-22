//! The pitch of a voice and its formants moved apart: pitch-synchronous
//! overlap-add (PSOLA).
//!
//! A voiced sound is a train of pulses from the vocal folds, each one
//! ringing through the throat and the mouth; the ringing (the formants)
//! is what makes a voice a man's or a woman's, the rate of the pulses is
//! its pitch. Here the voice is cut into grains one pulse each, two periods
//! long and faded at both ends, around marks one period apart. Laid down
//! again closer together or further apart, the grains make a higher or a
//! lower voice whose every pulse still rings as before: the pitch moves,
//! the formants stay. Squeezed or stretched each, they ring higher or lower
//! too: the formants move, on their own.
//!
//! The period is found by the correlation of the voice with itself, on a
//! copy taken down to 12 kHz below 1 kHz, every 5 ms. Where there is no
//! period (a hiss, an "s", silence) the grains keep a fixed short spacing
//! and only the formant change applies.
//!
//! The method is classical signal processing, written for this project.

use std::f32::consts::PI;

use crate::dsp::CHANNELS;

/// The lowest and highest pitch a voice is followed at, Hz.
const LOWEST_HZ: f32 = 80.0;
const HIGHEST_HZ: f32 = 500.0;
/// The spacing of grains where no period is heard, s.
const UNVOICED_SECONDS: f32 = 0.005;
/// How often the period is looked for, s.
const TRACK_SECONDS: f32 = 0.005;
/// The rate the period is looked for at.
const TRACK_RATE: f32 = 12_000.0;
/// The most the period may change from one look to the next before the
/// change has to prove itself (see `Psola::run`).
const MAX_LEAP: f32 = 1.45;
/// How much louder than a moment ago a sound that starts is: a new sound,
/// its period found afresh (energy ratio: 15 dB).
const BURST: f32 = 31.6;
/// How far past halfway to another note, semitones, a voice goes before
/// autotune lets go of the one it is singing.
const TUNE_HOLD: f32 = 0.2;
/// The note autotune pulls to is chosen by where the voice sits over about
/// this long, s: a vibrato (some 40 cents either way, five or six times a
/// second) swings past the hold and, chosen moment by moment, the note
/// flipped to its neighbour and back with every swing, a warble that put the
/// voice off the notes as often as on them. A step to another note is still
/// followed within about 60 ms.
const TUNE_CENTRE_SECONDS: f32 = 0.05;
/// How long a stretch of voice the floor takes the register over, s.
const REGISTER_SECONDS: f32 = 0.5;
/// How far below the floor a single note may dip before it is raised on
/// its own, semitones.
const BOTTOM_SEMITONES: f32 = 3.0;
/// A note dipping below the floor is raised on its own only once it is held
/// (see `Psola::lay_grains`): from this long, s, fully this much later; and
/// never in the first of a voiced stretch, s.
const HELD_SECONDS: f32 = 0.15;
const HELD_RAMP_SECONDS: f32 = 0.1;
const ONSET_SECONDS: f32 = 0.08;
/// Where the voice sits is remembered over about this long, s (see
/// `Psola::believed`).
const USUAL_SECONDS: f32 = 2.0;
/// A period this far from the usual one, octaves, is a strange one: as
/// likely the ringing of a vowel, or two periods taken for one, as the voice.
const STRANGE_OCTAVES: f32 = 0.4;
/// How many looks in a row a period far shorter than usual is waited for.
const STRANGE_LOOKS: u32 = 3;
/// A period this near the usual one, octaves, is taken at the first look
/// where a voice starts.
const FAMILIAR_OCTAVES: f32 = 0.25;
/// How good, against the best, the shortest period has to be to be taken:
/// near the usual one, and elsewhere.
const GOOD_ENOUGH: f32 = 0.88;
const GOOD_ENOUGH_STRANGE: f32 = 0.97;
/// How much of its power a voice has to keep where it is cut, or the cut is
/// slid (see `Psola::keep_level`): -5 dB; and, where no cut keeps that much,
/// how much of what the best would keep: -1 dB.
const KEPT: f32 = 0.316;
const NEAR_BEST: f32 = 0.8;
/// The share a new look at what is kept has against those before it, and the
/// most a cut is slid at one pulse, in periods.
const LOOK_SHARE: f32 = 0.7;
const SLIDE_MOST: f32 = 0.15;
/// How alike the voice must be to itself one period on to count as voiced.
const VOICED: f32 = 0.55;
/// Frames kept clear past the end of a grain: the four-point curve that
/// reads between samples reaches two beyond the last.
const MARGIN: usize = 4;
/// The most the formants move either way, as a ratio.
pub const MIN_FORMANT: f32 = 0.7;
pub const MAX_FORMANT: f32 = 1.45;
/// The delay, s: a period of the lowest voice, and a grain stretched by the
/// most the formants go down.
pub(crate) const LATENCY_SECONDS: f32 = 1.0 / LOWEST_HZ + 1.0 / (LOWEST_HZ * MIN_FORMANT);

pub(crate) struct Psola {
    rate: u32,
    /// The input, absolute frame counts mapped into a ring.
    input: [Vec<f32>; CHANNELS],
    /// The output being built, and the weight of the grains laid on each frame.
    output: [Vec<f32>; CHANNELS],
    weight: Vec<f32>,
    ring: usize,
    /// Frames taken in so far.
    taken: u64,
    /// Where the next analysis mark and the next grain go, absolute frames.
    mark: f64,
    place: f64,
    /// The frame to be given out next.
    given: u64,
    latency: usize,
    longest_period: usize,
    /// The period heard now, frames, 0 for none; and when it was last looked for.
    period: f32,
    /// The last three periods found (0 for none): the one used is their
    /// middle, so that one wrong reading (an octave off, a gap) does not
    /// break a voice.
    found: [f32; 3],
    /// How much of its power the voice keeps, by where in its period it is
    /// cut: the mean over the period, and how far above it at the cut there
    /// is and a quarter of a period on; none before the first look.
    keeps: Option<[f32; 3]>,
    /// How far the cut has been slid from where it was when the voice
    /// started, frames, up to half a period either way.
    slid: f32,
    /// The period the voice usually has, frames (0 till one is heard), over
    /// how many looks it was taken, and how many looks in a row have now
    /// heard one far shorter.
    usual: f32,
    usual_looks: f32,
    strange: u32,
    /// Where the last grain was cut, absolute frames.
    last_centre: f64,
    tracked_at: u64,
    /// The copy the period is looked for on: one sample of it every
    /// `step` frames, through a low pass.
    track: Vec<f32>,
    track_at: usize,
    track_step: usize,
    track_count: usize,
    low: [f64; 4],
    low_c: [f64; 5],
    /// What is asked: pitch and formants, as ratios; a fixed pitch instead
    /// (Hz), for a robot.
    pitch: f32,
    formant: f32,
    monotone: f32,
    /// How far of the way to the one note the pitch is held, 0 to 1: at 1
    /// the note alone, below it the voice's own tune flattened towards it.
    monotone_share: f32,
    grain: Vec<f32>,
    /// The spacing the grains of a voice are laid at, before the pitch
    /// moves it, evened out from one pulse to the next; 0 where none is.
    even: f32,
    /// How much of each new spacing is left out of `even`, 0 to 1 (see
    /// [`Psola::shape`]).
    evening: f32,
    /// Where the pulse before this one was cut, 0 for none.
    before_cut: i64,
    /// Grains between two pulses are made of both (see [`Psola::shape`]).
    interpolate: bool,
    /// The lowest a voice is laid at, Hz (0: as moved), and how much of the
    /// way up to it is taken, 0 to 1.
    floor: f32,
    floor_strength: f32,
    /// Looks the last period is kept for after the voice is lost (see
    /// [`Psola::shape`]), and how many have passed.
    hold: u32,
    held: u32,
    /// Where the voice moved sits of late (log2 Hz, 0 for not yet): its
    /// register, which the floor raises as a whole (see `Psola::shape`).
    register: f32,
    /// How long the voice has gone on since it last had no period, and how
    /// long it has dipped below the floor, s; and how much (log2 of the
    /// ratio) its notes have been raised on their own of late, once held.
    voiced_for: f32,
    dipped_for: f32,
    raised: f32,
    /// Autotune: how much of the way to the note it is pulled (0 for none),
    /// the notes of the scale (a bit for each of the twelve, C first), how
    /// fast it gets there (s, 0 at once), and where it is: the note pulled
    /// to (MIDI, 0 for none) and how far it has been pulled (semitones).
    tune: f32,
    tune_notes: u16,
    tune_speed: f32,
    tune_target: f32,
    tune_offset: f32,
    /// Where the voice sits, smoothed (a note, 0 for none yet).
    tune_centre: f32,
    /// How far past the middle between two notes the voice must go to be
    /// pulled to the other, and over how long where it sits is smoothed, s:
    /// [`TUNE_HOLD`] and [`TUNE_CENTRE_SECONDS`], less as autotune is made
    /// harder.
    tune_hold: f32,
    tune_centre_seconds: f32,
    /// How loud the last look heard it (energy of the copy the period is
    /// looked for on), and whether this one heard a sound start.
    last_energy: f32,
    burst: bool,
}

impl Psola {
    pub(crate) fn new(rate: u32) -> Self {
        let rate = rate.max(8000);
        let longest_period = (rate as f32 / LOWEST_HZ).ceil() as usize;
        // A grain reaches a period either side of its mark, stretched by the
        // most the formants go down; the newest mark waits for a period of
        // sound after it.
        let latency = longest_period + (longest_period as f32 / MIN_FORMANT).ceil() as usize + MARGIN + 2;
        let ring = (latency * 4).next_power_of_two().max(4096);
        let track_step = ((rate as f32 / TRACK_RATE).round() as usize).max(1);
        let track_len = ((2.0 * TRACK_RATE / LOWEST_HZ) as usize + 8).next_power_of_two();
        let band = super::eq::Band::new(super::eq::BandKind::LowPass, 1000.0, 0.0, std::f32::consts::FRAC_1_SQRT_2);
        Self {
            rate,
            input: [vec![0.0; ring], vec![0.0; ring]],
            output: [vec![0.0; ring], vec![0.0; ring]],
            weight: vec![0.0; ring],
            ring,
            taken: 0,
            mark: 0.0,
            place: 0.0,
            given: 0,
            latency,
            longest_period,
            period: 0.0,
            found: [0.0; 3],
            last_centre: f64::MIN,
            tracked_at: 0,
            track: vec![0.0; track_len],
            track_at: 0,
            track_step,
            track_count: 0,
            low: [0.0; 4],
            low_c: super::eq::coefficients(&band, f64::from(rate)),
            pitch: 1.0,
            formant: 1.0,
            monotone: 0.0,
            monotone_share: 1.0,
            grain: Vec::with_capacity(4 * longest_period),
            even: 0.0,
            evening: 0.0,
            before_cut: 0,
            interpolate: false,
            floor: 0.0,
            floor_strength: 0.0,
            hold: 0,
            held: 0,
            register: 0.0,
            voiced_for: 0.0,
            dipped_for: 0.0,
            raised: 0.0,
            tune: 0.0,
            tune_notes: 0,
            tune_speed: 0.0,
            tune_target: 0.0,
            tune_offset: 0.0,
            tune_centre: 0.0,
            tune_hold: TUNE_HOLD,
            tune_centre_seconds: TUNE_CENTRE_SECONDS,
            keeps: None,
            slid: 0.0,
            usual: 0.0,
            usual_looks: 0.0,
            strange: 0,
            last_energy: 0.0,
            burst: false,
        }
    }

    /// Move the pitch by `pitch` and the formants by `formant` (ratios), or
    /// with `monotone` above zero hold the pitch at that many Hz.
    pub(crate) fn set(&mut self, pitch: f32, formant: f32, monotone: f32) {
        self.pitch = if pitch.is_finite() { pitch.clamp(0.25, 4.0) } else { 1.0 };
        self.formant = if formant.is_finite() { formant.clamp(MIN_FORMANT, MAX_FORMANT) } else { 1.0 };
        self.monotone = if monotone.is_finite() { monotone.clamp(0.0, HIGHEST_HZ) } else { 0.0 };
    }

    /// How far of the way to the one note the pitch is held (see
    /// `monotone_share`); 1 unless set.
    pub(crate) fn hold_note(&mut self, share: f32) {
        self.monotone_share = if share.is_finite() { share.clamp(0.0, 1.0) } else { 1.0 };
    }

    /// The spacing of the pulses of a voice held at one note: the note's
    /// own, or, held only part of the way, between the spacing the voice
    /// would have (`own`) and the note's, evenly by pitch.
    fn note_spacing(&self, own: f32) -> f32 {
        let note = self.rate as f32 / self.monotone;
        if self.monotone_share >= 1.0 || own <= 0.0 { note } else { own * (note / own).powf(self.monotone_share) }
    }

    /// How a voice moved up is to be smoothed, so that it sounds like
    /// another voice rather than one sped up:
    ///
    /// * `evening`, 0 to 1: a man's voice is uneven from one pulse to the
    ///   next; laid down as unevenly a pitch higher, it sounds sped up. The
    ///   spacing of the pulses is evened out by this much.
    /// * `interpolate`: a voice moved up uses some pulses twice and some
    ///   once, in a ragged pattern that a rough voice makes heard (it
    ///   chews, or rattles). Each grain is made instead of the two pulses
    ///   it falls between, alike.
    /// * `floor` Hz, `strength` 0 to 1: where it sits lower than the floor
    ///   over the last half second, a voice is raised that much of the way
    ///   to it, the whole phrase together; a single note dipping far below
    ///   is raised on its own. A woman's voice is not heard below about
    ///   245 Hz, a man's raised is.
    /// * `hold` seconds: a voice lost at the end of a sound (as it fades, or
    ///   creaks) keeps its last period this long. Cut up the other way at
    ///   once, it is heard unmoved for a moment, a crackle.
    pub(crate) fn shape(&mut self, evening: f32, interpolate: bool, floor: f32, strength: f32, hold: f32) {
        self.evening = if evening.is_finite() { evening.clamp(0.0, 0.95) } else { 0.0 };
        self.interpolate = interpolate;
        self.floor = if floor.is_finite() { floor.clamp(0.0, HIGHEST_HZ * 4.0) } else { 0.0 };
        self.floor_strength = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
        self.hold = if hold.is_finite() { (hold.clamp(0.0, 0.1) / TRACK_SECONDS).round() as u32 } else { 0 };
    }

    /// Autotune: pull the voice `strength` (0 to 1) of the way to the nearest
    /// note among `notes` (a bit for each of the twelve, C first; none for
    /// no autotune), getting there in about `speed` seconds (0: at once).
    pub(crate) fn tune(&mut self, strength: f32, notes: u16, speed: f32) {
        self.tune = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
        self.tune_notes = notes & 0x0fff;
        self.tune_speed = if speed.is_finite() { speed.clamp(0.0, 2.0) } else { 0.0 };
    }

    /// Autotune made harder than landing on the notes, 0 to 1: the note is
    /// chosen from the voice as it is rather than smoothed, and left as
    /// soon as the voice is past halfway to another. At 1 a slide or the
    /// tune of speech goes up and down in clean steps, and a vibrato near
    /// the middle flips between two notes: the hard sound of rap.
    pub(crate) fn tune_hardness(&mut self, hardness: f32) {
        let hardness = if hardness.is_finite() { hardness.clamp(0.0, 1.0) } else { 0.0 };
        self.tune_hold = TUNE_HOLD * (1.0 - hardness);
        self.tune_centre_seconds = TUNE_CENTRE_SECONDS * (1.0 - hardness);
    }

    /// Frames of delay.
    pub(crate) fn latency(&self) -> usize {
        self.latency
    }

    pub(crate) fn clear(&mut self) {
        for channel in 0..CHANNELS {
            self.input[channel].fill(0.0);
            self.output[channel].fill(0.0);
        }
        self.weight.fill(0.0);
        self.taken = 0;
        self.mark = 0.0;
        self.place = 0.0;
        self.given = 0;
        self.period = 0.0;
        self.found = [0.0; 3];
        self.last_centre = f64::MIN;
        self.even = 0.0;
        self.before_cut = 0;
        self.keeps = None;
        self.slid = 0.0;
        self.held = 0;
        self.register = 0.0;
        self.voiced_for = 0.0;
        self.dipped_for = 0.0;
        self.raised = 0.0;
        self.tune_target = 0.0;
        self.tune_offset = 0.0;
        self.tune_centre = 0.0;
        self.tracked_at = 0;
        self.track.fill(0.0);
        self.low = [0.0; 4];
        self.usual = 0.0;
        self.usual_looks = 0.0;
        self.strange = 0;
        self.last_energy = 0.0;
        self.burst = false;
    }

    pub(crate) fn run(&mut self, stereo: &mut [f32]) {
        let mask = self.ring - 1;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            // In.
            let at = (self.taken as usize) & mask;
            for (channel, sample) in frame.iter().enumerate() {
                self.input[channel][at] = if sample.is_finite() { *sample } else { 0.0 };
            }
            self.listen(0.5 * (frame[0] + frame[1]));
            self.taken += 1;
            if self.taken >= self.tracked_at + (TRACK_SECONDS * self.rate as f32) as u64 {
                self.tracked_at = self.taken;
                let found = self.find_period();
                // A sound that starts (a consonant breaking a pause) has
                // nothing to do with the period heard before it: kept, it
                // lays the burst of the consonant down as a tone, a beep.
                if self.burst {
                    self.period = 0.0;
                }
                self.found = [self.found[1], self.found[2], found];
                let mut steady = steady(self.found);
                // A voice does not leap an octave in a moment; a squeak or a
                // warble does (a harmonic heard where a voice starts after a
                // pause, a period twice over as it fades). A leap is taken
                // only once three looks in a row agree on it; till then the
                // period is held.
                if steady > 0.0 && self.period > 0.0 && (steady / self.period).max(self.period / steady) > MAX_LEAP {
                    let agree = self.found.iter().all(|found| *found > 0.0 && (found / steady).max(steady / found) < 1.15);
                    if !agree {
                        steady = 0.0;
                    }
                }
                // A voice starting after a pause is taken once two looks in a
                // row agree on it: a single one is as likely the burst of a
                // consonant, which stays a noise. Unless it is the pitch this
                // voice usually has, which a burst hits only by chance: that
                // is taken at once, or the first pulse of a syllable goes out
                // unmoved, a man's grunt before a woman's vowel.
                if self.period <= 0.0 && self.octaves_from_usual(found).is_some_and(|off| off.abs() < FAMILIAR_OCTAVES) {
                    steady = found;
                } else if steady > 0.0 && self.period <= 0.0 {
                    let [_, before, now] = self.found;
                    if before <= 0.0 || now <= 0.0 || (before / now).max(now / before) > 1.15 {
                        steady = 0.0;
                    }
                }
                let steady = self.believed(steady);
                if steady > 0.0 {
                    self.period = steady;
                    self.held = 0;
                } else if self.period > 0.0 && self.held < self.hold {
                    self.held += 1;
                } else {
                    self.period = 0.0;
                }
            }
            // Grains, as far as the sound taken in allows.
            while self.mark + ((self.longest_period + MARGIN) as f64) < (self.taken as f64) {
                self.lay_grains();
            }
            // Out, a latency behind.
            let out = if self.taken > self.latency as u64 {
                let index = (self.given as usize) & mask;
                let weight = self.weight[index];
                let mut sample = [0.0f32; CHANNELS];
                for (channel, value) in sample.iter_mut().enumerate() {
                    *value = if weight > 1e-6 { self.output[channel][index] / weight.max(0.5) } else { 0.0 };
                    self.output[channel][index] = 0.0;
                }
                self.weight[index] = 0.0;
                self.given += 1;
                sample
            } else {
                [0.0; CHANNELS]
            };
            frame.copy_from_slice(&out);
        }
    }

    /// Feed the copy the period is looked for on.
    fn listen(&mut self, mid: f32) {
        let c = &self.low_c;
        let x = f64::from(mid);
        let y = c[0] * x + self.low[0];
        self.low[0] = c[1] * x - c[3] * y + self.low[1];
        self.low[1] = c[2] * x - c[4] * y;
        self.track_count += 1;
        if self.track_count >= self.track_step {
            self.track_count = 0;
            let len = self.track.len();
            self.track[self.track_at] = y as f32;
            self.track_at = (self.track_at + 1) % len;
        }
    }

    /// How far a period is from the one the voice usually has, octaves; none
    /// while either is not known.
    fn octaves_from_usual(&self, period: f32) -> Option<f32> {
        (period > 0.0 && self.usual > 0.0).then(|| (period / self.usual).log2())
    }

    /// The period to go by when `steady` is heard, and the usual one learnt
    /// from it.
    ///
    /// A vowel's ringing repeats itself too, two to four times in a period,
    /// and where the voice starts, fades or closes its lips it is heard
    /// instead of the voice for 10 to 25 ms: the pitch leapt an octave or two
    /// up and back, a croak (1.5 s of it in 70 s of nine people talking).
    /// So a period far shorter than usual has to last before it is gone by.
    /// Till then the voice goes on as it was, or as it usually is.
    fn believed(&mut self, steady: f32) -> f32 {
        let Some(off) = self.octaves_from_usual(steady) else {
            if steady > 0.0 {
                self.usual = steady;
                self.usual_looks = 1.0;
            } else if self.period <= 0.0 {
                self.strange = 0;
            }
            return steady;
        };
        self.strange = if off < -STRANGE_OCTAVES { self.strange + 1 } else { 0 };
        if (1..=STRANGE_LOOKS).contains(&self.strange) {
            let going_on = self.octaves_from_usual(self.period).is_some_and(|off| off.abs() < STRANGE_OCTAVES);
            return if going_on { self.period } else { self.usual };
        }
        self.usual_looks = (self.usual_looks + 1.0).min(USUAL_SECONDS / TRACK_SECONDS);
        self.usual *= (steady / self.usual).powf(1.0 / self.usual_looks);
        steady
    }

    /// The period of what was heard last, frames; 0 where there is none.
    fn find_period(&mut self) -> f32 {
        let len = self.track.len();
        let step = self.track_step as f32;
        let shortest = ((TRACK_RATE / HIGHEST_HZ) as usize).max(2);
        let longest = (TRACK_RATE / LOWEST_HZ) as usize;
        let window = longest;
        // The newest `window + longest` samples, oldest first.
        let start = (self.track_at + len - window - longest) % len;
        let sample = |i: usize| self.track[(start + i) % len];
        let recent: f32 = (longest..longest + window).map(|i| sample(i) * sample(i)).sum();
        let silent = 1e-7 * window as f32;
        self.burst = recent > self.last_energy.max(silent) * BURST;
        self.last_energy = recent;
        if recent < silent {
            return 0.0;
        }
        let mut scores = [0.0f32; 160];
        let longest = longest.min(scores.len() - 1);
        // Scored a lag further either way than a period is looked for: a
        // period at the very edge is only a peak if its neighbour outside
        // is lower too. Unscored, that neighbour would count as nothing,
        // and the edge would win whenever the voice had no period between:
        // a voice gone low and creaky (under the lowest) was heard at the
        // highest, a squeak, or at the lowest, a growl.
        let mut best = 0.0f32;
        for (lag, slot) in scores.iter_mut().enumerate().take(longest + 1).skip(shortest - 1) {
            let (mut cross, mut earlier) = (0.0f32, 0.0f32);
            for i in longest..longest + window {
                let a = sample(i);
                let b = sample(i - lag);
                cross += a * b;
                earlier += b * b;
            }
            let score = cross / (recent * earlier).sqrt().max(1e-12);
            *slot = score;
            if lag >= shortest && lag < longest {
                best = best.max(score);
            }
        }
        if best < VOICED {
            return 0.0;
        }
        // The shortest lag nearly as good as the best: not a period twice
        // over. Far from where the voice usually is, it has to be as good as
        // the best, or a vowel's ringing is taken for the voice.
        let usual = self.usual / step;
        let (from, to) = (usual * 2f32.powf(-STRANGE_OCTAVES), usual * 2f32.powf(STRANGE_OCTAVES));
        let enough = |lag: usize| if (from..to).contains(&(lag as f32)) { GOOD_ENOUGH } else { GOOD_ENOUGH_STRANGE };
        let lag = (shortest..longest).find(|lag| scores[*lag] >= enough(*lag) * best && is_peak(&scores, *lag));
        let Some(lag) = lag else {
            return 0.0;
        };
        // Refined between neighbours.
        let (a, b, c) = (scores[lag - 1], scores[lag], scores[lag + 1]);
        let shift = if (a - 2.0 * b + c).abs() > 1e-9 { 0.5 * (a - c) / (a - 2.0 * b + c) } else { 0.0 };
        (lag as f32 + shift.clamp(-0.5, 0.5)) * step
    }

    /// The ratio that pulls a voice heard at `hz`, its pulses `spacing`
    /// frames apart, toward the note it is pulled to.
    fn tuned(&mut self, hz: f32, spacing: f32) -> f32 {
        let note = 69.0 + 12.0 * (hz.max(1.0) / 440.0).log2();
        let seconds = spacing / self.rate as f32;
        self.tune_centre = if self.tune_centre > 0.0 && self.tune_centre_seconds > 0.0 {
            self.tune_centre + (note - self.tune_centre) * (1.0 - (-seconds / self.tune_centre_seconds).exp())
        } else {
            note
        };
        let centre = self.tune_centre;
        let allowed = |n: f32| self.tune_notes & (1 << ((n as i32).rem_euclid(12))) != 0;
        // The note being sung is kept until the voice is well past halfway to
        // another: near the middle it would flip from one to the other, a
        // warble.
        if self.tune_target <= 0.0 || (centre - self.tune_target).abs() > 0.5 + self.tune_hold || !allowed(self.tune_target) {
            let round = centre.round();
            let mut best = round;
            let mut distance = f32::MAX;
            for step in 0..=6 {
                for candidate in [round - step as f32, round + step as f32] {
                    if allowed(candidate) && (candidate - centre).abs() < distance {
                        distance = (candidate - centre).abs();
                        best = candidate;
                    }
                }
            }
            self.tune_target = best;
        }
        // The voice itself, moment by moment, is pulled to the note: its
        // vibrato goes too, as far as the strength and speed say.
        let wanted = (self.tune_target - note) * self.tune;
        self.tune_offset = if self.tune_speed <= 0.0 {
            wanted
        } else {
            self.tune_offset + (wanted - self.tune_offset) * (1.0 - (-seconds / self.tune_speed).exp())
        };
        2f32.powf(self.tune_offset / 12.0)
    }

    /// The power of the voice round `at`, and the power it would have laid
    /// down cut there, if it went on for good as it is there: its grains
    /// `spacing` apart, reaching `reach` frames of the input either way.
    fn powers(&self, at: i64, period: f32, spacing: f32, reach: f32) -> (f32, f32) {
        let mask = self.ring - 1;
        let mid = |from: f32| {
            let index = ((at + from.round() as i64).clamp(0, self.taken as i64 - 1) as usize) & mask;
            self.input[0][index] + self.input[1][index]
        };
        let step = (period / 64.0).max(1.0);
        let points = (period / step) as usize;
        let came = (0..points).map(|n| mid(step * n as f32 - period * 0.5).powi(2)).sum::<f32>() / points as f32;
        // One period of what is laid down, in the time of the input: over
        // each point of it all the grains that reach there.
        let apart = spacing * self.formant;
        let points = ((apart / step) as usize).max(8);
        let mut laid = 0.0f32;
        for n in 0..points {
            let point = apart * n as f32 / points as f32;
            let (mut sum, mut weight) = (0.0f32, 1e-6f32);
            let mut from = point - ((reach + point) / apart).floor() * apart;
            while from < reach {
                let window = (0.5 * PI * from / reach).cos().powi(2);
                sum += window * mid(from);
                weight += window;
                from += apart;
            }
            laid += (sum / weight).powi(2);
        }
        (came, laid / points as f32)
    }

    /// Slide the cut along the voice where it would sink cut here, and give
    /// how far, frames. What is in the grains stays where it was: they are
    /// laid further on by as much.
    ///
    /// Where a voice starts, the first cut falls anywhere in its period, and
    /// the cuts after it fall alike. Moved to another pitch, the harmonics of
    /// the voice fall between those it had, and each is made of the two
    /// beside it, as they stand in the grain. Cut far from the pulse, they
    /// stand against each other and cancel: an "m" or an "n" (hardly more
    /// than two harmonics) sank by 9 to 12 dB and swelled back, a croak, that
    /// was there one time and not the next.
    ///
    /// As only neighbours meet, how much is kept goes up and down once round
    /// the period, a cosine: four looks a quarter of a period apart give all
    /// of it. As long as the cut keeps enough it is left alone; where it does
    /// not, it goes to the nearest place that does (never through the worst
    /// one), and back to its own as soon as that will do. Drawn onto the
    /// pulse all the time, it was never still, and that made the top of the
    /// voice rough.
    fn keep_level(&mut self, period: f32, spacing: f32, reach: f32) -> i64 {
        const TURN: f32 = std::f32::consts::TAU;
        let centre = self.mark.round() as i64;
        // As late as there is sound for: to know of a change in time.
        let quarter = 0.25 * period;
        let room = (self.taken as i64 - 1 - MARGIN as i64 - centre) as f32 - reach;
        let late = (room / quarter).floor().clamp(-1.0, 2.0) as i64;
        let (mut came, mut laid) = (0.0f32, [0.0f32; 4]);
        for on in late - 3..=late {
            let (there, kept) = self.powers(centre + (on as f32 * quarter).round() as i64, period, spacing, reach);
            came += 0.25 * there;
            laid[on.rem_euclid(4) as usize] = kept;
        }
        let new = [0.25 * laid.iter().sum::<f32>(), 0.5 * (laid[0] - laid[2]), 0.5 * (laid[1] - laid[3])].map(|value| value / came);
        // Silence, or a sound too loud to square, says nothing.
        if new.iter().any(|value| !value.is_finite()) {
            return 0;
        }
        let first = self.keeps.is_none();
        let old = self.keeps.unwrap_or(new);
        let [mean, here, on] = std::array::from_fn(|n| old[n] + LOOK_SHARE * (new[n] - old[n]));
        // The angles run from the best place to cut.
        let swing = here.hypot(on).max(1e-9);
        let now = (-on).atan2(here);
        let enough = KEPT.min(NEAR_BEST * (mean + swing));
        let widest = ((enough - mean) / swing).clamp(-1.0, 1.0).acos();
        let home = now - TURN * self.slid / period;
        let home = home - TURN * (home / TURN).round();
        let aim = if home.abs() <= widest { home } else { now.clamp(-widest, widest) };
        // Nothing of the voice is laid yet at its first pulse: at once.
        let most = if first { 0.5 } else { SLIDE_MOST };
        let by = (((aim - now) / TURN).clamp(-most, most) * period).round();
        // Never onto sound that has not come in yet.
        let by = by.min((room - 1.0).floor().max(0.0));
        self.mark += f64::from(by);
        self.last_centre += f64::from(by);
        self.place += f64::from(by) / f64::from(self.formant);
        self.slid += by;
        if self.slid.abs() > 0.5 * period {
            self.slid -= period * self.slid.signum();
        }
        let (sin, cos) = (TURN * by / period).sin_cos();
        self.keeps = Some([mean, here * cos + on * sin, on * cos - here * sin]);
        by as i64
    }

    /// Cut the grain at the next mark and lay it down at every place that
    /// falls to it, then move the mark on by a period.
    fn lay_grains(&mut self) {
        let mask = self.ring - 1;
        let voiced = self.period > 0.0;
        let period = if voiced { self.period } else { UNVOICED_SECONDS * self.rate as f32 };
        let half = period.round().max(2.0) as usize;
        // The grain at this mark: two periods, faded at both ends.
        // A voiced grain is cut where the voice looks most like it did at
        // the last cut, a period before: then every grain starts at the same
        // point of its pulse, and laid together they join up cleanly. (The
        // strongest point of each pulse would not do: a voice rings through
        // several peaks nearly as strong, and the cut would jump between
        // them, which rattles.)
        let gap = self.mark - self.last_centre;
        // (Before the first cut `last_centre` is far below any frame. A cut
        // slid back to before the first frame counts as any other: taken for
        // none, the voice would start over and over at one place.)
        let follows = gap > f64::from(period) * 0.5 && gap < f64::from(period) * 1.6;
        if voiced && follows {
            let reach = (f64::from(period) * 0.25).max(1.0) as i64;
            let expected = (self.last_centre + f64::from(period)).round() as i64;
            let previous = self.last_centre.round() as i64;
            let half = (period * 0.5) as i64;
            // How far past its centre a grain cut here reads: a period, or
            // as far as it is stretched to cover its spacing, never past the
            // longest period. A cut further on would read sound that has not
            // come in yet: what the ring still holds from long ago, laid into
            // the voice as a crackle.
            let spacing = if self.monotone > 0.0 { self.note_spacing(period / self.pitch) } else { period / self.pitch };
            let extent = period.max(spacing * self.formant).min(self.longest_period as f32).ceil() as i64 + 3;
            let mid = |at: i64| {
                let index = (at.max(0) as usize) & mask;
                self.input[0][index] + self.input[1][index]
            };
            // Every other point is enough to compare by.
            let mut best = (self.mark.round() as i64, f32::MIN);
            for shift in -reach..=reach {
                let centre = expected + shift;
                if centre + extent + MARGIN as i64 >= self.taken as i64 {
                    continue;
                }
                let mut alike = 0.0f32;
                for k in (-half..half).step_by(2) {
                    alike += mid(centre + k) * mid(previous + k);
                }
                if alike > best.1 {
                    best = (centre, alike);
                }
            }
            self.mark = best.0 as f64;
        }
        // The period as the grains are really cut: from the last cut to this
        // one. The voice is laid down again at that spacing (moved by the
        // pitch), so that nothing drifts against what is in the grains.
        let cut_period = if voiced && follows {
            let actual = (self.mark - self.last_centre) as f32;
            if (actual / period - 1.0).abs() < 0.3 { actual } else { period }
        } else {
            period
        };
        self.last_centre = self.mark;
        let mut centre = self.mark.round() as i64;
        // The pulse before this one, if the voice has gone on through it.
        let mut earlier = if voiced && follows { self.before_cut } else { 0 };
        // Its places: the next ones as far as the mark reaches.
        // A man's voice is uneven from one pulse to the next; laid down as
        // unevenly a pitch higher, it sounds a man's voice sped up rather
        // than a woman's. So the spacing is evened out.
        self.even = if voiced && self.even > 0.0 && (cut_period / self.even - 1.0).abs() < 0.3 {
            self.even + (1.0 - self.evening) * (cut_period - self.even)
        } else if voiced {
            cut_period
        } else {
            0.0
        };
        let spacing = if !voiced {
            period as f64
        } else if self.monotone > 0.0 {
            f64::from(self.note_spacing(self.even / self.pitch))
        } else {
            {
                // Moved as asked, then raised where it would fall too low.
                let mut ratio = self.pitch;
                let heard = self.rate as f32 / self.even * ratio;
                if self.floor > 0.0 {
                    // Raised by where the voice sits over the last half
                    // second, not note by note: the whole phrase goes up, its
                    // tune as it was. Each low note raised on its own flattens
                    // the tune, and a flat voice is a robot's.
                    let seconds = self.even / self.rate as f32;
                    let note = heard.max(1.0).log2();
                    self.register = if self.register > 0.0 { self.register + (note - self.register) * (1.0 - (-seconds / REGISTER_SECONDS).exp()) } else { note };
                    let floor = self.floor.log2();
                    if self.register < floor {
                        ratio *= 2f32.powf((floor - self.register) * self.floor_strength);
                    }
                    // A note that still dips far below is raised on its own.
                    let bottom = self.floor * 2f32.powf(-BOTTOM_SEMITONES / 12.0);
                    let now = self.rate as f32 / self.even * ratio;
                    let lift = if now < bottom { (bottom / now).powf(self.floor_strength) } else { 1.0 };
                    // But only once it is held. A dip that passes (a creak
                    // or a growl for a moment, the restarts of a rolled r,
                    // a syllable starting low) raised on its own jumped up
                    // a few semitones by itself for its tens of milliseconds,
                    // a squeak, and only 2% of creaky moments were moved as
                    // asked (44% moved plainly). The creaks in the speech
                    // measured last under 95 ms (19 in 20); a low note held
                    // past 150 ms is raised on its own, reached over 100 ms,
                    // as before. Till then it is raised as much as the
                    // voice's held notes have been of late.
                    self.voiced_for += seconds;
                    self.dipped_for = if lift > 1.0 { self.dipped_for + seconds } else { 0.0 };
                    let usual = lift.min(2f32.powf(self.raised));
                    let held = (self.dipped_for - HELD_SECONDS) / HELD_RAMP_SECONDS;
                    let start = self.voiced_for < ONSET_SECONDS;
                    let used = if start || held <= 0.0 {
                        usual
                    } else if held < 1.0 {
                        usual * (lift / usual).powf(held)
                    } else {
                        lift
                    };
                    if used > 1.0 {
                        ratio *= used;
                    }
                    if !start && (self.dipped_for == 0.0 || held >= 1.0) {
                        self.raised += (used.log2() - self.raised) * (1.0 - (-seconds / REGISTER_SECONDS).exp());
                    }
                }
                if self.tune > 0.0 && self.tune_notes != 0 {
                    ratio *= self.tuned(self.rate as f32 / self.even * ratio, self.even / ratio);
                }
                f64::from(self.even / ratio)
            }
        };
        if !voiced {
            self.voiced_for = 0.0;
            self.dipped_for = 0.0;
            // A new phrase finds its own note.
            self.tune_target = 0.0;
            self.tune_offset = 0.0;
            self.tune_centre = 0.0;
        }
        // Between this pulse and the one before it, when the voice went on
        // through both: the places up to this pulse are laid now, each from
        // the two pulses alike. A rough voice alternates, a longer pulse
        // then a shorter; laid down faster than it came, in a pattern of its
        // own, the two would beat against it, a rattle (an r rolled through
        // the voice). Halved, the difference is gone.
        let between_pulses = self.interpolate && earlier > 0 && self.monotone <= 0.0;
        // Squeezed or stretched by the formant ratio.
        // At least twice the spacing, so that grains always overlap: laid
        // further apart than they are long (a voice moved down, its formants
        // up), they would leave gaps that the level dips into, a crackle.
        // Never reaching further than the longest period, which is what has
        // come in past the mark.
        let natural = (2 * half) as f32 / self.formant;
        let widest = 2.0 * self.longest_period as f32 / self.formant;
        let full_length = natural.max(2.0 * spacing as f32).min(widest).round().max(4.0) as usize;
        if voiced {
            if !follows {
                (self.keeps, self.slid) = (None, 0.0);
            }
            let by = self.keep_level(period, spacing as f32, full_length as f32 * self.formant * 0.5);
            centre += by;
            if earlier > 0 {
                earlier += by;
            }
        }
        let reach = if between_pulses { self.mark } else { self.mark + f64::from(cut_period) * 0.5 };
        let given = self.given as f64;
        while self.place < reach {
            // A grain that would start where the sound has already gone out
            // is made shorter, to start no earlier than what is still to
            // come: cut off instead, it would begin halfway up its fade, a
            // click. (A voice moved down lays its grains far apart and long.)
            let room = ((self.place - given) * 2.0).floor();
            let length = if room < full_length as f64 { room.max(0.0) as usize & !1 } else { full_length };
            // How far before the mark the grain starts, in the input.
            let before = (length as f32 * self.formant / 2.0).round() as i64;
            if length >= 4 {
                // Laid exactly where it belongs, between samples too: a
                // grain rounded to the nearest sample lands one early or late
                // now and then, which roughens the top of a voice.
                let place = self.place.round() as i64;
                let between = (self.place - place as f64) as f32;
                for channel in 0..CHANNELS {
                    self.grain.clear();
                    for n in 0..length {
                        let u = n as f32 - between;
                        // Where in the input this point of the grain is.
                        let from = (u + 0.5) * self.formant - 0.5;
                        let left = from.floor();
                        let t = from - left;
                        // Never past what has come in (see the cut above).
                        let newest = self.taken as i64 - 1;
                        let input = &self.input[channel];
                        let read = |at: i64| {
                            let index = |offset: i64| ((at - before + left as i64 + offset).clamp(0, newest) as usize) & mask;
                            let (p0, p1, p2, p3) = (input[index(-1)], input[index(0)], input[index(1)], input[index(2)]);
                            // Four points through a smooth curve (Catmull-Rom).
                            p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
                        };
                        let value = if between_pulses {
                            0.5 * (read(centre) + read(earlier))
                        } else {
                            read(centre)
                        };
                        let window = if u <= -0.5 || u >= length as f32 - 0.5 { 0.0 } else { (PI * (u + 0.5) / length as f32).sin().powi(2) };
                        self.grain.push(value * window);
                    }
                    let first = place - (length / 2) as i64;
                    for (n, value) in self.grain.iter().enumerate() {
                        let at = first + n as i64;
                        if at < self.given as i64 {
                            continue;
                        }
                        let index = (at as usize) & mask;
                        self.output[channel][index] += value;
                        if channel == 0 {
                            let u = n as f32 - between;
                            if u > -0.5 && u < length as f32 - 0.5 {
                                self.weight[index] += (PI * (u + 0.5) / length as f32).sin().powi(2);
                            }
                        }
                    }
                }
            }
            self.place += spacing.max(1.0);
        }
        self.before_cut = if voiced { centre } else { 0 };
        self.mark += f64::from(period);
    }
}

/// Whether `scores[lag]` is no lower than its neighbours.
fn is_peak(scores: &[f32], lag: usize) -> bool {
    let left = if lag > 0 { scores[lag - 1] } else { f32::MIN };
    let right = scores.get(lag + 1).copied().unwrap_or(f32::MIN);
    scores[lag] >= left && scores[lag] >= right
}

/// The period to use from the last three found: the middle of those that
/// heard one, when at least two did; else none.
fn steady(found: [f32; 3]) -> f32 {
    // In place, in order (it runs on the sound's thread: no list made).
    let mut voiced = [0.0f32; 3];
    let mut count = 0;
    for period in found.into_iter().filter(|period| *period > 0.0) {
        voiced[count] = period;
        count += 1;
    }
    match count {
        3 => {
            voiced.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            voiced[1]
        }
        // Two that agree (within a fifth) are taken; two an octave apart
        // are not to be trusted, and the newer is kept.
        2 if (voiced[0] / voiced[1]).max(voiced[1] / voiced[0]) < 1.5 => 0.5 * (voiced[0] + voiced[1]),
        2 => voiced[1],
        _ => 0.0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A voice: pulses at `hz` through one clear resonance (a formant) at
    /// 1000 Hz.
    fn vowel(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
        let frames = (rate as f32 * seconds) as usize;
        let mut out = vec![0.0f32; frames];
        let period = rate as f32 / hz;
        let mut next = 0.0f32;
        for (n, value) in out.iter_mut().enumerate() {
            // Each pulse a short soft bump, 1.5 ms wide, as from vocal folds.
            let width = rate as f32 * 0.0015;
            let since = n as f32 - (next - period);
            if n as f32 >= next {
                next += period;
            }
            let since = if since >= 0.0 && since < width { since } else { n as f32 - (next - period) };
            if since >= 0.0 && since < width {
                *value = (PI * since / width).sin().powi(2);
            }
        }
        for (freq, q) in [(1000.0f32, 6.0f32)] {
            let band = super::super::eq::Band::new(super::super::eq::BandKind::BandPass, freq, 0.0, q);
            let c = super::super::eq::coefficients(&band, f64::from(rate));
            let (mut s1, mut s2) = (0.0f64, 0.0f64);
            let input = out.clone();
            for (value, x) in out.iter_mut().zip(input) {
                let x = f64::from(x);
                let y = c[0] * x + s1;
                s1 = c[1] * x - c[3] * y + s2;
                s2 = c[2] * x - c[4] * y;
                *value += y as f32 * 4.0;
            }
        }
        let peak = out.iter().fold(0.0f32, |most, v| most.max(v.abs()));
        out.iter().flat_map(|v| [v / peak * 0.5, v / peak * 0.5]).collect()
    }

    fn run(rate: u32, pitch: f32, formant: f32, input: &[f32]) -> Vec<f32> {
        let mut psola = Psola::new(rate);
        psola.set(pitch, formant, 0.0);
        let mut audio = input.to_vec();
        for block in audio.chunks_mut(480 * CHANNELS) {
            psola.run(block);
        }
        audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect()
    }

    /// The pitch of a voice, Hz, by its correlation with itself.
    fn pitch_of(mono: &[f32], rate: u32) -> f32 {
        let part = &mono[mono.len() / 3..mono.len() / 3 + rate as usize / 5];
        let lags = (rate as usize / 600)..(rate as usize / 60);
        let score = |lag: usize| -> f32 {
            let (mut c, mut a, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for i in lag..part.len() {
                c += part[i] * part[i - lag];
                a += part[i] * part[i];
                b += part[i - lag] * part[i - lag];
            }
            c / (a * b).sqrt().max(1e-12)
        };
        let scores: Vec<(usize, f32)> = lags.map(|lag| (lag, score(lag))).collect();
        let best = scores.iter().map(|(_, s)| *s).fold(0.0f32, f32::max);
        let lag = scores.iter().find(|(_, s)| *s >= 0.97 * best).unwrap().0;
        rate as f32 / lag as f32
    }

    /// The middle of the spectrum between 300 and 4000 Hz, weighted by
    /// power, by a sweep of single frequencies (enough for a test): it rises
    /// when the formants do.
    fn loudest_between(mono: &[f32], rate: u32) -> f32 {
        let part = &mono[mono.len() / 3..mono.len() / 3 + rate as usize / 4];
        let (mut weighted, mut total) = (0.0f64, 0.0f64);
        for step in 15..200 {
            let hz = step as f32 * 20.0;
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (n, v) in part.iter().enumerate() {
                let a = std::f32::consts::TAU * hz * n as f32 / rate as f32;
                re += v * a.cos();
                im += v * a.sin();
            }
            let power = f64::from(re * re + im * im);
            weighted += power * f64::from(hz);
            total += power;
        }
        (weighted / total.max(1e-30)) as f32
    }

    fn run_shaped(rate: u32, pitch: f32, formant: f32, shape: (f32, bool, f32, f32), input: &[f32]) -> Vec<f32> {
        let mut psola = Psola::new(rate);
        psola.set(pitch, formant, 0.0);
        psola.shape(shape.0, shape.1, shape.2, shape.3, 0.0);
        let mut audio = input.to_vec();
        for block in audio.chunks_mut(480 * CHANNELS) {
            psola.run(block);
        }
        audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect()
    }

    fn run_tuned(rate: u32, strength: f32, notes: u16, speed: f32, input: &[f32]) -> Vec<f32> {
        let mut psola = Psola::new(rate);
        psola.set(1.0, 1.0, 0.0);
        psola.tune(strength, notes, speed);
        let mut audio = input.to_vec();
        for block in audio.chunks_mut(480 * CHANNELS) {
            psola.run(block);
        }
        audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect()
    }

    /// A sung line: pulses whose pitch follows `hz(t)`, through a formant.
    pub(crate) fn sung(rate: u32, seconds: f32, hz: impl Fn(f32) -> f32) -> Vec<f32> {
        let frames = (rate as f32 * seconds) as usize;
        let mut out = vec![0.0f32; frames];
        let mut phase = 0.0f32;
        let width = rate as f32 * 0.0015;
        let mut since = f32::MAX;
        for (n, value) in out.iter_mut().enumerate() {
            phase += hz(n as f32 / rate as f32) / rate as f32;
            if phase >= 1.0 {
                phase -= 1.0;
                since = 0.0;
            }
            if since < width {
                *value = (PI * since / width).sin().powi(2);
            }
            since += 1.0;
        }
        let band = super::super::eq::Band::new(super::super::eq::BandKind::BandPass, 1000.0, 0.0, 6.0);
        let c = super::super::eq::coefficients(&band, f64::from(rate));
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for value in out.iter_mut() {
            let x = f64::from(*value);
            let y = c[0] * x + s1;
            s1 = c[1] * x - c[3] * y + s2;
            s2 = c[2] * x - c[4] * y;
            *value += y as f32 * 4.0;
        }
        let peak = out.iter().fold(0.0f32, |most, v| most.max(v.abs()));
        out.iter().flat_map(|v| [v / peak * 0.5, v / peak * 0.5]).collect()
    }

    /// The pitch, Hz, of 40 ms windows every 10 ms.
    pub(crate) fn contour(mono: &[f32], rate: u32) -> Vec<f32> {
        let size = rate as usize / 25;
        let hop = rate as usize / 100;
        (0..(mono.len() - size - rate as usize / 60) / hop)
            .map(|i| {
                let part = &mono[i * hop..i * hop + size + rate as usize / 60];
                let score = |lag: usize| -> f32 {
                    let (mut c, mut a, mut b) = (0.0f32, 0.0f32, 0.0f32);
                    for j in 0..size {
                        c += part[j + lag] * part[j];
                        a += part[j + lag] * part[j + lag];
                        b += part[j] * part[j];
                    }
                    c / (a * b).sqrt().max(1e-12)
                };
                let lags = (rate as usize / 600)..(rate as usize / 60);
                let scores: Vec<(usize, f32)> = lags.map(|lag| (lag, score(lag))).collect();
                let best = scores.iter().map(|(_, s)| *s).fold(0.0f32, f32::max);
                // The first lag nearly as good as the best (not a period
                // twice over), then up to the top of its peak.
                let mut i = scores.iter().position(|(_, s)| *s >= 0.95 * best).unwrap();
                while i + 1 < scores.len() && scores[i + 1].1 > scores[i].1 {
                    i += 1;
                }
                // Refined between neighbours.
                let (a, b, c) = (scores[i.saturating_sub(1)].1, scores[i].1, scores[(i + 1).min(scores.len() - 1)].1);
                let shift = if (a - 2.0 * b + c).abs() > 1e-9 { 0.5 * (a - c) / (a - 2.0 * b + c) } else { 0.0 };
                rate as f32 / (scores[i].0 as f32 + shift.clamp(-0.5, 0.5))
            })
            .collect()
    }

    /// A sung line: a note 30 cents sharp of A3, then 30 cents flat of C#4
    /// after a slide, both with a vibrato of 40 cents at 5.5 Hz.
    pub(crate) fn sung_line(rate: u32) -> Vec<f32> {
        sung(rate, 2.0, |t: f32| {
            let note = if t < 0.8 { 57.3 } else if t < 1.0 { 57.3 + (t - 0.8) / 0.2 * 3.4 } else { 60.7 };
            let vibrato = 0.4 * (std::f32::consts::TAU * 5.5 * t).sin();
            440.0 * 2f32.powf((note + vibrato - 69.0) / 12.0)
        })
    }

    /// How far a sung line (left channel of `stereo`, or mono) is from the
    /// nearest notes over its held parts, cents, root mean square.
    pub(crate) fn off_the_notes(mono: &[f32], rate: u32) -> f32 {
        let cents = |hz: f32| {
            let note = 69.0 + 12.0 * (hz / 440.0).log2();
            (note - note.round()) * 100.0
        };
        // Past the first 150 ms of each held note.
        let pitch = contour(mono, rate);
        let held: Vec<f32> = pitch.iter().enumerate().filter(|(i, _)| (25..75).contains(i) || (120..190).contains(i)).map(|(_, hz)| cents(*hz)).collect();
        (held.iter().map(|c| c * c).sum::<f32>() / held.len() as f32).sqrt()
    }

    #[test]
    fn harder_autotune_steps_to_the_next_note_sooner() {
        // A voice steps up a whole tone, A3 to B3: pulled at once, autotune
        // at 100% still smooths where the voice sits over 50 ms before it
        // lets go of A; made hard, it is on B within a pulse or two.
        let rate = 48_000;
        let input = sung(rate, 1.6, |t: f32| if t < 1.0 { 220.0 } else { 246.94 });
        let reached = |hardness: f32| {
            let mut psola = Psola::new(rate);
            psola.set(1.0, 1.0, 0.0);
            psola.tune(1.0, 0x0fff, 0.0);
            psola.tune_hardness(hardness);
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                psola.run(block);
            }
            let mono: Vec<f32> = audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect();
            // 10 ms a look; the step is at look 100 (plus the shifter's delay).
            let pitch = contour(&mono, rate);
            let first = pitch.iter().enumerate().skip(95).find(|(_, hz)| (12.0 * (**hz / 246.94).log2()).abs() < 0.3).map(|(at, _)| at).unwrap();
            first as f32 * 10.0 - 1000.0
        };
        let (soft, hard) = (reached(0.0), reached(1.0));
        assert!(hard + 15.0 < soft, "on the new note {hard} ms after the step made hard, {soft} ms at 100%");
    }

    /// The period gone by, look by look, as Hz (0 for none).
    fn followed(mono: &[f32], rate: u32) -> Vec<f32> {
        let mut psola = Psola::new(rate);
        psola.set(1.8, 1.2, 0.0);
        mono.chunks((TRACK_SECONDS * rate as f32) as usize)
            .map(|look| {
                let mut block: Vec<f32> = look.iter().flat_map(|v| [*v, *v]).collect();
                psola.run(&mut block);
                if psola.period > 0.0 { rate as f32 / psola.period } else { 0.0 }
            })
            .collect()
    }

    /// An "m" from `turn` of a period on: hardly more than two harmonics, at
    /// -20.9 dB.
    fn hum(turn: f32) -> f32 {
        let tone = |k: f32| (std::f32::consts::TAU * k * turn).cos();
        0.1 * (tone(1.0) + 0.8 * tone(2.0) + 0.1 * tone(3.0))
    }

    /// The level of `mono` over each 20 ms, dB.
    fn levels(mono: &[f32], rate: u32) -> Vec<f32> {
        let part = rate as usize / 50;
        mono.chunks_exact(part).map(|part| 10.0 * (part.iter().map(|v| v * v).sum::<f32>() / part.len() as f32 + 1e-12).log10()).collect()
    }

    #[test]
    fn a_hum_keeps_its_level_wherever_the_voice_starts() {
        // Cut far from the pulse its harmonics cancelled, and how loud it
        // came out hung on where in its period it began.
        let (rate, hz) = (48_000u32, 140.0);
        let mut left_alone = 0;
        for start in 0..16 {
            let input: Vec<f32> = (0..rate)
                .flat_map(|n| [if n < rate / 5 { 0.0 } else { hum(hz * n as f32 / rate as f32 + start as f32 / 16.0) }; CHANNELS])
                .collect();
            let mut psola = Psola::new(rate);
            psola.set(1.78, 1.22, 0.0);
            psola.shape(0.8, true, 0.0, 0.0, 0.0);
            let mut audio = input;
            audio.chunks_mut(480 * CHANNELS).for_each(|block| psola.run(block));
            let mono: Vec<f32> = audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect();
            // From 60 ms after it is heard on.
            let after = levels(&mono[rate as usize * 29 / 100..], rate);
            let (low, high) = after.iter().fold((f32::MAX, f32::MIN), |(low, high), level| (low.min(*level), high.max(*level)));
            assert!(low > -27.0, "started at {start}/16, it sank to {low:.1} dB");
            assert!(high - low < 1.5, "started at {start}/16, it swelled from {low:.1} to {high:.1} dB");
            left_alone += usize::from(psola.slid == 0.0);
        }
        // Where it keeps its level the cut is not touched.
        assert!((4..=12).contains(&left_alone), "left alone {left_alone} times in 16");
    }

    #[test]
    fn a_vowel_going_over_into_a_hum_does_not_sink() {
        // The cut good for the vowel need not be good for the "m" after it.
        let (rate, hz) = (48_000u32, 140.0);
        for turned in 0..8 {
            let input: Vec<f32> = (0..rate)
                .flat_map(|n| {
                    let seconds = n as f32 / rate as f32;
                    let vowel = 0.5 * (std::f32::consts::TAU * hz * seconds).cos().max(0.0).powi(7) - 0.09;
                    let along = ((seconds - 0.4) / 0.02).clamp(0.0, 1.0);
                    [vowel * (1.0 - along) + hum(hz * seconds + turned as f32 / 8.0) * along; CHANNELS]
                })
                .collect();
            let out = run_shaped(rate, 1.78, 1.22, (0.8, true, 0.0, 0.0), &input);
            // 40 ms after the vowel is gone, a latency later.
            let after = levels(&out[rate as usize * 49 / 100..], rate);
            let low = after.iter().copied().fold(f32::MAX, f32::min);
            assert!(low > -27.0, "turned by {turned}/8, it sank to {low:.1} dB: {after:.1?}");
        }
    }

    #[test]
    fn a_voice_there_from_the_first_frame_goes_through() {
        // The first cut may be slid back to before the first frame: it must
        // not be laid there again and again.
        for rate in [44_100u32, 48_000, 96_000, 192_000] {
            for start in 0..10 {
                let voice: Vec<f32> = (0..rate / 2)
                    .flat_map(|n| {
                        let turn = 170.0 * n as f32 / rate as f32 + start as f32 / 10.0;
                        [0.2 * (std::f32::consts::TAU * turn).sin().max(0.0).powi(3); CHANNELS]
                    })
                    .collect();
                let out = run_shaped(rate, 1.78, 1.22, (0.8, true, 245.0, 0.6), &voice);
                assert_eq!(out.len(), voice.len() / CHANNELS);
                let part = &out[out.len() / 2..];
                let level = (part.iter().map(|v| v * v).sum::<f32>() / part.len() as f32).sqrt();
                assert!((0.02..0.2).contains(&level), "{rate} Hz, start {start}: {level}");
            }
        }
    }

    #[test]
    fn a_vowels_ringing_heard_for_a_moment_is_not_taken_for_the_voice() {
        // As a voice closes its lips a harmonic near the ringing is nearly
        // all that is left for a while: the pitch leapt to it and back.
        let rate = 48_000;
        let hz = 138.0;
        let voice: Vec<f32> = (0..rate * 2)
            .map(|n| {
                let t = n as f32 / rate as f32;
                // A tenth of a second in every 400 ms.
                let left = if t % 0.4 > 0.3 { 0.25 } else { 1.0 };
                let tone = |k: f32| (std::f32::consts::TAU * hz * k * t).sin();
                0.2 * (left * (tone(1.0) + 0.5 * tone(2.0) + 0.3 * tone(4.0)) + tone(3.0))
            })
            .collect();
        let heard = followed(&voice, rate);
        let leapt = heard.iter().skip(20).filter(|heard| **heard > hz * 1.3).count();
        assert_eq!(leapt, 0, "{leapt} looks of {} an octave or more up", heard.len());
    }

    #[test]
    fn a_voice_that_really_goes_an_octave_up_is_followed() {
        let rate = 48_000;
        let line: Vec<f32> = sung(rate, 2.0, |t| if t < 1.0 { 130.0 } else { 260.0 }).into_iter().step_by(CHANNELS).collect();
        let heard = followed(&line, rate);
        let there = heard.iter().skip(200).position(|heard| (heard / 260.0 - 1.0).abs() < 0.05).expect("never followed") as f32 * TRACK_SECONDS;
        assert!(there < 0.06, "followed after {there} s");
        assert!(heard[220..].iter().all(|heard| (heard / 260.0 - 1.0).abs() < 0.05), "not held");
    }

    #[test]
    fn autotune_holds_its_note_through_a_vibrato() {
        // Chosen moment by moment, the note flipped to its neighbour with
        // every swing of the vibrato: at full strength the voice stayed 26
        // cents off the notes, near the 29 it was sung.
        let rate = 48_000;
        let input = sung_line(rate);
        let sung_off = off_the_notes(&input.iter().step_by(2).copied().collect::<Vec<_>>(), rate);
        assert!(sung_off > 25.0, "the line is sung {sung_off:.1} cents off");
        let hard = off_the_notes(&run_tuned(rate, 1.0, 0x0fff, 0.0, &input), rate);
        assert!(hard < 2.0, "pulled at once: {hard:.1} cents off");
        let soft = off_the_notes(&run_tuned(rate, 1.0, 0x0fff, 0.02, &input), rate);
        assert!(soft < 0.6 * sung_off && soft > hard, "pulled in 20 ms: {soft:.1} cents off");
    }

    #[test]
    fn autotune_puts_a_voice_between_notes_on_the_nearest_one() {
        let rate = 48_000;
        // 230 Hz: between A3 (220) and A#3 (233.1), a fifth of the way from
        // A#3; C major has no A#, its nearest is A.
        let input = vowel(rate, 230.0, 1.5);
        let every = 0x0fff;
        let c_major = [0u16, 2, 4, 5, 7, 9, 11].iter().fold(0, |m, s| m | 1 << s);
        let untouched = pitch_of(&run_tuned(rate, 0.0, 0, 0.0, &input), rate);
        for (strength, notes, speed, wanted) in [
            (1.0f32, every, 0.0f32, 233.08f32),
            (1.0, c_major, 0.0, 220.0),
            (1.0, c_major, 0.05, 220.0),
            (0.5, c_major, 0.0, (230.0f32 * 220.0).sqrt()),
            (0.0, c_major, 0.0, 230.0),
        ] {
            // Against the same voice untouched (the measure reads a little
            // high, the same way for both).
            let heard = pitch_of(&run_tuned(rate, strength, notes, speed, &input), rate) / untouched * 230.0;
            assert!((heard / wanted - 1.0).abs() < 0.006, "strength {strength}, speed {speed}: {heard:.1} Hz, wanted {wanted:.1}");
        }
    }

    #[test]
    fn a_voice_smoothed_still_moves_as_asked() {
        // Evened out and made from neighbouring pulses, a steady voice is
        // moved just as without: the smoothing changes nothing it can hear.
        let rate = 48_000;
        let input = vowel(rate, 130.0, 1.2);
        let output = run_shaped(rate, 1.5, 1.2, (0.8, true, 0.0, 0.0), &input);
        let heard = pitch_of(&output, rate);
        assert!((heard - 195.0).abs() < 9.0, "pitch {heard:.1} Hz, wanted 195");
        // And no quieter than the voice moved without it.
        let level = |out: &[f32]| (out[out.len() / 3..].iter().map(|v| v * v).sum::<f32>() / (out.len() - out.len() / 3) as f32).sqrt();
        let plain = run(rate, 1.5, 1.2, &input);
        assert!(level(&output) > 0.8 * level(&plain), "the voice went quiet: {} against {}", level(&output), level(&plain));
    }

    #[test]
    fn a_voice_that_would_fall_below_the_floor_is_raised_part_of_the_way() {
        // 110 Hz moved by 1.78 is 196 Hz, below a floor of 245: raised 0.6
        // of the way (in ratio), to about 224 Hz. A higher voice is left alone.
        let rate = 48_000;
        let low = run_shaped(rate, 1.78, 1.22, (0.8, true, 245.0, 0.6), &vowel(rate, 110.0, 1.2));
        let heard = pitch_of(&low, rate);
        let wanted = 110.0 * 1.78 * (245.0f32 / (110.0 * 1.78)).powf(0.6);
        assert!((heard - wanted).abs() < 10.0, "pitch {heard:.1} Hz, wanted {wanted:.1}");
        let high = run_shaped(rate, 1.78, 1.22, (0.8, true, 245.0, 0.6), &vowel(rate, 150.0, 1.2));
        let heard = pitch_of(&high, rate);
        assert!((heard - 267.0).abs() < 12.0, "pitch {heard:.1} Hz, wanted 267 (above the floor)");
    }

    #[test]
    fn a_brief_dip_is_raised_as_the_voice_around_it_and_a_held_one_on_its_own() {
        // A voice at 140 Hz dips to 90 Hz, once for 60 ms (a creak that
        // passes) and once for 500 ms (a low note held), raised as a woman:
        // the brief dip comes out moved as the voice around it is, the held
        // one is raised on its own toward the floor once held.
        let rate = 48_000;
        let hz = |t: f32| if (1.0..1.06).contains(&t) || (2.0..2.5).contains(&t) { 90.0 } else { 140.0 };
        let input = sung(rate, 3.0, hz);
        let woman = (0.8, true, 245.0, 0.6);
        let out = run_shaped(rate, 2f32.powf(10.0 / 12.0), 1.22, woman, &input);
        let (heard_in, heard_out) = (contour(&input.iter().step_by(2).copied().collect::<Vec<_>>(), rate), contour(&out, rate));
        // The shifter's delay is about 30 ms: three looks of 10 ms.
        let moved = |at: f32| {
            let i = (at * 100.0) as usize;
            12.0 * (heard_out[i + 3] / heard_in[i]).log2()
        };
        let (around, brief, held) = (moved(0.9), moved(1.03), moved(2.45));
        println!("moved by: around {around:.2} st, brief dip {brief:.2}, held dip at its end {held:.2}");
        assert!((brief - around).abs() < 1.0, "a brief dip moved {brief:.2} st, the voice around it {around:.2}");
        assert!(held > around + 1.0, "a held low note is no longer raised on its own: {held:.2} st, around {around:.2}");
    }

    #[test]
    fn the_pitch_moves_and_the_formants_stay() {
        let rate = 48_000;
        let input = vowel(rate, 120.0, 1.2);
        let before = loudest_between(&input.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>(), rate);
        let output = run(rate, 1.5, 1.0, &input);
        let heard = pitch_of(&output, rate);
        assert!((heard - 180.0).abs() < 9.0, "pitch {heard:.1} Hz, wanted 180");
        let after = loudest_between(&output, rate);
        // Harmonics further apart sample the same formants differently: the
        // middle of the spectrum moves a little, but nowhere near as with them.
        assert!((after / before - 1.0).abs() < 0.2, "formants moved from {before} to {after}");
    }

    #[test]
    fn unmoved_it_gives_the_voice_back() {
        let rate = 48_000;
        let input = vowel(rate, 120.0, 1.2);
        let mut psola = Psola::new(rate);
        psola.set(1.0, 1.0, 0.0);
        let delay = psola.latency();
        let mut audio = input.clone();
        for block in audio.chunks_mut(480 * CHANNELS) {
            psola.run(block);
        }
        println!("place {} mark {} last {} given {} taken {} period {}", psola.place, psola.mark, psola.last_centre, psola.given, psola.taken, psola.period);
        let out: Vec<f32> = audio.chunks_exact(2).map(|f| f[0]).collect();
        let inp: Vec<f32> = input.chunks_exact(2).map(|f| f[0]).collect();
        let snr = |lag: usize| {
            let (mut e, mut p) = (0.0f32, 0.0f32);
            for n in rate as usize / 3..rate as usize {
                e += (out[n] - inp[n - lag]).powi(2);
                p += inp[n - lag].powi(2);
            }
            10.0 * (p / e.max(1e-12)).log10()
        };
        let (best, value) = (0..2 * delay).map(|lag| (lag, snr(lag))).fold((0, f32::MIN), |b, n| if n.1 > b.1 { n } else { b });
        let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        println!("rms in {:.4} out {:.4}", rms(&inp[rate as usize / 3..]), rms(&out[rate as usize / 3..]));
        let bad: Vec<usize> = (rate as usize / 3..rate as usize).filter(|n| (out[*n] - inp[*n - best]).abs() > 0.01).collect();
        println!("bad {} of {}; first {:?}", bad.len(), rate as usize * 2 / 3, bad.iter().take(12).map(|n| (n, n % 400)).collect::<Vec<_>>());
        for n in bad.iter().take(3) { println!("  {n}: out {:.4} in {:.4}", out[*n], inp[*n - best]); }
        for n in [30_000usize, 30_100, 30_200, 30_300] {
            println!("n {n}: out {:.4} in {:.4}", out[n], inp[n - best]);
        }
        println!("unmoved: best lag {best} (latency {delay}), {value:.1} dB");
        assert!(value > 20.0, "unmoved, the voice comes back only {value:.1} dB clean");
    }

    #[test]
    fn a_moved_voice_stays_smooth_from_pulse_to_pulse() {
        // A woman's move: grains cut anywhere would rattle; cut on the pulses,
        // each period of the result is nearly the one before.
        let rate = 48_000;
        let input = vowel(rate, 120.0, 1.2);
        for (pitch, formant) in [(1.0f32, 1.0f32), (2f32.powf(5.0 / 12.0), 1.0), (1.0, 1.15), (2f32.powf(5.0 / 12.0), 1.15)] {
            let output = run(rate, pitch, formant, &input);
            let period = (rate as f32 / (120.0 * pitch)).round() as usize;
            let part = &output[output.len() / 3..output.len() / 3 + rate as usize / 4];
            let alike = |lag: usize| {
                let (mut c, mut a, mut b) = (0.0f32, 0.0f32, 0.0f32);
                for i in lag..part.len() {
                    c += part[i] * part[i - lag];
                    a += part[i] * part[i];
                    b += part[i - lag] * part[i - lag];
                }
                c / (a * b).sqrt().max(1e-12)
            };
            let scan: Vec<(usize, f32)> = (period - 6..=period + 6).map(|lag| (lag, alike(lag))).collect();
            println!("pitch {pitch:.3} formant {formant}: {:?}", scan.iter().map(|(l, a)| format!("{l}:{a:.2}")).collect::<Vec<_>>());
        }
        let output = run(rate, 2f32.powf(5.0 / 12.0), 1.15, &input);
        let period = (rate as f32 / (120.0 * 2f32.powf(5.0 / 12.0))).round() as usize;
        let part = &output[output.len() / 3..output.len() / 3 + rate as usize / 4];
        let best = (period - 3..=period + 3)
            .map(|lag| {
                let (mut c, mut a, mut b) = (0.0f32, 0.0f32, 0.0f32);
                for i in lag..part.len() {
                    c += part[i] * part[i - lag];
                    a += part[i] * part[i];
                    b += part[i - lag] * part[i - lag];
                }
                c / (a * b).sqrt().max(1e-12)
            })
            .fold(0.0f32, f32::max);
        assert!(best > 0.9, "period to period only {best:.2} alike");
    }

    /// Samples that jump far more than those around them: clicks.
    fn clicks(mono: &[f32]) -> usize {
        let steps: Vec<f32> = mono.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        let around = 48;
        (around..steps.len() - around)
            .filter(|n| {
                let local = (steps[n - around..n + around].iter().map(|v| v * v).sum::<f32>() / (2 * around) as f32).sqrt();
                local > 1e-4 && steps[*n] > 8.0 * local
            })
            .count()
    }

    #[test]
    fn a_gliding_voice_with_breaks_comes_out_without_clicks() {
        let rate = 48_000;
        let frames = rate as usize * 3;
        let mut mono = vec![0.0f32; frames];
        let mut phase = 0.0f32;
        let mut seed = 7u32;
        for (n, value) in mono.iter_mut().enumerate() {
            let t = n as f32 / rate as f32;
            // Gliding between 100 and 250 Hz; a hiss from 1.0 to 1.3 s; silence
            // from 2.0 to 2.2 s.
            let hz = 175.0 + 75.0 * (std::f32::consts::TAU * 0.4 * t).sin();
            phase = (phase + hz / rate as f32).fract();
            let voice: f32 = (1..20).map(|h| (std::f32::consts::TAU * phase * h as f32).sin() / h as f32).sum::<f32>() * 0.2;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let hiss = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.1;
            *value = if (1.0..1.3).contains(&t) {
                hiss
            } else if (2.0..2.2).contains(&t) {
                0.0
            } else {
                voice
            };
        }
        let input: Vec<f32> = mono.iter().flat_map(|v| [*v, *v]).collect();
        let before = clicks(&mono);
        for (pitch, formant) in [(2f32.powf(10.0 / 12.0), 1.22), (2f32.powf(-5.0 / 12.0), 0.86), (1.0, 1.0)] {
            let output = run(rate, pitch, formant, &input);
            let after = clicks(&output[rate as usize / 10..]);
            assert!(after <= before + 3, "pitch {pitch:.2}, formants {formant}: {after} clicks, {before} in what came in");
        }
    }

    #[test]
    fn the_formants_move_and_the_pitch_stays() {
        let rate = 48_000;
        let input = vowel(rate, 120.0, 1.2);
        let before = loudest_between(&input.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>(), rate);
        let output = run(rate, 1.0, 1.25, &input);
        let heard = pitch_of(&output, rate);
        assert!((heard - 120.0).abs() < 6.0, "pitch {heard:.1} Hz, wanted 120");
        let after = loudest_between(&output, rate);
        assert!(after > before * 1.1, "formants from {before} only to {after}");
    }

    #[test]
    fn a_robot_holds_one_pitch_and_noise_passes() {
        let rate = 48_000;
        let input = vowel(rate, 120.0, 1.2);
        let mut psola = Psola::new(rate);
        psola.set(1.0, 1.0, 100.0);
        let mut audio = input.clone();
        psola.run(&mut audio);
        let mono: Vec<f32> = audio.chunks_exact(2).map(|f| f[0]).collect();
        let heard = pitch_of(&mono, rate);
        assert!((heard - 100.0).abs() < 5.0, "robot at {heard:.1} Hz");
        // A hiss with no period comes out at about its level.
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..rate as usize)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                [v * 0.2, v * 0.2]
            })
            .collect();
        let out = run(rate, 1.5, 1.0, &noise);
        let power = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32;
        let input_power = power(&noise.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>()[rate as usize / 4..]);
        let change = 10.0 * (power(&out[rate as usize / 4..]) / input_power).log10();
        assert!(change.abs() < 4.0, "noise level changed by {change:.1} dB");
    }
}

