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

/// The lowest and highest pitch a voice is followed at, Hz. A man's voice
/// often falls below 80 Hz at the end of a phrase: followed no lower than
/// that, it would be taken there for a hiss and cut into grains that know
/// nothing of its pulses, which chews the sound.
const LOWEST_HZ: f32 = 60.0;
const HIGHEST_HZ: f32 = 500.0;
/// The spacing of grains where no period is heard, s.
const UNVOICED_SECONDS: f32 = 0.005;
/// How often the period is looked for, s.
const TRACK_SECONDS: f32 = 0.005;
/// The rate the period is looked for at.
const TRACK_RATE: f32 = 12_000.0;
/// The longest period looked for, in samples of the copy it is looked for on.
const LONGEST_LAG: usize = (TRACK_RATE / LOWEST_HZ) as usize;
/// How alike the voice must be to itself one period on to count as voiced.
const VOICED: f32 = 0.55;
/// How little a lag may differ (by the measure in `find_period`) to be the
/// period: the first that differs this little is taken, not the one that
/// differs least. A lag of two periods is nearly as alike as one, sometimes
/// more so; taken for the period, it cuts grains of two pulses each, laid
/// down wrongly, which chews the voice.
const PERIOD_DIP: f32 = 0.2;
/// Where no dip is that deep: how much shallower than the deepest the dip
/// taken may be.
const NEARLY_AS_DEEP: f32 = 0.1;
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
        }
    }

    /// Move the pitch by `pitch` and the formants by `formant` (ratios), or
    /// with `monotone` above zero hold the pitch at that many Hz.
    pub(crate) fn set(&mut self, pitch: f32, formant: f32, monotone: f32) {
        self.pitch = if pitch.is_finite() { pitch.clamp(0.25, 4.0) } else { 1.0 };
        self.formant = if formant.is_finite() { formant.clamp(MIN_FORMANT, MAX_FORMANT) } else { 1.0 };
        self.monotone = if monotone.is_finite() { monotone.clamp(0.0, HIGHEST_HZ) } else { 0.0 };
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
        self.tracked_at = 0;
        self.track.fill(0.0);
        self.low = [0.0; 4];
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
                self.found = [self.found[1], self.found[2], found];
                self.period = steady(self.found);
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
    fn find_period(&self) -> f32 {
        let len = self.track.len();
        let step = self.track_step as f32;
        let shortest = ((TRACK_RATE / HIGHEST_HZ) as usize).max(2);
        let longest = LONGEST_LAG;
        let window = longest;
        // The newest `window + longest` samples, oldest first.
        let start = (self.track_at + len - window - longest) % len;
        let sample = |i: usize| self.track[(start + i) % len];
        let recent: f32 = (longest..longest + window).map(|i| sample(i) * sample(i)).sum();
        if recent < 1e-7 * window as f32 {
            return 0.0;
        }
        // For every lag: how alike the voice is to itself that far back
        // (whether it is a voice at all), and how much it differs, as a share
        // of how much it differs on average at shorter lags: the measure the
        // period is found by, with a dip at the period, one as deep or deeper
        // at its multiples, and nothing like it at its fractions.
        let mut scores = [0.0f32; LONGEST_LAG + 2];
        let mut dips = [1.0f32; LONGEST_LAG + 2];
        let mut best = 0.0f32;
        let mut differs = 0.0f32;
        for lag in 1..=longest {
            let (mut cross, mut earlier) = (0.0f32, 0.0f32);
            for i in longest..longest + window {
                let a = sample(i);
                let b = sample(i - lag);
                cross += a * b;
                earlier += b * b;
            }
            let difference = (recent + earlier - 2.0 * cross).max(0.0);
            differs += difference;
            dips[lag] = difference * lag as f32 / differs.max(1e-12);
            if lag >= shortest {
                let score = cross / (recent * earlier).sqrt().max(1e-12);
                scores[lag] = score;
                best = best.max(score);
            }
        }
        if best < VOICED {
            return 0.0;
        }
        // The first dip deep enough, followed to its bottom. Where none is
        // (a voice changing as it goes, a rough one), the first dip nearly as
        // deep as the deepest: the deepest itself is often two periods.
        let bottom = |mut lag: usize| {
            while lag < longest && dips[lag + 1] < dips[lag] {
                lag += 1;
            }
            lag
        };
        let deepest = (shortest..=longest).map(|lag| dips[lag]).fold(f32::MAX, f32::min);
        let threshold = if deepest < PERIOD_DIP { PERIOD_DIP } else { deepest + NEARLY_AS_DEEP };
        let Some(mut lag) = (shortest..=longest).find(|lag| dips[*lag] <= threshold).map(bottom) else {
            return 0.0;
        };
        // Half a period passes for one when a voice rings strongly at twice
        // its pitch; the voice is then far more alike to itself a lag twice
        // as long.
        if lag * 2 <= longest && scores[lag] < 0.7 {
            let double = (lag * 2 - 2..=(lag * 2 + 2).min(longest)).max_by(|a, b| scores[*a].total_cmp(&scores[*b])).unwrap_or(lag * 2);
            if scores[double] > scores[lag] + 0.2 {
                lag = double;
            }
        }
        if scores[lag] < VOICED {
            return 0.0;
        }
        // Refined between neighbours.
        let (a, b, c) = (dips[lag - 1], dips[lag], dips[(lag + 1).min(longest)]);
        let shift = if (a - 2.0 * b + c).abs() > 1e-9 { 0.5 * (a - c) / (a - 2.0 * b + c) } else { 0.0 };
        (lag as f32 + shift.clamp(-0.5, 0.5)) * step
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
        // Its places: the next ones as far as the mark reaches.
        let spacing = if !voiced {
            period as f64
        } else if self.monotone > 0.0 {
            f64::from(self.rate as f32 / self.monotone)
        } else {
            f64::from(cut_period / self.pitch)
        };
        let reach = self.mark + f64::from(cut_period) * 0.5;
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
                        let index = |offset: i64| ((centre - before + left as i64 + offset).clamp(0, newest) as usize) & mask;
                        let input = &self.input[channel];
                        let (p0, p1, p2, p3) = (input[index(-1)], input[index(0)], input[index(1)], input[index(2)]);
                        // Four points through a smooth curve (Catmull-Rom).
                        let value = p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)));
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
        self.mark += f64::from(period);
    }
}

/// The period to use from the last three found: the middle of those that
/// heard one, when at least two did; else none.
fn steady(found: [f32; 3]) -> f32 {
    let mut voiced: Vec<f32> = found.iter().copied().filter(|period| *period > 0.0).collect();
    match voiced.len() {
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
mod tests {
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

    /// Not a check: a look into a recording, given as a 32-bit float stereo
    /// 48 kHz WAV in LINEMIX_VOICE_WAV, moved by LINEMIX_VOICE_PITCH
    /// semitones with the formants by LINEMIX_VOICE_FORMANT. Writes next to
    /// it the result and the period heard at every look, frames.
    #[test]
    #[ignore]
    fn study_a_voice() {
        let Ok(path) = std::env::var("LINEMIX_VOICE_WAV") else { return };
        let number = |name: &str, default: f32| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
        let (semitones, formant) = (number("LINEMIX_VOICE_PITCH", 10.0), number("LINEMIX_VOICE_FORMANT", 1.22));
        let bytes = std::fs::read(&path).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let mut audio: Vec<f32> = bytes[data..].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        let mut psola = Psola::new(48_000);
        psola.set(2f32.powf(semitones / 12.0), formant, 0.0);
        let mut periods = String::new();
        let mut looked = 0u64;
        for frame in audio.chunks_mut(CHANNELS) {
            psola.run(frame);
            if psola.tracked_at != looked {
                looked = psola.tracked_at;
                periods.push_str(&format!("{} {} {}\n", psola.tracked_at, psola.period, psola.found[2]));
            }
        }
        let mut wav = bytes[..data].to_vec();
        wav.extend(audio.iter().flat_map(|v| v.to_le_bytes()));
        std::fs::write(format!("{path}.out.wav"), wav).unwrap();
        std::fs::write(format!("{path}.periods.txt"), periods).unwrap();
    }
}
