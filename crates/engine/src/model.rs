//! The routing graph as the engine sees it: sources on the left, sinks on the
//! right and links ("cables") between them.
//!
//! This is a pure description. The engine reconciles the running audio streams
//! against the most recently applied [`GraphSpec`].

use serde::{Deserialize, Serialize};

use crate::fx::ChainSpec;

/// Stable identifier of a source, sink or link. Allocated by the application.
pub type Id = u64;

/// Where a source takes its audio from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceKind {
    /// A capture endpoint: microphone, line-in, the output side of a virtual cable.
    Device { endpoint: String },
    /// Everything that is currently being played on a render endpoint.
    Loopback { endpoint: String },
    /// Audio produced by an application, including all of its child processes.
    App { exe_path: String },
    /// Nothing at all: a steady stream of silence, for a block nothing is
    /// plugged into whose effects make sound of their own (a soundboard).
    /// The application makes these up as it runs; they are never saved.
    Silence,
    /// Sound the program holds itself and hands over directly (see
    /// [`crate::inlet`]): what is pushed into the inlet of this name. Made
    /// up by the application as it runs too, and never saved.
    Inlet { name: String },
}

/// Where a sink sends its audio to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SinkKind {
    /// A render endpoint: speakers, headphones, the input side of a virtual cable.
    Device { endpoint: String },
}

/// Which channels of a source are used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelMode {
    /// Left and right as captured (mono sources are duplicated to both sides).
    #[default]
    Stereo,
    /// Left and right mixed to the centre.
    Mono,
    /// Only the left channel, on both sides.
    Left,
    /// Only the right channel, on both sides.
    Right,
    /// Left and right swapped.
    Swap,
}

impl ChannelMode {
    pub(crate) fn to_u8(self) -> u8 {
        match self {
            ChannelMode::Stereo => 0,
            ChannelMode::Mono => 1,
            ChannelMode::Left => 2,
            ChannelMode::Right => 3,
            ChannelMode::Swap => 4,
        }
    }

    pub(crate) fn from_u8(value: u8) -> Self {
        match value {
            1 => ChannelMode::Mono,
            2 => ChannelMode::Left,
            3 => ChannelMode::Right,
            4 => ChannelMode::Swap,
            _ => ChannelMode::Stereo,
        }
    }
}

/// A processed copy of a source: the source after its own effects, run
/// through one more chain. Cables can start here instead of at the source
/// itself, and any number of them share the one result.
#[derive(Clone, Debug, PartialEq)]
pub struct BranchSpec {
    pub id: Id,
    pub fx: ChainSpec,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceSpec {
    pub id: Id,
    pub kind: SourceKind,
    /// Linear gain, 1.0 = unity.
    pub gain: f32,
    pub muted: bool,
    pub channels: ChannelMode,
    /// Which pair of the device's inputs to take, from 0 (the first two):
    /// on an interface with more inputs, the microphone may sit on 3 and 4.
    pub pair: u8,
    /// Effects applied to the source before it is split to its cables.
    pub fx: ChainSpec,
    /// Processed copies of this source that cables can start from.
    pub branches: Vec<BranchSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SinkSpec {
    pub id: Id,
    pub kind: SinkKind,
    /// Linear gain, 1.0 = unity.
    pub gain: f32,
    pub muted: bool,
    /// Effects applied to the finished mix on its way to the device.
    pub fx: ChainSpec,
    /// The LineMix cable this output plays into, when it is to sleep while
    /// no program records from that cable (see [`crate::Engine::cable_recording`]).
    pub sleeps_with: Option<u32>,
    /// Played as soon as it can be, for sound somebody waits to hear: the
    /// device is given no more than it needs until it asks again, and the
    /// lines into it keep the shortest cushion that holds ([`PROMPT_LATENCY_MS`]).
    /// Both grow by themselves where the computer turns out to be late.
    pub prompt: bool,
    /// Recorded by programs that make one channel of its two: held low
    /// enough for that too (see [`crate::dsp::Guard::hold_folded`]).
    pub folded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LinkSpec {
    pub id: Id,
    pub source: Id,
    pub sink: Id,
    /// Linear gain, 1.0 = unity.
    pub gain: f32,
    pub muted: bool,
    /// Effects applied to this cable only.
    pub fx: ChainSpec,
    /// The branch of `source` this cable starts from; `None` is the source
    /// itself.
    pub branch: Option<Id>,
}

/// What to listen in on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListenTarget {
    /// A source after its own effects, before it is split to its cables.
    Source(Id),
    /// A branch of a source, after the branch's effects.
    Branch(Id),
    /// One cable: the source after the cable's effects and volume, exactly
    /// what this cable adds to its sink.
    Link(Id),
    /// Everything a sink receives, mixed and after the sink's effects:
    /// what the device, or the program behind a virtual cable, gets.
    Sink(Id),
}

/// Play a copy of one line on a device of your choice, to hear how it sounds.
///
/// Listening ignores mute switches (a push-to-talk line can be checked
/// without holding the key) and follows volumes and effects. It never changes
/// what the line itself carries.
#[derive(Clone, Debug, PartialEq)]
pub struct ListenSpec {
    pub target: ListenTarget,
    /// Render endpoint to listen on; `None` follows the Windows default,
    /// and an empty one is none (the default is not to be used: the
    /// application said nowhere).
    pub endpoint: Option<String>,
    /// Linear gain of the copy, 1.0 = unity.
    pub gain: f32,
}

/// Whether listening is working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListenStatus {
    #[default]
    Off,
    Active,
    /// The line is not running right now.
    Waiting,
    /// The device listened on is not available.
    NoDevice,
    /// Refused: the copy would be picked up by the very line it is taken
    /// from, and howl.
    Feedback,
}

/// The complete desired state of the router.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphSpec {
    pub sources: Vec<SourceSpec>,
    pub sinks: Vec<SinkSpec>,
    pub links: Vec<LinkSpec>,
    /// Safety cushion kept between a capture stream and a render stream, in
    /// milliseconds. Lower is snappier, higher survives more scheduling jitter.
    pub latency_ms: u32,
    pub listen: Option<ListenSpec>,
    /// Sources keep running while everything they feed sleeps (see
    /// [`SinkSpec::sleeps_with`]).
    pub sources_stay_awake: bool,
    /// Microphones and other capture devices are taken as the device gives
    /// them, past the effects Windows puts on them, where they allow it.
    pub raw_capture: bool,
}

impl Default for GraphSpec {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            sinks: Vec::new(),
            links: Vec::new(),
            latency_ms: DEFAULT_LATENCY_MS,
            listen: None,
            sources_stay_awake: false,
            raw_capture: false,
        }
    }
}

pub const DEFAULT_LATENCY_MS: u32 = 20;
/// Devices deliver audio in packets of 10 ms: a cushion smaller than one
/// packet runs dry before every one of them arrives.
pub const MIN_LATENCY_MS: u32 = 10;
pub const MAX_LATENCY_MS: u32 = 200;
/// The cushion of a line into a prompt output (see [`SinkSpec::prompt`]):
/// what a device takes at a time (10 ms) and half as much again, for sound
/// that arrives a little late.
pub const PROMPT_LATENCY_MS: u32 = 15;

/// Runtime state of a source or sink, for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    /// Not connected to anything, so no stream is open and no CPU is used.
    Idle,
    /// The stream is open and audio is flowing (or ready to flow).
    Active,
    /// The device is there and open, but gives no sound at all: it hangs.
    Silent,
    /// The device is unplugged/disabled, or the application is not running.
    Missing,
    /// The stream could not be opened.
    Error(String),
}
