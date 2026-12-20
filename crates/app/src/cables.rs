//! Keeps the virtual cables that are switched on plugged into Windows.
//!
//! Plugging in runs an external program and takes a moment, so it happens on
//! a worker thread; the window only reads the resulting status.

use std::collections::HashMap;
use std::sync::Arc;

use crossbeam_channel::{Sender, unbounded};
use linemix_cable::{CableHost, CableSpec, Insert, InsertFactory, RecordingWatch, attach, defaults};
use linemix_engine::dsp::{Guard, OverloadNote};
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

/// A cable that should be plugged in, and the default roles it may keep.
type Wanted = (CableSpec, u8);

enum Request {
    /// Make the plugged-in cables match this list.
    Sync(Vec<Wanted>),
    /// Look again at which default roles the cables hold.
    Refresh,
}

#[derive(Default)]
struct Status {
    states: HashMap<u32, CableState>,
    /// Default roles each plugged-in cable holds, one bit per role.
    roles: HashMap<u32, u8>,
}

/// The effect chains of the cables, by cable id. A chain exists from the
/// first time its cable is mentioned and is shared with the cable while it
/// is plugged in, so changing an effect is heard at once.
type Chains = Arc<Mutex<HashMap<u32, Arc<ChainShared>>>>;

/// A cable's effect chain, running inside the cable.
struct CableFx {
    shared: Arc<ChainShared>,
    state: ChainState,
    /// Holds what the effects make below full scale.
    guard: Guard,
    overload: OverloadNote,
}

impl Insert for CableFx {
    fn is_active(&self) -> bool {
        // The last effect switched off still fades out.
        self.shared.is_active() || self.state.is_running()
    }

    fn process(&mut self, stereo: &mut [f32]) {
        self.state.process(&self.shared, stereo);
        let loudest = self.guard.run(stereo);
        self.overload.report(loudest);
    }
}

pub struct Cables {
    requests: Sender<Request>,
    status: Arc<Mutex<Status>>,
    chains: Chains,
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
        let _ = std::thread::Builder::new().name("linemix-cables".into()).spawn({
            let status = status.clone();
            let chains = chains.clone();
            move || {
                let mut worker = Worker { host: None, hub_ports: HashMap::new(), status, signals, chains, recording };
                while let Ok(first) = inbox.recv() {
                    // Only the latest list matters; a refresh is implied by
                    // every sync.
                    let mut wanted = None;
                    for request in std::iter::once(first).chain(inbox.try_iter()) {
                        if let Request::Sync(list) = request {
                            wanted = Some(list);
                        }
                    }
                    if let Some(wanted) = wanted {
                        worker.reconcile(wanted);
                    }
                    worker.note_roles();
                }
                // The application is exiting: dropping the host unplugs
                // every cable.
            }
        });
        Self { requests, status, chains }
    }

    /// The shared state of the effects inside cable `id`.
    pub fn chain(&self, id: u32) -> Arc<ChainShared> {
        self.chains.lock().entry(id).or_default().clone()
    }

    /// Set the effects inside a cable. Takes effect at once, plugged in or not.
    pub fn set_fx(&self, id: u32, fx: &ChainSpec) {
        self.chain(id).set(fx);
    }

    /// The delay a cable's effects add as they run.
    pub fn running_latency_ms(&self, id: u32) -> Option<f32> {
        self.chain(id).running_latency_ms()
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
    /// programs' own outputs `own` (see `own_output`).
    pub fn sync(&self, cables: &[config::Cable], own: &[crate::own_output::OwnCable]) {
        for cable in cables {
            self.set_fx(cable.id, &cable.fx);
        }
        self.chains.lock().retain(|id, _| cables.iter().any(|cable| cable.id == *id) || own.iter().any(|cable| cable.id == *id));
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

    /// Windows' audio devices changed; see which roles the cables hold now.
    pub fn refresh(&self) {
        let _ = self.requests.send(Request::Refresh);
    }

    pub fn state(&self, id: u32) -> Option<CableState> {
        self.status.lock().states.get(&id).cloned()
    }

    /// Default roles a plugged-in cable holds, once known.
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
    recording: Arc<dyn Fn(u32, bool) + Send + Sync>,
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

    /// Record which default roles each plugged-in cable holds.
    fn note_roles(&self) {
        let Some(host) = &self.host else { return };
        let held: Vec<(u32, u8)> = host
            .list()
            .into_iter()
            .filter(|cable| cable.attached)
            .map(|cable| (cable.spec.id, defaults::held_by(&cable.spec.serial())))
            .collect();
        let mut status = self.status.lock();
        for (id, roles) in held {
            // Only for cables that have settled in; one that is still being
            // plugged in may hold a role Windows is about to lose again.
            if status.states.get(&id) == Some(&CableState::On) {
                status.roles.insert(id, roles);
            }
        }
        drop(status);
        self.signals.repaint();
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
            let place = format!("cable {name}");
            let factory: InsertFactory = Arc::new(move |rate| {
                let mut state = ChainState::new(rate);
                state.prepare(&shared);
                Box::new(CableFx { shared: shared.clone(), state, guard: Guard::new(rate), overload: OverloadNote::new(place.clone()) })
            });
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
            match attach::plug(host.port(), &busid, &serial, quality, keep) {
                Ok(port) => {
                    self.hub_ports.insert(id, port);
                    self.set(id, Some(CableState::On));
                }
                Err(error) => {
                    log::warn!("cable {id}: {error}");
                    self.set(id, Some(CableState::Failed(error)));
                }
            }
        }
    }
}
