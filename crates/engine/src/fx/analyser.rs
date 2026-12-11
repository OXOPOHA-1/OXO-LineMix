//! A live spectrum for an effect's window: the level in narrow bands across
//! the audible range, about thirty times a second.
//!
//! It is only worked out while the window is open (see
//! [`super::ChainShared::watch_spectrum`]); an effect builds its analyser
//! the first time it is watched and keeps it, so that opening the window
//! again does not ask for memory on the audio thread.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::dsp::CHANNELS;

/// Bands of the spectrum: sixths of an octave from 20 Hz to 20 kHz.
pub const SPECTRUM_BANDS: usize = 60;
/// The lower edge of the first band.
pub const SPECTRUM_FROM_HZ: f32 = 20.0;
const BANDS_PER_OCTAVE: f32 = 6.0;
/// Length of the analysis window: fine enough for sixth-octave bands down
/// to about 100 Hz; below that neighbouring bands share their readings.
const WINDOW_SECONDS: f64 = 0.085;
/// How often a new spectrum is worked out.
const UPDATES_PER_SECOND: u32 = 30;

/// The centre frequency of band `band`.
pub fn spectrum_band_hz(band: usize) -> f32 {
    SPECTRUM_FROM_HZ * 2f32.powf((band as f32 + 0.5) / BANDS_PER_OCTAVE)
}

pub(crate) struct Analyser {
    size: usize,
    hop: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    /// The last `size` samples of the two channels' average, as a ring.
    ring: Vec<f32>,
    write: usize,
    since: usize,
    time: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Turns a bin's magnitude into the amplitude of a sine in it.
    scale: f32,
    /// The bins each band covers, and the place between bins of its centre,
    /// for bands too narrow to hold a bin of their own.
    edges: [(usize, usize, f32); SPECTRUM_BANDS],
    bands: [f32; SPECTRUM_BANDS],
    fresh: bool,
}

impl Analyser {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000);
        let size = ((rate as f64 * WINDOW_SECONDS) as usize).next_power_of_two();
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let window: Vec<f32> = (0..size).map(|n| (0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / size as f64).cos()) as f32).collect();
        let sum: f32 = window.iter().sum();
        let bin_hz = rate as f32 / size as f32;
        let last = size / 2;
        let edges = std::array::from_fn(|band| {
            let low = SPECTRUM_FROM_HZ * 2f32.powf(band as f32 / BANDS_PER_OCTAVE);
            let high = low * 2f32.powf(1.0 / BANDS_PER_OCTAVE);
            let from = ((low / bin_hz).ceil() as usize).min(last);
            let to = ((high / bin_hz).ceil() as usize).min(last + 1);
            (from, to, (spectrum_band_hz(band) / bin_hz).min(last as f32))
        });
        Self {
            size,
            hop: (rate / UPDATES_PER_SECOND) as usize,
            scratch: vec![Complex::default(); forward.get_scratch_len()],
            forward,
            window,
            ring: vec![0.0; size],
            write: 0,
            since: 0,
            time: vec![0.0; size],
            spectrum: vec![Complex::default(); size / 2 + 1],
            scale: 2.0 / sum,
            edges,
            bands: [0.0; SPECTRUM_BANDS],
            fresh: false,
        }
    }

    /// Listen to a block of interleaved stereo.
    pub(crate) fn push(&mut self, stereo: &[f32]) {
        for frame in stereo.chunks_exact(CHANNELS) {
            self.ring[self.write] = (frame[0] + frame[1]) * 0.5;
            self.write += 1;
            if self.write == self.size {
                self.write = 0;
            }
            self.since += 1;
            if self.since >= self.hop {
                self.since = 0;
                self.analyse();
            }
        }
    }

    fn analyse(&mut self) {
        let (older, newer) = self.ring.split_at(self.write);
        for ((out, sample), window) in self.time.iter_mut().zip(newer.iter().chain(older)).zip(&self.window) {
            *out = sample * window;
        }
        let _ = self.forward.process_with_scratch(&mut self.time, &mut self.spectrum, &mut self.scratch);
        let amplitude = |bin: usize| self.spectrum[bin].norm() * self.scale;
        for (value, &(from, to, centre)) in self.bands.iter_mut().zip(&self.edges) {
            *value = if to > from {
                (from..to).map(amplitude).fold(0.0, f32::max)
            } else {
                // Narrower than a bin: read between the two nearest.
                let below = centre as usize;
                let above = (below + 1).min(self.size / 2);
                let along = centre - below as f32;
                amplitude(below) * (1.0 - along) + amplitude(above) * along
            };
        }
        self.fresh = true;
    }

    /// The newest spectrum, once: each band's level as the amplitude of a
    /// sine (1 = full scale).
    pub(crate) fn take(&mut self) -> Option<&[f32; SPECTRUM_BANDS]> {
        std::mem::take(&mut self.fresh).then_some(&self.bands)
    }

    pub(crate) fn clear(&mut self) {
        self.ring.fill(0.0);
        self.since = 0;
        self.fresh = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sine_shows_at_its_level_in_its_band_only() {
        for rate in [44100u32, 48000, 192000] {
            let mut analyser = Analyser::new(rate);
            let amplitude = 0.25f32;
            let audio: Vec<f32> = (0..rate as usize / 2)
                .flat_map(|n| {
                    let value = (std::f64::consts::TAU * 1000.0 * n as f64 / rate as f64).sin() as f32 * amplitude;
                    [value, value]
                })
                .collect();
            analyser.push(&audio);
            let bands = *analyser.take().expect("a spectrum after half a second");
            assert!(analyser.take().is_none());
            let band = (0..SPECTRUM_BANDS).min_by(|a, b| (spectrum_band_hz(*a) / 1000.0).ln().abs().total_cmp(&(spectrum_band_hz(*b) / 1000.0).ln().abs())).unwrap();
            assert!((bands[band] - amplitude).abs() < 0.02, "{rate}: {} in its band", bands[band]);
            // Two octaves away there is next to nothing.
            assert!(bands[band - 12] < amplitude * 1e-3 && bands[band + 12] < amplitude * 1e-3, "{rate}: {:?}", &bands[band - 12..=band + 12]);
        }
    }
}

/// A live spectrum an effect keeps for its window: made the first time the
/// window opens, fed only while it is open.
#[derive(Default)]
pub(crate) struct Watched {
    on: bool,
    analyser: Option<Box<Analyser>>,
}

impl Watched {
    pub(crate) fn watch(&mut self, on: bool, sample_rate: u32) {
        self.on = on;
        if on && self.analyser.is_none() {
            self.analyser = Some(Box::new(Analyser::new(sample_rate)));
        }
    }

    pub(crate) fn push(&mut self, stereo: &[f32]) {
        if self.on
            && let Some(analyser) = &mut self.analyser
        {
            analyser.push(stereo);
        }
    }

    pub(crate) fn take(&mut self) -> Option<&[f32; SPECTRUM_BANDS]> {
        self.analyser.as_mut()?.take()
    }
}
