//! A voice made anew by a small neural network: whoever speaks, a woman
//! reads it out, with the speaker's own tune and timing. The other way to
//! change a voice (`psola`) moves the voice there is, so its grain and its
//! habits stay; this one says it in another throat, at the price of a
//! slightly synthetic sound.
//!
//! The network is LLVC (low-latency low-resource voice conversion) by Koe
//! AI, its code and its weights under the MIT licence: 3.3 million weights
//! at 16 kHz. It is run by the program's own code (`voice_net/net.rs`) on
//! the processor alone, so it works on any computer: on a Ryzen 9 5900X
//! busy with other work, a sixth of one core with the wide registers of AVX
//! (2 ms a chunk) and a third without (4 ms). Its weights are built into
//! the program.
//!
//! Around the network: the way down to 16 kHz and back (`resample.rs`) and
//! the level it hears the voice at (`level.rs`). It works on chunks of
//! 13 ms, each computed whole in the call that brings its last sample, and
//! looks one millisecond further. With the two filters that makes 16 ms
//! at any rate, however the calls are cut.
//!
//! Nothing of the voice as it came in is ever mixed into what comes out:
//! while there is nothing to play yet, that is silence.

mod kernel;
mod level;
mod net;
mod resample;
#[cfg(test)]
mod tests;
mod weights;

use self::level::Level;
use self::net::{AROUND, HOP, Net, SETTLED, STEP};
use self::resample::{NET_RATE, Resampler};
use crate::dsp::CHANNELS;

/// What the network voice holds the sound back by, ms: the chunk, the hop
/// after it and the two filters: at 48 kHz, and within a frame or two at any
/// rate from 16 kHz up ([`NetVoice::latency`] is exact).
pub(crate) const LATENCY_MS: f32 = 15.92;
/// Quieter than this (-180 dBFS) is silence. Smaller numbers yet are slow
/// to work with.
const NOTHING: f32 = 1e-9;

/// Unpack the network's weights now, on the thread that asks (some 20 ms,
/// once in the program's life). The sound's thread only looks whether they
/// are there.
pub(crate) fn warm() {
    weights::warm();
}

/// Work out the filters' curve now, on the thread that asks (a tenth of a
/// millisecond, once): every voice effect made needs it.
pub(crate) fn warm_filters() {
    resample::warm();
}

pub(crate) struct NetVoice {
    latency: usize,
    down: Resampler,
    up: Resampler,
    net: Net,
    level: Level,
    /// The chunk being gathered: what the network needs before it, at the
    /// network's level already, and the new samples as they come.
    before: [f32; AROUND],
    fresh: [f32; STEP],
    gathered: usize,
    /// The chunk being gathered lies before the sound's beginning: the
    /// network has to hear it, nobody else.
    early: bool,
    /// Chunks of silence one after another.
    silent: usize,
    /// Frames to stay silent until the first of the voice.
    wait: usize,
    /// Work through silence too, to compare.
    #[cfg(test)]
    never_rest: bool,
}

impl NetVoice {
    pub(crate) fn new(rate: u32) -> Self {
        let rate = rate as usize;
        let down = Resampler::new(rate, NET_RATE, 0);
        // A chunk comes at once and is read through both filters' reach.
        let up = Resampler::new(NET_RATE, rate, 2 * STEP);
        let latency = latency(&down, &up);
        let mut voice = Self {
            latency,
            down,
            up,
            net: Net::new(),
            level: Level::new(),
            before: [0.0; AROUND],
            fresh: [0.0; STEP],
            gathered: 0,
            early: true,
            silent: 0,
            wait: 0,
            #[cfg(test)]
            never_rest: false,
        };
        voice.start();
        voice
    }

    /// Everything but the memories, which are empty already.
    fn start(&mut self) {
        self.before = [0.0; AROUND];
        // A chunk's new samples end a hop after it. So the first ones
        // complete a chunk that lies before the sound's beginning.
        self.gathered = STEP - HOP;
        self.early = true;
        self.fresh = [0.0; STEP];
        self.silent = 0;
        self.wait = self.latency;
    }

    pub(crate) fn clear(&mut self) {
        self.down.clear();
        self.up.clear();
        self.net.clear();
        self.level.clear();
        self.start();
    }

    /// Frames the voice is held back by.
    pub(crate) fn latency(&self) -> usize {
        self.latency
    }

    pub(crate) fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            self.down.push(0.5 * (frame[0] + frame[1]));
            while let Some(sample) = self.down.pull() {
                self.fresh[self.gathered] = if sample.abs() < NOTHING { 0.0 } else { sample };
                self.gathered += 1;
                if self.gathered == STEP {
                    self.gathered = 0;
                    self.chunk();
                }
            }
            let voice = if self.wait > 0 {
                self.wait -= 1;
                0.0
            } else {
                // Always there: the latency is worked out so.
                self.up.pull().unwrap_or(0.0)
            };
            frame.fill(voice);
        }
    }

    /// A chunk of new samples is there: the network's voice for it.
    fn chunk(&mut self) {
        let mut out = [0.0f32; STEP];
        self.silent = if self.fresh.iter().any(|v| *v != 0.0) { 0 } else { self.silent + 1 };
        // Without weights there is no voice, rather than the speaker's own.
        // In a silence as long as all the network remembers nothing changes
        // in it, and its voice is silence: nothing to work out.
        #[cfg(test)]
        if self.never_rest {
            self.silent = 0;
        }
        if self.silent <= SETTLED
            && let Some(weights) = weights::ready()
        {
            let heard = self.level.before(&mut self.fresh);
            let mut sound = [0.0f32; STEP + AROUND];
            sound[..AROUND].copy_from_slice(&self.before);
            sound[AROUND..].copy_from_slice(&self.fresh);
            self.before.copy_from_slice(&sound[STEP..]);
            self.net.run(weights, &sound, &mut out);
            self.level.after(heard, &mut out);
        }
        if !std::mem::take(&mut self.early) {
            for sample in out {
                self.up.push(sample);
            }
        }
    }
}

/// The least the voice can be held back by, frames, so that every frame is
/// there when it is due however the calls are cut: the longest wait there
/// is, of the first frame that needs a chunk for that chunk's last sample.
fn latency(down: &Resampler, up: &Resampler) -> usize {
    // How frames and chunks fall together repeats after a thousand chunks at
    // any rate at all (at 48 kHz after one, at 44.1 kHz after ten).
    let wait = |chunk: usize| down.needs((chunk + 1) * STEP + HOP - 1).saturating_sub(up.first_with(chunk * STEP));
    (1..=1000).map(wait).max().unwrap_or(0)
}
