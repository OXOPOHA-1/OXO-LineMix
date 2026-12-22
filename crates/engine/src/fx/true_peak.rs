//! True peaks: the highest the sound goes between its samples, once a
//! player turns them back into a wave. A wave that peaks between two
//! samples goes over a ceiling the samples themselves stay under, and a
//! converter or a codec clips it there. Found by rebuilding the wave at
//! eight points between each two samples with a windowed sinc, as ITU-R
//! BS.1770 measures it (there at four). The way of it began as the
//! author's Rebeat's (`loudness::Interpolator`).

/// The rebuilding's length, samples, and how many points it finds between
/// two samples (the sample itself the first). Chosen by measuring the
/// limiter against an independent rebuilding 128 samples long at 16 points
/// (`tests/lab.rs`): with 24 samples at four points, noise came out half a
/// decibel over the ceiling; with 64 at eight, two hundredths; 48 still let
/// six hundredths through. More points than eight changed nothing
/// measurable.
const TAPS: usize = 64;
const POINTS: usize = 8;
/// The Kaiser window's shape: low, so the rebuilding stays true close to
/// half the rate (where a short one reads low and lets peaks over), and
/// still high enough that a steady tone at a quarter of the rate reads
/// within 0.005 dB.
const BETA: f64 = 3.5;

/// Which of the samples held, oldest first, it measures around (the
/// points between run from it to the next), and how far behind the newest
/// that one is, frames.
const CENTRE: usize = TAPS / 2 - 1;
pub(crate) const DELAY: usize = TAPS - 1 - CENTRE;

/// The points come in mirror pairs. Point `p`'s weights, read from the
/// newest sample back, are point `POINTS - p`'s read from the oldest on
/// (the centre sits half a sample before the middle of the samples held),
/// and the middle point is its own mirror. So the samples are folded in
/// half, each added to and taken from its mirror sample, and a pair of
/// points comes from one row of weights for the sums and one for the
/// differences, half the length: half the work of finding each point by
/// itself, and the same values to within rounding. Point 0 is the sample
/// itself and is not worked out.
const HALF: usize = TAPS / 2;
/// Rows of weights for the sums (points 1 to `POINTS / 2`) and for the
/// differences (points 1 to `POINTS / 2 - 1`; the middle point has none).
const SUMS: usize = POINTS / 2;
const DIFFERENCES: usize = POINTS / 2 - 1;
/// The work is done four numbers at a time: the folded samples and each
/// row of weights in groups of four, the four sum rows' totals side by side
/// in one group, the three difference rows' in another.
const GROUPS: usize = HALF / 4;
const _: () = assert!(SUMS == 4 && DIFFERENCES < 4 && HALF.is_multiple_of(4));

/// Room for the candidates to be the loudest sample held.
const CANDIDATES: usize = TAPS + 1;

pub(crate) struct TruePeak {
    /// The folded weights: point `p` (1 to `SUMS`) is its row of `sums`
    /// over the folded sums plus its row of `differences` over the folded
    /// differences, and point `POINTS - p` the first less the second.
    sums: [[f32; HALF]; SUMS],
    differences: [[f32; HALF]; DIFFERENCES],
    /// The most any point can be, for samples no louder than 1: the
    /// largest sum of one point's weights taken all as positive, with room
    /// for rounding.
    bound: f32,
    /// Both channels, each sample written twice, `TAPS` apart: the last
    /// `TAPS` frames are always one unbroken run, from `at` on.
    left: [f32; 2 * TAPS],
    right: [f32; 2 * TAPS],
    at: usize,
    /// The louder channel's largest sample over the frames held: candidates,
    /// oldest first, each louder than the ones after it, with the frame it
    /// came in at. In a sound that only falls every frame held is one, and
    /// the newest comes in before the oldest goes.
    loudest: [(u64, f32); CANDIDATES],
    loudest_head: usize,
    loudest_len: usize,
    count: u64,
}

impl TruePeak {
    pub(crate) fn new() -> Self {
        let sinc = |x: f64| if x == 0.0 { 1.0 } else { x.sin() / x };
        let bessel = |x: f64| {
            // I0 by its series: the terms shrink fast for the values used.
            let (mut sum, mut term, mut k) = (1.0f64, 1.0f64, 1.0f64);
            while term > 1e-12 * sum {
                term *= (x / (2.0 * k)).powi(2);
                sum += term;
                k += 1.0;
            }
            sum
        };
        let half = TAPS as f64 * 0.5;
        let mut sums = [[0.0f32; HALF]; SUMS];
        let mut differences = [[0.0f32; HALF]; DIFFERENCES];
        let mut bound = 1.0f64;
        for point in 1..=SUMS {
            let raw: [f64; TAPS] = std::array::from_fn(|tap| {
                let t = CENTRE as f64 + point as f64 / POINTS as f64 - tap as f64;
                let edge = (t / half).clamp(-1.0, 1.0);
                sinc(t * std::f64::consts::PI) * bessel(BETA * (1.0 - edge * edge).sqrt()) / bessel(BETA)
            });
            // Each point made of weights that add up to one: a steady level
            // reads as itself.
            let total: f64 = raw.iter().sum();
            let weight = |tap: usize| raw[tap] / total;
            let mut most = 0.0f64;
            for k in 0..HALF {
                let (near, far) = (weight(k), weight(TAPS - 1 - k));
                let sum = ((near + far) * 0.5) as f32;
                sums[point - 1][k] = sum;
                // The middle point's `near` and `far` are the same: it has
                // no row of differences.
                let difference = match differences.get_mut(point - 1) {
                    Some(row) => {
                        row[k] = ((near - far) * 0.5) as f32;
                        row[k]
                    }
                    None => 0.0,
                };
                // The weights as they are used, for this point and its
                // mirror alike.
                let (sum, difference) = (f64::from(sum), f64::from(difference));
                most += (sum + difference).abs() + (sum - difference).abs();
            }
            bound = bound.max(most);
        }
        Self {
            sums,
            differences,
            // A point worked out in f32 (the folding, two sums of 32
            // products, and their sum) is off by less than a hundred
            // roundings of its largest possible size: far less than this
            // room.
            bound: (bound * (1.0 + 1e-4)) as f32,
            left: [0.0; 2 * TAPS],
            right: [0.0; 2 * TAPS],
            at: 0,
            loudest: [(0, 0.0); CANDIDATES],
            loudest_head: 0,
            loudest_len: 0,
            count: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.left = [0.0; 2 * TAPS];
        self.right = [0.0; 2 * TAPS];
        self.at = 0;
        self.loudest_head = 0;
        self.loudest_len = 0;
        self.count = 0;
    }

    /// Take a frame; give the frame [`DELAY`] behind it and the true peak
    /// from that frame to the next, both channels.
    ///
    /// Only a peak over `level` matters to the caller. While the loudest
    /// sample held, times the most any point can be made of it, is no more
    /// than `level`, no point between can be over it either: the sample
    /// peak is given and the points are not worked out. That is exact, not
    /// a guess: nothing the caller does with a peak under `level` can tell
    /// the two apart, and the sound stays bit for bit the same. Most of the
    /// time the sound is well under a limiter's ceiling, and this is all
    /// the true peaks cost there.
    #[inline]
    pub(crate) fn push(&mut self, left: f32, right: f32, level: f32) -> ([f32; 2], f32) {
        self.left[self.at] = left;
        self.left[self.at + TAPS] = left;
        self.right[self.at] = right;
        self.right[self.at + TAPS] = right;
        self.at = if self.at + 1 == TAPS { 0 } else { self.at + 1 };

        let louder = left.abs().max(right.abs());
        while self.loudest_len > 0 {
            let back = (self.loudest_head + self.loudest_len - 1) % CANDIDATES;
            if self.loudest[back].1 <= louder {
                self.loudest_len -= 1;
            } else {
                break;
            }
        }
        let back = (self.loudest_head + self.loudest_len) % CANDIDATES;
        self.loudest[back] = (self.count, louder);
        self.loudest_len += 1;
        while self.loudest[self.loudest_head].0 + TAPS as u64 <= self.count {
            self.loudest_head = (self.loudest_head + 1) % CANDIDATES;
            self.loudest_len -= 1;
        }
        self.count += 1;

        const SILENCE: [f32; TAPS] = [0.0; TAPS];
        let left = self.left[self.at..].first_chunk::<TAPS>().unwrap_or(&SILENCE);
        let right = self.right[self.at..].first_chunk::<TAPS>().unwrap_or(&SILENCE);
        let centre = [left[CENTRE], right[CENTRE]];
        let sample_peak = centre[0].abs().max(centre[1].abs());
        if self.loudest[self.loudest_head].1 * self.bound <= level {
            return (centre, sample_peak);
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `between` only asks for SSE, which every x86_64 processor
        // has (the 64-bit instruction set is built on it): it always runs
        // where it was built to run.
        let between = unsafe { self.between(left, right) };
        #[cfg(not(target_arch = "x86_64"))]
        let between = self.between(left, right);
        (centre, sample_peak.max(between))
    }

    /// The largest of the points between, both channels, as a size.
    #[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse"))]
    #[inline]
    fn between(&self, left: &[f32; TAPS], right: &[f32; TAPS]) -> f32 {
        let (left_sums, left_differences) = fold(left);
        let (right_sums, right_differences) = fold(right);
        let sums = self.sums.each_ref().map(|row| dot(&left_sums, &right_sums, row));
        let differences = self.differences.each_ref().map(|row| dot(&left_differences, &right_differences, row));
        // A pair of points is `s + d` and `s - d`: the larger of the two, as
        // a size, is exactly `|s| + |d|`. The middle point has no `d`.
        let sizes = |channel: usize| {
            let [a, b, c, d] = sums.map(|row| row[channel]);
            let [e, f, g] = differences.map(|row| row[channel]);
            Four::totals(a, b, c, d).abs().add(Four::totals(e, f, g, Four::zero()).abs())
        };
        sizes(0).max(sizes(1)).largest()
    }

    /// Never take the short way: for a test that the short way changes
    /// nothing.
    #[cfg(test)]
    pub(crate) fn never_skip(&mut self) {
        self.bound = f32::INFINITY;
    }
}

/// The samples held folded in half: each of the older half added to, and
/// taken from, its mirror in the newer half, four at a time.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse"))]
#[inline]
fn fold(samples: &[f32; TAPS]) -> ([Four; GROUPS], [Four; GROUPS]) {
    let (fours, _) = samples.as_chunks::<4>();
    let mut sums = [Four::zero(); GROUPS];
    let mut differences = [Four::zero(); GROUPS];
    for (group, (sum, difference)) in sums.iter_mut().zip(&mut differences).enumerate() {
        let near = Four::load(&fours[group]);
        let far = Four::load_reversed(&fours[2 * GROUPS - 1 - group]);
        *sum = near.add(far);
        *difference = near.sub(far);
    }
    (sums, differences)
}

/// A row of weights times the folded samples of both channels (each weight
/// fetched once for the two), left as four running sums each:
/// [`Four::totals`] adds them up four rows at once.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse"))]
#[inline]
fn dot(left: &[Four; GROUPS], right: &[Four; GROUPS], weights: &[f32; HALF]) -> [Four; 2] {
    let (weights, _) = weights.as_chunks::<4>();
    let mut totals = [Four::zero(); 2];
    for ((left, right), weight) in left.iter().zip(right).zip(weights) {
        let weight = Four::load(weight);
        totals = [totals[0].add(left.mul(weight)), totals[1].add(right.mul(weight))];
    }
    totals
}

/// Four numbers worked on together. On x86_64 one SSE register: the
/// compiler, left to itself, does these sums one number at a time, at
/// three times the cost.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct Four(std::arch::x86_64::__m128);

#[cfg(target_arch = "x86_64")]
impl Four {
    #[target_feature(enable = "sse")]
    #[inline]
    fn zero() -> Self {
        Self(std::arch::x86_64::_mm_setzero_ps())
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn load(four: &[f32; 4]) -> Self {
        Self(std::arch::x86_64::_mm_setr_ps(four[0], four[1], four[2], four[3]))
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn load_reversed(four: &[f32; 4]) -> Self {
        Self(std::arch::x86_64::_mm_setr_ps(four[3], four[2], four[1], four[0]))
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn add(self, other: Self) -> Self {
        Self(std::arch::x86_64::_mm_add_ps(self.0, other.0))
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn sub(self, other: Self) -> Self {
        Self(std::arch::x86_64::_mm_sub_ps(self.0, other.0))
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self(std::arch::x86_64::_mm_mul_ps(self.0, other.0))
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn abs(self) -> Self {
        use std::arch::x86_64::{_mm_andnot_ps, _mm_set1_ps};
        Self(_mm_andnot_ps(_mm_set1_ps(-0.0), self.0))
    }

    #[target_feature(enable = "sse")]
    #[inline]
    fn max(self, other: Self) -> Self {
        Self(std::arch::x86_64::_mm_max_ps(self.0, other.0))
    }

    /// The largest of the four.
    #[target_feature(enable = "sse")]
    #[inline]
    fn largest(self) -> f32 {
        use std::arch::x86_64::{_mm_cvtss_f32, _mm_max_ps, _mm_max_ss, _mm_movehl_ps, _mm_shuffle_ps};
        let pairs = _mm_max_ps(self.0, _mm_movehl_ps(self.0, self.0));
        _mm_cvtss_f32(_mm_max_ss(pairs, _mm_shuffle_ps::<1>(pairs, pairs)))
    }

    /// Each one's four added up, side by side: `[Σa, Σb, Σc, Σd]`.
    #[target_feature(enable = "sse")]
    #[inline]
    fn totals(a: Self, b: Self, c: Self, d: Self) -> Self {
        use std::arch::x86_64::{_mm_add_ps, _mm_movehl_ps, _mm_movelh_ps, _mm_unpackhi_ps, _mm_unpacklo_ps};
        // [a0+a2, b0+b2, a1+a3, b1+b3], and the same of c and d.
        let ab = _mm_add_ps(_mm_unpacklo_ps(a.0, b.0), _mm_unpackhi_ps(a.0, b.0));
        let cd = _mm_add_ps(_mm_unpacklo_ps(c.0, d.0), _mm_unpackhi_ps(c.0, d.0));
        Self(_mm_add_ps(_mm_movelh_ps(ab, cd), _mm_movehl_ps(cd, ab)))
    }
}

/// Four numbers worked on together, elsewhere: plain, summed in the same
/// order as on x86_64.
#[cfg(not(target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct Four([f32; 4]);

#[cfg(not(target_arch = "x86_64"))]
impl Four {
    fn zero() -> Self {
        Self([0.0; 4])
    }

    fn load(four: &[f32; 4]) -> Self {
        Self(*four)
    }

    fn load_reversed(four: &[f32; 4]) -> Self {
        Self([four[3], four[2], four[1], four[0]])
    }

    fn add(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] + other.0[i]))
    }

    fn sub(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] - other.0[i]))
    }

    fn mul(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] * other.0[i]))
    }

    fn abs(self) -> Self {
        Self(self.0.map(f32::abs))
    }

    fn max(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i].max(other.0[i])))
    }

    fn largest(self) -> f32 {
        let [a, b, c, d] = self.0;
        a.max(c).max(b.max(d))
    }

    fn totals(a: Self, b: Self, c: Self, d: Self) -> Self {
        Self([a, b, c, d].map(|Self([w, x, y, z])| (w + y) + (x + z)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peak_between_samples_is_found() {
        // A quarter of the rate, a quarter turn late: every sample is at
        // 0.707 of the wave's top, which falls between them.
        let mut meter = TruePeak::new();
        let mut most = (0.0f32, 0.0f32);
        for n in 0..2000 {
            let v = (std::f32::consts::FRAC_PI_2 * n as f32 + std::f32::consts::FRAC_PI_4).sin();
            let (centre, peak) = meter.push(v, v, 0.0);
            if n > 100 {
                most = (most.0.max(centre[0].abs()), most.1.max(peak));
            }
        }
        assert!((most.0 - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.001, "samples {}", most.0);
        assert!((most.1 - 1.0).abs() < 0.001, "true peak {}", most.1);
    }

    #[test]
    fn the_folded_pairs_of_points_are_the_points_worked_out_one_by_one() {
        // Each point found by itself in f64, over all the samples held,
        // from the same windowed sinc: the folding may change only rounding.
        let half = TAPS as f64 * 0.5;
        let bessel = |x: f64| (0..40).fold((1.0f64, 1.0f64), |(sum, term), k| {
            let term = term * (x / (2.0 * f64::from(k + 1))).powi(2);
            (sum + term, term)
        }).0;
        let weights: Vec<[f64; TAPS]> = (0..POINTS)
            .map(|point| {
                let raw: [f64; TAPS] = std::array::from_fn(|tap| {
                    let t = CENTRE as f64 + point as f64 / POINTS as f64 - tap as f64;
                    let sinc = if t == 0.0 { 1.0 } else { (t * std::f64::consts::PI).sin() / (t * std::f64::consts::PI) };
                    let edge = (t / half).clamp(-1.0, 1.0);
                    sinc * bessel(BETA * (1.0 - edge * edge).sqrt()) / bessel(BETA)
                });
                let total: f64 = raw.iter().sum();
                raw.map(|w| w / total)
            })
            .collect();
        let mut meter = TruePeak::new();
        let mut held = [[0.0f64; TAPS]; 2];
        let mut seed = 0x1357_9bdfu32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0
        };
        for n in 0..5000 {
            let frame = [next(), next()];
            for (channel, value) in held.iter_mut().zip(frame) {
                channel.rotate_left(1);
                channel[TAPS - 1] = value;
            }
            let (_, peak) = meter.push(frame[0] as f32, frame[1] as f32, 0.0);
            let wanted = weights
                .iter()
                .flat_map(|row| held.iter().map(move |channel| channel.iter().zip(row).map(|(x, w)| x * w).sum::<f64>().abs()))
                .fold(0.0f64, f64::max);
            assert!((f64::from(peak) - wanted).abs() < 1e-5, "frame {n}: {peak} against {wanted}");
        }
    }

    #[test]
    fn a_peak_after_a_long_fall_is_not_passed_over() {
        // A sound falling for more frames than are held, then a tone whose
        // samples stay under the level while its tops, between them, do
        // not. Told that only what is over the level matters, the meter
        // must find every one it finds when it works them all out.
        let level = 0.5f32;
        for fall in [TAPS - 1, TAPS, TAPS + 1, TAPS + 2, 3 * TAPS] {
            let (mut careful, mut quick) = (TruePeak::new(), TruePeak::new());
            let mut over = 0;
            for n in 0..fall + 4 * TAPS {
                let v = if n < fall {
                    0.95 - 0.9 * n as f32 / fall as f32
                } else {
                    0.6 * (std::f32::consts::FRAC_PI_2 * n as f32 + std::f32::consts::FRAC_PI_4).sin()
                };
                let (exact, given) = (careful.push(v, v, 0.0), quick.push(v, v, level));
                assert_eq!(exact.0, given.0);
                if exact.1 > level {
                    over += usize::from(n >= fall + DELAY + 8);
                    assert_eq!(exact.1, given.1, "a fall of {fall}, frame {n}");
                } else {
                    assert!(given.1 <= level, "a fall of {fall}, frame {n}: {}", given.1);
                }
            }
            assert!(over > TAPS, "a fall of {fall}: the tone's tops are over the level, {over} times");
        }
    }

    #[test]
    fn a_steady_level_reads_as_itself_a_frame_set_back() {
        let mut meter = TruePeak::new();
        let mut last = ([0.0f32; 2], 0.0f32);
        for n in 0..200 {
            last = meter.push(0.5, if n == 50 { -0.25 } else { 0.5 }, 0.0);
            if n == 50 + DELAY {
                assert_eq!(last.0, [0.5, -0.25]);
            }
        }
        assert!((last.1 - 0.5).abs() < 1e-4, "{}", last.1);
    }

    #[test]
    fn a_high_tone_near_half_the_rate_reads_within_a_few_hundredths_of_a_decibel() {
        // 20 kHz at 48 kHz, its top wandering between the samples: the
        // rebuilding of 24 samples at four points read it 0.22 dB low.
        let mut meter = TruePeak::new();
        let mut most = 0.0f32;
        for n in 0..48_000 {
            let v = (std::f64::consts::TAU * 20_000.0 / 48_000.0 * n as f64 + 0.3).sin() as f32;
            let (_, peak) = meter.push(v, -v, 0.0);
            if n > 200 {
                most = most.max(peak);
            }
        }
        let db = 20.0 * most.log10();
        assert!(db.abs() < 0.05, "{db:.3} dB");
    }
}
