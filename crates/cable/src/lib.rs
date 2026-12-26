//! Virtual audio cables for OXO LineMix.
//!
//! Windows only creates audio endpoints for devices that have a driver, and
//! loading a driver of our own would need a Microsoft signature. So a cable
//! is not a driver at all: it is a **USB sound card emulated in this
//! process**. The emulated device is plugged into Windows through USB/IP
//! (the separately installed, Microsoft-signed `usbip-win2` host controller),
//! and from there on Windows' own USB audio driver does the rest.
//!
//! That makes cables ordinary plug-and-play hardware as far as Windows is
//! concerned: attach one and its playback and recording endpoints appear in
//! every program; detach it, or exit, and they are gone without a trace.
//!
//! * [`CableHost`] listens on the loopback interface and owns the cables.
//! * [`CableSpec`] describes one cable: identity, name and [`Quality`].
//! * [`attach`] asks the host controller to plug a cable in.

pub mod attach;
pub mod choosing;
pub mod comeback;
pub mod defaults;
mod host;
pub mod levels;
pub mod per_program;
pub mod roles;
mod session;
pub mod uac1;
pub mod uac2;
pub mod usbip;

pub use host::{CableHost, CableInfo};
pub use session::{Insert, InsertFactory, PlaybackHook, RecordingWatch, Tap, on_playback};
pub use uac1::{CableSpec, Quality};
