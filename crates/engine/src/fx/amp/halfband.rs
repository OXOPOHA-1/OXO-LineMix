//! Two Kaiser-windowed half-band FIR filters raise the sample rate by four.
//! At 48 kHz, their stopbands attenuate frequencies that could fold below
//! 20 kHz by more than 90 dB. Reading the inner decimator on the earlier
//! phase and the outer on the later phase gives a round trip of 43 frames.
use std::sync::OnceLock;

const OUTER_TAPS: usize = 75;
const INNER_TAPS: usize = 27;
/// Nonzero taps of the convolved phase.
const OUTER_K: usize = OUTER_TAPS.div_ceil(2); // 38
const INNER_K: usize = INNER_TAPS.div_ceil(2); // 14
const KAISER_BETA: f64 = 9.6;

/// Frames of delay of the round trip at the outer rate.
pub const LATENCY: usize = 43;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-17 * sum {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

/// The full half-band impulse response of `n` taps (n = 4m + 3), unity at DC.
pub fn halfband(n: usize) -> Vec<f64> {
    let m = (n - 1) as f64 / 2.0;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - m;
            let sinc =
                if x == 0.0 { 0.5 } else { (std::f64::consts::FRAC_PI_2 * x).sin() / (std::f64::consts::PI * x) };
            let r = x / m;
            sinc * bessel_i0(KAISER_BETA * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(KAISER_BETA)
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h
}

/// The taps of the convolved phase (even indices; the centre tap sits between two of them).
fn phase<const K: usize>(n: usize) -> [f32; K] {
    let h = halfband(n);
    std::array::from_fn(|i| h[2 * i] as f32)
}

fn outer() -> &'static [f32; OUTER_K] {
    static T: OnceLock<[f32; OUTER_K]> = OnceLock::new();
    T.get_or_init(|| phase(OUTER_TAPS))
}
fn inner() -> &'static [f32; INNER_K] {
    static T: OnceLock<[f32; INNER_K]> = OnceLock::new();
    T.get_or_init(|| phase(INNER_TAPS))
}

/// Work both sets of taps out now, on the thread that asks, not on the one
/// that makes the first round trip (the sound's).
pub fn warm() {
    outer();
    inner();
}

/// A mirrored ring of the last K samples (contiguous for the dot product).
#[derive(Clone, Copy)]
struct Ring<const K: usize, const K2: usize> {
    x: [f32; K2],
    pos: usize,
}
impl<const K: usize, const K2: usize> Default for Ring<K, K2> {
    fn default() -> Self {
        Self { x: [0.0; K2], pos: 0 }
    }
}
impl<const K: usize, const K2: usize> Ring<K, K2> {
    #[inline]
    fn push(&mut self, v: f32) {
        self.pos = if self.pos == 0 { K - 1 } else { self.pos - 1 };
        self.x[self.pos] = v;
        self.x[self.pos + K] = v;
    }
    /// The newest K samples, newest first.
    #[inline]
    fn window(&self) -> &[f32; K] {
        self.x[self.pos..self.pos + K].first_chunk::<K>().unwrap()
    }
    /// The sample `d` steps back (0 = newest).
    #[inline]
    fn back(&self, d: usize) -> f32 {
        self.x[self.pos + d]
    }
}

/// A symmetric dot product: taps[i] (w[i] + w[K-1-i]).
#[inline]
fn dot<const K: usize>(taps: &[f32; K], w: &[f32; K]) -> f32 {
    let mut lanes = [0.0f32; 4];
    let half = K / 2;
    let mut i = 0;
    while i + 4 <= half {
        for l in 0..4 {
            lanes[l] += taps[i + l] * (w[i + l] + w[K - 1 - i - l]);
        }
        i += 4;
    }
    let mut s = lanes[0] + lanes[1] + lanes[2] + lanes[3];
    while i < half {
        s += taps[i] * (w[i] + w[K - 1 - i]);
        i += 1;
    }
    s
}

#[derive(Clone, Copy, Default)]
struct Stage<const K: usize, const K2: usize> {
    up: Ring<K, K2>,
    down_odd: Ring<K, K2>,
    down_even: Ring<K, K2>,
}
impl<const K: usize, const K2: usize> Stage<K, K2> {
    /// One sample in, two out (earlier first).
    #[inline]
    fn up(&mut self, x: f32, taps: &[f32; K]) -> [f32; 2] {
        self.up.push(x);
        [2.0 * dot(taps, self.up.window()), self.up.back(K / 2 - 1)]
    }
    /// Two samples in (earlier first), one out, aligned to the later one.
    #[inline]
    fn down(&mut self, [a, b]: [f32; 2], taps: &[f32; K]) -> f32 {
        self.down_even.push(a);
        self.down_odd.push(b);
        dot(taps, self.down_odd.window()) + 0.5 * self.down_even.back(K / 2 - 1)
    }
    /// Two samples in (earlier first), one out, aligned to the earlier one (half a sample of the high rate less
    /// delay than [`Self::down`]).
    #[inline]
    fn down_early(&mut self, [a, b]: [f32; 2], taps: &[f32; K]) -> f32 {
        self.down_even.push(a);
        let y = dot(taps, self.down_even.window()) + 0.5 * self.down_odd.back(K / 2 - 1);
        self.down_odd.push(b);
        y
    }
}

/// One channel's round trip.
#[derive(Clone, Copy)]
pub struct RoundTrip {
    outer_taps: &'static [f32; OUTER_K],
    inner_taps: &'static [f32; INNER_K],
    outer: Stage<OUTER_K, { 2 * OUTER_K }>,
    inner: Stage<INNER_K, { 2 * INNER_K }>,
}

impl RoundTrip {
    pub fn new() -> Self {
        Self { outer_taps: outer(), inner_taps: inner(), outer: Stage::default(), inner: Stage::default() }
    }

    pub fn clear(&mut self) {
        self.outer = Stage::default();
        self.inner = Stage::default();
    }
    /// The four samples at 4x for one at 1x.
    #[inline]
    pub fn up(&mut self, x: f32) -> [f32; 4] {
        let [a, b] = self.outer.up(x, self.outer_taps);
        let [a0, a1] = self.inner.up(a, self.inner_taps);
        let [b0, b1] = self.inner.up(b, self.inner_taps);
        [a0, a1, b0, b1]
    }
    /// One sample at 1x for four at 4x.
    #[inline]
    pub fn down(&mut self, [a0, a1, b0, b1]: [f32; 4]) -> f32 {
        let a = self.inner.down_early([a0, a1], self.inner_taps);
        let b = self.inner.down_early([b0, b1], self.inner_taps);
        self.outer.down([a, b], self.outer_taps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain(h: &[f64], f_over_rate: f64) -> f64 {
        let (re, im) = h.iter().enumerate().fold((0.0, 0.0), |(re, im), (n, v)| {
            let w = std::f64::consts::TAU * f_over_rate * n as f64;
            (re + v * w.cos(), im - v * w.sin())
        });
        (re * re + im * im).sqrt()
    }
    fn worst(h: &[f64], rate: f64, lo: f64, hi: f64) -> f64 {
        (0..=400)
            .map(|i| lo + (hi - lo) * i as f64 / 400.0)
            .map(|f| 20.0 * gain(h, f / rate).log10())
            .fold(-400.0, f64::max)
    }

    /// The bands that fold into 0..20 kHz: 28..48 kHz at the 2x rate (outer), 76..96 kHz at 4x (inner).
    #[test]
    fn stopbands_reach_90_db_in_the_audible_alias_bands() {
        let outer = halfband(OUTER_TAPS);
        let inner = halfband(INNER_TAPS);
        let (o, i) = (worst(&outer, 96000.0, 28000.0, 48000.0), worst(&inner, 192000.0, 76000.0, 96000.0));
        let pass = (0..=200)
            .map(|k| 20.0 * gain(&outer, 20000.0 * k as f64 / 200.0 / 96000.0).log10())
            .fold(0.0f64, |a, v| a.max(v.abs()));
        eprintln!("tube rig half-bands: outer {o:.1} dB, inner {i:.1} dB, outer passband ripple {pass:.5} dB");
        assert!(o < -90.0 && i < -90.0 && pass < 0.01);
    }

    /// A 1 kHz tone comes back after exactly LATENCY frames, unchanged in level.
    #[test]
    fn round_trip_delay_is_the_stated_latency() {
        let mut rt = RoundTrip::new();
        let x: Vec<f32> =
            (0..4000).map(|n| (std::f64::consts::TAU * 1000.0 * n as f64 / 48000.0).sin() as f32).collect();
        let y: Vec<f32> = x
            .iter()
            .map(|&v| {
                let up = rt.up(v);
                rt.down(up)
            })
            .collect();
        let err = (2000..4000).map(|n| (y[n] - x[n - LATENCY]).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-4, "{err}");
    }
}
