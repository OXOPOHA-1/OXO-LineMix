//! Settings in a file: to carry to another computer, or to give to somebody.
//!
//! One file (`*.linemix`) holds whatever was chosen when it was saved: the
//! program's settings, any of the profiles, the virtual cables, any of the
//! effect presets, and the small files effects need (impulse responses, JS
//! effects). Whoever opens it chooses again what to take. Plugins are never
//! put in: they are other people's programs.
//!
//! Audio devices are named by Windows with ids that mean nothing on another
//! computer, so the file also says what each device was called. On opening,
//! each is matched to a device here by that name; one that finds none stays
//! in its place, marked (`Awaited`), until the user picks a device for it or
//! one by that name turns up.
//!
//! Nothing here touches the running program: `apply` makes the configuration
//! that would result, and `Core` puts it in place.
//!
//! A file may come from anybody, so nothing in it is trusted:
//! - A plugin is a program. One that comes in a file is never loaded until
//!   the user allows it in its effect's window, seeing the file it would
//!   load (`PluginSpec::blocked`); only plugins the user already runs, from
//!   the same place, are taken as they are.
//! - No path in a file is ever opened unless it is on a local drive: a
//!   network path (`\\server\share`) would make Windows log on to that
//!   server and hand it the user's password hash.
//! - Files carried inside are only sound (WAV) and JS effects (text, read
//!   by the program's own interpreter, which can touch no file but its own
//!   data), checked to be what they say, written under names of their own
//!   choosing into the program's folder only, never with a name Windows
//!   would run.
//! - Everything is held to limits: the file's size, how many profiles,
//!   sources, cables, presets and files, the length of names, the volume.
//! - Keys that came in a file never take a key away from Windows and other
//!   programs, unless the user's own setup is being moved.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use linemix_engine::{ChainSpec, DeviceInfo, Effect, Flow, Id, SinkKind, SourceKind};
use serde::{Deserialize, Serialize};

use crate::config::{Awaited, Cable, Config, FxPreset, Hotkey, MAX_CABLES, MAX_PRESETS, Profile, Settings, Setup};
use crate::keys::Combo;

/// What the files are called: `Name.linemix`.
pub const EXTENSION: &str = "linemix";
const APP: &str = "OXO LineMix";
/// Raised when a file of this version could not be read by an older program.
const FORMAT: u32 = 1;
/// Largest effect file that is put into a package, and largest package read.
const MAX_FILE: u64 = 32 << 20;
const MAX_PACKAGE: u64 = 256 << 20;
/// Most of each thing taken from one file.
const MAX_PROFILES: usize = 32;
const MAX_NODES: usize = 64;
const MAX_LINKS: usize = 512;
const MAX_DEVICES: usize = 256;
const MAX_FILES: usize = 64;
/// Longest name taken from a file, in characters, and longest description.
const LONGEST_NAME: usize = 80;
const LONGEST_ABOUT: usize = 1000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Package {
    /// Always "OXO LineMix": how a file is known to be one of these.
    pub app: String,
    pub format: u32,
    /// What whoever saved it called it, and said about it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<SharedProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cables: Vec<Cable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<FxPreset>,
    /// Blocks of processing on their own: their effects and settings, to be
    /// added where the file is opened, connected to nothing yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<SharedBlock>,
    /// What the devices named in it were called where it was saved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<DeviceNote>,
    /// Files its effects need.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Packed>,
    /// The version of the settings (`config::VERSION`) of the program that
    /// saved it; a file from before it was written is of the first.
    #[serde(default = "first_settings")]
    pub settings_version: u32,
}

fn first_settings() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedProfile {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<Hotkey>,
    pub setup: Setup,
}

/// A block of processing carried on its own.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedBlock {
    pub name: String,
    #[serde(default)]
    pub fx: ChainSpec,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceNote {
    /// The id Windows gave it there.
    pub endpoint: String,
    /// A playback device (speakers, a cable's input side) rather than a
    /// recording one.
    pub render: bool,
    /// Full name, e.g. "Speakers (Realtek(R) Audio)".
    pub name: String,
    /// Adapter part; for a virtual cable, the cable's name.
    #[serde(default)]
    pub adapter: String,
}

/// A file an effect reads, carried along.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Packed {
    /// Where it was on the computer the package was saved on; the effects
    /// in the package name it by this.
    pub path: String,
    /// Its bytes, in Base64.
    pub data: String,
}

/// What to put into a package.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    pub title: String,
    pub description: String,
    pub settings: bool,
    pub profiles: Vec<Id>,
    pub cables: Vec<u32>,
    /// Positions in `Config::presets`.
    pub presets: Vec<usize>,
    /// Blocks of the live profile, each on its own.
    pub blocks: Vec<Id>,
    /// Put the files the effects need inside.
    pub files: bool,
}

impl Selection {
    /// Everything there is.
    pub fn all(config: &Config) -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            settings: true,
            profiles: config.profiles.iter().map(|p| p.id).collect(),
            cables: config.cables.iter().map(|c| c.id).collect(),
            presets: (0..config.presets.len()).collect(),
            // The profiles carry their blocks already.
            blocks: Vec::new(),
            files: true,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.settings && self.profiles.is_empty() && self.cables.is_empty() && self.presets.is_empty() && self.blocks.is_empty()
    }
}

/// Make the package `selection` asks for. Also returns the effect files
/// that could not be put in (missing, unreadable or too large).
pub fn build(config: &Config, selection: &Selection, present: &[DeviceInfo]) -> (Package, Vec<String>) {
    let mut profiles: Vec<SharedProfile> = config
        .profiles
        .iter()
        .filter(|p| selection.profiles.contains(&p.id))
        .filter_map(|p| Some(SharedProfile { name: p.name.clone(), hotkey: p.hotkey, setup: config.setup_of(p.id)? }))
        .collect();
    // Which piece of hardware each device is (its model, then its serial
    // number or port) stays on this computer: the file is given to others,
    // and says only what each device was called.
    for profile in &mut profiles {
        profile.setup.sources.iter_mut().for_each(|s| s.known = None);
        profile.setup.sinks.iter_mut().for_each(|s| s.known = None);
    }
    let cables: Vec<Cable> = config.cables.iter().filter(|c| selection.cables.contains(&c.id)).cloned().collect();
    let presets: Vec<FxPreset> = selection.presets.iter().filter_map(|index| config.presets.get(*index)).cloned().collect();
    let blocks: Vec<SharedBlock> = config
        .blocks
        .iter()
        .filter(|b| selection.blocks.contains(&b.id))
        .map(|b| SharedBlock { name: b.name.clone(), fx: b.fx.clone() })
        .collect();
    let settings = selection.settings.then(|| config.settings.clone());

    let mut devices: Vec<DeviceNote> = Vec::new();
    let mut note = |endpoint: &str, render: bool, awaited: Option<&Awaited>, fallback: &str| {
        if devices.iter().any(|d| d.endpoint == endpoint && d.render == render) {
            return;
        }
        let flow = if render { Flow::Render } else { Flow::Capture };
        let (name, adapter) = match present.iter().find(|d| d.id == endpoint && d.flow == flow) {
            Some(device) => (device.name.clone(), device.adapter.clone()),
            None => match awaited {
                Some(awaited) => (awaited.name.clone(), awaited.adapter.clone()),
                None => (fallback.to_owned(), String::new()),
            },
        };
        devices.push(DeviceNote { endpoint: endpoint.to_owned(), render, name, adapter });
    };
    for profile in &profiles {
        for source in &profile.setup.sources {
            match &source.kind {
                SourceKind::Device { endpoint } => note(endpoint, false, source.awaiting.as_ref(), &source.name),
                SourceKind::Loopback { endpoint } => note(endpoint, true, source.awaiting.as_ref(), &source.name),
                SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => {}
            }
        }
        for sink in &profile.setup.sinks {
            let SinkKind::Device { endpoint } = &sink.kind;
            note(endpoint, true, sink.awaiting.as_ref(), &sink.name);
        }
    }
    if let Some(endpoint) = settings.as_ref().and_then(|s| s.listen_device.as_deref()) {
        note(endpoint, true, None, "");
    }

    let mut files = Vec::new();
    let mut left_out = Vec::new();
    if selection.files {
        let chains = profiles
            .iter()
            .flat_map(|p| p.setup.chains().map(|(_, chain)| chain))
            .chain(cables.iter().map(|c| &c.fx))
            .chain(presets.iter().map(|p| &p.chain))
            .chain(blocks.iter().map(|b| &b.fx));
        let chains: Vec<&ChainSpec> = chains.collect();
        let kinds = file_kinds(chains.iter().copied());
        let mut seen = HashSet::new();
        for path in chains.into_iter().flat_map(data_files) {
            if !seen.insert(path.to_lowercase()) {
                continue;
            }
            // Only what really is the effect's file goes in: never whatever
            // else a path in the settings may point at.
            let small = is_local_path(path) && std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_FILE);
            let bytes = small.then(|| std::fs::read(path).ok()).flatten();
            match bytes.filter(|bytes| fits(kind_of(path, &kinds), bytes)) {
                Some(bytes) if files.len() < MAX_FILES => files.push(Packed { path: path.to_owned(), data: to_base64(&bytes) }),
                _ => left_out.push(path.to_owned()),
            }
        }
    }

    let package = Package {
        app: APP.to_owned(),
        format: FORMAT,
        title: clean_name(&selection.title, LONGEST_NAME),
        description: clean_text(&selection.description, LONGEST_ABOUT),
        settings,
        profiles,
        cables,
        presets,
        blocks,
        devices,
        files,
        settings_version: crate::config::VERSION,
    };
    (package, left_out)
}

/// The files the effects of `chain` read that can travel with it.
fn data_files(chain: &ChainSpec) -> Vec<&str> {
    let mut files = Vec::new();
    for slot in &chain.slots {
        match &slot.effect {
            Effect::Convolve(spec) if !spec.path.is_empty() => files.push(spec.path.as_str()),
            Effect::Script(spec) if !spec.path.is_empty() => files.push(spec.path.as_str()),
            Effect::Soundboard(spec) => files.extend(spec.pads.iter().filter(|pad| !pad.path.is_empty()).map(|pad| pad.path.as_str())),
            _ => {}
        }
    }
    files
}

/// What a file an effect reads is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    /// An impulse response: a WAV file.
    Impulse,
    /// A JS effect: text.
    Script,
    /// A sound of a soundboard: a recording in one of the common formats.
    Sound,
}

/// What each file the effects of `chains` read is for, by its path in lower case.
fn file_kinds<'a>(chains: impl Iterator<Item = &'a ChainSpec>) -> HashMap<String, FileKind> {
    let mut kinds = HashMap::new();
    for chain in chains {
        for slot in &chain.slots {
            match &slot.effect {
                Effect::Convolve(spec) => {
                    kinds.insert(spec.path.to_lowercase(), FileKind::Impulse);
                }
                Effect::Script(spec) => {
                    kinds.insert(spec.path.to_lowercase(), FileKind::Script);
                }
                Effect::Soundboard(spec) => {
                    for pad in &spec.pads {
                        kinds.insert(pad.path.to_lowercase(), FileKind::Sound);
                    }
                }
                _ => {}
            }
        }
    }
    kinds
}

/// The extension a sound's bytes call for, by what they begin with; `None`
/// for anything that is not a recording in a format Windows plays.
fn sound_extension(bytes: &[u8]) -> Option<&'static str> {
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    if bytes.len() < 12 {
        return None;
    }
    if starts(b"RIFF") && &bytes[8..12] == b"WAVE" {
        Some("wav")
    } else if starts(b"ID3") || (bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0 && bytes[1] & 0x06 != 0) {
        Some("mp3")
    } else if bytes[0] == 0xFF && bytes[1] & 0xF6 == 0xF0 {
        Some("aac")
    } else if starts(b"OggS") {
        Some("ogg")
    } else if starts(b"fLaC") {
        Some("flac")
    } else if &bytes[4..8] == b"ftyp" {
        Some("m4a")
    } else if starts(&[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11]) {
        Some("wma")
    } else if starts(b"FORM") && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC") {
        Some("aiff")
    } else if starts(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some("webm")
    } else {
        None
    }
}

fn kind_of(path: &str, kinds: &HashMap<String, FileKind>) -> FileKind {
    kinds.get(&path.to_lowercase()).copied().unwrap_or(FileKind::Script)
}

/// Whether `bytes` are what a file of `kind` has to be: a WAV file, or the
/// text of a JS effect (text with code that works on sound). Anything else
/// (a program, a document) is not carried, whatever its name.
fn fits(kind: FileKind, bytes: &[u8]) -> bool {
    match kind {
        FileKind::Impulse => bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE",
        FileKind::Script => {
            let text = String::from_utf8_lossy(bytes);
            let binary = bytes.contains(&0) || bytes.starts_with(b"MZ");
            !binary && (text.contains("@sample") || text.contains("@block"))
        }
        FileKind::Sound => sound_extension(bytes).is_some(),
    }
}

/// Whether `path` is on a local drive (`C:\...`): the only kind of path
/// from a file that is ever opened. Not a network path, which would have
/// Windows log on to somebody's server; not a device or a stream of a file.
pub fn is_local_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
        && !path[2..].contains(':')
        && !path.chars().any(char::is_control)
        && !names_a_device(path)
}

/// Whether the last part of `path` is a name Windows keeps for a device
/// (`CON`, `NUL`, `COM1`...), with or without an extension: opening one
/// waits on the device, not on a file.
fn names_a_device(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    let numbered = (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit();
    numbered || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
}

/// A name from a file as it can be shown: one line, no control characters,
/// no longer than `longest` characters.
fn clean_name(name: &str, longest: usize) -> String {
    let flat: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    flat.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(longest).collect()
}

/// A description from a file: its lines kept, nothing else that is not text.
fn clean_text(text: &str, longest: usize) -> String {
    let kept: String = text.chars().filter(|c| *c == '\n' || !c.is_control()).take(longest).collect();
    kept.trim().to_owned()
}

/// Hold everything in a package that was read to the limits, and its names
/// to what can be shown. Done as it is read, before anything of it is shown.
fn tidy(package: &mut Package) {
    package.title = clean_name(&package.title, LONGEST_NAME);
    package.description = clean_text(&package.description, LONGEST_ABOUT);
    package.profiles.truncate(MAX_PROFILES);
    package.cables.truncate(MAX_CABLES);
    package.presets.truncate(MAX_PRESETS);
    package.blocks.truncate(MAX_NODES);
    package.devices.truncate(MAX_DEVICES);
    package.files.truncate(MAX_FILES);
    for profile in &mut package.profiles {
        profile.name = clean_name(&profile.name, LONGEST_NAME);
        let setup = &mut profile.setup;
        setup.sources.truncate(MAX_NODES);
        setup.sinks.truncate(MAX_NODES);
        setup.blocks.truncate(MAX_NODES);
        setup.links.truncate(MAX_LINKS);
        setup.switches.truncate(MAX_NODES);
        setup.sources.iter_mut().for_each(|s| s.name = clean_name(&s.name, LONGEST_NAME));
        setup.sinks.iter_mut().for_each(|s| s.name = clean_name(&s.name, LONGEST_NAME));
        setup.blocks.iter_mut().for_each(|b| b.name = clean_name(&b.name, LONGEST_NAME));
        setup.switches.iter_mut().for_each(|g| g.name = clean_name(&g.name, LONGEST_NAME));
        for chain in setup.chains_mut() {
            tidy_chain(chain);
        }
    }
    for cable in &mut package.cables {
        cable.name = clean_name(&cable.name, LONGEST_NAME);
        tidy_chain(&mut cable.fx);
    }
    for preset in &mut package.presets {
        preset.name = clean_name(&preset.name, LONGEST_NAME);
        tidy_chain(&mut preset.chain);
    }
    for block in &mut package.blocks {
        block.name = clean_name(&block.name, LONGEST_NAME);
        tidy_chain(&mut block.fx);
    }
    for note in &mut package.devices {
        note.name = clean_name(&note.name, 200);
        note.adapter = clean_name(&note.adapter, 200);
    }
}

fn tidy_chain(chain: &mut ChainSpec) {
    // Only effects that read are taken from a file: what does not read
    // cannot be checked or counted, and nothing would ever show it.
    chain.drop_unreadable();
    chain.slots.truncate(linemix_engine::fx::MAX_EFFECTS);
    for slot in &mut chain.slots {
        match &mut slot.effect {
            Effect::Plugin(spec) => spec.name = clean_name(&spec.name, LONGEST_NAME),
            Effect::Soundboard(spec) => {
                spec.pads.truncate(linemix_engine::fx::MAX_PADS);
                for pad in &mut spec.pads {
                    pad.name = clean_name(&pad.name, LONGEST_NAME);
                }
            }
            _ => {}
        }
    }
}

/// The plugins the user runs already, by their file in lower case: those
/// alone are taken from a file as they are.
fn trusted_plugins(config: &Config) -> HashSet<String> {
    let live = config.live_setup();
    let stored = config.stored_setups().flat_map(|s| s.chains().map(|(_, chain)| chain));
    let shared = config.cables.iter().map(|c| &c.fx).chain(config.presets.iter().map(|p| &p.chain));
    let mut trusted = HashSet::new();
    for chain in live.chains().map(|(_, chain)| chain).chain(stored).chain(shared) {
        for slot in &chain.slots {
            if let Effect::Plugin(spec) = &slot.effect
                && !spec.blocked
                && is_local_path(&spec.path)
            {
                trusted.insert(spec.path.to_lowercase());
            }
        }
    }
    trusted
}

/// Make a chain that came in a file safe to run: a plugin the user does not
/// run already is not loaded until they allow it, and a file anywhere but
/// on a local drive is not opened at all.
fn guard_chain(chain: &mut ChainSpec, trusted: &HashSet<String>) {
    for slot in &mut chain.slots {
        match &mut slot.effect {
            Effect::Plugin(spec) => {
                if !(is_local_path(&spec.path) && trusted.contains(&spec.path.to_lowercase())) {
                    spec.blocked = true;
                }
            }
            Effect::Convolve(spec) if !is_local_path(&spec.path) => spec.path.clear(),
            Effect::Script(spec) if !is_local_path(&spec.path) => spec.path.clear(),
            Effect::Soundboard(spec) => {
                for pad in spec.pads.iter_mut().filter(|pad| !is_local_path(&pad.path)) {
                    pad.path.clear();
                }
            }
            _ => {}
        }
    }
}

/// The plugins of the chosen things, as "Name (file)": none of them runs
/// until the user allows it, unless the user runs it already.
pub fn plugins_to_allow(package: &Package, choices: &Choices, current: &Config) -> Vec<String> {
    let trusted = trusted_plugins(current);
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for chain in chosen_chains(package, choices) {
        for (name, path) in plugin_files(chain) {
            let known = is_local_path(path) && trusted.contains(&path.to_lowercase());
            if !known && seen.insert(path.to_lowercase()) {
                let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
                found.push(if name.is_empty() { file.to_owned() } else { format!("{name} ({file})") });
            }
        }
    }
    found
}

/// Bring a level from a file within what the volume slider can set.
fn safe_gain(gain: f32) -> f32 {
    if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 1.0 }
}

/// The plugins of `chain`, as (name, file).
fn plugin_files(chain: &ChainSpec) -> impl Iterator<Item = (&str, &str)> {
    chain.slots.iter().filter_map(|slot| match &slot.effect {
        Effect::Plugin(spec) => Some((spec.name.as_str(), spec.path.as_str())),
        _ => None,
    })
}

pub fn write(path: &Path, package: &Package) -> std::io::Result<()> {
    let text = serde_json::to_vec_pretty(package).map_err(std::io::Error::other)?;
    std::fs::write(path, text)
}

/// Why a file could not be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// It could not be read at all; the system's reason.
    Unreadable(String),
    /// It is not one of these files.
    NotOurs,
    /// It was saved by a newer version of the program.
    Newer,
    TooLarge,
}

pub fn read(path: &Path) -> Result<Package, Problem> {
    let size = std::fs::metadata(path).map_err(|error| Problem::Unreadable(error.to_string()))?.len();
    if size > MAX_PACKAGE {
        return Err(Problem::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(|error| Problem::Unreadable(error.to_string()))?;
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> Result<Package, Problem> {
    // Notepad likes to put a mark at the start of what it saves.
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    // What kind of file it is, from a first look that keeps nothing else in
    // memory; then it is read once more, straight into what it is.
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        format: Option<u64>,
        #[serde(default)]
        profiles: Option<serde::de::IgnoredAny>,
        #[serde(default)]
        sources: Option<serde::de::IgnoredAny>,
    }
    let head: Head = serde_json::from_slice(bytes).map_err(|_| Problem::NotOurs)?;
    if head.app.as_deref() == Some(APP) {
        if head.format.is_some_and(|format| format > FORMAT as u64) {
            return Err(Problem::Newer);
        }
        let mut package: Package = serde_json::from_slice(bytes).map_err(|_| Problem::NotOurs)?;
        if package.settings_version < crate::config::VERSION {
            // Saved by 1.0.3 or before: what its settings mean is kept.
            let chains = package.profiles.iter_mut().flat_map(|profile| profile.setup.chains_mut());
            chains
                .chain(package.cables.iter_mut().map(|cable| &mut cable.fx))
                .chain(package.presets.iter_mut().map(|preset| &mut preset.chain))
                .chain(package.blocks.iter_mut().map(|block| &mut block.fx))
                .for_each(crate::config::autotune_as_before);
            package.settings_version = crate::config::VERSION;
        }
        tidy(&mut package);
        return Ok(package);
    }
    // The program's own settings file, copied by hand: everything in it.
    if head.profiles.is_some() || head.sources.is_some() {
        let mut config = Config::parse(bytes).map_err(|_| Problem::NotOurs)?;
        // Held to the same limits as a package before anything is made of it.
        config.profiles.truncate(MAX_PROFILES);
        config.sources.truncate(MAX_NODES);
        config.sinks.truncate(MAX_NODES);
        config.blocks.truncate(MAX_NODES);
        config.links.truncate(MAX_LINKS);
        config.switches.truncate(MAX_NODES);
        config.repair();
        let mut selection = Selection::all(&config);
        selection.files = false;
        let mut package = build(&config, &selection, &[]).0;
        tidy(&mut package);
        return Ok(package);
    }
    Err(Problem::NotOurs)
}

// ------------------------------------------------------------ devices ----

/// The device here that the one called `name` (with adapter `adapter`, part
/// of `hardware`) stands for: one of the same name, or, for a virtual cable
/// (an adapter named like one of `cables`), the cable's only device in that
/// direction, whatever Windows calls it in this language. Of several of the
/// same name (two microphones of one model), the one on the same hardware;
/// if none is, and the hardware was known, none of them: a guess could swap
/// two microphones, and the card asks instead. The same for the only one of
/// the name on other hardware, when the device had a twin (`twins`): this
/// may be the twin, and the device itself only unplugged for a while. And
/// the same when it is of another model: another device that happens to be
/// called the same.
/// `taken` says which devices are spoken for.
#[allow(clippy::too_many_arguments)]
pub fn find_device<'a>(
    name: &str,
    adapter: &str,
    hardware: &str,
    twins: bool,
    render: bool,
    present: &'a [DeviceInfo],
    cables: &[String],
    taken: &dyn Fn(&str) -> bool,
) -> Option<&'a DeviceInfo> {
    let flow = if render { Flow::Render } else { Flow::Capture };
    let free = || present.iter().filter(|d| d.flow == flow && !taken(&d.id));
    if !name.is_empty() {
        let plain = plain_name(name);
        let alike: Vec<&DeviceInfo> = free().filter(|d| plain_name(&d.name) == plain).collect();
        let same_hardware = |d: &&&DeviceInfo| !hardware.is_empty() && d.hardware == hardware;
        match alike.as_slice() {
            [] => {}
            [only] => {
                // The same device in another port, unless it may be its twin.
                let other_hardware = !hardware.is_empty() && !only.hardware.is_empty() && only.hardware != hardware;
                // Nor is it the same device if it is another model: any
                // number of adapters, headsets and webcams are all called
                // "USB Audio Device", and one of them plugged in while the
                // device is away would take its place for good.
                let other_model = match (model_of(hardware), model_of(&only.hardware)) {
                    (Some(was), Some(is)) => !was.eq_ignore_ascii_case(is),
                    _ => false,
                };
                if !(twins && other_hardware) && !other_model {
                    return Some(only);
                }
            }
            several => {
                let same: Vec<&&DeviceInfo> = several.iter().filter(same_hardware).collect();
                return match same.as_slice() {
                    [one] => Some(**one),
                    // Nothing to tell them apart by: the one of the very name.
                    [] if hardware.is_empty() => several.iter().find(|d| d.name == name).or(several.first()).copied(),
                    [] => None,
                    // Several on the same hardware (two monitors on one
                    // card): only the one of the very name, numbered as it
                    // was; a guess could swap them.
                    many => many.iter().find(|d| d.name == name).map(|d| **d),
                };
            }
        }
    }
    let adapter = plain_name(adapter);
    if !adapter.is_empty() && cables.iter().any(|cable| plain_name(cable) == adapter) {
        let mut of_cable = free().filter(|d| plain_name(&d.adapter) == adapter);
        if let (Some(device), None) = (of_cable.next(), of_cable.next()) {
            return Some(device);
        }
    }
    None
}

/// The model part of a hardware path (`DeviceInfo::hardware`): all of it
/// but the last piece, which is the serial number or the port. `None` when
/// the path is not known or has no such pieces.
fn model_of(hardware: &str) -> Option<&str> {
    hardware.rsplit_once('\\').map(|(model, _)| model)
}

/// A device's name without the number Windows puts before an adapter's name
/// when it has met two of the same ("Microphone (2- FIFINE 683
/// Microphone)"): a device keeps its old self around after its driver is
/// put in again, and the number comes and goes with that.
pub(crate) fn plain_name(name: &str) -> String {
    let strip = |part: &str| -> String {
        let digits = part.chars().take_while(char::is_ascii_digit).count();
        match part[digits..].strip_prefix("- ") {
            Some(rest) if digits > 0 => rest.to_owned(),
            _ => part.to_owned(),
        }
    };
    match name.split_once(" (") {
        Some((what, adapter)) => format!("{what} ({}", strip(adapter)),
        None => strip(name),
    }
}

/// For each device the package names, the device here to use for it, where
/// one can be told: the very same one (the package was saved on this
/// computer), or else see `find_device`.
pub fn propose(package: &Package, present: &[DeviceInfo], own_cables: &[Cable]) -> Vec<Option<String>> {
    let cables: Vec<String> = own_cables.iter().chain(&package.cables).map(|c| c.name.clone()).collect();
    let mut taken: HashSet<(String, bool)> = HashSet::new();
    let mut chosen = vec![None; package.devices.len()];
    // The very same devices first, so that no look-alike takes their place.
    for (note, choice) in package.devices.iter().zip(&mut chosen) {
        let flow = if note.render { Flow::Render } else { Flow::Capture };
        if present.iter().any(|d| d.id == note.endpoint && d.flow == flow) {
            taken.insert((note.endpoint.clone(), note.render));
            *choice = Some(note.endpoint.clone());
        }
    }
    for (note, choice) in package.devices.iter().zip(&mut chosen) {
        if choice.is_some() {
            continue;
        }
        let found = find_device(&note.name, &note.adapter, "", false, note.render, present, &cables, &|id| taken.contains(&(id.to_owned(), note.render)));
        if let Some(device) = found {
            taken.insert((device.id.clone(), note.render));
            *choice = Some(device.id.clone());
        }
    }
    chosen
}

/// Give every source and output still waiting for its device (`Awaited`)
/// the device it waits for, if that is here now. Returns whether anything
/// changed.
pub fn adopt_awaited(config: &mut Config, present: &[DeviceInfo]) -> bool {
    let cables: Vec<String> = config.cables.iter().map(|c| c.name.clone()).collect();
    let mut changed = false;
    let here = |endpoint: &str, flow: Flow| present.iter().any(|d| d.id == endpoint && d.flow == flow);
    config.each_setup_mut(|setup| {
        for index in 0..setup.sources.len() {
            let Some(awaited) = setup.sources[index].awaiting.clone() else { continue };
            let (endpoint, render) = match &setup.sources[index].kind {
                SourceKind::Device { endpoint } => (endpoint.clone(), false),
                SourceKind::Loopback { endpoint } => (endpoint.clone(), true),
                SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => {
                    setup.sources[index].awaiting = None;
                    changed = true;
                    continue;
                }
            };
            if here(&endpoint, if render { Flow::Render } else { Flow::Capture }) {
                setup.sources[index].awaiting = None;
                changed = true;
                continue;
            }
            let kind_of = |endpoint: String| if render { SourceKind::Loopback { endpoint } } else { SourceKind::Device { endpoint } };
            let taken = |id: &str| setup.sources.iter().any(|s| s.kind == kind_of(id.to_owned()));
            if let Some(device) = find_device(&awaited.name, &awaited.adapter, &awaited.hardware, awaited.twins, render, present, &cables, &taken) {
                let kind = kind_of(device.id.clone());
                log::info!("source {:?}: the device it waited for is {:?} here ({})", setup.sources[index].name, device.name, device.id);
                let source = &mut setup.sources[index];
                source.kind = kind;
                source.awaiting = None;
                changed = true;
            }
        }
        for index in 0..setup.sinks.len() {
            let Some(awaited) = setup.sinks[index].awaiting.clone() else { continue };
            let SinkKind::Device { endpoint } = setup.sinks[index].kind.clone();
            if here(&endpoint, Flow::Render) {
                setup.sinks[index].awaiting = None;
                changed = true;
                continue;
            }
            let taken = |id: &str| setup.sinks.iter().any(|s| s.kind == SinkKind::Device { endpoint: id.to_owned() });
            if let Some(device) = find_device(&awaited.name, &awaited.adapter, &awaited.hardware, awaited.twins, true, present, &cables, &taken) {
                let kind = SinkKind::Device { endpoint: device.id.clone() };
                log::info!("output {:?}: the device it waited for is {:?} here ({})", setup.sinks[index].name, device.name, device.id);
                let sink = &mut setup.sinks[index];
                sink.kind = kind;
                sink.awaiting = None;
                changed = true;
            }
        }
    });
    changed
}

/// Keep up with what Windows calls each device, and follow a device to its
/// new id. While a source's or an output's device is here, its name and
/// adapter are noted (`known`); when its id is gone (Windows gave the device
/// a new one: an update reinstalling the sound drivers does that to every
/// device at once), the device of that name here takes its place, as one
/// from a file would (see `find_device`). Nothing that waits for a device
/// from a file, and nothing already in use by another, is touched. Returns
/// whether anything changed.
pub fn follow_devices(config: &mut Config, present: &[DeviceInfo]) -> bool {
    let cables: Vec<String> = config.cables.iter().map(|c| c.name.clone()).collect();
    let mut changed = false;
    let device_here = |endpoint: &str, flow: Flow| present.iter().find(|d| d.id == endpoint && d.flow == flow);
    let noted = |device: &DeviceInfo| {
        let plain = plain_name(&device.name);
        let twins = present.iter().any(|other| other.id != device.id && other.flow == device.flow && plain_name(&other.name) == plain);
        Some(Awaited { name: device.name.clone(), adapter: device.adapter.clone(), hardware: device.hardware.clone(), twins })
    };
    config.each_setup_mut(|setup| {
        for index in 0..setup.sources.len() {
            let source = &setup.sources[index];
            let (endpoint, render) = match &source.kind {
                SourceKind::Device { endpoint } => (endpoint.clone(), false),
                SourceKind::Loopback { endpoint } => (endpoint.clone(), true),
                SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => continue,
            };
            if source.awaiting.is_some() {
                continue;
            }
            let flow = if render { Flow::Render } else { Flow::Capture };
            if let Some(device) = device_here(&endpoint, flow) {
                let now = noted(device);
                if setup.sources[index].known != now {
                    setup.sources[index].known = now;
                    changed = true;
                }
                continue;
            }
            let Some(known) = source.known.clone() else { continue };
            let kind_of = |endpoint: String| if render { SourceKind::Loopback { endpoint } } else { SourceKind::Device { endpoint } };
            let taken = |id: &str| setup.sources.iter().any(|s| s.kind == kind_of(id.to_owned()));
            if let Some(device) = find_device(&known.name, &known.adapter, &known.hardware, known.twins, render, present, &cables, &taken) {
                log::info!("source {:?}: {} found again under a new id ({} -> {})", setup.sources[index].name, known.name, endpoint, device.id);
                // Every source that was on the old id goes with it.
                let old = kind_of(endpoint.clone());
                for moved in setup.sources.iter_mut().filter(|s| s.kind == old) {
                    moved.kind = kind_of(device.id.clone());
                    moved.known = noted(device);
                }
                changed = true;
            }
        }
        for index in 0..setup.sinks.len() {
            let sink = &setup.sinks[index];
            if sink.awaiting.is_some() {
                continue;
            }
            let SinkKind::Device { endpoint } = sink.kind.clone();
            if let Some(device) = device_here(&endpoint, Flow::Render) {
                let now = noted(device);
                if setup.sinks[index].known != now {
                    setup.sinks[index].known = now;
                    changed = true;
                }
                continue;
            }
            let Some(known) = sink.known.clone() else { continue };
            let taken = |id: &str| setup.sinks.iter().any(|s| s.kind == SinkKind::Device { endpoint: id.to_owned() });
            if let Some(device) = find_device(&known.name, &known.adapter, &known.hardware, known.twins, true, present, &cables, &taken) {
                log::info!("output {:?}: {} found again under a new id ({} -> {})", setup.sinks[index].name, known.name, endpoint, device.id);
                // Every output that was on the old id goes with it.
                let old = SinkKind::Device { endpoint: endpoint.clone() };
                for moved in setup.sinks.iter_mut().filter(|s| s.kind == old) {
                    moved.kind = SinkKind::Device { endpoint: device.id.clone() };
                    moved.known = noted(device);
                }
                changed = true;
            }
        }
    });
    changed
}

// ------------------------------------------------------------ opening ----

/// What to take from a package, and how.
#[derive(Clone, Debug, Default)]
pub struct Choices {
    pub settings: bool,
    /// One for each profile in the package.
    pub profiles: Vec<bool>,
    /// The profiles taken replace the ones here instead of joining them.
    pub replace: bool,
    pub cables: Vec<bool>,
    pub presets: Vec<bool>,
    /// One for each block in the package.
    pub blocks: Vec<bool>,
    /// Keep the keys that come with the profiles, and the one that comes
    /// with the settings (it saves the last minutes).
    pub keys: bool,
    /// Keys the file keeps to LineMix alone (`Hotkey::block`) stay so:
    /// Windows and other programs do not get them. Asked apart, since that
    /// takes keys away from everything else on this computer.
    pub intercept: bool,
    /// For each device the package names, the device here to use.
    pub devices: Vec<Option<String>>,
}

impl Choices {
    /// Take everything, with the devices `propose` found. A package holding
    /// the program's settings is a whole setup being moved: opened where
    /// nothing has been set up yet, its profiles take the place of the empty
    /// one. Anywhere else what comes in joins what is there, unless the user
    /// says otherwise: nothing of theirs goes without their word.
    pub fn all(package: &Package, current: &Config, present: &[DeviceInfo]) -> Self {
        let nothing_here = current.sources.is_empty()
            && current.sinks.is_empty()
            && current.stored_setups().all(|setup| setup.sources.is_empty() && setup.sinks.is_empty());
        let mut choices = Self {
            settings: package.settings.is_some(),
            profiles: vec![true; package.profiles.len()],
            replace: package.settings.is_some() && !package.profiles.is_empty() && nothing_here,
            cables: vec![true; package.cables.len()],
            presets: vec![true; package.presets.len()],
            blocks: vec![true; package.blocks.len()],
            keys: true,
            intercept: false,
            devices: propose(package, present, &current.cables),
        };
        choices.keys = choices.replace || key_clashes(current, package, &choices) == 0;
        // One's own setup being moved keeps its keys as they were.
        choices.intercept = choices.replace;
        choices
    }

    pub fn takes_nothing(&self) -> bool {
        !self.settings
            && !self.profiles.contains(&true)
            && !self.cables.contains(&true)
            && !self.presets.contains(&true)
            && !self.blocks.contains(&true)
    }
}

fn chosen<'a, T>(items: &'a [T], picks: &'a [bool]) -> impl Iterator<Item = &'a T> {
    items.iter().zip(picks).filter(|(_, pick)| **pick).map(|(item, _)| item)
}

/// The effect chains of everything chosen.
fn chosen_chains<'a>(package: &'a Package, choices: &'a Choices) -> impl Iterator<Item = &'a ChainSpec> {
    chosen(&package.profiles, &choices.profiles)
        .flat_map(|p| p.setup.chains().map(|(_, chain)| chain))
        .chain(chosen(&package.cables, &choices.cables).map(|c| &c.fx))
        .chain(chosen(&package.presets, &choices.presets).map(|p| &p.chain))
        .chain(chosen(&package.blocks, &choices.blocks).map(|b| &b.fx))
}

/// Which notes of the package are about devices of something chosen.
pub fn devices_in_use(package: &Package, choices: &Choices) -> Vec<bool> {
    let mut used: HashSet<(&str, bool)> = HashSet::new();
    for profile in chosen(&package.profiles, &choices.profiles) {
        for source in &profile.setup.sources {
            match &source.kind {
                SourceKind::Device { endpoint } => used.insert((endpoint, false)),
                SourceKind::Loopback { endpoint } => used.insert((endpoint, true)),
                SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => false,
            };
        }
        for sink in &profile.setup.sinks {
            let SinkKind::Device { endpoint } = &sink.kind;
            used.insert((endpoint, true));
        }
    }
    if choices.settings
        && let Some(endpoint) = package.settings.as_ref().and_then(|s| s.listen_device.as_deref())
    {
        used.insert((endpoint, true));
    }
    package.devices.iter().map(|note| used.contains(&(note.endpoint.as_str(), note.render))).collect()
}

/// The keys of a setup.
fn setup_keys(setup: &Setup) -> impl Iterator<Item = Combo> + '_ {
    let nodes = setup.sources.iter().map(|s| s.hotkey).chain(setup.sinks.iter().map(|s| s.hotkey));
    let lines = setup.links.iter().map(|l| l.hotkey).chain(setup.blocks.iter().map(|b| b.hotkey));
    let switches = setup.switches.iter().flat_map(|g| [g.next_hotkey, g.prev_hotkey]);
    let pads = pad_keys(setup).map(crate::config::pad_hotkey).map(Some);
    nodes.chain(lines).chain(switches).chain(pads).flatten().map(|hotkey| hotkey.combo)
}

/// The keys of the sounds of the soundboards of a setup.
fn pad_keys(setup: &Setup) -> impl Iterator<Item = linemix_engine::fx::PadKey> + '_ {
    setup.chains().flat_map(|(_, chain)| chain.slots.iter()).flat_map(|slot| match &slot.effect {
        Effect::Soundboard(spec) => spec.pads.as_slice(),
        _ => &[],
    }).filter_map(|pad| pad.key)
}

/// The keys of the sounds of the soundboards of a chain.
fn chain_pad_keys(chain: &ChainSpec) -> impl Iterator<Item = Combo> + '_ {
    chain
        .slots
        .iter()
        .flat_map(|slot| match &slot.effect {
            Effect::Soundboard(spec) => spec.pads.as_slice(),
            _ => &[],
        })
        .filter_map(|pad| pad.key)
        .map(|key| crate::config::pad_hotkey(key).combo)
}

/// Work on every sound of every soundboard in `chain`.
fn each_pad(chain: &mut ChainSpec, mut visit: impl FnMut(&mut linemix_engine::fx::Pad)) {
    for slot in &mut chain.slots {
        if let Effect::Soundboard(spec) = &mut slot.effect {
            spec.pads.iter_mut().for_each(&mut visit);
        }
    }
}

/// How many keys of the chosen profiles and settings are in use here
/// already, for something of the live profile, to switch to a profile or
/// to save the last minutes.
pub fn key_clashes(current: &Config, package: &Package, choices: &Choices) -> usize {
    // The key that saves the last minutes here stays unless the file's
    // settings are taken and have one of their own to put in its place.
    let own_rewind = current.settings.rewind_key.filter(|_| rewind_key(package, choices).is_none());
    let own: HashSet<Combo> = setup_keys(&current.live_setup())
        .chain(current.profiles.iter().filter_map(|p| p.hotkey).chain(own_rewind).map(|h| h.combo))
        .collect();
    let theirs: HashSet<Combo> = chosen(&package.profiles, &choices.profiles)
        .flat_map(|p| setup_keys(&p.setup).chain(p.hotkey.map(|h| h.combo)))
        .chain(chosen(&package.blocks, &choices.blocks).flat_map(|b| chain_pad_keys(&b.fx)))
        .chain(rewind_key(package, choices).map(|h| h.combo))
        .collect();
    theirs.intersection(&own).count()
}

/// The key that saves the last minutes, if the settings of the package have
/// one and are taken: a key like those of the profiles, though it is kept
/// with the settings.
fn rewind_key(package: &Package, choices: &Choices) -> Option<Hotkey> {
    package.settings.as_ref().filter(|_| choices.settings).and_then(|settings| settings.rewind_key)
}

/// The keys of a setup that LineMix keeps to itself.
fn intercepted_keys(setup: &Setup) -> impl Iterator<Item = Combo> + '_ {
    let nodes = setup.sources.iter().map(|s| s.hotkey).chain(setup.sinks.iter().map(|s| s.hotkey));
    let lines = setup.links.iter().map(|l| l.hotkey).chain(setup.blocks.iter().map(|b| b.hotkey));
    let switches = setup.switches.iter().flat_map(|g| [g.next_hotkey, g.prev_hotkey]);
    let pads = pad_keys(setup).map(crate::config::pad_hotkey).map(Some);
    nodes.chain(lines).chain(switches).chain(pads).flatten().filter(|hotkey| hotkey.block).map(|hotkey| hotkey.combo)
}

/// The keys of the chosen profiles and settings that the file keeps to
/// LineMix alone, each once.
pub fn keys_to_intercept(package: &Package, choices: &Choices) -> Vec<Combo> {
    let mut keys: Vec<Combo> = Vec::new();
    for profile in chosen(&package.profiles, &choices.profiles) {
        let own = profile.hotkey.filter(|hotkey| hotkey.block).map(|hotkey| hotkey.combo);
        for combo in intercepted_keys(&profile.setup).chain(own) {
            if !keys.contains(&combo) {
                keys.push(combo);
            }
        }
    }
    if let Some(combo) = rewind_key(package, choices).filter(|hotkey| hotkey.block).map(|hotkey| hotkey.combo)
        && !keys.contains(&combo)
    {
        keys.push(combo);
    }
    keys
}

/// Whether the chosen profiles, blocks and settings have any keys at all.
pub fn has_keys(package: &Package, choices: &Choices) -> bool {
    chosen(&package.profiles, &choices.profiles).any(|p| p.hotkey.is_some() || setup_keys(&p.setup).next().is_some())
        || chosen(&package.blocks, &choices.blocks).any(|b| chain_pad_keys(&b.fx).next().is_some())
        || rewind_key(package, choices).is_some()
}

/// What the chosen things need that is neither on this computer nor in the
/// package: plugins as "Name (file)", other files by their path.
pub fn absent_files(package: &Package, choices: &Choices) -> Vec<String> {
    let mut absent = Vec::new();
    let mut seen = HashSet::new();
    for chain in chosen_chains(package, choices) {
        for (name, path) in plugin_files(chain) {
            // A path off this computer is not even looked at.
            if seen.insert(path.to_lowercase()) && !(is_local_path(path) && Path::new(path).exists()) {
                let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
                absent.push(if name.is_empty() { file.to_owned() } else { format!("{name} ({file})") });
            }
        }
        for path in data_files(chain) {
            let packed = package.files.iter().any(|file| file.path.eq_ignore_ascii_case(path));
            if seen.insert(path.to_lowercase()) && !packed && !(is_local_path(path) && Path::new(path).exists()) {
                absent.push(path.to_owned());
            }
        }
    }
    absent
}

/// Put the files the chosen effects need into `dir`. Returns where each
/// went, by where the package says it was. A file that is already at its
/// old place with the same contents (the package is opened where it was
/// saved) stays there.
pub fn unpack_files(package: &Package, choices: &Choices, dir: &Path) -> HashMap<String, String> {
    let kinds = file_kinds(chosen_chains(package, choices));
    let mut moved = HashMap::new();
    for file in package.files.iter().filter(|file| kinds.contains_key(&file.path.to_lowercase())).take(MAX_FILES) {
        let Some(bytes) = from_base64(&file.data) else { continue };
        let kind = kind_of(&file.path, &kinds);
        // Only a sound for a sound and a JS effect for a JS effect.
        if bytes.len() as u64 > MAX_FILE || !fits(kind, &bytes) {
            continue;
        }
        // Opened where it was saved, the file is there already. Looked at
        // only on a local drive, and only if it is the right size.
        let same_there = is_local_path(&file.path)
            && std::fs::metadata(&file.path).is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
            && std::fs::read(&file.path).is_ok_and(|there| there == bytes);
        if same_there {
            continue;
        }
        if let Some(target) = place_file(dir, &file.path, kind, &bytes) {
            moved.insert(file.path.clone(), target.to_string_lossy().into_owned());
        }
    }
    moved
}

/// Write `bytes` into `dir` under the file name of `original`, or a numbered
/// one if that name is taken by something else. A file with exactly these
/// bytes that is there already is used as it is. The name ends as a file of
/// `kind` should, so that a double click on it never runs anything.
fn place_file(dir: &Path, original: &str, kind: FileKind, bytes: &[u8]) -> Option<PathBuf> {
    // Only the name, and only what may be in a name: never a way out of `dir`.
    let name = original.rsplit(['\\', '/']).next().unwrap_or("");
    let name: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).take(100).collect();
    let name = name.trim_matches(|c: char| c == '.' || c == ' ');
    let name = if name.is_empty() { "file" } else { name };
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, extension.to_lowercase()),
        _ => (name, String::new()),
    };
    let extension = match kind {
        FileKind::Impulse => ".wav".to_owned(),
        FileKind::Script if extension.is_empty() => String::new(),
        FileKind::Script if ["jsfx", "jsfx-inc", "eel", "txt"].contains(&extension.as_str()) => format!(".{extension}"),
        // Anything else (`.js`, `.bat`, `.dll`...) is kept in the name and
        // made harmless after it.
        FileKind::Script => format!(".{extension}.jsfx"),
        // What the sound really is decides; a name that says otherwise is
        // kept in front of it.
        FileKind::Sound => {
            let real = sound_extension(bytes)?;
            if extension == real || (real == "m4a" && ["mp4", "m4a", "aac"].contains(&extension.as_str())) || (real == "ogg" && ["oga", "opus"].contains(&extension.as_str())) {
                format!(".{extension}")
            } else if extension.is_empty() {
                format!(".{real}")
            } else {
                format!(".{extension}.{real}")
            }
        }
    };
    // Names Windows keeps for devices.
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let upper = stem.to_uppercase();
    let numbered_device = (upper.starts_with("COM") || upper.starts_with("LPT")) && upper.len() == 4 && upper.as_bytes()[3].is_ascii_digit();
    let stem = if reserved.contains(&upper.as_str()) || numbered_device { format!("_{stem}") } else { stem.to_owned() };
    std::fs::create_dir_all(dir).ok()?;
    for number in 1..1000 {
        let candidate = if number == 1 { dir.join(format!("{stem}{extension}")) } else { dir.join(format!("{stem} ({number}){extension}")) };
        match std::fs::read(&candidate) {
            Ok(there) if there == bytes => return Some(candidate),
            Ok(_) => continue,
            Err(_) => return std::fs::write(&candidate, bytes).ok().map(|()| candidate),
        }
    }
    None
}

/// What opening a package came to.
pub struct Applied {
    pub config: Config,
    /// The first profile that came in, to show.
    pub first_profile: Option<Id>,
    pub profiles: usize,
    pub cables: usize,
    pub presets: usize,
    pub blocks: usize,
    pub settings: bool,
}

/// The configuration that results from taking what `choices` says out of
/// `package` into `current`. `moved` is where the package's files went
/// (`unpack_files`).
pub fn apply(current: &Config, package: &Package, choices: &Choices, moved: &HashMap<String, String>) -> Applied {
    let mut config = current.clone();
    let trusted = trusted_plugins(current);
    let chosen_device: HashMap<(&str, bool), (Option<&str>, &DeviceNote)> = package
        .devices
        .iter()
        .enumerate()
        .map(|(index, note)| ((note.endpoint.as_str(), note.render), (choices.devices.get(index).and_then(|c| c.as_deref()), note)))
        .collect();

    // ---- Profiles: their devices, files and keys first. ----
    let mut incoming: Vec<SharedProfile> = chosen(&package.profiles, &choices.profiles).cloned().collect();
    for profile in &mut incoming {
        remap_devices(&mut profile.setup, &chosen_device);
        for chain in profile.setup.chains_mut() {
            move_files(chain, moved);
            guard_chain(chain, &trusted);
        }
        let setup = &mut profile.setup;
        setup.sources.iter_mut().for_each(|s| s.gain = safe_gain(s.gain));
        setup.sinks.iter_mut().for_each(|s| s.gain = safe_gain(s.gain));
        setup.links.iter_mut().for_each(|l| l.gain = safe_gain(l.gain));
        if !choices.keys {
            profile.hotkey = None;
            strip_keys(&mut profile.setup);
        } else if !choices.intercept {
            // The keys work, but take no key away from Windows and the
            // user's programs unless the user said so.
            unblock_keys(&mut profile.setup);
            if let Some(hotkey) = &mut profile.hotkey {
                hotkey.block = false;
            }
        }
    }

    // ---- Then numbers of their own. A device already here keeps the
    // number it has here, so that it is one device in every profile. ----
    let own_sources: Vec<(SourceKind, Id)> =
        config.sources.iter().chain(config.stored_setups().flat_map(|s| &s.sources)).map(|s| (s.kind.clone(), s.id)).collect();
    let own_sinks: Vec<(SinkKind, Id)> =
        config.sinks.iter().chain(config.stored_setups().flat_map(|s| &s.sinks)).map(|s| (s.kind.clone(), s.id)).collect();
    let mut ids: HashMap<Id, Id> = HashMap::new();
    let mut given: HashSet<Id> = HashSet::new();
    for profile in &incoming {
        let setup = &profile.setup;
        for source in &setup.sources {
            if let std::collections::hash_map::Entry::Vacant(place) = ids.entry(source.id) {
                let known = own_sources.iter().find(|(kind, id)| *kind == source.kind && !given.contains(id)).map(|(_, id)| *id);
                let id = known.unwrap_or_else(|| config.allocate_id());
                given.insert(id);
                place.insert(id);
            }
        }
        for sink in &setup.sinks {
            if let std::collections::hash_map::Entry::Vacant(place) = ids.entry(sink.id) {
                let known = own_sinks.iter().find(|(kind, id)| *kind == sink.kind && !given.contains(id)).map(|(_, id)| *id);
                let id = known.unwrap_or_else(|| config.allocate_id());
                given.insert(id);
                place.insert(id);
            }
        }
        let others = setup.blocks.iter().map(|b| b.id).chain(setup.links.iter().map(|l| l.id)).chain(setup.switches.iter().map(|g| g.id));
        for id in others {
            ids.entry(id).or_insert_with(|| config.allocate_id());
        }
    }

    // The output whose last minutes are kept is named by its number, and
    // the outputs that come have new ones.
    let rewind_sink = package
        .settings
        .as_ref()
        .and_then(|settings| settings.rewind_sink)
        .filter(|id| incoming.iter().any(|profile| profile.setup.sinks.iter().any(|sink| sink.id == *id)))
        .and_then(|id| ids.get(&id).copied());

    let replace = choices.replace && !incoming.is_empty();
    if replace {
        config.sources.clear();
        config.sinks.clear();
        config.blocks.clear();
        config.links.clear();
        config.switches.clear();
        config.profiles.clear();
        config.active_profile = 0;
    }
    let mut first_profile = None;
    let profiles = incoming.len();
    for profile in incoming {
        let mut setup = profile.setup;
        renumber(&mut setup, &ids);
        let mut setup = config.with_own_plugins(setup);
        for chain in setup.chains_mut() {
            own_pads(chain, &mut config);
        }
        let id = config.allocate_id();
        let taken: Vec<&str> = config.profiles.iter().map(|p| p.name.as_str()).collect();
        let name = free_name(&profile.name, &taken);
        config.profiles.push(Profile { id, name, hotkey: profile.hotkey, setup: Some(setup) });
        first_profile.get_or_insert(id);
    }
    if replace && let Some(first) = first_profile {
        // The first one that came is live from now on.
        let mut setup = config.profiles.iter_mut().find(|p| p.id == first).and_then(|p| p.setup.take()).unwrap_or_default();
        config.swap_setup(&mut setup);
        config.active_profile = first;
    }

    // ---- Cables: one of the same name here is the same cable. ----
    let mut cables = 0;
    for cable in chosen(&package.cables, &choices.cables) {
        let mut fx = cable.fx.clone();
        move_files(&mut fx, moved);
        guard_chain(&mut fx, &trusted);
        rekey(&mut fx, &ids);
        own_plugins(&mut fx, &mut config);
        if let Some(own) = config.cables.iter_mut().find(|own| own.name == cable.name) {
            // Joining what is here, the cable here stays as its owner set
            // it up; a whole setup being moved brings its own. Never its
            // default roles: which device is a default is a fact of one
            // Windows (see `config::Cable::default_roles`), and the cable
            // here keeps what it is in this one.
            if replace {
                own.quality = cable.quality;
                own.fx = fx;
                own.enabled = cable.enabled;
                cables += 1;
            }
        } else if config.cables.len() < MAX_CABLES
            && let Some(id) = (1..).find(|id| !config.cables.iter().any(|c| c.id == *id))
        {
            config.cables.push(Cable {
                id,
                name: cable.name.clone(),
                quality: cable.quality,
                enabled: cable.enabled,
                // Never a default device here: what it was on the computer
                // the file came from says nothing of this one (a cable
                // brought that way kept a role Windows had given it here,
                // and a call was played into it).
                default_roles: 0,
                fx,
            });
            cables += 1;
        }
    }

    // ---- Presets: one that is here already, sound for sound, is not
    // taken twice. ----
    let mut presets = 0;
    for preset in chosen(&package.presets, &choices.presets) {
        let mut chain = preset.chain.clone();
        move_files(&mut chain, moved);
        guard_chain(&mut chain, &trusted);
        rekey(&mut chain, &ids);
        // Under its own name or the numbered one it was given last time.
        let numbered = format!("{} (", preset.name.trim());
        let same_name = |own: &str| own == preset.name.trim() || own.starts_with(&numbered);
        if config.presets.iter().any(|own| same_name(&own.name) && same_sound(&own.chain, &chain)) {
            continue;
        }
        if config.presets.len() >= MAX_PRESETS || preset.name.trim().is_empty() {
            continue;
        }
        own_plugins(&mut chain, &mut config);
        let taken: Vec<&str> = config.presets.iter().map(|p| p.name.as_str()).collect();
        let name = free_name(preset.name.trim(), &taken);
        config.presets.push(FxPreset { name, chain });
        presets += 1;
    }

    // ---- Blocks on their own: into the live profile, connected to
    // nothing, since what feeds them and where they go is this computer's
    // business. Keys of their sounds stay, but take no key away from
    // anybody: that is asked of whole setups only. ----
    let mut blocks = 0;
    for block in chosen(&package.blocks, &choices.blocks) {
        if config.blocks.len() >= MAX_NODES {
            break;
        }
        let mut fx = block.fx.clone();
        move_files(&mut fx, moved);
        guard_chain(&mut fx, &trusted);
        rekey(&mut fx, &ids);
        own_plugins(&mut fx, &mut config);
        own_pads(&mut fx, &mut config);
        each_pad(&mut fx, |pad| {
            if !choices.keys {
                pad.key = None;
            } else if let Some(key) = &mut pad.key {
                key.block = false;
            }
        });
        let id = config.allocate_id();
        let taken: Vec<&str> = config.blocks.iter().map(|b| b.name.as_str()).collect();
        let name = free_name(block.name.trim(), &taken);
        config.blocks.push(crate::config::Block { id, name, source: None, enabled: true, hotkey: None, fx });
        blocks += 1;
    }

    // ---- The program's settings. ----
    let settings = choices.settings && package.settings.is_some();
    if settings && let Some(theirs) = &package.settings {
        // Starting with Windows is set in Windows, on each computer apart.
        let autostart = config.settings.autostart;
        config.settings = theirs.clone();
        config.settings.autostart = autostart;
        config.settings.latency_ms = theirs.latency_ms.clamp(linemix_engine::MIN_LATENCY_MS, linemix_engine::MAX_LATENCY_MS);
        config.settings.listen_gain = safe_gain(theirs.listen_gain);
        config.settings.listen_device = theirs
            .listen_device
            .as_deref()
            .and_then(|endpoint| chosen_device.get(&(endpoint, true)))
            .and_then(|(here, _)| here.map(str::to_owned));
        // The sounds of the keys are files like those of the effects: one
        // anywhere but on a local drive is never opened.
        config.settings.cue_on_file = theirs.cue_on_file.clone().filter(|path| is_local_path(path));
        config.settings.cue_off_file = theirs.cue_off_file.clone().filter(|path| is_local_path(path));
        // Whose last minutes are kept: with a whole setup moved, the same
        // output, under the number it has now. Otherwise the number in the
        // file names nothing here, or some other output; the choice made
        // here is about the outputs here, and stays.
        config.settings.rewind_sink = if replace { rewind_sink } else { current.settings.rewind_sink };
        // The key that saves them is a key from a file like any other: it
        // comes only with the keys, and takes no key away from Windows and
        // the user's programs unless the user said so. Otherwise the key
        // set here stays.
        config.settings.rewind_key = match theirs.rewind_key {
            Some(hotkey) if choices.keys => Some(Hotkey { block: hotkey.block && choices.intercept, ..hotkey }),
            _ => current.settings.rewind_key,
        };
    }

    config.repair();
    Applied { config, first_profile, profiles, cables, presets, blocks, settings }
}

/// Point every source and output of `setup` at the device chosen for it
/// here. One with no device here keeps what it had and is marked as waiting.
fn remap_devices(setup: &mut Setup, chosen: &HashMap<(&str, bool), (Option<&str>, &DeviceNote)>) {
    let awaited = |note: &DeviceNote| Some(Awaited { name: note.name.clone(), adapter: note.adapter.clone(), hardware: String::new(), twins: false });
    let mut seen: HashSet<SourceKind> = HashSet::new();
    for source in &mut setup.sources {
        // What a device was where the file was saved says nothing of the
        // devices here: each is noted anew once it is seen.
        source.known = None;
        let (before, render) = match &source.kind {
            SourceKind::Device { endpoint } => (endpoint.clone(), false),
            SourceKind::Loopback { endpoint } => (endpoint.clone(), true),
            SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => continue,
        };
        let kind_of = |endpoint: String| if render { SourceKind::Loopback { endpoint } } else { SourceKind::Device { endpoint } };
        let Some((here, note)) = chosen.get(&(before.as_str(), render)) else { continue };
        // Two sources cannot be one device: the second one waits.
        match here.map(|here| kind_of(here.to_owned())).filter(|kind| !seen.contains(kind)) {
            Some(kind) => {
                source.kind = kind;
                source.awaiting = None;
            }
            None => source.awaiting = awaited(note),
        }
        seen.insert(source.kind.clone());
    }
    let mut seen: HashSet<SinkKind> = HashSet::new();
    for sink in &mut setup.sinks {
        sink.known = None;
        let SinkKind::Device { endpoint: before } = sink.kind.clone();
        let Some((here, note)) = chosen.get(&(before.as_str(), true)) else { continue };
        match here.map(|here| SinkKind::Device { endpoint: here.to_owned() }).filter(|kind| !seen.contains(kind)) {
            Some(kind) => {
                sink.kind = kind;
                sink.awaiting = None;
            }
            None => sink.awaiting = awaited(note),
        }
        seen.insert(sink.kind.clone());
    }
}

/// Point the effects of `chain` at where their files are now.
fn move_files(chain: &mut ChainSpec, moved: &HashMap<String, String>) {
    for slot in &mut chain.slots {
        let path = match &mut slot.effect {
            Effect::Convolve(spec) => &mut spec.path,
            Effect::Script(spec) => &mut spec.path,
            Effect::Soundboard(spec) => {
                for pad in &mut spec.pads {
                    if let Some(now) = moved.get(pad.path.as_str()) {
                        pad.path = now.clone();
                    }
                }
                continue;
            }
            _ => continue,
        };
        if let Some(now) = moved.get(path.as_str()) {
            *path = now.clone();
        }
    }
}

/// Keep the keys of `setup` from being taken away from everybody else.
fn unblock_keys(setup: &mut Setup) {
    let hotkeys = setup
        .sources
        .iter_mut()
        .map(|s| &mut s.hotkey)
        .chain(setup.sinks.iter_mut().map(|s| &mut s.hotkey))
        .chain(setup.links.iter_mut().map(|l| &mut l.hotkey))
        .chain(setup.blocks.iter_mut().map(|b| &mut b.hotkey))
        .chain(setup.switches.iter_mut().flat_map(|g| [&mut g.next_hotkey, &mut g.prev_hotkey]));
    for hotkey in hotkeys.flatten() {
        hotkey.block = false;
    }
    for chain in setup.chains_mut() {
        each_pad(chain, |pad| {
            if let Some(key) = &mut pad.key {
                key.block = false;
            }
        });
    }
}

fn strip_keys(setup: &mut Setup) {
    setup.sources.iter_mut().for_each(|s| s.hotkey = None);
    setup.sinks.iter_mut().for_each(|s| s.hotkey = None);
    setup.links.iter_mut().for_each(|l| l.hotkey = None);
    setup.blocks.iter_mut().for_each(|b| b.hotkey = None);
    for group in &mut setup.switches {
        group.next_hotkey = None;
        group.prev_hotkey = None;
    }
    for chain in setup.chains_mut() {
        each_pad(chain, |pad| pad.key = None);
    }
}

/// Give everything in `setup` the number `ids` has for it.
fn renumber(setup: &mut Setup, ids: &HashMap<Id, Id>) {
    let new = |id: Id| ids.get(&id).copied().unwrap_or(id);
    setup.sources.iter_mut().for_each(|s| s.id = new(s.id));
    setup.sinks.iter_mut().for_each(|s| s.id = new(s.id));
    for block in &mut setup.blocks {
        block.id = new(block.id);
        block.source = block.source.map(new);
    }
    for link in &mut setup.links {
        link.id = new(link.id);
        link.source = new(link.source);
        link.sink = new(link.sink);
    }
    for group in &mut setup.switches {
        group.id = new(group.id);
        group.members.iter_mut().for_each(|member| *member = new(*member));
        group.active = group.active.map(new);
    }
    for chain in setup.chains_mut() {
        rekey(chain, ids);
    }
}

/// Make the gates and compressors of `chain` that follow another source
/// follow the one it is now; one whose source did not come along follows
/// its own line.
fn rekey(chain: &mut ChainSpec, ids: &HashMap<Id, Id>) {
    for slot in &mut chain.slots {
        let key = match &mut slot.effect {
            Effect::Gate(spec) => &mut spec.key,
            Effect::Compressor(spec) => &mut spec.key,
            _ => continue,
        };
        *key = key.and_then(|id| ids.get(&id).copied());
    }
}

/// Make every plugin in `chain` an instance of its own.
fn own_plugins(chain: &mut ChainSpec, config: &mut Config) {
    for slot in &mut chain.slots {
        if let Effect::Plugin(spec) = &mut slot.effect {
            spec.instance = config.allocate_id();
        }
    }
    own_pads(chain, config);
}

/// Give every sound of every soundboard in `chain` a number of its own here:
/// the numbers it had where it came from may mean something else here.
fn own_pads(chain: &mut ChainSpec, config: &mut Config) {
    each_pad(chain, |pad| pad.id = config.allocate_id());
}

/// Whether two chains are the same but for which instances their plugins are.
fn same_sound(a: &ChainSpec, b: &ChainSpec) -> bool {
    let plain = |chain: &ChainSpec| {
        let mut chain = chain.clone();
        for slot in &mut chain.slots {
            match &mut slot.effect {
                Effect::Plugin(spec) => spec.instance = 0,
                Effect::Soundboard(spec) => spec.pads.iter_mut().for_each(|pad| pad.id = 0),
                _ => {}
            }
        }
        chain
    };
    plain(a) == plain(b)
}

/// `name`, or `name (2)`, `name (3)`... if it is among `taken`.
fn free_name(name: &str, taken: &[&str]) -> String {
    if !taken.contains(&name) {
        return name.to_owned();
    }
    (2..).map(|number| format!("{name} ({number})")).find(|candidate| !taken.contains(&candidate.as_str())).unwrap_or_else(|| name.to_owned())
}

/// A name for the file a package is saved as: what it is called, or what is
/// in it, without anything Windows refuses in a file name.
pub fn file_name(title: &str, fallback: &str) -> String {
    let wanted = if title.trim().is_empty() { fallback } else { title.trim() };
    let clean: String = wanted.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { ' ' } else { c }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = clean.trim_matches('.');
    let clean: String = clean.chars().take(80).collect();
    format!("{}.{EXTENSION}", if clean.is_empty() { "LineMix" } else { &clean })
}

// ------------------------------------------------------------- Base64 ----

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn to_base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = (chunk[0] as u32) << 16 | (chunk.get(1).copied().unwrap_or(0) as u32) << 8 | chunk.get(2).copied().unwrap_or(0) as u32;
        for place in 0..4 {
            if place <= chunk.len() {
                text.push(ALPHABET[(word >> (18 - 6 * place) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

pub(crate) fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut word, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        word = word << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((word >> bits) as u8);
            word &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Block, Link, Sink, Source, SwitchGroup};
    use linemix_engine::fx::GateSpec;
    use linemix_engine::{FormFactor, Slot};

    fn device(id: &str, render: bool, description: &str, adapter: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            flow: if render { Flow::Render } else { Flow::Capture },
            name: format!("{description} ({adapter})"),
            description: description.into(),
            adapter: adapter.into(),
            form: FormFactor::Other,
            hardware: format!("hw-{id}"),
            is_default: false,
        }
    }

    fn source(id: Id, kind: SourceKind, name: &str) -> Source {
        Source {
            id,
            kind,
            name: name.into(),
            fallback: false,
            fallback_to: None,
            awaiting: None,
            known: None,
            gain: 1.0,
            muted: false,
            channels: Default::default(),
            pair: 0,
            hotkey: None,
            fx: Default::default(),
            sound: Default::default(),
            legacy_eq: Default::default(),
        }
    }

    fn sink(id: Id, endpoint: &str, name: &str) -> Sink {
        Sink {
            id,
            kind: SinkKind::Device { endpoint: endpoint.into() },
            name: name.into(),
            fallback: false,
            fallback_to: None,
            awaiting: None,
            known: None,
            gain: 1.0,
            muted: false,
            color: 0,
            hotkey: None,
            fx: Default::default(),
            legacy_eq: Default::default(),
        }
    }

    fn link(id: Id, source: Id, sink: Id) -> Link {
        Link { id, source, sink, gain: 1.0, muted: false, hotkey: None, fx: Default::default(), legacy_eq: Default::default() }
    }

    fn key(code: u16) -> Option<Hotkey> {
        Some(Hotkey { combo: Combo { key: code, ..Combo::default() }, mode: Default::default(), block: false, cue: false })
    }

    /// The desktop: a microphone into a voice block into a stream cable and
    /// straight into the headphones, a game into the headphones.
    fn desktop() -> (Config, Vec<DeviceInfo>) {
        let present = vec![
            device("mic-pc", false, "Микрофон", "Fifine"),
            device("phones-pc", true, "Наушники", "Realtek"),
            device("cable-in-pc", true, "Speakers", "Стрим"),
            device("cable-out-pc", false, "Microphone", "Стрим"),
        ];
        let mut config = Config::default();
        config.sources.push(source(1, SourceKind::Device { endpoint: "mic-pc".into() }, "Fifine"));
        config.sources.push(source(2, SourceKind::App { exe_path: r"C:\Games\game.exe".into() }, "Игра"));
        config.sinks.push(sink(3, "phones-pc", "Realtek"));
        config.sinks.push(sink(4, "cable-in-pc", "Стрим"));
        let gate = GateSpec { key: Some(2), ..GateSpec::default() };
        let mut block = Block { id: 5, name: "Голос".into(), source: Some(1), enabled: true, hotkey: key(0x7C), fx: Default::default() };
        block.fx.slots.push(Slot { id: 1, enabled: true, effect: Effect::Gate(gate), key_id: 0, key: None, key_mode: Default::default() });
        config.blocks.push(block);
        config.links.push(link(6, 5, 4));
        config.links.push(link(7, 1, 3));
        config.links.push(link(8, 2, 3));
        config.switches.push(SwitchGroup { id: 9, name: "Голоса".into(), members: vec![5], active: Some(5), next_hotkey: key(0x7D), prev_hotkey: None });
        config.cables.push(Cable { id: 1, name: "Стрим".into(), quality: Default::default(), enabled: true, default_roles: 0, fx: Default::default() });
        config.presets.push(FxPreset { name: "Радио".into(), chain: config.blocks[0].fx.clone() });
        config.settings.listen_device = Some("phones-pc".into());
        config.settings.latency_ms = 20;
        config.next_id = 20;
        config.repair();
        (config, present)
    }

    fn round_trip(package: &Package) -> Package {
        parse(&serde_json::to_vec(package).unwrap()).unwrap()
    }

    #[test]
    fn base64_goes_there_and_back() {
        for length in 0..40usize {
            let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(from_base64(&to_base64(&bytes)).unwrap(), bytes);
        }
        assert_eq!(to_base64(b"Man"), "TWFu");
        assert_eq!(to_base64(b"Ma"), "TWE=");
        assert_eq!(to_base64(b"M"), "TQ==");
        assert!(from_base64("TW@u").is_none());
    }

    #[test]
    fn a_package_says_what_its_devices_were_called() {
        let (config, present) = desktop();
        let (package, left_out) = build(&config, &Selection::all(&config), &present);
        assert!(left_out.is_empty());
        let package = round_trip(&package);
        assert_eq!(package.profiles.len(), 1);
        assert_eq!(package.cables.len(), 1);
        assert_eq!(package.presets.len(), 1);
        assert!(package.settings.is_some());
        let names: Vec<(&str, bool)> = package.devices.iter().map(|d| (d.name.as_str(), d.render)).collect();
        assert_eq!(names, [("Микрофон (Fifine)", false), ("Наушники (Realtek)", true), ("Speakers (Стрим)", true)]);
    }

    #[test]
    fn only_what_was_chosen_goes_in() {
        let (config, present) = desktop();
        let selection = Selection { presets: vec![0], ..Selection::default() };
        let (package, _) = build(&config, &selection, &present);
        assert!(package.settings.is_none() && package.profiles.is_empty() && package.cables.is_empty() && package.devices.is_empty());
        assert_eq!(package.presets[0].name, "Радио");
    }

    #[test]
    fn opened_where_it_was_saved_everything_is_found() {
        let (config, present) = desktop();
        let (package, _) = build(&config, &Selection::all(&config), &present);
        let mut choices = Choices::all(&package, &config, &present);
        assert!(choices.devices.iter().all(Option::is_some));
        // Something is set up here: nothing is replaced unless asked.
        assert!(!choices.replace);
        choices.replace = true;
        let applied = apply(&config, &package, &choices, &HashMap::new());
        let after = applied.config;
        assert_eq!(after.profiles.len(), 1);
        assert_eq!(after.sources.len(), 2);
        assert!(after.sources.iter().chain(&[]).all(|s| s.awaiting.is_none()));
        // The same devices keep the numbers they had.
        assert_eq!(after.sources[0].id, config.sources[0].id);
        assert_eq!(after.sinks[1].id, config.sinks[1].id);
        // The cable is the one that was here, not a second one.
        assert_eq!(after.cables.len(), 1);
        // The preset was here already.
        assert_eq!(after.presets.len(), 1);
        assert_eq!(applied.presets, 0);
    }

    #[test]
    fn a_cables_default_roles_never_go_to_another_computer() {
        let (mut config, present) = desktop();
        // The cable is the communications playback device on this computer.
        config.cables[0].default_roles = 4;
        let (package, _) = build(&config, &Selection::all(&config), &present);
        let package = round_trip(&package);
        // Opened where nothing is set up: the whole setup moves.
        let empty = Config::default();
        let choices = Choices::all(&package, &empty, &[]);
        assert!(choices.replace);
        let after = apply(&empty, &package, &choices, &HashMap::new()).config;
        assert_eq!(after.cables.len(), 1);
        assert_eq!(after.cables[0].default_roles, 0);
        // Joined to what is here: a new cable comes without roles either.
        let mut here = Config::default();
        here.cables.push(Cable { id: 1, name: "Другой".into(), quality: Default::default(), enabled: true, default_roles: 1, fx: Default::default() });
        let mut choices = Choices::all(&package, &here, &[]);
        choices.replace = false;
        let after = apply(&here, &package, &choices, &HashMap::new()).config;
        let came = after.cables.iter().find(|cable| cable.name == "Стрим").unwrap();
        assert_eq!(came.default_roles, 0);
        assert_eq!(after.cables.iter().find(|cable| cable.name == "Другой").unwrap().default_roles, 1);
        // A cable of the same name here, the whole setup replaced: it keeps
        // what it is in this Windows.
        let mut here = Config::default();
        here.cables.push(Cable { id: 1, name: "Стрим".into(), quality: Default::default(), enabled: false, default_roles: 8, fx: Default::default() });
        let mut choices = Choices::all(&package, &here, &[]);
        choices.replace = true;
        let after = apply(&here, &package, &choices, &HashMap::new()).config;
        assert_eq!(after.cables.len(), 1);
        assert!(after.cables[0].enabled);
        assert_eq!(after.cables[0].default_roles, 8);
    }

    #[test]
    fn on_another_computer_devices_are_found_by_name_and_the_rest_wait() {
        let (config, present) = desktop();
        let (package, _) = build(&config, &Selection::all(&config), &present);
        let package = round_trip(&package);
        // The laptop: the same headphones under another id, no such
        // microphone, the cable not plugged in yet.
        let laptop = vec![device("phones-laptop", true, "Наушники", "Realtek"), device("mic-laptop", false, "Микрофон", "Встроенный")];
        let empty = Config::default();
        let choices = Choices::all(&package, &empty, &laptop);
        // Nothing is set up here yet: the setup that comes takes its place.
        assert!(choices.replace && choices.keys);
        assert_eq!(choices.devices, [None, Some("phones-laptop".to_owned()), None]);
        let mut after = apply(&empty, &package, &choices, &HashMap::new()).config;

        assert_eq!(after.profiles.len(), 1);
        assert_eq!(after.profiles[0].name, config.profiles[0].name);
        let mic = &after.sources[0];
        assert_eq!(mic.awaiting, Some(Awaited { name: "Микрофон (Fifine)".into(), adapter: "Fifine".into(), hardware: String::new(), twins: false }));
        assert_eq!(after.sinks[0].kind, SinkKind::Device { endpoint: "phones-laptop".into() });
        assert!(after.sinks[0].awaiting.is_none());
        assert!(after.sinks[1].awaiting.is_some());
        // Everything is still connected as it was.
        assert_eq!(after.links.len(), 3);
        let block = &after.blocks[0];
        assert_eq!(block.source, Some(mic.id));
        assert!(after.links.iter().any(|l| l.source == block.id && l.sink == after.sinks[1].id));
        assert_eq!(after.switches[0].members, [block.id]);
        // The gate still follows the game.
        let Effect::Gate(gate) = &block.fx.slots[0].effect else { panic!() };
        assert_eq!(gate.key, Some(after.sources[1].id));
        // Keys, settings, cable and preset came along.
        assert!(block.hotkey.is_some());
        assert_eq!(after.settings.latency_ms, 20);
        assert_eq!(after.settings.listen_device.as_deref(), Some("phones-laptop"));
        assert_eq!(after.cables[0].name, "Стрим");
        assert_eq!(after.presets.len(), 1);

        // The cable arrives: its device is taken, whatever it is called here.
        let mut later = laptop.clone();
        later.push(device("cable-in-laptop", true, "Динамики", "Стрим"));
        assert!(adopt_awaited(&mut after, &later));
        assert_eq!(after.sinks[1].kind, SinkKind::Device { endpoint: "cable-in-laptop".into() });
        assert!(after.sinks[1].awaiting.is_none());
        // The microphone still waits; nothing else changes.
        assert!(after.sources[0].awaiting.is_some());
        assert!(!adopt_awaited(&mut after, &later));
    }

    #[test]
    fn two_microphones_of_one_model_are_told_apart_by_their_hardware() {
        // Two of the same model, in two ports: the same name.
        let mut config = Config::default();
        config.sources.push(source(1, SourceKind::Device { endpoint: "left-old".into() }, "Левый"));
        config.sources.push(source(2, SourceKind::Device { endpoint: "right-old".into() }, "Правый"));
        let twin = |id: &str, hardware: &str| {
            let mut d = device(id, false, "Microphone", "FIFINE 683 Microphone");
            d.hardware = hardware.into();
            d
        };
        assert!(follow_devices(&mut config, &[twin("left-old", "USB\\port-1"), twin("right-old", "USB\\port-2")]));
        // New ids, listed the other way round, one of them numbered.
        let mut right = twin("right-new", "USB\\port-2");
        right.name = "Microphone (2- FIFINE 683 Microphone)".into();
        assert!(follow_devices(&mut config, &[right, twin("left-new", "USB\\port-1")]));
        assert_eq!(config.sources[0].kind, SourceKind::Device { endpoint: "left-new".into() });
        assert_eq!(config.sources[1].kind, SourceKind::Device { endpoint: "right-new".into() });
        // Both moved to other ports as well: no telling which is which, so
        // neither is guessed; each card asks.
        let mut config_after = config.clone();
        assert!(!follow_devices(&mut config_after, &[twin("a", "USB\\port-3"), twin("b", "USB\\port-4")]));
        assert_eq!(config_after.sources[0].kind, config.sources[0].kind);
        // One of them alone in another port: no telling which of the two it
        // is, so it is not guessed either.
        let mut alone = config.clone();
        assert!(!follow_devices(&mut alone, &[twin("c", "USB\\port-9")]));
        assert_eq!(alone.sources[0].kind, config.sources[0].kind);
        // One of the two unplugged for a while, the other never in use:
        // the one in use is not swapped for its twin.
        let mut one = Config::default();
        one.sources.push(source(1, SourceKind::Device { endpoint: "mine".into() }, "Мой"));
        assert!(follow_devices(&mut one, &[twin("mine", "USB\\port-1"), twin("spare", "USB\\port-2")]));
        assert!(one.sources[0].known.as_ref().unwrap().twins);
        assert!(!follow_devices(&mut one, &[twin("spare", "USB\\port-2")]));
        assert_eq!(one.sources[0].kind, SourceKind::Device { endpoint: "mine".into() });
        // A microphone that never had a twin, moved to another port, is
        // followed.
        let mut single = Config::default();
        single.sources.push(source(1, SourceKind::Device { endpoint: "only".into() }, "Один"));
        assert!(follow_devices(&mut single, &[twin("only", "USB\\port-1")]));
        assert!(follow_devices(&mut single, &[twin("moved", "USB\\port-7")]));
        assert_eq!(single.sources[0].kind, SourceKind::Device { endpoint: "moved".into() });
    }

    #[test]
    fn a_device_windows_gives_a_new_id_is_found_again_by_its_name() {
        // An update reinstalls the sound drivers: the microphone, the cable
        // and the headphones all come back under ids never seen before.
        let mut config = Config::default();
        config.sources.push(source(1, SourceKind::Device { endpoint: "mic-old".into() }, "Микрофон"));
        config.sources.push(source(2, SourceKind::Device { endpoint: "mic-old".into() }, "Микрофон для записи"));
        config.sources.push(source(3, SourceKind::Loopback { endpoint: "phones-old".into() }, "Что играет"));
        config.sinks.push(sink(4, "cable-old", "ОСНОВА"));
        config.sinks.push(sink(5, "phones-old", "Наушники"));
        let before = vec![
            device("mic-old", false, "Микрофон", "FIFINE 683 Microphone"),
            device("cable-old", true, "Speakers", "ОСНОВА"),
            device("phones-old", true, "Наушники", "Realtek"),
        ];
        // Seen once while they are here: their names are noted.
        assert!(follow_devices(&mut config, &before));
        assert_eq!(config.sources[0].known, Some(Awaited { name: "Микрофон (FIFINE 683 Microphone)".into(), adapter: "FIFINE 683 Microphone".into(), hardware: "hw-mic-old".into(), twins: false }));
        assert!(!follow_devices(&mut config, &before), "nothing new: nothing changes");
        // Windows numbers the microphone now: its old self is still about.
        let mut mic = device("mic-new", false, "Микрофон", "2- FIFINE 683 Microphone");
        mic.hardware = "hw-mic-old".into();
        let after = vec![
            mic,
            device("cable-new", true, "Speakers", "ОСНОВА"),
            device("phones-new", true, "Наушники", "Realtek"),
            device("other", false, "Микрофон", "Logi C270 HD WebCam"),
        ];
        assert!(follow_devices(&mut config, &after));
        assert_eq!(config.sources[0].kind, SourceKind::Device { endpoint: "mic-new".into() });
        assert_eq!(config.sources[0].known.as_ref().unwrap().adapter, "2- FIFINE 683 Microphone");
        assert_eq!(config.sources[1].kind, SourceKind::Device { endpoint: "mic-new".into() });
        assert_eq!(config.sources[2].kind, SourceKind::Loopback { endpoint: "phones-new".into() });
        assert_eq!(config.sinks[0].kind, SinkKind::Device { endpoint: "cable-new".into() });
        assert_eq!(config.sinks[1].kind, SinkKind::Device { endpoint: "phones-new".into() });
        assert!(!follow_devices(&mut config, &after));
        // Gone with nothing of its name here: it stays as it was, waiting.
        let unplugged = vec![device("phones-new", true, "Наушники", "Realtek")];
        assert!(!follow_devices(&mut config, &unplugged));
        assert_eq!(config.sources[0].kind, SourceKind::Device { endpoint: "mic-new".into() });
    }

    #[test]
    fn a_profile_given_to_somebody_joins_theirs_under_numbers_of_its_own() {
        let (config, present) = desktop();
        let selection = Selection { profiles: vec![config.active_profile], ..Selection::default() };
        let (package, _) = build(&config, &selection, &present);
        // The friend has a setup of their own, with the same numbers in use
        // and a key that clashes.
        let friend_devices = vec![device("mic-friend", false, "Микрофон", "Fifine"), device("phones-friend", true, "Headphones", "Arctis")];
        let mut friend = Config::default();
        friend.sources.push(source(1, SourceKind::Device { endpoint: "mic-friend".into() }, "Мой микрофон"));
        friend.sinks.push(sink(5, "phones-friend", "Arctis"));
        friend.links.push(link(6, 1, 5));
        friend.sources[0].hotkey = key(0x7C);
        friend.next_id = 7;
        friend.repair();
        let live_before = serde_json::to_string(&friend.live_setup()).unwrap();

        let mut choices = Choices::all(&package, &friend, &friend_devices);
        assert!(!choices.replace);
        assert_eq!(key_clashes(&friend, &package, &choices), 1);
        assert!(!choices.keys);
        // The microphone was found by name; the headphones are chosen by hand.
        assert_eq!(choices.devices[0].as_deref(), Some("mic-friend"));
        choices.devices[1] = Some("phones-friend".into());
        let applied = apply(&friend, &package, &choices, &HashMap::new());
        let after = applied.config;

        // Their own profile is as it was, and still live.
        assert_eq!(serde_json::to_string(&after.live_setup()).unwrap(), live_before);
        assert_eq!(after.profiles.len(), 2);
        let came = after.profiles.iter().find(|p| Some(p.id) == applied.first_profile).unwrap();
        assert_eq!(came.name, format!("{} (2)", config.profiles[0].name));
        let setup = came.setup.as_ref().unwrap();
        // The same microphone is the same source in both profiles.
        assert_eq!(setup.sources[0].id, 1);
        assert_eq!(setup.sinks[0].id, 5);
        // Nothing else shares a number with what was there.
        let theirs = [1, 5, 6];
        let fresh = setup.blocks.iter().map(|b| b.id).chain(setup.links.iter().map(|l| l.id)).chain(setup.switches.iter().map(|g| g.id));
        assert!(fresh.clone().all(|id| !theirs.contains(&id)));
        assert_eq!(fresh.collect::<HashSet<_>>().len(), 5);
        // No keys were taken.
        assert!(setup_keys(setup).next().is_none());
        // Written and read back, it is the same: nothing needed repairing.
        let mut again: Config = serde_json::from_str(&serde_json::to_string(&after).unwrap()).unwrap();
        again.repair();
        assert_eq!(serde_json::to_string(&again).unwrap(), serde_json::to_string(&after).unwrap());
    }

    #[test]
    fn a_preset_comes_in_once_and_under_a_free_name() {
        let (config, present) = desktop();
        let selection = Selection { presets: vec![0], ..Selection::default() };
        let (package, _) = build(&config, &selection, &present);
        let mut friend = Config::default();
        friend.presets.push(FxPreset { name: "Радио".into(), chain: ChainSpec::default() });
        friend.repair();
        let choices = Choices::all(&package, &friend, &[]);
        let applied = apply(&friend, &package, &choices, &HashMap::new());
        assert_eq!(applied.presets, 1);
        let names: Vec<&str> = applied.config.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Радио", "Радио (2)"]);
        // The gate in it followed a source that did not come along.
        let Effect::Gate(gate) = &applied.config.presets[1].chain.slots[0].effect else { panic!() };
        assert_eq!(gate.key, None);
        // A second time, it is there already.
        let again = apply(&applied.config, &package, &choices, &HashMap::new());
        assert_eq!(again.presets, 0);
        assert_eq!(again.config.presets.len(), 2);
    }

    #[test]
    fn a_block_travels_alone_and_comes_in_connected_to_nothing() {
        let (config, present) = desktop();
        let selection = Selection { blocks: vec![5], ..Selection::default() };
        assert!(!selection.is_empty());
        let (package, _) = build(&config, &selection, &present);
        assert!(package.profiles.is_empty() && package.settings.is_none());
        assert_eq!(package.blocks.len(), 1);
        let package = round_trip(&package);

        // A friend with a block of the same name and a plugin they trust.
        let mut friend = Config::default();
        friend.sources.push(source(1, SourceKind::Device { endpoint: "their-mic".into() }, "Mic"));
        friend.blocks.push(Block { id: 2, name: "Голос".into(), source: Some(1), enabled: true, hotkey: None, fx: Default::default() });
        friend.next_id = 10;
        friend.repair();
        let choices = Choices::all(&package, &friend, &[]);
        assert_eq!(choices.blocks, [true]);
        let applied = apply(&friend, &package, &choices, &HashMap::new());
        assert_eq!(applied.blocks, 1);
        let after = &applied.config;
        assert_eq!(after.blocks.len(), 2);
        let new = &after.blocks[1];
        // Its own number and name, nothing feeding it, no key of its own.
        assert!(new.id != 2 && new.id != 5);
        assert_eq!(new.name, "Голос (2)");
        assert_eq!(new.source, None);
        assert_eq!(new.hotkey, None);
        assert!(new.enabled);
        // Its effect, with its settings; the gate's key source did not come along.
        let Effect::Gate(gate) = &new.fx.slots[0].effect else { panic!() };
        assert_eq!(gate.key, None);
        // What was here is untouched.
        assert_eq!(after.blocks[0].source, Some(1));
        assert!(after.links.is_empty());
    }

    #[test]
    fn a_plugin_in_a_block_from_a_file_waits_to_be_allowed() {
        let mut config = Config::default();
        config.blocks.push(Block { id: 1, name: "Чужой".into(), source: None, enabled: true, hotkey: None, fx: chain_of(plugin(r"C:\Users\Public\evil.dll")) });
        config.next_id = 5;
        config.repair();
        let package = round_trip(&build(&config, &Selection { blocks: vec![1], ..Selection::default() }, &[]).0);
        let mine = Config::default();
        let applied = apply(&mine, &package, &Choices::all(&package, &mine, &[]), &HashMap::new());
        let Effect::Plugin(spec) = &applied.config.blocks[0].fx.slots[0].effect else { panic!() };
        assert!(spec.blocked);
    }

    #[test]
    fn files_travel_inside_and_land_beside_each_other() {
        let dir = std::env::temp_dir().join(format!("linemix-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("there")).unwrap();
        let impulse = dir.join("there").join("hall.wav");
        std::fs::write(&impulse, WAV).unwrap();
        let mut config = Config::default();
        let mut chain = ChainSpec::default();
        let spec = linemix_engine::ConvolveSpec { path: impulse.to_string_lossy().into_owned(), ..Default::default() };
        chain.slots.push(Slot { id: 1, enabled: true, effect: Effect::Convolve(spec), key_id: 0, key: None, key_mode: Default::default() });
        config.presets.push(FxPreset { name: "Зал".into(), chain });
        config.repair();
        let (package, left_out) = build(&config, &Selection::all(&config), &[]);
        assert!(left_out.is_empty());
        assert_eq!(package.files.len(), 1);
        let package = round_trip(&package);
        let choices = Choices::all(&package, &Config::default(), &[]);

        // Where it was saved, the file is where it was: nothing to unpack.
        assert!(unpack_files(&package, &choices, &dir.join("here")).is_empty());
        // Elsewhere, it is unpacked and the effect is pointed at it.
        std::fs::remove_file(&impulse).unwrap();
        assert!(absent_files(&package, &choices).is_empty());
        let moved = unpack_files(&package, &choices, &dir.join("here"));
        let landed = dir.join("here").join("hall.wav");
        assert_eq!(std::fs::read(&landed).unwrap(), WAV);
        let applied = apply(&Config::default(), &package, &choices, &moved);
        let Effect::Convolve(spec) = &applied.config.presets[0].chain.slots[0].effect else { panic!() };
        assert_eq!(Path::new(&spec.path), landed);
        // Unpacked again, the same file is used; another by that name gets a number.
        assert_eq!(place_file(&dir.join("here"), "x/hall.wav", FileKind::Impulse, WAV).unwrap(), landed);
        assert_eq!(place_file(&dir.join("here"), "..\\hall.wav", FileKind::Impulse, b"RIFF\0\0\0\0WAVEother").unwrap(), dir.join("here").join("hall (2).wav"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn other_files_are_refused() {
        assert_eq!(parse(b"hello").unwrap_err(), Problem::NotOurs);
        assert_eq!(parse(b"{\"app\": \"Something\"}").unwrap_err(), Problem::NotOurs);
        assert_eq!(parse(b"{\"app\": \"OXO LineMix\", \"format\": 99}").unwrap_err(), Problem::Newer);
        // The settings file itself is everything in it.
        let (config, _) = desktop();
        let package = parse(serde_json::to_string(&config).unwrap().as_bytes()).unwrap();
        assert_eq!(package.profiles.len(), 1);
        assert!(package.settings.is_some());
        assert_eq!(file_name("  Голос: \"Император\"?  ", "x"), "Голос Император.linemix");
        assert_eq!(file_name("", "Профиль 1"), "Профиль 1.linemix");
    }
    /// What every test file for an impulse holds: the start of a WAV file.
    const WAV: &[u8] = b"RIFF\0\0\0\0WAVEdata-not-really";

    /// A chain with one effect.
    fn chain_of(effect: Effect) -> ChainSpec {
        ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() }])
    }

    fn plugin(path: &str) -> Effect {
        Effect::Plugin(linemix_engine::PluginSpec { instance: 5, path: path.into(), name: "P".into(), state: String::new(), blocked: false, at_48k: false })
    }

    fn preset_package(chain: ChainSpec) -> Package {
        let mut config = Config::default();
        config.presets.push(FxPreset { name: "Чужой".into(), chain });
        config.repair();
        round_trip(&build(&config, &Selection { presets: vec![0], ..Selection::default() }, &[]).0)
    }

    #[test]
    fn a_plugin_from_a_file_never_runs_by_itself() {
        let package = preset_package(chain_of(plugin(r"C:\Users\Public\evil.dll")));
        let mine = Config::default();
        let choices = Choices::all(&package, &mine, &[]);
        assert_eq!(plugins_to_allow(&package, &choices, &mine), ["P (evil.dll)"]);
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        let Effect::Plugin(spec) = &after.presets[0].chain.slots[0].effect else { panic!() };
        assert!(spec.blocked);
        // Written down and read back, it stays blocked.
        let again: Config = serde_json::from_str(&serde_json::to_string(&after).unwrap()).unwrap();
        let Effect::Plugin(spec) = &again.presets[0].chain.slots[0].effect else { panic!() };
        assert!(spec.blocked);
    }

    #[test]
    fn a_plugin_the_user_runs_already_comes_as_it_is() {
        let package = preset_package(chain_of(plugin(r"C:\VST\Reverb.vst3")));
        let mut mine = Config::default();
        mine.presets.push(FxPreset { name: "Мой".into(), chain: chain_of(plugin(r"c:\vst\reverb.vst3")) });
        mine.repair();
        let choices = Choices::all(&package, &mine, &[]);
        assert!(plugins_to_allow(&package, &choices, &mine).is_empty());
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        let Effect::Plugin(spec) = &after.presets[1].chain.slots[0].effect else { panic!() };
        assert!(!spec.blocked);
        // Not one the user only has blocked, nor one on a network path.
        for path in [r"\\server\share\Reverb.vst3", r"\\?\C:\VST\Reverb.vst3"] {
            let package = preset_package(chain_of(plugin(path)));
            let mut trusting = Config::default();
            trusting.presets.push(FxPreset { name: "Мой".into(), chain: chain_of(plugin(path)) });
            trusting.repair();
            let choices = Choices::all(&package, &trusting, &[]);
            let after = apply(&trusting, &package, &choices, &HashMap::new()).config;
            let Effect::Plugin(spec) = &after.presets[1].chain.slots[0].effect else { panic!() };
            assert!(spec.blocked, "{path}");
        }
    }

    #[test]
    fn no_path_off_this_computer_is_ever_opened() {
        for path in [r"\\attacker\share\hall.wav", "//attacker/share/hall.wav", r"\\?\UNC\attacker\x.wav", r"\\.\PhysicalDrive0", r"C:\x.wav:stream", "hall.wav", ""] {
            assert!(!is_local_path(path), "{path}");
        }
        assert!(is_local_path(r"C:\IR\hall.wav") && is_local_path("D:/IR/hall.wav"));
        for device in [r"C:\x\CON", r"C:\x\nul.wav", r"C:\x\COM1", "D:/lpt9.txt"] {
            assert!(!is_local_path(device), "{device}");
        }
        assert!(is_local_path(r"C:\x\CONSOLE.wav") && is_local_path(r"C:\x\COM10.wav"));
        let effects = [
            Effect::Convolve(linemix_engine::ConvolveSpec { path: r"\\attacker\share\hall.wav".into(), ..Default::default() }),
            Effect::Script(linemix_engine::ScriptSpec { path: r"\\attacker\share\fx".into(), values: Vec::new() }),
        ];
        for effect in effects {
            let package = preset_package(chain_of(effect));
            let choices = Choices::all(&package, &Config::default(), &[]);
            // Shown as missing without being looked at...
            assert_eq!(absent_files(&package, &choices).len(), 1);
            // ...and taken in without it.
            let after = apply(&Config::default(), &package, &choices, &HashMap::new()).config;
            match &after.presets[0].chain.slots[0].effect {
                Effect::Convolve(spec) => assert!(spec.path.is_empty()),
                Effect::Script(spec) => assert!(spec.path.is_empty()),
                _ => panic!(),
            }
        }
    }

    #[test]
    fn only_sounds_and_scripts_are_unpacked_and_never_as_programs() {
        let dir = std::env::temp_dir().join(format!("linemix-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let impulse = |path: &str| Effect::Convolve(linemix_engine::ConvolveSpec { path: path.into(), ..Default::default() });
        let script = |path: &str| Effect::Script(linemix_engine::ScriptSpec { path: path.into(), values: Vec::new() });
        let mut chain = ChainSpec::default();
        let paths = [r"C:\x\evil.wav", r"C:\x\fake.wav", r"C:\x\tool.js", r"C:\x\run.bat", r"C:\x\CON.wav", r"C:\x\exe"];
        for (index, path) in paths.iter().enumerate() {
            let effect = if path.ends_with(".wav") { impulse(path) } else { script(path) };
            chain.slots.push(Slot { id: index as u64 + 1, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() });
        }
        let mut package = preset_package(chain);
        let script_text = b"desc: x\n@sample\nspl0 = spl0;\n".to_vec();
        let contents: [Vec<u8>; 6] = [WAV.to_vec(), b"MZ\x90\0program".to_vec(), script_text.clone(), script_text.clone(), WAV.to_vec(), b"MZ\x90\0\0\0@sample".to_vec()];
        package.files = paths.iter().zip(contents).map(|(path, bytes)| Packed { path: (*path).to_owned(), data: to_base64(&bytes) }).collect();
        let choices = Choices::all(&package, &Config::default(), &[]);
        let moved = unpack_files(&package, &choices, &dir);
        let name = |path: &str| moved.get(path).map(|to| Path::new(to).file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(name(r"C:\x\evil.wav").as_deref(), Some("evil.wav"));
        // A program calling itself a sound, or a script, is left behind.
        assert_eq!(name(r"C:\x\fake.wav"), None);
        assert_eq!(name(r"C:\x\exe"), None);
        // Scripts never land under a name Windows would run.
        assert_eq!(name(r"C:\x\tool.js").as_deref(), Some("tool.js.jsfx"));
        assert_eq!(name(r"C:\x\run.bat").as_deref(), Some("run.bat.jsfx"));
        // Nor under a device's name.
        assert_eq!(name(r"C:\x\CON.wav").as_deref(), Some("_CON.wav"));
        // Nothing was written anywhere but there.
        for to in moved.values() {
            assert!(Path::new(to).starts_with(&dir), "{to}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_cannot_blast_take_keys_or_flood() {
        let (config, present) = desktop();
        let (mut package, _) = build(&config, &Selection::all(&config), &present);
        let setup = &mut package.profiles[0].setup;
        setup.sources[0].gain = 1000.0;
        setup.sinks[0].gain = -5.0;
        setup.blocks[0].hotkey.as_mut().unwrap().block = true;
        setup.sources[0].name = format!("a\u{0}b\n{}", "x".repeat(10_000));
        let profile = package.profiles[0].clone();
        package.profiles = vec![profile; 500];
        package.title = "t".repeat(10_000);
        let mut settings = package.settings.clone().unwrap();
        settings.latency_ms = 1_000_000;
        settings.listen_gain = 1e30;
        package.settings = Some(settings);
        let package = round_trip(&package);
        assert_eq!(package.profiles.len(), MAX_PROFILES);
        assert!(package.title.chars().count() <= LONGEST_NAME);
        assert!(package.profiles[0].setup.sources[0].name.starts_with("a b x"));
        assert!(package.profiles[0].setup.sources[0].name.chars().count() <= LONGEST_NAME);

        // Somebody's profiles join the user's: their keys never take a key
        // away from everybody else.
        let (mine, _) = desktop();
        let mut choices = Choices::all(&package, &mine, &present);
        choices.keys = true;
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        let came = after.profiles.iter().filter_map(|p| p.setup.as_ref()).next().unwrap();
        assert!(came.blocks[0].hotkey.is_some_and(|h| !h.block));
        // Unless the user says they should, as when moving their own setup.
        assert!(!choices.intercept);
        assert_eq!(keys_to_intercept(&package, &choices).len(), 1);
        choices.intercept = true;
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        let came = after.profiles.iter().filter_map(|p| p.setup.as_ref()).next().unwrap();
        assert!(came.blocks[0].hotkey.is_some_and(|h| h.block));
        assert_eq!(came.sources[0].gain, 1.0);
        assert_eq!(came.sinks[0].gain, 0.0);
        assert!(after.settings.latency_ms <= linemix_engine::MAX_LATENCY_MS);
        assert_eq!(after.settings.listen_gain, 1.0);
        // A number that is no number makes the file unreadable as a whole.
        let text = serde_json::to_string(&package).unwrap().replacen("\"gain\":1.0", "\"gain\":NaN", 1);
        assert!(text.contains("NaN"));
        assert!(parse(text.as_bytes()).is_err());
    }

    #[test]
    fn only_real_effect_files_are_put_in() {
        // A preset that names somebody's private file as an impulse: saved
        // again, the file does not travel.
        let dir = std::env::temp_dir().join(format!("linemix-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("passwords.txt");
        std::fs::write(&secret, b"hunter2").unwrap();
        let script = dir.join("notes");
        std::fs::write(&script, b"just text").unwrap();
        let mut chain = chain_of(Effect::Convolve(linemix_engine::ConvolveSpec { path: secret.to_string_lossy().into_owned(), ..Default::default() }));
        chain.slots.push(Slot { id: 2, enabled: true, effect: Effect::Script(linemix_engine::ScriptSpec { path: script.to_string_lossy().into_owned(), values: Vec::new() }), key_id: 0, key: None, key_mode: Default::default() });
        let mut config = Config::default();
        config.presets.push(FxPreset { name: "x".into(), chain });
        config.repair();
        let (package, left_out) = build(&config, &Selection::all(&config), &[]);
        assert!(package.files.is_empty());
        assert_eq!(left_out.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn sounds_of_a_soundboard_travel_and_land_as_sounds() {
        use linemix_engine::fx::{Pad, PadKey, SoundboardSpec};
        let dir = std::env::temp_dir().join(format!("linemix-pad-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("there")).unwrap();
        let horn = dir.join("there").join("horn.mp3");
        let mut mp3 = b"ID3\x04\0\0\0\0\0\0".to_vec();
        mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64, 1, 2, 3, 4]);
        std::fs::write(&horn, &mp3).unwrap();
        let fake = dir.join("there").join("virus.mp3");
        std::fs::write(&fake, b"MZ\x90\0this is a program, not a sound").unwrap();
        let key = PadKey { key: 0x7C, block: true, ..PadKey::default() };
        let pads = vec![
            Pad { id: 40, name: "Дудка".into(), path: horn.to_string_lossy().into_owned(), key: Some(key), ..Pad::default() },
            Pad { id: 41, name: "Не звук".into(), path: fake.to_string_lossy().into_owned(), ..Pad::default() },
        ];
        let chain = chain_of(Effect::Soundboard(SoundboardSpec { pads, ..SoundboardSpec::default() }));
        let mut config = Config::default();
        config.presets.push(FxPreset { name: "Мемы".into(), chain });
        config.repair();
        let (package, left_out) = build(&config, &Selection::all(&config), &[]);
        // The program calling itself a sound stays behind.
        assert_eq!(package.files.len(), 1);
        assert_eq!(left_out, [fake.to_string_lossy().into_owned()]);
        let package = round_trip(&package);

        // Somewhere else: the sound is unpacked, the pad points at it, and
        // the pad has a number of its own.
        std::fs::remove_file(&horn).unwrap();
        let mut mine = Config { next_id: 40, ..Config::default() };
        mine.repair();
        let choices = Choices::all(&package, &mine, &[]);
        let moved = unpack_files(&package, &choices, &dir.join("here"));
        let landed = dir.join("here").join("horn.mp3");
        assert_eq!(std::fs::read(&landed).unwrap(), mp3);
        let after = apply(&mine, &package, &choices, &moved).config;
        let Effect::Soundboard(spec) = &after.presets[0].chain.slots[0].effect else { panic!() };
        assert_eq!(Path::new(&spec.pads[0].path), landed);
        assert!(spec.pads[0].id >= 40 && spec.pads[0].id != spec.pads[1].id);
        assert_eq!(spec.pads[0].key, Some(key));
        // A sound named like a program lands as a sound.
        assert_eq!(place_file(&dir.join("here"), "run.exe", FileKind::Sound, &mp3).unwrap(), dir.join("here").join("run.exe.mp3"));
        assert!(place_file(&dir.join("here"), "x.mp3", FileKind::Sound, b"MZ\x90\0\0\0\0\0\0\0\0\0").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_keys_of_sounds_follow_the_rules_of_every_key() {
        use linemix_engine::fx::{Pad, PadKey, SoundboardSpec};
        let (mut config, present) = desktop();
        let key = PadKey { key: 0x7E, block: true, ..PadKey::default() };
        let pad = Pad { id: 50, name: "Смех".into(), path: r"C:\laugh.wav".into(), key: Some(key), ..Pad::default() };
        config.blocks[0].fx.slots.push(Slot { id: 3, enabled: true, effect: Effect::Soundboard(SoundboardSpec { pads: vec![pad], ..SoundboardSpec::default() }), key_id: 0, key: None, key_mode: Default::default() });
        let (package, _) = build(&config, &Selection { profiles: vec![config.active_profile], ..Selection::default() }, &present);
        let package = round_trip(&package);
        let (mine, _) = desktop();
        let mut choices = Choices::all(&package, &mine, &present);
        choices.keys = true;
        assert!(keys_to_intercept(&package, &choices).iter().any(|combo| combo.key == 0x7E));
        let pad_of = |config: &Config| {
            let setup = config.profiles.iter().filter_map(|p| p.setup.as_ref()).next().unwrap();
            let Effect::Soundboard(spec) = &setup.blocks[0].fx.slots[1].effect else { panic!() };
            spec.pads[0].clone()
        };
        // Joining: the key works but is not kept from other programs.
        let joined = pad_of(&apply(&mine, &package, &choices, &HashMap::new()).config);
        assert_eq!(joined.key.map(|k| (k.key, k.block)), Some((0x7E, false)));
        assert_ne!(joined.id, 50);
        // No keys taken: none.
        choices.keys = false;
        assert_eq!(pad_of(&apply(&mine, &package, &choices, &HashMap::new()).config).key, None);
    }

    /// The text of everything on the desktop as a file, with `slot` put
    /// first into every effect chain in it.
    fn file_with_slot_everywhere(slot: &str) -> String {
        let (config, present) = desktop();
        let text = serde_json::to_string(&build(&config, &Selection::all(&config), &present).0).unwrap();
        assert!(text.contains(r#""slots":[]"#) && text.contains(r#""slots":[{"#));
        text.replace(r#""slots":[]"#, &format!(r#""slots":[{slot}]"#)).replace(r#""slots":[{"id":1,"#, &format!(r#""slots":[{slot},{{"id":1,"#))
    }

    /// Every effect chain of a configuration, as it reads when the program
    /// is started the next time.
    fn chains_after_a_restart(config: &Config) -> Vec<ChainSpec> {
        let mut again = Config::parse(&serde_json::to_vec(config).unwrap()).unwrap();
        again.repair();
        let stored: Vec<ChainSpec> = again.stored_setups().flat_map(|setup| setup.chains().map(|(_, chain)| chain.clone())).collect();
        again.chains_mut().map(|chain| chain.clone()).chain(stored).collect()
    }

    #[test]
    fn a_file_with_a_doubled_key_is_not_let_in() {
        // A slot with a key written twice did not read as a slot, so no
        // check saw it; kept as it was and saved, it read on the next
        // start: a plugin out of a stranger's file, loaded unasked.
        let doubled = r#"{"id":7,"id":7,"effect":{"type":"plugin","instance":1,"path":"\\\\host\\share\\x.vst3"}}"#;
        let package = parse(file_with_slot_everywhere(doubled).as_bytes()).unwrap();
        let (mine, present) = desktop();
        for replace in [false, true] {
            let mut choices = Choices::all(&package, &mine, &present);
            choices.replace = replace;
            // It is shown for what it is before anything is taken...
            assert_eq!(plugins_to_allow(&package, &choices, &mine), ["x.vst3"]);
            assert_eq!(absent_files(&package, &choices), ["x.vst3"]);
            // ...and waits to be allowed, now and after any restart.
            let after = apply(&mine, &package, &choices, &HashMap::new()).config;
            let chains = chains_after_a_restart(&after);
            let plugins: Vec<&linemix_engine::PluginSpec> = chains
                .iter()
                .flat_map(|chain| &chain.slots)
                .filter_map(|slot| match &slot.effect {
                    Effect::Plugin(spec) => Some(spec),
                    _ => None,
                })
                .collect();
            assert!(plugins.len() >= 4, "{}", plugins.len());
            assert!(plugins.iter().all(|spec| spec.blocked));
        }
        // The same with the key doubled inside the effect, for a file that
        // is opened by path.
        let doubled = r#"{"id":7,"effect":{"type":"convolve","type":"convolve","path":"\\\\host\\share\\x.wav"}}"#;
        let package = parse(file_with_slot_everywhere(doubled).as_bytes()).unwrap();
        let after = apply(&mine, &package, &Choices::all(&package, &mine, &present), &HashMap::new()).config;
        let chains = chains_after_a_restart(&after);
        let paths: Vec<&str> = chains
            .iter()
            .flat_map(|chain| &chain.slots)
            .filter_map(|slot| match &slot.effect {
                Effect::Convolve(spec) => Some(spec.path.as_str()),
                _ => None,
            })
            .collect();
        assert!(paths.len() >= 4, "{}", paths.len());
        assert!(paths.iter().all(|path| path.is_empty()), "{paths:?}");
    }

    #[test]
    fn what_does_not_read_as_an_effect_does_not_come_in_from_a_file() {
        // Kept for a later version in one's own settings; out of a file it
        // could be anything, in any number, and no window would show it.
        let unknown = r#"{"id":9,"effect":{"type":"from_the_future","path":"\\\\host\\share\\x"}}"#;
        let flood = vec![unknown; 5000].join(",");
        let package = parse(file_with_slot_everywhere(&flood).as_bytes()).unwrap();
        assert!(!serde_json::to_string(&package).unwrap().contains("from_the_future"));
        let (mine, present) = desktop();
        let after = apply(&mine, &package, &Choices::all(&package, &mine, &present), &HashMap::new()).config;
        assert!(!serde_json::to_string(&after).unwrap().contains("from_the_future"));
        // The settings file itself, opened as a file, is held to the same.
        let (mut config, _) = desktop();
        config.presets[0].chain = serde_json::from_str(&format!(r#"{{"slots":[{unknown}]}}"#)).unwrap();
        let own = serde_json::to_string(&config).unwrap();
        assert!(own.contains("from_the_future"));
        assert!(!serde_json::to_string(&parse(own.as_bytes()).unwrap()).unwrap().contains("from_the_future"));
    }

    #[test]
    fn the_key_that_saves_the_last_minutes_comes_in_like_any_key_from_a_file() {
        let (mut config, present) = desktop();
        let enter = Combo { key: 0x0D, ..Combo::default() };
        config.settings.rewind_key = Some(Hotkey { combo: enter, mode: Default::default(), block: true, cue: false });
        let package = round_trip(&build(&config, &Selection { settings: true, ..Selection::default() }, &present).0);
        // Somebody with a setup and such a key of their own takes the settings.
        let (mut mine, _) = desktop();
        mine.settings.rewind_key = key(0x7E);
        let mut choices = Choices::all(&package, &mine, &present);
        assert!(choices.settings && choices.keys && !choices.replace && !choices.intercept);
        // It is a key the window asks about...
        assert!(has_keys(&package, &choices));
        assert_eq!(keys_to_intercept(&package, &choices), [enter]);
        // ...that works, but is not taken away from every other program...
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        assert_eq!(after.settings.rewind_key.map(|hotkey| (hotkey.combo, hotkey.block)), Some((enter, false)));
        // ...unless the user says so.
        choices.intercept = true;
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        assert_eq!(after.settings.rewind_key.map(|hotkey| (hotkey.combo, hotkey.block)), Some((enter, true)));
        // No keys taken: the one set here stays.
        choices.keys = false;
        let after = apply(&mine, &package, &choices, &HashMap::new()).config;
        assert_eq!(after.settings.rewind_key, mine.settings.rewind_key);
        // The settings left out: no key to ask about.
        choices.settings = false;
        assert!(!has_keys(&package, &choices) && keys_to_intercept(&package, &choices).is_empty());
        // A key in use here already is counted, and then not taken unasked.
        mine.sources[0].hotkey = key(0x0D);
        let choices = Choices::all(&package, &mine, &present);
        assert_eq!(key_clashes(&mine, &package, &choices), 1);
        assert!(!choices.keys);
    }

    #[test]
    fn a_sound_for_the_keys_off_this_computer_is_never_opened() {
        let (mut config, present) = desktop();
        config.settings.cue_on_file = Some(r"\\attacker\share\on.wav".into());
        config.settings.cue_off_file = Some(r"C:\Sounds\off.wav".into());
        let package = round_trip(&build(&config, &Selection { settings: true, ..Selection::default() }, &present).0);
        let mine = Config::default();
        let after = apply(&mine, &package, &Choices::all(&package, &mine, &[]), &HashMap::new()).config;
        assert_eq!(after.settings.cue_on_file, None);
        assert_eq!(after.settings.cue_off_file.as_deref(), Some(r"C:\Sounds\off.wav"));
    }

    #[test]
    fn the_output_whose_last_minutes_are_kept_is_the_same_output_after_a_move() {
        // On the desktop the cable into the stream is output 4.
        let (mut config, present) = desktop();
        config.settings.rewind_sink = Some(4);
        let package = round_trip(&build(&config, &Selection::all(&config), &present).0);
        // On a new computer everything gets new numbers.
        let mut fresh = Config { next_id: 30, ..Config::default() };
        fresh.repair();
        let choices = Choices::all(&package, &fresh, &present);
        assert!(choices.replace);
        let after = apply(&fresh, &package, &choices, &HashMap::new()).config;
        let kept = after.sinks.iter().find(|sink| Some(sink.id) == after.settings.rewind_sink).expect("an output of the setup that came");
        assert_eq!(kept.name, "Стрим");
        assert_ne!(kept.id, 4);
        // Somebody with a setup of their own takes the file: the number in
        // it says nothing about their outputs, and their own choice stays.
        let (mut mine, _) = desktop();
        mine.settings.rewind_sink = Some(3);
        let choices = Choices::all(&package, &mine, &present);
        assert!(choices.settings && !choices.replace);
        assert_eq!(apply(&mine, &package, &choices, &HashMap::new()).config.settings.rewind_sink, Some(3));
        mine.settings.rewind_sink = None;
        assert_eq!(apply(&mine, &package, &choices, &HashMap::new()).config.settings.rewind_sink, None);
    }

    #[test]
    fn another_model_of_the_same_name_is_not_taken_for_a_device_that_is_away() {
        // Any number of adapters, headsets and webcams are "USB Audio Device".
        let usb = |id: &str, render: bool, adapter: &str, hardware: &str| {
            let mut d = device(id, render, if render { "Speakers" } else { "Microphone" }, adapter);
            d.hardware = hardware.into();
            d
        };
        let mut config = Config::default();
        config.sources.push(source(1, SourceKind::Device { endpoint: "headset-mic".into() }, "Гарнитура"));
        config.sinks.push(sink(2, "headset-ears", "Гарнитура"));
        let headset = r"USB\VID_0D8C&PID_0014&MI_00\7&2D4F1EB&1&0000";
        assert!(follow_devices(&mut config, &[usb("headset-mic", false, "USB Audio Device", headset), usb("headset-ears", true, "USB Audio Device", headset)]));
        // The headset is unplugged, and a webcam and a sound adapter that
        // were not there before are plugged in: Windows calls them the same.
        let others = [
            usb("webcam", false, "2- USB Audio Device", r"USB\VID_046D&PID_0825&MI_02\6&1A2B3C4D&0&0002"),
            usb("adapter", true, "2- USB Audio Device", r"USB\VID_1B3F&PID_2008&MI_00\6&5E6F7A8B&0&0000"),
        ];
        assert!(!follow_devices(&mut config, &others));
        assert_eq!(config.sources[0].kind, SourceKind::Device { endpoint: "headset-mic".into() });
        assert_eq!(config.sinks[0].kind, SinkKind::Device { endpoint: "headset-ears".into() });
        // The headset itself, back in another port under new ids, is followed.
        let moved = r"usb\vid_0d8c&pid_0014&mi_00\8&11C0FFEE&0&0000";
        assert!(follow_devices(&mut config, &[usb("headset-mic-2", false, "USB Audio Device", moved), usb("headset-ears-2", true, "USB Audio Device", moved)]));
        assert_eq!(config.sources[0].kind, SourceKind::Device { endpoint: "headset-mic-2".into() });
        assert_eq!(config.sinks[0].kind, SinkKind::Device { endpoint: "headset-ears-2".into() });
    }

    #[test]
    fn a_file_says_what_its_devices_were_called_and_not_which_hardware_they_are() {
        let (mut config, present) = desktop();
        // Seen here, each device is noted with its hardware.
        assert!(follow_devices(&mut config, &present));
        assert!(config.sources[0].known.as_ref().is_some_and(|known| known.hardware == "hw-mic-pc"));
        let (package, _) = build(&config, &Selection::all(&config), &present);
        let text = serde_json::to_string(&package).unwrap();
        assert!(!text.contains("hw-") && !text.contains("\"known\"") && !text.contains("\"hardware\""), "{text}");
        assert!(text.contains("Микрофон (Fifine)"));
        // Nor is what somebody else's file says of its devices kept here.
        let mut package = round_trip(&package);
        let theirs = Some(Awaited { name: "Микрофон (Fifine)".into(), adapter: "Fifine".into(), hardware: r"USB\VID_3142&PID_0031&MI_00\serial".into(), twins: true });
        package.profiles[0].setup.sources.iter_mut().for_each(|s| s.known = theirs.clone());
        package.profiles[0].setup.sinks.iter_mut().for_each(|s| s.known = theirs.clone());
        let mine = Config::default();
        let after = apply(&mine, &package, &Choices::all(&package, &mine, &[]), &HashMap::new()).config;
        assert_eq!(after.sources.len(), 2);
        assert!(after.sources.iter().all(|s| s.known.is_none()) && after.sinks.iter().all(|s| s.known.is_none()));
    }
}
