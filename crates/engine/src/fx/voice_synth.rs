//! The voice supplies a spectral envelope to the vocoder and a note and level
//! to the mono synth. Both hear the same tracker during a mode change.

mod settings;
#[cfg(test)]
mod tests;
mod tracker;
mod vocoder;

use super::modulation::{Ramp, blend};
use super::reverb::flush;
use super::{Effect, Processor};
pub use settings::*;
use tracker::Tracker;
use vocoder::Vocoder;

/// The synth is brought to the voice's own level: how long the two levels
/// are measured over, s; how slowly the level of the synth follows, s; below
/// what the voice is not listened to (a pause is not a quiet voice); and how
/// far the synth is brought up or down at most.
const MATCH_SECONDS: f32 = 0.3;
const MATCH_GLIDE_SECONDS: f32 = 1.0;
const MATCH_QUIETEST: f32 = 1e-7;
const MATCH_RANGE: (f32, f32) = (0.25, 16.0);
/// The synth never goes over the voice's own peaks of late (held this long,
/// s) by more than this: a knock or a click on the microphone, smeared by
/// the vocoder's bands into a burst and brought up to the voice's level,
/// was louder than anything the voice did. Held there by turning the synth
/// down (quickly, and back over this long, s), never by bending its wave:
/// bent, it rasped.
const GUARD_SECONDS: f32 = 1.0;
const GUARD_OVER: f32 = 2.0;
const GUARD_ATTACK_SECONDS: f32 = 0.001;
const GUARD_RELEASE_SECONDS: f32 = 0.15;

fn smooth(rate: f32, ms: f32) -> f32 {
    1.0 - (-1000.0 / (rate * ms)).exp()
}

#[derive(Default, Clone, Copy)]
struct Oscillator(f32);

impl Oscillator {
    fn advance(&mut self, step: f32) -> f32 {
        // Never past half the rate: a note asked for above it (a high key
        // from a keyboard, octaves up) would run the phase away.
        let step = step.min(0.49);
        let phase = self.0;
        self.0 += step;
        if self.0 >= 1.0 {
            self.0 -= 1.0;
        }
        phase
    }

    fn saw(&mut self, step: f32) -> f32 {
        let phase = self.advance(step);
        2.0 * phase - 1.0 - blep(phase, step)
    }

    fn wave(&mut self, step: f32, square: f32, triangle: f32) -> f32 {
        let phase = self.advance(step);
        let edge = blep(phase, step);
        let saw = 2.0 * phase - 1.0 - edge;
        let mut output = saw;
        if square > 0.0 {
            let pulse = if phase < 0.5 { 1.0 } else { -1.0 };
            output += square * (pulse + edge - blep((phase + 0.5).fract(), step) - saw);
        }
        if triangle > 0.0 {
            output += triangle * (1.0 - 4.0 * (phase - 0.5).abs() - saw);
        }
        output
    }
}

// The edge correction from the author's Rebeat spreads a discontinuity over
// the two samples that straddle it, even while the frequency glides.
fn blep(phase: f32, step: f32) -> f32 {
    if phase < step {
        -(phase / step - 1.0).powi(2)
    } else if phase > 1.0 - step {
        ((phase - 1.0) / step + 1.0).powi(2)
    } else {
        0.0
    }
}

#[derive(Default)]
struct Follower {
    /// The first two saws, the sub-octave, the octave up, then five more
    /// saws for a supersaw.
    oscillators: [Oscillator; 9],
    poles: [f32; 4],
    /// Where the wobble is in its sweep, 0 to 1.
    wobble: f32,
    hz: f32,
    level: f32,
    /// The sound's level of the moment, the room's (what is always there,
    /// followed down quickly and up slowly), and whether the synth is
    /// sounding: every sound over the room plays it, a sung note at its
    /// pitch, anything else (a consonant, a clap, a zip, a rattle) at the
    /// last note heard.
    moment: f32,
    open: bool,
    /// The room (see `frame`): the slow measure of the sound, the lowest it
    /// has been without a pitch in this quarter second and in each of the
    /// last eight, the room they give (infinite until one is known), and
    /// whether a pitchless sound stands out of it now.
    slow: f32,
    quarter_lowest: f32,
    quarter_left: u32,
    lowest: [f32; 8],
    quarter_at: usize,
    room: f32,
    stands_out: bool,
    /// Frames at the start while the slow measure settles.
    learning: u32,
    /// The last key played from a keyboard, Hz.
    key_hz: f32,
    /// How many times faster than set the wobble runs now, and the voice's
    /// usual level and note (the note as the log of its pitch), with how
    /// many frames they have been learned from and whether from keys. In
    /// double precision: a step of a millionth of the way (six seconds at
    /// 192 kHz) is lost on a single-precision 8.2, and the usual note
    /// stood still within some three semitones of the note sung.
    wobble_speed: f32,
    usual_level: f64,
    usual_note: f64,
    usual_seen: u32,
    usual_from_keys: bool,
}

impl Follower {
    /// A follower that knows nothing of the room yet.
    fn new(time: &Timing) -> Self {
        Self {
            learning: time.learning,
            quarter_left: time.quarter,
            quarter_lowest: f32::INFINITY,
            lowest: [f32::INFINITY; 8],
            room: f32::INFINITY,
            wobble_speed: 1.0,
            ..Self::default()
        }
    }

    /// `reference` is the voice's usual level: the filter opens by how much
    /// louder than usual the voice is, the same on a quiet microphone and a
    /// loud one.
    /// `keys`, when the notes come from a MIDI keyboard, is the key held
    /// (and how hard it was struck), if any: then the voice plays no part.
    fn frame(&mut self, voice: f32, reference: f32, tracker: &Tracker, keys: Option<Option<(u8, u8)>>, time: &Timing, knobs: [f32; FOLLOWER_KNOBS]) -> (f32, f32) {
        let [octave, snap, glide, detune, sub, cutoff, resonance, envelope, square, triangle, mix, voices, layer, wobble_step, wobble, overdrive, attack, release, by_loudness, by_pitch] = knobs;
        if let Some(Some((note, _))) = keys {
            self.key_hz = 440.0 * ((f32::from(note) - 69.0) / 12.0).exp2();
        }
        let heard = if keys.is_some() { self.key_hz } else { tracker.hz + snap * (tracker.snapped - tracker.hz) };
        let target = octave * heard;
        self.hz = if self.hz == 0.0 { target } else { self.hz + glide * (target - self.hz) };
        let step = self.hz * time.inverse_rate;
        // The saws: the first two a detune apart (one alone, at the middle);
        // more in between and around them, each faded in as the count grows.
        let lone = (2.0 - voices).clamp(0.0, 1.0);
        let first_step = if lone > 0.0 { step * detune.powf(-1.0 + lone) } else { step / detune };
        let first = self.oscillators[0].wave(first_step, square, triangle);
        let mut saws = first;
        let mut weights = 1.0;
        let second_weight = (voices - 1.0).clamp(0.0, 1.0);
        if second_weight > 0.0 {
            saws += second_weight * self.oscillators[1].wave(step * detune, square, triangle);
            weights += second_weight;
        }
        for (k, place) in SPREAD.iter().enumerate() {
            let weight = (voices - 2.0 - k as f32).clamp(0.0, 1.0);
            if weight > 0.0 {
                saws += weight * self.oscillators[4 + k].wave(step * detune.powf(*place), square, triangle);
                weights += weight;
            }
        }
        let bass = self.oscillators[2].wave(0.5 * step, 0.0, 1.0);
        let mut source = (saws / weights + sub * bass) / (1.0 + sub);
        if layer > 0.0 {
            let up = self.oscillators[3].saw(2.0 * step);
            source = (source * (1.0 + sub) + layer * up) / (1.0 + sub + layer);
        }
        // The voice's level as power: following each wave's peaks (the
        // rectified voice), the level shook with the pitch, a rasp.
        // Its square root falls half as fast as the power: 12 ms for the
        // power is some 25 for the level.
        let square = voice * voice;
        self.moment = flush(self.moment + time.moment * (square - self.moment));
        // A sound with a pitch always plays the synth. One without (a
        // consonant, a clap, a zip, a rattle) plays it on the last note
        // when it stands out of the room: the lowest the pitchless sound
        // has been over the last two seconds (kept as the lowest of each
        // quarter second), on a slower measure than the moment's so the
        // room's own flutter does not count. A pitchless sound that goes on
        // for seconds (a fan switched on) so becomes the room.
        self.slow = flush(self.slow + time.slow * (square - self.slow));
        if self.learning > 0 {
            // The slow measure is still rising from nothing.
            self.learning -= 1;
        } else {
            if !tracker.voiced {
                self.quarter_lowest = self.quarter_lowest.min(self.slow);
            }
            self.quarter_left = self.quarter_left.saturating_sub(1);
            if self.quarter_left == 0 {
                self.quarter_left = time.quarter;
                self.lowest[self.quarter_at] = self.quarter_lowest;
                self.quarter_at = (self.quarter_at + 1) % self.lowest.len();
                self.quarter_lowest = f32::INFINITY;
                // Two seconds of nothing but pitched sound say nothing of
                // the room: it stays what it was.
                let lowest = self.lowest.iter().copied().fold(f32::INFINITY, f32::min);
                if lowest.is_finite() {
                    self.room = lowest;
                }
            }
        }
        let room = self.room.min(self.quarter_lowest).max(ROOM_QUIETEST);
        let over = self.moment / room;
        self.stands_out = room.is_finite() && self.learning == 0 && if self.stands_out { over > ROOM_CLOSE } else { over > ROOM_OPEN };
        self.open = tracker.voiced || self.stands_out;
        let mut power = if self.open { square } else { 0.0 };
        let mut reference = reference;
        // From a keyboard: as loud as the key was struck.
        if let Some(held) = keys {
            power = held.map_or(0.0, |(_, velocity)| (KEY_LEVEL * f32::from(velocity) / 127.0).powi(2));
            self.open = held.is_some();
            reference = KEY_LEVEL;
        }
        let speed = if power > self.level { attack } else { release };
        self.level = flush(self.level + speed * (power - self.level));
        let level = self.level.sqrt();
        let mut hz = cutoff * (1.0 + 0.6 * envelope * level / reference.max(1e-6));
        // The wobble sweeps the filter down and back up; its speed can
        // follow the voice.
        if wobble > 0.0 {
            let mut wanted = 1.0;
            if (by_loudness > 0.0 || by_pitch > 0.0) && self.open && heard > 0.0 {
                // The usual level and note: the mean of all there has been
                // at first, of the last seconds later.
                // Started afresh when the notes come from elsewhere: a key
                // is some other loudness than the voice was, and after six
                // seconds of the one the other ran the wobble at its limit.
                if self.usual_from_keys != keys.is_some() {
                    self.usual_from_keys = keys.is_some();
                    self.usual_seen = 0;
                }
                self.usual_seen = self.usual_seen.saturating_add(1);
                let learn = (1.0 / f64::from(self.usual_seen)).max(time.usual);
                let note = heard.log2();
                self.usual_level += learn * (f64::from(level) - self.usual_level);
                self.usual_note += learn * (f64::from(note) - self.usual_note);
                let louder = (level / (self.usual_level as f32).max(1e-6)).powf(WOBBLE_LOUDNESS_POWER);
                let higher = (12.0 * (note - self.usual_note as f32) / WOBBLE_DOUBLING_SEMITONES).exp2();
                wanted += by_loudness * (louder.clamp(WOBBLE_SPEED_RANGE.0, WOBBLE_SPEED_RANGE.1) - 1.0);
                wanted += by_pitch * (higher.clamp(WOBBLE_SPEED_RANGE.0, WOBBLE_SPEED_RANGE.1) - 1.0);
            }
            self.wobble_speed += time.wobble_speed * (wanted - self.wobble_speed);
            self.wobble = (self.wobble + wobble_step * self.wobble_speed).fract();
            let sweep = 0.5 + 0.5 * (std::f32::consts::TAU * self.wobble).sin();
            hz *= (WOBBLE_OCTAVES * wobble * (sweep - 1.0)).exp2();
        }
        let g = (std::f32::consts::PI * (hz * time.inverse_rate).min(0.42)).tan();
        let gain = g / (1.0 + g);
        // The four-pole ladder from the author's Rebeat solves the feedback
        // using all four stored states before it advances any of the stages.
        let [a, b, c, d] = self.poles;
        let history = (((a * gain + b) * gain + c) * gain + d) * (1.0 - gain);
        let feedback = resonance * 3.8;
        let drive = (source - feedback * history) / (1.0 + feedback * gain.powi(4));
        let mut signal = drive / (1.0 + 0.35 * drive.abs());
        for pole in &mut self.poles {
            let delta = gain * (signal - *pole);
            signal = *pole + delta;
            *pole = flush(signal + delta);
        }
        if overdrive > 0.0 {
            let push = 1.0 + 9.0 * overdrive;
            signal = (signal * push).tanh() / push.sqrt();
        }
        (signal * level * (1.5 + resonance), mix)
    }
}

struct Timing {
    inverse_rate: f32,
    moment: f32,
    /// The slow measure of the sound for the room, a quarter of a second in
    /// frames, and how long the slow measure takes to settle at the start.
    slow: f32,
    quarter: u32,
    learning: u32,
    /// How quickly the wobble's speed glides, and the voice's usual level
    /// and note are learned.
    wobble_speed: f32,
    usual: f64,
}

/// How loud a key struck at full velocity plays the synth (it is then
/// brought to the voice's level, if a voice was ever heard).
const KEY_LEVEL: f32 = 0.25;

/// The follower's knobs as they glide.
const FOLLOWER_KNOBS: usize = 20;
/// The wobble's speed following the voice. Louder than usual, or higher
/// than usual, it goes faster, quieter or lower slower: at most this many
/// times either way. By loudness: the speed goes as the loudness against
/// the usual one to this power. By pitch: it doubles every so many
/// semitones over the voice's usual note. Both usual ones are learned as it
/// goes (over so long, ms): the voice's own level of the last 0.3 s, which
/// the filter opens by, would call every held note usual at once. The
/// speed glides to where it is wanted over this long, ms.
const WOBBLE_SPEED_RANGE: (f32, f32) = (0.5, 4.0);
const WOBBLE_LOUDNESS_POWER: f32 = 1.5;
const WOBBLE_DOUBLING_SEMITONES: f32 = 6.0;
const WOBBLE_USUAL_MS: f32 = 6000.0;
const WOBBLE_SPEED_GLIDE_MS: f32 = 60.0;
/// Where the third to seventh saws sit, in detunes from the middle.
const SPREAD: [f32; 5] = [0.0, -0.5, 0.5, -0.75, 0.75];
/// How far the wobble sweeps the filter down at its deepest, octaves.
const WOBBLE_OCTAVES: f32 = 5.0;

/// The room under the sound: a sound plays the synth once it is this much
/// over it (as power: 9 dB), and stops when it falls under this (6 dB); the
/// room is never taken for quieter than this (silence is not a room).
const ROOM_OPEN: f32 = 8.0;
const ROOM_CLOSE: f32 = 4.0;
const ROOM_QUIETEST: f32 = 1e-9;


pub(super) struct VoiceSynthUnit {
    rate: u32,
    time: Timing,
    tracker: Tracker,
    spec: VoiceSynthSpec,
    vocoder: Vocoder,
    follower: Follower,
    follower_knobs: Ramp<FOLLOWER_KNOBS>,
    mode_mix: Ramp<1>,
    sounding: bool,
    vocoder_active: bool,
    follower_active: bool,
    /// The voice's and the synth's power lately, and the gain that brings
    /// the synth to the voice's level (a vocoder's or a synth's own level
    /// depends on its settings and the voice; heard beside the voice, or
    /// instead of it, it should be as loud).
    voice_power: f32,
    synth_power: f32,
    makeup: f32,
    /// The voice's peak of late, and the synth's (for the guard).
    voice_peak: f32,
    synth_peak: f32,
    /// For the window: the loudest in and out since it last looked, and the
    /// live spectrum of what comes out while it is open.
    peak_in: f32,
    peak_out: f32,
    watched: bool,
    analyser: Option<Box<super::analyser::Analyser>>,
    /// The ear's weighting of the voice and of the synth, for matching
    /// their levels as heard: a bass an octave down, matched by its plain
    /// power, sounded much quieter than the voice.
    weights: [super::k_weight::KWeight; 2],
}

impl VoiceSynthUnit {
    pub(super) fn new(rate: u32) -> Self {
        let rate = rate.max(12_000);
        let hz = rate as f32;
        let ramp = (0.045 * hz).round() as u32;
        let mut unit = Self {
            rate,
            time: Timing {
                inverse_rate: 1.0 / hz,
                moment: smooth(hz, 20.0),
                slow: smooth(hz, 100.0),
                quarter: (hz * 0.25) as u32,
                learning: (hz * 0.3) as u32,
                wobble_speed: smooth(hz, WOBBLE_SPEED_GLIDE_MS),
                usual: 1.0 - (-1000.0 / (f64::from(hz) * f64::from(WOBBLE_USUAL_MS))).exp(),
            },
            tracker: Tracker::new(rate),
            spec: Default::default(),
            vocoder: Vocoder::new(hz, ramp),
            follower: Follower::default(),
            follower_knobs: Ramp::new(ramp),
            mode_mix: Ramp::new((0.020 * hz).round() as u32),
            sounding: false,
            vocoder_active: false,
            follower_active: false,
            voice_power: 0.0,
            synth_power: 0.0,
            makeup: 1.0,
            voice_peak: 0.0,
            synth_peak: 0.0,
            peak_in: 0.0,
            peak_out: 0.0,
            watched: false,
            analyser: None,
            weights: [super::k_weight::KWeight::new(hz); 2],
        };
        unit.follower = Follower::new(&unit.time);
        unit.set_knobs();
        unit
    }

    fn set_knobs(&mut self) {
        self.mode_mix.set([f32::from(self.spec.mode == VoiceSynthMode::Follower)], self.sounding);
        self.vocoder.set(self.spec.vocoder, self.vocoder_active);
        let f = self.spec.follower;
        self.follower_knobs.set(
            [
                f.octave.exp2(),
                f32::from(f.snap),
                smooth(self.rate as f32, f.glide_ms.max(0.1)),
                (f.detune_cents / 2400.0).exp2(),
                f.sub,
                f.cutoff_hz,
                f.resonance,
                f.envelope,
                f32::from(f.wave == SynthWave::Square),
                f32::from(f.wave == SynthWave::Triangle),
                f.mix,
                f.voices,
                f.layer,
                f.wobble_hz / self.rate as f32,
                // A wobble that does not move is none: with the speed at
                // nothing ("Off" in the window) the depth still held the
                // filter down, half the sweep from the start or wherever
                // the sweep had stopped, and the sound was only duller.
                if f.wobble_hz > 0.0 { f.wobble } else { 0.0 },
                f.drive,
                smooth(self.rate as f32, f.attack_ms),
                smooth(self.rate as f32, f.release_ms),
                f32::from(f.wobble_follow == WobbleFollow::Loudness),
                f32::from(f.wobble_follow == WobbleFollow::Pitch),
            ],
            self.follower_active,
        );
    }
}

impl Processor for VoiceSynthUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::VoiceSynth(spec) = effect {
            self.spec = spec.sanitised();
            self.set_knobs();
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let rate = self.rate as f32;
        let measure = smooth(rate, 1000.0 * MATCH_SECONDS);
        let glide = smooth(rate, 1000.0 * MATCH_GLIDE_SECONDS);
        let let_go = smooth(rate, 1000.0 * GUARD_SECONDS);
        let (guard_attack, guard_release) = (smooth(rate, 1000.0 * GUARD_ATTACK_SECONDS), smooth(rate, 1000.0 * GUARD_RELEASE_SECONDS));
        for frame in stereo.chunks_exact_mut(2) {
            self.sounding = true;
            let dry = [frame[0], frame[1]];
            let voice = 0.5 * (dry[0] + dry[1]);
            self.tracker.push(voice);
            let size = dry[0].abs().max(dry[1].abs());
            self.voice_peak = if size > self.voice_peak { size } else { flush(self.voice_peak + let_go * (size - self.voice_peak)) };
            let [fade] = self.mode_mix.next();
            let mut vocoded = (0.0, 0.0);
            if fade < 1.0 {
                vocoded = self.vocoder.frame(voice, self.tracker.hz, self.tracker.voiced, self.time.inverse_rate);
            } else if self.vocoder_active {
                self.vocoder.clear();
            }
            let mut played = (0.0, 0.0);
            if fade > 0.0 {
                let reference = self.voice_power.sqrt();
                let keys = (self.spec.follower.source == NoteSource::Midi).then(crate::midi::playing);
                played = self.follower.frame(voice, reference, &self.tracker, keys, &self.time, self.follower_knobs.next());
            } else if self.follower_active {
                self.follower = Follower::new(&self.time);
            }
            let heard = (1.0 - fade) * vocoded.0 + fade * played.0;

            // The guard: the synth turned down while it would go over the
            // voice's own peaks by more than GUARD_OVER.
            let size = (heard * self.makeup).abs();
            let speed = if size > self.synth_peak { guard_attack } else { guard_release };
            self.synth_peak = flush(self.synth_peak + speed * (size - self.synth_peak));
            // Played from a keyboard there is no voice to measure against:
            // the guard holds it at full scale.
            let from_keys = self.spec.mode == VoiceSynthMode::Follower && self.spec.follower.source == NoteSource::Midi;
            let ceiling = if from_keys { 1.0 } else { GUARD_OVER * self.voice_peak };
            let gain = self.makeup * if self.synth_peak > ceiling { ceiling / self.synth_peak } else { 1.0 };

            let mut output = blend(dry, [vocoded.0 * gain; 2], vocoded.1);
            if fade > 0.0 {
                let synth = blend(dry, [played.0 * gain; 2], played.1);
                output = if fade == 1.0 { synth } else { blend(output, synth, fade) };
            }
            self.vocoder_active = fade < 1.0;
            self.follower_active = fade > 0.0;
            self.peak_in = self.peak_in.max(dry[0].abs()).max(dry[1].abs());
            self.peak_out = self.peak_out.max(output[0].abs()).max(output[1].abs());
            frame.copy_from_slice(&output);

            let square = voice * voice;
            let [voice_weight, synth_weight] = &mut self.weights;
            let (voice_heard, synth_heard) = (voice_weight.tick(voice), synth_weight.tick(heard));
            // Matched only while the synth sounds (measured through its
            // pauses, the synth's level sank and the gain climbed: the next
            // note came in far too loud). From keys there is no voice to
            // match: the synth plays at its own level.
            let synth_sounds = fade < 1.0 || self.follower.open;
            if from_keys {
                self.makeup += glide * (1.0 - self.makeup);
            } else if square > MATCH_QUIETEST && synth_sounds {
                self.voice_power = flush(self.voice_power + measure * (voice_heard * voice_heard - self.voice_power));
                self.synth_power = flush(self.synth_power + measure * (synth_heard * synth_heard - self.synth_power));
                if self.synth_power > MATCH_QUIETEST * 1e-2 {
                    let wanted = (self.voice_power / self.synth_power).sqrt().clamp(MATCH_RANGE.0, MATCH_RANGE.1);
                    self.makeup += glide * (wanted - self.makeup);
                }
            }
        }
        if self.watched
            && let Some(analyser) = &mut self.analyser
        {
            analyser.push(stereo);
        }
    }

    fn watch(&mut self, on: bool) {
        self.watched = on;
        if on && self.analyser.is_none() {
            self.analyser = Some(Box::new(super::analyser::Analyser::new(self.rate)));
        }
    }

    fn spectrum(&mut self) -> Option<&[f32; super::analyser::SPECTRUM_BANDS]> {
        self.analyser.as_mut()?.take()
    }

    /// The loudest in and out, the pitch heard and the one played.
    fn readings(&mut self) -> Option<super::Readings> {
        let heard = if self.tracker.voiced { self.tracker.hz } else { 0.0 };
        let played = match self.spec.mode {
            VoiceSynthMode::Follower if self.follower.open => self.follower.hz,
            VoiceSynthMode::Vocoder if self.tracker.voiced => self.vocoder.playing_hz(),
            _ => 0.0,
        };
        Some(super::Readings {
            input: std::mem::take(&mut self.peak_in),
            output: std::mem::take(&mut self.peak_out),
            heard_hz: heard,
            played_hz: played,
            ..super::Readings::default()
        })
    }

    /// Played from a keyboard it makes sound out of nothing. On a source
    /// that sends nothing while it is silent (one program, or all that
    /// plays on a device) the keys were mute until something else played
    /// there: such a stream only keeps moving for an effect that says so.
    fn is_generator(&self) -> bool {
        self.spec.mode == VoiceSynthMode::Follower && self.spec.follower.source == NoteSource::Midi
    }

    fn clear(&mut self) {
        self.tracker = Tracker::new(self.rate);
        self.vocoder.clear();
        self.follower = Follower::new(&self.time);
        self.sounding = false;
        self.vocoder_active = false;
        self.follower_active = false;
        self.voice_power = 0.0;
        self.synth_power = 0.0;
        self.makeup = 1.0;
        self.voice_peak = 0.0;
        self.synth_peak = 0.0;
        for weight in &mut self.weights {
            weight.clear();
        }
        self.set_knobs();
    }
}
