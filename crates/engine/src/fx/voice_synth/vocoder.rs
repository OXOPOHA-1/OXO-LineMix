use super::{Oscillator, Ramp, VocoderCarrier, VocoderKnobs, flush, smooth};
use std::f32::consts::TAU;

const BANDS: usize = 20;

#[derive(Clone, Copy, Default)]
struct BandPass {
    z1: f32,
    z2: f32,
}

impl BandPass {
    fn tick(&mut self, input: f32, gain: f32, feedback: f32) -> f32 {
        let scaled = gain * input;
        let output = scaled + self.z1;
        self.z1 = flush(feedback * output + self.z2);
        self.z2 = flush((2.0 * gain - 1.0) * output - scaled);
        output
    }
}

#[derive(Clone, Copy, Default)]
struct Channel {
    analysis: [BandPass; 2],
    synthesis: [BandPass; 2],
    /// The band's level, followed in two smoothing steps: one alone,
    /// quick enough for words, let the ripple of the voice's own waves
    /// through (a level shaking with the pitch), heard as a rasp.
    level: f32,
    smoothed: f32,
}

pub(super) struct Vocoder {
    channels: [Channel; BANDS],
    sine: [f32; BANDS],
    cosine: [f32; BANDS],
    gain: Ramp<BANDS>,
    colour: Ramp<BANDS>,
    knobs: Ramp<9>,
    oscillators: [Oscillator; 3],
    seed: u32,
    /// The noise made as strong in every band at any rate. Noise of one
    /// size per sample is spread over half the rate, and a band is as wide
    /// in Hz at any rate: there was 3 dB less of it in each at 96 kHz and
    /// 6 dB less at 192 kHz than at 48 kHz, where it was tuned by ear, and
    /// the consonants came out that much weaker against the vowels.
    noise_level: f32,
    attack: f32,
    release: f32,
    second: f32,
    unvoiced: f32,
    /// How quickly the hiss for consonants comes and goes: the tracker's
    /// voiced or not flickers on the edges of words, and following it at
    /// once made the hiss crackle.
    hiss_speed: f32,
    /// The carrier's pitch, gliding to each new reading of the voice's: the
    /// tracker reads every 5 ms, and stepping with it made the pitch
    /// flutter 200 times a second, a buzz.
    pitch: f32,
    pitch_speed: f32,
    /// The voice's top lifted before it is analysed (a first-order shelf,
    /// +6 dB above some 2.5 kHz), as vocoder makers advise: the consonants
    /// that carry the words are quiet in a voice, and the carrier spoke
    /// them too softly to understand.
    emphasis: f32,
    emphasis_pole: f32,
}

impl Vocoder {
    pub fn new(rate: f32, ramp: u32) -> Self {
        let angle = |i| TAU * 100.0 * 80.0f32.powf(i as f32 / (BANDS - 1) as f32) / rate;
        Self {
            channels: [Channel::default(); BANDS],
            sine: std::array::from_fn(|i| angle(i).sin()),
            cosine: std::array::from_fn(|i| 2.0 * angle(i).cos()),
            gain: Ramp::new(ramp),
            colour: Ramp::new(ramp),
            knobs: Ramp::new(ramp),
            oscillators: Default::default(),
            seed: 7,
            noise_level: (rate / 48000.0).sqrt(),
            attack: smooth(rate, 4.0),
            release: smooth(rate, 25.0),
            second: smooth(rate, 6.0),
            unvoiced: 1.0,
            hiss_speed: smooth(rate, 15.0),
            pitch: 0.0,
            pitch_speed: smooth(rate, 15.0),
            emphasis: 0.0,
            emphasis_pole: (-TAU * 2500.0 / rate).exp(),
        }
    }

    pub fn set(&mut self, v: VocoderKnobs, audible: bool) {
        // Both cascades have unity gain at their centre as the bandwidth changes.
        let q = 1.6 + 4.0 * v.sharpness;
        self.gain.set(self.sine.map(|s| s / (2.0 * q + s)), audible);
        self.colour.set(
            std::array::from_fn(|i| {
                let position = i as f32 / (BANDS - 1) as f32;
                // A saw has less energy in its upper bands. Lift those bands to carry
                // the formants, then tilt the spectrum about its middle for brightness.
                3.0 * (position * 2.4 + (position - 0.5) * 4.0 * (v.brightness - 0.5)).exp2()
            }),
            audible,
        );
        self.knobs.set(
            [
                v.octave.exp2(),
                f32::from(v.carrier == VocoderCarrier::Chord),
                f32::from(v.carrier == VocoderCarrier::Noise),
                130.8128 * (v.root / 12.0).exp2(),
                (if v.minor { 3.0f32 } else { 4.0 } / 12.0).exp2(),
                v.layer,
                v.consonants,
                v.mix,
                v.drive,
            ],
            audible,
        );
    }

    pub fn frame(&mut self, input: f32, pitch: f32, voiced: bool, inverse_rate: f32) -> (f32, f32) {
        // Lows of the voice followed by a one-pole low-pass; what is left
        // is its top, added once more.
        self.emphasis = flush(input + self.emphasis_pole * (self.emphasis - input));
        let input = input + (input - self.emphasis);
        let [octave, chord, whisper, root, third, layer, consonants, mix, drive] = self.knobs.next();
        self.pitch = if self.pitch == 0.0 { pitch } else { self.pitch + self.pitch_speed * (pitch - self.pitch) };
        let pitch = self.pitch;
        let step = (pitch + chord * (root - pitch)) * octave * inverse_rate;
        let mut carrier = self.oscillators[0].saw(step);
        let extra = layer + chord * (1.0 - layer);
        if extra > 0.0 {
            let middle = self.oscillators[1].saw(step * (1.5 + chord * (third - 1.5)));
            let upper = self.oscillators[2].saw(step * (2.0 - 0.5 * chord));
            carrier = (carrier + extra * (middle + upper) * 0.7) / (1.0 + extra);
        }
        self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = (self.seed >> 8) as f32 * (2.0 / 16777216.0) - 1.0;
        self.unvoiced = flush(self.unvoiced + self.hiss_speed * (f32::from(!voiced) - self.unvoiced));
        carrier += whisper * (noise - carrier);
        if drive > 0.0 {
            carrier = (carrier * (1.0 + 8.0 * drive)).tanh();
        }
        // The noise is brought up for the rate after the drive: overdriven
        // it is as large at any size.
        carrier *= 1.0 + whisper * (self.noise_level - 1.0);
        let hiss = consonants * self.unvoiced * (noise * self.noise_level - carrier);
        let gain = self.gain.next();
        let colour = self.colour.next();
        let mut output = 0.0;
        for (i, band) in self.channels.iter_mut().enumerate() {
            let b = gain[i];
            let feedback = self.cosine[i] * (1.0 - b);
            let analyse = band.analysis[0].tick(input, b, feedback);
            let level = band.analysis[1].tick(analyse, b, feedback).abs();
            let speed = if level > band.level { self.attack } else { self.release };
            band.level = flush(band.level + speed * (level - band.level));
            band.smoothed = flush(band.smoothed + self.second * (band.level - band.smoothed));
            // Bring in noise above 1 kHz so a consonant survives even between notes.
            let drive = carrier + ((i as f32 - 10.0) * 0.25).clamp(0.0, 1.0) * hiss;
            let first = band.synthesis[0].tick(drive, b, feedback);
            output += colour[i] * band.smoothed * band.synthesis[1].tick(first, b, feedback);
        }
        (output, mix)
    }

    /// The pitch the carrier plays now, Hz (0: none). A chord stands on
    /// its own root whatever the voice sings, and noise has no note: the
    /// window showed both as playing the voice's note.
    pub fn playing_hz(&self) -> f32 {
        let [octave, chord, whisper, root, ..] = self.knobs.now();
        if whisper > 0.5 { 0.0 } else { (self.pitch + chord * (root - self.pitch)) * octave }
    }

    pub fn clear(&mut self) {
        self.channels = [Channel::default(); BANDS];
        self.oscillators = Default::default();
        self.unvoiced = 1.0;
        self.pitch = 0.0;
        self.emphasis = 0.0;
        self.seed = 7;
    }
}
