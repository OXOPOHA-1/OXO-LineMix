//! Running part of an effect at two or four times the stream's rate.
//!
//! A compressor multiplies the sound by a gain that moves with the sound
//! itself. Fast movements of the gain make new frequencies, some of them
//! above half the sample rate, and at the stream's own rate those fold back
//! into the audible range as tones that were never there (aliasing). Worked
//! out at a higher rate, they land where a filter can take them away before
//! the rate comes back down.
//!
//! Each doubling is a half-band filter: a windowed-sinc low-pass at a
//! quarter of the higher rate, in which every other tap is zero except the
//! centre one. Going up, one of each pair of new samples is then a plain
//! copy of an input sample and only the other needs the filter; going down,
//! only every other output is worked out. Four times is two doublings, the
//! second with a much shorter filter, since by then the sound only takes up
//! the lowest quarter of the band.

use crate::dsp::CHANNELS;

/// Half the length of the filter of the first doubling, which carries
/// everything up to 0.45 of the stream's rate unchanged and takes away all
/// from 0.55 of it on, by 90 dB: 20 kHz passes at 44.1 kHz and up.
const FIRST_HALF: usize = 57;
/// Half the length of the second doubling's filter: the same band to keep,
/// with three times the room to fall in.
const SECOND_HALF: usize = 11;
/// Stop-band depth of both filters, dB; sets the window's shape.
const ATTENUATION_DB: f64 = 90.0;

/// The taps of a half-band low-pass of length `2 * half + 1` (`half` odd)
/// that are neither zero nor the centre: those at odd distances from it,
/// farthest below to farthest above. The centre is always one half.
fn half_band(half: usize) -> Vec<f32> {
    debug_assert!(half % 2 == 1);
    // Kaiser window; its shape for a given stop-band depth.
    let beta = 0.1102 * (ATTENUATION_DB - 8.7);
    let bessel = |x: f64| {
        // The modified Bessel function of order zero, by its series.
        let (mut sum, mut term, mut k) = (1.0f64, 1.0f64, 1.0f64);
        while term > sum * 1e-17 {
            term *= (x / (2.0 * k)).powi(2);
            sum += term;
            k += 1.0;
        }
        sum
    };
    let m = half as f64;
    let mut taps: Vec<f64> = (0..=half)
        .map(|j| {
            let k = (2 * j) as f64 - m;
            let sinc = (std::f64::consts::FRAC_PI_2 * k).sin() / (std::f64::consts::PI * k);
            sinc * bessel(beta * (1.0 - (k / m).powi(2)).max(0.0).sqrt()) / bessel(beta)
        })
        .collect();
    // The taps add up to exactly one half, the centre's share: then both
    // halves of the filter pass a steady level alike, and nothing ripples.
    let sum: f64 = taps.iter().sum();
    taps.iter_mut().for_each(|tap| *tap *= 0.5 / sum);
    taps.into_iter().map(|tap| tap as f32).collect()
}

/// The last `len` samples of one signal, readable as one slice.
struct Line {
    buffer: Vec<f32>,
    position: usize,
    len: usize,
}

impl Line {
    fn new(len: usize) -> Self {
        Self { buffer: vec![0.0; 2 * len], position: 0, len }
    }

    #[inline]
    fn push(&mut self, sample: f32) {
        // Written twice, so that the window never wraps.
        self.buffer[self.position] = sample;
        self.buffer[self.position + self.len] = sample;
        self.position += 1;
        if self.position == self.len {
            self.position = 0;
        }
    }

    /// The samples held, oldest first.
    #[inline]
    fn window(&self) -> &[f32] {
        &self.buffer[self.position..self.position + self.len]
    }

    /// The sample pushed `ago` pushes before the newest (0 is the newest).
    #[inline]
    fn ago(&self, ago: usize) -> f32 {
        self.window()[self.len - 1 - ago]
    }

    fn clear(&mut self) {
        self.buffer.fill(0.0);
        self.position = 0;
    }
}

#[inline]
fn dot(taps: &[f32], samples: &[f32]) -> f32 {
    taps.iter().zip(samples).map(|(tap, sample)| tap * sample).sum()
}

/// One doubling, up and down, for one channel.
struct Doubling {
    half: usize,
    /// Input samples going up.
    rising: Line,
    /// The even and odd samples of the higher rate coming down.
    even: Line,
    odd: Line,
}

impl Doubling {
    fn new(half: usize) -> Self {
        Self { half, rising: Line::new(half + 1), even: Line::new(half + 1), odd: Line::new(half.div_ceil(2)) }
    }

    /// One sample in, two out at twice the rate. `taps` are the filter's.
    #[inline]
    fn up(&mut self, taps: &[f32], sample: f32) -> [f32; 2] {
        self.rising.push(sample);
        // Doubled: half of the new samples are zeros before filtering.
        [2.0 * dot(taps, self.rising.window()), self.rising.ago((self.half - 1) / 2)]
    }

    /// Two samples in at twice the rate, one out.
    #[inline]
    fn down(&mut self, taps: &[f32], pair: [f32; 2]) -> f32 {
        self.even.push(pair[0]);
        let out = dot(taps, self.even.window()) + 0.5 * self.odd.ago((self.half - 1) / 2);
        self.odd.push(pair[1]);
        out
    }

    fn clear(&mut self) {
        self.rising.clear();
        self.even.clear();
        self.odd.clear();
    }
}

/// Stereo audio taken up to `factor` times its rate and back down.
pub(crate) struct Oversampler {
    factor: usize,
    first_taps: Vec<f32>,
    second_taps: Vec<f32>,
    first: [Doubling; CHANNELS],
    second: [Doubling; CHANNELS],
    /// One sample at twice the rate on the way down from four times: the
    /// two filters alone delay by a whole number of frames and a half.
    pad: [f32; CHANNELS],
}

impl Oversampler {
    /// Allocates the filters for every factor, so that changing the factor
    /// later does not.
    pub(crate) fn new() -> Self {
        Self {
            factor: 1,
            first_taps: half_band(FIRST_HALF),
            second_taps: half_band(SECOND_HALF),
            first: std::array::from_fn(|_| Doubling::new(FIRST_HALF)),
            second: std::array::from_fn(|_| Doubling::new(SECOND_HALF)),
            pad: [0.0; CHANNELS],
        }
    }

    pub(crate) fn factor(&self) -> usize {
        self.factor
    }

    /// Work at 1, 2 or 4 times the rate from now on, from silence.
    pub(crate) fn set_factor(&mut self, factor: usize) {
        self.factor = match factor {
            0..=1 => 1,
            2..=3 => 2,
            _ => 4,
        };
        self.clear();
    }

    pub(crate) fn clear(&mut self) {
        self.first.iter_mut().chain(&mut self.second).for_each(Doubling::clear);
        self.pad = [0.0; CHANNELS];
    }

    /// Delay of the trip up and down, in frames at the stream's own rate.
    pub(crate) fn latency(&self) -> usize {
        Self::latency_of(self.factor)
    }

    pub(crate) const fn latency_of(factor: usize) -> usize {
        match factor {
            0..=1 => 0,
            2..=3 => FIRST_HALF,
            // The second doubling's own half delay, rounded up by `pad`.
            _ => FIRST_HALF + SECOND_HALF.div_ceil(2),
        }
    }

    /// One stereo frame up to the higher rate: `factor` frames into `out`.
    #[inline]
    pub(crate) fn up(&mut self, frame: [f32; CHANNELS], out: &mut [[f32; CHANNELS]; 4]) {
        for channel in 0..CHANNELS {
            match self.factor {
                1 => out[0][channel] = frame[channel],
                2 => {
                    let pair = self.first[channel].up(&self.first_taps, frame[channel]);
                    out[0][channel] = pair[0];
                    out[1][channel] = pair[1];
                }
                _ => {
                    let pair = self.first[channel].up(&self.first_taps, frame[channel]);
                    for (half, sample) in pair.into_iter().enumerate() {
                        let quad = self.second[channel].up(&self.second_taps, sample);
                        out[2 * half][channel] = quad[0];
                        out[2 * half + 1][channel] = quad[1];
                    }
                }
            }
        }
    }

    /// `factor` frames at the higher rate back down to one.
    #[inline]
    pub(crate) fn down(&mut self, frames: &[[f32; CHANNELS]; 4]) -> [f32; CHANNELS] {
        let mut out = [0.0; CHANNELS];
        for channel in 0..CHANNELS {
            out[channel] = match self.factor {
                1 => frames[0][channel],
                2 => self.first[channel].down(&self.first_taps, [frames[0][channel], frames[1][channel]]),
                _ => {
                    let second = &mut self.second[channel];
                    let early = second.down(&self.second_taps, [frames[0][channel], frames[1][channel]]);
                    let late = second.down(&self.second_taps, [frames[2][channel], frames[3][channel]]);
                    let delayed = [self.pad[channel], early];
                    self.pad[channel] = late;
                    self.first[channel].down(&self.first_taps, delayed)
                }
            };
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sine through the trip up and down, compared with itself delayed
    /// by the latency claimed: the worst difference, relative to its height.
    fn worst_error(factor: usize, freq: f64, rate: f64) -> f32 {
        let mut over = Oversampler::new();
        over.set_factor(factor);
        let delay = over.latency();
        let input: Vec<f32> = (0..8000).map(|n| (std::f64::consts::TAU * freq * n as f64 / rate).sin() as f32 * 0.5).collect();
        let mut high = [[0.0; CHANNELS]; 4];
        let output: Vec<f32> = input
            .iter()
            .map(|sample| {
                over.up([*sample, -*sample], &mut high);
                let back = over.down(&high);
                assert_eq!(back[0], -back[1]);
                back[0]
            })
            .collect();
        (1000..8000).map(|n| (output[n] - input[n - delay]).abs()).fold(0.0, f32::max) / 0.5
    }

    #[test]
    fn the_round_trip_is_a_pure_delay_of_what_it_says() {
        assert_eq!(Oversampler::latency_of(1), 0);
        for factor in [1, 2, 4] {
            for (freq, rate) in [(100.0, 48000.0), (1000.0, 44100.0), (9000.0, 48000.0), (19000.0, 44100.0), (15000.0, 192000.0)] {
                let error = worst_error(factor, freq, rate);
                assert!(error < 2e-3, "x{factor}, {freq} Hz at {rate}: {error}");
            }
        }
    }

    #[test]
    fn the_filters_are_half_band_and_pass_a_steady_level() {
        for half in [FIRST_HALF, SECOND_HALF] {
            let taps = half_band(half);
            assert_eq!(taps.len(), half + 1);
            assert!((taps.iter().sum::<f32>() - 0.5).abs() < 1e-6);
            // Symmetric about the centre.
            assert!(taps.iter().zip(taps.iter().rev()).all(|(a, b)| (a - b).abs() < 1e-9));
        }
    }

    #[test]
    fn what_lies_above_the_band_does_not_come_back() {
        // A tone at 0.75 of the stream's rate, made at twice the rate: on
        // the way down it would fold to 0.25 and must be gone instead.
        for factor in [2usize, 4] {
            let mut over = Oversampler::new();
            over.set_factor(factor);
            let high_rate = factor as f64;
            let mut frames = [[0.0; CHANNELS]; 4];
            let mut loudest = 0.0f32;
            for n in 0..4000 {
                for (k, frame) in frames.iter_mut().enumerate().take(factor) {
                    let t = (n * factor + k) as f64;
                    let sample = (std::f64::consts::TAU * 0.75 / high_rate * t).sin() as f32;
                    *frame = [sample, sample];
                }
                let back = over.down(&frames);
                if n > 200 {
                    loudest = loudest.max(back[0].abs());
                }
            }
            assert!(loudest < 10f32.powf(-85.0 / 20.0), "x{factor}: {loudest}");
        }
    }
}
