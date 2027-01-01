//! Keeps the virtual cables that are switched on plugged into Windows.
//!
//! Plugging in runs an external program and takes a moment, so it happens on
//! a worker thread; the window only reads the resulting status.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, Sender, unbounded};
use linemix_cable::comeback::Comebacks;
use linemix_cable::roles::{Event, Keeper, ROLE_NAMES, Snapshot, roles_in_words};
use linemix_cable::{CableHost, CableSpec, Insert, InsertFactory, Quality, RecordingWatch, attach, defaults};
use linemix_engine::dsp::{CHANNELS, GUARD_AHEAD_SECONDS, Guard, OverloadNote, RAMP_SECONDS};
use linemix_engine::{ChainShared, ChainSpec, ChainState};
use parking_lot::Mutex;

use crate::config;
use crate::platform::Signals;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CableState {
    /// Being plugged in.
    Starting,
    /// Windows has it.
    On,
    Failed(String),
}

/// A cable that should be plugged in, and the default roles the user has
/// given it (`config::Cable::default_roles`): taken when it is plugged in;
/// for one plugged in already, what the worker has seen since counts.
type Wanted = (CableSpec, u8);

enum Request {
    /// Make the plugged-in cables match this list.
    Sync(Vec<Wanted>),
    /// Windows' devices changed: look again at the cables' default roles.
    Refresh,
    /// Windows started playing into cable `id`: say in the log who plays.
    Playing(u32),
}

#[derive(Default)]
struct Status {
    states: HashMap<u32, CableState>,
    /// Default roles the user has given each plugged-in cable, one bit per
    /// role (see `linemix_cable::roles`): what it held when it was plugged
    /// in, with what the user changed in Windows since.
    roles: HashMap<u32, u8>,
}

/// The effect chains of the cables, by cable id. A chain exists from the
/// first time its cable is mentioned and is shared with the cable while it
/// is plugged in, so changing an effect is heard at once.
type Chains = Arc<Mutex<HashMap<u32, Arc<ChainShared>>>>;

/// By cable id, whether it carries a microphone (see
/// `core::hold_voices_folded`): what its effects make is then held low
/// enough for programs that record it into one channel. Shared with the
/// cable as its chain is.
type Voices = Arc<Mutex<HashMap<u32, Arc<AtomicBool>>>>;

/// A cable's effect chain, running inside the cable.
struct CableFx {
    shared: Arc<ChainShared>,
    state: ChainState,
    /// Holds what the effects make below full scale, a millisecond late.
    guard: Guard,
    voice: Arc<AtomicBool>,
    overload: OverloadNote,
    /// Whether the guard is in the cable's way. With no effect on, the
    /// cable passes its sound as it comes, on time; the guard's
    /// millisecond comes in and goes with the effects, blended over
    /// `blend_frames` as an effect is, never as a jump in time (a click).
    guarding: bool,
    /// Frames left of the blend, and whether the guard is coming in.
    blend_left: u32,
    coming: bool,
    blend_frames: u32,
    /// The sound as it came to the guard, for the blend; room for a second
    /// of it, so that the cable's thread never has to ask for memory.
    before: Vec<f32>,
}

impl CableFx {
    fn new(shared: Arc<ChainShared>, voice: Arc<AtomicBool>, rate: u32, place: String) -> Self {
        let mut state = ChainState::new(rate);
        state.prepare(&shared);
        // The cable's sound does not wait for an effect added later.
        state.build_aside();
        Self {
            shared,
            state,
            guard: Guard::new(rate),
            voice,
            overload: OverloadNote::new(place),
            guarding: false,
            blend_left: 0,
            coming: false,
            blend_frames: ((rate as f32 * RAMP_SECONDS) as u32).max(1),
            before: Vec::with_capacity(rate as usize * CHANNELS),
        }
    }
}

impl Insert for CableFx {
    fn is_active(&self) -> bool {
        // The last effect switched off still fades out, and the guard
        // blends out after it.
        self.shared.is_active() || self.state.is_running() || self.guarding
    }

    fn process(&mut self, stereo: &mut [f32]) {
        // The thread is the cable's, which knows nothing of effects dying
        // away; a few nanoseconds, so asked for each time.
        linemix_engine::flush_denormals();
        let wanted = self.shared.is_active() || self.state.is_running();
        self.state.process(&self.shared, stereo);
        if wanted && (!self.guarding || !self.coming) {
            if !self.guarding {
                self.guard.clear();
            }
            // In, or back in from half-way out.
            self.blend_left = if self.guarding { self.blend_frames - self.blend_left } else { self.blend_frames };
            (self.guarding, self.coming) = (true, true);
        } else if !wanted && self.guarding && self.coming {
            self.blend_left = self.blend_frames - self.blend_left;
            self.coming = false;
        }
        let blending = self.blend_left > 0 || !self.coming;
        if blending && stereo.len() <= self.before.capacity() {
            self.before.clear();
            self.before.extend_from_slice(stereo);
        }
        self.guard.hold_folded(self.voice.load(Ordering::Relaxed));
        let loudest = self.guard.run(stereo);
        self.overload.report(loudest);
        if blending && stereo.len() == self.before.len() {
            for (frame, dry) in stereo.chunks_exact_mut(CHANNELS).zip(self.before.chunks_exact(CHANNELS)) {
                if self.blend_left == 0 {
                    // Out: from here on the sound passes on time.
                    frame.copy_from_slice(dry);
                    continue;
                }
                let done = 1.0 - self.blend_left as f32 / self.blend_frames as f32;
                let wet = 0.5 - 0.5 * (std::f32::consts::PI * if self.coming { done } else { 1.0 - done }).cos();
                frame[0] = dry[0] + (frame[0] - dry[0]) * wet;
                frame[1] = dry[1] + (frame[1] - dry[1]) * wet;
                self.blend_left -= 1;
            }
        }
        if !self.coming && self.blend_left == 0 {
            self.guarding = false;
        }
    }
}

pub struct Cables {
    requests: Sender<Request>,
    status: Arc<Mutex<Status>>,
    chains: Chains,
    voices: Voices,
}

/// What a cable of the configuration is plugged in as.
fn spec_of(cable: &config::Cable) -> CableSpec {
    // Never the prompt mode: measured, it saves about 10 ms at rest but
    // clicks as soon as the computer is moderately busy.
    CableSpec { id: cable.id, name: cable.name.clone(), quality: cable.quality.into(), prompt: false }
}

/// The USB serial number Windows knows cable `cable` by: what its devices
/// are recognised by (see `linemix_cable::defaults::cable_serial_of`).
pub fn serial_of(cable: &config::Cable) -> String {
    spec_of(cable).serial()
}

/// What a program's own output is plugged in as: a cable of the usual kind
/// at 48 kHz and 24 bits, which carries what Windows mixes unchanged.
fn own_spec(cable: &crate::own_output::OwnCable) -> CableSpec {
    CableSpec { id: cable.id, name: cable.name.clone(), quality: linemix_cable::Quality::High, prompt: false }
}

/// The serial number of a program's own output.
pub fn own_serial(cable: &crate::own_output::OwnCable) -> String {
    own_spec(cable).serial()
}

/// Page the driver that cables need can be downloaded from.
pub const DRIVER_URL: &str = "https://github.com/vadimgrn/usbip-win2/releases/latest";

impl Cables {
    /// `recording` is told, by cable number, whenever a program starts or
    /// stops recording from a cable.
    pub fn new(signals: Arc<Signals>, recording: Arc<dyn Fn(u32, bool) + Send + Sync>) -> Self {
        let (requests, inbox) = unbounded::<Request>();
        let status = Arc::new(Mutex::new(Status::default()));
        let chains = Chains::default();
        let voices = Voices::default();
        linemix_cable::on_playback(Arc::new({
            let requests = requests.clone();
            move |id, on| {
                if on {
                    let _ = requests.send(Request::Playing(id));
                }
            }
        }));
        let _ = std::thread::Builder::new().name("linemix-cables".into()).spawn({
            let status = status.clone();
            let chains = chains.clone();
            let voices = voices.clone();
            move || {
                let mut worker = Worker {
                    host: None,
                    hub_ports: HashMap::new(),
                    status,
                    signals,
                    chains,
                    voices,
                    recording,
                    roles: Roles::default(),
                    players_said: HashMap::new(),
                    idle_said: HashSet::new(),
                };
                loop {
                    // While a cable is arriving Windows is looked at on a
                    // timer too: its endpoints may come minutes late.
                    let first = match worker.roles.keeper.next_look(Instant::now()) {
                        Some(wait) => match inbox.recv_timeout(wait) {
                            Ok(request) => Some(request),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => break,
                        },
                        None => match inbox.recv() {
                            Ok(request) => Some(request),
                            Err(_) => break,
                        },
                    };
                    // Only the latest list matters; a refresh is implied by
                    // every sync.
                    let mut wanted = None;
                    let mut playing = Vec::new();
                    for request in first.into_iter().chain(inbox.try_iter()) {
                        match request {
                            Request::Sync(list) => wanted = Some(list),
                            Request::Refresh => linemix_cable::levels::look_again(),
                            Request::Playing(id) => {
                                if !playing.contains(&id) {
                                    playing.push(id);
                                }
                            }
                        }
                    }
                    if let Some(wanted) = wanted {
                        worker.reconcile(wanted);
                        linemix_cable::levels::look_again();
                    }
                    for id in playing {
                        worker.say_who_plays(id);
                    }
                    worker.roles.tend();
                    worker.replug_if_due();
                    worker.publish_roles();
                }
                // The application is exiting: dropping the host unplugs
                // every cable.
            }
        });
        Self { requests, status, chains, voices }
    }

    /// The cables a microphone is connected to, by number.
    pub fn carry_voices(&self, carrying: &HashSet<u32>) {
        let mut voices = self.voices.lock();
        for id in carrying {
            voices.entry(*id).or_default();
        }
        for (id, voice) in voices.iter() {
            voice.store(carrying.contains(id), Ordering::Relaxed);
        }
    }

    /// The shared state of the effects inside cable `id`.
    pub fn chain(&self, id: u32) -> Arc<ChainShared> {
        self.chains.lock().entry(id).or_default().clone()
    }

    /// Set the effects inside a cable. Takes effect at once, plugged in or not.
    pub fn set_fx(&self, id: u32, fx: &ChainSpec) {
        self.chain(id).set(fx);
    }

    /// The delay a cable's effects add as they run, with the guard's
    /// millisecond that comes with them.
    pub fn running_latency_ms(&self, id: u32) -> Option<f32> {
        let chain = self.chain(id);
        chain.running_latency_ms().map(|ms| if chain.is_active() { ms + GUARD_AHEAD_SECONDS * 1000.0 } else { ms })
    }

    /// Read and reset how hard each of a cable's effects works.
    pub fn read_load(&self, id: u32, out: &mut Vec<Option<f32>>) {
        self.chain(id).take_load(out);
    }

    /// Read and reset the gain-reduction meters of a cable's effects.
    pub fn read_reduction(&self, id: u32, out: &mut Vec<f32>) {
        self.chain(id).take_reduction(out);
    }

    /// Read and reset what the effect at slot position `index` inside a
    /// cable has measured for its window.
    pub fn read_readings(&self, id: u32, index: usize) -> linemix_engine::fx::Readings {
        self.chain(id).take_readings(index)
    }

    pub fn take_findings(&self, id: u32) -> Vec<(u64, Vec<f32>)> {
        self.chain(id).take_findings()
    }

    /// The driver that plugs cables into Windows is installed.
    pub fn driver_installed() -> bool {
        attach::is_available()
    }

    /// Make the plugged-in cables match the configuration, and the
    /// programs' own outputs `own` (see `own_output`). Their effects are set
    /// apart from this (`set_fx`): which of them run depends on held keys.
    pub fn sync(&self, cables: &[config::Cable], own: &[crate::own_output::OwnCable]) {
        // The chain of a cable taken away is emptied and kept: the cable is
        // still plugged in, and one made anew under its number before the
        // worker gets to it is that very cable, which goes on with this chain.
        for (id, chain) in self.chains.lock().iter() {
            if !cables.iter().any(|cable| cable.id == *id) && !own.iter().any(|cable| cable.id == *id) {
                chain.set(&ChainSpec::default());
            }
        }
        let wanted = cables
            .iter()
            .filter(|cable| cable.enabled)
            .map(|cable| (spec_of(cable), cable.default_roles))
            // An own output never keeps a role Windows gives it on arrival:
            // nothing but its program is to play into it.
            .chain(own.iter().map(|cable| (own_spec(cable), 0)))
            .collect();
        let _ = self.requests.send(Request::Sync(wanted));
    }

    /// Windows' audio devices changed; see to the cables' roles now.
    pub fn refresh(&self) {
        let _ = self.requests.send(Request::Refresh);
    }

    pub fn state(&self, id: u32) -> Option<CableState> {
        self.status.lock().states.get(&id).cloned()
    }

    /// Default roles the user has given a plugged-in cable, once it is on.
    pub fn roles(&self, id: u32) -> Option<u8> {
        self.status.lock().roles.get(&id).copied()
    }
}

struct Worker {
    host: Option<CableHost>,
    /// Hub port each attached cable is on.
    hub_ports: HashMap<u32, u32>,
    status: Arc<Mutex<Status>>,
    signals: Arc<Signals>,
    chains: Chains,
    voices: Voices,
    recording: Arc<dyn Fn(u32, bool) + Send + Sync>,
    roles: Roles,
    /// What the log last said of who plays into each cable, and when: said
    /// again only when it changes, or a while later.
    players_said: HashMap<u32, (String, Instant)>,
    /// Programs said to have an idle session on a cable, by cable.
    idle_said: HashSet<(u32, String)>,
}

/// The default roles of the plugged-in cables: see `linemix_cable::roles`.
#[derive(Default)]
struct Roles {
    keeper: Keeper,
    /// The devices that come and go (see `linemix_cable::comeback`).
    comebacks: Comebacks,
    /// Each watched cable's name, by serial, for the log.
    names: HashMap<String, String>,
    /// Cables whose endpoints came after `attach::plug` returned, by
    /// serial: their sample format is set when they come.
    unformatted: HashMap<String, Quality>,
    /// Give-backs Windows refused, said once each.
    refused: HashSet<(String, usize, String)>,
}

/// Who holds each default role in `snapshot`, for the log. The multimedia
/// role is said to be "the same" when the general one's holder has it.
fn defaults_in_words(snapshot: &Snapshot) -> String {
    let id = |slot: usize| snapshot.holders[slot].as_ref().map(|holder| holder.id.as_str());
    let holder = |slot: usize| id(slot).map_or_else(|| "none".to_owned(), |id| snapshot.describe(id));
    let multimedia = |general: usize| if id(general + 1) == id(general) { "the same".to_owned() } else { holder(general + 1) };
    format!(
        "playback {} (multimedia {}), communications playback {}; recording {} (multimedia {}), communications recording {}",
        holder(0),
        multimedia(0),
        holder(2),
        holder(3),
        multimedia(3),
        holder(5)
    )
}

impl Roles {
    /// Cable `serial` (called `name`) is about to be plugged in; the user
    /// has given it the roles `keep`.
    fn plugging(&mut self, serial: &str, name: &str, keep: u8) {
        // Windows may not be able to tell for a moment, its audio service
        // starting again for one: it is asked a few times.
        let look = |attempt| {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
            defaults::look()
        };
        let before = (0..5).find_map(look).unwrap_or_default();
        log::info!("cable {name}: plugging in; its roles on record: {}; Windows' defaults: {}", roles_in_words(keep), defaults_in_words(&before));
        self.keeper.plugging(serial, keep, &before, Instant::now());
        self.names.insert(serial.to_owned(), name.to_owned());
    }

    fn forget(&mut self, serial: &str) {
        self.keeper.forget(serial, Instant::now());
        self.names.remove(serial);
        self.unformatted.remove(serial);
    }

    /// Look at Windows and see to the roles as the keeper decides. Returns
    /// how many were given back.
    fn tend(&mut self) -> usize {
        let Some(mut now) = defaults::look() else { return 0 };
        let keeper = &self.keeper;
        let chosen = |serial: &str, slot: usize| keeper.keep_of(serial).is_some_and(|keep| keep & (1 << slot) != 0);
        for take in self.comebacks.step(&now, Instant::now(), chosen) {
            let to = &take.back_to;
            match defaults::give_role(&to.id, take.slot) {
                Ok(()) => {
                    log::info!("\u{ab}{}\u{bb} was made the {} by Windows, or stood in for another, as devices came and went: given back to {}", take.by, ROLE_NAMES[take.slot], now.describe(&to.id));
                    self.comebacks.given(&take);
                    // Nothing has happened, as far as the cables go.
                    now.holders[take.slot] = Some(take.back_to);
                }
                Err(error) => log::warn!("could not give the {} back to {}: {error}", ROLE_NAMES[take.slot], now.describe(&to.id)),
            }
        }
        if self.keeper.is_empty() {
            return 0;
        }
        let events = self.keeper.step(now.clone(), Instant::now());
        let mut given = 0;
        for event in events {
            let name = |serial: &str| self.names.get(serial).cloned().unwrap_or_else(|| serial.to_owned());
            match event {
                Event::Arrived { serial, after } => {
                    log::info!("cable {}: its endpoints arrived {:.1} s after it was plugged in; Windows' defaults now: {}", name(&serial), after.as_secs_f32(), defaults_in_words(&now));
                    if let Some(quality) = self.unformatted.remove(&serial) {
                        defaults::set_format_of_cable(&serial, quality.rate(), quality.sample_bytes());
                    }
                }
                Event::GiveBack { serial, slot, to, returned } => {
                    // First the giving, then the words.
                    let why = || match returned {
                        true => "it had it before it went away, and is back".to_owned(),
                        // What was in front: were it a program devices are
                        // chosen in, it would be one to know (see
                        // `linemix_cable::choosing`).
                        false => format!("Windows gave it to the cable as it arrived; in front: {}", linemix_cable::choosing::programs_in_front().join(", ")),
                    };
                    match defaults::give_role(&to, slot) {
                        Ok(()) => {
                            given += 1;
                            self.refused.remove(&(serial.clone(), slot, to.clone()));
                            log::info!("cable {}: {} given back to {} ({})", name(&serial), ROLE_NAMES[slot], now.describe(&to), why());
                        }
                        Err(error) => {
                            if self.refused.insert((serial.clone(), slot, to.clone())) {
                                log::warn!("cable {}: could not give the {} back to {}: {error}", name(&serial), ROLE_NAMES[slot], now.describe(&to));
                            }
                        }
                    }
                }
                Event::Recorded { serial, slot, from } => {
                    log::info!("cable {}: the user made it the {} in Windows (it was {}); kept from now on", name(&serial), ROLE_NAMES[slot], now.describe(&from));
                }
                Event::Dropped { serial, slot, to } => {
                    log::info!("cable {}: no longer the {} (now {}); no longer kept", name(&serial), ROLE_NAMES[slot], now.describe(&to));
                }
                Event::TakenAgain { serial } => {
                    log::warn!("cable {}: Windows made it a default device again after it was plugged in again; given back, and not plugged in a third time", name(&serial));
                }
                Event::Fell { serial, slot, from } => match from {
                    Some(from) => log::info!(
                        "cable {}: Windows made it the {} because {} is gone; not kept, given back when that is here again",
                        name(&serial),
                        ROLE_NAMES[slot],
                        now.describe(&from)
                    ),
                    None => log::info!("cable {}: Windows made it the {}, with no other device to give it to; not kept", name(&serial), ROLE_NAMES[slot]),
                },
            }
        }
        given
    }
}

impl Worker {
    fn set(&self, id: u32, state: Option<CableState>) {
        let mut status = self.status.lock();
        match state {
            Some(state) => {
                status.states.insert(id, state);
            }
            None => {
                status.states.remove(&id);
                status.roles.remove(&id);
            }
        }
        drop(status);
        self.signals.repaint();
    }

    /// Say in the log which programs play into cable `id`: Windows started
    /// playing into it. LineMix's own output to it is one; any other is a
    /// program that chose the cable, or Windows' default device being it.
    fn say_who_plays(&mut self, id: u32) {
        let Some(host) = &self.host else { return };
        let Some(cable) = host.list().into_iter().find(|cable| cable.spec.id == id) else { return };
        let (Some(endpoint), _) = defaults::endpoints_of(&cable.spec.serial()) else { return };
        let own = std::process::id();
        let players = linemix_engine::apps::players_on(&endpoint);
        let program_of = |player: &linemix_engine::apps::Player| {
            if player.pid == own {
                "LineMix".to_owned()
            } else {
                player.program.as_deref().map_or_else(|| format!("process {}", player.pid), linemix_engine::apps::exe_name)
            }
        };
        let name = cable.spec.name.clone();
        // Windows keeps a program's session on an endpoint, inactive, after
        // its stream has closed: no proof of anything. Said once each, apart.
        for player in players.iter().filter(|player| !player.active && player.pid != own) {
            let program = program_of(player);
            if self.idle_said.insert((id, program.clone())) {
                log::info!("cable {id} \u{ab}{name}\u{bb}: {program} has an idle session on it (not playing into it)");
            }
        }
        // Only a running stream plays into the cable; "silent": running,
        // with no signal in it just now.
        let active: Vec<&linemix_engine::apps::Player> = players.iter().filter(|player| player.active).collect();
        let named: Vec<String> =
            active.iter().map(|player| format!("{}{}", program_of(player), if player.sounding { "" } else { " (silent)" })).collect();
        let foreign = active.iter().any(|player| player.pid != own);
        let said = if foreign {
            format!("another program plays into it: {}", named.join(", "))
        } else if named.is_empty() {
            "no program's stream is seen running on it yet".to_owned()
        } else {
            "only LineMix plays into it".to_owned()
        };
        // Windows starts and stops playing into a cable in quick runs.
        let now = Instant::now();
        if self.players_said.get(&id).is_some_and(|(before, at)| *before == said && now.duration_since(*at) < Duration::from_secs(2)) {
            return;
        }
        self.players_said.insert(id, (said.clone(), now));
        let serial = cable.spec.serial();
        // A program running a stream into a cable that is just arriving and
        // is nobody's default: after the cable was plugged in again, that
        // program chose the cable itself.
        let arriving = self.roles.keeper.is_arriving(&serial, now) && self.roles.keeper.keep_of(&serial) == Some(0);
        match (foreign && arriving, self.roles.keeper.was_replugged(&serial)) {
            (true, true) => log::warn!("cable {id} \u{ab}{name}\u{bb}: {said}, after it was plugged in again: that program chose the cable itself"),
            (true, false) => log::info!("cable {id} \u{ab}{name}\u{bb}: {said}, while it is arriving"),
            _ => log::info!("cable {id} \u{ab}{name}\u{bb}: {said}"),
        }
    }

    /// Plug in once more every cable Windows made a default as it arrived
    /// (see `linemix_cable::roles::Keeper::replug_due`): a program that
    /// moved onto it in that moment is thrown off it, back to the real
    /// default device.
    fn replug_if_due(&mut self) {
        for serial in self.roles.keeper.replug_due(Instant::now()) {
            let Some(cable) = self.host.as_ref().and_then(|host| {
                host.list().into_iter().find(|cable| cable.spec.serial().eq_ignore_ascii_case(&serial) && cable.attached)
            }) else {
                // Not plugged in (any more): nothing to undo.
                self.roles.keeper.replugging(&serial, Instant::now());
                continue;
            };
            let (id, name, quality) = (cable.spec.id, cable.spec.name.clone(), cable.spec.quality);
            let Some(&hub_port) = self.hub_ports.get(&id) else {
                self.roles.keeper.replugging(&serial, Instant::now());
                continue;
            };
            log::info!("cable \u{ab}{name}\u{bb}: Windows made it a default device as it arrived; plugged in again so that no program stays on it");
            // Who is on it now, to be thrown off by this.
            self.players_said.remove(&id);
            self.say_who_plays(id);
            self.players_said.remove(&id);
            // Being plugged in, as at the start: no error shown meanwhile.
            self.set(id, Some(CableState::Starting));
            self.roles.keeper.replugging(&serial, Instant::now());
            if let Some(host) = &self.host {
                host.expect_unplug(id);
            }
            if let Err(error) = attach::detach(hub_port) {
                log::warn!("cable \u{ab}{name}\u{bb}: could not unplug it to plug it in again: {error}");
                self.set(id, Some(CableState::On));
                continue;
            }
            attach::wait_gone(&serial);
            let Some(host) = &self.host else { return };
            // The host lets go of the connection a moment after Windows has
            // let go of the device; it can be plugged in again only then.
            let free_by = Instant::now() + Duration::from_secs(3);
            while Instant::now() < free_by && host.list().iter().any(|cable| cable.spec.id == id && cable.attached) {
                std::thread::sleep(Duration::from_millis(20));
            }
            self.roles.keeper.replugging(&serial, Instant::now());
            let roles = &mut self.roles;
            let mut plug = || attach::plug(host.port(), &cable.busid, &serial, quality, || roles.tend());
            let plugged = plug().or_else(|error| {
                // Nobody asked for this plugging in, so nobody is there to
                // try again when Windows was not ready for it.
                log::warn!("cable {id}: plugging it in again: {error}; once more");
                std::thread::sleep(Duration::from_secs(2));
                plug()
            });
            match plugged {
                Ok(plugged) => {
                    if !plugged.arrived && !self.roles.keeper.has_arrived(&serial) {
                        self.roles.unformatted.insert(serial.clone(), quality);
                    }
                    self.hub_ports.insert(id, plugged.hub_port);
                    self.set(id, Some(CableState::On));
                    linemix_cable::levels::look_again();
                }
                Err(error) => {
                    self.roles.forget(&serial);
                    self.hub_ports.remove(&id);
                    log::warn!("cable {id}: plugging it in again: {error}");
                    self.set(id, Some(CableState::Failed(error)));
                }
            }
        }
    }

    /// Tell which default roles the user has given each plugged-in cable.
    fn publish_roles(&self) {
        let Some(host) = &self.host else { return };
        let kept: Vec<(u32, u8)> = host
            .list()
            .into_iter()
            .filter(|cable| cable.attached)
            .filter_map(|cable| self.roles.keeper.keep_of(&cable.spec.serial()).map(|keep| (cable.spec.id, keep)))
            .collect();
        let mut status = self.status.lock();
        let mut changed = false;
        for (id, roles) in kept {
            if status.states.get(&id) == Some(&CableState::On) && status.roles.insert(id, roles) != Some(roles) {
                changed = true;
            }
        }
        drop(status);
        if changed {
            self.signals.repaint();
        }
    }

    fn reconcile(&mut self, wanted: Vec<Wanted>) {
        if self.host.is_none() {
            if wanted.is_empty() {
                return;
            }
            match CableHost::start(0) {
                Ok(host) => {
                    self.host = Some(host);
                    // No program's own volume changes reach what a cable
                    // carries (see the module).
                    linemix_cable::levels::keep();
                }
                Err(error) => {
                    for (spec, _) in &wanted {
                        self.set(spec.id, Some(CableState::Failed(error.to_string())));
                    }
                    return;
                }
            }
        }
        let Some(host) = &self.host else { return };

        // Unplug what is no longer wanted, or is wanted in a different form.
        for cable in host.list() {
            if !wanted.iter().any(|(spec, _)| *spec == cable.spec) {
                host.remove(cable.spec.id);
                self.roles.forget(&cable.spec.serial());
                self.hub_ports.remove(&cable.spec.id);
                self.set(cable.spec.id, None);
                if cable.attached {
                    // It may be plugged straight back in with new settings;
                    // let Windows finish removing the old one first.
                    attach::wait_gone(&cable.spec.serial());
                }
            }
        }

        for (spec, keep) in wanted {
            let (id, quality, name, serial) = (spec.id, spec.quality, spec.name.clone(), spec.serial());
            let busid = host.add(spec);
            // The cable runs its effect chain on whatever passes through.
            let shared = self.chains.lock().entry(id).or_default().clone();
            let voice = self.voices.lock().entry(id).or_default().clone();
            let place = format!("cable {name}");
            let factory: InsertFactory = Arc::new(move |rate| Box::new(CableFx::new(shared.clone(), voice.clone(), rate, place.clone())));
            host.set_insert(id, Some(factory));
            let recording = self.recording.clone();
            let watch: RecordingWatch = Arc::new(move |on| recording(id, on));
            host.set_watch(id, Some(watch));
            // A program's own output hands what is played into it straight
            // to the engine (see `own_output`).
            if crate::own_output::is_own(id) {
                let tap = crate::own_output::Handover::new(id, quality.rate()).map(|tap| Arc::new(tap) as Arc<dyn linemix_cable::Tap>);
                host.set_tap(id, tap);
            }
            if host.list().iter().any(|cable| cable.spec.id == id && cable.attached) {
                self.set(id, Some(CableState::On));
                continue;
            }
            self.set(id, Some(CableState::Starting));
            // Quit and started again at once, the program may be here before
            // Windows has let go of the cables the copy before this one had.
            attach::wait_gone(&serial);
            self.roles.plugging(&serial, &name, keep);
            let roles = &mut self.roles;
            match attach::plug(host.port(), &busid, &serial, quality, || roles.tend()) {
                Ok(plugged) => {
                    if plugged.arrived {
                        // Its format is set already.
                    } else if roles.keeper.has_arrived(&serial) {
                        // Seen by the last look only.
                        attach::set_format(&serial, quality, || roles.tend());
                    } else {
                        roles.unformatted.insert(serial.clone(), quality);
                        log::info!(
                            "cable {name}: its endpoints are not there 10 s after it was plugged in (Windows may be installing its driver); its default roles are watched until they come"
                        );
                    }
                    self.hub_ports.insert(id, plugged.hub_port);
                    self.set(id, Some(CableState::On));
                    // Now, not when the last of them is in: a program may
                    // turn it down at once.
                    linemix_cable::levels::look_again();
                }
                Err(error) => {
                    self.roles.forget(&serial);
                    log::warn!("cable {id}: {error}");
                    self.set(id, Some(CableState::Failed(error)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_cables_own_effects_lift_leaves_room_for_one_channel_when_it_carries_a_voice() {
        let shared = Arc::new(ChainShared::new());
        let lifts: ChainSpec = serde_json::from_value(serde_json::json!({
            "slots": [{ "id": 1, "enabled": true, "effect": { "type": "eq", "enabled": true, "preamp_db": 12.0, "bands": [] } }]
        }))
        .unwrap();
        shared.set(&lifts);
        let voice: Arc<AtomicBool> = Arc::default();
        let mut fx = CableFx::new(shared, voice.clone(), 48_000, "cable test".into());
        let mut top = || {
            let mut sound: Vec<f32> = (0..48_000)
                .flat_map(|n| {
                    let v = 0.5 * (std::f32::consts::TAU * 220.0 * n as f32 / 48_000.0).sin();
                    [v, v]
                })
                .collect();
            sound.chunks_mut(48 * CHANNELS).for_each(|packet| fx.process(packet));
            sound[24_000..].chunks_exact(CHANNELS).fold(0.0f32, |m, f| m.max((f[0] + f[1]).abs() * std::f32::consts::FRAC_1_SQRT_2))
        };
        assert!(top() > 1.3, "the test is too quiet to tell");
        voice.store(true, Ordering::Relaxed);
        assert!(top() <= 0.9661);
    }

    /// A cable's sound through its insert as the cable runs it: packets of
    /// 1 ms, through the insert only while it says it is active.
    #[test]
    fn the_guard_comes_into_a_cable_and_goes_without_a_jump_in_time() {
        let rate = 48_000u32;
        let shared = Arc::new(ChainShared::new());
        let mut fx = CableFx::new(shared.clone(), Arc::default(), rate, "cable test".into());
        let delay = Guard::new(rate).delay_frames();
        let on: ChainSpec = serde_json::from_value(serde_json::json!({
            "slots": [{ "id": 1, "enabled": true, "effect": { "type": "eq", "enabled": true, "preamp_db": 0.0, "bands": [] } }]
        }))
        .unwrap();
        let off = ChainSpec::default();
        let frames = rate as usize;
        let input: Vec<f32> = (0..frames)
            .flat_map(|n| {
                let v = 0.5 * (std::f32::consts::TAU * 440.0 * n as f32 / rate as f32).sin();
                [v, -v]
            })
            .collect();
        let packet = rate as usize / 1000;
        let run = |fx: &mut CableFx| {
            let mut output = input.clone();
            for (n, chunk) in output.chunks_mut(packet * CHANNELS).enumerate() {
                match n {
                    100 => shared.set(&on),
                    300 => shared.set(&off),
                    _ => {}
                }
                if fx.is_active() {
                    fx.process(chunk);
                }
            }
            output
        };
        let largest =
            |output: &[f32]| output.chunks_exact(CHANNELS).collect::<Vec<_>>().windows(2).fold(0.0f32, |m, w| m.max((w[1][0] - w[0][0]).abs()));
        let output = run(&mut fx);
        // No step larger than the sine's own: no jump in time either way.
        let own = 0.5 * std::f32::consts::TAU * 440.0 / rate as f32;
        assert!(largest(&output) < own * 1.05, "a step of {} against the sine's own {own}", largest(&output));
        // Without the blend the millisecond would come and go as a jump.
        let mut abrupt = CableFx::new(shared.clone(), Arc::default(), rate, "cable test".into());
        abrupt.blend_frames = 1;
        assert!(largest(&run(&mut abrupt)) > own * 5.0);
        // In: the sound a millisecond late; out again: on time, bit for bit.
        let at = |ms: usize| ms * packet * CHANNELS;
        for i in (at(150)..at(290)).step_by(CHANNELS) {
            assert!((output[i] - input[i - delay * CHANNELS]).abs() < 1e-5, "frame {}", i / CHANNELS);
        }
        assert!(!fx.is_active());
        assert_eq!(output[at(350)..], input[at(350)..]);
    }
}
