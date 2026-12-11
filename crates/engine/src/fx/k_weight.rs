//! K-weighting: how loud a sound seems to the ear, as ITU-R BS.1770 and
//! EBU R128 (LUFS) measure it. A high shelf of 4 dB from about 1.5 kHz (the
//! head's own boost) and a high-pass at 38 Hz (rumble is barely heard).
//!
//! The Recommendation gives the two filters as coefficients for 48 kHz
//! (its Tables 1 and 2, copied below from BS.1770-5 and checked digit by
//! digit) and asks other rates to "provide the same frequency response".
//! So each filter is taken back to the analogue filter it was made from
//! (the bilinear transform undone) and made again at the rate wanted: at
//! 48 kHz it is the table itself.

#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    #[inline]
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// One channel's K-weighting.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KWeight {
    shelf: Biquad,
    high_pass: Biquad,
}

/// What the measured mean square of the two channels together is offset by
/// to read in LUFS, dB.
pub(crate) const LUFS_OFFSET_DB: f32 = -0.691;

/// ITU-R BS.1770, Tables 1 and 2: b0, b1, b2, a1, a2 at 48 kHz.
const TABLE_RATE: f64 = 48_000.0;
const SHELF: [f64; 5] = [1.53512485958697, -2.69169618940638, 1.19839281085285, -1.69065929318241, 0.73248077421585];
const HIGH_PASS: [f64; 5] = [1.0, -2.0, 1.0, -1.99004745483398, 0.99007225036621];

/// A second-order filter given for [`TABLE_RATE`], made for `rate`.
///
/// A filter made by the bilinear transform from the analogue
/// (h s^2 + m w s / q + l w^2) / (s^2 + w s / q + w^2), with k = tan(w / 2
/// rate), has, over a0 = 1 + k / q + k^2:
/// b0, b2 = h +- m k / q + l k^2; b1 = 2 (l k^2 - h); a1 = 2 (k^2 - 1);
/// a2 = 1 - k / q + k^2. Read backwards, the sums 1 + a1 + a2 = 4 k^2 / a0,
/// 1 - a1 + a2 = 4 / a0 and 1 - a2 = 2 (k / q) / a0 give k and q, and the
/// same sums of the b's give h, m and l.
fn at_rate([b0, b1, b2, a1, a2]: [f64; 5], rate: f64) -> Biquad {
    let (low, high, middle) = (1.0 + a1 + a2, 1.0 - a1 + a2, 1.0 - a2);
    let k = (low / high).sqrt();
    let q = k / (2.0 * middle / high);
    let (l, h, m) = ((b0 + b1 + b2) / low, (b0 - b1 + b2) / high, (b0 - b2) / middle);
    // The same analogue frequency at the other rate.
    let k = (k.atan() * TABLE_RATE / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    Biquad {
        b: [(h + m * k / q + l * k * k) / a0, 2.0 * (l * k * k - h) / a0, (h - m * k / q + l * k * k) / a0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    }
}

impl KWeight {
    pub(crate) fn new(rate: f32) -> Self {
        let rate = f64::from(rate.max(8000.0));
        Self { shelf: at_rate(SHELF, rate), high_pass: at_rate(HIGH_PASS, rate) }
    }

    #[inline]
    pub(crate) fn tick(&mut self, x: f32) -> f32 {
        self.high_pass.tick(self.shelf.tick(f64::from(x))) as f32
    }

    pub(crate) fn clear(&mut self) {
        self.shelf.z = [0.0; 2];
        self.high_pass.z = [0.0; 2];
    }

    pub(crate) fn flush(&mut self) {
        for z in self.shelf.z.iter_mut().chain(&mut self.high_pass.z) {
            if z.abs() < 1e-30 {
                *z = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain_db(rate: f32, hz: f32) -> f32 {
        let mut k = KWeight::new(rate);
        let n = (rate * 2.0) as usize;
        let (mut input, mut output) = (0.0f64, 0.0f64);
        for i in 0..n {
            let x = (std::f32::consts::TAU * hz * i as f32 / rate).sin();
            let y = k.tick(x);
            if i > n / 2 {
                input += f64::from(x * x);
                output += f64::from(y * y);
            }
        }
        (10.0 * (output / input).log10()) as f32
    }

    #[test]
    fn at_48_khz_it_is_the_recommendations_own_table() {
        let k = KWeight::new(48_000.0);
        for (made, table) in [(k.shelf, SHELF), (k.high_pass, HIGH_PASS)] {
            for (ours, theirs) in made.b.iter().chain(&made.a).zip(table) {
                assert!((ours - theirs).abs() < 1e-12, "{ours} against {theirs}");
            }
        }
    }

    #[test]
    fn at_any_rate_it_weighs_as_it_does_at_48_khz() {
        // Up to 8 kHz the two rates' filters are the same curve (nearer the
        // top of the slower rate the transform bends it, as it must).
        for rate in [44_100.0, 88_200.0, 96_000.0, 192_000.0] {
            for hz in [25.0, 40.0, 100.0, 500.0, 1500.0, 3000.0, 8000.0] {
                let (here, there) = (gain_db(rate, hz), gain_db(48_000.0, hz));
                assert!((here - there).abs() < 0.15, "{hz} Hz at {rate}: {here} dB, at 48 kHz {there} dB");
            }
        }
    }

    #[test]
    fn a_1_khz_tone_reads_as_itself_the_top_higher_rumble_lower() {
        for rate in [44_100.0, 48_000.0, 96_000.0] {
            // BS.1770: a 997 Hz sine at 0 dBFS in one channel reads -3.01 LUFS.
            assert!(gain_db(rate, 997.0).abs() < 0.8, "{rate}: {}", gain_db(rate, 997.0));
            assert!((gain_db(rate, 8000.0) - 4.0).abs() < 0.5, "{rate}: {}", gain_db(rate, 8000.0));
            assert!(gain_db(rate, 20.0) < -5.0, "{rate}: {}", gain_db(rate, 20.0));
        }
    }
}
