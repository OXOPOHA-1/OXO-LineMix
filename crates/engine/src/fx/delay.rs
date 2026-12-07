//! A plain delay of the whole line, up to seconds long: to bring a sound in
//! step with a picture that arrives later (a video, a stream, a Bluetooth
//! headset that lags), or one line with another.
//!
//! Nothing else is done to the sound. The memory for the delay is asked for
//! only when the setting needs more than the effect already holds, never
//! while audio just flows; a longer delay set while running starts with the
//! held-back audio that was kept, and silence where there was none.

use serde::{Deserialize, Serialize};

use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// Longest delay of one channel.
pub const MAX_DELAY_MS: f32 = 5000.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DelaySpec {
    /// Delay of the left channel, and of both while `linked`, ms.
    pub left_ms: f32,
    /// Delay of the right channel when not `linked`, ms.
    pub right_ms: f32,
    /// One time for both channels.
    pub linked: bool,
}

impl Default for DelaySpec {
    fn default() -> Self {
        Self { left_ms: 100.0, right_ms: 100.0, linked: true }
    }
}

impl DelaySpec {
    pub fn sanitised(self) -> Self {
        let time = |value: f32| if value.is_finite() { value.clamp(0.0, MAX_DELAY_MS) } else { 0.0 };
        let left_ms = time(self.left_ms);
        Self { left_ms, right_ms: if self.linked { left_ms } else { time(self.right_ms) }, linked: self.linked }
    }

    /// The delay of each channel, ms.
    pub fn times_ms(&self) -> [f32; CHANNELS] {
        let clean = self.sanitised();
        [clean.left_ms, clean.right_ms]
    }

    /// What the line is held back by: the longer of the two channels.
    pub fn latency_ms(&self) -> f32 {
        let [left, right] = self.times_ms();
        left.max(right)
    }
}

/// One channel held back by a whole number of frames. The ring only grows.
struct Line {
    ring: Vec<f32>,
    write: usize,
    frames: usize,
}

impl Line {
    fn set(&mut self, frames: usize) {
        if frames >= self.ring.len() {
            // Room for a little more than asked, so that a slider dragged
            // upwards does not ask for memory at every step.
            let room = (frames + 1).max(self.ring.len() * 3 / 2);
            let mut ring = vec![0.0; room];
            // What is held back so far stays, in order, ending where the
            // next sample is written.
            let kept = self.ring.len();
            for (age, value) in (1..=kept).map(|age| (age, self.ring[(self.write + kept - age) % kept])) {
                ring[room - age] = value;
            }
            self.ring = ring;
            self.write = 0;
        }
        self.frames = frames;
    }

    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        let size = self.ring.len();
        self.ring[self.write] = input;
        let read = (self.write + size - self.frames) % size;
        self.write += 1;
        if self.write == size {
            self.write = 0;
        }
        self.ring[read]
    }
}

pub(crate) struct DelayUnit {
    sample_rate: f32,
    spec: DelaySpec,
    lines: [Line; CHANNELS],
}

impl DelayUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        // No memory yet: the setting, applied before the first block, asks
        // for what it needs.
        let line = || Line { ring: vec![0.0; 1], write: 0, frames: 0 };
        Self { sample_rate: sample_rate as f32, spec: DelaySpec { left_ms: 0.0, right_ms: 0.0, linked: true }, lines: [line(), line()] }
    }

    fn configure(&mut self, spec: &DelaySpec) {
        self.spec = *spec;
        for (line, ms) in self.lines.iter_mut().zip(spec.times_ms()) {
            line.set((ms * 0.001 * self.sample_rate).round() as usize);
        }
    }
}

impl Processor for DelayUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Delay(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let [left, right] = &mut self.lines;
        if left.frames == 0 && right.frames == 0 {
            return;
        }
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            frame[0] = left.run(frame[0]);
            frame[1] = right.run(frame[1]);
        }
    }

    fn clear(&mut self) {
        for line in &mut self.lines {
            line.ring.fill(0.0);
        }
    }

    fn latency(&self) -> usize {
        self.lines[0].frames.max(self.lines[1].frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(frames: usize) -> Vec<f32> {
        let mut audio = vec![0.0f32; frames * CHANNELS];
        audio[0] = 1.0;
        audio[1] = -0.5;
        audio
    }

    #[test]
    fn the_line_is_held_back_by_the_time_set() {
        for rate in [44100u32, 48000, 192000] {
            let mut unit = DelayUnit::new(rate);
            unit.apply(&Effect::Delay(DelaySpec { left_ms: 1500.0, ..DelaySpec::default() }));
            let late = (1.5 * rate as f32).round() as usize;
            assert_eq!(unit.latency(), late);
            let mut audio = click(late + 100);
            // In blocks, as a device delivers them.
            for block in audio.chunks_mut(441 * CHANNELS) {
                unit.run(block);
            }
            assert_eq!(audio[late * CHANNELS], 1.0, "{rate}");
            assert_eq!(audio[late * CHANNELS + 1], -0.5, "{rate}: linked, the right channel follows");
            assert!(audio.iter().enumerate().all(|(index, sample)| index / CHANNELS == late || *sample == 0.0));
        }
    }

    #[test]
    fn each_side_can_have_its_own_time_and_the_longest_is_the_latency() {
        let rate = 48000u32;
        let mut unit = DelayUnit::new(rate);
        let spec = DelaySpec { left_ms: 10.0, right_ms: 4000.0, linked: false };
        unit.apply(&Effect::Delay(spec));
        assert_eq!(unit.latency(), 192000);
        assert_eq!(Effect::Delay(spec).latency_ms(), 4000.0);
        let mut audio = click(200000);
        unit.run(&mut audio);
        assert_eq!(audio[480 * CHANNELS], 1.0);
        assert_eq!(audio[192000 * CHANNELS + 1], -0.5);
    }

    #[test]
    fn a_longer_time_keeps_what_was_held_back() {
        let rate = 48000u32;
        let mut unit = DelayUnit::new(rate);
        unit.apply(&Effect::Delay(DelaySpec { left_ms: 1.0, ..DelaySpec::default() }));
        // A ramp, so that every sample can be told from the others.
        let mut audio: Vec<f32> = (0..1000).flat_map(|n| [n as f32, n as f32]).collect();
        unit.run(&mut audio);
        // Ten times longer: the ring grows, and the sound that was on its
        // way (the last 48 samples and the one before) still comes out,
        // later; before it, silence.
        unit.apply(&Effect::Delay(DelaySpec { left_ms: 10.0, ..DelaySpec::default() }));
        let mut more: Vec<f32> = (1000..2000).flat_map(|n| [n as f32, n as f32]).collect();
        unit.run(&mut more);
        // Output n is input n - 480.
        assert_eq!(more[0], 0.0);
        assert_eq!(more[431 * CHANNELS], 951.0);
        assert_eq!(more[479 * CHANNELS], 999.0);
        assert_eq!(more[999 * CHANNELS], 1519.0);
        // Shorter again: no new memory, the read point simply moves.
        let size = unit.lines[0].ring.len();
        unit.apply(&Effect::Delay(DelaySpec { left_ms: 5.0, ..DelaySpec::default() }));
        assert_eq!(unit.lines[0].ring.len(), size);
        // No delay at all leaves the audio alone, bit for bit.
        let mut unit = DelayUnit::new(rate);
        unit.apply(&Effect::Delay(DelaySpec { left_ms: 0.0, ..DelaySpec::default() }));
        let original = click(64);
        let mut audio = original.clone();
        unit.run(&mut audio);
        assert_eq!(audio, original);
        // Nonsense is held in range.
        let wild = DelaySpec { left_ms: f32::NAN, right_ms: 1e12, linked: false }.sanitised();
        assert_eq!((wild.left_ms, wild.right_ms), (0.0, MAX_DELAY_MS));
    }
}
