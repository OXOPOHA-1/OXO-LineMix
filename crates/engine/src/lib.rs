//! OXO LineMix audio engine.
//!
//! Routes audio between Windows endpoints and applications: any number of
//! sources (microphones, applications, "what is playing on a device") can be
//! connected to any number of sinks (speakers, headphones, virtual cables),
//! each connection with its own gain and mute.

mod conceal;
pub mod dsp;
pub mod cue;
mod engine;
pub mod inlet;
mod keys;
pub mod fx;
pub mod model;
pub mod pipe;
pub mod plugin;
pub mod midi;
pub mod rewind;
pub mod tap;
mod win;

pub use engine::{Engine, EngineEvent, Levels};
pub use fx::{ChainShared, ChainState};
pub use plugin::{PluginEvent, PluginSpec, PluginStatus};
pub use fx::{
    Band, BandKind, ChainSpec, CompressorSpec, ConvolveSpec, DeclickSpec, DenoiseSpec, EchoSpec, Effect, EqSpec, GateSpec, LevellerSpec,
    ModulationMode, ModulationPreset, ModulationSpec, ChorusKnobs, FlangerKnobs, PhaserKnobs, EnsembleKnobs, TremoloKnobs,
    AmpCabinet, AmpChannel, AmpChannelKnobs, AmpCircuit, AmpPreset, AmpSpec, LimiterSpec, ReverbPreset, ReverbSpec, FitMode, StripPreset, StripSpec, MultibandSpec, PitchSpec, ScriptSpec, SlotKeyMode, VoiceCharacter, VoiceSpec, VoiceWay, Slot, SpectralSpec, SplitBand, StereoSpec, DelaySpec, TapeSpec,
    Loudness, MeterSpec,
};
pub use fx::{NoteSource, WobbleFollow, VoiceSynthMode, VoiceSynthPreset, VoiceSynthSpec, VocoderKnobs, FollowerKnobs, VocoderCarrier, SynthWave};
pub use model::*;
pub use win::apps::{self, AppInfo};
pub use win::devices::{DeviceInfo, Flow, FormFactor, list_devices};
pub use cue::{CueSound, CueStyle, cue_sound, load_cue};
pub use win::cue::CuePlayer;
pub use win::pads::{BoardId, PadMonitor};
pub use win::flush_denormals;
pub use win::measure::{Measured, Recorded, record_both, round_trip};
