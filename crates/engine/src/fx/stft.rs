//! Cutting a stream into overlapping frames, handing each frame's spectrum
//! to an effect, and putting the stream back together.
//!
//! Frames come in two shapes; see [`Shape`]. Either way the result is ready
//! a fraction of a frame after the sound arrived instead of a whole frame,
//! and with the spectrum left alone what comes out is what went in, delayed.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::dsp::CHANNELS;

/// The length of a frame in samples for a window of `frame_seconds`: the
/// next power of two, so that the transform is quick.
pub(crate) fn frame_size(sample_rate: u32, frame_seconds: f64) -> usize {
    ((sample_rate.max(8000) as f64 * frame_seconds) as usize).next_power_of_two()
}

/// How a frame is cut out of the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// For judging the spectrum (gates, compressors, noise): a long rise
    /// for frequency resolution and a short fall, so that a tone shows in
    /// few bins. Only the last quarter of each frame is put out; half of
    /// that is all a frame sees of what comes after a sample, which is
    /// enough for gains that change smoothly from bin to bin.
    Lopsided,
    /// For a fixed filter (an equaliser drawn as a curve): the frame is
    /// taken as it is and only its last eighth is put out, shaped so that
    /// the pieces add up to one. Every sample of the past then counts the
    /// same, so a filter whose ringing comes after the sound (see
    /// [`MinimumPhase`]) is applied exactly, however narrow its details,
    /// as long as it rings for less than a frame.
    Flat,
}

impl Shape {
    /// How much of a frame is put out each time it moves on twice.
    fn tail(self, size: usize) -> usize {
        match self {
            Shape::Lopsided => size / 4,
            Shape::Flat => size / 8,
        }
    }
}

/// Delay, in frames of audio, of frames of `size` samples cut as `shape`.
pub(crate) fn frame_latency(size: usize, shape: Shape) -> usize {
    shape.tail(size) - 1
}

pub(crate) struct Stft {
    size: usize,
    tail: usize,
    hop: usize,
    rate: f64,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    analysis: Vec<f32>,
    synthesis: Vec<f32>,
    /// The last `size` input samples per channel, as a ring.
    input: [Vec<f32>; CHANNELS],
    write: usize,
    /// Output still being added to.
    overlap: [Vec<f32>; CHANNELS],
    /// Finished output waiting to be handed out.
    ready: [Vec<f32>; CHANNELS],
    ready_position: usize,
    pending: usize,
    /// Consecutive frames in which both channels were identical / silent.
    equal_run: usize,
    silent_run: usize,
    time: Vec<f32>,
    spectrum: [Vec<Complex<f32>>; CHANNELS],
    scratch: Vec<Complex<f32>>,
    window_sum: f32,
}

impl Stft {
    /// Frames that span at least `frame_seconds` of sound, cut as `shape`.
    pub(crate) fn new(sample_rate: u32, frame_seconds: f64, shape: Shape) -> Self {
        let rate = sample_rate.max(8000) as f64;
        let size = frame_size(sample_rate, frame_seconds);
        let tail = shape.tail(size);
        let hop = tail / 2;
        let bins = size / 2 + 1;

        // Output: only the last `tail` samples, shaped so that analysis
        // times output is a Hann window, which sums to one when frames
        // overlap by half.
        let mut analysis = vec![1.0f32; size];
        let mut synthesis = vec![0.0f32; tail];
        match shape {
            Shape::Lopsided => {
                // Analysis: a long rise and a short fall.
                let rise = size - hop;
                for (n, value) in analysis.iter_mut().enumerate() {
                    *value = if n < rise {
                        (std::f64::consts::PI * n as f64 / (2.0 * rise as f64)).sin() as f32
                    } else {
                        (std::f64::consts::PI * (n - (size - tail)) as f64 / tail as f64).sin() as f32
                    };
                }
                for (j, value) in synthesis.iter_mut().enumerate() {
                    let hann_root = (std::f64::consts::PI * j as f64 / tail as f64).sin();
                    *value = if j < hop {
                        (hann_root * hann_root / analysis[size - tail + j] as f64) as f32
                    } else {
                        hann_root as f32
                    };
                }
            }
            Shape::Flat => {
                for (j, value) in synthesis.iter_mut().enumerate() {
                    *value = (std::f64::consts::PI * j as f64 / tail as f64).sin().powi(2) as f32;
                }
            }
        }
        let window_sum: f64 = analysis.iter().map(|value| *value as f64).sum();

        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch_len = forward.get_scratch_len().max(inverse.get_scratch_len());
        Self {
            size,
            tail,
            hop,
            rate,
            forward,
            inverse,
            analysis,
            synthesis,
            input: [vec![0.0; size], vec![0.0; size]],
            write: 0,
            overlap: [vec![0.0; tail], vec![0.0; tail]],
            ready: [vec![0.0; hop], vec![0.0; hop]],
            ready_position: 0,
            pending: 0,
            equal_run: 0,
            silent_run: size,
            time: vec![0.0; size],
            spectrum: [vec![Complex::default(); bins], vec![Complex::default(); bins]],
            scratch: vec![Complex::default(); scratch_len],
            window_sum: window_sum as f32,
        }
    }

    pub(crate) fn bins(&self) -> usize {
        self.size / 2 + 1
    }

    /// Width of one bin, Hz.
    pub(crate) fn bin_hz(&self) -> f32 {
        (self.rate / self.size as f64) as f32
    }

    /// Time from one frame to the next.
    pub(crate) fn frame_seconds(&self) -> f32 {
        (self.hop as f64 / self.rate) as f32
    }

    /// Delay added, in frames of audio.
    pub(crate) fn latency(&self) -> usize {
        self.tail - 1
    }

    /// What a sine wave at full scale shows in its own bin.
    pub(crate) fn full_scale(&self) -> f32 {
        self.window_sum * 0.5
    }

    /// What turns a power per Hz into the power one bin shows: white noise
    /// of power 1 per sample shows this much in every bin, spread over half
    /// the sample rate. The same reckoning as the noise suppressor's, so
    /// that a noise print means the same to both.
    pub(crate) fn density_to_power(&self) -> f32 {
        let window_power: f64 = self.analysis.iter().map(|value| (*value as f64).powi(2)).sum();
        (window_power * self.rate * 0.5) as f32
    }

    fn analyse(&mut self, channel: usize) {
        let (older, newer) = self.input[channel].split_at(self.write);
        let split = newer.len();
        for ((out, sample), window) in self.time[..split].iter_mut().zip(newer).zip(&self.analysis[..split]) {
            *out = sample * window;
        }
        for ((out, sample), window) in self.time[split..].iter_mut().zip(older).zip(&self.analysis[split..]) {
            *out = sample * window;
        }
        let _ = self.forward.process_with_scratch(&mut self.time, &mut self.spectrum[channel], &mut self.scratch);
    }

    fn synthesise(&mut self, channel: usize) {
        let _ = self.inverse.process_with_scratch(&mut self.spectrum[channel], &mut self.time, &mut self.scratch);
        let scale = 1.0 / self.size as f32;
        let tail = &self.time[self.size - self.tail..];
        for ((out, sample), window) in self.overlap[channel].iter_mut().zip(tail).zip(&self.synthesis) {
            *out += sample * window * scale;
        }
    }

    fn advance(&mut self, channel: usize) {
        let overlap = &mut self.overlap[channel];
        self.ready[channel].copy_from_slice(&overlap[..self.hop]);
        overlap.copy_within(self.hop.., 0);
        overlap[self.tail - self.hop..].fill(0.0);
    }

    fn transform(&mut self, shape: &mut impl FnMut(&mut [Complex<f32>], Option<&mut [Complex<f32>]>)) {
        // Digital silence (a muted microphone): nothing to work on.
        if self.silent_run < self.size {
            // Two identical channels (a mono microphone) need only one transform.
            let mono = self.equal_run >= self.size;
            self.analyse(0);
            if mono {
                shape(&mut self.spectrum[0], None);
                self.synthesise(0);
                let (left, right) = self.overlap.split_at_mut(1);
                right[0].copy_from_slice(&left[0]);
            } else {
                self.analyse(1);
                let (left, right) = self.spectrum.split_at_mut(1);
                shape(&mut left[0], Some(&mut right[0]));
                self.synthesise(0);
                self.synthesise(1);
            }
        }
        self.advance(0);
        self.advance(1);
    }

    /// Pass interleaved stereo through. `shape` is called once per frame
    /// with the spectrum of the left channel and, unless both channels are
    /// the same, of the right one; whatever it leaves there is what is heard.
    pub(crate) fn run(&mut self, stereo: &mut [f32], mut shape: impl FnMut(&mut [Complex<f32>], Option<&mut [Complex<f32>]>)) {
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let (left, right) = (frame[0], frame[1]);
            self.input[0][self.write] = left;
            self.input[1][self.write] = right;
            self.write += 1;
            if self.write == self.size {
                self.write = 0;
            }
            self.equal_run = if left == right { self.equal_run.saturating_add(1) } else { 0 };
            self.silent_run = if left == 0.0 && right == 0.0 { self.silent_run.saturating_add(1) } else { 0 };

            self.pending += 1;
            if self.pending == self.hop {
                self.pending = 0;
                self.transform(&mut shape);
                self.ready_position = 0;
            }
            frame[0] = self.ready[0][self.ready_position];
            frame[1] = self.ready[1][self.ready_position];
            self.ready_position += 1;
        }
    }

    pub(crate) fn clear(&mut self) {
        for channel in 0..CHANNELS {
            self.input[channel].fill(0.0);
            self.overlap[channel].fill(0.0);
            self.ready[channel].fill(0.0);
        }
        self.write = 0;
        self.ready_position = 0;
        self.pending = 0;
        self.equal_run = 0;
        self.silent_run = self.size;
    }
}

/// Turns gains, one per bin of a frame, into the response of least delay
/// that has them.
///
/// A gain curve applied as it is (the same phase everywhere) is a filter
/// that rings as much before each sound as after it. Only the last bit of
/// each frame is put out, so that ringing before is cut off short, and a
/// narrow notch comes out shallow. The same gains with the least delay
/// possible ring only afterwards, which the long rise of the frame takes in,
/// so a notch comes out far deeper. Worked out through the cepstrum: the
/// logarithm of the gains, transformed, folded onto its causal half,
/// transformed back and raised again. The work is done on a grid
/// [`MinimumPhase::FINER`] times finer than the frame's bins, so that a
/// detail one bin wide does not fold over onto the rest of the curve.
pub(crate) struct MinimumPhase {
    size: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    time: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
}

impl MinimumPhase {
    const FINER: usize = 4;

    /// For frames of `frame` samples.
    pub(crate) fn new(frame: usize) -> Self {
        let size = frame * Self::FINER;
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch = vec![Complex::default(); forward.get_scratch_len().max(inverse.get_scratch_len())];
        Self { size, forward, inverse, time: vec![0.0; size], spectrum: vec![Complex::default(); size / 2 + 1], scratch }
    }

    /// `magnitude` has one gain per bin of the frame; `out` gets the
    /// response at the same bins.
    pub(crate) fn run(&mut self, magnitude: &[f32], out: &mut [Complex<f32>]) {
        let log = |gain: f32| gain.max(1e-6).ln();
        let last = magnitude.len() - 1;
        // The logarithm of the gains, read between the bins.
        for (fine, bin) in self.spectrum.iter_mut().enumerate() {
            let at = fine as f32 / Self::FINER as f32;
            let below = (at as usize).min(last);
            let above = (below + 1).min(last);
            let along = at - below as f32;
            *bin = Complex::new(log(magnitude[below]) * (1.0 - along) + log(magnitude[above]) * along, 0.0);
        }
        let _ = self.inverse.process_with_scratch(&mut self.spectrum, &mut self.time, &mut self.scratch);
        let scale = 1.0 / self.size as f32;
        let half = self.size / 2;
        for (n, value) in self.time.iter_mut().enumerate() {
            let fold = match n {
                0 => 1.0,
                n if n < half => 2.0,
                n if n == half => 1.0,
                _ => 0.0,
            };
            *value *= scale * fold;
        }
        let _ = self.forward.process_with_scratch(&mut self.time, &mut self.spectrum, &mut self.scratch);
        for (out, log) in out.iter_mut().zip(self.spectrum.iter().step_by(Self::FINER)) {
            *out = log.exp();
        }
    }
}
