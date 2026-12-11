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
            tune: 0.0,
            tune_notes: 0,
            tune_speed: 0.0,
            tune_target: 0.0,
            tune_offset: 0.0,
            tune_centre: 0.0,
            tune_hold: TUNE_HOLD,
            tune_centre_seconds: TUNE_CENTRE_SECONDS,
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
        self.held = 0;
        self.register = 0.0;
        self.tune_target = 0.0;
        self.tune_offset = 0.0;
        self.tune_centre = 0.0;
        self.tracked_at = 0;
        self.track.fill(0.0);
        self.low = [0.0; 4];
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
                // consonant, which stays a noise.
                if steady > 0.0 && self.period <= 0.0 {
                    let [_, before, now] = self.found;
                    if before <= 0.0 || now <= 0.0 || (before / now).max(now / before) > 1.15 {
                        steady = 0.0;
                    }
                }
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
        // over.
        let lag = (shortest..longest).find(|lag| scores[*lag] >= 0.88 * best && is_peak(&scores, *lag));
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
        let follows = self.last_centre > 0.0 && gap > f64::from(period) * 0.5 && gap < f64::from(period) * 1.6;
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
            let spacing = if self.monotone > 0.0 { self.rate as f32 / self.monotone } else { period / self.pitch };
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
        let centre = self.mark.round() as i64;
        // The pulse before this one, if the voice has gone on through it.
        let earlier = if voiced && follows { self.before_cut } else { 0 };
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
            f64::from(self.rate as f32 / self.monotone)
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
                    if now < bottom {
                        ratio *= (bottom / now).powf(self.floor_strength);
                    }
                }
                if self.tune > 0.0 && self.tune_notes != 0 {
                    ratio *= self.tuned(self.rate as f32 / self.even * ratio, self.even / ratio);
                }
                f64::from(self.even / ratio)
            }
        };
        if !voiced {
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
        let reach = if between_pulses { self.mark } else { self.mark + f64::from(cut_period) * 0.5 };
        // Squeezed or stretched by the formant ratio.
        // At least twice the spacing, so that grains always overlap: laid
        // further apart than they are long (a voice moved down, its formants
        // up), they would leave gaps that the level dips into, a crackle.
        // Never reaching further than the longest period, which is what has
        // come in past the mark.
        let natural = (2 * half) as f32 / self.formant;
        let widest = 2.0 * self.longest_period as f32 / self.formant;
        let full_length = natural.max(2.0 * spacing as f32).min(widest).round().max(4.0) as usize;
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

