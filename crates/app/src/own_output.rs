//! A program's own output.
//!
//! A program taken as a source used to be heard through what Windows calls
//! application loopback, which hands over the program's sound, but not what
//! the program plays as a communications stream: the voices of a call. The
//! program plays them, its user hears them, and LineMix got silence
//! (measured: a call-type tone came out of the program's capture as digital
//! silence, an ordinary one at its level). Nothing asks Windows for them.
//!
//! So a program source can be given an output of its own, where its user
//! asks for it (`ProgramSound`; taken the usual way, nothing changes and
//! nothing is delayed): a cable plugged in
//! for it alone, which Windows is told to play that program into
//! (`linemix_cable::per_program`). Everything the program plays then comes
//! out of that cable, calls included, at exactly its level, and LineMix
//! takes it from there: into the source, and on to the device the user
//! hears Windows' sound on, since the program no longer plays there itself.
//!
//! It takes it from inside the cable, the moment Windows hands it over
//! (`linemix_cable::Tap` into `linemix_engine::inlet`), not by recording
//! the cable's other end back from Windows, and plays it on through an
//! output that keeps no more queued than it must (`SinkSpec::prompt`):
//! recorded back and played on the usual way, the user heard the program
//! 60 ms late (measured).
//!
//! A program that plays into a device chosen in its own settings is not
//! moved by Windows. As long as the program plays nothing into its cable,
//! it is taken the plain way as before, so nothing heard until now is lost.
//!
//! A program that had a device of its own in Windows (the Volume mixer) is
//! played on to that device, the others to Windows' default one; what it
//! had is kept in a book ([`Moved`]) and put back when it no longer plays
//! into its own output, also after LineMix was closed or died. What it
//! plays as a call is played on to the same device as the rest of its
//! sound, not to the one Windows keeps for calls.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use std::sync::Arc;

use linemix_engine::inlet::{self, Inlet};
use linemix_engine::{ChannelMode, GraphSpec, Id, LinkSpec, SinkKind, SinkSpec, SourceKind, SourceSpec};

use crate::config::{Config, ProgramSound, Source};

/// Cables of programs' own outputs are numbered from here: this plus the
/// source's own number. The cables a user makes count up from 1.
pub const OWN_CABLE: u32 = 1 << 30;

/// Ids from here up name what plays a program on to the user: this plus the
/// source's number is the copy of the program taken for it, from
/// [`HEARD_ON`] up the outputs it is played on (one for each device), and
/// from [`HEARD_LINK`] the lines between. (Above everything else made up
/// for the engine: see `core::SILENCE`.)
pub const HEARD: Id = 1 << 44;
pub const HEARD_ON: Id = (1 << 44) + (1 << 43);
pub const HEARD_LINK: Id = (1 << 44) + (1 << 42);

/// What every own output is called in Windows, before the program's name.
pub const NAME: &str = "LineMix · ";

/// The number of the cable that is the own output of source `source`.
pub fn cable_id(source: Id) -> u32 {
    OWN_CABLE + (source as u32 & (OWN_CABLE - 1))
}

/// Whether cable `cable` is a program's own output.
pub fn is_own(cable: u32) -> bool {
    cable >= OWN_CABLE
}

/// The names of the inlets what Windows plays into own output `cable` is
/// handed to the engine by: one for the source, one for the copy played on
/// to the user (an inlet has one reader).
pub fn inlets_of(cable: u32) -> [String; 2] {
    [format!("own output {cable}"), format!("own output {cable}, heard")]
}

/// Hands what Windows plays into an own output to the engine.
pub struct Handover {
    inlets: [Arc<Inlet>; 2],
}

impl Handover {
    /// For own output `cable`, which carries sound at `rate`.
    pub fn new(cable: u32, rate: u32) -> Option<Self> {
        let [source, heard] = inlets_of(cable);
        Some(Self { inlets: [inlet::open(&source, rate)?, inlet::open(&heard, rate)?] })
    }
}

impl linemix_cable::Tap for Handover {
    fn sound(&self, stereo: &[f32]) {
        for inlet in &self.inlets {
            inlet.push(stereo);
        }
    }

    fn stopped(&self) {
        for inlet in &self.inlets {
            inlet.stopped();
        }
    }
}

/// The cable a program source's own output is plugged in as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnCable {
    pub source: Id,
    pub id: u32,
    pub name: String,
    pub exe_path: String,
}

/// The own output of `source`, if it is to have one: a program whose whole
/// sound is asked for. The cable is named after the program itself, not
/// after what the user calls the source: renamed, it would be another
/// device to Windows.
pub fn cable_of(source: &Source) -> Option<OwnCable> {
    let SourceKind::App { exe_path } = &source.kind else { return None };
    if source.sound == ProgramSound::Usual {
        return None;
    }
    let program = linemix_engine::apps::display_name(exe_path);
    Some(OwnCable { source: source.id, id: cable_id(source.id), name: format!("{NAME}{program}"), exe_path: exe_path.clone() })
}

/// The own outputs the live setup asks for. A program has one at most: a
/// second source of it is taken the usual way (Windows gives a program one
/// device, and the first source's cable is it).
pub fn wanted(config: &Config) -> Vec<OwnCable> {
    taken_whole(config).filter_map(cable_of).collect()
}

/// Whether the live setup asks for other own outputs than `own`. Without
/// reading the programs' names from their files, as [`wanted`] does: asked
/// at every change of the setup.
pub fn asks_other_than(config: &Config, own: &[OwnCable]) -> bool {
    let mut whole = taken_whole(config);
    let same = own.iter().all(|cable| {
        whole.next().is_some_and(|source| source.id == cable.source && matches!(&source.kind, SourceKind::App { exe_path } if *exe_path == cable.exe_path))
    });
    !same || whole.next().is_some()
}

/// The sources whose program's whole sound is asked for, the first of each
/// program only.
fn taken_whole(config: &Config) -> impl Iterator<Item = &Source> {
    let mut programs: Vec<String> = Vec::new();
    config.sources.iter().filter(move |source| {
        let SourceKind::App { exe_path } = &source.kind else { return false };
        if source.sound == ProgramSound::Usual {
            return false;
        }
        let program = exe_path.to_lowercase();
        let first = !programs.contains(&program);
        programs.push(program);
        first
    })
}

/// The programs not to be played on to the user.
pub fn unheard(config: &Config) -> Vec<Id> {
    config.sources.iter().filter(|source| source.sound == ProgramSound::WholeUnheard).map(|source| source.id).collect()
}

/// An own output as it stands in Windows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// The cable's two ends, once Windows has them.
    pub playback: Option<String>,
    pub recording: Option<String>,
    /// The program's sound is taken from here: it plays into it, or plays
    /// nothing anywhere yet. Not so only while the program plays into
    /// some other device and nothing into this one.
    pub in_use: bool,
}

/// Take the programs that play into their own outputs from there, and play
/// each on to its device in `heard_on` (the one it had as its own, or the
/// one the user hears Windows' sound on), except those in `unheard`.
/// `standing` and `heard_on` are by source; one with no device is not
/// played on.
pub fn apply(graph: &mut GraphSpec, standing: &HashMap<Id, Standing>, heard_on: &HashMap<Id, String>, unheard: &[Id]) {
    let mut heard: Vec<(Id, SourceKind, &str)> = Vec::new();
    for source in &mut graph.sources {
        let Some(Standing { recording: Some(recording), in_use, .. }) = standing.get(&source.id) else { continue };
        if !matches!(source.kind, SourceKind::App { .. }) {
            continue;
        }
        // From inside the cable; recorded back from Windows only if the
        // cable has nothing to hand its sound over with.
        let [to_source, to_user] = inlets_of(cable_id(source.id)).map(|name| match inlet::find(&name) {
            Some(_) => SourceKind::Inlet { name },
            None => SourceKind::Device { endpoint: recording.clone() },
        });
        if *in_use {
            source.kind = to_source;
        }
        // Played on to the user as long as the cable stands, whether the
        // program is in it yet or not: when it starts to play, it is heard
        // from its first sound.
        if !unheard.contains(&source.id)
            && let Some(device) = heard_on.get(&source.id)
        {
            heard.push((source.id, to_user, device));
        }
    }
    // One output for each device, numbered in the order they come.
    let mut devices: Vec<&str> = Vec::new();
    for (_, _, device) in &heard {
        if !devices.contains(device) {
            devices.push(device);
        }
    }
    for (at, device) in devices.iter().enumerate() {
        graph.sinks.push(SinkSpec {
            id: HEARD_ON + at as Id,
            kind: SinkKind::Device { endpoint: (*device).to_owned() },
            gain: 1.0,
            muted: false,
            fx: Default::default(),
            sleeps_with: None,
            // Somebody is listening to the program as it plays.
            prompt: true,
            folded: false,
        });
    }
    for (source, kind, device) in heard {
        let sink = HEARD_ON + devices.iter().position(|known| *known == device).unwrap_or(0) as Id;
        // Played on as it comes: not through the source's own volume, mute
        // or effects, which are for where the user sends it, not for his
        // own ears.
        graph.sources.push(SourceSpec {
            id: HEARD + source,
            kind,
            gain: 1.0,
            muted: false,
            channels: ChannelMode::default(),
            pair: 0,
            fx: Default::default(),
            branches: Vec::new(),
        });
        graph.links.push(LinkSpec { id: HEARD_LINK + source, source: HEARD + source, sink, gain: 1.0, muted: false, fx: Default::default(), branch: None });
    }
}

/// The programs LineMix has moved into their own outputs, each with the
/// playback endpoint it had as its own in Windows before (`None`: it played
/// where Windows plays by default), so that exactly that is put back. Kept
/// in a file of its own beside the settings, never in them (not in a
/// profile, not in a file taken to another computer: it is about this
/// Windows), and written as soon as it changes: after LineMix was closed
/// or died, the next start still knows which programs it left moved.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Moved {
    /// By the program's path, lower-cased.
    #[serde(default)]
    programs: BTreeMap<String, Option<String>>,
}

impl Moved {
    /// Where the book is kept: beside `config.json`.
    pub fn path() -> PathBuf {
        Config::path().with_file_name("moved-programs.json")
    }

    /// The book as it was left; empty if there is none or it cannot be read.
    pub fn load() -> Self {
        Self::read(&Self::path())
    }

    fn read(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                log::warn!("the programs moved into their own outputs are not known ({error}): {}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Write the book, now.
    pub fn save(&self) {
        if let Err(error) = self.write(&Self::path()) {
            log::error!("could not keep which programs are moved into their own outputs: {error}");
        }
    }

    /// Written whole or not at all, as the settings are (`config::Encoded::write`).
    fn write(&self, path: &Path) -> std::io::Result<()> {
        let Some(dir) = path.parent() else { return Err(std::io::Error::other("no directory")) };
        std::fs::create_dir_all(dir)?;
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let name = path.file_name().unwrap_or_default();
        let (path, temp) = (dir.join(name), dir.join(format!("{}.tmp", name.to_string_lossy())));
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        if std::fs::rename(&temp, &path).is_err() {
            std::fs::write(&path, &text)?;
            let _ = std::fs::remove_file(&temp);
        }
        Ok(())
    }

    fn key(exe_path: &str) -> String {
        exe_path.to_lowercase()
    }

    /// Whether the program at `exe_path` is in the book: moved by LineMix.
    pub fn knows(&self, exe_path: &str) -> bool {
        self.programs.contains_key(&Self::key(exe_path))
    }

    /// Enter the program at `exe_path`, about to be moved, with `had`, the
    /// endpoint Windows says it has as its own now. Once only: a program in
    /// the book is moved already, and what Windows says now is its cable.
    /// One of LineMix's own outputs (`is_ours`) is never what it had: that
    /// was left by LineMix. Returns whether the book changed.
    pub fn remember(&mut self, exe_path: &str, had: Option<String>, is_ours: impl Fn(&str) -> bool) -> bool {
        if self.knows(exe_path) {
            return false;
        }
        self.programs.insert(Self::key(exe_path), had.filter(|endpoint| !is_ours(endpoint)));
        true
    }

    /// The endpoint the program at `exe_path` had as its own before it was
    /// moved; `None` if it had none or is not in the book.
    pub fn had(&self, exe_path: &str) -> Option<&str> {
        self.programs.get(&Self::key(exe_path))?.as_deref()
    }

    /// Give back every program in the book that is no longer to be in an
    /// own output (`wanted`) what it had. `set` puts it back through the
    /// program's processes and says whether Windows took it (not while the
    /// program is closed or holds no audio session to ask through). Given
    /// back, it leaves the book; a program whose file is gone from the disk
    /// (`exists`) leaves it too, there is nothing to give back to; the rest
    /// stay, to be tried again at the next look or start. Returns whether
    /// the book changed.
    pub fn give_back(&mut self, wanted: &[OwnCable], exists: impl Fn(&str) -> bool, mut set: impl FnMut(&str, Option<&str>) -> bool) -> bool {
        let before = self.programs.len();
        self.programs.retain(|program, had| {
            let still_wanted = wanted.iter().any(|cable| Self::key(&cable.exe_path) == *program);
            still_wanted || (exists(program) && !set(program, had.as_deref()))
        });
        self.programs.len() != before
    }

    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(id: Id) -> SourceSpec {
        SourceSpec { id, kind: SourceKind::App { exe_path: r"C:\p\chrome.exe".into() }, gain: 0.5, muted: true, channels: ChannelMode::default(), pair: 0, fx: Default::default(), branches: Vec::new() }
    }

    /// Sources `sources`, all played on to `device`.
    fn on(device: &str, sources: &[Id]) -> HashMap<Id, String> {
        sources.iter().map(|source| (*source, device.to_owned())).collect()
    }

    #[test]
    fn a_program_that_plays_into_its_own_output_is_taken_from_it_and_played_on() {
        let mut graph = GraphSpec { sources: vec![program(7), program(8), program(9)], ..GraphSpec::default() };
        let standing = HashMap::from([
            (7, Standing { playback: Some("p7".into()), recording: Some("r7".into()), in_use: true }),
            // Plugged in, but the program plays elsewhere: taken as before.
            (8, Standing { playback: Some("p8".into()), recording: Some("r8".into()), in_use: false }),
        ]);
        apply(&mut graph, &standing, &on("headphones", &[7, 8, 9]), &[]);
        assert_eq!(graph.sources[0].kind, SourceKind::Device { endpoint: "r7".into() });
        // The user's own volume and mute of the source stay on the source.
        assert!(graph.sources[0].muted && graph.sources[0].gain == 0.5);
        assert!(matches!(graph.sources[1].kind, SourceKind::App { .. }) && matches!(graph.sources[2].kind, SourceKind::App { .. }));
        // Its cable is played on all the same, for when the program comes.
        assert!(graph.sources.iter().any(|s| s.id == HEARD + 8) && !graph.sources.iter().any(|s| s.id == HEARD + 9));
        // Played on to the user as it comes, whatever the source is set to.
        let copy = graph.sources.iter().find(|s| s.id == HEARD + 7).expect("no copy to hear");
        assert!(copy.kind == SourceKind::Device { endpoint: "r7".into() } && !copy.muted && copy.gain == 1.0);
        assert_eq!(graph.sinks.len(), 1);
        assert_eq!(graph.sinks[0].kind, SinkKind::Device { endpoint: "headphones".into() });
        assert!(graph.links.len() == 2 && graph.links[0].source == HEARD + 7 && graph.links.iter().all(|link| link.sink == HEARD_ON));
        // One asked not to be played on to the user is taken all the same.
        let mut graph = GraphSpec { sources: vec![program(7)], ..GraphSpec::default() };
        apply(&mut graph, &standing, &on("headphones", &[7]), &[7]);
        assert!(matches!(graph.sources[0].kind, SourceKind::Device { .. }) && graph.sources.len() == 1 && graph.sinks.is_empty() && graph.links.is_empty());
    }

    #[test]
    fn a_cable_that_hands_its_sound_over_is_taken_from_inside_and_played_on_promptly() {
        // The cable of source 70 hands over what is played into it; that of
        // source 71 has nothing to do it with.
        let _handover = Handover::new(cable_id(70), 48_000).expect("no handover");
        let mut graph = GraphSpec { sources: vec![program(70), program(71)], ..GraphSpec::default() };
        let standing = HashMap::from([
            (70, Standing { playback: Some("p70".into()), recording: Some("r70".into()), in_use: true }),
            (71, Standing { playback: Some("p71".into()), recording: Some("r71".into()), in_use: true }),
        ]);
        apply(&mut graph, &standing, &on("headphones", &[70, 71]), &[]);
        let kind = |id: Id| graph.sources.iter().find(|s| s.id == id).expect("no such source").kind.clone();
        let [to_source, to_user] = inlets_of(cable_id(70));
        assert_ne!(to_source, to_user, "an inlet has one reader");
        assert_eq!(kind(70), SourceKind::Inlet { name: to_source });
        assert_eq!(kind(HEARD + 70), SourceKind::Inlet { name: to_user });
        // Recorded back from Windows, as before.
        assert_eq!(kind(71), SourceKind::Device { endpoint: "r71".into() });
        assert_eq!(kind(HEARD + 71), SourceKind::Device { endpoint: "r71".into() });
        assert!(graph.sinks[0].prompt, "what the user waits to hear is not played promptly");
        // The numbers of own outputs are told from the cables a user makes.
        assert!(is_own(cable_id(70)) && !is_own(1) && !is_own(70));
    }

    #[test]
    fn what_is_played_into_an_own_output_reaches_both_who_take_it() {
        use linemix_cable::Tap;
        let handover = Handover::new(cable_id(72), 48_000).expect("no handover");
        let inlets = inlets_of(cable_id(72)).map(|name| inlet::find(&name).expect("not opened"));
        handover.sound(&[0.5, -0.5]);
        assert!(inlets.iter().all(|inlet| inlet.rate() == 48_000 && !inlet.is_stopped()));
        handover.stopped();
        assert!(inlets.iter().all(|inlet| inlet.is_stopped()));
    }

    #[test]
    fn with_no_program_in_its_own_output_nothing_is_added() {
        let mut graph = GraphSpec { sources: vec![program(7)], ..GraphSpec::default() };
        apply(&mut graph, &HashMap::new(), &on("headphones", &[7]), &[]);
        assert!(graph.sinks.is_empty() && graph.links.is_empty() && graph.sources.len() == 1);
        // And with nowhere to play it on, it is still taken.
        let standing = HashMap::from([(7, Standing { playback: None, recording: Some("r7".into()), in_use: true })]);
        apply(&mut graph, &standing, &HashMap::new(), &[]);
        assert!(matches!(graph.sources[0].kind, SourceKind::Device { .. }) && graph.sinks.is_empty());
    }

    #[test]
    fn only_a_program_whose_whole_sound_is_asked_for_has_an_own_output() {
        let read = |json: serde_json::Value| serde_json::from_value::<Source>(json).unwrap();
        // A source as every file before 1.0.5 has it: taken as it always
        // was, with nothing plugged in for it and nothing delayed.
        let old = read(serde_json::json!({ "id": 284, "kind": { "type": "app", "exe_path": r"C:\p\chrome.exe" }, "name": "Chrome" }));
        assert_eq!(old.sound, ProgramSound::Usual);
        assert_eq!(cable_of(&old), None);
        assert!(!serde_json::to_string(&old).unwrap().contains("sound"), "the usual way is not written out");
        for (sound, name) in [(ProgramSound::Whole, "whole"), (ProgramSound::WholeUnheard, "whole_unheard")] {
            let source = read(serde_json::json!({ "id": 284, "kind": { "type": "app", "exe_path": r"C:\p\chrome.exe" }, "name": "Chrome", "sound": name }));
            assert_eq!(source.sound, sound);
            let cable = cable_of(&source).expect("no own output");
            assert!(cable.id >= OWN_CABLE && cable.source == 284 && cable.name.starts_with(NAME));
        }
        // Not a program: nothing, whatever it says.
        let microphone = read(serde_json::json!({ "id": 2, "kind": { "type": "device", "endpoint": "e" }, "name": "Mic", "sound": "whole" }));
        assert_eq!(cable_of(&microphone), None);
    }

    #[test]
    fn a_second_whole_source_of_one_program_is_taken_the_usual_way() {
        let config: Config = serde_json::from_value(serde_json::json!({ "sources": [
            { "id": 1, "kind": { "type": "app", "exe_path": r"C:\p\Chrome.exe" }, "name": "Chrome", "sound": "whole" },
            { "id": 2, "kind": { "type": "app", "exe_path": r"c:\P\chrome.EXE" }, "name": "Chrome again", "sound": "whole_unheard" },
            { "id": 3, "kind": { "type": "app", "exe_path": r"C:\p\msedge.exe" }, "name": "Edge", "sound": "whole" },
        ] }))
        .unwrap();
        let wanted = wanted(&config);
        assert_eq!(wanted.iter().map(|cable| cable.source).collect::<Vec<_>>(), [1, 3]);
        // Told apart from what is plugged in without reading any names.
        assert!(!asks_other_than(&config, &wanted));
        assert!(asks_other_than(&config, &wanted[..1]) && asks_other_than(&config, &[]));
        let mut moved = wanted.clone();
        moved[1].exe_path = r"C:\q\msedge.exe".into();
        assert!(asks_other_than(&config, &moved));
    }

    #[test]
    fn two_programs_with_different_devices_are_each_played_on_to_their_own() {
        let mut graph = GraphSpec { sources: vec![program(7), program(8), program(9)], ..GraphSpec::default() };
        let standing: HashMap<Id, Standing> = [7, 8, 9].map(|id| (id, Standing { playback: Some(format!("p{id}")), recording: Some(format!("r{id}")), in_use: true })).into();
        let heard_on = HashMap::from([(7, "speakers".to_owned()), (8, "headphones".to_owned()), (9, "speakers".to_owned())]);
        apply(&mut graph, &standing, &heard_on, &[]);
        // One output for each device, the first numbered as always.
        assert_eq!(graph.sinks.len(), 2);
        assert!(graph.sinks.iter().all(|sink| sink.prompt));
        let device = |sink: Id| graph.sinks.iter().find(|s| s.id == sink).map(|s| s.kind.clone());
        assert_eq!(device(HEARD_ON), Some(SinkKind::Device { endpoint: "speakers".into() }));
        assert_eq!(device(HEARD_ON + 1), Some(SinkKind::Device { endpoint: "headphones".into() }));
        let played_on = |source: Id| graph.links.iter().find(|link| link.source == HEARD + source).map(|link| link.sink);
        assert_eq!((played_on(7), played_on(8), played_on(9)), (Some(HEARD_ON), Some(HEARD_ON + 1), Some(HEARD_ON)));
    }

    #[test]
    fn the_ids_of_what_plays_programs_on_never_meet() {
        // Sources count up from 1 and never reach `core::CABLE_FX`; there
        // are never as many devices as that either.
        let highest = crate::core::CABLE_FX - 1;
        let copies = HEARD + 1..=HEARD + highest;
        let lines = HEARD_LINK + 1..=HEARD_LINK + highest;
        let outputs = HEARD_ON..=HEARD_ON + highest;
        assert!(copies.end() < lines.start() && lines.end() < outputs.start());
        assert!(crate::core::SILENCE + highest < HEARD);
    }

    const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";

    fn cable_for(exe_path: &str) -> OwnCable {
        OwnCable { source: 1, id: cable_id(1), name: format!("{NAME}Edge"), exe_path: exe_path.to_owned() }
    }

    #[test]
    fn what_a_program_had_is_remembered_once_and_never_as_our_own_cable() {
        let ours = |endpoint: &str| endpoint == "our cable";
        let mut book = Moved::default();
        assert!(book.remember(EDGE, Some("headphones".into()), ours));
        // Moved already: Windows now says its cable, which is not kept.
        assert!(!book.remember(&EDGE.to_uppercase(), Some("our cable".into()), ours));
        assert_eq!(book.had(EDGE), Some("headphones"));
        // One of our own outputs left behind (by a run that died) is no
        // device of its own: it is given back to where Windows plays.
        let mut book = Moved::default();
        assert!(book.remember(EDGE, Some("our cable".into()), ours));
        assert!(book.knows(EDGE) && book.had(EDGE).is_none());
    }

    #[test]
    fn a_program_is_given_back_what_it_had_and_kept_until_it_is() {
        let mut book = Moved::default();
        book.remember(EDGE, Some("headphones".into()), |_| false);
        book.remember(r"C:\p\chrome.exe", None, |_| false);
        // Still in an own output: nothing is set.
        let mut asked = Vec::new();
        let changed = book.give_back(&[cable_for(EDGE), cable_for(r"C:\P\CHROME.EXE")], |_| true, |program, had| {
            asked.push((program.to_owned(), had.map(str::to_owned)));
            true
        });
        assert!(!changed && asked.is_empty());
        // Edge no longer: it is given back exactly what it had, but it is
        // not running, and stays in the book for the next look.
        let changed = book.give_back(&[cable_for(r"C:\p\chrome.exe")], |_| true, |program, had| {
            asked.push((program.to_owned(), had.map(str::to_owned)));
            false
        });
        assert!(!changed && book.knows(EDGE));
        assert_eq!(asked, [(EDGE.to_lowercase(), Some("headphones".to_owned()))]);
        // Windows takes it: out of the book.
        assert!(book.give_back(&[cable_for(r"C:\p\chrome.exe")], |_| true, |_, _| true));
        assert!(!book.knows(EDGE) && book.knows(r"C:\p\chrome.exe"));
        // A program gone from the disk leaves the book unasked.
        let changed = book.give_back(&[], |_| false, |_, _| panic!("asked about a program that is gone"));
        assert!(changed && book.is_empty());
    }

    #[test]
    fn the_book_is_read_back_as_it_was_written() {
        let dir = std::env::temp_dir().join(format!("linemix-moved-{}", std::process::id()));
        let path = dir.join("moved-programs.json");
        let mut book = Moved::default();
        book.remember(EDGE, Some("headphones".into()), |_| false);
        book.remember(r"C:\p\chrome.exe", None, |_| false);
        book.write(&path).unwrap();
        assert_eq!(Moved::read(&path), book);
        assert!(!dir.join("moved-programs.json.tmp").exists(), "temporary file left behind");
        // Damaged or missing: an empty book, not a failure.
        std::fs::write(&path, "{ not json").unwrap();
        assert!(Moved::read(&path).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(Moved::read(&path).is_empty());
    }
}
