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

/// The filter over the two channels' windows at once: each channel's sum is
/// added up in the same order as on its own, so the result is the same to
/// the bit, but the two run side by side instead of one waiting for the
/// other (each addition waits for the one before it in its own sum).
#[inline]
fn dot_pair(taps: &[f32], left: &[f32], right: &[f32]) -> [f32; 2] {
    // From minus zero, as a sum of floats starts.
    let mut sums = [-0.0f32; 2];
    for ((tap, l), r) in taps.iter().zip(left).zip(right) {
        sums[0] += tap * l;
        sums[1] += tap * r;
    }
    sums
}

/// Most frames [`Oversampler::up_block`] and [`Oversampler::down_block`]
/// take at once.
pub(crate) const BLOCK: usize = 32;

/// Room for a filter's history and the samples of a block at twice its rate.
const RUN_ROOM: usize = FIRST_HALF + 4 * BLOCK;

/// The filter run along a stretch of samples: `out[k]` is the sum over the
/// taps of `taps[i] * input[k + i]`. Eight outputs are worked out side by
/// side, each added up in the same order as one alone, so each is the same
/// to the bit as [`dot_pair`] makes it, without waiting for the one before
/// (a fifth quicker than frame by frame, measured).
#[inline]
fn filter_run(taps: &[f32], input: &[f32], out: &mut [f32]) {
    const LANES: usize = 8;
    let mut lanes = out.chunks_exact_mut(LANES);
    let mut start = 0;
    for chunk in &mut lanes {
        let mut sums = [-0.0f32; LANES];
        for (i, tap) in taps.iter().enumerate() {
            let samples = &input[start + i..start + i + LANES];
            for (sum, sample) in sums.iter_mut().zip(samples) {
                *sum += tap * sample;
            }
        }
        chunk.copy_from_slice(&sums);
        start += LANES;
    }
    for (k, value) in lanes.into_remainder().iter_mut().enumerate() {
        *value = taps.iter().zip(&input[start + k..]).fold(-0.0, |sum, (tap, sample)| sum + tap * sample);
    }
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

    /// One frame in, two out at twice the rate, both channels: the two
    /// new samples of each. `taps` are the filter's.
    #[inline]
    fn up(pair: &mut [Doubling; CHANNELS], taps: &[f32], frame: [f32; CHANNELS]) -> [[f32; 2]; CHANNELS] {
        let [left, right] = pair;
        left.rising.push(frame[0]);
        right.rising.push(frame[1]);
        let filtered = dot_pair(taps, left.rising.window(), right.rising.window());
        // Doubled: half of the new samples are zeros before filtering.
        let middle = (left.half - 1) / 2;
        [[2.0 * filtered[0], left.rising.ago(middle)], [2.0 * filtered[1], right.rising.ago(middle)]]
    }

    /// Two samples of each channel in at twice the rate, one frame out.
    #[inline]
    fn down(pair: &mut [Doubling; CHANNELS], taps: &[f32], samples: [[f32; 2]; CHANNELS]) -> [f32; CHANNELS] {
        let [left, right] = pair;
        left.even.push(samples[0][0]);
        right.even.push(samples[1][0]);
        let filtered = dot_pair(taps, left.even.window(), right.even.window());
        let middle = (left.half - 1) / 2;
        let out = [filtered[0] + 0.5 * left.odd.ago(middle), filtered[1] + 0.5 * right.odd.ago(middle)];
        left.odd.push(samples[0][1]);
        right.odd.push(samples[1][1]);
        out
    }

    /// The samples of one channel up, two out for each into `output`: the
    /// same, to the bit, as [`Doubling::up`] one at a time.
    fn up_run(&mut self, taps: &[f32], input: &[f32], output: &mut [f32]) {
        let (history, count) = (self.half, input.len());
        let mut room = [0.0f32; RUN_ROOM];
        room[..history].copy_from_slice(&self.rising.window()[1..]);
        room[history..history + count].copy_from_slice(input);
        let mut filtered = [0.0f32; 2 * BLOCK];
        filter_run(taps, &room[..history + count], &mut filtered[..count]);
        let middle = (self.half - 1) / 2;
        for (k, pair) in output.chunks_exact_mut(2).take(count).enumerate() {
            pair[0] = 2.0 * filtered[k];
            pair[1] = room[k + history - middle];
        }
        for sample in input {
            self.rising.push(*sample);
        }
    }

    /// Pairs of samples of one channel down, one out for each pair into
    /// `output`: the same, to the bit, as [`Doubling::down`] one at a time.
    fn down_run(&mut self, taps: &[f32], input: &[f32], output: &mut [f32]) {
        let (history, count) = (self.half, input.len() / 2);
        let odd_history = self.odd.len;
        let (mut even, mut odd) = ([0.0f32; RUN_ROOM], [0.0f32; RUN_ROOM]);
        even[..history].copy_from_slice(&self.even.window()[1..]);
        odd[..odd_history].copy_from_slice(self.odd.window());
        for (k, pair) in input.chunks_exact(2).enumerate() {
            even[history + k] = pair[0];
            odd[odd_history + k] = pair[1];
        }
        filter_run(taps, &even[..history + count], &mut output[..count]);
        let middle = (self.half - 1) / 2;
        for (k, value) in output[..count].iter_mut().enumerate() {
            *value += 0.5 * odd[k + odd_history - 1 - middle];
        }
        for pair in input.chunks_exact(2) {
            self.even.push(pair[0]);
            self.odd.push(pair[1]);
        }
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
        match self.factor {
            1 => out[0] = frame,
            2 => {
                let [left, right] = Doubling::up(&mut self.first, &self.first_taps, frame);
                out[0] = [left[0], right[0]];
                out[1] = [left[1], right[1]];
            }
            _ => {
                let [left, right] = Doubling::up(&mut self.first, &self.first_taps, frame);
                for half in 0..2 {
                    let [quad_left, quad_right] = Doubling::up(&mut self.second, &self.second_taps, [left[half], right[half]]);
                    out[2 * half] = [quad_left[0], quad_right[0]];
                    out[2 * half + 1] = [quad_left[1], quad_right[1]];
                }
            }
        }
    }

    /// Up to [`BLOCK`] stereo frames up at once, `factor` frames each into
    /// `out`: the same, to the bit, as [`Oversampler::up`] frame by frame,
    /// and several times quicker (the filter's sums for one frame wait on
    /// each other, those of the next frames do not).
    pub(crate) fn up_block(&mut self, frames: &[[f32; CHANNELS]], out: &mut [[[f32; CHANNELS]; 4]]) {
        let count = frames.len().min(BLOCK);
        if self.factor == 1 {
            for (high, frame) in out.iter_mut().zip(&frames[..count]) {
                high[0] = *frame;
            }
            return;
        }
        for channel in 0..CHANNELS {
            let mut input = [0.0f32; BLOCK];
            for (sample, frame) in input.iter_mut().zip(&frames[..count]) {
                *sample = frame[channel];
            }
            let mut twice = [0.0f32; 2 * BLOCK];
            self.first[channel].up_run(&self.first_taps, &input[..count], &mut twice[..2 * count]);
            if self.factor == 2 {
                for (k, high) in out.iter_mut().take(count).enumerate() {
                    high[0][channel] = twice[2 * k];
                    high[1][channel] = twice[2 * k + 1];
                }
            } else {
                let mut four = [0.0f32; 4 * BLOCK];
                self.second[channel].up_run(&self.second_taps, &twice[..2 * count], &mut four[..4 * count]);
                for (k, high) in out.iter_mut().take(count).enumerate() {
                    for (q, sample) in high.iter_mut().enumerate() {
                        sample[channel] = four[4 * k + q];
                    }
                }
            }
        }
    }

    /// Up to [`BLOCK`] frames' worth at the higher rate back down, one frame
    /// each into `out`: the same, to the bit, as [`Oversampler::down`].
    pub(crate) fn down_block(&mut self, high: &[[[f32; CHANNELS]; 4]], out: &mut [[f32; CHANNELS]]) {
        let count = high.len().min(BLOCK);
        if self.factor == 1 {
            for (frame, samples) in out.iter_mut().zip(&high[..count]) {
                *frame = samples[0];
            }
            return;
        }
        for channel in 0..CHANNELS {
            let mut twice = [0.0f32; 2 * BLOCK];
            if self.factor == 2 {
                for (k, samples) in high[..count].iter().enumerate() {
                    twice[2 * k] = samples[0][channel];
                    twice[2 * k + 1] = samples[1][channel];
                }
            } else {
                let mut four = [0.0f32; 4 * BLOCK];
                for (k, samples) in high[..count].iter().enumerate() {
                    for (q, sample) in samples.iter().enumerate() {
                        four[4 * k + q] = sample[channel];
                    }
                }
                let mut halved = [0.0f32; 2 * BLOCK];
                self.second[channel].down_run(&self.second_taps, &four[..4 * count], &mut halved[..2 * count]);
                // Each pair for the first doubling is the late sample of the
                // frame before and the early one of this frame.
                twice[0] = self.pad[channel];
                twice[1..2 * count].copy_from_slice(&halved[..2 * count - 1]);
                self.pad[channel] = halved[2 * count - 1];
            }
            let mut back = [0.0f32; BLOCK];
            self.first[channel].down_run(&self.first_taps, &twice[..2 * count], &mut back[..count]);
            for (frame, value) in out.iter_mut().zip(&back[..count]) {
                frame[channel] = *value;
            }
        }
    }

    /// `factor` frames at the higher rate back down to one.
    #[inline]
    pub(crate) fn down(&mut self, frames: &[[f32; CHANNELS]; 4]) -> [f32; CHANNELS] {
        // Each channel's samples, in the order they came.
        let of = |channel: usize, from: usize| [frames[from][channel], frames[from + 1][channel]];
        match self.factor {
            1 => frames[0],
            2 => Doubling::down(&mut self.first, &self.first_taps, [of(0, 0), of(1, 0)]),
            _ => {
                let early = Doubling::down(&mut self.second, &self.second_taps, [of(0, 0), of(1, 0)]);
                let late = Doubling::down(&mut self.second, &self.second_taps, [of(0, 2), of(1, 2)]);
                let delayed = [[self.pad[0], early[0]], [self.pad[1], early[1]]];
                self.pad = late;
                Doubling::down(&mut self.first, &self.first_taps, delayed)
            }
        }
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
    fn both_channels_at_once_add_up_to_the_bit_as_each_on_its_own() {
        // Every sum the filters make, against the plain sum of one channel.
        let taps = half_band(FIRST_HALF);
        let mut random = 0x2545_f491u32;
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as f32 / u32::MAX as f32 - 0.5
        };
        for round in 0..200 {
            // Silence too, where only the sign of a zero could differ.
            let quiet = round % 4 == 0;
            let left: Vec<f32> = (0..taps.len()).map(|_| if quiet { 0.0 } else { next() }).collect();
            let right: Vec<f32> = (0..taps.len()).map(|_| if quiet { -0.0 } else { next() }).collect();
            let alone = |samples: &[f32]| taps.iter().zip(samples).map(|(tap, sample)| tap * sample).sum::<f32>();
            let [l, r] = dot_pair(&taps, &left, &right);
            assert_eq!((l.to_bits(), r.to_bits()), (alone(&left).to_bits(), alone(&right).to_bits()));
        }
    }

    #[test]
    fn a_block_at_a_time_is_the_same_to_the_bit_as_a_frame_at_a_time() {
        let mut random = 0x9e37_79b9u32;
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as f32 / u32::MAX as f32 - 0.5
        };
        for factor in [1, 2, 4] {
            let (mut single, mut blocks) = (Oversampler::new(), Oversampler::new());
            single.set_factor(factor);
            blocks.set_factor(factor);
            // Blocks of every size, the odd frame on its own between them.
            for size in [1, 7, 8, 9, BLOCK, 3, BLOCK - 1, 16] {
                let frames: Vec<[f32; CHANNELS]> = (0..size).map(|_| [next(), next()]).collect();
                let mut high = vec![[[0.0f32; CHANNELS]; 4]; size];
                blocks.up_block(&frames, &mut high);
                for (frame, high) in frames.iter().zip(&high) {
                    let mut one = [[0.0f32; CHANNELS]; 4];
                    single.up(*frame, &mut one);
                    for q in 0..factor {
                        assert_eq!(one[q].map(f32::to_bits), high[q].map(f32::to_bits), "x{factor}, up");
                    }
                }
                // Something else to bring down: what goes up is too tidy.
                let high: Vec<[[f32; CHANNELS]; 4]> = (0..size).map(|_| std::array::from_fn(|_| [next(), next()])).collect();
                let mut down = vec![[0.0f32; CHANNELS]; size];
                blocks.down_block(&high, &mut down);
                for (high, frame) in high.iter().zip(&down) {
                    assert_eq!(single.down(high).map(f32::to_bits), frame.map(f32::to_bits), "x{factor}, down");
                }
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
