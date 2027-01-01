//! The application state shared by the window, the tray and the hotkey
//! listener: the saved configuration plus the running engine.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use linemix_engine::{
    BranchSpec, ChainSpec, Effect, Engine, GraphSpec, Id, LinkSpec, ListenSpec, ListenTarget, SinkKind, SinkSpec, SourceKind,
    SourceSpec, fx::FIT_BANDS,
};

use crate::cables::Cables;
use crate::config::{
    Attached, Attachment, Block, Cable, Config, Moving, FxPreset, Hotkey, HotkeyMode, Link, MAX_CABLES, MAX_PRESETS, Owner,
    Sink, Source,
};
use crate::hotkeys::Hotkeys;
use crate::keys::Combo;

pub struct Core {
    pub config: Config,
    pub engine: Engine,
    pub cables: Cables,
    /// What the hotkeys are holding right now.
    keys: Hotkeys,
    /// The keys the listener was last told of, and how it is told: it keeps
    /// them from other programs and reads the mouse only while a key needs it.
    keys_told: Vec<(Id, Hotkey)>,
    tell_keys: Option<Box<dyn Fn() + Send>>,
    /// When the configuration last changed without being saved.
    unsaved_since: Option<Instant>,
    /// The id a hotkey is being recorded for, if the user is assigning one.
    pub recording: Option<Id>,
    /// Quit with the cables kept in Windows (`Settings::cables_stay`): the
    /// cables run, nothing else does until the program is started again.
    resting: bool,
    /// What effects measured that no window has asked for yet: taken out of
    /// the engine while the fits of channel strips were looked for.
    findings_kept: Vec<(Id, u64, Vec<f32>)>,
    /// The rate the ring of the last minutes is sized for.
    rewind_rate: u32,
    /// Where the last minutes of the chosen output are kept, and which
    /// output that is.
    rewind: Option<Arc<linemix_engine::rewind::Rewind>>,
    rewind_of: Option<Id>,
    /// The line being listened to. Not saved: the application never starts
    /// up playing something into your headphones.
    listen: Option<ListenTarget>,
    /// What was being listened to in each profile that is not live, to pick
    /// up again on switching back. Not saved either.
    listens: HashMap<Id, Id>,
    /// What the log last said of listening in (what, and on which device),
    /// how it last said it went, and what changed it next (for the log).
    listen_said: Option<(ListenTarget, Option<String>)>,
    listen_status_said: linemix_engine::ListenStatus,
    listen_why: &'static str,
    /// What the log last said of the programs taken as sources.
    programs_said: String,
    /// The devices Windows has now, for lines that fall back to the
    /// default one while their own is away; `None` until first told.
    present: Option<Present>,
    /// Every endpoint seen this run to be one of the cables', with the
    /// cable's number: kept when the endpoint goes, since a cable renamed is
    /// a new device to Windows, and its lines are moved on to it by that.
    cable_endpoints: HashMap<String, u32>,
    /// The devices last told of (`set_devices`), to look at again.
    devices_seen: Vec<linemix_engine::DeviceInfo>,
    /// Since when some endpoint has been on a cable Windows cannot name yet,
    /// and when that was last looked at; `None` while all are known.
    cables_unsettled: Option<(Instant, Instant)>,
    /// Sources and outputs playing on Windows' default device for now, with
    /// that device's endpoint.
    pub on_fallback: HashMap<Id, String>,
    /// The programs' own outputs: the cables asked for, how each stands in
    /// Windows and the device each program is played on to (by source), and
    /// the book of the programs moved, with what they had.
    own_cables: Vec<crate::own_output::OwnCable>,
    own: HashMap<Id, crate::own_output::Standing>,
    heard_on: HashMap<Id, String>,
    moved: crate::own_output::Moved,
    /// Plays the sounds that answer keys, and the pair it has ready.
    cues: linemix_engine::CuePlayer,
    /// The soundboards of the running lines: how each stands, and the
    /// user's own hearing of them (see `crate::boards`).
    boards: HashMap<linemix_engine::BoardId, crate::boards::Standing>,
    pads: linemix_engine::PadMonitor,
    /// What `lines_now` said when the soundboards were last followed.
    lines_seen: crate::boards::LinesState,
    sounds_feed_back: bool,
    /// When a sound of theirs was last asked anything of: what came of it is
    /// told a moment later.
    pads_asked: std::cell::Cell<Option<Instant>>,
    cue_sounds: Option<(CueKey, [Arc<linemix_engine::CueSound>; 2])>,
    /// Writes the config on a thread of its own.
    saver: Saver,
}

/// Writes configs to the disk on a thread of its own, the newest only.
#[derive(Default)]
struct Saver {
    sender: Option<crossbeam_channel::Sender<crate::config::Encoded>>,
}

impl Saver {
    fn save(&mut self, encoded: crate::config::Encoded) {
        let encoded = match &self.sender {
            Some(sender) => match sender.send(encoded) {
                Ok(()) => return,
                Err(error) => error.into_inner(),
            },
            None => encoded,
        };
        let (sender, receiver) = crossbeam_channel::unbounded::<crate::config::Encoded>();
        let spawned = std::thread::Builder::new().name("linemix-save".into()).spawn(move || {
            while let Ok(mut encoded) = receiver.recv() {
                // Only the newest of those waiting is worth writing.
                while let Ok(newer) = receiver.try_recv() {
                    encoded = newer;
                }
                // A failed write is tried again a little later, unless a
                // newer config comes meanwhile.
                while let Err(error) = encoded.write() {
                    log::error!("could not save config: {error}");
                    match receiver.recv_timeout(SAVE_RETRY) {
                        Ok(newer) => encoded = newer,
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        });
        match spawned {
            Ok(_) => {
                let _ = sender.send(encoded);
                self.sender = Some(sender);
            }
            // No thread to be had: written here, as before.
            Err(_) => {
                if let Err(error) = encoded.write() {
                    log::error!("could not save config: {error}");
                }
            }
        }
    }
}

/// How many files of the last minutes are being written just now.
static WRITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts for one of them for as long as it is kept.
struct Writing;

impl Writing {
    fn begin() -> Self {
        WRITING.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Wait for the last minutes that were asked for to be in their file, `most`
/// at the longest: quit right after the key was pressed, the program would
/// leave half a recording behind.
pub fn finish_files(most: Duration) {
    let give_up = Instant::now() + most;
    while WRITING.load(std::sync::atomic::Ordering::Acquire) > 0 && Instant::now() < give_up {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What a pair of hotkey sounds was made from.
type CueKey = (linemix_engine::CueStyle, Option<String>, Option<String>);

/// The devices there are, by direction, and the default one of each.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Present {
    /// The endpoints of LineMix's own cables, both ways, with the cable's
    /// number.
    cables: HashMap<String, u32>,
    capture: std::collections::HashSet<String>,
    render: std::collections::HashSet<String>,
    default_capture: Option<String>,
    default_render: Option<String>,
    /// Some endpoint is on a cable's USB device whose serial Windows could
    /// not give yet: which cable it is will be known a moment later.
    unsettled: bool,
}

/// What an endpoint is, as far as telling LineMix's cables apart goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    /// An endpoint of the cable with this USB serial number.
    Cable(String),
    /// On a cable's USB device, whose serial Windows cannot give yet (just
    /// plugged in).
    NotYet,
    /// Anything else.
    Other,
}

/// What Windows says of `device` now: whose cable's it is, by the USB
/// serial number in the instance id of the device it is on (each cable has
/// its own, see `CableSpec::serial`), found from the hardware the endpoint
/// names, or else by a walk up from the endpoint itself.
pub fn lookup_cable(device: &linemix_engine::DeviceInfo) -> Lookup {
    use linemix_cable::defaults::{cable_serial_of, cable_serial_of_hardware, is_cable_hardware};
    let ours = is_cable_hardware(&device.hardware);
    // An endpoint naming other hardware is not on a cable: no walk through
    // the device tree for it.
    let serial = cable_serial_of_hardware(&device.hardware).or_else(|| (ours || device.hardware.is_empty()).then(|| cable_serial_of(&device.id)).flatten());
    match serial {
        Some(serial) => Lookup::Cable(serial),
        None if ours => Lookup::NotYet,
        None => Lookup::Other,
    }
}

impl Present {
    /// From the list Windows gave. A default that is one of LineMix's own
    /// cables is no fallback: sound would go round in a circle.
    /// `cables` are the cables' numbers and USB serial numbers;
    /// `lookup` tells whose an endpoint is (see `lookup_cable`).
    pub fn of(devices: &[linemix_engine::DeviceInfo], cables: &[(u32, String)], lookup: impl Fn(&linemix_engine::DeviceInfo) -> Lookup) -> Self {
        use linemix_engine::Flow;
        let mut owned: HashMap<&str, u32> = HashMap::new();
        // On a cable whose serial is not known yet: no fallback either.
        let mut not_yet: std::collections::HashSet<&str> = std::collections::HashSet::new();
        // Looking a device up takes a walk through Windows' device tree:
        // none is needed without cables.
        if !cables.is_empty() {
            for device in devices {
                match lookup(device) {
                    Lookup::Cable(serial) => {
                        if let Some((id, _)) = cables.iter().find(|(_, own)| own.eq_ignore_ascii_case(&serial)) {
                            owned.insert(device.id.as_str(), *id);
                        }
                    }
                    Lookup::NotYet => {
                        not_yet.insert(device.id.as_str());
                    }
                    Lookup::Other => {}
                }
            }
        }
        let is_cable = |device: &linemix_engine::DeviceInfo| owned.contains_key(device.id.as_str()) || not_yet.contains(device.id.as_str());
        let default = |flow: Flow| devices.iter().find(|d| d.flow == flow && d.is_default && !is_cable(d)).map(|d| d.id.clone());
        Self {
            cables: owned.iter().map(|(endpoint, id)| ((*endpoint).to_owned(), *id)).collect(),
            capture: devices.iter().filter(|d| d.flow == Flow::Capture).map(|d| d.id.clone()).collect(),
            render: devices.iter().filter(|d| d.flow == Flow::Render).map(|d| d.id.clone()).collect(),
            default_capture: default(Flow::Capture),
            default_render: default(Flow::Render),
            unsettled: !not_yet.is_empty(),
        }
    }
}

/// See `Core::nowhere_to_hear`; `hearing` is what `Core::hearing_device`
/// says. Not while the devices have not been told yet.
fn nowhere_to_hear(hearing: Option<Option<String>>, present: Option<&Present>) -> bool {
    match (hearing, present) {
        (None, _) => true,
        (Some(Some(device)), Some(present)) => !present.render.contains(&device),
        _ => false,
    }
}

/// Whose endpoint `endpoint` is: a cable's, by `cable_endpoints` (every
/// endpoint seen to be one); another device's, if it is among those
/// `present`; otherwise not known now.
fn owner_of(endpoint: &str, cable_endpoints: &HashMap<String, u32>, present: Option<&Present>) -> Owner {
    if let Some(cable) = cable_endpoints.get(endpoint) {
        return Owner::Cable(*cable);
    }
    match present {
        Some(present) if present.capture.contains(endpoint) || present.render.contains(endpoint) => Owner::Other,
        _ => Owner::Unknown,
    }
}

/// Move every source and output, in every profile, whose endpoint is gone
/// and was one of a cable's (`cable_endpoints`) on to the endpoint that
/// cable has now in the same direction. A renamed cable is a new device to
/// Windows, with new endpoints; its lines go with it. What waits for a
/// device from a file, and an endpoint another line of the same kind is on
/// already, is left alone. Returns whether anything moved.
pub fn follow_cables(config: &mut Config, present: &Present, cable_endpoints: &HashMap<String, u32>) -> bool {
    let here = |endpoint: &str| present.capture.contains(endpoint) || present.render.contains(endpoint);
    // The endpoint cable `cable` has now on the render side or the capture side.
    let now_of = |cable: u32, render: bool| {
        let side = if render { &present.render } else { &present.capture };
        let mut of = present.cables.iter().filter(|(endpoint, id)| **id == cable && side.contains(*endpoint));
        match (of.next(), of.next()) {
            (Some((endpoint, _)), None) => Some(endpoint.clone()),
            _ => None,
        }
    };
    // Where a line on `endpoint` goes, `render` telling the side.
    let moved_to = |endpoint: &str, render: bool| {
        if here(endpoint) {
            return None;
        }
        cable_endpoints.get(endpoint).and_then(|cable| now_of(*cable, render))
    };
    let mut changed = false;
    config.each_setup_mut(|setup| {
        for index in 0..setup.sources.len() {
            let source = &setup.sources[index];
            let (endpoint, render) = match &source.kind {
                SourceKind::Device { endpoint } => (endpoint, false),
                SourceKind::Loopback { endpoint } => (endpoint, true),
                SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => continue,
            };
            if source.awaiting.is_some() {
                continue;
            }
            let Some(new) = moved_to(endpoint, render) else { continue };
            let kind = if render { SourceKind::Loopback { endpoint: new } } else { SourceKind::Device { endpoint: new } };
            if setup.sources.iter().any(|s| s.kind == kind) {
                continue;
            }
            log::info!("source {:?}: its cable is a new device now ({} -> {:?})", source.name, endpoint, kind);
            setup.sources[index].kind = kind;
            changed = true;
        }
        for index in 0..setup.sinks.len() {
            let sink = &setup.sinks[index];
            let SinkKind::Device { endpoint } = &sink.kind;
            if sink.awaiting.is_some() {
                continue;
            }
            let Some(new) = moved_to(endpoint, true) else { continue };
            let kind = SinkKind::Device { endpoint: new };
            if setup.sinks.iter().any(|s| s.kind == kind) {
                continue;
            }
            log::info!("output {:?}: its cable is a new device now ({} -> {:?})", sink.name, endpoint, kind);
            setup.sinks[index].kind = kind;
            changed = true;
        }
    });
    changed
}

/// How often the endpoints of a cable just plugged in are looked at while
/// Windows cannot say yet which cable they are, and for how long at most.
const CABLE_CHECK_EVERY: Duration = Duration::from_millis(500);
const CABLE_CHECK_FOR: Duration = Duration::from_secs(20);

/// How long from `now` until the cables' endpoints are to be looked at
/// again, by when they were first and last found `unsettled`; `None` when
/// nothing waits or it has waited `CABLE_CHECK_FOR`.
fn check_in(unsettled: Option<(Instant, Instant)>, now: Instant) -> Option<Duration> {
    let (since, checked) = unsettled?;
    (now.saturating_duration_since(since) < CABLE_CHECK_FOR).then(|| CABLE_CHECK_EVERY.saturating_sub(now.saturating_duration_since(checked)))
}

/// Take in the devices Windows has now (`lookup` telling whose each is):
/// every endpoint found to be a cable's is noted in `cable_endpoints`, and
/// the lines on one gone are moved on to that cable's endpoints now (see
/// `follow_cables`). Returns what is present, and whether a line moved.
fn note_devices(
    config: &mut Config,
    cable_endpoints: &mut HashMap<String, u32>,
    devices: &[linemix_engine::DeviceInfo],
    lookup: impl Fn(&linemix_engine::DeviceInfo) -> Lookup,
) -> (Present, bool) {
    let cables: Vec<(u32, String)> = config.cables.iter().map(|cable| (cable.id, crate::cables::serial_of(cable))).collect();
    let present = Present::of(devices, &cables, lookup);
    cable_endpoints.extend(present.cables.iter().map(|(endpoint, id)| (endpoint.clone(), *id)));
    let followed = follow_cables(config, &present, cable_endpoints);
    (present, followed)
}

/// How long changes settle before they are written to disk.
const SAVE_DELAY: Duration = Duration::from_millis(600);
/// How long to wait after a failed save before trying again.
const SAVE_RETRY: Duration = Duration::from_secs(10);

/// Ids from here up name the effect chains of virtual cables: this plus the
/// cable's own number. Sources, outputs, blocks and links count up from 1
/// and never get here.
pub const CABLE_FX: Id = 1 << 40;

/// Ids from here up name the sources of silence that blocks with a sound
/// pad and nothing plugged into them run on: this plus the block's id.
/// Made up for the engine only, never saved (see `graph_spec`).
pub const SILENCE: Id = 1 << 42;

/// Whether `block` runs on silence of its own: nothing is plugged into it,
/// and it has a soundboard that has to be heard all the same.
pub fn runs_on_silence(block: &Block) -> bool {
    block.source.is_none() && block.fx.slots.iter().any(|slot| matches!(slot.effect, linemix_engine::Effect::Soundboard(_)))
}

/// Number of colours cables cycle through.
pub const PALETTE_SIZE: usize = linemix_look::theme::PALETTE_SIZE;

impl Core {
    pub fn new(config: Config, engine: Engine, cables: Cables) -> Self {
        let mut core = Self {
            config,
            engine,
            cables,
            keys: Hotkeys::default(),
            keys_told: Vec::new(),
            tell_keys: None,
            unsaved_since: None,
            recording: None,
            resting: false,
            findings_kept: Vec::new(),
            rewind_rate: linemix_engine::rewind::RATE_SIZED_FOR,
            rewind: None,
            rewind_of: None,
            listen: None,
            listens: HashMap::new(),
            listen_said: None,
            listen_status_said: Default::default(),
            listen_why: "",
            programs_said: String::new(),
            present: None,
            cable_endpoints: HashMap::new(),
            devices_seen: Vec::new(),
            cables_unsettled: None,
            on_fallback: HashMap::new(),
            own_cables: Vec::new(),
            own: HashMap::new(),
            heard_on: HashMap::new(),
            // What a run before left moved (closed with a program in its
            // own output, or died) is given back at the first look round.
            moved: crate::own_output::Moved::load(),
            cues: linemix_engine::CuePlayer::new(),
            boards: HashMap::new(),
            pads: linemix_engine::PadMonitor::new(),
            lines_seen: Default::default(),
            sounds_feed_back: false,
            pads_asked: std::cell::Cell::new(None),
            cue_sounds: None,
            saver: Saver::default(),
        };
        core.push_to_engine();
        // Plugged in, and no more: programs a run before left moved are
        // given back at the first look round, not here. This is the thread
        // the window is about to be made on, and asking Windows about
        // programs' sound here would leave the thread using COM in a way a
        // window cannot be made in (measured: LineMix did not start).
        core.plug_cables();
        core
    }

    /// Plug in and out what the setup asks for: the user's cables, and an
    /// output of its own for every program taken as a source.
    fn sync_cables(&mut self) {
        self.note_own_cables();
        // Given back while its cable is still there to be moved out of.
        self.give_back();
        self.cables.sync(&self.config.cables, &self.own_cables);
    }

    /// As [`Self::sync_cables`], without asking Windows about any program.
    fn plug_cables(&mut self) {
        self.note_own_cables();
        self.cables.sync(&self.config.cables, &self.own_cables);
    }

    /// The own outputs the setup asks for now, and none kept of the rest.
    fn note_own_cables(&mut self) {
        // At rest no line runs, and a program played into its own output
        // would be heard by nobody: the programs play where Windows plays.
        let own = if self.resting { Vec::new() } else { crate::own_output::wanted(&self.config) };
        for cable in self.own_cables.iter().filter(|cable| !own.contains(cable)) {
            self.own.remove(&cable.source);
            self.heard_on.remove(&cable.source);
        }
        self.own_cables = own;
    }

    /// Every program LineMix moved that is no longer to be in its own
    /// output plays where it played before again: on the device it had as
    /// its own, or where Windows plays by default. What cannot be given
    /// back now (the program is closed, or has no audio session to ask
    /// Windows through) stays in the book, and is tried again at every look
    /// and at the next start.
    fn give_back(&mut self) {
        if self.moved.is_empty() {
            return;
        }
        let changed = self.moved.give_back(
            &self.own_cables,
            |program| std::path::Path::new(program).exists(),
            |program, had| {
                let pids = session_holders(&linemix_engine::apps::program_sessions(program));
                // Every process asked through has to take it: one that
                // does not was not answered for, and is asked again.
                let not_taken = pids.iter().filter(|pid| !linemix_cable::per_program::set_output(**pid, had)).count();
                !pids.is_empty() && not_taken == 0
            },
        );
        if changed {
            self.moved.save();
        }
    }

    /// Every program plays where it played before LineMix again: LineMix is
    /// being closed, and the cables go with it. What could not be given
    /// back is in the book for the next start.
    pub fn give_programs_back(&mut self) {
        self.own_cables.clear();
        self.own.clear();
        self.heard_on.clear();
        self.give_back();
    }

    /// See how the programs' own outputs stand in Windows, and move each
    /// program that runs into its own. Returns whether anything changed
    /// that the lines have to be told.
    fn look_at_own_outputs(&mut self) -> bool {
        use crate::own_output::Standing;
        let mut standing: HashMap<Id, Standing> = HashMap::new();
        let mut heard_on: HashMap<Id, String> = HashMap::new();
        let mut book_changed = false;
        if !self.own_cables.is_empty() {
            let render: Vec<linemix_engine::DeviceInfo> = linemix_engine::list_devices()
                .unwrap_or_default()
                .into_iter()
                .filter(|device| device.flow == linemix_engine::Flow::Render)
                .collect();
            let is_own_output = |device: &linemix_engine::DeviceInfo| {
                device.adapter.starts_with(crate::own_output::NAME) || device.name.starts_with(crate::own_output::NAME)
            };
            // The device Windows plays on by default.
            let default = render.iter().find(|device| device.is_default && !is_own_output(device)).map(|device| device.id.clone());
            for cable in &self.own_cables {
                if self.cables.state(cable.id) != Some(crate::cables::CableState::On) {
                    continue;
                }
                let mut now = self.own.get(&cable.source).cloned().unwrap_or_default();
                if now.playback.is_none() || now.recording.is_none() {
                    (now.playback, now.recording) = linemix_cable::defaults::endpoints_of(&crate::cables::own_serial(cable));
                }
                if let Some(playback) = &now.playback {
                    // Asked through the processes that hold the program's
                    // sessions: Windows answers for no other (see
                    // `per_program`). A program that has played nothing yet
                    // has none, and cannot be moved yet: it is, at the first
                    // look after its first sound, and Windows keeps the
                    // setting for its next starts.
                    let sessions = linemix_engine::apps::program_sessions(&cable.exe_path);
                    let pids = session_holders(&sessions);
                    // What it has is written down before it is moved, and
                    // only once: it is moved only if that could be read.
                    if !self.moved.knows(&cable.exe_path)
                        && let Some(had) = pids.iter().find_map(|pid| linemix_cable::per_program::output_of(*pid).ok())
                    {
                        let is_ours = |endpoint: &str| {
                            endpoint.eq_ignore_ascii_case(playback) || render.iter().any(|device| device.id.eq_ignore_ascii_case(endpoint) && is_own_output(device))
                        };
                        book_changed |= self.moved.remember(&cable.exe_path, had, is_ours);
                    }
                    if self.moved.knows(&cable.exe_path) {
                        for pid in &pids {
                            linemix_cable::per_program::set_output(*pid, Some(playback));
                        }
                    }
                    // Taken from its own output unless it plays, and only
                    // elsewhere: into a device chosen in its own settings.
                    now.in_use = sessions.iter().any(|session| session.endpoint.eq_ignore_ascii_case(playback)) || !sessions.iter().any(|session| session.playing);
                }
                // Played on to the device it had as its own, if that is
                // here; else to the one Windows plays on by default.
                let had = self.moved.had(&cable.exe_path).and_then(|had| render.iter().find(|device| device.id.eq_ignore_ascii_case(had) && !is_own_output(device)));
                if let Some(device) = had.map(|device| device.id.clone()).or_else(|| default.clone()) {
                    heard_on.insert(cable.source, device);
                }
                standing.insert(cable.source, now);
            }
        }
        if book_changed {
            self.moved.save();
        }
        let changed = standing != self.own || heard_on != self.heard_on;
        self.own = standing;
        self.heard_on = heard_on;
        changed
    }

    /// Call after changing `config.cables`: plugs and unplugs as needed.
    pub fn commit_cables(&mut self) {
        // A cable taken away takes its endpoints with it: a new one given
        // its number later is another cable, which its lines do not follow.
        let cables = &self.config.cables;
        self.cable_endpoints.retain(|_, id| cables.iter().any(|cable| cable.id == *id));
        self.sync_cables();
        // Their effects are set there, the keys held right now counted.
        self.push_to_engine();
        self.keys_may_have_changed();
        self.unsaved_since.get_or_insert_with(Instant::now);
    }

    /// Have `tell` called whenever a key is given, taken away or changed, by
    /// whatever way: in its editor, or together with what it works.
    pub fn tell_keys_to(&mut self, tell: impl Fn() + Send + 'static) {
        self.tell_keys = Some(Box::new(tell));
    }

    fn keys_may_have_changed(&mut self) {
        if !self.config.bindings().eq(self.keys_told.iter().copied()) {
            self.keys_told = self.config.bindings().collect();
            if let Some(tell) = &self.tell_keys {
                tell();
            }
        }
    }

    /// Remember which default-device roles the user has given to cables,
    /// as the cables' worker has decided them (see `linemix_cable::roles`:
    /// a role Windows gave a cable by itself is not one).
    pub fn note_cable_roles(&mut self) {
        let mut changed = false;
        for cable in &mut self.config.cables {
            if let Some(roles) = self.cables.roles(cable.id)
                && cable.enabled
                && roles != cable.default_roles
            {
                cable.default_roles = roles;
                changed = true;
            }
        }
        if changed {
            self.unsaved_since.get_or_insert_with(Instant::now);
        }
    }

    /// Create a cable, switched off. Returns `None` at the limit.
    pub fn add_cable(&mut self) -> Option<u32> {
        if self.config.cables.len() >= MAX_CABLES {
            return None;
        }
        // The lowest free number, so cables keep familiar names and Windows
        // recognises a cable that is recreated.
        let id = (1..).find(|id| !self.config.cables.iter().any(|c| c.id == *id))?;
        self.config.cables.push(Cable {
            id,
            name: self.config.new_cable_name(id),
            quality: Default::default(),
            enabled: false,
            default_roles: 0,
            fx: Default::default(),
        });
        self.commit_cables();
        Some(id)
    }

    pub fn source_muted(&self, source: &Source) -> bool {
        self.keys.muted(source.id, source.muted, &source.hotkey)
    }

    pub fn sink_muted(&self, sink: &Sink) -> bool {
        self.keys.muted(sink.id, sink.muted, &sink.hotkey)
    }

    /// Whether a cable is muted right now: by its own switch or key, or
    /// because it leaves a block that its switch has not selected.
    pub fn link_muted(&self, link: &Link) -> bool {
        self.keys.muted(link.id, link.muted, &link.hotkey) || self.config.block_silenced(link.source)
    }

    /// Whether a block's effects are bypassed right now, taking a held hotkey
    /// into account (see `Hotkeys::block_bypassed`).
    pub fn block_bypassed(&self, block: &Block) -> bool {
        self.keys.block_bypassed(&self.config, block)
    }

    fn push_to_engine(&mut self) {
        // A synth that plays from a keyboard has its MIDI inputs opened
        // here too (the window may be hidden, and never look for them).
        self.listen_for_keys();
        // The cables' own effects, with keys held right now counted.
        for cable in &self.config.cables {
            self.cables.set_fx(cable.id, &held_effects(&cable.fx, &self.keys));
        }
        if self.resting {
            // Quit, the cables kept: no line runs.
            self.say_listen(None);
            self.engine.apply(&GraphSpec { latency_ms: self.config.settings.latency_ms, ..GraphSpec::default() });
            self.rewind = None;
            self.rewind_of = None;
            self.engine.set_rewind(None, None);
            self.boards.clear();
            self.pads.set(None, 0.0, Vec::new());
            return;
        }
        let mut graph = graph_spec(&self.config, &self.keys, self.listen);
        if let Some(listen) = &mut graph.listen {
            // Never into a cable by itself (see `hearing_device`); nowhere
            // is said as an empty endpoint, which the engine opens none for.
            listen.endpoint = self.hearing_device().unwrap_or_else(|| Some(String::new()));
        }
        self.say_listen(graph.listen.as_ref());
        self.say_programs(&graph);
        self.on_fallback = self.present.as_ref().map(|present| use_fallbacks(&self.config, &mut graph, present)).unwrap_or_default();
        crate::own_output::apply(&mut graph, &self.own, &self.heard_on, &crate::own_output::unheard(&self.config));
        if !self.config.settings.keep_cables_awake
            && let Some(present) = &self.present
        {
            for sink in &mut graph.sinks {
                let SinkKind::Device { endpoint } = &sink.kind;
                sink.sleeps_with = present.cables.get(endpoint).copied();
            }
        }
        let none = HashMap::new();
        let carrying = hold_voices_folded(&mut graph, self.present.as_ref().map_or(&none, |present| &present.cables));
        self.cables.carry_voices(&carrying);
        let to_line = self.follow_boards(&graph);
        self.engine.apply(&graph);
        for ((owner, slot), playing) in to_line {
            crate::boards::join(&playing, |pad, action| self.line_action(owner, slot, pad, action));
        }
        self.keep_rewind();
    }

    /// Whom the soundboards reach in `graph`, and those among them the user
    /// is to hear apart from their lines. Returned is what the user was
    /// hearing of those whose lines are to go on with it, once they have
    /// `graph`: sound, how far through, paused.
    fn follow_boards(&mut self, graph: &GraphSpec) -> Vec<(linemix_engine::BoardId, crate::boards::Playing)> {
        use crate::boards::{Lines, feeds_back, heard_apart, moves, standings};
        // Nowhere is an empty endpoint: nothing opens it.
        let hearing = self.hearing_device().unwrap_or_else(|| Some(String::new()));
        self.lines_seen = self.lines_now();
        let none = HashMap::new();
        let lines = Lines {
            graph,
            hearing: hearing.as_deref().filter(|endpoint| !endpoint.is_empty()),
            cables: self.present.as_ref().map_or(&none, |present| &present.cables),
            state: &self.lines_seen,
        };
        let boards = standings(&self.config, &self.keys, &lines);
        self.sounds_feed_back = feeds_back(&lines);
        let heard = if self.sounds_feed_back { Vec::new() } else { heard_apart(&self.config, &boards) };
        let was_heard = boards.keys().filter(|board| self.pads.hears(**board)).copied().collect();
        let (to_user, to_line) = moves(&self.boards, &boards, &was_heard, &heard.iter().map(|(board, _)| *board).collect());
        self.boards = boards;
        let to_user: Vec<_> = to_user.into_iter().map(|board| (board, self.line_playing(board.0, board.1))).collect();
        let to_line = to_line.into_iter().map(|board| (board, self.pads.playing(board))).collect();
        self.pads.set(hearing.as_deref(), self.config.settings.listen_gain, heard);
        for (board, playing) in to_user {
            crate::boards::join(&playing, |pad, action| self.pads.act(board, pad, action));
        }
        to_line
    }

    /// The microphones that are there but give no sound at all, with their
    /// names.
    pub fn silent_microphones(&self) -> Vec<(Id, String)> {
        let status = self.engine.status();
        let hangs = |id: &Id| status.get(id) == Some(&linemix_engine::NodeStatus::Silent);
        self.config.sources.iter().filter(|source| hangs(&source.id)).map(|source| (source.id, source.name.clone())).collect()
    }

    /// How the lines run now, as far as the soundboards go by it.
    fn lines_now(&self) -> crate::boards::LinesState {
        use linemix_engine::{ListenStatus, NodeStatus};
        let not_listening = self.listen.is_some() && matches!(self.engine.listen_status(), ListenStatus::Waiting | ListenStatus::NoDevice | ListenStatus::Feedback);
        let gone = self.engine.status().into_iter().filter(|(_, status)| matches!(status, NodeStatus::Missing | NodeStatus::Error(_))).map(|(id, _)| id).collect();
        let (mut asleep, recorded) = self.engine.sleepers();
        asleep.extend(self.config.cables.iter().filter(|cable| !recorded.contains(&cable.id)).map(|cable| CABLE_FX + Id::from(cable.id)));
        crate::boards::LinesState { gone, asleep, not_listening }
    }

    /// Look at how the running lines stand, for the soundboards on them.
    fn look_at_lines(&mut self) {
        if !self.resting && !self.boards.is_empty() && self.lines_now() != self.lines_seen {
            self.push_to_engine();
        }
    }

    /// Whether what the user's listening device plays is taken into a line,
    /// so that the sounds are not played to the user (see `boards::feeds_back`).
    pub fn sounds_feed_back(&self) -> bool {
        self.sounds_feed_back
    }

    /// How the soundboard in slot `slot` of the chain of `owner` stands in
    /// the running lines; `None` if there is none there.
    pub fn board_standing(&self, owner: Id, slot: u64) -> Option<crate::boards::Standing> {
        self.boards.get(&(owner, slot)).copied()
    }

    /// Keep the last minutes of the output the settings name, in a ring of
    /// the length they ask (made again only when that or the output changes).
    fn keep_rewind(&mut self) {
        let sink = self.config.rewind_output();
        let seconds = self.config.settings.rewind_minutes.clamp(1, crate::config::MAX_REWIND_MINUTES) * 60;
        // Sized for the output's own rate once it is known (at 192 kHz a
        // ring sized for 48 kHz held a quarter of the minutes promised).
        // A ring just made has heard no rate yet: the last one known holds.
        match self.rewind.as_ref().map_or(0, |rewind| rewind.rate()) {
            0 => {}
            rate => self.rewind_rate = rate,
        }
        let frames = seconds as usize * self.rewind_rate as usize;
        let kept = self.rewind.as_ref().map(|rewind| (self.rewind_of, rewind.frames()));
        if !ring_goes_on(kept, sink, frames) {
            // Said once, not at every key pressed while memory is short.
            let news = kept.is_some() || self.rewind_of != sink;
            // The old ring is let go of before the new one is made, by the
            // output's thread too: both at once were twice the memory.
            self.rewind = None;
            self.engine.set_rewind(None, None);
            self.rewind = sink.and_then(|_| linemix_engine::rewind::Rewind::new(seconds, self.rewind_rate)).map(Arc::new);
            self.rewind_of = sink;
            if sink.is_some() && self.rewind.is_none() && news {
                log::warn!("no memory to keep the last {seconds} s of an output at {} Hz", self.rewind_rate);
            }
        }
        // Every time: an output made anew by a change of the setup has to
        // be given the ring again.
        self.engine.set_rewind(sink, self.rewind.clone());
    }

    /// The ring of the last minutes made again if the output turned out to
    /// run at another rate than it was sized for.
    fn size_rewind(&mut self) {
        if self.rewind.as_ref().is_some_and(|rewind| rewind.rate() != 0 && rewind.rate() != self.rewind_rate) {
            self.keep_rewind();
        }
    }

    /// What nothing tells of when it changes, looked at now and again: a
    /// MIDI keyboard plugged in, the rate the output whose last minutes are
    /// kept turned out to run at. Cheap. Called by the listener's own timer
    /// (see `platform`), whether a window is being drawn or not: the window
    /// used to do this as it drew, by its own clock, and in the tray it
    /// draws nothing and that clock stands still.
    pub fn look_around(&mut self) {
        self.check_cables_if_due();
        self.listen_for_keys();
        self.size_rewind();
        // A source added or taken away since: its own output with it.
        if !self.resting && crate::own_output::asks_other_than(&self.config, &self.own_cables) {
            self.sync_cables();
        } else {
            // Programs that could not be given back yet are tried again.
            self.give_back();
        }
        if self.look_at_own_outputs() {
            self.push_to_engine();
        }
        self.look_at_lines();
    }

    /// Save the last minutes kept as a WAV file in the folder for them, on a
    /// thread of its own, and say so with the "on" sound. Returns the file,
    /// or `None` with nothing kept yet.
    pub fn save_rewind(&mut self) -> Option<std::path::PathBuf> {
        let seconds = self.config.settings.rewind_minutes.clamp(1, crate::config::MAX_REWIND_MINUTES) * 60;
        let rewind = self.rewind.clone().filter(|rewind| !rewind.is_empty())?;
        let folder = rewind_folder();
        let path = folder.join(format!("LineMix {}.wav", local_stamp()));
        let file = path.clone();
        let writing = Writing::begin();
        let _ = std::thread::Builder::new().name("linemix-rewind".into()).spawn(move || {
            let _writing = writing;
            // Taken out of the ring here, not by whoever pressed the key:
            // that one holds everything else up meanwhile (keys, windows),
            // and ten minutes at 192 kHz take a third of a second.
            let (stereo, rate) = rewind.last(seconds);
            // The ring is let go of before the file is written: if it was
            // replaced meanwhile, its memory need not wait for the disk.
            drop(rewind);
            if stereo.is_empty() || rate == 0 {
                log::warn!("the last minutes were not saved: the output changed its format just then, or there is no memory for them");
                return;
            }
            // Never into a file that is there: one of this very second (the
            // key pressed twice) holds the same sound, and two threads
            // writing it a piece at a time would mix their pieces.
            let written = std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::File::create_new(&file))
                .and_then(|mut out| linemix_engine::rewind::write_wav(&mut out, &stereo, rate));
            match written {
                Ok(()) => log::info!("the last {:.0} s saved to {}", stereo.len() as f32 / 2.0 / rate as f32, file.display()),
                Err(error) => log::warn!("could not save the last minutes to {}: {error}", file.display()),
            }
        });
        self.play_cue(true);
        Some(path)
    }

    /// Tell what devices Windows has now (at start and on every change):
    /// lines that fall back to the default device follow, and so do the
    /// lines of a cable renamed, once its new endpoints are known as its.
    pub fn set_devices(&mut self, devices: &[linemix_engine::DeviceInfo]) {
        let (present, followed) = note_devices(&mut self.config, &mut self.cable_endpoints, devices, lookup_cable);
        // A cable just plugged in is listed a moment before Windows can say
        // which it is, and nothing tells when it can: looked at again soon.
        let now = Instant::now();
        self.cables_unsettled = present.unsettled.then(|| (self.cables_unsettled.map_or(now, |(since, _)| since), now));
        if devices != self.devices_seen.as_slice() {
            self.devices_seen = devices.to_vec();
        }
        if followed {
            self.unsaved_since.get_or_insert_with(Instant::now);
        }
        if followed || self.present.as_ref() != Some(&present) {
            self.present = Some(present);
            self.push_to_engine();
        }
    }

    /// How long until the cables' endpoints are to be looked at again, while
    /// some endpoint is on a cable Windows cannot name yet; `None` when
    /// nothing waits (or it waited too long: a device that only looks like a
    /// cable is then left alone until the devices change again).
    pub fn cable_check_in(&self) -> Option<Duration> {
        check_in(self.cables_unsettled, Instant::now())
    }

    /// Look at the devices last told of again if `cable_check_in` says it
    /// is time.
    pub fn check_cables_if_due(&mut self) {
        if self.cable_check_in() == Some(Duration::ZERO) {
            let devices = std::mem::take(&mut self.devices_seen);
            self.set_devices(&devices);
        }
    }

    /// The LineMix cable that source or output `id` is, if it is one: then
    /// its name is the cable's, and renaming it renames the cable.
    pub fn cable_of_line(&self, id: Id) -> Option<u32> {
        self.config.cable_of_line(id, &|endpoint| owner_of(endpoint, &self.cable_endpoints, self.present.as_ref()))
    }

    /// Call cable `id` `name`, in Windows too (it is plugged in again under
    /// it), and every source and output of it here with it; see
    /// `Config::rename_cable`. Returns false, changing nothing, for a blank
    /// name or the name it has.
    pub fn rename_cable(&mut self, id: u32, name: &str) -> bool {
        let (cable_endpoints, present) = (&self.cable_endpoints, self.present.as_ref());
        if !self.config.rename_cable(id, name, &|endpoint| owner_of(endpoint, cable_endpoints, present)) {
            return false;
        }
        self.sync_cables();
        self.commit();
        true
    }

    /// Whether the devices have not been told yet.
    pub fn devices_unknown(&self) -> bool {
        self.present.is_none()
    }

    /// Whether quitting now keeps the cables in Windows: it is asked for and
    /// there is a cable switched on.
    pub fn quits_to_cables(&self) -> bool {
        self.config.settings.cables_stay && self.config.cables.iter().any(|cable| cable.enabled)
    }

    /// Quit, the cables kept: every line stops, nothing is listened to.
    pub fn rest(&mut self) {
        self.resting = true;
        self.listen = None;
        self.listen_why = "quitting with the cables kept";
        self.recording = None;
        self.sync_cables();
        self.look_at_own_outputs();
        self.push_to_engine();
        log::info!("quit; the cables stay in Windows");
    }

    /// Started again after `rest`: every line runs as it did.
    pub fn wake(&mut self) {
        if std::mem::take(&mut self.resting) {
            self.sync_cables();
            self.push_to_engine();
            log::info!("started again");
        }
    }

    /// Call after changing `config`: updates the audio and schedules a save.
    pub fn commit(&mut self) {
        // Blocks may have been added, removed or moved.
        self.config.sync_switches();
        // A program no longer taken whole (its source taken away, switched
        // to the usual way, another profile) is given back and its own
        // output let go of before the lines are told: told first, they took
        // it from a cable it was still being played into, which it then
        // left, and it was not heard until the next look round.
        if !self.resting && crate::own_output::asks_other_than(&self.config, &self.own_cables) {
            self.sync_cables();
        }
        self.push_to_engine();
        self.keys_may_have_changed();
        self.unsaved_since.get_or_insert_with(Instant::now);
    }

    /// Call after changing something in `config` that the sound does not
    /// depend on (where a window is): schedules a save, nothing more.
    pub fn touch(&mut self) {
        self.unsaved_since.get_or_insert_with(Instant::now);
    }

    /// Save if changes have settled for a moment (or immediately with `force`).
    pub fn save_if_due(&mut self, force: bool) {
        let due = match self.unsaved_since {
            Some(since) => force || Instant::now() >= since + SAVE_DELAY,
            // What the saver was given may not be on the disk: it is slow, or
            // it refused a moment ago.
            None => force && !crate::config::all_written(),
        };
        if !due {
            return;
        }
        // A variant heard only while its key is held is not what was
        // chosen: the file keeps the one the switch goes back to.
        let encoded = match self.keys.at_rest(&self.config) {
            Some(settled) => settled.encode(),
            None => self.config.encode(),
        };
        let written = match encoded {
            Ok(None) => Ok(()),
            // Forced: the program is about to end, and must not before it is written.
            Ok(Some(encoded)) if force => encoded.write(),
            // Otherwise the disk is waited for on a thread of its own: a
            // slow disk held the window still for a moment at every save.
            Ok(Some(encoded)) => {
                self.saver.save(encoded);
                Ok(())
            }
            Err(error) => Err(error),
        };
        match written {
            Ok(()) => self.unsaved_since = None,
            Err(error) => {
                log::error!("could not save config: {error}");
                // Try again in a while, not on every frame.
                self.unsaved_since = Some(Instant::now() + SAVE_RETRY);
            }
        }
    }

    pub fn has_unsaved(&self) -> bool {
        self.unsaved_since.is_some()
    }

    pub fn add_source(&mut self, kind: SourceKind, name: String) -> Id {
        if let Some(existing) = self.config.sources.iter().find(|s| s.kind == kind) {
            return existing.id;
        }
        // The id this device has in other profiles, if any: switching
        // between them then leaves its stream open.
        let id = self.config.source_id_elsewhere(&kind).unwrap_or_else(|| self.config.allocate_id());
        self.config.sources.push(Source {
            id,
            kind,
            name,
            fallback: false,
            fallback_to: None,
            gain: 1.0,
            muted: false,
            channels: Default::default(),
            pair: 0,
            hotkey: None,
            fx: Default::default(),
            sound: Default::default(),
            legacy_eq: Default::default(),
            awaiting: None,
            known: None,
        });
        self.commit();
        id
    }

    pub fn add_sink(&mut self, kind: SinkKind, name: String) -> Id {
        if let Some(existing) = self.config.sinks.iter().find(|s| s.kind == kind) {
            return existing.id;
        }
        let id = self.config.sink_id_elsewhere(&kind).unwrap_or_else(|| self.config.allocate_id());
        // Pick the least used colour so neighbouring cables differ.
        let color = (0..PALETTE_SIZE)
            .min_by_key(|c| self.config.sinks.iter().filter(|s| s.color == *c).count())
            .unwrap_or(0);
        self.config.sinks.push(Sink {
            id,
            kind,
            name,
            fallback: false,
            fallback_to: None,
            gain: 1.0,
            muted: false,
            color,
            hotkey: None,
            fx: Default::default(),
            legacy_eq: Default::default(),
            awaiting: None,
            known: None,
        });
        self.commit();
        id
    }

    /// Make source `id` take its sound from `kind` instead of where it took
    /// it from: everything on it (cables, effects, keys, level) stays. With
    /// `name` it is also called that from now on. Refused if another source
    /// here is `kind` already.
    pub fn replace_source(&mut self, id: Id, kind: SourceKind, name: Option<String>) -> bool {
        if self.config.sources.iter().any(|s| s.kind == kind) {
            return false;
        }
        let Some(source) = self.config.sources.iter_mut().find(|s| s.id == id) else { return false };
        source.kind = kind;
        source.awaiting = None;
        if let Some(name) = name {
            source.name = name;
        }
        self.commit();
        true
    }

    /// Make output `id` play into `kind` instead; see `replace_source`.
    pub fn replace_sink(&mut self, id: Id, kind: SinkKind, name: Option<String>) -> bool {
        if self.config.sinks.iter().any(|s| s.kind == kind) {
            return false;
        }
        let Some(sink) = self.config.sinks.iter_mut().find(|s| s.id == id) else { return false };
        sink.kind = kind;
        sink.awaiting = None;
        if let Some(name) = name {
            sink.name = name;
        }
        self.commit();
        true
    }

    /// Give everything that came in a file and still waits for its device
    /// (`config::Awaited`) the device it waits for, if it is among `present`
    /// now. Returns whether anything changed.
    pub fn adopt_awaited(&mut self, present: &[linemix_engine::DeviceInfo]) -> bool {
        let awaited = crate::share::adopt_awaited(&mut self.config, present);
        // And every device that Windows gave a new id, found by its name.
        let followed = crate::share::follow_devices(&mut self.config, present);
        let changed = awaited || followed;
        if changed {
            self.commit();
        }
        changed
    }

    /// The configuration as it is saved: a variant heard only while its key
    /// is held is not the one that was chosen.
    pub fn settled(&self) -> Config {
        self.keys.at_rest(&self.config).unwrap_or_else(|| self.config.clone())
    }

    /// Put `config` in place of the one in use: a file was opened (see
    /// `share`). What the two have in common keeps running. The settings as
    /// they were are kept beside the settings file, as
    /// `config.before-import.json`, in case the file was a mistake. With
    /// `show`, that profile is switched to. The caller tells the listener
    /// that the keys changed.
    pub fn take_config(&mut self, config: Config, show: Option<Id>) {
        self.keys.release_all(&mut self.config);
        self.unsaved_since.get_or_insert_with(Instant::now);
        self.save_if_due(true);
        let path = Config::path();
        if let Err(error) = std::fs::copy(&path, path.with_file_name("config.before-import.json"))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::error!("could not keep the settings as they were before the import: {error}");
        }
        self.config = config;
        self.recording = None;
        self.listen = None;
        self.listen_why = "a settings file opened";
        self.listens.clear();
        self.commit();
        self.commit_cables();
        if let Some(id) = show {
            self.switch_profile(id);
        }
    }

    /// Let the plugin in file `path` run: every place it is in that came in
    /// a settings file and waited to be allowed (`PluginSpec::blocked`), in
    /// every profile, cable and preset. A plugin anywhere but on a local
    /// drive is never allowed.
    pub fn allow_plugin(&mut self, path: &str) {
        if !crate::share::is_local_path(path) {
            return;
        }
        let allow = |chain: &mut ChainSpec| {
            for slot in &mut chain.slots {
                if let linemix_engine::Effect::Plugin(spec) = &mut slot.effect
                    && spec.path.eq_ignore_ascii_case(path)
                {
                    spec.blocked = false;
                }
            }
        };
        self.config.chains_mut().for_each(allow);
        self.config.stored_chains_mut().for_each(allow);
        self.commit();
    }

    /// A copy of block `id` beside it; see `Config::duplicate_block`.
    pub fn duplicate_block(&mut self, id: Id, copy_word: &str) -> Option<Id> {
        let new = self.config.duplicate_block(id, copy_word)?;
        self.commit();
        Some(new)
    }

    /// Add an empty processing block.
    pub fn add_block(&mut self, name: String) -> Id {
        let id = self.config.allocate_id();
        self.config.blocks.push(Block { id, name, source: None, enabled: true, hotkey: None, fx: Default::default() });
        self.commit();
        id
    }

    pub fn is_block(&self, id: Id) -> bool {
        self.config.blocks.iter().any(|b| b.id == id)
    }

    /// Unplug whatever feeds a block.
    pub fn disconnect_block(&mut self, id: Id) {
        if let Some(block) = self.config.blocks.iter_mut().find(|b| b.id == id) {
            block.source = None;
            self.commit();
        }
    }

    /// Connect `source` (a source or a block) to `sink` (a block or a sink):
    /// source to sink and block to sink make a cable, source to block plugs
    /// the source into the block. Returns the cable, new or existing, or the
    /// block that was plugged into.
    pub fn connect(&mut self, source: Id, sink: Id) -> Option<Id> {
        let from_source = self.config.sources.iter().any(|s| s.id == source);
        if from_source && let Some(block) = self.config.blocks.iter_mut().find(|b| b.id == sink) {
            block.source = Some(source);
            self.commit();
            return Some(sink);
        }
        if !(from_source || self.is_block(source)) || !self.config.sinks.iter().any(|s| s.id == sink) {
            return None;
        }
        if let Some(existing) = self.config.links.iter().find(|l| l.source == source && l.sink == sink) {
            return Some(existing.id);
        }
        let id = self.config.allocate_id();
        self.config.links.push(Link {
            id,
            source,
            sink,
            gain: 1.0,
            muted: false,
            hotkey: None,
            fx: Default::default(),
            legacy_eq: Default::default(),
        });
        self.commit();
        Some(id)
    }

    /// Remove a source, sink or cable (and the cables attached to a removed
    /// source or sink).
    pub fn remove(&mut self, id: Id) {
        // A block leaves its switch first, so that the next one takes over.
        self.config.leave_switch(id);
        self.config.sources.retain(|s| s.id != id);
        self.config.sinks.retain(|s| s.id != id);
        self.config.blocks.retain(|b| b.id != id);
        for block in &mut self.config.blocks {
            if block.source == Some(id) {
                block.source = None;
            }
        }
        self.config.links.retain(|l| l.id != id && l.source != id && l.sink != id);
        // Whatever followed this source's level follows its own line again.
        self.config.clear_stale_keys();
        self.keys.forget(id);
        if self.recording == Some(id) {
            self.recording = None;
        }
        // Stop listening to something that no longer exists.
        if let Some(target) = self.listen {
            let exists = match target {
                ListenTarget::Source(id) => self.config.sources.iter().any(|s| s.id == id),
                ListenTarget::Branch(id) => self.is_block(id),
                ListenTarget::Sink(id) => self.config.sinks.iter().any(|s| s.id == id),
                ListenTarget::Link(id) => self.config.links.iter().any(|l| l.id == id),
            };
            if !exists {
                self.listen = None;
                self.listen_why = "what it listened to was taken away";
            }
        }
        self.commit();
    }

    /// The effect chain of a cable, source or output.
    pub fn fx_mut(&mut self, id: Id) -> Option<&mut ChainSpec> {
        let config = &mut self.config;
        if id >= CABLE_FX {
            return config.cables.iter_mut().find(|c| c.id as Id == id - CABLE_FX).map(|c| &mut c.fx);
        }
        if let Some(link) = config.links.iter_mut().find(|l| l.id == id) {
            return Some(&mut link.fx);
        }
        if let Some(source) = config.sources.iter_mut().find(|s| s.id == id) {
            return Some(&mut source.fx);
        }
        if let Some(block) = config.blocks.iter_mut().find(|b| b.id == id) {
            return Some(&mut block.fx);
        }
        config.sinks.iter_mut().find(|s| s.id == id).map(|s| &mut s.fx)
    }

    pub fn fx(&self, id: Id) -> Option<&ChainSpec> {
        let config = &self.config;
        if id >= CABLE_FX {
            return config.cables.iter().find(|c| c.id as Id == id - CABLE_FX).map(|c| &c.fx);
        }
        config
            .links
            .iter()
            .find(|l| l.id == id)
            .map(|l| &l.fx)
            .or_else(|| config.sources.iter().find(|s| s.id == id).map(|s| &s.fx))
            .or_else(|| config.blocks.iter().find(|b| b.id == id).map(|b| &b.fx))
            .or_else(|| config.sinks.iter().find(|s| s.id == id).map(|s| &s.fx))
    }

    /// Keep `chain` under `name`, replacing a preset of the same name.
    /// Returns false if there is no room for another one.
    pub fn save_preset(&mut self, name: &str, chain: &ChainSpec) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let presets = &mut self.config.presets;
        if let Some(existing) = presets.iter_mut().find(|preset| preset.name == name) {
            existing.chain = chain.clone();
        } else if presets.len() < MAX_PRESETS {
            presets.push(FxPreset { name: name.to_owned(), chain: chain.clone() });
        } else {
            return false;
        }
        self.unsaved_since.get_or_insert_with(Instant::now);
        true
    }

    pub fn delete_preset(&mut self, index: usize) {
        if index < self.config.presets.len() {
            self.config.presets.remove(index);
            self.unsaved_since.get_or_insert_with(Instant::now);
        }
    }

    /// Where listening in and the key sounds are heard: the device chosen
    /// in the settings; else Windows' default playback device, unless that
    /// is one of LineMix's cables: played there, they would go into the
    /// cable and come out of its microphone, into a call that records from
    /// it. `None`: nowhere; `Some(None)`: Windows' default, the devices not
    /// told yet.
    fn hearing_device(&self) -> Option<Option<String>> {
        if let Some(chosen) = &self.config.settings.listen_device {
            return Some(Some(chosen.clone()));
        }
        match &self.present {
            None => Some(None),
            Some(present) => present.default_render.clone().map(Some),
        }
    }

    /// Whether what goes to the listening device (listening in, the key
    /// sounds) has nowhere to be heard: the one chosen is not here, or none
    /// is and Windows' default is one of LineMix's cables.
    pub fn nowhere_to_hear(&self) -> bool {
        nowhere_to_hear(self.hearing_device(), self.present.as_ref())
    }

    /// What Windows calls endpoint `id`, for the log.
    fn device_name(&self, id: &str) -> String {
        match self.devices_seen.iter().find(|device| device.id == id) {
            Some(device) => format!("\u{ab}{}\u{bb} ({id})", device.name),
            None => format!("{id} (not here)"),
        }
    }

    /// Say in the log what is listened to now, on which device, and what
    /// changed it, if that is news.
    fn say_listen(&mut self, listen: Option<&ListenSpec>) {
        let now = listen.map(|listen| (listen.target, listen.endpoint.clone()));
        if now == self.listen_said {
            return;
        }
        let by = match std::mem::take(&mut self.listen_why) {
            "" => String::new(),
            why => format!(" (by {why})"),
        };
        match &now {
            Some((target, endpoint)) => {
                let (id, kind) = match *target {
                    ListenTarget::Source(id) => (id, "source"),
                    ListenTarget::Branch(id) => (id, "block"),
                    ListenTarget::Link(id) => (id, "line"),
                    ListenTarget::Sink(id) => (id, "output"),
                };
                let device = match endpoint.as_deref() {
                    Some("") => "nowhere: Windows' default playback device is one of LineMix's cables, or there is none".to_owned(),
                    Some(endpoint) if self.config.settings.listen_device.is_some() => format!("{}, chosen in the settings", self.device_name(endpoint)),
                    Some(endpoint) => format!("{}, Windows' default playback device", self.device_name(endpoint)),
                    None => "Windows' default playback device, not known yet which".to_owned(),
                };
                log::info!("listening in on {kind} {:?}, played on {device}{by}", self.name_of(id));
            }
            None => log::info!("listening in stopped{by}"),
        }
        self.listen_said = now;
    }

    /// Say in the log which programs are taken as sources and into which
    /// outputs their sound goes now (muted lines left out), when that
    /// changes: a program's sound in a cable a call records from is heard
    /// back by everyone in the call.
    fn say_programs(&mut self, graph: &GraphSpec) {
        let mut said = Vec::new();
        for source in &self.config.sources {
            let SourceKind::App { exe_path } = &source.kind else { continue };
            let muted = graph.sources.iter().any(|spec| spec.id == source.id && spec.muted);
            let into: Vec<String> = graph
                .links
                .iter()
                .filter(|link| link.source == source.id && !link.muted && !muted)
                .filter_map(|link| self.config.sinks.iter().find(|sink| sink.id == link.sink))
                .map(|sink| format!("{:?}", sink.name))
                .collect();
            let into = if into.is_empty() { "nothing (muted or not connected)".to_owned() } else { into.join(", ") };
            said.push(format!("{:?} ({}) into {into}", source.name, linemix_engine::apps::exe_name(exe_path)));
        }
        let said = said.join("; ");
        if said != self.programs_said {
            if said.is_empty() {
                log::info!("no program is taken as a source any more");
            } else {
                log::info!("programs taken as sources: {said}");
            }
            self.programs_said = said;
        }
    }

    /// Say in the log how listening in goes, when that changes (the line
    /// stopped, the device lost, refused for feedback). Cheap; call often.
    pub fn note_listen_status(&mut self) {
        let status = if self.listen.is_some() && !self.resting { self.engine.listen_status() } else { linemix_engine::ListenStatus::Off };
        if status != self.listen_status_said {
            if self.listen.is_some() {
                log::info!("listening in: {status:?}");
            }
            self.listen_status_said = status;
        }
        self.look_at_lines();
    }

    /// How to listen in on a cable, source or output.
    pub fn listen_target(&self, id: Id) -> Option<ListenTarget> {
        let config = &self.config;
        if config.links.iter().any(|l| l.id == id) {
            Some(ListenTarget::Link(id))
        } else if config.sources.iter().any(|s| s.id == id) {
            Some(ListenTarget::Source(id))
        } else if config.blocks.iter().any(|b| b.id == id) {
            Some(ListenTarget::Branch(id))
        } else if config.sinks.iter().any(|s| s.id == id) {
            Some(ListenTarget::Sink(id))
        } else {
            None
        }
    }

    /// The cable, source or output being listened to.
    pub fn listening_to(&self) -> Option<Id> {
        self.listen.map(|target| match target {
            ListenTarget::Source(id) | ListenTarget::Branch(id) | ListenTarget::Link(id) | ListenTarget::Sink(id) => id,
        })
    }

    /// Start or stop listening in. Only one line is listened to at a time.
    /// `by` says what did it, for the log ("the pill in the main window").
    pub fn set_listen(&mut self, id: Option<Id>, by: &'static str) {
        self.listen = id.and_then(|id| self.listen_target(id));
        self.listen_why = by;
        // Not a change to the saved configuration.
        self.push_to_engine();
    }

    /// A plugin reported new settings from its own window; keep them. A
    /// report that arrives just after its profile was switched away from is
    /// kept in that profile.
    pub fn plugin_state_changed(&mut self, instance: u64, state: &str) {
        let keep = |chain: &mut ChainSpec| {
            let mut changed = false;
            for slot in &mut chain.slots {
                if let linemix_engine::Effect::Plugin(spec) = &mut slot.effect
                    && spec.instance == instance
                    && spec.state != state
                {
                    spec.state = state.to_owned();
                    changed = true;
                }
            }
            changed
        };
        let live = self.config.chains_mut().fold(false, |changed, chain| keep(chain) | changed);
        let stored = self.config.stored_chains_mut().fold(false, |changed, chain| keep(chain) | changed);
        if live {
            self.commit();
        } else if stored {
            self.unsaved_since.get_or_insert_with(Instant::now);
        }
    }

    /// A number no plugin in the configuration has yet.
    pub fn new_plugin_instance(&mut self) -> u64 {
        self.config.allocate_id()
    }

    /// Read and reset the gain-reduction meters of the chain of `id`.
    /// The delay the chain of `id` adds as it runs, plugins included; `None`
    /// while it is not running.
    pub fn running_latency_ms(&self, id: Id) -> Option<f32> {
        if id >= CABLE_FX { self.cables.running_latency_ms((id - CABLE_FX) as u32) } else { self.engine.running_latency_ms(id) }
    }

    /// The id the on/off key of effect `slot` in the chain of `owner` is
    /// known by, given one now if it has none yet.
    pub fn effect_key_id(&mut self, owner: Id, slot: u64) -> Option<Id> {
        let existing = self.fx(owner)?.slots.iter().find(|s| s.id == slot)?.key_id;
        if existing != 0 {
            return Some(existing);
        }
        let id = self.config.allocate_id();
        let target = self.fx_mut(owner)?.slots.iter_mut().find(|s| s.id == slot)?;
        target.key_id = id;
        self.touch();
        Some(id)
    }

    /// Read and reset how hard each effect of the chain of `id` works.
    pub fn read_load(&self, id: Id, out: &mut Vec<Option<f32>>) {
        if id >= CABLE_FX {
            self.cables.read_load((id - CABLE_FX) as u32, out);
        } else {
            self.engine.read_load(id, out);
        }
    }

    pub fn read_reduction(&self, id: Id, out: &mut Vec<f32>) {
        if id >= CABLE_FX {
            self.cables.read_reduction((id - CABLE_FX) as u32, out);
        } else {
            self.engine.read_reduction(id, out);
        }
    }

    /// Read and reset what the effect at slot position `index` of the chain
    /// of `id` has measured for its window: levels in and out, per band.
    pub fn read_readings(&self, id: Id, index: usize) -> linemix_engine::fx::Readings {
        if id >= CABLE_FX { self.cables.read_readings((id - CABLE_FX) as u32, index) } else { self.engine.read_readings(id, index) }
    }

    /// The window of the effect in slot `slot` of the chain of `id` is open
    /// and draws a live spectrum: keep it measuring for half a second more.
    pub fn watch_spectrum(&self, id: Id, slot: u64) {
        if id >= CABLE_FX {
            self.cables.chain((id - CABLE_FX) as u32).watch_spectrum(slot);
        } else {
            self.engine.with_chain(id, |chain| chain.watch_spectrum(slot));
        }
    }

    /// The live spectrum of the effect at slot position `index` of the chain
    /// of `id`, into `out`; false when nothing new has come.
    pub fn read_spectrum(&self, id: Id, index: usize, out: &mut [f32; linemix_engine::fx::SPECTRUM_BANDS]) -> bool {
        if id >= CABLE_FX {
            self.cables.chain((id - CABLE_FX) as u32).take_spectrum(index, out)
        } else {
            self.engine.with_chain(id, |chain| chain.take_spectrum(index, out)).unwrap_or(false)
        }
    }

    /// What the effects in the chain of `id` have measured on request.
    pub fn take_findings(&mut self, id: Id) -> Vec<(u64, Vec<f32>)> {
        let mut found: Vec<(u64, Vec<f32>)> = Vec::new();
        self.findings_kept.retain(|(owner, slot, values)| {
            let mine = *owner == id;
            if mine {
                found.push((*slot, values.clone()));
            }
            !mine
        });
        found.extend(self.take_findings_now(id));
        found
    }

    fn take_findings_now(&mut self, id: Id) -> Vec<(u64, Vec<f32>)> {
        let found = if id >= CABLE_FX { self.cables.take_findings((id - CABLE_FX) as u32) } else { self.engine.take_findings(id) };
        // The fit a channel strip found goes straight into its settings,
        // whether its window is open or not: the next start begins from it.
        let (mut adopted, mut asked) = (false, false);
        let rest = found
            .into_iter()
            .filter(|(slot_id, values)| {
                let Some(Effect::Strip(spec)) = self.fx_mut(id).and_then(|chain| chain.slots.iter_mut().find(|slot| slot.id == *slot_id)).map(|slot| &mut slot.effect) else {
                    return true;
                };
                // The fit's bands, then the levels found with it.
                if let Ok(curve) = <[f32; FIT_BANDS]>::try_from(&values[..FIT_BANDS.min(values.len())]) {
                    spec.fit_curve = Some(curve);
                    spec.fit_levels = <[f32; 2]>::try_from(&values[FIT_BANDS.min(values.len())..]).ok();
                    // A fit asked for is answered to the engine (the request
                    // is over), and so is one to be kept (the engine stands
                    // at it already and hears that the settings have it);
                    // one it follows by itself is only kept for the next
                    // start, with nothing to tell the engine.
                    asked |= std::mem::take(&mut spec.fit_measure) || spec.fit_mode == linemix_engine::FitMode::Keep;
                    adopted = true;
                }
                false
            })
            .collect();
        if asked {
            self.commit();
        } else if adopted {
            self.touch();
        }
        rest
    }

    /// Most findings kept for windows that have not asked for them yet.
    const MOST_FINDINGS_KEPT: usize = 32;

    /// While a synth anywhere plays from a MIDI keyboard, keep the MIDI
    /// inputs open (one plugged in later is found by the engine itself);
    /// once none does, give them back. Kept from the first such synth to
    /// the end of the program, they could not be opened by any other
    /// program (a DAW said "device in use").
    pub fn listen_for_keys(&self) {
        if Self::plays_from_keys(&self.config) {
            linemix_engine::midi::keep_listening();
        } else {
            linemix_engine::midi::stop_listening();
        }
    }

    /// Whether a synth anywhere takes its notes from a MIDI keyboard now:
    /// one that is switched on, and set to play notes (the vocoder takes
    /// none from the keys, though it keeps the setting). A synth whose key
    /// switches it only while held counts all the time: an input takes a
    /// moment to open, and the first notes after the key would be lost.
    fn plays_from_keys(config: &Config) -> bool {
        config.sources.iter().map(|s| &s.fx)
            .chain(config.sinks.iter().map(|s| &s.fx))
            .chain(config.blocks.iter().map(|b| &b.fx))
            .chain(config.links.iter().map(|l| &l.fx))
            .chain(config.cables.iter().map(|c| &c.fx))
            .flat_map(|chain| &chain.slots)
            .any(|slot| {
                let by_held_key = slot.key_id != 0 && slot.key.is_some() && slot.key_mode != linemix_engine::SlotKeyMode::Toggle;
                (slot.enabled || by_held_key)
                    && matches!(&slot.effect, Effect::VoiceSynth(spec)
                        if spec.mode == linemix_engine::VoiceSynthMode::Follower && spec.follower.source == linemix_engine::NoteSource::Midi)
            })
    }

    /// Look for fits the channel strips have found, in every chain that
    /// runs, and keep what other effects measured for their windows.
    pub fn adopt_fits(&mut self) {
        let config = &self.config;
        let has_strip = |chain: &ChainSpec| chain.slots.iter().any(|slot| matches!(slot.effect, Effect::Strip(_)));
        let ids: Vec<Id> = config
            .sources
            .iter()
            .map(|s| (s.id, &s.fx))
            .chain(config.sinks.iter().map(|s| (s.id, &s.fx)))
            .chain(config.blocks.iter().map(|b| (b.id, &b.fx)))
            .chain(config.links.iter().map(|l| (l.id, &l.fx)))
            .chain(config.cables.iter().map(|c| (CABLE_FX + c.id as Id, &c.fx)))
            .filter(|(_, chain)| has_strip(chain))
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            let rest = self.take_findings_now(id);
            self.findings_kept.extend(rest.into_iter().map(|(slot, values)| (id, slot, values)));
            // What no window comes for is not kept for ever.
            let over = self.findings_kept.len().saturating_sub(Self::MOST_FINDINGS_KEPT);
            self.findings_kept.drain(..over);
        }
    }

    /// Call source, output or block `id` `name`. (A cable's line is called
    /// so here only; see `rename_cable`.)
    pub fn name_line(&mut self, id: Id, name: &str) {
        let config = &mut self.config;
        let place = (config.sources.iter_mut().find(|s| s.id == id).map(|s| &mut s.name))
            .or_else(|| config.sinks.iter_mut().find(|s| s.id == id).map(|s| &mut s.name))
            .or_else(|| config.blocks.iter_mut().find(|b| b.id == id).map(|b| &mut b.name));
        if let Some(place) = place
            && place != name
        {
            name.clone_into(place);
            self.commit();
        }
    }

    /// What to call a cable ("source → output"), source or output.
    pub fn name_of(&self, id: Id) -> String {
        let config = &self.config;
        if id >= CABLE_FX {
            return config.cables.iter().find(|c| c.id as Id == id - CABLE_FX).map(|c| c.name.clone()).unwrap_or_default();
        }
        if let Some(profile) = config.profiles.iter().find(|p| p.id == id) {
            return profile.name.clone();
        }
        if let Some((_, _, pad)) = config.live_pads().find(|(_, _, pad)| pad.id == id) {
            return pad.name.clone();
        }
        let node = |id: Id| {
            config
                .sources
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.name.clone())
                .or_else(|| config.sinks.iter().find(|s| s.id == id).map(|s| s.name.clone()))
                .or_else(|| config.blocks.iter().find(|b| b.id == id).map(|b| b.name.clone()))
                .unwrap_or_default()
        };
        match config.links.iter().find(|l| l.id == id) {
            Some(link) => format!("{}  →  {}", node(link.source), node(link.sink)),
            None => node(id),
        }
    }

    /// Palette colour of an output, or of the output a cable leads to.
    pub fn color_index_of(&self, id: Id) -> Option<usize> {
        let config = &self.config;
        let sink = config.links.iter().find(|l| l.id == id).map_or(id, |l| l.sink);
        config.sinks.iter().find(|s| s.id == sink).map(|s| s.color)
    }

    /// The hotkey of a cable, source, block or output, or the "next"
    /// (switch id) or "previous" (`SWITCH_BACK` + switch id) key of a switch.
    pub fn hotkey_of(&self, id: Id) -> Option<Hotkey> {
        self.config.bindings().find(|(target, _)| *target == id).map(|(_, hotkey)| hotkey)
    }

    /// Make `block` the one heard in its switch.
    pub fn select(&mut self, block: Id) {
        if self.config.select(block) {
            if let Some(group) = self.config.switch_of(block).map(|g| g.id) {
                // A key still held on another member must not undo this
                // when it comes up.
                self.keys.settle_switch(group);
            }
            self.commit();
        }
    }

    /// Put `block` into a new switch named `name`, heard. Returns its id.
    pub fn new_switch(&mut self, block: Id, name: String) -> Id {
        let id = self.config.new_switch(block, name);
        self.commit();
        id
    }

    /// Put `block` into the switch `group`.
    pub fn join_switch(&mut self, block: Id, group: Id) {
        if self.config.join_switch(block, group) {
            self.commit();
        }
    }

    /// Take `block` out of its switch.
    pub fn leave_switch(&mut self, block: Id) {
        self.config.leave_switch(block);
        self.commit();
    }

    pub fn rename_switch(&mut self, group: Id, name: &str) {
        let name = name.trim();
        if let Some(group) = self.config.switches.iter_mut().find(|g| g.id == group)
            && !name.is_empty()
        {
            group.name = name.to_owned();
            self.unsaved_since.get_or_insert_with(Instant::now);
        }
    }

    /// Put a cable end that was taken off its dot on the node `target`. The
    /// cable is edited in place, not removed and added again, so that its
    /// volume, mute, hotkey and effects survive, and so does listening to it
    /// (it keeps its id). Returns false, changing nothing, where `connect`
    /// would have refused.
    pub fn move_link_end(&mut self, moving: Moving, target: Id) -> bool {
        let moved = self.config.move_end(moving, target);
        if moved {
            self.commit();
        }
        moved
    }

    /// Take away one cable (or feed) found at a dot.
    pub fn cut_attachment(&mut self, attachment: &Attachment) {
        match attachment.what {
            Attached::Link(link) => self.remove(link),
            Attached::Feed(block) => self.disconnect_block(block),
        }
    }

    /// Take away every cable attached at the connection dot of `id` (see
    /// `Config::cut_at`), the way the menus do. Returns true if anything went.
    pub fn cut_port(&mut self, id: Id, input_side: bool) -> bool {
        let cut = self.config.cut_at(id, input_side);
        for link in &cut.links {
            // Also stops listening to a cable that goes.
            self.remove(*link);
        }
        for block in &cut.unplug {
            self.disconnect_block(*block);
        }
        !(cut.links.is_empty() && cut.unplug.is_empty())
    }

    pub fn set_hotkey(&mut self, id: Id, hotkey: Option<Hotkey>) {
        if self.config.is_effect_key(id) {
            self.config.set_effect_key(id, hotkey);
            self.keys.forget(id);
            self.commit();
            return;
        }
        if self.config.is_pad(id) {
            self.config.set_pad_key(id, hotkey);
            self.commit();
            return;
        }
        if let Some(slot) = self.config.hotkey_slot(id) {
            *slot = hotkey;
            self.keys.forget(id);
            self.commit();
        }
    }

    /// Give the key of `id` to LineMix alone, or give it back to everyone;
    /// see `Config::set_intercept`. The caller tells the listener.
    pub fn set_intercept(&mut self, id: Id, on: bool) {
        if let Some(hotkey) = self.hotkey_of(id) {
            self.config.set_intercept(hotkey.combo, on);
            self.commit();
        }
    }

    /// A key combination went down. Returns true if anything reacted.
    pub fn key_down(&mut self, combo: Combo) -> bool {
        if let Some(target) = self.recording.take() {
            // Assigning: Esc cancels, anything else becomes the hotkey.
            if self.config.record(target, combo) {
                self.keys.forget(target);
                self.commit();
            }
            return true;
        }
        // The key that saves the last minutes does that and nothing else,
        // while there are any to save (see `Config::saves_last_minutes`).
        if self.config.saves_last_minutes(combo) {
            self.save_rewind();
            return true;
        }
        // A profile's key switches to it, and that is all it does: what the
        // key might also work in the profile being left goes with it.
        if let Some(profile) = self.config.profile_for_key(combo) {
            return self.switch_profile(profile);
        }
        // Sounds on this key play, once whatever else it works has been done:
        // it may choose the very block they are on.
        let mut pads: Vec<(Id, u64, u64, linemix_engine::fx::PadMode)> = self
            .config
            .live_pads()
            .filter(|(_, _, pad)| pad.key.is_some_and(|key| crate::config::pad_hotkey(key).combo == combo))
            .map(|(owner, slot, pad)| (owner, slot, pad.id, pad.mode))
            .collect();
        // Keys that answer with a sound, and what they work.
        let answers = self.config.answering(combo);
        let cued: Vec<(Id, HotkeyMode)> = self
            .config
            .bindings()
            .filter(|(id, h)| h.cue && answers(h) && !self.config.is_pad(*id))
            .map(|(id, h)| (id, h.mode))
            .collect();
        let worked = match self.keys.press(&mut self.config, combo) {
            None => false,
            Some(persistent) => {
                // Holding a key is momentary and not worth a write to disk.
                if persistent { self.commit() } else { self.push_to_engine() }
                true
            }
        };
        pads.retain(|(owner, slot, _, _)| self.boards.get(&(*owner, *slot)).is_none_or(|standing| !standing.waits));
        for (owner, slot, pad, mode) in &pads {
            let now = crate::boards::Now::of(&self.pad_playing(*owner, *slot), *pad);
            self.pad_action(*owner, *slot, *pad, crate::boards::key_asks(*mode, now));
        }
        if let Some((id, mode)) = cued.first().copied() {
            let back = id >= crate::config::SWITCH_BACK;
            let on = if back || self.config.switches.iter().any(|g| g.id == id) || self.config.switch_of(id).is_some() {
                // A switch stepping, or a block chosen in one: something new
                // is on.
                true
            } else {
                match mode {
                    HotkeyMode::HoldOn => true,
                    HotkeyMode::HoldOff => false,
                    HotkeyMode::Toggle => crate::hotkeys::is_on(&self.config, id),
                }
            };
            self.play_cue(on);
        }
        worked || !pads.is_empty()
    }

    /// Play the sound for `on` (or off) of the hotkey sounds chosen in the
    /// settings, on the listening device.
    pub fn play_cue(&mut self, on: bool) {
        let style = self.config.settings.cue_style;
        self.preview_cue(style, on);
    }

    /// Play the sound for `on` (or off) in `style`, at the volume set, on
    /// the listening device. One's own files that cannot be read leave the
    /// sound "soft" in their place.
    pub fn preview_cue(&mut self, style: linemix_engine::CueStyle, on: bool) {
        let settings = &self.config.settings;
        let key: CueKey = (style, settings.cue_on_file.clone(), settings.cue_off_file.clone());
        if self.cue_sounds.as_ref().is_none_or(|(have, _)| *have != key) {
            let made = |on: bool| {
                let file = if on { &key.1 } else { &key.2 };
                let own = (style == linemix_engine::CueStyle::Custom)
                    .then(|| file.as_deref().map(linemix_engine::load_cue))
                    .flatten()
                    .and_then(|loaded| loaded.map_err(|error| log::warn!("hotkey sound: {error}")).ok());
                own.or_else(|| linemix_engine::cue_sound(style, on))
                    .or_else(|| linemix_engine::cue_sound(linemix_engine::CueStyle::Soft, on))
                    .expect("the soft pair is always made")
            };
            let pair = [made(false), made(true)];
            self.cue_sounds = Some((key, pair));
        }
        let Some((_, pair)) = &self.cue_sounds else { return };
        let sound = pair[usize::from(on)].clone();
        let gain = self.config.settings.cue_gain;
        let Some(endpoint) = self.hearing_device() else { return };
        self.cues.play(endpoint.as_deref(), &sound, gain);
    }

    /// Ask the soundboard in slot `slot` of the chain of `owner` to do
    /// `action` with its sound `pad`: in the line, and where the user hears
    /// it apart from the line.
    pub fn pad_action(&self, owner: Id, slot: u64, pad: u64, action: linemix_engine::fx::PadAction) {
        self.line_action(owner, slot, pad, action);
        self.pads.act((owner, slot), pad, action);
        self.pads_asked.set(Some(Instant::now()));
    }

    /// The same in the line only.
    fn line_action(&self, owner: Id, slot: u64, pad: u64, action: linemix_engine::fx::PadAction) {
        if (CABLE_FX..SILENCE).contains(&owner) {
            self.cables.chain((owner - CABLE_FX) as u32).pad(slot, pad, action);
        } else {
            self.engine.with_chain(owner, |chain| chain.pad(slot, pad, action));
        }
    }

    /// Whether some sound was started or stopped just now, by a click or a
    /// key: a window that shows them looks again until it has settled.
    pub fn pads_settling(&self) -> bool {
        self.pads_asked.get().is_some_and(|at| at.elapsed() < Duration::from_millis(500))
    }

    /// A click on sound `pad`: it plays, or stops, or goes on.
    pub fn pad_click(&self, owner: Id, slot: u64, pad: u64) {
        let now = crate::boards::Now::of(&self.pad_playing(owner, slot), pad);
        self.pad_action(owner, slot, pad, crate::boards::click_asks(now));
    }

    /// Start what the effect in slot `slot` of the chain of `owner` measures
    /// over (a loudness meter's Reset).
    pub fn start_over(&self, owner: Id, slot: u64) {
        if (CABLE_FX..SILENCE).contains(&owner) {
            self.cables.chain((owner - CABLE_FX) as u32).start_over(slot);
        } else {
            self.engine.with_chain(owner, |chain| chain.start_over(slot));
        }
    }

    /// Whether the chain of `owner` plays its input at its output's loudness
    /// instead of its output. Kept by the running chain only, never in the
    /// configuration, and only while the chain's window is open: a tool of
    /// that window, not a setting.
    pub fn comparing(&self, owner: Id) -> bool {
        if (CABLE_FX..SILENCE).contains(&owner) {
            self.cables.chain((owner - CABLE_FX) as u32).is_comparing()
        } else {
            self.engine.with_chain(owner, |chain| chain.is_comparing()).unwrap_or(false)
        }
    }

    /// The window of the chain of `owner` is open: measure what a comparison
    /// needs, for half a second more. Call it while drawing.
    pub fn watch_compare(&self, owner: Id) {
        if (CABLE_FX..SILENCE).contains(&owner) {
            self.cables.chain((owner - CABLE_FX) as u32).watch_compare();
        } else {
            self.engine.with_chain(owner, |chain| chain.watch_compare());
        }
    }

    pub fn set_comparing(&self, owner: Id, on: bool) {
        if (CABLE_FX..SILENCE).contains(&owner) {
            self.cables.chain((owner - CABLE_FX) as u32).set_comparing(on);
        } else {
            self.engine.with_chain(owner, |chain| chain.set_comparing(on));
        }
    }

    /// What the soundboard in slot `slot` of the chain of `owner` is playing,
    /// in the line or to the user: sound, how far through, paused.
    pub fn pad_playing(&self, owner: Id, slot: u64) -> Vec<(u64, f32, bool)> {
        crate::boards::together(self.line_playing(owner, slot), self.pads.playing((owner, slot)))
    }

    /// What of it plays in the line.
    fn line_playing(&self, owner: Id, slot: u64) -> Vec<(u64, f32, bool)> {
        if (CABLE_FX..SILENCE).contains(&owner) {
            self.cables.chain((owner - CABLE_FX) as u32).pad_playing(slot)
        } else {
            self.engine.with_chain(owner, |chain| chain.pad_playing(slot)).unwrap_or_default()
        }
    }

    /// A main key went up, whatever the modifiers are by now.
    pub fn key_up(&mut self, key: u16) -> bool {
        // Sounds that play while their key is held stop.
        let pads: Vec<(Id, u64, u64)> = self
            .config
            .live_pads()
            .filter(|(_, _, pad)| pad.key.is_some_and(|pad_key| pad_key.key == key))
            .map(|(owner, slot, pad)| (owner, slot, pad.id))
            .collect();
        for (owner, slot, pad) in &pads {
            self.pad_action(*owner, *slot, *pad, linemix_engine::fx::PadAction::Release);
        }
        // Hold-type keys with a sound answer being let go of too.
        let cued: Option<HotkeyMode> = self
            .config
            .bindings()
            .find(|(id, h)| h.cue && h.combo.key == key && h.mode != HotkeyMode::Toggle && self.keys.holding(*id))
            .map(|(_, h)| h.mode);
        if !self.keys.release(&mut self.config, key) {
            return !pads.is_empty();
        }
        if let Some(mode) = cued {
            self.play_cue(mode == HotkeyMode::HoldOff);
        }
        // Held state is not saved, so this only needs to reach the engine.
        self.push_to_engine();
        true
    }

    /// Make profile `id` the live one, and the engine with it: what only the
    /// profile being left used closes (streams, effects, plugins), what both
    /// use keeps running, what only the new one uses opens. Keys being held
    /// are let go of first, so that nothing is left held open; a key being
    /// recorded for something of the old profile is given up. Returns false
    /// if `id` is live already or no profile. The caller tells the listener
    /// that the keys changed.
    pub fn switch_profile(&mut self, id: Id) -> bool {
        let left = self.config.active_profile;
        let listened = self.listening_to();
        if !switch_profile(&mut self.config, &mut self.keys, id) {
            return false;
        }
        if self.recording.is_some_and(|target| !self.config.is_profile(target)) {
            self.recording = None;
        }
        if let Some(listened) = listened {
            self.listens.insert(left, listened);
        }
        // Listening goes on where it was left in this profile, if that is
        // still there.
        self.listen = self.listens.remove(&id).and_then(|listened| self.listen_target(listened));
        self.listen_why = "a profile switched to (listening is left on in each profile as it was)";
        self.commit();
        true
    }

    /// Start an empty profile named `name` and switch to it. Returns its id.
    pub fn new_profile(&mut self, name: String) -> Id {
        let id = self.config.new_profile(name);
        self.switch_profile(id);
        id
    }

    /// Copy the live profile under `name` and switch to the copy. Returns
    /// its id.
    pub fn copy_profile(&mut self, name: String) -> Option<Id> {
        let id = self.config.copy_profile(self.config.active_profile, name)?;
        self.switch_profile(id);
        Some(id)
    }

    /// Delete profile `id`; the live one hands over to its neighbour first.
    /// The last profile stays. Returns false if nothing was deleted.
    pub fn delete_profile(&mut self, id: Id) -> bool {
        if self.config.profiles.len() < 2 || !self.config.is_profile(id) {
            return false;
        }
        if id == self.config.active_profile {
            let index = self.config.profiles.iter().position(|p| p.id == id).unwrap_or(0);
            let neighbour = self.config.profiles.get(index + 1).unwrap_or_else(|| &self.config.profiles[index - 1]).id;
            self.switch_profile(neighbour);
        }
        self.listens.remove(&id);
        if self.recording == Some(id) {
            self.recording = None;
        }
        let deleted = self.config.delete_profile(id);
        self.unsaved_since.get_or_insert_with(Instant::now);
        deleted
    }

    pub fn rename_profile(&mut self, id: Id, name: &str) {
        if self.config.rename_profile(id, name) {
            self.unsaved_since.get_or_insert_with(Instant::now);
        }
    }
}

/// The part of switching profiles that concerns the configuration and the
/// keys: every key being held is let go of, then profile `id` becomes live.
/// Kept apart from the engine so that it can be tried out. Returns false,
/// changing nothing, if `id` is live already or no profile.
fn switch_profile(config: &mut Config, keys: &mut Hotkeys, id: Id) -> bool {
    if id == config.active_profile || !config.is_profile(id) {
        return false;
    }
    keys.release_all(config);
    config.switch_profile(id)
}

/// What the engine should run, all things considered: the saved settings,
/// the keys held right now, and what is being listened to.
///
/// A block becomes a branch of its source. A bypassed block is not muted:
/// its branch runs with every effect switched off, and the sound goes on
/// clean. A block in a switch that is not the selected one is silent: every
/// cable leaving it is muted, and with nothing to hear the engine does not
/// run its effects at all.
/// For every source and output that falls back (`fallback`) and whose own
/// device is not here, put Windows' default device for its direction in its
/// place in `graph`. Returns which ones, with the device they use now.
pub fn use_fallbacks(config: &Config, graph: &mut GraphSpec, present: &Present) -> HashMap<Id, String> {
    let mut used = HashMap::new();
    // `None` when `id` does not fall back; else the device chosen for it.
    let falls_back = |id: Id| {
        let source = config.sources.iter().find(|s| s.id == id && s.fallback).map(|s| s.fallback_to.clone());
        source.or_else(|| config.sinks.iter().find(|s| s.id == id && s.fallback).map(|s| s.fallback_to.clone()))
    };
    // The device chosen, if it is here; else the default one.
    let pick = |chosen: Option<String>, here: &std::collections::HashSet<String>, default: &Option<String>| {
        chosen.filter(|endpoint| here.contains(endpoint)).or_else(|| default.clone())
    };
    for source in &mut graph.sources {
        let Some(chosen) = falls_back(source.id) else { continue };
        let instead = match &source.kind {
            SourceKind::Device { endpoint } if !present.capture.contains(endpoint) => {
                pick(chosen, &present.capture, &present.default_capture).map(|endpoint| SourceKind::Device { endpoint })
            }
            _ => None,
        };
        if let Some(kind) = instead {
            if let SourceKind::Device { endpoint } | SourceKind::Loopback { endpoint } = &kind {
                used.insert(source.id, endpoint.clone());
            }
            source.kind = kind;
        }
    }
    used
}

/// Mark the outputs into LineMix cables (`cables`: the cable of each
/// endpoint) that a microphone is connected to, and give those cables.
/// Programs that take a voice (messengers, calls) record it into one
/// channel, and some come out louder for it. A cable with programs' sound
/// alone is left as it is: it is taken in stereo, and music is not to be
/// held down for nothing.
pub fn hold_voices_folded(graph: &mut GraphSpec, cables: &HashMap<String, u32>) -> std::collections::HashSet<u32> {
    let microphones: std::collections::HashSet<Id> =
        graph.sources.iter().filter(|s| matches!(s.kind, SourceKind::Device { .. })).map(|s| s.id).collect();
    let mut carrying = std::collections::HashSet::new();
    for sink in &mut graph.sinks {
        let SinkKind::Device { endpoint } = &sink.kind;
        let Some(cable) = cables.get(endpoint) else { continue };
        if graph.links.iter().any(|l| l.sink == sink.id && microphones.contains(&l.source)) {
            sink.folded = true;
            carrying.insert(*cable);
        }
    }
    carrying
}

/// `chain` as it is to sound right now: an effect whose key works while
/// held is on (or off) only while that key is down.
pub fn held_effects(chain: &ChainSpec, keys: &Hotkeys) -> ChainSpec {
    let mut chain = chain.clone();
    for slot in &mut chain.slots {
        if slot.key_id == 0 || slot.key.is_none() {
            continue;
        }
        match slot.key_mode {
            linemix_engine::SlotKeyMode::Toggle => {}
            linemix_engine::SlotKeyMode::HoldOn => slot.enabled = keys.holding(slot.key_id),
            linemix_engine::SlotKeyMode::HoldOff => slot.enabled = !keys.holding(slot.key_id),
        }
    }
    chain
}

pub fn graph_spec(config: &Config, keys: &Hotkeys, listen: Option<ListenTarget>) -> GraphSpec {
    GraphSpec {
        sources: config
            .sources
            .iter()
            .map(|s| SourceSpec {
                id: s.id,
                kind: s.kind.clone(),
                gain: s.gain,
                muted: keys.muted(s.id, s.muted, &s.hotkey),
                channels: s.channels,
                pair: s.pair,
                fx: held_effects(&s.fx, keys),
                // The blocks this source feeds.
                branches: config
                    .blocks
                    .iter()
                    .filter(|b| b.source == Some(s.id))
                    .map(|b| BranchSpec { id: b.id, fx: held_effects(&b.chain_for_engine(keys.block_bypassed(config, b)), keys) })
                    .collect(),
            })
            // A block with a soundboard and nothing plugged into it runs on
            // silence of its own, for its sounds to be heard.
            .chain(config.blocks.iter().filter(|b| runs_on_silence(b)).map(|b| SourceSpec {
                id: SILENCE + b.id,
                kind: SourceKind::Silence,
                gain: 1.0,
                muted: false,
                channels: Default::default(),
                pair: 0,
                fx: ChainSpec::default(),
                branches: vec![BranchSpec { id: b.id, fx: held_effects(&b.chain_for_engine(keys.block_bypassed(config, b)), keys) }],
            }))
            .collect(),
        sinks: config
            .sinks
            .iter()
            .map(|s| SinkSpec {
                id: s.id,
                kind: s.kind.clone(),
                gain: s.gain,
                muted: keys.muted(s.id, s.muted, &s.hotkey),
                fx: held_effects(&s.fx, keys),
                sleeps_with: None,
                prompt: false,
                folded: false,
            })
            .collect(),
        links: config
            .links
            .iter()
            .filter_map(|l| {
                // A cable that starts at a block carries that block's branch
                // of the block's source; a block with nothing connected to
                // it carries nothing.
                let (source, branch) = match config.blocks.iter().find(|b| b.id == l.source) {
                    Some(block) if runs_on_silence(block) => (SILENCE + block.id, Some(block.id)),
                    Some(block) => (block.source?, Some(block.id)),
                    None => (l.source, None),
                };
                Some(LinkSpec {
                    id: l.id,
                    source,
                    sink: l.sink,
                    gain: l.gain,
                    muted: keys.muted(l.id, l.muted, &l.hotkey) || config.block_silenced(l.source),
                    fx: held_effects(&l.fx, keys),
                    branch,
                })
            })
            .collect(),
        latency_ms: config.settings.latency_ms,
        listen: listen.map(|target| ListenSpec {
            target,
            endpoint: config.settings.listen_device.clone(),
            gain: config.settings.listen_gain,
        }),
        sources_stay_awake: config.settings.keep_sources_awake,
        raw_capture: config.settings.raw_microphones,
    }
}

/// The processes that hold a program's audio `sessions`, each once: the
/// ones Windows answers for about the program's own output (see
/// `linemix_cable::per_program`).
fn session_holders(sessions: &[linemix_engine::apps::ProgramSession]) -> Vec<u32> {
    let mut pids: Vec<u32> = sessions.iter().map(|session| session.pid).collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// Whether the ring of the last minutes that is there (`kept`: the output
/// it is of and its length in frames) goes on being used for output `sink`
/// and `frames` frames. Not for another output: a ring carried over still
/// held what the first one played, and the file saved began with that
/// (what was heard in the headphones, saved as if it were the stream).
fn ring_goes_on(kept: Option<(Option<Id>, usize)>, sink: Option<Id>, frames: usize) -> bool {
    match (kept, sink) {
        (Some((of, length)), Some(_)) => of == sink && length == frames,
        (None, None) => true,
        _ => false,
    }
}

/// Where the last minutes are saved: "LineMix" in the user's Documents.
pub fn rewind_folder() -> std::path::PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Documents, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    let documents = unsafe { SHGetKnownFolderPath(&FOLDERID_Documents, KNOWN_FOLDER_FLAG(0), None) }
        .ok()
        .and_then(|path| {
            let text = unsafe { path.to_string() }.ok();
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as *const _)) };
            text
        })
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| std::path::PathBuf::from(home).join("Documents")))
        .unwrap_or_else(std::env::temp_dir);
    documents.join("LineMix")
}

/// The local date and time as a file name can hold it: "2026-12-09 21-05-33".
fn local_stamp() -> String {
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;
    use linemix_engine::fx::GateSpec;
    use linemix_engine::{Effect, Slot};

    /// Cable "LMX0000000000AB"'s endpoint if `is`, else another device's.
    fn cable_or_other(is: bool) -> Lookup {
        if is { Lookup::Cable("LMX0000000000AB".into()) } else { Lookup::Other }
    }

    fn device(id: &str, flow: linemix_engine::Flow, adapter: &str, default: bool) -> linemix_engine::DeviceInfo {
        linemix_engine::DeviceInfo {
            hardware: String::new(),
            id: id.into(),
            flow,
            name: id.into(),
            description: id.into(),
            adapter: adapter.into(),
            form: linemix_engine::FormFactor::Speakers,
            is_default: default,
        }
    }

    /// A core with nothing plugged in and no line to run.
    fn quiet_core(config: &str) -> Core {
        let engine = Engine::new(|_| {});
        let watch = engine.cable_watch();
        let cables = Cables::new(Arc::new(crate::platform::Signals::default()), watch);
        Core::new(serde_json::from_str(config).unwrap(), engine, cables)
    }

    /// A cable that is switched off, with an effect on only while F14 is held.
    const HELD_IN_A_CABLE: &str = r#"{"cables": [{"id": 1, "name": "LM Test K", "enabled": false, "fx": {"slots": [
        {"id": 7, "enabled": true, "key_id": 9, "key": {"key": 125, "block": true}, "key_mode": "hold_on", "effect": {"type": "gate"}}]}}]}"#;

    #[test]
    fn an_effect_held_on_in_a_cable_stays_off_when_the_cables_change() {
        let mut core = quiet_core(HELD_IN_A_CABLE);
        assert!(!core.cables.chain(1).is_active(), "on with its key up");
        core.add_cable();
        assert!(!core.cables.chain(1).is_active(), "another cable was added, and it went on by itself");
        // As when a settings file is opened.
        core.commit();
        core.commit_cables();
        assert!(!core.cables.chain(1).is_active(), "it went on by itself after a commit");
        core.key_down(Combo { key: 125, ..Combo::default() });
        assert!(core.cables.chain(1).is_active(), "its key does not work");
        core.add_cable();
        assert!(core.cables.chain(1).is_active(), "it went off under a held key");
    }

    #[test]
    fn a_cable_made_anew_under_its_number_starts_without_effects_and_obeys() {
        let mut core = quiet_core(HELD_IN_A_CABLE);
        core.config.cables[0].fx.slots[0].key_mode = Default::default();
        core.commit();
        let running = core.cables.chain(1);
        assert!(running.is_active());
        let effects = core.config.cables.remove(0).fx;
        core.commit_cables();
        assert!(!running.is_active(), "the effects of the cable taken away go on");
        assert_eq!(core.add_cable(), Some(1));
        core.config.cables[0].fx = effects;
        core.commit();
        assert!(running.is_active(), "the plugged-in cable does not hear of the new effects");
    }

    #[test]
    fn a_key_changed_while_held_is_let_go_of() {
        let mut core = quiet_core(HELD_IN_A_CABLE);
        core.key_down(Combo { key: 125, ..Combo::default() });
        let hotkey = core.hotkey_of(9);
        assert!(hotkey.is_some());
        core.set_hotkey(9, None);
        core.key_up(125);
        core.set_hotkey(9, hotkey);
        assert!(!core.cables.chain(1).is_active(), "on as if its key were down");
    }

    /// The listener keeps a key from other programs until told otherwise.
    #[test]
    fn the_listener_is_told_of_a_key_that_goes_with_its_effect() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut core = quiet_core(HELD_IN_A_CABLE);
        core.commit();
        let told = Arc::new(AtomicUsize::new(0));
        core.tell_keys_to({
            let told = told.clone();
            move || {
                told.fetch_add(1, Ordering::Relaxed);
            }
        });
        let mut told_by = |change: &mut dyn FnMut(&mut Core)| {
            change(&mut core);
            told.swap(0, Ordering::Relaxed)
        };
        assert_eq!(told_by(&mut |core| core.commit()), 0, "told of nothing");
        let mut taken = None;
        let removed = told_by(&mut |core| {
            taken = core.config.cables[0].fx.slots.pop();
            core.commit();
        });
        assert_eq!(removed, 1, "an effect was deleted with its key");
        let back = told_by(&mut |core| {
            core.config.cables[0].fx.slots.extend(taken.clone());
            core.commit();
        });
        assert_eq!(back, 1, "it was brought back");
        let gone = told_by(&mut |core| {
            core.config.cables.clear();
            core.commit_cables();
        });
        assert_eq!(gone, 1, "its cable was taken away");
    }

    /// The soundboard on running lines, without a window: what the settings
    /// file named in LINEMIX_BOARD_CFG asks for is run on real (test)
    /// cables, the steps in LINEMIX_BOARD_STEPS are done one after another,
    /// and what plays is written out. What was heard has to be recorded
    /// beside it. APPDATA has to be a scratch folder.
    ///
    /// Steps, `;` between them: `wait 500`, `click <sound>`,
    /// `hear everyone|others|me`, `mute <line>`, `off <line>`, `listen <line>`
    /// (these three turn over what is there), `pause <sound>`,
    /// `resume <sound>`, `stop`, `hearing <name of a cable>`.
    #[test]
    #[ignore = "plugs in cables and plays into them"]
    fn a_soundboard_on_running_lines() {
        use linemix_engine::fx::{PadAction, PadHearers};
        let Some(path) = std::env::var_os("LINEMIX_BOARD_CFG") else { return };
        let scratch = std::env::var("APPDATA").unwrap_or_default();
        assert!(scratch.contains("target"), "not with the user's own settings folder");
        struct Said(Instant);
        impl log::Log for Said {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, record: &log::Record) {
                println!("{:7.2}  [{}] {}: {}", self.0.elapsed().as_secs_f32(), record.level(), record.target(), record.args());
            }
            fn flush(&self) {}
        }
        if log::set_boxed_logger(Box::new(Said(Instant::now()))).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
        let steps = std::env::var("LINEMIX_BOARD_STEPS").unwrap_or_default();
        let config = Config::parse(&std::fs::read(path).unwrap()).unwrap();
        let find = |config: &Config| {
            config.blocks.iter().find_map(|block| {
                let slot = block.fx.slots.iter().find(|slot| matches!(slot.effect, Effect::Soundboard(_)))?;
                Some((block.id, slot.id))
            })
        };
        let (owner, slot) = find(&config).expect("a block with a soundboard");
        let signals = Arc::new(crate::platform::Signals::default());
        let engine = Engine::new({
            let signals = signals.clone();
            move |event| {
                if event == linemix_engine::EngineEvent::DevicesChanged {
                    signals.devices_dirty.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        });
        let watch = engine.cable_watch();
        let mut core = Core::new(config, engine, Cables::new(signals.clone(), watch));
        let started = Instant::now();
        let mut said = String::new();
        // What the window and the listener's timer do, for as long as asked.
        let mut run = |core: &mut Core, ms: u64| {
            let until = Instant::now() + Duration::from_millis(ms);
            let mut looked = Instant::now();
            while Instant::now() < until {
                if signals.devices_dirty.swap(false, std::sync::atomic::Ordering::AcqRel) || core.devices_unknown() {
                    let devices = linemix_engine::list_devices().unwrap_or_default();
                    core.cables.refresh();
                    core.adopt_awaited(&devices);
                    core.set_devices(&devices);
                }
                core.check_cables_if_due();
                core.note_listen_status();
                if looked.elapsed() > Duration::from_secs(2) {
                    looked = Instant::now();
                    core.look_around();
                }
                let playing: Vec<_> = core.pad_playing(owner, slot).iter().map(|(pad, _, paused)| (*pad, *paused)).collect();
                let line: Vec<_> = core.line_playing(owner, slot).iter().map(|(pad, at, _)| (*pad, (at * 100.0).round())).collect();
                let user: Vec<_> = core.pads.playing((owner, slot)).iter().map(|(pad, at, _)| (*pad, (at * 100.0).round())).collect();
                let what = |list: &[(u64, f32)]| list.iter().map(|(pad, _)| *pad).collect::<Vec<_>>();
                let now = format!("shown {playing:?} line {:?} user {:?} standing {:?}", what(&line), what(&user), core.board_standing(owner, slot));
                if now != said {
                    println!("{:7.2}  {now}  at line {line:?} user {user:?}", started.elapsed().as_secs_f32());
                    said = now;
                }
                std::thread::sleep(Duration::from_millis(16));
            }
        };
        // Windows sets a cable up anew some seconds after it has come.
        run(&mut core, 18000);
        println!("{:7.2}  ready", started.elapsed().as_secs_f32());
        for step in steps.split(';').map(str::trim).filter(|step| !step.is_empty()) {
            let (what, with) = step.split_once(' ').unwrap_or((step, ""));
            println!("{:7.2}  > {step}", started.elapsed().as_secs_f32());
            let id = with.parse::<u64>().unwrap_or(0);
            match what {
                "wait" => run(&mut core, id),
                "click" => core.pad_click(owner, slot, id),
                "pause" => core.pad_action(owner, slot, id, PadAction::Pause),
                "resume" => core.pad_action(owner, slot, id, PadAction::Resume),
                "stop" => core.pad_action(owner, slot, 0, PadAction::StopAll),
                "hear" => {
                    let hearers = match with {
                        "everyone" => PadHearers::Everyone,
                        "others" => PadHearers::Others,
                        _ => PadHearers::Me,
                    };
                    for slot in &mut core.fx_mut(owner).unwrap().slots {
                        if let Effect::Soundboard(spec) = &mut slot.effect {
                            spec.hearers = hearers;
                        }
                    }
                    core.commit();
                }
                "mute" => {
                    core.config.links.iter_mut().filter(|link| link.id == id).for_each(|link| link.muted = !link.muted);
                    core.config.sinks.iter_mut().filter(|sink| sink.id == id).for_each(|sink| sink.muted = !sink.muted);
                    core.config.sources.iter_mut().filter(|source| source.id == id).for_each(|source| source.muted = !source.muted);
                    core.commit();
                }
                "off" => {
                    core.config.blocks.iter_mut().filter(|block| block.id == id).for_each(|block| block.enabled = !block.enabled);
                    core.commit();
                }
                // The user listens on the cable of this name from now on.
                "hearing" => {
                    let devices = linemix_engine::list_devices().unwrap_or_default();
                    let device = devices.iter().find(|device| device.flow == linemix_engine::Flow::Render && device.adapter.ends_with(with));
                    core.config.settings.listen_device = device.map(|device| device.id.clone());
                    assert!(core.config.settings.listen_device.is_some(), "no such device: {with}");
                    core.commit();
                }
                "listen" => {
                    let id = Some(id).filter(|id| core.listening_to() != Some(*id));
                    core.set_listen(id, "a live check");
                }
                other => panic!("no such step: {other}"),
            }
        }
        core.give_programs_back();
    }

    #[test]
    fn the_way_out_waits_for_the_last_minutes_to_be_in_their_file() {
        let started = Instant::now();
        finish_files(Duration::from_secs(60));
        assert!(started.elapsed() < Duration::from_secs(30), "nothing is being written");
        let writing = Writing::begin();
        // No longer than it is told to,
        finish_files(Duration::from_millis(50));
        assert!(started.elapsed() >= Duration::from_millis(50));
        // and no longer than the writing takes, whatever becomes of it.
        let thread = std::thread::spawn(move || {
            let _writing = writing;
            std::thread::sleep(Duration::from_millis(100));
        });
        finish_files(Duration::from_secs(60));
        assert_eq!(WRITING.load(std::sync::atomic::Ordering::Acquire), 0);
        assert!(started.elapsed() < Duration::from_secs(30));
        thread.join().unwrap();
    }

    #[test]
    fn a_cable_that_carries_a_voice_leaves_room_for_one_channel_and_nothing_else_does() {
        // A microphone by its block into cable 1, and straight into the
        // speakers; a program alone into cable 2, both into cable 3.
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"},
                        {"id": 2, "kind": {"type": "app", "exe_path": "player.exe"}, "name": "Player"}],
            "blocks": [{"id": 3, "name": "Voice", "source": 1}],
            "sinks": [{"id": 11, "kind": {"type": "device", "endpoint": "cable-1"}, "name": "Main"},
                      {"id": 12, "kind": {"type": "device", "endpoint": "cable-2"}, "name": "Music"},
                      {"id": 13, "kind": {"type": "device", "endpoint": "cable-3"}, "name": "Both"},
                      {"id": 14, "kind": {"type": "device", "endpoint": "speakers"}, "name": "Speakers"}],
            "links": [{"id": 21, "source": 3, "sink": 11}, {"id": 22, "source": 2, "sink": 12},
                      {"id": 23, "source": 2, "sink": 13}, {"id": 24, "source": 1, "sink": 13}, {"id": 25, "source": 1, "sink": 14}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        let cables = HashMap::from([("cable-1".to_owned(), 1), ("cable-2".to_owned(), 2), ("cable-3".to_owned(), 3)]);
        let folded = |config: &Config| {
            let mut graph = graph_spec(config, &Hotkeys::default(), None);
            let carrying = hold_voices_folded(&mut graph, &cables);
            let mut cables: Vec<u32> = carrying.into_iter().collect();
            cables.sort_unstable();
            (graph.sinks.iter().filter(|s| s.folded).map(|s| s.id).collect::<Vec<_>>(), cables)
        };
        assert_eq!(folded(&config), (vec![11, 13], vec![1, 3]));
        // The voice's cord moved off: its cable is as any other again.
        config.links.retain(|l| l.id != 21);
        assert_eq!(folded(&config), (vec![13], vec![3]));
    }

    #[test]
    fn a_microphone_falls_back_to_the_one_chosen_while_it_is_away() {
        use linemix_engine::Flow;
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "usb-mic"}, "name": "Mic", "fallback": true, "fallback_to": "backup-mic"},
                        {"id": 2, "kind": {"type": "device", "endpoint": "other-mic"}, "name": "Other"}],
            "sinks": [{"id": 3, "kind": {"type": "device", "endpoint": "headset"}, "name": "Headset", "fallback": true}],
            "links": [{"id": 4, "source": 1, "sink": 3}, {"id": 5, "source": 2, "sink": 3}]
        }"#;
        let config: Config = serde_json::from_str(text).unwrap();
        // Neither the microphone nor the headset is here; the backup is.
        let devices = [
            device("built-in-mic", Flow::Capture, "Realtek", true),
            device("backup-mic", Flow::Capture, "USB", false),
            device("speakers", Flow::Render, "Realtek", true),
        ];
        let mut graph = graph_spec(&config, &Hotkeys::default(), None);
        let used = use_fallbacks(&config, &mut graph, &Present::of(&devices, &[], |_| Lookup::Other));
        assert_eq!(used.get(&1).map(String::as_str), Some("backup-mic"));
        // Outputs do not fall back; one that does not fall back stays where it is, waiting.
        assert!(!used.contains_key(&3) && !used.contains_key(&2));
        let kind = |graph: &GraphSpec, id| graph.sources.iter().find(|s| s.id == id).map(|s| s.kind.clone());
        assert_eq!(kind(&graph, 2), Some(SourceKind::Device { endpoint: "other-mic".into() }));
        // The backup away too: Windows' default microphone.
        let without_backup = [device("built-in-mic", Flow::Capture, "Realtek", true)];
        let mut graph = graph_spec(&config, &Hotkeys::default(), None);
        let used = use_fallbacks(&config, &mut graph, &Present::of(&without_backup, &[], |_| Lookup::Other));
        assert_eq!(used.get(&1).map(String::as_str), Some("built-in-mic"));
        // Back again: its own device.
        let back = [device("usb-mic", Flow::Capture, "USB", false), device("backup-mic", Flow::Capture, "USB", false)];
        let mut graph = graph_spec(&config, &Hotkeys::default(), None);
        let used = use_fallbacks(&config, &mut graph, &Present::of(&back, &[], |_| Lookup::Other));
        assert!(!used.contains_key(&1));
        // A LineMix cable as Windows' default is never a fallback, whatever
        // Windows calls it: it is known by its USB serial number.
        let cable_default = [device("cable-mic", Flow::Capture, "2- Stream", true), device("cable-out", Flow::Render, "Realtek", true)];
        let serial_of = |d: &linemix_engine::DeviceInfo| cable_or_other(d.id.starts_with("cable-"));
        let present = Present::of(&cable_default, &[(7, "LMX0000000000AB".into())], serial_of);
        let mut graph = graph_spec(&config, &Hotkeys::default(), None);
        let used = use_fallbacks(&config, &mut graph, &present);
        assert!(!used.contains_key(&1));
        // Its output is known as the cable's, by number, and so is its input.
        assert_eq!(present.cables.get("cable-out"), Some(&7));
        assert_eq!(present.cables.get("cable-mic"), Some(&7));
    }

    #[test]
    fn the_lines_of_a_renamed_cable_go_with_it_to_its_new_device() {
        use linemix_engine::Flow;
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "old-mic"}, "name": "Stream"},
                        {"id": 2, "kind": {"type": "device", "endpoint": "gone-mic"}, "name": "Mic"}],
            "sinks": [{"id": 3, "kind": {"type": "device", "endpoint": "old-out"}, "name": "Stream"},
                      {"id": 4, "kind": {"type": "device", "endpoint": "speakers"}, "name": "Speakers"}],
            "links": [{"id": 5, "source": 2, "sink": 3}, {"id": 6, "source": 1, "sink": 4}],
            "cables": [{"id": 1, "name": "Voice", "enabled": true}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        // Seen as cable 1's before it was renamed; Windows has it under new ids now.
        let were: HashMap<String, u32> = [("old-mic".to_owned(), 1), ("old-out".to_owned(), 1)].into();
        let devices = [
            device("new-mic", Flow::Capture, "Voice", false),
            device("new-out", Flow::Render, "Voice", false),
            device("speakers", Flow::Render, "Realtek", true),
        ];
        let serial_of = |d: &linemix_engine::DeviceInfo| cable_or_other(d.id.starts_with("new-"));
        let present = Present::of(&devices, &[(1, "LMX0000000000AB".into())], serial_of);
        assert!(follow_cables(&mut config, &present, &were));
        let endpoint_of_sink = |config: &Config, id: Id| config.sinks.iter().find(|s| s.id == id).map(|s| s.kind.clone());
        let endpoint_of_source = |config: &Config, id: Id| config.sources.iter().find(|s| s.id == id).map(|s| s.kind.clone());
        assert_eq!(endpoint_of_sink(&config, 3), Some(SinkKind::Device { endpoint: "new-out".into() }));
        assert_eq!(endpoint_of_source(&config, 1), Some(SourceKind::Device { endpoint: "new-mic".into() }));
        // A device that is gone and was never a cable's waits as it did; the speakers stay.
        assert_eq!(endpoint_of_source(&config, 2), Some(SourceKind::Device { endpoint: "gone-mic".into() }));
        assert_eq!(endpoint_of_sink(&config, 4), Some(SinkKind::Device { endpoint: "speakers".into() }));
        // Nothing more to follow.
        assert!(!follow_cables(&mut config, &present, &were));
    }

    /// What Windows says of the test devices: endpoints "<x>-out" and
    /// "<x>-mic" are on the cable named in `serials` for `x`; with `known`
    /// false Windows cannot say which cable yet (just plugged in).
    fn windows_says<'a>(serials: &'a [(&'a str, String)], known: bool) -> impl Fn(&linemix_engine::DeviceInfo) -> Lookup + 'a {
        move |device| match serials.iter().find(|(prefix, _)| device.id.starts_with(&format!("{prefix}-"))) {
            Some((_, serial)) if known => Lookup::Cable(serial.clone()),
            Some(_) => Lookup::NotYet,
            None => Lookup::Other,
        }
    }

    #[test]
    fn a_cable_just_plugged_in_is_known_as_soon_as_windows_can_say_and_its_lines_follow_a_rename() {
        use linemix_engine::Flow;
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "a-mic"}, "name": "Test"},
                        {"id": 2, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 3, "kind": {"type": "device", "endpoint": "a-out"}, "name": "Test"},
                      {"id": 4, "kind": {"type": "device", "endpoint": "speakers"}, "name": "Speakers"},
                      {"id": 5, "kind": {"type": "device", "endpoint": "twin-out"}, "name": "Twin"}],
            "links": [{"id": 6, "source": 2, "sink": 3}, {"id": 7, "source": 1, "sink": 4}],
            "cables": [{"id": 9, "name": "Test", "enabled": true}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        let serial = |name: &str| crate::cables::serial_of(&Cable { id: 9, name: name.into(), ..config.cables[0].clone() });
        let (old, new) = (serial("Test"), serial("Renamed"));
        assert_ne!(old, new, "a renamed cable is another device to Windows");
        let mut seen = HashMap::new();
        let others = [device("mic", Flow::Capture, "Realtek", true), device("speakers", Flow::Render, "Realtek", true)];
        let with = |extra: &[linemix_engine::DeviceInfo]| others.iter().cloned().chain(extra.iter().cloned()).collect::<Vec<_>>();
        let cable = |prefix: &str, adapter: &str| [device(&format!("{prefix}-out"), Flow::Render, adapter, false), device(&format!("{prefix}-mic"), Flow::Capture, adapter, false)];
        let sink = |config: &Config, id: Id| config.sinks.iter().find(|s| s.id == id).map(|s| s.kind.clone()).unwrap();
        let source = |config: &Config, id: Id| config.sources.iter().find(|s| s.id == id).map(|s| s.kind.clone()).unwrap();

        // At start the cable is not plugged in yet.
        let (present, _) = note_devices(&mut config, &mut seen, &with(&[]), windows_says(&[], true));
        assert!(!present.unsettled);
        // Its endpoints come before Windows can say whose they are: unsettled,
        // and neither a cable's nor a fallback default, nor yet a cable's line.
        let mut plugged = with(&cable("a", "Test"));
        plugged[2].is_default = true;
        let serials = [("a", old.clone())];
        let (present, followed) = note_devices(&mut config, &mut seen, &plugged, windows_says(&serials, false));
        assert!(present.unsettled && !followed && present.cables.is_empty());
        assert_ne!(present.default_render.as_deref(), Some("a-out"));
        // With no device chosen to listen on, there is then none to be heard
        // on; one chosen is, for as long as it is there.
        let hearing = |chosen: Option<&str>| chosen.map(|chosen| Some(chosen.to_owned())).or_else(|| present.default_render.clone().map(Some));
        assert_eq!(present.default_render.is_none(), nowhere_to_hear(hearing(None), Some(&present)));
        assert!(!nowhere_to_hear(hearing(Some("speakers")), Some(&present)));
        assert!(nowhere_to_hear(hearing(Some("headset, switched off")), Some(&present)));
        // Not said before the devices have been told.
        assert!(!nowhere_to_hear(Some(None), None) && !nowhere_to_hear(hearing(Some("headset, switched off")), None));
        assert_eq!(config.cable_of_line(3, &|e| owner_of(e, &seen, Some(&present))), None);
        // Looked at again a moment later: known, and its lines are its.
        let (present, followed) = note_devices(&mut config, &mut seen, &plugged, windows_says(&serials, true));
        assert!(!present.unsettled && !followed);
        assert_eq!(present.cables.get("a-out"), Some(&9));
        assert_eq!(present.cables.get("a-mic"), Some(&9));
        assert_eq!(config.cable_of_line(3, &|e| owner_of(e, &seen, Some(&present))), Some(9));
        assert_eq!(config.cable_of_line(1, &|e| owner_of(e, &seen, Some(&present))), Some(9));
        assert_eq!(config.cable_of_line(4, &|e| owner_of(e, &seen, Some(&present))), None);

        // Renamed from its output's card: the cable and both its lines.
        assert!(config.rename_cable(9, "Renamed", &|e| owner_of(e, &seen, Some(&present))));
        assert_eq!((config.sinks[0].name.as_str(), config.sources[0].name.as_str()), ("Renamed", "Renamed"));
        assert_eq!(config.sinks[1].name, "Speakers");
        // Plugged in again under the new name: first gone, then new endpoints
        // Windows cannot place yet; a foreign device that happens to share the
        // name is there too. Nothing moves before the new ones are known.
        let serials = [("b", new.clone()), ("twin", "FOREIGN".to_owned())];
        let (_, followed) = note_devices(&mut config, &mut seen, &with(&[]), windows_says(&serials, true));
        assert!(!followed);
        let replugged = with(&[cable("b", "Renamed"), cable("twin", "Renamed")].concat());
        let (present, followed) = note_devices(&mut config, &mut seen, &replugged, windows_says(&serials[..1], false));
        assert!(present.unsettled && !followed);
        assert_eq!(sink(&config, 3), SinkKind::Device { endpoint: "a-out".into() });
        // Known: both lines go to the new endpoints, the foreign twin is not taken.
        let (present, followed) = note_devices(&mut config, &mut seen, &replugged, windows_says(&serials, true));
        assert!(followed && !present.unsettled);
        assert_eq!(sink(&config, 3), SinkKind::Device { endpoint: "b-out".into() });
        assert_eq!(source(&config, 1), SourceKind::Device { endpoint: "b-mic".into() });
        assert_eq!(sink(&config, 5), SinkKind::Device { endpoint: "twin-out".into() });
        assert_eq!(present.cables.get("twin-out"), None);
        assert_eq!(config.cable_of_line(3, &|e| owner_of(e, &seen, Some(&present))), Some(9));
        assert_eq!(config.cable_of_line(5, &|e| owner_of(e, &seen, Some(&present))), None);
        // Nothing more to follow; a fresh start (nothing seen yet) finds it all in place.
        assert!(!note_devices(&mut config, &mut seen, &replugged, windows_says(&serials, true)).1);
        let mut fresh = HashMap::new();
        let (present, followed) = note_devices(&mut config, &mut fresh, &replugged, windows_says(&serials, true));
        assert!(!followed);
        assert_eq!(config.cable_of_line(3, &|e| owner_of(e, &fresh, Some(&present))), Some(9));
    }

    #[test]
    fn a_cable_windows_cannot_name_yet_is_looked_at_again_soon_and_not_forever() {
        let start = Instant::now();
        assert_eq!(check_in(None, start), None);
        // Just looked at: again in half a second; that time come, at once.
        assert_eq!(check_in(Some((start, start)), start), Some(CABLE_CHECK_EVERY));
        assert_eq!(check_in(Some((start, start)), start + CABLE_CHECK_EVERY), Some(Duration::ZERO));
        assert_eq!(check_in(Some((start, start + Duration::from_secs(3))), start + Duration::from_millis(3200)), Some(Duration::from_millis(300)));
        // Something that only looks like a cable is given up on.
        assert_eq!(check_in(Some((start, start + CABLE_CHECK_FOR)), start + CABLE_CHECK_FOR), None);
    }

    #[test]
    fn whose_an_endpoint_is_tells_a_cable_from_a_device_and_from_one_not_here() {
        use linemix_engine::Flow;
        let devices = [device("cable-out", Flow::Render, "Voice", false), device("speakers", Flow::Render, "Realtek", true)];
        let present = Present::of(&devices, &[(1, "LMX0000000000AB".into())], |d: &linemix_engine::DeviceInfo| cable_or_other(d.id.starts_with("cable-")));
        let were: HashMap<String, u32> = [("cable-out".to_owned(), 1), ("renamed-away".to_owned(), 1)].into();
        assert_eq!(owner_of("cable-out", &were, Some(&present)), Owner::Cable(1));
        assert_eq!(owner_of("renamed-away", &were, Some(&present)), Owner::Cable(1));
        assert_eq!(owner_of("speakers", &were, Some(&present)), Owner::Other);
        assert_eq!(owner_of("unplugged", &were, Some(&present)), Owner::Unknown);
        assert_eq!(owner_of("speakers", &were, None), Owner::Unknown);
    }

    /// A microphone, an output, three blocks on the microphone all into the
    /// output: 10 and 11 in a switch (10 heard), 12 on its own.
    fn voices() -> Config {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "cable"}, "name": "Cable"}],
            "blocks": [{"id": 10, "name": "Normal", "source": 1}, {"id": 11, "name": "Clown", "source": 1},
                       {"id": 12, "name": "Alone", "source": 1}],
            "links": [{"id": 20, "source": 10, "sink": 2}, {"id": 21, "source": 11, "sink": 2},
                      {"id": 22, "source": 12, "sink": 2}, {"id": 23, "source": 1, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        let gate = Slot { id: 1, enabled: true, effect: Effect::Gate(GateSpec::default()), key_id: 0, key: None, key_mode: Default::default() };
        for block in &mut config.blocks {
            block.fx = ChainSpec::from_slots(vec![gate.clone()]);
        }
        let group = config.new_switch(10, "Voices".into());
        config.join_switch(11, group);
        config
    }

    /// A soundboard with one sound on F13, in slot 5.
    fn pad_chain(id: u64, key: Option<linemix_engine::fx::PadKey>) -> ChainSpec {
        use linemix_engine::fx::{Pad, SoundboardSpec};
        let pad = Pad { id, name: "Дудка".into(), path: r"C:\x.mp3".into(), key, ..Pad::default() };
        ChainSpec::from_slots(vec![Slot { id: 5, enabled: true, effect: Effect::Soundboard(SoundboardSpec { pads: vec![pad], ..SoundboardSpec::default() }), key_id: 0, key: None, key_mode: Default::default() }])
    }

    fn f13() -> linemix_engine::fx::PadKey {
        linemix_engine::fx::PadKey { key: 0x7C, ..Default::default() }
    }

    #[test]
    fn midi_inputs_are_wanted_only_by_a_synth_that_plays_from_them_now() {
        use linemix_engine::{FollowerKnobs, NoteSource, SlotKeyMode, VoiceSynthMode, VoiceSynthSpec};
        let mut config = voices();
        assert!(!Core::plays_from_keys(&config));
        let from_keys = VoiceSynthSpec { mode: VoiceSynthMode::Follower, follower: FollowerKnobs { source: NoteSource::Midi, ..Default::default() }, ..Default::default() };
        let slot = |spec, enabled| Slot { id: 7, enabled, effect: Effect::VoiceSynth(spec), key_id: 0, key: None, key_mode: Default::default() };
        config.blocks[1].fx = ChainSpec::from_slots(vec![slot(from_keys, true)]);
        assert!(Core::plays_from_keys(&config));
        // Switched off, played by the voice, or a vocoder (which keeps the
        // setting but takes no notes): the inputs are other programs' to open.
        config.blocks[1].fx = ChainSpec::from_slots(vec![slot(from_keys, false)]);
        assert!(!Core::plays_from_keys(&config));
        config.blocks[1].fx = ChainSpec::from_slots(vec![slot(VoiceSynthSpec { mode: VoiceSynthMode::Vocoder, ..from_keys }, true)]);
        assert!(!Core::plays_from_keys(&config));
        config.blocks[1].fx = ChainSpec::from_slots(vec![slot(VoiceSynthSpec::default(), true)]);
        assert!(!Core::plays_from_keys(&config));
        // On only while a key is held: ready before the key goes down.
        let held = Slot { key_id: 30, key: Some(f13()), key_mode: SlotKeyMode::HoldOn, ..slot(from_keys, false) };
        config.blocks[1].fx = ChainSpec::from_slots(vec![held.clone()]);
        assert!(Core::plays_from_keys(&config));
        // A key that switches it for good leaves it off until pressed.
        config.blocks[1].fx = ChainSpec::from_slots(vec![Slot { key_mode: SlotKeyMode::Toggle, ..held }]);
        assert!(!Core::plays_from_keys(&config));
        // Anywhere: on an output's own effects too.
        config.sinks[0].fx = ChainSpec::from_slots(vec![slot(from_keys, true)]);
        assert!(Core::plays_from_keys(&config));
    }

    #[test]
    fn a_block_with_a_soundboard_and_nothing_plugged_in_runs_on_silence() {
        let mut config = voices();
        let block = config.blocks[2].id;
        config.blocks[2].source = None;
        config.blocks[2].fx = pad_chain(100, None);
        config.repair();
        let graph = graph_spec(&config, &Hotkeys::default(), None);
        let silent = graph.sources.iter().find(|s| s.id == SILENCE + block).expect("a source of silence");
        assert_eq!(silent.kind, SourceKind::Silence);
        assert_eq!(silent.branches[0].id, block);
        let link = graph.links.iter().find(|l| l.id == 22).unwrap();
        assert_eq!((link.source, link.branch), (SILENCE + block, Some(block)));
        // Plugged into the microphone, it runs on the microphone instead.
        config.blocks[2].source = Some(1);
        let graph = graph_spec(&config, &Hotkeys::default(), None);
        assert!(graph.sources.iter().all(|s| s.id < SILENCE));
        // And a block without a soundboard and nothing plugged in carries nothing.
        config.blocks[2].source = None;
        config.blocks[2].fx = ChainSpec::default();
        let graph = graph_spec(&config, &Hotkeys::default(), None);
        assert!(graph.links.iter().all(|l| l.id != 22));
    }

    #[test]
    fn the_keys_of_sounds_are_keys_like_any_other() {
        let mut config = voices();
        config.blocks[0].fx = pad_chain(100, Some(f13()));
        let combo = crate::config::pad_hotkey(f13()).combo;
        // Seen, named and recorded like every key.
        assert!(config.is_pad(100));
        assert!(config.bindings().any(|(id, h)| id == 100 && h.combo == combo));
        let f14 = Combo { key: 0x7D, ..Combo::default() };
        assert!(config.record(100, f14));
        assert_eq!(config.live_pads().next().unwrap().2.key.map(|k| k.key), Some(0x7D));
        // Kept to LineMix together with whatever else is on the key.
        config.blocks[2].hotkey = Some(Hotkey { combo: f14, mode: crate::config::HotkeyMode::Toggle, block: false, cue: false });
        config.set_intercept(f14, true);
        assert!(config.live_pads().next().unwrap().2.key.is_some_and(|k| k.block));
        assert!(config.intercepts(f14));
        // A press does not count as a toggle of anything: only the block's key works the block.
        let mut keys = Hotkeys::default();
        let before = config.blocks[2].enabled;
        assert_eq!(keys.press(&mut config, f14), Some(true));
        assert_ne!(config.blocks[2].enabled, before);
        config.blocks[2].hotkey = None;
        assert_eq!(keys.press(&mut config, f14), None);
        // A soundboard switched off has no keys working.
        if let Some(slot) = config.blocks[0].fx.slots.first_mut() {
            slot.enabled = false;
        }
        assert!(!config.is_pad(100));
    }

    fn link_muted(graph: &GraphSpec, id: Id) -> bool {
        graph.links.iter().find(|l| l.id == id).unwrap().muted
    }

    fn effects_on(graph: &GraphSpec, block: Id) -> bool {
        let branch = graph.sources[0].branches.iter().find(|b| b.id == block).unwrap();
        branch.fx.slots.iter().all(|slot| slot.enabled)
    }

    #[test]
    fn only_the_selected_member_of_a_switch_is_heard() {
        let mut config = voices();
        let keys = Hotkeys::default();
        let graph = graph_spec(&config, &keys, None);
        // The selected one: as any block, effects on, cable open.
        assert!(!link_muted(&graph, 20) && effects_on(&graph, 10));
        // The other: its cable muted (so the engine leaves its effects idle),
        // its settings untouched.
        assert!(link_muted(&graph, 21) && effects_on(&graph, 11));
        // Outside the switch, nothing changes: the lone block and the direct cable.
        assert!(!link_muted(&graph, 22) && !link_muted(&graph, 23));
        // Every block still has its branch, so switching is just a gain.
        assert_eq!(graph.sources[0].branches.len(), 3);

        // Switching over.
        config.select(11);
        let graph = graph_spec(&config, &keys, None);
        assert!(link_muted(&graph, 20) && !link_muted(&graph, 21));
    }

    #[test]
    fn the_selected_member_can_still_be_bypassed() {
        let mut config = voices();
        let keys = Hotkeys::default();
        config.blocks[0].enabled = false;
        let graph = graph_spec(&config, &keys, None);
        // Bypassed: clean sound, not silence.
        assert!(!link_muted(&graph, 20) && !effects_on(&graph, 10));
        // A bypassed member that is not selected is still silent.
        config.select(11);
        let graph = graph_spec(&config, &keys, None);
        assert!(link_muted(&graph, 20));
        // A muted cable from the selected member stays muted.
        config.links[1].muted = true;
        let graph = graph_spec(&config, &keys, None);
        assert!(link_muted(&graph, 21));
    }

    // ---- Profiles -----------------------------------------------------

    /// A profile on its own: a game's sound and the microphone into
    /// headphones, through a block with a gate.
    fn games() -> Config {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic", "gain": 0.5},
                        {"id": 50, "kind": {"type": "app", "exe_path": "C:\\game.exe"}, "name": "Game"}],
            "sinks": [{"id": 51, "kind": {"type": "device", "endpoint": "phones"}, "name": "Phones"}],
            "blocks": [{"id": 52, "name": "Clean", "source": 1}],
            "links": [{"id": 53, "source": 50, "sink": 51}, {"id": 54, "source": 52, "sink": 51, "muted": true}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        config.blocks[0].fx = ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Gate(GateSpec::default()), key_id: 0, key: None, key_mode: Default::default() }]);
        config
    }

    /// `voices` as the first profile and `games` as a second one, the first live.
    fn two_profiles() -> (Config, Id, Id) {
        let mut config = voices();
        let first = config.active_profile;
        config.next_id = 100;
        let second = config.new_profile("Игры".into());
        config.switch_profile(second);
        let alone = games();
        (config.sources, config.sinks, config.blocks, config.links) = (alone.sources, alone.sinks, alone.blocks, alone.links);
        config.switch_profile(first);
        (config, first, second)
    }

    #[test]
    fn after_switching_the_engine_is_given_exactly_the_other_profiles_graph() {
        let (mut config, first, second) = two_profiles();
        let mut keys = Hotkeys::default();
        let before = graph_spec(&config, &keys, None);
        assert!(switch_profile(&mut config, &mut keys, second));
        assert_eq!(graph_spec(&config, &keys, None), graph_spec(&games(), &Hotkeys::default(), None));
        assert!(switch_profile(&mut config, &mut keys, first));
        assert_eq!(graph_spec(&config, &keys, None), before);
        assert!(!switch_profile(&mut config, &mut keys, first), "already live");
    }

    #[test]
    fn a_device_in_both_profiles_keeps_its_id_and_kind_so_its_stream_stays_open() {
        let (mut config, _, second) = two_profiles();
        let mut keys = Hotkeys::default();
        let streams = |graph: &GraphSpec| -> Vec<(Id, SourceKind)> { graph.sources.iter().map(|s| (s.id, s.kind.clone())).collect() };
        let before = streams(&graph_spec(&config, &keys, None));
        switch_profile(&mut config, &mut keys, second);
        let after = streams(&graph_spec(&config, &keys, None));
        // The engine keys a capture by the source's id and what it captures:
        // the microphone is the same entry before and after, so it stays
        // open; the game is new, and what only the first had is gone.
        let mic = (1, SourceKind::Device { endpoint: "mic".into() });
        assert!(before.contains(&mic) && after.contains(&mic));
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 2);
        // A copy keeps every device's id, and a device added to a profile
        // that lacks it takes the id it has elsewhere.
        let copy = config.copy_profile(second, "Копия".into()).unwrap();
        switch_profile(&mut config, &mut keys, copy);
        assert_eq!(streams(&graph_spec(&config, &keys, None)), after);
        let fresh = config.new_profile("Пустой".into());
        switch_profile(&mut config, &mut keys, fresh);
        assert_eq!(config.source_id_elsewhere(&mic.1), Some(1));
        assert_eq!(config.sink_id_elsewhere(&SinkKind::Device { endpoint: "phones".into() }), Some(51));
    }

    #[test]
    fn between_a_profile_and_its_copy_nothing_is_rebuilt_but_the_plugins() {
        let mut config = voices();
        let plugin = linemix_engine::PluginSpec { instance: 90, path: "x.vst3".into(), name: "X".into(), state: String::new(), blocked: false, at_48k: false };
        config.blocks[0].fx.slots.push(Slot { id: 2, enabled: true, effect: Effect::Plugin(plugin), key_id: 0, key: None, key_mode: Default::default() });
        config.next_id = 100;
        let first = config.active_profile;
        let copy = config.copy_profile(first, "Копия".into()).unwrap();
        // The copy differs a little: one cable quieter, one voice selected.
        let mut keys = Hotkeys::default();
        switch_profile(&mut config, &mut keys, copy);
        config.links[3].gain = 0.5;
        config.select(11);
        switch_profile(&mut config, &mut keys, first);

        // What the engine keys its streams, feeds and branches by.
        let shape = |graph: &GraphSpec| {
            let sources: Vec<(Id, SourceKind, Vec<Id>)> =
                graph.sources.iter().map(|s| (s.id, s.kind.clone(), s.branches.iter().map(|b| b.id).collect())).collect();
            let sinks: Vec<(Id, SinkKind)> = graph.sinks.iter().map(|s| (s.id, s.kind.clone())).collect();
            let links: Vec<(Id, Id, Id, Option<Id>)> = graph.links.iter().map(|l| (l.id, l.source, l.sink, l.branch)).collect();
            (sources, sinks, links)
        };
        let before = graph_spec(&config, &keys, None);
        switch_profile(&mut config, &mut keys, copy);
        let after = graph_spec(&config, &keys, None);
        assert_eq!(shape(&before), shape(&after), "a stream, feed or branch would be rebuilt");
        // Only what differs differs: the gain, the voice heard, and the plugin
        // instance, which is the copy's own.
        assert_eq!(after.links[3].gain, 0.5);
        assert!(link_muted(&after, 20) && !link_muted(&after, 21));
        let instance = |graph: &GraphSpec| match &graph.sources[0].branches[0].fx.slots[1].effect {
            Effect::Plugin(spec) => spec.instance,
            _ => unreachable!(),
        };
        assert_eq!(instance(&before), 90);
        assert_ne!(instance(&after), 90);
    }

    #[test]
    fn held_keys_are_let_go_of_on_switching() {
        use crate::config::{Hotkey, HotkeyMode};
        use crate::keys::Combo;
        let (mut config, first, second) = two_profiles();
        // Push-to-talk on the microphone, and the second voice held on its key.
        let hold = |vk| Some(Hotkey { combo: Combo::plain(vk), mode: HotkeyMode::HoldOn, block: false, cue: false });
        config.sources[0].hotkey = hold(0x41);
        config.blocks.iter_mut().find(|b| b.id == 11).unwrap().hotkey = hold(0x42);
        let mut keys = Hotkeys::default();
        keys.press(&mut config, Combo::plain(0x41));
        keys.press(&mut config, Combo::plain(0x42));
        let source = config.sources[0].clone();
        assert!(!keys.muted(source.id, source.muted, &source.hotkey), "talking");
        assert_eq!(config.switches[0].active, Some(11), "held on the second voice");

        switch_profile(&mut config, &mut keys, second);
        // Nothing is held any more, and the profile left keeps the voice it
        // goes back to, not the one that was only held.
        assert!(keys.muted(source.id, source.muted, &source.hotkey), "push-to-talk left open");
        let kept = config.profiles.iter().find(|p| p.id == first).unwrap().setup.as_ref().unwrap();
        assert_eq!(kept.switches[0].active, Some(10));
        // Letting go of the keys now changes nothing in the profile that is live.
        assert!(!keys.release(&mut config, 0x41));
        assert!(!keys.release(&mut config, 0x42));
        // Back: the microphone waits for its key again.
        switch_profile(&mut config, &mut keys, first);
        let graph = graph_spec(&config, &keys, None);
        assert!(graph.sources[0].muted);
        assert!(!link_muted(&graph, 20) && link_muted(&graph, 21));
    }

    #[test]
    fn the_last_minutes_of_one_output_are_not_carried_over_to_another() {
        let two_minutes = 120 * 48_000;
        // The same output and length: the ring goes on, with what it holds.
        assert!(ring_goes_on(Some((Some(3), two_minutes)), Some(3), two_minutes));
        // Another output chosen, running at the same rate: a ring of its
        // own, or the file saved begins with what the first one played.
        assert!(!ring_goes_on(Some((Some(3), two_minutes)), Some(4), two_minutes));
        // Another length asked for, or the output turned out to run at
        // another rate: made anew.
        assert!(!ring_goes_on(Some((Some(3), two_minutes)), Some(3), 120 * 192_000));
        // Switched off, the ring goes; off with none kept, nothing is done.
        assert!(!ring_goes_on(Some((Some(3), two_minutes)), None, two_minutes));
        assert!(ring_goes_on(None, None, two_minutes));
        // Switched on: one is made.
        assert!(!ring_goes_on(None, Some(3), two_minutes));
    }

    #[test]
    fn only_profile_keys_and_the_live_profiles_keys_work() {
        use crate::config::{Hotkey, HotkeyMode};
        use crate::keys::Combo;
        let (mut config, first, second) = two_profiles();
        let toggle = |vk| Some(Hotkey { combo: Combo::plain(vk), mode: HotkeyMode::Toggle, block: false, cue: false });
        config.links[0].hotkey = toggle(0x75);
        config.profiles.iter_mut().find(|p| p.id == second).unwrap().hotkey = toggle(0x7C);
        let mut keys = Hotkeys::default();
        // A profile's key is not worked as a mute or a switch.
        assert_eq!(keys.press(&mut config, Combo::plain(0x7C)), None);
        assert_eq!(config.profile_for_key(Combo::plain(0x7C)), Some(second));
        switch_profile(&mut config, &mut keys, second);
        // The first profile's cable key sleeps with it.
        assert_eq!(keys.press(&mut config, Combo::plain(0x75)), None);
        switch_profile(&mut config, &mut keys, first);
        assert_eq!(keys.press(&mut config, Combo::plain(0x75)), Some(true));
        assert!(config.links[0].muted);
    }
}
