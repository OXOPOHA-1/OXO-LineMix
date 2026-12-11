//! True peaks: the highest the sound goes between its samples, once a
//! player turns them back into a wave. A wave that peaks between two
//! samples goes over a ceiling the samples themselves stay under, and a
//! converter or a codec clips it there. Found by four-times reconstruction
//! with a windowed sinc, as ITU-R BS.1770 measures it. The method is the
//! author's Rebeat's (`loudness::Interpolator`), at the size a live limiter
//! can afford.

/// The reconstruction's length, samples, and how many points it finds
/// between two samples (the sample itself the first).
const TAPS: usize = 24;
const PHASES: usize = 4;

/// Which of the samples held, oldest first, it measures around (the
/// points between run from it to the next), and how far behind the newest
/// that one is, frames.
const CENTRE: usize = TAPS / 2 - 1;
pub(crate) const DELAY: usize = TAPS - 1 - CENTRE;

pub(crate) struct TruePeak {
    weights: [[f32; PHASES]; TAPS],
    history: [[f32; 2]; TAPS],
    at: usize,
}

impl TruePeak {
    pub(crate) fn new() -> Self {
        let sinc = |x: f64| if x == 0.0 { 1.0 } else { x.sin() / x };
        // A four-term Blackman-Harris window: little of a steady tone leaks
        // into the points between.
        let window = |x: f64| 0.35875 + 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() + 0.01168 * (3.0 * x).cos();
        let mut weights: [[f32; PHASES]; TAPS] = std::array::from_fn(|tap| {
            std::array::from_fn(|phase| {
                let x = (CENTRE as f64 + phase as f64 / PHASES as f64 - tap as f64) * std::f64::consts::PI;
                (sinc(x) * window(x / (TAPS as f64 * 0.5))) as f32
            })
        });
        // Each point between made of weights that add up to one: a steady
        // level reads as itself.
        for phase in 0..PHASES {
            let sum: f32 = weights.iter().map(|row| row[phase]).sum();
            for row in &mut weights {
                row[phase] /= sum;
            }
        }
        Self { weights, history: [[0.0; 2]; TAPS], at: 0 }
    }

    pub(crate) fn clear(&mut self) {
        self.history = [[0.0; 2]; TAPS];
        self.at = 0;
    }

    /// Take a frame; give the frame [`DELAY`] behind it and the true peak
    /// from that frame to the next, both channels.
    #[inline]
    pub(crate) fn push(&mut self, left: f32, right: f32) -> ([f32; 2], f32) {
        self.history[self.at] = [left, right];
        self.at = (self.at + 1) % TAPS;
        let (mut l, mut r) = ([0.0f32; PHASES], [0.0f32; PHASES]);
        let (newer, older) = self.history.split_at(self.at);
        for (frame, weight) in older.iter().chain(newer).zip(&self.weights) {
            for phase in 0..PHASES {
                l[phase] += frame[0] * weight[phase];
                r[phase] += frame[1] * weight[phase];
            }
        }
        let centre = self.history[(self.at + CENTRE) % TAPS];
        let peak = l.iter().chain(&r).fold(centre[0].abs().max(centre[1].abs()), |most, value| most.max(value.abs()));
        (centre, peak)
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
            let (centre, peak) = meter.push(v, v);
            if n > 100 {
                most = (most.0.max(centre[0].abs()), most.1.max(peak));
            }
        }
        assert!((most.0 - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.001, "samples {}", most.0);
        assert!((most.1 - 1.0).abs() < 0.02, "true peak {}", most.1);
    }

    #[test]
    fn a_steady_level_reads_as_itself_a_frame_set_back() {
        let mut meter = TruePeak::new();
        let mut last = ([0.0f32; 2], 0.0f32);
        for n in 0..100 {
            last = meter.push(0.5, if n == 50 { -0.25 } else { 0.5 });
            if n == 50 + DELAY {
                assert_eq!(last.0, [0.5, -0.25]);
            }
        }
        assert!((last.1 - 0.5).abs() < 1e-3, "{}", last.1);
    }
}
