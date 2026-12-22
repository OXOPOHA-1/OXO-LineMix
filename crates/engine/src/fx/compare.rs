//! Compare: a chain heard without its effects, at the loudness it has with
//! them. Switching effects off also changes how loud the sound is, and the
//! louder of two versions always seems the better one; this takes loudness
//! out of the comparison, so that what is left to hear is the timbre.
//!
//! The chain's input is held back by the chain's own delay, so that nothing
//! jumps in time, and turned up or down by how much louder the output is
//! than the input. That is measured as the ear weighs it (K-weighting, as in
//! [`super::loudness`]): the mean square of each 100 ms going in and coming
//! out, and only while something is heard going in, so that a pause leaves
//! the estimate where it was. Switching crossfades over 20 ms.
//!
//! It is measured only while somebody can use it: while the chain's window
//! is open or the chain is being compared. Otherwise none of this runs, and
//! a chain costs what it did before there was a comparison. Armed afresh,
//! the estimate starts at no change and averages everything heard so far,
//! settling within a few tenths of a second; from three seconds on it
//! follows slowly, with a time constant of three seconds.
//!
//! When the effects change nothing, neither does this: the two mean squares
//! are then the same numbers, their ratio exactly one, and the crossfade
//! mixes a sample with itself.

use super::k_weight::{KWeight, LUFS_OFFSET_DB};
use crate::dsp::CHANNELS;

/// How long the crossfade between the two takes, seconds.
const CROSSFADE_SECONDS: f32 = 0.02;
/// The step of the measurement, seconds.
const STEP_SECONDS: f64 = 0.1;
/// How slowly the estimate follows the sound: its time constant, seconds.
const FOLLOW_SECONDS: f64 = 3.0;
/// How quickly the gain applied follows the estimate, seconds: each step
/// moves it a little, and a step taken at once would be heard as a tick.
const GLIDE_SECONDS: f32 = 0.05;
/// A step whose input is under this loudness, LUFS, is a pause (BS.1770's
/// absolute gate), and so is one this far under the level being followed,
/// LU: neither moves the estimate.
const SILENT: f64 = -70.0;
const PAUSE: f64 = -20.0;
/// The most the input is turned up or down, dB: past it the effects have
/// made silence or something else altogether, and so is the comparison.
const MOST_DB: f32 = 30.0;
/// The least room the held input has beyond the chain's delay when the
/// chain changes, seconds: a plugin tells its delay only once loaded, after
/// the chain has changed, and the room must already be there.
const ROOM_SECONDS: f32 = 0.25;

pub(crate) struct Compare {
    sample_rate: u32,
    /// The input, interleaved, as a ring of a power of two frames.
    ring: Vec<f32>,
    write: usize,
    /// This block's input as it is to be played: held back.
    dry: Vec<f32>,
    weights: [KWeight; 2 * CHANNELS],
    step_frames: usize,
    filled: usize,
    dry_sum: f64,
    wet_sum: f64,
    /// The mean squares followed, going in and coming out, and how many
    /// steps with something heard went into them since it was armed (until
    /// the slow following takes over, they are the plain average of those).
    dry_power: f64,
    wet_power: f64,
    heard: u32,
    follow: f64,
    /// The gain the estimate asks for, and the one applied, gliding to it.
    target: f32,
    gain: f32,
    glide: f32,
    /// How far over to the input the sound is, 0 to 1, and how far one
    /// frame moves it.
    place: f32,
    stride: f32,
}

impl Compare {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000) as f32;
        let step_frames = ((f64::from(rate) * STEP_SECONDS).round() as usize).max(1);
        Self {
            sample_rate,
            ring: Vec::new(),
            write: 0,
            dry: Vec::new(),
            weights: [KWeight::new(rate); 2 * CHANNELS],
            step_frames,
            filled: 0,
            dry_sum: 0.0,
            wet_sum: 0.0,
            dry_power: 0.0,
            wet_power: 0.0,
            heard: 0,
            follow: 1.0 - (-STEP_SECONDS / FOLLOW_SECONDS).exp(),
            target: 1.0,
            gain: 1.0,
            glide: 1.0 - (-1.0 / (GLIDE_SECONDS * rate)).exp(),
            place: 0.0,
            stride: 1.0 / (CROSSFADE_SECONDS * rate),
        }
    }

    /// Make room for holding the input back by `latency` frames, and for a
    /// block of the longest a device asks for (a second). For when the
    /// chain changes: the only time this asks for memory.
    pub(crate) fn reserve(&mut self, latency: usize) {
        let room = latency + (self.sample_rate as f32 * ROOM_SECONDS) as usize;
        if room >= self.ring.len() / CHANNELS {
            self.ring = vec![0.0; (room + 1).next_power_of_two() * CHANNELS];
            self.write = 0;
        }
        if self.dry.capacity() == 0 {
            self.dry = Vec::with_capacity(self.sample_rate as usize * CHANNELS);
        }
    }

    /// Forget the input held: for a chain that runs its effects again after
    /// a while, so that nothing heard before the pause comes back.
    pub(crate) fn forget(&mut self) {
        self.ring.fill(0.0);
        for weight in &mut self.weights {
            weight.clear();
        }
        self.filled = 0;
        self.dry_sum = 0.0;
        self.wet_sum = 0.0;
    }

    /// Start measuring afresh (somebody can use the result again): nothing
    /// held, and no estimate yet, so the gain starts at no change.
    pub(crate) fn arm(&mut self) {
        self.forget();
        (self.dry_power, self.wet_power, self.heard) = (0.0, 0.0, 0);
        (self.target, self.gain) = (1.0, 1.0);
    }

    /// Whether the input is still heard, partly or wholly, in place of the
    /// output: a comparison switched off fades out before measuring stops.
    pub(crate) fn sounding(&self) -> bool {
        self.place > 0.0
    }

    /// The gain the input is played at while comparing, dB.
    #[cfg(test)]
    pub(crate) fn gain_db(&self) -> f32 {
        20.0 * self.target.log10()
    }

    /// Take the chain's input, before its effects, and keep it held back by
    /// `latency` frames for [`Compare::finish`].
    pub(crate) fn hold(&mut self, input: &[f32], latency: usize) {
        self.dry.clear();
        let frames = self.ring.len() / CHANNELS;
        if frames == 0 {
            self.dry.extend_from_slice(input);
            return;
        }
        // Longer than the room made (a plugin that has just said how long
        // it takes): held back as far as there is room, until the chain
        // changes and makes more.
        let latency = latency.min(frames - 1);
        let mask = frames - 1;
        for frame in input.chunks_exact(CHANNELS) {
            let at = self.write * CHANNELS;
            self.ring[at..at + CHANNELS].copy_from_slice(frame);
            let read = ((self.write + frames - latency) & mask) * CHANNELS;
            self.dry.extend_from_slice(&self.ring[read..read + CHANNELS]);
            self.write = (self.write + 1) & mask;
        }
    }

    /// Take the chain's output: measure it against the input held, and play
    /// the input instead while `on` (crossfading on the way).
    pub(crate) fn finish(&mut self, output: &mut [f32], on: bool) {
        let [dry_left, dry_right, wet_left, wet_right] = &mut self.weights;
        for (wet, dry) in output.chunks_exact_mut(CHANNELS).zip(self.dry.chunks_exact(CHANNELS)) {
            let (a, b) = (f64::from(dry_left.tick(dry[0])), f64::from(dry_right.tick(dry[1])));
            self.dry_sum += a * a + b * b;
            let (a, b) = (f64::from(wet_left.tick(wet[0])), f64::from(wet_right.tick(wet[1])));
            self.wet_sum += a * a + b * b;
            self.filled += 1;
            if self.filled == self.step_frames {
                for weight in [&mut *dry_left, &mut *dry_right, &mut *wet_left, &mut *wet_right] {
                    weight.flush();
                }
                let (dry_power, wet_power) = (self.dry_sum / self.filled as f64, self.wet_sum / self.filled as f64);
                (self.dry_sum, self.wet_sum, self.filled) = (0.0, 0.0, 0);
                let level = f64::from(LUFS_OFFSET_DB) + 10.0 * dry_power.log10();
                let pause = level <= SILENT || (self.heard > 0 && level <= f64::from(LUFS_OFFSET_DB) + 10.0 * self.dry_power.log10() + PAUSE);
                if !pause {
                    // The average of all heard so far, until that moves
                    // less than the slow following would: then the latter.
                    self.heard = self.heard.saturating_add(1);
                    let share = (1.0 / f64::from(self.heard)).max(self.follow);
                    self.dry_power += (dry_power - self.dry_power) * share;
                    self.wet_power += (wet_power - self.wet_power) * share;
                    let most = 10f32.powf(MOST_DB / 20.0);
                    self.target = ((self.wet_power / self.dry_power).sqrt() as f32).clamp(1.0 / most, most);
                }
            }
            if !on && self.place == 0.0 {
                // Not comparing: the output is left as it is, bit for bit,
                // and the gain waits where the estimate is.
                self.gain = self.target;
                continue;
            }
            self.place = if on { (self.place + self.stride).min(1.0) } else { (self.place - self.stride).max(0.0) };
            self.gain += (self.target - self.gain) * self.glide;
            let share = 0.5 - 0.5 * (std::f32::consts::PI * self.place).cos();
            wet[0] += (dry[0] * self.gain - wet[0]) * share;
            wet[1] += (dry[1] * self.gain - wet[1]) * share;
        }
    }
}
