//! From the stream's rate to the network's 16 kHz and back: a low-pass
//! (a windowed sinc) worked out at each new sample's own place in time, so
//! that any two rates fit, with the places' filters laid out beforehand.
//!
//! The filter reaches a millisecond either way, which is what it holds the
//! sound back by, each way. It passes up to 6.4 kHz whole, halves 7.6 kHz
//! and is 80 dB down from 8.9 kHz on: only the top kilohertz of what the
//! network can hear at all folds, onto itself.

use std::sync::OnceLock;

/// The network's rate.
pub(super) const NET_RATE: usize = 16_000;
/// How far the filter reaches either way, in samples of the lower rate.
const REACH: usize = 16;
/// Where the filter halves the sound, as a share of the lower rate.
const CUTOFF: f64 = 0.475;
/// Stop-band depth, dB; sets the window's shape.
const ATTENUATION_DB: f64 = 80.0;
/// Points the filter's curve is worked out at for each sample of its reach;
/// between them it is a straight line (off by -95 dB at the most).
const POINTS: usize = 256;
/// Most places between two samples a filter is laid out for: enough for
/// every rate sound cards run at (44.1 kHz has 441). At a stranger one the
/// nearest place is taken.
const MOST_PLACES: usize = 1000;

/// One side of the filter's curve, from the middle out.
fn curve() -> &'static [f32] {
    static CURVE: OnceLock<Vec<f32>> = OnceLock::new();
    CURVE.get_or_init(|| {
        // A Kaiser window; its shape for a given stop-band depth.
        let beta = 0.1102 * (ATTENUATION_DB - 8.7);
        let bessel = |x: f64| {
            let (mut sum, mut term, mut k) = (1.0f64, 1.0f64, 1.0f64);
            while term > sum * 1e-17 {
                term *= (x / (2.0 * k)).powi(2);
                sum += term;
                k += 1.0;
            }
            sum
        };
        (0..=REACH * POINTS + 1)
            .map(|point| {
                let t = point as f64 / POINTS as f64;
                let x = std::f64::consts::TAU * CUTOFF * t;
                let sinc = if x == 0.0 { 1.0 } else { x.sin() / x };
                let edge = 1.0 - (t / REACH as f64).powi(2);
                if edge <= 0.0 { 0.0 } else { (sinc * bessel(beta * edge.sqrt()) / bessel(beta)) as f32 }
            })
            .collect()
    })
}

/// Work the filter's curve out now, on the thread that asks.
pub(super) fn warm() {
    curve();
}

/// A place in the incoming sound: whole samples, and `part` parts of one,
/// of which there are [`Resampler::places`].
#[derive(Clone, Copy, Default)]
struct Place {
    whole: usize,
    part: usize,
}

pub(super) struct Resampler {
    /// From one outgoing sample to the next, incoming samples: `step / places`.
    step: usize,
    places: usize,
    /// Filters laid out, and taps in each: `before` of them up to the place,
    /// `after` past it.
    laid: usize,
    before: usize,
    after: usize,
    taps: Vec<f32>,
    /// The incoming sound, written twice so that a window never wraps.
    ring: Vec<f32>,
    room: usize,
    /// Samples that came in, after `before` zeros ahead of the first.
    came: usize,
    next: Place,
}

impl Resampler {
    /// `held`: samples that may come in before they are asked for.
    pub(super) fn new(from: usize, to: usize, held: usize) -> Self {
        let common = common(from, to);
        let (step, places) = (from / common, to / common);
        // Samples of the lower rate in one incoming sample.
        let narrow = from.min(to) as f64 / from as f64;
        let side = (REACH as f64 / narrow).ceil() as usize;
        let laid = places.min(MOST_PLACES);
        // On a sample exactly, the last tap would be at the filter's end,
        // where it is zero.
        let (before, after) = (side, if laid == 1 { side - 1 } else { side });
        let curve = curve();
        let mut taps = Vec::with_capacity(laid * (before + after));
        for place in 0..laid {
            let first = taps.len();
            let part = place as f64 / laid as f64;
            for tap in 0..before + after {
                let away = ((tap + 1) as f64 - before as f64 - part).abs() * narrow * POINTS as f64;
                let point = away as usize;
                taps.push(match curve.get(point..point + 2) {
                    Some(ends) => ends[0] + (ends[1] - ends[0]) * (away - point as f64) as f32,
                    None => 0.0,
                });
            }
            // A steady level comes out as it was, whatever the place.
            let sum: f32 = taps[first..].iter().sum();
            taps[first..].iter_mut().for_each(|tap| *tap /= sum);
        }
        let room = before + after + held + 1;
        Self { step, places, laid, before, after, taps, ring: vec![0.0; 2 * room], room, came: before, next: Place::default() }
    }

    pub(super) fn clear(&mut self) {
        self.ring.fill(0.0);
        self.came = self.before;
        self.next = Place::default();
    }

    #[inline]
    pub(super) fn push(&mut self, sample: f32) {
        let at = self.came % self.room;
        self.ring[at] = sample;
        self.ring[at + self.room] = sample;
        self.came += 1;
    }

    /// The next outgoing sample, once everything it is made of is in.
    #[inline]
    pub(super) fn pull(&mut self) -> Option<f32> {
        let len = self.before + self.after;
        // The window's first sample is the place's own, less `before`, plus
        // one; with the zeros ahead of the sound, it is never below zero.
        let first = self.next.whole + 1;
        if self.came < first + len {
            return None;
        }
        let nearest = if self.laid == self.places { self.next.part } else { ((self.next.part * self.laid + self.places / 2) / self.places).min(self.laid - 1) };
        let at = first % self.room;
        let sum = super::net::dot(&self.taps[nearest * len..][..len], &self.ring[at..at + len]);
        self.next.part += self.step;
        self.next.whole += self.next.part / self.places;
        self.next.part %= self.places;
        Some(sum)
    }

    /// Samples in hand beyond those the last one pulled was made of.
    #[cfg(test)]
    pub(super) fn spare(&self) -> usize {
        let last = (self.next.whole * self.places + self.next.part - self.step) / self.places;
        self.came - (last + 1 + self.before + self.after)
    }

    /// The last incoming sample that outgoing sample `n` is made of.
    pub(super) fn needs(&self, n: usize) -> usize {
        n * self.step / self.places + self.after
    }

    /// The first outgoing sample that needs incoming sample `n`.
    pub(super) fn first_with(&self, n: usize) -> usize {
        (n.saturating_sub(self.after) * self.places).div_ceil(self.step)
    }
}

fn common(a: usize, b: usize) -> usize {
    if b == 0 { a } else { common(b, a % b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sound` from one rate to another.
    fn moved(sound: &[f32], from: usize, to: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to, 0);
        let mut out = Vec::new();
        for sample in sound {
            resampler.push(*sample);
            while let Some(sample) = resampler.pull() {
                out.push(sample);
            }
        }
        out
    }

    fn tone(rate: usize, hz: f64, samples: usize) -> Vec<f32> {
        (0..samples).map(|n| (std::f64::consts::TAU * hz * n as f64 / rate as f64).sin() as f32).collect()
    }

    fn decibels(sound: &[f32]) -> f32 {
        10.0 * (sound.iter().map(|v| v * v).sum::<f32>() / sound.len() as f32 * 2.0).log10()
    }

    #[test]
    fn a_tone_keeps_its_place_and_level_and_what_would_fold_is_taken_away() {
        for rate in [8000usize, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 384_000] {
            for (from, to) in [(rate, NET_RATE), (NET_RATE, rate)] {
                // Sample n of the outgoing sound is that moment of the
                // incoming one: no delay left in, not even a part of a sample.
                let out = moved(&tone(from, 1000.0, from / 5), from, to);
                let should = tone(to, 1000.0, out.len());
                let off = |out: &[f32]| {
                    let part = to / 50..out.len();
                    decibels(&out[part.clone()].iter().zip(&should[part]).map(|(a, b)| a - b).collect::<Vec<_>>())
                };
                assert!(off(&out) < -70.0, "{from} to {to}: a 1 kHz tone comes out {:.0} dB off", off(&out));
            }
            if rate > NET_RATE {
                for hz in [8900.0, 9500.0, 10_500.0] {
                    let out = moved(&tone(rate, hz, rate / 5), rate, NET_RATE);
                    let left = decibels(&out[NET_RATE / 50..]);
                    assert!(left < -75.0, "{rate}: {hz} Hz folds in at {left:.0} dB");
                }
            }
        }
    }

    #[test]
    fn going_up_leaves_no_mirror_of_the_sound_above_eight_kilohertz() {
        let out = moved(&tone(NET_RATE, 6000.0, 3200), NET_RATE, 48_000);
        // The mirror of 6 kHz is 10 kHz.
        let (mut sin, mut cos) = (0.0f64, 0.0f64);
        let part = &out[960..960 + 7200];
        for (n, v) in part.iter().enumerate() {
            let phase = std::f64::consts::TAU * 10_000.0 * n as f64 / 48_000.0;
            sin += f64::from(*v) * phase.sin();
            cos += f64::from(*v) * phase.cos();
        }
        let level = 20.0 * (2.0 * (sin * sin + cos * cos).sqrt() / part.len() as f64).log10();
        assert!(level < -75.0, "the mirror is at {level:.0} dB");
    }
}
