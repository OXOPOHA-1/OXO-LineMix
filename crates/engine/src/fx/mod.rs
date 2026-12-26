//! Effect chains.
//!
//! A chain is an ordered list of effects. One can sit on a source (before it
//! is split to its cables), on a single cable, or on a sink (on the finished
//! mix); all three run the same code.
//!
//! The description ([`ChainSpec`]) is plain data owned by the application. A
//! realtime thread owns a [`ChainState`] and reads the current description
//! through a [`ChainShared`]. A change takes effect on the next block and
//! never waits for a lock on the audio thread: if the application is writing
//! the setting just then, the next block picks it up. Running a block does
//! not allocate (except the first time an effect's window asks for a live
//! spectrum). Taking a change may, once per change: adding an effect builds
//! its processor on the audio thread; some settings rebuild what they work
//! with (a curve reshaped, frames of another size, the line a gate listens
//! to, a plugin or a script picked up); a file asked for is read elsewhere,
//! but the request for it is sent from here. Large memory given up (a
//! sound, an impulse response, a script) is handed to a loading thread to
//! free.
//!
//! Every effect is written in terms of time (milliseconds, Hz), not samples,
//! and runs at whatever rate its stream has. Nothing here resamples.

mod amp;
mod analyser;
mod compare;
mod convolve;
mod declick;
mod delay;
mod denoise;
mod dynamics;
mod eel;
mod eq;
mod level;
mod loudness;
mod modulation;
mod reverb;
mod strip;
mod multiband;
mod oversample;
mod pitch;
mod psola;
mod voice;
mod voice_choice;
mod voice_net;
mod voice_synth;
mod script;
pub(crate) mod soundboard;
mod spectral;
mod stereo;
mod stft;
mod tape;
mod true_peak;
mod k_weight;

use std::collections::VecDeque;
use std::mem::{Discriminant, discriminant};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub use amp::{AmpChannel, AmpPreset, AmpSpec, Cabinet as AmpCabinet, Circuit as AmpCircuit, ChannelKnobs as AmpChannelKnobs};
pub use analyser::{SPECTRUM_BANDS, SPECTRUM_FROM_HZ, spectrum_band_hz};
pub use convolve::{ConvolveSpec, ImpulseStatus, MAX_IMPULSE_SECONDS, impulse_outline, impulse_status};
pub use declick::DeclickSpec;
pub use delay::{DelaySpec, MAX_DELAY_MS};
pub use pitch::{MAX_SEMITONES, MAX_WINDOW_MS, MIN_WINDOW_MS, PitchSpec};
pub use voice::{MAX_TUNE, MAX_TUNE_SPEED_MS, TUNE_FULL_PULL, MAX_VOICE_FORMANT, MAX_VOICE_SHIFT, VoiceCharacter, VoiceSpec, VoiceWay};
pub use voice_choice::{TunedVoices, VoiceChoice};
pub use denoise::{DenoiseSpec, PRINT_POINTS, PRINT_SECONDS, PRINT_STEP_HZ};
pub use dynamics::{CompressorSpec, GateSpec, LimiterSpec, MAX_LOOKAHEAD_MS, MAX_PRECOMP_MS};
pub use level::{EchoSpec, LevellerSpec, MAX_ECHO_MS, MAX_FEEDBACK, MAX_TAPS, Tap};
pub use loudness::MeterSpec;
pub use modulation::{ModulationMode, ModulationPreset, ModulationSpec, ChorusKnobs, FlangerKnobs, PhaserKnobs, EnsembleKnobs, TremoloKnobs};
pub use voice_synth::{NoteSource, WobbleFollow, VoiceSynthMode, VoiceSynthPreset, VoiceSynthSpec, VocoderKnobs, FollowerKnobs, VocoderCarrier, SynthWave};
pub use reverb::{ReverbPreset, ReverbSpec};
pub use strip::{FitMode, MAX_AIR_DB, MAX_BODY_DB, MAX_LOW_CUT_HZ, MAX_STRIP_GAIN_DB, MAX_TONE_DB, StripPreset, StripSpec, FIT_BANDS};
pub use multiband::{MAX_SPLIT_BANDS, MIN_SPLIT_BANDS, MultibandSpec, SplitBand};
pub use script::{MAX_SLIDERS, ScriptInfo, ScriptSpec, SliderInfo, script_info, script_problem};
pub(crate) use soundboard::SoundboardUnit;
pub use soundboard::{
    MAX_PADS, MAX_SOUND_SECONDS, Pad, PadAction, PadHearers, PadKey, PadMode, PadPlaying, SOUND_SHAPE, SoundShape, SoundboardSpec, SoundStatus, is_local_file, look_at_sound,
    sound_shape, sound_status,
};
pub use spectral::{CURVE_FROM_HZ, CURVE_TO_HZ, CurvePoint, MAX_CURVE_POINTS, SpectralMode, SpectralSection, SpectralSize, SpectralSpec};
pub use tape::TapeSpec;
pub use stereo::{CROSSFEED_CUTOFF_RANGE_HZ, CROSSFEED_DELAY_RANGE_MS, MAX_CHANNEL_DELAY_MS, MONO_BASS_HZ, MONO_BASS_RANGE_HZ, StereoSpec, Take, WIDEN_RANGE_MS};
pub use eq::{
    Band, BandKind, Channels, EqSpec, MAX_BANDS, MAX_FREQ, MAX_GAIN_DB, MAX_Q, MAX_SHELF_SLOPE, MIN_FREQ, MIN_Q, MIN_SHELF_SLOPE,
    PASS_SLOPES, PassCharacter, shelf_slope, shelf_width,
};
/// The parts of a stereo signal an equaliser's curve is drawn for.
pub mod part {
    pub use super::eq::{LEFT, MID, RIGHT, SIDE};
}
pub use dynamics::Oversampling;

use crate::pipe::Meter;
use crate::plugin::PluginSpec;

/// Most effects one chain can hold.
pub const MAX_EFFECTS: usize = 32;

/// One effect and its settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Effect {
    /// Parametric equaliser.
    Eq(EqSpec),
    /// Closes the line while nobody is speaking.
    Gate(GateSpec),
    /// Evens out loud and quiet passages.
    Compressor(CompressorSpec),
    /// A compressor for each part of the spectrum.
    Multiband(MultibandSpec),
    /// Rides the volume slowly towards a target loudness.
    Leveller(LevellerSpec),
    /// Repeats the sound after a delay.
    Echo(EchoSpec),
    /// Sweeps delays, phase or level to give a sustained sound movement.
    Modulation(ModulationSpec),
    /// Adds the early reflections and fading tail of a room or hall.
    Reverb(ReverbSpec),
    /// A mono guitar rig with a pedal, two valve channels and a speaker cabinet.
    Amp(AmpSpec),
    /// Holds the whole line back, up to seconds: to keep it in step with a
    /// picture or another line.
    Delay(DelaySpec),
    /// Guarantees the level never passes a ceiling.
    Limiter(LimiterSpec),
    /// Changes nothing; shows how loud the sound is at its place, in LUFS.
    Meter(MeterSpec),
    /// Removes steady background noise.
    Denoise(DenoiseSpec),
    /// Removes keyboard and mouse clicks and knocks.
    Declick(DeclickSpec),
    /// Swap, pick, widen, balance and delay the two channels.
    Stereo(StereoSpec),
    /// The voice higher or lower by semitones, at the same speed.
    Pitch(PitchSpec),
    /// The voice made into a character's: a woman's, a robot's, a radio's.
    Voice(VoiceSpec),
    /// Plays a synthesizer with the pitch or the syllables of a voice.
    VoiceSynth(VoiceSynthSpec),
    /// A channel strip: a voice from any microphone brought to a studio
    /// finish (voicing, a tube, an optical compressor).
    Strip(StripSpec),
    /// The colour of magnetic tape: highs that saturate first, a loop that
    /// remembers what the sound just did.
    Tape(TapeSpec),
    /// A drawn curve over the spectrum: equaliser, gate or compressor.
    Spectral(SpectralSpec),
    /// Sounds as if passed through a room, a cabinet or a measured filter.
    Convolve(ConvolveSpec),
    /// An effect written as a text file in the JS effects' own language.
    Script(ScriptSpec),
    /// Somebody else's effect, loaded from a plugin file.
    Plugin(PluginSpec),
    /// Sounds from files, each started by its key, mixed into the line.
    #[serde(alias = "sound_pad")]
    Soundboard(SoundboardSpec),
}

impl Effect {
    /// Delay this effect adds, in milliseconds.
    pub fn latency_ms(&self) -> f32 {
        match self {
            // A plugin's delay is only known once it is loaded.
            Effect::Eq(_)
            | Effect::Multiband(_)
            | Effect::Plugin(_)
            | Effect::Leveller(_)
            | Effect::Echo(_)
            | Effect::Modulation(_)
            | Effect::VoiceSynth(_)
            | Effect::Reverb(_)
            | Effect::Stereo(_)
            | Effect::Meter(_)
            // Its filters answer at once: they hold nothing back.
            | Effect::Strip(_)
            // What a script adds is only known once it runs.
            | Effect::Script(_)
            | Effect::Soundboard(_) => 0.0,
            // The settings window uses 48 kHz. The running chain uses its actual stream rate.
            Effect::Amp(_) => amp::LATENCY as f32 / 48.0,
            Effect::Tape(spec) => spec.latency_ms(),
            Effect::Gate(spec) => spec.sanitised().lookahead_ms,
            Effect::Compressor(spec) => spec.sanitised().latency_ms(),
            Effect::Limiter(spec) => spec.latency_ms(),
            // Both work on the same frames.
            Effect::Denoise(_) => denoise::LATENCY_MS,
            Effect::Spectral(spec) => spec.latency_ms(),
            Effect::Delay(spec) => spec.latency_ms(),
            Effect::Declick(_) => declick::LATENCY_MS,
            Effect::Pitch(spec) => spec.latency_ms(),
            Effect::Voice(spec) => spec.latency_ms(),
            Effect::Convolve(spec) if spec.path.is_empty() => 0.0,
            Effect::Convolve(_) => convolve::LATENCY_MS,
        }
    }
}

/// An effect's place in a chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    /// Stable within its chain, so that reordering keeps each effect's
    /// running state.
    pub id: u64,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub effect: Effect,
    /// A key that switches the effect on and off: the id it is known by
    /// among all hotkeys (0 while it has none yet), and the key. Kept with
    /// the effect, so that it goes wherever the effect goes.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub key_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<PadKey>,
    /// What the key does: switch the effect, or hold it on or off for as
    /// long as it is down.
    #[serde(default, skip_serializing_if = "is_toggle")]
    pub key_mode: SlotKeyMode,
}

/// What an effect's own key does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotKeyMode {
    /// Each press switches the effect on or off.
    #[default]
    Toggle,
    /// On only while the key is held.
    HoldOn,
    /// Off only while the key is held.
    HoldOff,
}

fn is_toggle(mode: &SlotKeyMode) -> bool {
    *mode == SlotKeyMode::Toggle
}

fn yes() -> bool {
    true
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(from = "SavedChain<Box<Slot>, serde_json::Value>")]
pub struct ChainSpec {
    pub slots: Vec<Slot>,
    // A newer version may understand these slots, so keep each one with
    // its original position until the chain is saved again.
    unreadable_slots: Vec<(usize, serde_json::Value)>,
}

#[derive(Serialize, Deserialize)]
struct SavedChain<Known, Unreadable> {
    #[serde(default = "Vec::new")]
    slots: Vec<SavedSlot<Known, Unreadable>>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SavedSlot<Known, Unreadable> {
    Known(Known),
    Unreadable(Unreadable),
}

impl From<SavedChain<Box<Slot>, serde_json::Value>> for ChainSpec {
    fn from(saved: SavedChain<Box<Slot>, serde_json::Value>) -> Self {
        let mut chain = Self::default();
        for (position, slot) in saved.slots.into_iter().enumerate() {
            match slot {
                SavedSlot::Known(slot) => chain.slots.push(*slot),
                // A slot with a key written twice does not read, but what
                // is kept of it holds the key once: saved, it would read on
                // the next start, and an effect nothing had looked at (a
                // plugin out of somebody's file) would come alive. What
                // reads as it is kept is a slot from the start.
                SavedSlot::Unreadable(value) => match Slot::deserialize(&value) {
                    Ok(slot) => chain.slots.push(slot),
                    Err(_) => chain.unreadable_slots.push((position, value)),
                },
            }
        }
        chain
    }
}

impl Serialize for ChainSpec {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut slots = Vec::with_capacity(self.slots.len() + self.unreadable_slots.len());
        let mut known = self.slots.iter().map(SavedSlot::Known);
        for (position, value) in &self.unreadable_slots {
            slots.extend(known.by_ref().take(position - slots.len()));
            slots.push(SavedSlot::Unreadable(value));
        }
        slots.extend(known);
        SavedChain { slots }.serialize(serializer)
    }
}

impl ChainSpec {
    pub fn from_slots(slots: Vec<Slot>) -> Self {
        Self { slots, ..Self::default() }
    }

    /// Whether any effect is switched on.
    pub fn is_active(&self) -> bool {
        self.slots.iter().any(|slot| slot.enabled)
    }

    /// Delay the whole chain adds, in milliseconds.
    pub fn latency_ms(&self) -> f32 {
        self.slots.iter().filter(|slot| slot.enabled).map(|slot| slot.effect.latency_ms()).sum()
    }

    /// Forget the slots kept only for a version that may understand them.
    /// For a chain out of somebody's file: nothing of it that cannot be
    /// looked at here is taken in.
    pub fn drop_unreadable(&mut self) {
        self.unreadable_slots.clear();
    }

    /// An id no slot of this chain uses yet.
    pub fn free_id(&self) -> u64 {
        // A slot kept for a later version has its id too: that version
        // would find two slots under one id and drop the newer one.
        let kept = self.unreadable_slots.iter().filter_map(|(_, value)| value.get("id")?.as_u64());
        // A hand-edited file could hold the largest id there is.
        self.slots.iter().map(|slot| slot.id).chain(kept).max().unwrap_or(0).saturating_add(1)
    }

    /// The first equaliser in the chain, if there is one.
    pub fn eq(&self) -> Option<&EqSpec> {
        self.slots.iter().find_map(|slot| match &slot.effect {
            Effect::Eq(spec) => Some(spec),
            _ => None,
        })
    }
}

/// The running form of one effect.
pub(crate) trait Processor: Send {
    /// Take new settings. This runs on the audio thread, when the user has
    /// changed something: it must be quick, and must not allocate unless the
    /// change itself calls for new memory (a tap added, a print requested).
    fn apply(&mut self, effect: &Effect);
    /// Process interleaved stereo in place.
    fn run(&mut self, stereo: &mut [f32]);
    /// Forget all history (after the effect was switched off for a while).
    fn clear(&mut self);
    /// Delay added, in frames.
    fn latency(&self) -> usize {
        0
    }
    /// Largest gain reduction since the previous call, in dB (0 = none).
    fn reduction_db(&mut self) -> f32 {
        0.0
    }
    /// What the effect has measured for its window since the previous call,
    /// if it measures anything beyond the reduction. Called after every
    /// block, so it must be cheap and must not allocate.
    fn readings(&mut self) -> Option<Readings> {
        None
    }
    /// Whether the effect has measured something it was asked to measure.
    fn has_finding(&self) -> bool {
        false
    }
    /// Hand over what was measured; it belongs in the effect's settings.
    fn finding(&mut self) -> Option<Vec<f32>> {
        None
    }
    /// The effect's window is open (`true`) or closed: whether to work out
    /// a live spectrum. An effect that draws one may build what it needs
    /// the first time, which is a moment the user asked for.
    fn watch(&mut self, _on: bool) {}
    /// The newest live spectrum, once, while watched: each band's level as
    /// the amplitude of a sine (see [`SPECTRUM_BANDS`]).
    fn spectrum(&mut self) -> Option<&[f32; SPECTRUM_BANDS]> {
        None
    }
    /// Add what it plays into the finished output of the whole chain, after
    /// every effect (a soundboard whose sounds are not to be processed).
    fn mix_after(&mut self, _stereo: &mut [f32]) {}
    /// Something for it to do from a key or a click (a soundboard).
    fn event(&mut self, _pad: u64, _action: PadAction) {}
    /// It makes sound of its own (a soundboard): the stream it runs on has to
    /// keep moving even when nothing comes in.
    fn is_generator(&self) -> bool {
        false
    }
    /// What it is playing, for its window, when that changed; `slot` is the
    /// slot it sits in.
    fn playing(&mut self, _slot: u64) -> Option<&[PadPlaying]> {
        None
    }
}

fn build(effect: &Effect, sample_rate: u32) -> Box<dyn Processor> {
    match effect {
        Effect::Eq(_) => Box::new(eq::EqUnit::new(sample_rate)),
        Effect::Gate(_) => Box::new(dynamics::GateUnit::new(sample_rate)),
        Effect::Compressor(_) => Box::new(dynamics::CompressorUnit::new(sample_rate)),
        Effect::Multiband(_) => Box::new(multiband::MultibandUnit::new(sample_rate)),
        Effect::Leveller(_) => Box::new(level::LevellerUnit::new(sample_rate)),
        Effect::Echo(_) => Box::new(level::EchoUnit::new(sample_rate)),
        Effect::Amp(_) => Box::new(amp::AmpUnit::new(sample_rate)),
        Effect::Modulation(_) => Box::new(modulation::ModulationUnit::new(sample_rate)),
        Effect::Reverb(_) => Box::new(reverb::ReverbUnit::new(sample_rate)),
        Effect::Delay(_) => Box::new(delay::DelayUnit::new(sample_rate)),
        Effect::Limiter(_) => Box::new(dynamics::LimiterUnit::new(sample_rate)),
        Effect::Meter(_) => Box::new(loudness::MeterUnit::new(sample_rate)),
        Effect::Denoise(_) => Box::new(denoise::DenoiseUnit::new(sample_rate)),
        Effect::Declick(_) => Box::new(declick::DeclickUnit::new(sample_rate)),
        Effect::Pitch(_) => Box::new(pitch::PitchUnit::new(sample_rate)),
        Effect::Voice(_) => Box::new(voice::VoiceUnit::new(sample_rate)),
        Effect::VoiceSynth(_) => Box::new(voice_synth::VoiceSynthUnit::new(sample_rate)),
        Effect::Strip(_) => Box::new(strip::StripUnit::new(sample_rate)),
        Effect::Tape(_) => Box::new(tape::TapeUnit::new(sample_rate)),
        Effect::Stereo(_) => Box::new(stereo::StereoUnit::new(sample_rate)),
        Effect::Spectral(_) => Box::new(spectral::SpectralUnit::new(sample_rate)),
        Effect::Convolve(_) => Box::new(convolve::ConvolveUnit::new(sample_rate)),
        Effect::Script(_) => Box::new(script::ScriptUnit::new(sample_rate)),
        Effect::Plugin(_) => Box::new(crate::plugin::PluginUnit::new(sample_rate)),
        Effect::Soundboard(_) => Box::new(soundboard::SoundboardUnit::new(sample_rate)),
    }
}

/// Levels an effect measures for its own window: peaks going in and coming
/// out, and the reduction in each band of a multiband compressor. Each is
/// the largest since the window last looked (the two pitches are the
/// latest, not the largest); 0 where the effect does not measure it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Readings {
    /// Peak level going in, as a linear amplitude (1 = full scale).
    pub input: f32,
    /// Peak level coming out, as a linear amplitude.
    pub output: f32,
    /// Gain reduction of each band, dB (zero or positive).
    pub bands: [f32; MAX_SPLIT_BANDS],
    /// The level a gate decides by, after its detector's filters and
    /// averaging, as a linear amplitude.
    pub detector: f32,
    /// The pitch a voice synth hears and the one it plays, Hz (0: none).
    pub heard_hz: f32,
    pub played_hz: f32,
    /// What a loudness meter reads, as it is now; `None` when nothing new
    /// came since the last look.
    pub loudness: Option<Loudness>,
}

/// What a loudness meter reads (see [`MeterSpec`]): each loudness as
/// streaming platforms and broadcasters measure it, `f32::NEG_INFINITY`
/// while there is nothing to read yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// Over the last 0.4 s, LUFS.
    pub momentary: f32,
    /// Over the last 3 s, LUFS.
    pub short_term: f32,
    /// Since the meter was started over, pauses left out, LUFS.
    pub integrated: f32,
    /// How far loud and quiet passages lie apart, LU.
    pub range: f32,
    /// The highest the wave went since the meter was started over, between
    /// samples too, dBTP.
    pub true_peak: f32,
    /// How long it has measured since it was started over, seconds.
    pub seconds: f32,
}

impl Default for Loudness {
    fn default() -> Self {
        let nothing = f32::NEG_INFINITY;
        Self { momentary: nothing, short_term: nothing, integrated: nothing, range: nothing, true_peak: nothing, seconds: 0.0 }
    }
}

impl Loudness {
    fn values(&self) -> [f32; 6] {
        [self.momentary, self.short_term, self.integrated, self.range, self.true_peak, self.seconds]
    }

    fn from_values([momentary, short_term, integrated, range, true_peak, seconds]: [f32; 6]) -> Self {
        Self { momentary, short_term, integrated, range, true_peak, seconds }
    }
}

/// The [`Readings`] of one slot, written by the audio thread and taken by
/// the interface; plain atomics, so neither side waits or allocates.
#[derive(Default)]
struct ReadingMeters {
    input: Meter,
    output: Meter,
    bands: [Meter; MAX_SPLIT_BANDS],
    detector: Meter,
    /// The pitches as they are now, not their highest since the last look
    /// (a meter keeps the highest: right for a level, wrong for a note).
    heard_hz: AtomicU32,
    played_hz: AtomicU32,
    /// A loudness meter's reading as it is now, and whether one came since
    /// the last look. A look in the middle of a write mixes two readings a
    /// block apart: no difference anybody could see.
    loudness: [AtomicU32; 6],
    loudness_fresh: AtomicBool,
}

impl ReadingMeters {
    fn report(&self, readings: &Readings) {
        self.input.report(readings.input);
        self.output.report(readings.output);
        for (meter, value) in self.bands.iter().zip(readings.bands) {
            meter.report(value);
        }
        self.detector.report(readings.detector);
        self.heard_hz.store(readings.heard_hz.to_bits(), Ordering::Relaxed);
        self.played_hz.store(readings.played_hz.to_bits(), Ordering::Relaxed);
        if let Some(loudness) = &readings.loudness {
            for (atom, value) in self.loudness.iter().zip(loudness.values()) {
                atom.store(value.to_bits(), Ordering::Relaxed);
            }
            self.loudness_fresh.store(true, Ordering::Release);
        }
    }

    fn take(&self) -> Readings {
        Readings {
            input: self.input.take(),
            output: self.output.take(),
            bands: std::array::from_fn(|band| self.bands[band].take()),
            detector: self.detector.take(),
            heard_hz: f32::from_bits(self.heard_hz.swap(0, Ordering::Relaxed)),
            played_hz: f32::from_bits(self.played_hz.swap(0, Ordering::Relaxed)),
            loudness: self
                .loudness_fresh
                .swap(false, Ordering::Acquire)
                .then(|| Loudness::from_values(std::array::from_fn(|at| f32::from_bits(self.loudness[at].load(Ordering::Relaxed))))),
        }
    }
}

/// A sample this far past full scale is not sound but an effect gone wrong.
const BROKEN: f32 = 64.0;

/// How long a request for a live spectrum lasts: the window renews it
/// while it is drawn, so a closed window stops the work within this time.
const WATCH_MS: u64 = 500;

/// Milliseconds on a clock shared by the interface and the audio threads.
fn clock_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64
}

/// The current chain setting, shared between the application and the
/// realtime threads that run it.
pub struct ChainShared {
    version: AtomicU64,
    spec: Mutex<ChainSpec>,
    /// Whether any effect is switched on, readable without the lock.
    active: AtomicBool,
    /// Gain reduction per slot position, for the interface.
    reduction: [Meter; MAX_EFFECTS],
    /// How long each slot took to run, and how long the sound it ran over
    /// lasts, in nanoseconds, since last read: its load on the processor.
    busy_ns: [AtomicU64; MAX_EFFECTS],
    sound_ns: [AtomicU64; MAX_EFFECTS],
    /// The delay the chain adds as it runs, plugins included, in
    /// microseconds; `u64::MAX` until it has run.
    running_latency_us: AtomicU64,
    /// How many times an effect of the chain broke and was started afresh.
    repaired: AtomicU64,
    /// What each slot measured for its window, by slot position.
    readings: [ReadingMeters; MAX_EFFECTS],
    /// What effects have measured on request (slot id, values), waiting for
    /// the application to put it into their settings.
    findings: Mutex<Vec<Finding>>,
    /// The live spectrum of the watched slot, by slot position.
    spectra: [[Meter; SPECTRUM_BANDS]; MAX_EFFECTS],
    /// The slots whose windows are open, each plus one (0 = none), and until
    /// when on [`clock_ms`] each holds. A place for every slot: with one
    /// place for the chain, two windows open side by side took it from each
    /// other at every frame and only one of them moved.
    watched: [AtomicU64; MAX_EFFECTS],
    watched_until: [AtomicU64; MAX_EFFECTS],
    /// Keys and clicks for soundboards, newest last, numbered; see `pad`.
    pad_events: Mutex<VecDeque<PadEvent>>,
    pad_serial: AtomicU64,
    /// What the soundboards of the chain are playing, and when that was told.
    pad_playing: Mutex<(Vec<PadPlaying>, u64)>,
    /// The chain plays its input at its output's loudness instead of its
    /// output (see [`ChainShared::set_comparing`]).
    comparing: AtomicBool,
    /// Until when on [`clock_ms`] the chain's window is open, so that what
    /// a comparison needs is measured (0: never opened).
    compare_watched_until: AtomicU64,
}

/// A key or click for a soundboard, waiting to be picked up by every stream
/// the chain runs on.
#[derive(Clone, Copy, Debug)]
struct PadEvent {
    serial: u64,
    /// When it happened, on [`clock_ms`]: one that waited too long (the line
    /// was not running) is let go rather than played late.
    at: u64,
    slot: u64,
    pad: u64,
    action: PadAction,
}

/// How long a chain's window holds a comparison after it was last drawn, in
/// milliseconds. Longer than a spectrum's lease: a window that is open but
/// misses a few frames (the program busy for a moment) must not drop the
/// comparison under the user's ears; a second of it after the window really
/// went is the lesser harm.
const COMPARE_LEASE_MS: u64 = 1000;

/// How many pad events are kept for streams to pick up.
const PAD_EVENTS: usize = 64;
/// A key or a click older than this starts nothing any more, in
/// milliseconds: a sound long after it would startle.
const PAD_EVENT_LIFE_MS: u64 = 400;
/// Anything else asked of a sound waits this long for its line to run: one
/// told to go on where the user hears it, as the line wakes, and what was
/// asked of it since.
const PAD_FOLLOW_LIFE_MS: u64 = 3000;
/// What a pad told about its playing is stale after this long.
const PAD_PLAYING_LIFE_MS: u64 = 300;

/// Something an effect measured: the slot it sits in, and the values.
pub type Finding = (u64, Vec<f32>);

impl ChainShared {
    pub fn new() -> Self {
        Self {
            version: AtomicU64::new(1),
            spec: Mutex::new(ChainSpec::default()),
            active: AtomicBool::new(false),
            reduction: std::array::from_fn(|_| Meter::default()),
            busy_ns: std::array::from_fn(|_| AtomicU64::new(0)),
            sound_ns: std::array::from_fn(|_| AtomicU64::new(0)),
            running_latency_us: AtomicU64::new(u64::MAX),
            repaired: AtomicU64::new(0),
            readings: std::array::from_fn(|_| ReadingMeters::default()),
            findings: Mutex::new(Vec::with_capacity(MAX_EFFECTS)),
            spectra: std::array::from_fn(|_| std::array::from_fn(|_| Meter::default())),
            watched: std::array::from_fn(|_| AtomicU64::new(0)),
            watched_until: std::array::from_fn(|_| AtomicU64::new(0)),
            pad_events: Mutex::new(VecDeque::with_capacity(PAD_EVENTS)),
            pad_serial: AtomicU64::new(0),
            pad_playing: Mutex::new((Vec::with_capacity(4 * PAD_EVENTS), 0)),
            comparing: AtomicBool::new(false),
            compare_watched_until: AtomicU64::new(0),
        }
    }

    /// The chain's window is open: a comparison may be asked for any moment,
    /// so what it needs is measured, and one that is on stays on. Lasts a
    /// second; call it while drawing, as [`ChainShared::watch_spectrum`].
    /// A window opened afresh, after the last lease ran out, finds the
    /// comparison off: it ended when the window stopped being drawn.
    pub fn watch_compare(&self) {
        let now = clock_ms();
        if self.compare_watched_until.swap(now + COMPARE_LEASE_MS, Ordering::Relaxed) <= now {
            self.comparing.store(false, Ordering::Relaxed);
        }
    }

    /// Whether the chain's window has been drawn lately. The clock is read
    /// only once a window has been.
    fn compare_watched(&self) -> bool {
        let until = self.compare_watched_until.load(Ordering::Relaxed);
        until != 0 && clock_ms() < until
    }

    /// Whether what a comparison needs is to be measured: the chain's window
    /// is open (a comparison is only ever on while it is).
    fn compare_wanted(&self) -> bool {
        self.compare_watched()
    }

    /// Start what the effect in slot `slot` measures over (a loudness
    /// meter's Reset). Every stream the chain runs on picks it up at its
    /// next block, as it does a soundboard's key.
    pub fn start_over(&self, slot: u64) {
        self.pad(slot, 0, PadAction::StartOver);
    }

    /// Hear the chain without its effects at the loudness it has with them:
    /// while on, the chain plays its input instead of its output, held back
    /// by the chain's delay and turned up or down to the output's loudness,
    /// crossfading on the way. A listening aid of the chain's window, not a
    /// setting: it lives only here, is never saved, and holds only while
    /// the window keeps renewing its lease ([`ChainShared::watch_compare`]).
    /// Once the window is closed, or not drawn for a second, the chain fades
    /// back to its own output by itself: a line never goes on without its
    /// effects with nothing on screen to say so.
    pub fn set_comparing(&self, on: bool) {
        if on {
            // Switched on from the window, which is open right now.
            self.compare_watched_until.store(clock_ms() + COMPARE_LEASE_MS, Ordering::Relaxed);
        }
        self.comparing.store(on, Ordering::Relaxed);
    }

    /// Whether the chain is being compared (see [`ChainShared::set_comparing`]).
    pub fn is_comparing(&self) -> bool {
        self.comparing.load(Ordering::Relaxed) && self.compare_watched()
    }

    /// Ask the soundboard in slot `slot` to do `action` with its sound `pad`
    /// (a key went down or up, a tile was clicked). Every stream the chain
    /// runs on picks it up at its next block.
    pub fn pad(&self, slot: u64, pad: u64, action: PadAction) {
        let mut events = self.pad_events.lock();
        let serial = self.pad_serial.load(Ordering::Acquire) + 1;
        if events.len() >= PAD_EVENTS {
            events.pop_front();
        }
        events.push_back(PadEvent { serial, at: clock_ms(), slot, pad, action });
        self.pad_serial.store(serial, Ordering::Release);
    }

    /// What the soundboard in slot `slot` is playing: sound, how far through
    /// (0 to 1), and whether paused. Empty while the line is not running.
    pub fn pad_playing(&self, slot: u64) -> Vec<(u64, f32, bool)> {
        let playing = self.pad_playing.lock();
        if clock_ms().saturating_sub(playing.1) > PAD_PLAYING_LIFE_MS {
            return Vec::new();
        }
        playing.0.iter().filter(|p| p.slot == slot).map(|p| (p.pad, p.progress, p.paused)).collect()
    }

    /// The window of the effect in slot `slot` (its id) is open and draws a
    /// live spectrum. Lasts half a second; call it while drawing.
    pub fn watch_spectrum(&self, slot: u64) {
        let wanted = slot.wrapping_add(1);
        // The place it has already, or else the one let go of longest ago
        // (one never taken first of all).
        let place = (0..MAX_EFFECTS)
            .find(|place| self.watched[*place].load(Ordering::Relaxed) == wanted)
            .or_else(|| (0..MAX_EFFECTS).min_by_key(|place| self.watched_until[*place].load(Ordering::Relaxed)))
            .unwrap_or(0);
        self.watched[place].store(wanted, Ordering::Relaxed);
        self.watched_until[place].store(clock_ms() + WATCH_MS, Ordering::Relaxed);
    }

    /// The slots whose windows want a spectrum right now.
    fn watched_slots(&self) -> [Option<u64>; MAX_EFFECTS] {
        // The clock is read only if some window has asked at all.
        let mut now = None;
        std::array::from_fn(|place| {
            let slot = self.watched[place].load(Ordering::Relaxed);
            (slot != 0 && *now.get_or_insert_with(clock_ms) < self.watched_until[place].load(Ordering::Relaxed)).then(|| slot - 1)
        })
    }

    /// Take the live spectrum of the effect at slot position `index` into
    /// `out`: each band's level as the amplitude of a sine. Returns false
    /// (and leaves `out` alone) when nothing new has come since last time.
    pub fn take_spectrum(&self, index: usize, out: &mut [f32; SPECTRUM_BANDS]) -> bool {
        let Some(meters) = self.spectra.get(index) else { return false };
        let taken: [f32; SPECTRUM_BANDS] = std::array::from_fn(|band| meters[band].take());
        let fresh = taken.iter().any(|value| *value > 0.0);
        if fresh {
            *out = taken;
        }
        fresh
    }

    /// Collect what the effects of this chain have measured since last time.
    pub fn take_findings(&self) -> Vec<Finding> {
        let mut findings = self.findings.lock();
        if findings.is_empty() {
            return Vec::new();
        }
        std::mem::replace(&mut *findings, Vec::with_capacity(MAX_EFFECTS))
    }

    /// Replace the setting. Cheap to call repeatedly with the same value.
    pub fn set(&self, spec: &ChainSpec) {
        // What an effect needs once, worked out here, off the audio thread.
        if spec.slots.iter().any(|slot| matches!(slot.effect, Effect::Amp(_))) {
            amp::warm();
        }
        for slot in &spec.slots {
            if let Effect::Voice(voice) = &slot.effect {
                voice_net::warm_filters();
                if voice.way == VoiceWay::Network {
                    voice_net::warm();
                }
            }
        }
        let mut current = self.spec.lock();
        if *current != *spec {
            current.clone_from(spec);
            self.active.store(spec.is_active(), Ordering::Release);
            self.version.fetch_add(1, Ordering::Release);
        }
    }

    /// Whether any effect of the chain is switched on right now.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Read and reset the gain-reduction meters: dB per slot, 0 = none.
    pub fn take_reduction(&self, out: &mut Vec<f32>) {
        out.clear();
        out.extend(self.reduction.iter().map(Meter::take));
    }

    /// How many times an effect of this chain broke (put out something
    /// that is not sound) and was started again.
    pub fn repairs(&self) -> u64 {
        self.repaired.load(Ordering::Relaxed)
    }

    /// The delay the chain adds as it runs, in milliseconds, with what
    /// loaded plugins say of theirs; `None` while it has not run.
    pub fn running_latency_ms(&self) -> Option<f32> {
        let us = self.running_latency_us.load(Ordering::Relaxed);
        (us != u64::MAX).then(|| us as f32 / 1000.0)
    }

    /// Read and reset how hard each slot works: the time it took over the
    /// time the sound it ran over lasts (0.01 = 1% of one processor core),
    /// summed over every stream the chain runs in; `None` for a slot that
    /// ran over no sound since the last read.
    pub fn take_load(&self, out: &mut Vec<Option<f32>>) {
        out.clear();
        out.extend(self.busy_ns.iter().zip(&self.sound_ns).map(|(busy, sound)| {
            let (busy, sound) = (busy.swap(0, Ordering::Relaxed), sound.swap(0, Ordering::Relaxed));
            (sound > 0).then(|| busy as f32 / sound as f32)
        }));
    }

    /// Read and reset what the effect at slot position `index` measured
    /// for its window.
    pub fn take_readings(&self, index: usize) -> Readings {
        self.readings.get(index).map(ReadingMeters::take).unwrap_or_default()
    }
}

impl Default for ChainShared {
    fn default() -> Self {
        Self::new()
    }
}

/// How long an effect takes to come in when switched on and to go when
/// switched off: switched at once, the sound would jump from what it was to
/// what the effect makes of it (a filter's colour, a delay), a click.
const SWITCH_SECONDS: f32 = crate::dsp::RAMP_SECONDS;

struct Unit {
    id: u64,
    kind: Discriminant<Effect>,
    /// What it is, in a word, for recordings made for inspection.
    name: &'static str,
    enabled: bool,
    /// Frames left of its way in (switched on) or out (switched off). An
    /// effect on its way out still runs until it is gone.
    fading: u32,
    /// Whether its window is open and asks for a live spectrum.
    watched: bool,
    processor: Box<dyn Processor>,
}

impl Unit {
    /// Built and set, and switched off until the chain takes it in.
    fn new(slot: &Slot, sample_rate: u32) -> Self {
        let mut processor = build(&slot.effect, sample_rate);
        processor.apply(&slot.effect);
        Self {
            id: slot.id,
            kind: discriminant(&slot.effect),
            name: effect_name(&slot.effect),
            enabled: false,
            fading: 0,
            watched: false,
            processor,
        }
    }

    fn is_for(&self, slot: &Slot) -> bool {
        self.id == slot.id && self.kind == discriminant(&slot.effect)
    }
}

/// Work done for running chains on a thread of its own: making an effect (its
/// memory, its tables, a whole voice) takes longer than the sound can wait,
/// and so may letting go of one.
enum Job {
    Build(Box<Slot>, u32, Sender<Unit>),
    Drop(Vec<Unit>),
}

static WORKSHOP: LazyLock<Sender<Job>> = LazyLock::new(|| {
    let (jobs, inbox) = unbounded::<Job>();
    // Should it not start, whoever sends work finds nobody there and does it
    // itself.
    let _ = std::thread::Builder::new().name("linemix-effects".into()).spawn(move || {
        for job in inbox {
            match job {
                Job::Build(slot, sample_rate, ready) => {
                    let _ = ready.send(Unit::new(&slot, sample_rate));
                }
                Job::Drop(units) => drop(units),
            }
        }
    });
    jobs
});

/// What a running chain has on order (see [`ChainState::build_aside`]).
struct Aside {
    ready: Sender<Unit>,
    arrived: Receiver<Unit>,
    ordered: Vec<(u64, Discriminant<Effect>)>,
    built: Vec<Unit>,
}

/// The processors of one chain on one stream.
pub struct ChainState {
    /// New effects come from another thread, once sound runs.
    aside: Option<Aside>,
    sample_rate: u32,
    seen: u64,
    units: Vec<Unit>,
    /// Frames an effect takes to come in or go.
    switch_frames: u32,
    /// The sound as it came to an effect that is on its way in or out.
    before: Vec<f32>,
    /// Whether sound has run through yet: a line that starts has its
    /// effects there from the first sample, nothing fades in.
    ran: bool,
    /// Under what name the sound is recorded before and after each effect,
    /// when it is being recorded for inspection (see [`crate::tap`]).
    tap: Option<String>,
    /// The last pad event picked up.
    pad_seen: u64,
    /// The input held back and the loudness of both, for listening to the
    /// chain without its effects (see [`ChainShared::set_comparing`]).
    compare: compare::Compare,
    /// Whether the effects ran in the last block.
    held: bool,
}

/// What an effect is, in a word.
fn effect_name(effect: &Effect) -> &'static str {
    match effect {
        Effect::Eq(_) => "eq",
        Effect::Gate(_) => "gate",
        Effect::Compressor(_) => "compressor",
        Effect::Multiband(_) => "multiband",
        Effect::Leveller(_) => "leveller",
        Effect::Echo(_) => "echo",
        Effect::Delay(_) => "delay",
        Effect::Limiter(_) => "limiter",
        Effect::Denoise(_) => "denoise",
        Effect::Voice(_) => "voice",
        Effect::Tape(_) => "tape",
        Effect::Meter(_) => "meter",
        Effect::Plugin(_) => "plugin",
        _ => "effect",
    }
}

/// Mix an effect's sound (`stereo`) with what came to it (`before`) on its
/// way in (`coming`) or out, `left` frames from the end of the way, in place;
/// gives the frames left after this block. The curve is a half cosine: the
/// two are the same sound, more or less, so their sum keeps the level.
fn blend(stereo: &mut [f32], before: &[f32], mut left: u32, frames: u32, coming: bool) -> u32 {
    for (frame, dry) in stereo.chunks_exact_mut(crate::dsp::CHANNELS).zip(before.chunks_exact(crate::dsp::CHANNELS)) {
        if left == 0 {
            if !coming {
                // Gone: from here on the sound passes as it came.
                frame.copy_from_slice(dry);
            }
            continue;
        }
        let done = 1.0 - left as f32 / frames as f32;
        let wet = 0.5 - 0.5 * (std::f32::consts::PI * if coming { done } else { 1.0 - done }).cos();
        frame[0] = dry[0] + (frame[0] - dry[0]) * wet;
        frame[1] = dry[1] + (frame[1] - dry[1]) * wet;
        left -= 1;
    }
    left
}

impl ChainState {
    pub fn new(sample_rate: u32) -> Self {
        let switch_frames = ((sample_rate as f32 * SWITCH_SECONDS) as u32).max(1);
        // Room for any block a device asks for (a second), so the audio
        // thread never has to ask for memory.
        let before = Vec::with_capacity(sample_rate as usize * crate::dsp::CHANNELS);
        Self {
            aside: None,
            sample_rate,
            seen: 0,
            units: Vec::new(),
            switch_frames,
            before,
            ran: false,
            tap: None,
            pad_seen: 0,
            compare: compare::Compare::new(sample_rate),
            held: false,
        }
    }

    /// From here on, have effects that are added built on another thread. The
    /// chain goes on as it was until all of them are there, a few
    /// milliseconds later, and then changes at once: never is the sound let
    /// through past an effect that is still being made.
    pub fn build_aside(&mut self) {
        if self.aside.is_none() {
            // Started now, not at the first change.
            LazyLock::force(&WORKSHOP);
            let (ready, arrived) = unbounded();
            self.aside = Some(Aside { ready, arrived, ordered: Vec::with_capacity(MAX_EFFECTS), built: Vec::with_capacity(MAX_EFFECTS) });
        }
    }

    /// Effects that were ordered and are no longer wanted go back to be
    /// dropped (a plugin would stay loaded).
    fn let_go(&mut self) {
        let Some(aside) = &mut self.aside else { return };
        if !aside.ordered.is_empty() {
            while let Ok(unit) = aside.arrived.try_recv() {
                aside.ordered.retain(|(id, kind)| (*id, *kind) != (unit.id, unit.kind));
                aside.built.push(unit);
            }
        }
        if !aside.built.is_empty() {
            let _ = WORKSHOP.send(Job::Drop(std::mem::replace(&mut aside.built, Vec::with_capacity(MAX_EFFECTS))));
        }
    }

    /// Whether every effect of `slots` is there to be used; what is not has
    /// been ordered.
    fn is_ready(&mut self, slots: &[Slot]) -> bool {
        let Some(aside) = &mut self.aside else { return true };
        while let Ok(unit) = aside.arrived.try_recv() {
            aside.ordered.retain(|(id, kind)| (*id, *kind) != (unit.id, unit.kind));
            aside.built.push(unit);
        }
        let mut ready = true;
        for slot in slots {
            if self.units.iter().chain(&aside.built).any(|unit| unit.is_for(slot)) {
                continue;
            }
            let order = (slot.id, discriminant(&slot.effect));
            if !aside.ordered.contains(&order) {
                if WORKSHOP.send(Job::Build(Box::new(slot.clone()), self.sample_rate, aside.ready.clone())).is_err() {
                    // Nobody there: built here, below.
                    continue;
                }
                aside.ordered.push(order);
            }
            ready = false;
        }
        ready
    }

    /// Pick up a changed setting, if any: for a stream that has no audio to
    /// process and wants to know whether it has to keep moving all the same.
    /// Says whether it runs by the setting as it is now: not while an effect
    /// is still being built, or while the setting is just being written.
    pub(crate) fn update(&mut self, shared: &ChainShared) -> bool {
        self.refresh(shared);
        self.seen == shared.version.load(Ordering::Acquire)
    }

    /// Whether an effect that makes sound of its own (a soundboard) is
    /// switched on: the stream has to keep moving when nothing comes in.
    pub fn has_generator(&self) -> bool {
        self.units.iter().any(|unit| unit.enabled && unit.processor.is_generator())
    }

    /// Record this chain's sound before and after each effect under `name`
    /// while the sound is recorded for inspection.
    pub fn tap_as(&mut self, name: String) {
        self.tap = Some(name);
    }

    /// Whether any effect runs: switched on, or still on its way out. A
    /// line that leaves its chain out when nothing is switched on asks this
    /// too, so that the last effect switched off fades out like any other.
    pub fn is_running(&self) -> bool {
        self.units.iter().any(|unit| unit.enabled || unit.fading > 0)
    }

    /// Build the processors for the current setting. Call this before the
    /// stream starts, so that the first audio block does not have to.
    pub fn prepare(&mut self, shared: &ChainShared) {
        let spec = shared.spec.lock();
        self.seen = shared.version.load(Ordering::Acquire);
        self.sync(&spec);
    }

    /// Pick up a changed setting, if the application is not in the middle of
    /// writing one (then the next block will).
    fn refresh(&mut self, shared: &ChainShared) {
        let version = shared.version.load(Ordering::Acquire);
        if version == self.seen {
            self.let_go();
            return;
        }
        let Some(spec) = shared.spec.try_lock() else { return };
        if !self.is_ready(&spec.slots[..spec.slots.len().min(MAX_EFFECTS)]) {
            // As it was, until they are; asked again at the next block.
            return;
        }
        self.seen = version;
        self.sync(&spec);
    }

    fn sync(&mut self, spec: &ChainSpec) {
        let count = spec.slots.len().min(MAX_EFFECTS);
        let slots = &spec.slots[..count];
        let unchanged = self.units.len() == count
            && self.units.iter().zip(slots).all(|(unit, slot)| unit.is_for(slot));
        if !unchanged {
            let mut old = std::mem::take(&mut self.units);
            if let Some(aside) = &mut self.aside {
                old.append(&mut aside.built);
            }
            let mut units = Vec::with_capacity(count);
            for slot in slots {
                let unit = match old.iter().position(|unit| unit.is_for(slot)) {
                    Some(index) => old.swap_remove(index),
                    None => Unit::new(slot, self.sample_rate),
                };
                units.push(unit);
            }
            self.units = units;
            // What is no longer needed is let go of elsewhere too.
            if self.aside.is_some() && !old.is_empty() {
                let _ = WORKSHOP.send(Job::Drop(old));
            }
        }
        for (unit, slot) in self.units.iter_mut().zip(slots) {
            unit.processor.apply(&slot.effect);
            if slot.enabled != unit.enabled {
                // Switched on, it starts from nothing (unless it is still on
                // its way out: then it turns back from where it is).
                if slot.enabled && unit.fading == 0 {
                    unit.processor.clear();
                }
                // Partway through a fade, it turns back from where it got;
                // switched back before a single block, it never moved.
                unit.fading = if self.ran { self.switch_frames - unit.fading.min(self.switch_frames) } else { 0 };
            }
            unit.enabled = slot.enabled;
        }
        // Room to hold the input back by the chain's delay, made now: a
        // block never asks for memory.
        if count > 0 {
            self.compare.reserve(self.latency());
        }
    }

    /// Run the chain over interleaved stereo samples, in place.
    pub fn process(&mut self, shared: &ChainShared, stereo: &mut [f32]) {
        self.refresh(shared);
        self.ran = true;
        // Keys and clicks for soundboards. If the application is writing one
        // just now, the next block takes it.
        let serial = shared.pad_serial.load(Ordering::Acquire);
        if serial != self.pad_seen
            && let Some(events) = shared.pad_events.try_lock()
        {
            let now = clock_ms();
            for event in events.iter().filter(|event| event.serial > self.pad_seen) {
                let life = if matches!(event.action, PadAction::Press | PadAction::Start) { PAD_EVENT_LIFE_MS } else { PAD_FOLLOW_LIFE_MS };
                if now.saturating_sub(event.at) > life {
                    continue;
                }
                if let Some(unit) = self.units.iter_mut().find(|unit| unit.id == event.slot && unit.enabled) {
                    unit.processor.event(event.pad, event.action);
                }
            }
            self.pad_seen = serial;
        }
        // One sample that is not a number would stay for good in an echo ring
        // or a filter's memory. A chain with nothing to do leaves the audio
        // alone, bit for bit.
        let running = self.is_running();
        if running {
            for sample in stereo.iter_mut() {
                if !sample.is_finite() {
                    *sample = 0.0;
                }
            }
        }
        let watched = shared.watched_slots();
        // How long the block lasts, for the load of each effect.
        let block_ns = (stereo.len() / crate::dsp::CHANNELS) as u64 * 1_000_000_000 / u64::from(self.sample_rate.max(1));
        // The delay as it really is, for the window: a plugin's own is
        // known only once it is loaded.
        let latency = self.latency();
        let latency_us = latency as u64 * 1_000_000 / u64::from(self.sample_rate.max(1));
        shared.running_latency_us.store(latency_us, Ordering::Relaxed);
        // The input, held back to play in place of the output, and measured
        // against it, while somebody can use it: the chain's window is open
        // (a comparison switched on a moment later is already at the right
        // loudness), it is being compared, or a comparison is fading out.
        // Otherwise none of it runs.
        let measured = running && (self.compare.sounding() || shared.compare_wanted());
        if measured {
            if !self.held {
                self.compare.arm();
            }
            self.compare.hold(stereo, latency);
        }
        self.held = measured;
        let tap = self.tap.as_deref().filter(|_| crate::tap::on());
        if let Some(name) = tap {
            crate::tap::record(&format!("1-{name}-in"), stereo, self.sample_rate);
        }
        let sample_rate = self.sample_rate;
        let switch_frames = self.switch_frames;
        let before = &mut self.before;
        for (index, (((unit, meter), readings), spectrum)) in
            self.units.iter_mut().zip(&shared.reduction).zip(&shared.readings).zip(&shared.spectra).enumerate()
        {
            if unit.enabled || unit.fading > 0 {
                let fading = unit.fading > 0;
                // What came in, kept for a fade and for an effect that breaks.
                before.clear();
                before.extend_from_slice(stereo);
                let started = Instant::now();
                let watch = watched.contains(&Some(unit.id));
                if watch != unit.watched {
                    unit.watched = watch;
                    unit.processor.watch(watch);
                }
                unit.processor.run(stereo);
                // An effect that came out with something that is not sound
                // (not a number, or far past full scale: its memory was
                // thrown by a jump in what came in) starts again from
                // nothing at once, rather than staying broken until it is
                // switched off and on.
                // The block passes as it came, rather than as a hole of
                // silence, and the effect fades back in as when switched on.
                let broken = stereo.iter().any(|sample| !sample.is_finite() || sample.abs() > BROKEN);
                if broken {
                    unit.processor.clear();
                    stereo.copy_from_slice(&before[..stereo.len()]);
                    shared.repaired.fetch_add(1, Ordering::Relaxed);
                    if unit.enabled {
                        unit.fading = switch_frames;
                    }
                } else if fading {
                    unit.fading = blend(stereo, before, unit.fading, switch_frames, unit.enabled);
                }
                if let Some(name) = tap {
                    crate::tap::record(&format!("2-{name}-after-{:02}-{}", index + 1, unit.name), stereo, sample_rate);
                }
                shared.busy_ns[index].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
                shared.sound_ns[index].fetch_add(block_ns, Ordering::Relaxed);
                if watch && let Some(bands) = unit.processor.spectrum() {
                    for (meter, value) in spectrum.iter().zip(bands) {
                        meter.report(*value);
                    }
                }
                meter.report(unit.processor.reduction_db());
                if let Some(measured) = unit.processor.readings() {
                    readings.report(&measured);
                }
                // A finding is rare. If the application happens to hold the
                // list, or the list is full, it waits for the next block.
                if unit.processor.has_finding()
                    && let Some(mut findings) = shared.findings.try_lock()
                    && findings.len() < findings.capacity()
                    && let Some(values) = unit.processor.finding()
                {
                    findings.push((unit.id, values));
                }
            }
        }
        // Compared, the input takes the output's place here, where the chain
        // sits: whatever this chain's output goes on to (every cable of a
        // source, the effects after it) gets it as it would the output.
        if measured {
            self.compare.finish(stereo, shared.is_comparing());
        }
        // Sounds that join after every effect.
        for unit in self.units.iter_mut().filter(|unit| unit.enabled) {
            unit.processor.mix_after(stereo);
        }
        // What soundboards are playing, for their windows.
        for unit in &mut self.units {
            let slot = unit.id;
            // One switched off plays nothing, whatever it was playing then.
            let enabled = unit.enabled;
            if let Some(playing) = unit.processor.playing(slot).map(|playing| if enabled { playing } else { &[] })
                && let Some(mut shared_playing) = shared.pad_playing.try_lock()
            {
                shared_playing.0.retain(|p| p.slot != slot);
                shared_playing.0.extend_from_slice(playing);
                shared_playing.1 = clock_ms();
            }
        }
    }

    /// Forget what every effect still holds of the sound so far: for a chain
    /// that was not run for a while (every cable it feeds was muted) and is
    /// heard again. A delay or an echo would otherwise play what was said
    /// before the mute, which the user meant nobody to hear. Not for every
    /// block: only when the chain comes back.
    pub fn clear(&mut self) {
        for unit in &mut self.units {
            unit.processor.clear();
            // Nothing sounds that it could fade in over or out of: the bare
            // sound would be heard for that moment.
            unit.fading = 0;
        }
        self.compare.forget();
    }

    /// Delay the chain adds right now, in frames.
    /// (An effect on its way out no longer counts.)
    pub fn latency(&self) -> usize {
        self.units.iter().filter(|unit| unit.enabled).map(|unit| unit.processor.latency()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(id: u64, effect: Effect) -> Slot {
        Slot { id, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() }
    }

    #[test]
    fn a_soundboard_saved_under_its_old_name_reads_back() {
        let read: Effect = serde_json::from_str(r#"{"type":"sound_pad"}"#).unwrap();
        assert!(matches!(read, Effect::Soundboard(_)));
        assert!(serde_json::to_string(&read).unwrap().contains(r#""type":"soundboard""#));
    }

    #[test]
    fn an_effect_switched_on_and_off_comes_and_goes_without_a_jump() {
        // An equaliser that lifts everything by 12 dB, switched on and off
        // every few blocks over a steady tone: the sound may change its
        // level, but from one sample to the next it never jumps.
        let lift = Effect::Eq(EqSpec { enabled: true, preamp_db: 12.0, ..EqSpec::default() });
        let mut spec = ChainSpec::from_slots(vec![slot(1, lift)]);
        let shared = ChainShared::new();
        shared.set(&spec);
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        let tone: Vec<f32> = (0..48_000).flat_map(|n| [0.1 * (n as f32 * 0.02).sin(); 2]).collect();
        let mut out = tone.clone();
        for (n, block) in out.chunks_mut(960).enumerate() {
            if n % 3 == 0 {
                spec.slots[0].enabled = !spec.slots[0].enabled;
                shared.set(&spec);
            }
            state.process(&shared, block);
        }
        // The tone moves at most 0.002 a sample, lifted 0.008; a jump from
        // one level to the other would be 0.3.
        let jump = out.windows(4).step_by(2).map(|w| (w[2] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(jump < 0.02, "a jump of {jump}");
        // Switched off for good, it goes, and the chain lets the sound pass
        // as it came.
        spec.slots[0].enabled = false;
        shared.set(&spec);
        let mut last = tone[..9600].to_vec();
        state.process(&shared, &mut last);
        assert!(!state.is_running());
        let mut plain = tone[..960].to_vec();
        state.process(&shared, &mut plain);
        assert_eq!(plain, tone[..960]);
    }

    #[test]
    fn each_effect_says_how_hard_it_works_and_only_while_it_runs() {
        let shared = ChainShared::new();
        let echo = Effect::Echo(EchoSpec { taps: vec![Tap::default()], ..EchoSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(1, echo), Slot { id: 2, enabled: false, effect: Effect::Eq(EqSpec::default()), key_id: 0, key: None, key_mode: Default::default() }]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let mut audio = vec![0.1f32; 480 * 2];
        for _ in 0..20 {
            state.process(&shared, &mut audio);
        }
        let mut load = Vec::new();
        shared.take_load(&mut load);
        let first = load[0].expect("the echo ran");
        assert!(first > 0.0 && first < 1.0, "{first}");
        // Switched off, it did nothing; and the reading starts over.
        assert_eq!(load[1], None);
        shared.take_load(&mut load);
        assert_eq!(load[0], None);
    }

    #[test]
    fn an_effect_added_while_sound_runs_is_built_elsewhere_and_comes_whole() {
        // An equaliser that lifts by 12 dB gives way to one that lifts by
        // 18, another effect in another slot: until the new one is there the
        // old one plays, and never does the sound pass bare.
        let lift = |id, db| slot(id, Effect::Eq(EqSpec { enabled: true, preamp_db: db, ..EqSpec::default() }));
        let shared = ChainShared::new();
        shared.set(&ChainSpec::from_slots(vec![lift(1, 12.0)]));
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        state.build_aside();
        let tone = vec![0.01f32; 960];
        let run = |state: &mut ChainState| {
            let mut block = tone.clone();
            state.process(&shared, &mut block);
            block[959]
        };
        for _ in 0..20 {
            run(&mut state);
        }
        assert!((run(&mut state) - 0.0398).abs() < 0.001);
        shared.set(&ChainSpec::from_slots(vec![lift(1, 12.0), lift(2, 6.0)]));
        // The very next block never waits for it.
        assert!((run(&mut state) - 0.0398).abs() < 0.001);
        let started = Instant::now();
        while state.units.len() < 2 {
            assert!(started.elapsed().as_secs() < 20, "it never came");
            std::thread::sleep(std::time::Duration::from_millis(1));
            assert!(run(&mut state) > 0.038);
        }
        for _ in 0..20 {
            run(&mut state);
        }
        assert!((run(&mut state) - 0.0794).abs() < 0.002);
        // Taken away again before it was ever there, it is not waited for,
        // nor kept when it comes after all.
        shared.set(&ChainSpec::from_slots(vec![lift(1, 12.0), lift(3, 6.0)]));
        run(&mut state);
        shared.set(&ChainSpec::from_slots(vec![lift(1, 12.0)]));
        run(&mut state);
        assert_eq!(state.units.len(), 1);
        for _ in 0..20 {
            run(&mut state);
        }
        assert!((run(&mut state) - 0.0398).abs() < 0.001);
        let started = Instant::now();
        while !state.aside.as_ref().is_some_and(|aside| aside.ordered.is_empty() && aside.built.is_empty()) {
            assert!(started.elapsed().as_secs() < 20, "it was kept");
            std::thread::sleep(std::time::Duration::from_millis(1));
            run(&mut state);
        }
    }

    #[test]
    fn an_empty_chain_changes_nothing() {
        let shared = ChainShared::new();
        let mut state = ChainState::new(48000);
        let original: Vec<f32> = (0..512).map(|i| (i as f32 * 0.37).sin()).collect();
        let mut audio = original.clone();
        state.process(&shared, &mut audio);
        assert_eq!(audio, original);
    }

    #[test]
    fn an_effect_that_breaks_lets_the_sound_through_and_fades_back() {
        // A block an effect broke (past 64 times full scale here) was
        // silenced: a hole. It passes as it came instead.
        let shared = ChainShared::new();
        let wild = Effect::Eq(EqSpec { enabled: true, preamp_db: 30.0, bands: vec![crate::fx::eq::Band::peak(1000.0, 30.0)], ..EqSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(1, wild)]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let original: Vec<f32> = (0..960).map(|i| 0.5 * (i as f32 * std::f32::consts::TAU * 1000.0 / 48000.0).sin()).collect();
        let mut audio = original.clone();
        state.process(&shared, &mut audio);
        assert_eq!(audio, original);
        assert_eq!(shared.repaired.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_sample_that_is_not_a_number_does_not_get_into_the_effects() {
        let shared = ChainShared::new();
        let echo = Effect::Echo(EchoSpec { wet_db: 0.0, dry_db: 0.0, taps: vec![Tap { feedback: 0.5, ..Tap::default() }], ..EchoSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(1, echo)]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let mut audio = vec![0.1f32; 48000 * 2];
        audio[10] = f32::NAN;
        audio[11] = f32::INFINITY;
        audio[12] = f32::NEG_INFINITY;
        state.process(&shared, &mut audio);
        assert!(audio.iter().all(|sample| sample.is_finite()));
        // Nothing to do: the audio is not touched, not even such a sample.
        let idle = ChainShared::new();
        let mut state = ChainState::new(48000);
        let mut audio = [f32::NAN, 0.5];
        state.process(&idle, &mut audio);
        assert!(audio[0].is_nan() && audio[1] == 0.5);
    }

    #[test]
    fn effects_run_in_order_and_follow_changes() {
        let shared = ChainShared::new();
        let quieter = |db: f32| Effect::Eq(EqSpec { enabled: true, preamp_db: db, ..EqSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(1, quieter(-6.0)), slot(2, quieter(-6.0))]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let mut audio = vec![0.5f32; 64];
        state.process(&shared, &mut audio);
        assert!((audio[0] - 0.5 * 0.2512).abs() < 0.001, "{}", audio[0]);

        // Switch the second one off while running: it fades out, then is
        // gone.
        let mut spec = ChainSpec::from_slots(vec![slot(1, quieter(-6.0)), slot(2, quieter(-6.0))]);
        spec.slots[1].enabled = false;
        shared.set(&spec);
        let mut audio = vec![0.5f32; 960 * 2];
        state.process(&shared, &mut audio);
        assert!((audio[0] - 0.5 * 0.2512).abs() < 0.01, "{}", audio[0]);
        let last = audio[audio.len() - 1];
        assert!((last - 0.2506).abs() < 0.001, "{last}");
    }

    #[test]
    fn what_an_effect_measures_reaches_its_window() {
        let shared = ChainShared::new();
        let quieter = Effect::Eq(EqSpec { enabled: true, preamp_db: -6.0, ..EqSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(1, Effect::Echo(EchoSpec::default())), slot(2, Effect::Compressor(CompressorSpec::default())), slot(3, quieter)]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let quiet: Vec<f32> = (0..960).map(|i| (i as f32 * 0.03).sin() * 0.05).collect();
        state.process(&shared, &mut quiet.clone());
        // The compressor, second, saw the level going in and coming out (an
        // echo adds nothing to the dry sound within its first delay).
        let compressor = shared.take_readings(1);
        assert!((compressor.input - 0.05).abs() < 1e-3 && (compressor.output - 0.05).abs() < 1e-3, "{compressor:?}");
        // The equaliser reports what it put out, 6 dB down.
        assert!((shared.take_readings(2).output - 0.05 * 0.501).abs() < 1e-3);
        // An echo measures nothing of the kind; a slot past the end is empty.
        assert_eq!(shared.take_readings(0), Readings::default());
        assert_eq!(shared.take_readings(MAX_EFFECTS + 3), Readings::default());
        // Taken, the readings start again from nothing.
        assert_eq!(shared.take_readings(1), Readings::default());
    }

    #[test]
    fn a_spectrum_is_worked_out_only_for_the_window_that_is_open() {
        let shared = ChainShared::new();
        let eq = Effect::Eq(EqSpec { enabled: true, preamp_db: -6.0, ..EqSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(4, eq.clone()), slot(7, eq)]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let tone: Vec<f32> = (0..9600).flat_map(|n| {
            let value = (std::f32::consts::TAU * 1000.0 * n as f32 / 48000.0).sin() * 0.5;
            [value, value]
        }).collect();
        let mut bands = [0.0f32; SPECTRUM_BANDS];
        state.process(&shared, &mut tone.clone());
        assert!(!shared.take_spectrum(0, &mut bands) && !shared.take_spectrum(1, &mut bands));
        // The second one's window is open: it alone measures, what it puts
        // out (6 dB down after the first, 6 more of its own).
        shared.watch_spectrum(7);
        state.process(&shared, &mut tone.clone());
        assert!(!shared.take_spectrum(0, &mut bands));
        assert!(shared.take_spectrum(1, &mut bands));
        let loudest = bands.iter().copied().fold(0.0f32, f32::max);
        assert!((loudest - 0.5 * 0.251).abs() < 0.01, "{loudest}");
        assert!(!shared.take_spectrum(1, &mut bands), "taken, it starts again");
        // A window that stops asking is let go of after half a second.
        for until in &shared.watched_until {
            until.store(0, Ordering::Relaxed);
        }
        state.process(&shared, &mut tone.clone());
        assert!(!shared.take_spectrum(1, &mut bands));
        assert!(!state.units[1].watched);
    }

    #[test]
    fn two_windows_open_on_one_chain_each_get_their_spectrum() {
        let shared = ChainShared::new();
        let eq = Effect::Eq(EqSpec { enabled: true, preamp_db: -6.0, ..EqSpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(4, eq.clone()), slot(7, eq.clone()), slot(9, eq)]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let tone: Vec<f32> = (0..9600).flat_map(|n| {
            let value = (std::f32::consts::TAU * 1000.0 * n as f32 / 48000.0).sin() * 0.5;
            [value, value]
        }).collect();
        let mut bands = [0.0f32; SPECTRUM_BANDS];
        // Each window asks at every frame it draws, one after the other: the
        // one that asked last used to be the only one measured.
        for _ in 0..3 {
            shared.watch_spectrum(4);
            shared.watch_spectrum(9);
            state.process(&shared, &mut tone.clone());
            assert!(shared.take_spectrum(0, &mut bands), "the first window stood still");
            assert!(!shared.take_spectrum(1, &mut bands), "nobody looks at the one between");
            assert!(shared.take_spectrum(2, &mut bands), "the second window stood still");
        }
        // Asking again and again takes no more places than there are windows.
        assert_eq!(shared.watched.iter().filter(|held| held.load(Ordering::Relaxed) != 0).count(), 2);
        // Windows opened and closed over a long sitting never run out of
        // places: one let go of is taken by the next.
        for (at, id) in (100..100 + 4 * MAX_EFFECTS as u64).enumerate() {
            shared.watched_until[at % MAX_EFFECTS].store(0, Ordering::Relaxed);
            shared.watch_spectrum(id);
        }
        shared.watch_spectrum(7);
        state.process(&shared, &mut tone.clone());
        assert!(shared.take_spectrum(1, &mut bands));
    }

    /// Something like a voice for the comparison: a low tone, a middle
    /// one and noise, swelling and falling silent every two seconds.
    fn phrases(seconds: f32) -> Vec<f32> {
        let mut seed = 0x9e37_79b9u32;
        (0..(48_000.0 * seconds) as usize)
            .flat_map(|n| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let t = n as f32 / 48_000.0;
                let on = if t % 2.0 < 1.5 { 1.0 } else { 0.0 };
                let noise = seed as f32 / u32::MAX as f32 - 0.5;
                let v = on * (0.2 * (std::f32::consts::TAU * 110.0 * t).sin() + 0.1 * (std::f32::consts::TAU * 900.0 * t).sin() + 0.05 * noise);
                [v, 0.9 * v]
            })
            .collect()
    }

    /// The chain of `effects` over `input` in blocks of 10 ms, compared
    /// (`on`) or not.
    fn compared(effects: Vec<Effect>, input: &[f32], on: bool) -> Vec<f32> {
        let shared = ChainShared::new();
        shared.set(&ChainSpec::from_slots(effects.into_iter().zip(1..).map(|(effect, id)| slot(id, effect)).collect()));
        shared.set_comparing(on);
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        let mut audio = input.to_vec();
        for block in audio.chunks_mut(960) {
            // The chain's window is open the whole time.
            shared.watch_compare();
            state.process(&shared, block);
        }
        audio
    }

    #[test]
    fn a_comparison_whose_window_is_gone_fades_back_to_the_chains_own_output() {
        let input = phrases(3.0);
        let lift = Effect::Eq(EqSpec { enabled: true, preamp_db: 6.0, ..EqSpec::default() });
        let own = compared(vec![lift.clone()], &input, false);
        let shared = ChainShared::new();
        shared.set(&ChainSpec::from_slots(vec![slot(1, lift)]));
        shared.set_comparing(true);
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        let mut audio = input.clone();
        for (index, block) in audio.chunks_mut(960).enumerate() {
            if index < 100 {
                shared.watch_compare();
            } else if index == 100 {
                // The window stopped drawing a second ago: its lease is out.
                shared.compare_watched_until.store(1, Ordering::Relaxed);
            }
            state.process(&shared, block);
        }
        // Compared while the window was there: the input, not the output.
        assert_ne!(audio[..100 * 960], own[..100 * 960]);
        // The fade back takes 20 ms (two blocks); after it, the chain's own
        // output, bit for bit.
        assert_eq!(audio[103 * 960..], own[103 * 960..]);
        assert!(!shared.is_comparing());
        // The window opened again finds it off.
        shared.watch_compare();
        assert!(!shared.is_comparing());
    }

    /// K-weighted loudness of the last `seconds` of `audio`, LUFS.
    fn loudness_of_end(audio: &[f32], seconds: f32) -> f32 {
        let mut weights = [k_weight::KWeight::new(48_000.0); 2];
        let from = audio.len() - (48_000.0 * seconds) as usize * 2;
        let mut sum = 0.0f64;
        for (at, frame) in audio.chunks_exact(2).enumerate() {
            let (left, right) = (f64::from(weights[0].tick(frame[0])), f64::from(weights[1].tick(frame[1])));
            if at * 2 >= from {
                sum += left * left + right * right;
            }
        }
        k_weight::LUFS_OFFSET_DB + 10.0 * (sum / (48_000.0 * f64::from(seconds))).log10() as f32
    }

    #[test]
    fn compared_a_chain_6_db_up_plays_its_input_6_db_up() {
        let input = phrases(8.0);
        let lift = Effect::Eq(EqSpec { enabled: true, preamp_db: 6.0, ..EqSpec::default() });
        let out = compared(vec![lift], &input, true);
        // Once the estimate has settled, what plays is the input, 6 dB up.
        let from = 48_000 * 2 * 5;
        let power = |audio: &[f32]| audio[from..].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        let db = 10.0 * (power(&out) / power(&input)).log10();
        assert!((db - 6.0).abs() < 0.3, "{db:.2} dB");
        // And it is the input, not the effect: the same wave, scaled.
        let scale = 10f32.powf(db as f32 / 20.0);
        let most = out[from..].iter().zip(&input[from..]).map(|(o, i)| (o - i * scale).abs()).fold(0.0f32, f32::max);
        assert!(most < 0.01, "{most}");
    }

    #[test]
    fn compared_a_chain_that_cuts_bass_is_as_loud_with_and_without_its_effects() {
        let input = phrases(10.0);
        let cut = Effect::Eq(EqSpec { enabled: true, bands: vec![Band::new(BandKind::LowShelf, 250.0, -12.0, 0.7)], ..EqSpec::default() });
        let effects = compared(vec![cut.clone()], &input, false);
        let without = compared(vec![cut], &input, true);
        let (with, plain) = (loudness_of_end(&effects, 4.0), loudness_of_end(&without, 4.0));
        assert!((with - plain).abs() < 0.3, "with the effects {with:.2} LUFS, without {plain:.2}");
        // Turned down to match: plainly the input's own loudness was more.
        assert!(loudness_of_end(&input, 4.0) > plain + 1.0);
    }

    #[test]
    fn nothing_is_measured_for_a_comparison_until_the_window_opens_and_then_it_settles_in_half_a_second() {
        // Steady speech-like sound: a low tone and noise, swelling four
        // times a second as syllables do.
        let mut seed = 0x2545_f491u32;
        let input: Vec<f32> = (0..48_000 * 12)
            .flat_map(|n| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let t = n as f32 / 48_000.0;
                let syllable = 0.6 + 0.4 * (std::f32::consts::TAU * 4.0 * t).sin();
                let v = syllable * (0.2 * (std::f32::consts::TAU * 120.0 * t).sin() + 0.1 * (seed as f32 / u32::MAX as f32 - 0.5));
                [v, v]
            })
            .collect();
        let cut = Effect::Eq(EqSpec { enabled: true, preamp_db: 3.0, bands: vec![Band::new(BandKind::LowShelf, 250.0, -12.0, 0.7)], ..EqSpec::default() });
        let shared = ChainShared::new();
        shared.set(&ChainSpec::from_slots(vec![slot(1, cut)]));
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        let mut audio = input.clone();
        let mut blocks = audio.chunks_mut(960);
        // Two seconds with nobody watching: nothing measured, no estimate.
        for block in blocks.by_ref().take(100) {
            state.process(&shared, block);
        }
        assert!(!state.held);
        assert_eq!(state.compare.gain_db(), 0.0);
        // The window opens: half a second later the estimate is near where
        // ten seconds take it.
        let mut early = None;
        for (index, block) in blocks.enumerate() {
            shared.watch_compare();
            state.process(&shared, block);
            if index + 1 == 25 {
                early = Some(state.compare.gain_db());
            }
        }
        let (early, settled) = (early.unwrap(), state.compare.gain_db());
        assert!(settled < -1.0, "the cut makes it quieter: {settled:.2} dB");
        assert!((early - settled).abs() < 0.5, "after half a second {early:.2} dB, settled {settled:.2} dB");
    }

    #[test]
    fn compared_a_chain_that_changes_nothing_changes_nothing() {
        let input = phrases(3.0);
        assert_eq!(compared(vec![Effect::Meter(MeterSpec {})], &input, true), input);
    }

    #[test]
    fn a_cleared_chain_forgets_what_it_heard() {
        let shared = ChainShared::new();
        let delay = Effect::Delay(DelaySpec { left_ms: 10.0, ..DelaySpec::default() });
        shared.set(&ChainSpec::from_slots(vec![slot(1, delay)]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        // Something said, still on its way through the delay...
        state.process(&shared, &mut vec![0.5f32; 240 * 2]);
        // ...and then the chain is cleared: what comes out is silence.
        state.clear();
        let mut audio = vec![0.0f32; 960 * 2];
        state.process(&shared, &mut audio);
        assert!(audio.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn reordering_keeps_each_effects_state() {
        let shared = ChainShared::new();
        let gate = Effect::Gate(GateSpec::default());
        let eq = Effect::Eq(EqSpec::default());
        shared.set(&ChainSpec::from_slots(vec![slot(1, gate.clone()), slot(2, eq.clone())]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let before: Vec<*const ()> =
            state.units.iter().map(|unit| &*unit.processor as *const dyn Processor as *const ()).collect();
        shared.set(&ChainSpec::from_slots(vec![slot(2, eq), slot(1, gate)]));
        state.process(&shared, &mut [0.0; 16]);
        let after: Vec<*const ()> =
            state.units.iter().map(|unit| &*unit.processor as *const dyn Processor as *const ()).collect();
        assert_eq!(before[0], after[1]);
        assert_eq!(before[1], after[0]);
    }

    #[test]
    fn a_saved_chain_reads_back() {
        let spec = ChainSpec::from_slots(vec![
            slot(1, Effect::Denoise(DenoiseSpec::default())),
            slot(9, Effect::Declick(DeclickSpec::default())),
            slot(2, Effect::Gate(GateSpec::default())),
            slot(3, Effect::Compressor(CompressorSpec::default())),
            slot(4, Effect::Limiter(LimiterSpec::default())),
            slot(6, Effect::Multiband(MultibandSpec::default())),
            slot(7, Effect::Leveller(LevellerSpec::default())),
            slot(8, Effect::Echo(EchoSpec::default())),
            slot(5, Effect::Eq(EqSpec { enabled: true, preamp_db: -2.0, bands: vec![Band::peak(1000.0, 3.0)], ..EqSpec::default() })),
        ]);
        let text = serde_json::to_string(&spec).unwrap();
        assert_eq!(serde_json::from_str::<ChainSpec>(&text).unwrap(), spec);
        // Settings added in a later version get their defaults.
        let sparse: ChainSpec =
            serde_json::from_str(r#"{"slots":[{"id":1,"effect":{"type":"compressor","ratio":8.0}}]}"#).unwrap();
        assert!(matches!(&sparse.slots[0].effect, Effect::Compressor(c) if c.ratio == 8.0 && c.threshold_db == -18.0));
        assert!(sparse.slots[0].enabled);
    }

    #[test]
    fn an_effect_needs_nothing_but_its_name() {
        for name in ["eq", "gate", "compressor", "multiband", "leveller", "echo", "delay", "limiter", "denoise", "declick", "stereo", "spectral", "convolve", "script", "tape", "meter"] {
            let text = format!(r#"{{"slots":[{{"id":1,"effect":{{"type":"{name}"}}}}]}}"#);
            let chain: ChainSpec = serde_json::from_str(&text).unwrap();
            assert_eq!(chain.slots.len(), 1, "{name}");
        }
    }

    #[test]
    fn an_unknown_effect_keeps_its_place_when_saved() {
        let gate = slot(1, Effect::Gate(GateSpec::default()));
        let limiter = slot(3, Effect::Limiter(LimiterSpec::default()));
        let saved = serde_json::json!({"slots": [
            gate,
            {"id": 2, "effect": {"type": "something_from_the_future", "depth": 3}, "settings": [null, false]},
            limiter
        ]});
        let chain: ChainSpec = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(chain.slots, [gate, limiter]);
        assert_eq!(chain.clone(), chain);
        assert_eq!(serde_json::to_value(&chain).unwrap(), saved);
    }

    #[test]
    fn malformed_effects_are_kept_when_saved() {
        let saved = serde_json::json!({"slots": [
            {"id": 1, "effect": {"type": "gate", "threshold_db": "quiet"}},
            {"id": 2, "effect": {"type": "plugin"}}
        ]});
        let chain: ChainSpec = serde_json::from_value(saved.clone()).unwrap();
        assert!(chain.slots.is_empty());
        assert_eq!(serde_json::to_value(&chain).unwrap(), saved);
    }

    #[test]
    fn a_slot_with_a_doubled_key_is_the_slot_it_would_be_saved_as() {
        // A key twice: no slot to the reader, a plain slot once written
        // down again. It has to be a slot from the start, so that whatever
        // checks the effects of a chain sees it.
        let text = r#"{"slots":[
            {"id":1,"effect":{"type":"gate"}},
            {"id":7,"id":7,"effect":{"type":"plugin","instance":1,"path":"\\\\host\\share\\x.vst3"}},
            {"id":8,"effect":{"type":"convolve","type":"convolve","path":"\\\\host\\share\\x.wav"}},
            {"id":9,"effect":{"type":"something_from_the_future"}}
        ]}"#;
        let chain: ChainSpec = serde_json::from_str(text).unwrap();
        let ids: Vec<u64> = chain.slots.iter().map(|slot| slot.id).collect();
        assert_eq!(ids, [1, 7, 8]);
        assert!(matches!(&chain.slots[1].effect, Effect::Plugin(spec) if spec.path == r"\\host\share\x.vst3"));
        // Saved and read again, nothing reads that did not the first time.
        let saved = serde_json::to_string(&chain).unwrap();
        assert_eq!(serde_json::from_str::<ChainSpec>(&saved).unwrap(), chain);
        assert!(saved.contains("something_from_the_future"));
        // Out of somebody's file, what does not read does not come in.
        let mut taken = chain.clone();
        taken.drop_unreadable();
        assert_eq!(taken.slots, chain.slots);
        assert!(!serde_json::to_string(&taken).unwrap().contains("something_from_the_future"));
    }

    #[test]
    fn a_new_effect_does_not_take_the_id_of_a_slot_kept_for_a_later_version() {
        let saved = serde_json::json!({"slots": [
            slot(1, Effect::Gate(GateSpec::default())),
            {"id": 2, "effect": {"type": "something_from_the_future"}}
        ]});
        let chain: ChainSpec = serde_json::from_value(saved).unwrap();
        assert_eq!(chain.free_id(), 3);
        // A kept slot without a number is in nobody's way.
        let odd = serde_json::json!({"slots": [{"id": "x"}, 5, slot(4, Effect::Gate(GateSpec::default()))]});
        assert_eq!(serde_json::from_value::<ChainSpec>(odd).unwrap().free_id(), 5);
    }

    #[test]
    fn unreadable_slots_past_the_end_are_saved_in_order() {
        let mut saved = serde_json::json!({"slots": [
            slot(1, Effect::Gate(GateSpec::default())),
            slot(2, Effect::Limiter(LimiterSpec::default())),
            {"id": 3, "effect": {"type": "something_from_the_future"}},
            {"id": 4, "effect": {"type": "another_new_effect"}}
        ]});
        let mut chain: ChainSpec = serde_json::from_value(saved.clone()).unwrap();
        chain.slots.remove(0);
        saved["slots"].as_array_mut().unwrap().remove(0);
        assert_eq!(serde_json::to_value(chain).unwrap(), saved);
    }
}
