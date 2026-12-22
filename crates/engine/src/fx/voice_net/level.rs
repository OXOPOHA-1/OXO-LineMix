//! The level the network hears the voice at, and the level its voice comes
//! out at.
//!
//! The network was made on recordings of one loudness and is sensitive to
//! it: fed too loud or too quiet it breaks into the octave below. Measured
//! over nine clips of three speakers and a recording of single letters: the
//! share of the voice an octave or so off its tune.
//! Fed as they were recorded it is 15% of the speech and 65% of the letters.
//! Speech wants to be heard loud, letters quiet: brought to -23 dBFS the
//! figures are 20% and 10%, to -22 18% and 11%, to -21 16% and 13%, to -20
//! 15% and 17%, which is where they are brought: the speech as a whole
//! loses nothing by it (one clip does, 22% for 16%, others gain). The level
//! is the mean of the decibels of the sounding moments, not of their power,
//! so that a few loud ones do not count for all.
//!
//! So the voice is brought to that level, slowly, and taken back after the
//! network. The network also gives its voice out 4 to 10 dB quieter than it
//! got it, by the speaker: the loudness of the two is compared over the same
//! sounding moments, and the rest made up.

use super::net::STEP;
use super::resample::NET_RATE;
use crate::fx::k_weight::KWeight;

/// The level the network hears the voice at, dBFS: the mean of the levels,
/// in decibels, of the sounding chunks.
const TARGET_DB: f32 = -20.0;
/// What the voice is taken for before any was heard: rather too loud, since
/// too loud is what breaks the network at once.
const FIRST_DB: f32 = -12.0;
/// The quietest and loudest voice brought all the way there.
const RANGE_DB: (f32, f32) = (-55.0, -3.0);
/// Below this nothing is a voice; and how far over the background noise and
/// under the voice's own peaks a chunk counts towards the voice's level.
const SILENCE_DB: f32 = -65.0;
const OVER_NOISE_DB: f32 = 10.0;
const UNDER_PEAK_DB: f32 = 15.0;
/// How fast the peaks are forgotten while something sounds, dB a second.
const PEAK_FALL_DB: f32 = 10.0;
/// The background noise is the quietest chunk of the last [`NOISES`] times
/// this many seconds: so a sound that has only just begun, or never changes,
/// is taken for noise until it dips.
const NOISE_SECONDS: f32 = 1.5;
const NOISES: usize = 4;
/// The level follows the last seconds of the voice sounding, this many, and
/// its loudness against the network's voice the last of those; at first
/// quicker, as if so many chunks had been heard at the usual levels.
const FOLLOW_SECONDS: f32 = 4.0;
const LOUDNESS_SECONDS: f32 = 2.0;
const FIRST_CHUNKS: f32 = 4.0;
/// No chunk goes in further over the voice's level than this (its loudest
/// chunks are some 10 dB over it): a voice suddenly louder is turned down
/// at once.
const LOUDEST_DB: f32 = 12.0;
/// The usual: how much quieter the network's voice is, dB, and how much
/// that may be made up or taken off.
const USUAL_LOSS_DB: f32 = 5.5;
const LOSS_RANGE_DB: (f32, f32) = (-6.0, 20.0);
/// How far a chunk may come out over what came in: while the voice sounds
/// (the two voices' sounds differ in strength), and otherwise not at all,
/// so that no background noise is made louder. What came in counts for a
/// little longer than it lasts: it falls this fast, dB a chunk.
const OVER_VOICE_DB: f32 = 9.0;
const FALL_DB: f32 = 4.0;
/// A change of that limit takes this many samples (2 ms).
const LIMIT_RAMP: usize = 32;

const CHUNK_SECONDS: f32 = STEP as f32 / NET_RATE as f32;

/// What a chunk was found to be, for [`Level::after`].
#[derive(Clone, Copy)]
pub(super) struct Heard {
    /// Its loudness (K-weighted), as power.
    power: f32,
    /// Whether it was more than the background noise.
    voiced: bool,
    /// The gain it went into the network with, at its start and end.
    gain: (f32, f32),
}

pub(super) struct Level {
    /// The voice's level, dBFS, and how many sounding chunks it is from.
    voice_db: f32,
    chunks: f32,
    peak_db: f32,
    noises: [f32; NOISES],
    noise_chunks: usize,
    gain: f32,
    /// The loudness of what came in and of the network's voice, as power,
    /// over the same chunks.
    loudness_in: f32,
    loudness_out: f32,
    made_up: f32,
    weigh_in: KWeight,
    weigh_out: KWeight,
    /// What came in, dB, falling slowly; and the limit laid on what goes out.
    lately_db: f32,
    limit: f32,
}

fn decibels(power: f32) -> f32 {
    10.0 * power.max(1e-12).log10()
}

fn gain_of(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn mean_square(sound: &[f32]) -> f32 {
    sound.iter().map(|v| v * v).sum::<f32>() / sound.len() as f32
}

impl Level {
    pub(super) fn new() -> Self {
        Self {
            voice_db: FIRST_DB,
            chunks: FIRST_CHUNKS,
            peak_db: SILENCE_DB,
            noises: [f32::MAX; NOISES],
            noise_chunks: 0,
            gain: gain_of(TARGET_DB - FIRST_DB),
            loudness_in: 0.0,
            loudness_out: 0.0,
            made_up: gain_of(USUAL_LOSS_DB),
            weigh_in: KWeight::new(NET_RATE as f32),
            weigh_out: KWeight::new(NET_RATE as f32),
            lately_db: -120.0,
            limit: 1.0,
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    pub(super) fn gain(&self) -> f32 {
        self.gain
    }

    /// The new samples of a chunk, brought to the network's level in place.
    pub(super) fn before(&mut self, sound: &mut [f32; STEP]) -> Heard {
        let db = decibels(mean_square(sound));
        let power = sound.iter().map(|v| self.weigh_in.tick(*v).powi(2)).sum::<f32>() / STEP as f32;
        // The quietest of late is the noise: a voice has its gaps.
        self.noise_chunks += 1;
        if self.noise_chunks as f32 * CHUNK_SECONDS >= NOISE_SECONDS {
            self.noise_chunks = 0;
            self.noises.rotate_right(1);
            self.noises[0] = f32::MAX;
        }
        self.noises[0] = self.noises[0].min(db);
        let noise = self.noises.iter().copied().fold(f32::MAX, f32::min);
        let voiced = db > (noise + OVER_NOISE_DB).max(SILENCE_DB);
        if voiced {
            self.peak_db = (self.peak_db - PEAK_FALL_DB * CHUNK_SECONDS).max(db);
        }
        // In a pause everything stays as it was.
        let before = self.gain;
        if voiced && db > self.peak_db - UNDER_PEAK_DB {
            self.chunks = (self.chunks + 1.0).min(FOLLOW_SECONDS / CHUNK_SECONDS);
            self.voice_db += (db - self.voice_db) / self.chunks;
            self.voice_db = self.voice_db.max(db - LOUDEST_DB);
            self.gain = gain_of(TARGET_DB - self.voice_db.clamp(RANGE_DB.0, RANGE_DB.1));
        }
        let step = (self.gain - before) / STEP as f32;
        for (n, value) in sound.iter_mut().enumerate() {
            *value *= before + step * (n + 1) as f32;
        }
        self.lately_db = (self.lately_db - FALL_DB).max(db);
        Heard { power, voiced, gain: (before, self.gain) }
    }

    /// The network's voice for that chunk, taken back to the level the
    /// chunk came in at, in place.
    pub(super) fn after(&mut self, heard: Heard, sound: &mut [f32; STEP]) {
        let made_up = self.made_up;
        let mut power = 0.0;
        let mut plain = 0.0;
        let slope = (heard.gain.1 - heard.gain.0) / STEP as f32;
        for (n, value) in sound.iter_mut().enumerate() {
            *value /= heard.gain.0 + slope * (n + 1) as f32;
            power += self.weigh_out.tick(*value).powi(2);
            plain += *value * *value;
        }
        if heard.voiced {
            if self.loudness_out == 0.0 {
                // Until more is known, the usual, at this voice's loudness.
                self.loudness_in = heard.power;
                self.loudness_out = heard.power / 10f32.powf(USUAL_LOSS_DB / 10.0);
            }
            let chunks = self.chunks.min(LOUDNESS_SECONDS / CHUNK_SECONDS);
            self.loudness_in += (heard.power - self.loudness_in) / chunks;
            self.loudness_out += (power / STEP as f32 - self.loudness_out) / chunks;
            let loss = decibels(self.loudness_in) - decibels(self.loudness_out);
            self.made_up = gain_of(loss.clamp(LOSS_RANGE_DB.0, LOSS_RANGE_DB.1));
        }
        let over = if heard.voiced { OVER_VOICE_DB } else { 0.0 };
        let goes_out = decibels(plain / STEP as f32 * self.made_up * self.made_up);
        let before = self.limit;
        self.limit = gain_of((self.lately_db + over - goes_out).min(0.0));
        for (n, value) in sound.iter_mut().enumerate() {
            let along = (n + 1) as f32;
            let made_up = made_up + (self.made_up - made_up) * along / STEP as f32;
            let limit = before + (self.limit - before) * (along / LIMIT_RAMP as f32).min(1.0);
            *value *= made_up * limit;
        }
    }
}
