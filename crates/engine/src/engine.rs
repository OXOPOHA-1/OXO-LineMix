//! The engine: keeps the running audio streams in line with the graph the
//! application asked for.
//!
//! [`Engine::apply`] can be called as often as you like. Gain and mute changes
//! take effect immediately through atomics; structural changes (a new cable,
//! a removed source) are handed to a control thread that opens and closes
//! streams. Streams exist only while they are needed: a source or sink that
//! is not connected to anything costs nothing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use parking_lot::Mutex;

use crate::model::{
    GraphSpec, Id, ListenStatus, ListenTarget, MAX_LATENCY_MS, MIN_LATENCY_MS, NodeStatus, PROMPT_LATENCY_MS, SinkKind, SourceKind,
};
use crate::pipe::{self, BranchShared, LinkShared, Listen, SinkShared, SourceShared};
use crate::win::capture::{self, CaptureCmd, CaptureHandle, CaptureTarget};
use crate::win::devices::{self, DeviceWatcher};
use crate::win::render::{self, RenderCmd, RenderHandle};
use crate::win::{ComGuard, OpenError, apps};

/// Something the application may want to react to. Delivered on an engine
/// thread; handlers must return quickly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineEvent {
    /// Endpoints were added, removed, renamed, or the default changed.
    DevicesChanged,
    /// The status of at least one source or sink changed.
    StatusChanged,
}

/// Peak levels since the previous read, linear (1.0 = full scale).
#[derive(Default, Debug)]
pub struct Levels {
    pub sources: HashMap<Id, f32>,
    pub links: HashMap<Id, f32>,
    pub sinks: HashMap<Id, f32>,
    pub branches: HashMap<Id, f32>,
}

pub struct Engine {
    shared: Arc<Shared>,
    control: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    registry: Mutex<Registry>,
    status: Mutex<HashMap<Id, NodeStatus>>,
    listen_status: Mutex<ListenStatus>,
    notify: Box<dyn Fn(EngineEvent) + Send + Sync>,
}

/// Live parameter blocks by id, plus the structure last sent to the control
/// thread so that pure gain changes do not wake it.
#[derive(Default)]
struct Registry {
    sources: HashMap<Id, Arc<SourceShared>>,
    links: HashMap<Id, Arc<LinkShared>>,
    sinks: HashMap<Id, Arc<SinkShared>>,
    branches: HashMap<Id, Arc<BranchShared>>,
    /// Volume of the listening output.
    listen: Arc<SinkShared>,
    structure: Option<Structure>,
    /// The cables a program records from now, by cable number.
    recorded: HashSet<u32>,
    /// The outputs that sleep while their cable is not recorded from.
    sleepers: HashMap<Id, u32>,
}

/// The parts of a graph that decide which streams exist.
#[derive(Clone, PartialEq, Default)]
struct Structure {
    sources: Vec<(Id, SourceKind)>,
    sinks: Vec<(Id, SinkKind)>,
    /// `(link, source, sink)`
    links: Vec<(Id, Id, Id)>,
    /// `(branch, source)`
    branches: Vec<(Id, Id)>,
    /// `(link, branch)` for the links that start from a branch.
    link_branches: Vec<(Id, Id)>,
    /// The outputs played as soon as they can be (`SinkSpec::prompt`).
    prompt_sinks: Vec<Id>,
    latency_ms: u32,
    /// Capture devices taken as they are (see `GraphSpec::raw_capture`).
    raw_capture: bool,
    /// What to listen in on, and on which endpoint (`None` = the default).
    listen: Option<(ListenTarget, Option<String>)>,
}

impl Structure {
    fn branch_of_link(&self, link: Id) -> Option<Id> {
        self.link_branches.iter().find(|(id, _)| *id == link).map(|(_, branch)| *branch)
    }
}

struct Plan {
    structure: Structure,
    sources: HashMap<Id, Arc<SourceShared>>,
    links: HashMap<Id, Arc<LinkShared>>,
    sinks: HashMap<Id, Arc<SinkShared>>,
    branches: HashMap<Id, Arc<BranchShared>>,
    listen: Arc<SinkShared>,
}

enum Message {
    Apply(Box<Plan>),
    DevicesChanged,
    /// A stream ended, or a device fell silent or gives sound again.
    StreamEnded,
    Shutdown,
}

impl Engine {
    /// Start an idle engine. `notify` is called from engine threads.
    pub fn new(notify: impl Fn(EngineEvent) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            registry: Mutex::new(Registry::default()),
            status: Mutex::new(HashMap::new()),
            listen_status: Mutex::new(ListenStatus::Off),
            notify: Box::new(notify),
        });
        let (control, inbox) = unbounded();
        let thread = std::thread::Builder::new()
            .name("linemix-control".into())
            .spawn({
                let shared = shared.clone();
                let control = control.clone();
                move || Control::new(shared, control).run(inbox)
            })
            .expect("spawn control thread");
        Self { shared, control, thread: Some(thread) }
    }

    /// Keep the last minutes of output `sink` in `rewind` (`None`: of no
    /// output). Outputs made later are not included: call again after
    /// `apply`.
    pub fn set_rewind(&self, sink: Option<Id>, rewind: Option<Arc<crate::rewind::Rewind>>) {
        let registry = self.shared.registry.lock();
        for (id, shared) in &registry.sinks {
            let wanted = if Some(*id) == sink { rewind.clone() } else { None };
            let mut kept = shared.rewind.lock();
            let same = match (&*kept, &wanted) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same {
                *kept = wanted;
            }
        }
    }

    /// Make the running streams match `graph`.
    ///
    /// Ids must be unique across sources, sinks and links.
    pub fn apply(&self, graph: &GraphSpec) {
        let mut registry = self.shared.registry.lock();

        registry.sources.retain(|id, _| graph.sources.iter().any(|s| s.id == *id));
        registry.sinks.retain(|id, _| graph.sinks.iter().any(|s| s.id == *id));
        registry.links.retain(|id, _| graph.links.iter().any(|l| l.id == *id));
        registry.branches.retain(|id, _| graph.sources.iter().any(|s| s.branches.iter().any(|b| b.id == *id)));

        for source in &graph.sources {
            let shared = registry.sources.entry(source.id).or_default();
            // The effects before the volume, here and below: a line switched on
            // together with a new effect finds it on order.
            shared.chain.set(&source.fx);
            shared.gain.set(effective_gain(source.gain, source.muted));
            shared.volume.set(effective_gain(source.gain, false));
            shared.set_channel_mode(source.channels);
            shared.set_pair(source.pair);
            shared.stay_awake.store(graph.sources_stay_awake, std::sync::atomic::Ordering::Release);
            for branch in &source.branches {
                registry.branches.entry(branch.id).or_default().chain.set(&branch.fx);
            }
        }
        registry.sleepers = graph.sinks.iter().filter_map(|sink| sink.sleeps_with.map(|cable| (sink.id, cable))).collect();
        for sink in &graph.sinks {
            let recorded = sink.sleeps_with.is_some_and(|cable| registry.recorded.contains(&cable));
            let shared = registry.sinks.entry(sink.id).or_default();
            shared.chain.set(&sink.fx);
            shared.gain.set(effective_gain(sink.gain, sink.muted));
            shared.volume.set(effective_gain(sink.gain, false));
            shared.demand.set(sink.sleeps_with.is_some(), recorded);
            shared.prompt.store(sink.prompt, std::sync::atomic::Ordering::Relaxed);
        }
        for link in &graph.links {
            let shared = registry.links.entry(link.id).or_default();
            shared.chain.set(&link.fx);
            shared.gain.set(effective_gain(link.gain, link.muted));
            shared.volume.set(effective_gain(link.gain, false));
        }
        if let Some(listen) = &graph.listen {
            registry.listen.gain.set(effective_gain(listen.gain, false));
        }

        let structure = Structure {
            sources: graph.sources.iter().map(|s| (s.id, s.kind.clone())).collect(),
            sinks: graph.sinks.iter().map(|s| (s.id, s.kind.clone())).collect(),
            links: graph.links.iter().map(|l| (l.id, l.source, l.sink)).collect(),
            branches: graph.sources.iter().flat_map(|s| s.branches.iter().map(|b| (b.id, s.id))).collect(),
            link_branches: graph.links.iter().filter_map(|l| l.branch.map(|branch| (l.id, branch))).collect(),
            prompt_sinks: graph.sinks.iter().filter(|s| s.prompt).map(|s| s.id).collect(),
            latency_ms: graph.latency_ms.clamp(MIN_LATENCY_MS, MAX_LATENCY_MS),
            raw_capture: graph.raw_capture,
            listen: graph.listen.as_ref().map(|listen| (listen.target, listen.endpoint.clone())),
        };
        if registry.structure.as_ref() == Some(&structure) {
            return;
        }
        registry.structure = Some(structure.clone());
        let plan = Plan {
            structure,
            sources: registry.sources.clone(),
            links: registry.links.clone(),
            sinks: registry.sinks.clone(),
            branches: registry.branches.clone(),
            listen: registry.listen.clone(),
        };
        let _ = self.control.send(Message::Apply(Box::new(plan)));
    }

    /// Say whether a program records from LineMix cable `cable` now. The
    /// outputs into it that may sleep (`SinkSpec::sleeps_with`) sleep while
    /// none does, and wake the moment one starts. Quick: may be called from
    /// the cable's own thread.
    pub fn cable_recording(&self, cable: u32, recording: bool) {
        self.shared.cable_recording(cable, recording);
    }

    /// [`Engine::cable_recording`] as something the cables can keep and
    /// call from their own threads.
    pub fn cable_watch(&self) -> Arc<dyn Fn(u32, bool) + Send + Sync> {
        let shared = self.shared.clone();
        Arc::new(move |cable, recording| shared.cable_recording(cable, recording))
    }

    /// The outputs that sleep now, and the LineMix cables some program
    /// records from: sound sent into the others is heard by nobody.
    pub fn sleepers(&self) -> (HashSet<Id>, HashSet<u32>) {
        let registry = self.shared.registry.lock();
        let asleep = registry.sinks.iter().filter(|(_, sink)| sink.demand.is_asleep()).map(|(id, _)| *id).collect();
        (asleep, registry.recorded.iter().copied().collect())
    }

    /// Whether listening in is working, and if not, why.
    pub fn listen_status(&self) -> ListenStatus {
        *self.shared.listen_status.lock()
    }
}

impl Shared {
    fn cable_recording(&self, cable: u32, recording: bool) {
        let mut registry = self.registry.lock();
        let changed = if recording { registry.recorded.insert(cable) } else { registry.recorded.remove(&cable) };
        if !changed {
            return;
        }
        let registry = &*registry;
        for (sink, _) in registry.sleepers.iter().filter(|(_, of)| **of == cable) {
            if let Some(shared) = registry.sinks.get(sink) {
                shared.demand.set(true, recording);
            }
        }
    }
}

impl Engine {
    /// The delay the chain of `id` adds as it runs, plugins included; `None`
    /// while it has not run.
    pub fn running_latency_ms(&self, id: Id) -> Option<f32> {
        let registry = self.shared.registry.lock();
        if let Some(source) = registry.sources.get(&id) {
            source.chain.running_latency_ms()
        } else if let Some(link) = registry.links.get(&id) {
            link.chain.running_latency_ms()
        } else if let Some(sink) = registry.sinks.get(&id) {
            sink.chain.running_latency_ms()
        } else if let Some(branch) = registry.branches.get(&id) {
            branch.chain.running_latency_ms()
        } else {
            None
        }
    }

    /// Read and reset how hard each effect of the chain of `id` works (see
    /// `ChainShared::take_load`), in chain order.
    pub fn read_load(&self, id: Id, out: &mut Vec<Option<f32>>) {
        let registry = self.shared.registry.lock();
        if let Some(source) = registry.sources.get(&id) {
            source.chain.take_load(out);
        } else if let Some(link) = registry.links.get(&id) {
            link.chain.take_load(out);
        } else if let Some(sink) = registry.sinks.get(&id) {
            sink.chain.take_load(out);
        } else if let Some(branch) = registry.branches.get(&id) {
            branch.chain.take_load(out);
        } else {
            out.clear();
        }
    }

    /// Read and reset the gain-reduction meters of the effect chain on a
    /// source, cable or sink: dB per effect, in chain order, 0 = none.
    pub fn read_reduction(&self, id: Id, out: &mut Vec<f32>) {
        let registry = self.shared.registry.lock();
        if let Some(source) = registry.sources.get(&id) {
            source.chain.take_reduction(out);
        } else if let Some(link) = registry.links.get(&id) {
            link.chain.take_reduction(out);
        } else if let Some(sink) = registry.sinks.get(&id) {
            sink.chain.take_reduction(out);
        } else if let Some(branch) = registry.branches.get(&id) {
            branch.chain.take_reduction(out);
        } else {
            out.clear();
        }
    }

    /// Read and reset what the effect at slot position `index` of the chain
    /// of `id` has measured for its window.
    pub fn read_readings(&self, id: Id, index: usize) -> crate::fx::Readings {
        let registry = self.shared.registry.lock();
        let chain = registry
            .sources
            .get(&id)
            .map(|source| &source.chain)
            .or_else(|| registry.links.get(&id).map(|link| &link.chain))
            .or_else(|| registry.sinks.get(&id).map(|sink| &sink.chain))
            .or_else(|| registry.branches.get(&id).map(|branch| &branch.chain));
        chain.map(|chain| chain.take_readings(index)).unwrap_or_default()
    }

    /// Run `work` on the shared state of the effect chain of `id` (a
    /// source, cable or sink), if there is one.
    pub fn with_chain<R>(&self, id: Id, work: impl FnOnce(&crate::fx::ChainShared) -> R) -> Option<R> {
        let registry = self.shared.registry.lock();
        let chain = registry
            .sources
            .get(&id)
            .map(|source| &source.chain)
            .or_else(|| registry.links.get(&id).map(|link| &link.chain))
            .or_else(|| registry.sinks.get(&id).map(|sink| &sink.chain))
            .or_else(|| registry.branches.get(&id).map(|branch| &branch.chain));
        chain.map(work)
    }

    /// Collect what the effects in the chain of `id` have measured on request.
    pub fn take_findings(&self, id: Id) -> Vec<crate::fx::Finding> {
        let registry = self.shared.registry.lock();
        let chain = registry
            .sources
            .get(&id)
            .map(|source| &source.chain)
            .or_else(|| registry.links.get(&id).map(|link| &link.chain))
            .or_else(|| registry.sinks.get(&id).map(|sink| &sink.chain))
            .or_else(|| registry.branches.get(&id).map(|branch| &branch.chain));
        chain.map(|chain| chain.take_findings()).unwrap_or_default()
    }

    /// Read and reset the peak meters.
    pub fn read_levels(&self, levels: &mut Levels) {
        let registry = self.shared.registry.lock();
        levels.sources.clear();
        levels.links.clear();
        levels.sinks.clear();
        levels.sources.extend(registry.sources.iter().map(|(id, s)| (*id, s.meter.take())));
        levels.links.extend(registry.links.iter().map(|(id, l)| (*id, l.meter.take())));
        levels.sinks.extend(registry.sinks.iter().map(|(id, s)| (*id, s.meter.take())));
        levels.branches.clear();
        levels.branches.extend(registry.branches.iter().map(|(id, b)| (*id, b.meter.take())));
    }

    /// How many channels the device of source `id` gives, while it is open
    /// (0 otherwise): more than two offer a choice of which pair to take.
    pub fn source_channels(&self, id: Id) -> u8 {
        let registry = self.shared.registry.lock();
        registry.sources.get(&id).map_or(0, |source| source.device_channels.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// How sound is getting through every source, cable and output: the
    /// glitches each has counted since it started, and the delay it adds
    /// now in milliseconds (see `pipe::Health`).
    pub fn read_health(&self) -> HashMap<Id, (u32, f32)> {
        let registry = self.shared.registry.lock();
        let sources = registry.sources.iter().map(|(id, s)| (*id, s.health.read()));
        let links = registry.links.iter().map(|(id, l)| (*id, l.health.read()));
        let sinks = registry.sinks.iter().map(|(id, s)| (*id, s.health.read()));
        sources.chain(links).chain(sinks).collect()
    }

    /// Current status of every source and sink in the applied graph.
    pub fn status(&self) -> HashMap<Id, NodeStatus> {
        self.shared.status.lock().clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.control.send(Message::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn effective_gain(gain: f32, muted: bool) -> f32 {
    if muted || !gain.is_finite() { 0.0 } else { gain.clamp(0.0, 8.0) }
}

/// One open capture stream. A device source has exactly one; an application
/// source has one per running instance of the program.
#[derive(Clone, PartialEq, Eq, Hash)]
struct CaptureKey {
    source: Id,
    target: CaptureTarget,
}

struct RunningSink {
    kind: SinkKind,
    handle: RenderHandle,
    /// Different every time the sink is opened.
    serial: u64,
}

/// The stream that plays the copy being listened to, and what feeds it.
struct Listening {
    target: ListenTarget,
    endpoint: String,
    latency_ms: u32,
    output: RenderHandle,
    /// Feeds from the capture streams of the source being listened to, with
    /// the serial of the stream each was handed to.
    feeds: HashMap<CaptureKey, (u64, u64)>,
    /// Feed from the mix of the sink being listened to: `(feed, sink serial)`.
    tap: Option<(u64, u64)>,
}

/// What listening needs from the rest of the graph.
enum ListenPlan {
    Line { source: Id, link: Option<Id>, branch: Option<Id> },
    Mix { sink: Id },
}

/// The listening output's entry in the failure table.
const LISTEN_ID: Id = Id::MAX;

struct Feed {
    id: u64,
    sink: Id,
    /// The streams the two halves were handed to. If either has since been
    /// reopened, its half is gone and the feed has to be built again.
    capture_serial: u64,
    sink_serial: u64,
}

/// How long to wait before trying again to open something that failed.
const RETRY_AFTER: Duration = Duration::from_secs(2);
/// A device that has just appeared (a LineMix cable a moment after it is
/// plugged in, a headset just connected) can refuse to open until Windows
/// has finished setting it up. For this long a refusal counts as the
/// device not being there yet, not as an error, and it is tried again
/// every `SETTLING_RETRY`.
const SETTLING: Duration = Duration::from_secs(5);
const SETTLING_RETRY: Duration = Duration::from_millis(500);
/// How often running programs are re-scanned while application sources exist.
const TICK: Duration = Duration::from_millis(1500);

struct Control {
    shared: Arc<Shared>,
    sender: Sender<Message>,
    plan: Plan,
    sinks: HashMap<Id, RunningSink>,
    captures: HashMap<CaptureKey, CaptureHandle>,
    feeds: HashMap<(CaptureKey, Id), Feed>,
    /// When opening a source or sink last failed, and why.
    failures: HashMap<Id, (Instant, NodeStatus)>,
    /// Since when opening it has failed without a break.
    failing_since: HashMap<Id, Instant>,
    next_feed: u64,
    next_serial: u64,
    /// Cushion the existing feeds were built with.
    latency_ms: u32,
    listening: Option<Listening>,
}

impl Control {
    fn new(shared: Arc<Shared>, sender: Sender<Message>) -> Self {
        Self {
            shared,
            sender,
            plan: Plan {
                structure: Structure::default(),
                sources: HashMap::new(),
                links: HashMap::new(),
                sinks: HashMap::new(),
                branches: HashMap::new(),
                listen: Arc::default(),
            },
            sinks: HashMap::new(),
            captures: HashMap::new(),
            feeds: HashMap::new(),
            failures: HashMap::new(),
            failing_since: HashMap::new(),
            next_feed: 1,
            next_serial: 1,
            latency_ms: 0,
            listening: None,
        }
    }

    fn run(mut self, inbox: Receiver<Message>) {
        let _com = ComGuard::new();
        let watcher = {
            let sender = self.sender.clone();
            DeviceWatcher::new(move || {
                let _ = sender.send(Message::DevicesChanged);
            })
        };
        if let Err(error) = &watcher {
            log::warn!("device notifications unavailable: {error}");
        }

        loop {
            let first = match inbox.recv_timeout(TICK) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            // Device changes arrive in bursts; handle a burst as one.
            let mut devices_changed = false;
            let mut shutdown = false;
            for message in first.into_iter().chain(inbox.try_iter()) {
                match message {
                    Message::Apply(plan) => self.plan = *plan,
                    Message::DevicesChanged => devices_changed = true,
                    Message::StreamEnded => {}
                    Message::Shutdown => shutdown = true,
                }
            }
            if shutdown {
                break;
            }
            if devices_changed {
                // Whatever failed before may work now.
                self.failures.clear();
                (self.shared.notify)(EngineEvent::DevicesChanged);
            }
            self.reconcile();
        }

        // Close streams before COM goes away.
        self.listening = None;
        self.feeds.clear();
        self.captures.clear();
        self.sinks.clear();
        drop(watcher);
    }

    fn may_try(&self, id: Id) -> bool {
        let settling = self.failing_since.get(&id).is_some_and(|since| since.elapsed() < SETTLING);
        let wait = if settling { SETTLING_RETRY } else { RETRY_AFTER };
        self.failures.get(&id).is_none_or(|(at, _)| at.elapsed() >= wait)
    }

    fn record_failure(&mut self, id: Id, error: OpenError) {
        let now = Instant::now();
        let since = *self.failing_since.entry(id).or_insert(now);
        let status = match error {
            OpenError::Missing => NodeStatus::Missing,
            OpenError::Failed(reason) => {
                log::warn!("node {id}: {reason}");
                if now.duration_since(since) < SETTLING { NodeStatus::Missing } else { NodeStatus::Error(reason) }
            }
        };
        self.failures.insert(id, (now, status));
    }

    /// It opened: whatever failed before is over.
    fn opened(&mut self, id: Id) {
        self.failures.remove(&id);
        self.failing_since.remove(&id);
    }

    fn reconcile(&mut self) {
        let structure = self.plan.structure.clone();
        let source_ids: HashSet<Id> = structure.sources.iter().map(|(id, _)| *id).collect();
        let sink_ids: HashSet<Id> = structure.sinks.iter().map(|(id, _)| *id).collect();
        // Links whose both ends exist.
        let links: Vec<(Id, Id, Id)> = structure
            .links
            .iter()
            .copied()
            .filter(|(_, source, sink)| source_ids.contains(source) && sink_ids.contains(sink))
            .collect();

        // ---- Sinks: open the ones that have at least one cable. ----
        let wanted_sinks: HashMap<Id, &SinkKind> = structure
            .sinks
            .iter()
            .filter(|(id, _)| links.iter().any(|(_, _, sink)| sink == id))
            .map(|(id, kind)| (*id, kind))
            .collect();
        self.sinks.retain(|id, running| {
            running.handle.is_alive() && wanted_sinks.get(id).is_some_and(|kind| **kind == running.kind)
        });
        for (&id, &kind) in &wanted_sinks {
            if self.sinks.contains_key(&id) || !self.may_try(id) {
                continue;
            }
            let Some(shared) = self.plan.sinks.get(&id).cloned() else { continue };
            let SinkKind::Device { endpoint } = kind;
            let sender = self.sender.clone();
            match render::spawn(endpoint.clone(), shared, move || {
                let _ = sender.send(Message::StreamEnded);
            }) {
                Ok(handle) => {
                    self.opened(id);
                    let serial = self.next_serial;
                    self.next_serial += 1;
                    self.sinks.insert(id, RunningSink { kind: kind.clone(), handle, serial });
                }
                Err(error) => self.record_failure(id, error),
            }
        }

        // ---- Listening: decide what it needs, open its output. ----
        let (listen_plan, mut listen_status) = self.plan_listening(&structure, &links);
        let listen_source = match (&listen_plan, &self.listening) {
            (Some(ListenPlan::Line { source, .. }), Some(_)) => Some(*source),
            _ => None,
        };

        // ---- Captures: open sources that feed at least one open sink. ----
        let mut processes: Option<Vec<apps::ProcessEntry>> = None;
        let mut wanted_captures: HashSet<CaptureKey> = HashSet::new();
        let mut absent_sources: HashSet<Id> = HashSet::new();
        for (id, kind) in &structure.sources {
            let feeds_open_sink =
                links.iter().any(|(_, source, sink)| source == id && self.sinks.contains_key(sink));
            if !feeds_open_sink && listen_source != Some(*id) {
                continue;
            }
            match kind {
                SourceKind::Device { endpoint } => {
                    wanted_captures
                        .insert(CaptureKey { source: *id, target: CaptureTarget::Endpoint(endpoint.clone(), structure.raw_capture) });
                }
                SourceKind::Loopback { endpoint } => {
                    wanted_captures
                        .insert(CaptureKey { source: *id, target: CaptureTarget::Loopback(endpoint.clone()) });
                }
                SourceKind::Silence => {
                    wanted_captures.insert(CaptureKey { source: *id, target: CaptureTarget::Silence });
                }
                SourceKind::Inlet { name } => {
                    wanted_captures.insert(CaptureKey { source: *id, target: CaptureTarget::Inlet(name.clone()) });
                }
                SourceKind::App { exe_path } => {
                    let processes = processes.get_or_insert_with(apps::snapshot_processes);
                    let roots = apps::program_roots(processes, exe_path);
                    if roots.is_empty() {
                        absent_sources.insert(*id);
                    }
                    for pid in roots {
                        wanted_captures.insert(CaptureKey { source: *id, target: CaptureTarget::Process(pid) });
                    }
                }
            }
        }
        self.captures.retain(|key, handle| handle.is_alive() && wanted_captures.contains(key));
        for key in &wanted_captures {
            if self.captures.contains_key(key) || !self.may_try(key.source) {
                continue;
            }
            let Some(shared) = self.plan.sources.get(&key.source).cloned() else { continue };
            let sender = self.sender.clone();
            match capture::spawn(key.target.clone(), shared, crate::keys::level_of(key.source), move || {
                let _ = sender.send(Message::StreamEnded);
            }) {
                Ok(mut handle) => {
                    self.opened(key.source);
                    handle.serial = self.next_serial;
                    self.next_serial += 1;
                    self.captures.insert(key.clone(), handle);
                }
                Err(error) => self.record_failure(key.source, error),
            }
        }

        // ---- Feeds: one per (capture stream, cable). ----
        let mut wanted_feeds: HashMap<(CaptureKey, Id), Id> = HashMap::new();
        for key in self.captures.keys() {
            for (link, source, sink) in &links {
                if *source == key.source && self.sinks.contains_key(sink) {
                    wanted_feeds.insert((key.clone(), *link), *sink);
                }
            }
        }
        // A feed's cushion is fixed when it is built; a new latency setting
        // means rebuilding all of them.
        let rebuild_all = self.latency_ms != structure.latency_ms;
        self.latency_ms = structure.latency_ms;
        let stale: Vec<(CaptureKey, Id)> = self
            .feeds
            .iter()
            .filter(|(key, feed)| {
                rebuild_all
                    || wanted_feeds.get(*key) != Some(&feed.sink)
                    // A stream that died and came back is a new stream: what
                    // was plugged into the old one went with it.
                    || self.captures.get(&key.0).is_none_or(|capture| capture.serial != feed.capture_serial)
                    || self.sinks.get(&feed.sink).is_none_or(|sink| sink.serial != feed.sink_serial)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            if let Some(feed) = self.feeds.remove(&key) {
                if let Some(capture) = self.captures.get(&key.0) {
                    capture.send(CaptureCmd::RemoveFeed(feed.id));
                }
                if let Some(sink) = self.sinks.get(&feed.sink) {
                    sink.handle.send(RenderCmd::RemoveFeed(feed.id));
                }
            }
        }
        for (key, sink_id) in wanted_feeds {
            if self.feeds.contains_key(&key) {
                continue;
            }
            let (Some(capture), Some(sink)) = (self.captures.get(&key.0), self.sinks.get(&sink_id)) else {
                continue;
            };
            let (Some(source_shared), Some(link_shared)) =
                (self.plan.sources.get(&key.0.source), self.plan.links.get(&key.1))
            else {
                continue;
            };
            let id = self.next_feed;
            self.next_feed += 1;
            let latency_ms = match structure.prompt_sinks.contains(&sink_id) {
                true => structure.latency_ms.min(PROMPT_LATENCY_MS),
                false => structure.latency_ms,
            };
            let (tx, rx) = pipe::feed(
                id,
                capture.rate,
                sink.handle.rate,
                latency_ms,
                source_shared.clone(),
                link_shared.clone(),
            );
            let tx = match self.plan.structure.branch_of_link(key.1).and_then(|branch| self.plan.branches.get(&branch)) {
                Some(branch) => tx.on_branch(branch.clone()),
                None => tx,
            };
            let tx = match self.plan.sinks.get(&sink_id) {
                Some(shared) => tx.into_sink(shared.clone()),
                None => tx,
            };
            // Reader first, so the writer never sees an abandoned ring.
            sink.handle.send(RenderCmd::AddFeed(Box::new(rx)));
            capture.send(CaptureCmd::AddFeed(tx));
            self.feeds.insert(key, Feed { id, sink: sink_id, capture_serial: capture.serial, sink_serial: sink.serial });
        }

        // ---- Listening: connect it. ----
        if let Some(plan) = &listen_plan
            && !self.connect_listening(plan)
        {
            listen_status = ListenStatus::Waiting;
        }
        {
            let mut current = self.shared.listen_status.lock();
            if *current != listen_status {
                *current = listen_status;
                drop(current);
                (self.shared.notify)(EngineEvent::StatusChanged);
            }
        }

        // ---- Status. ----
        let mut status: HashMap<Id, NodeStatus> = HashMap::new();
        for (id, _) in &structure.sinks {
            let state = if self.sinks.contains_key(id) {
                NodeStatus::Active
            } else if !wanted_sinks.contains_key(id) {
                NodeStatus::Idle
            } else {
                self.failures.get(id).map(|(_, status)| status.clone()).unwrap_or(NodeStatus::Missing)
            };
            status.insert(*id, state);
        }
        for (id, _) in &structure.sources {
            let state = if self.captures.keys().any(|key| key.source == *id) {
                match self.plan.sources.get(id).is_some_and(|shared| shared.silent.load(std::sync::atomic::Ordering::Acquire)) {
                    true => NodeStatus::Silent,
                    false => NodeStatus::Active,
                }
            } else if absent_sources.contains(id) {
                NodeStatus::Missing
            } else if !links.iter().any(|(_, source, _)| source == id) && listen_source != Some(*id) {
                NodeStatus::Idle
            } else if let Some((_, status)) = self.failures.get(id) {
                status.clone()
            } else {
                // Connected only to sinks that are not available.
                NodeStatus::Idle
            };
            status.insert(*id, state);
        }
        self.failures.retain(|id, _| source_ids.contains(id) || sink_ids.contains(id) || *id == LISTEN_ID);
        self.failing_since.retain(|id, _| source_ids.contains(id) || sink_ids.contains(id) || *id == LISTEN_ID);

        let mut current = self.shared.status.lock();
        if *current != status {
            *current = status;
            drop(current);
            (self.shared.notify)(EngineEvent::StatusChanged);
        }
    }
}

impl Control {
    /// Close the listening output and everything that feeds it.
    fn stop_listening(&mut self) {
        let Some(listening) = self.listening.take() else { return };
        for (key, (feed, _)) in &listening.feeds {
            if let Some(capture) = self.captures.get(key) {
                capture.send(CaptureCmd::RemoveFeed(*feed));
            }
        }
        if let (Some(_), ListenTarget::Sink(sink)) = (listening.tap, listening.target)
            && let Some(sink) = self.sinks.get(&sink)
        {
            sink.handle.send(RenderCmd::SetTap(None));
        }
    }

    /// Work out whether listening is possible and make sure its output is
    /// open. Returns what it needs connected, and the status so far.
    fn plan_listening(
        &mut self,
        structure: &Structure,
        links: &[(Id, Id, Id)],
    ) -> (Option<ListenPlan>, ListenStatus) {
        let Some((target, endpoint)) = structure.listen.clone() else {
            self.stop_listening();
            self.opened(LISTEN_ID);
            return (None, ListenStatus::Off);
        };
        // An empty endpoint is none at all (see `ListenSpec::endpoint`).
        let Some(endpoint) = endpoint.or_else(devices::default_render_id).filter(|endpoint| !endpoint.is_empty()) else {
            self.stop_listening();
            return (None, ListenStatus::NoDevice);
        };

        // A source that records what the listening device plays would hear
        // the copy and send it round again.
        let records_output = |source: Id| {
            structure.sources.iter().any(|(id, kind)| {
                *id == source && matches!(kind, SourceKind::Loopback { endpoint: recorded } if *recorded == endpoint)
            })
        };
        let plan = match target {
            ListenTarget::Source(source) => structure
                .sources
                .iter()
                .any(|(id, _)| *id == source)
                .then_some(ListenPlan::Line { source, link: None, branch: None }),
            ListenTarget::Branch(branch) => structure
                .branches
                .iter()
                .find(|(id, _)| *id == branch)
                .map(|(_, source)| ListenPlan::Line { source: *source, link: None, branch: Some(branch) }),
            ListenTarget::Link(link) => links.iter().find(|(id, _, _)| *id == link).map(|(_, source, _)| {
                ListenPlan::Line { source: *source, link: Some(link), branch: structure.branch_of_link(link) }
            }),
            ListenTarget::Sink(sink) => {
                structure.sinks.iter().any(|(id, _)| *id == sink).then_some(ListenPlan::Mix { sink })
            }
        };
        let Some(plan) = plan else {
            self.stop_listening();
            return (None, ListenStatus::Waiting);
        };
        let feedback = match &plan {
            ListenPlan::Line { source, .. } => records_output(*source),
            ListenPlan::Mix { sink } => {
                structure
                    .sinks
                    .iter()
                    .any(|(id, SinkKind::Device { endpoint: played })| id == sink && *played == endpoint)
                    || links.iter().any(|(_, source, to)| to == sink && records_output(*source))
            }
        };
        if feedback {
            self.stop_listening();
            return (None, ListenStatus::Feedback);
        }

        let current = self.listening.as_ref().is_some_and(|listening| {
            listening.output.is_alive()
                && listening.target == target
                && listening.endpoint == endpoint
                && listening.latency_ms == structure.latency_ms
        });
        if !current {
            self.stop_listening();
            if !self.may_try(LISTEN_ID) {
                return (None, ListenStatus::NoDevice);
            }
            let sender = self.sender.clone();
            match render::spawn(endpoint.clone(), self.plan.listen.clone(), move || {
                let _ = sender.send(Message::StreamEnded);
            }) {
                Ok(output) => {
                    self.opened(LISTEN_ID);
                    self.listening = Some(Listening {
                        target,
                        endpoint,
                        latency_ms: structure.latency_ms,
                        output,
                        feeds: HashMap::new(),
                        tap: None,
                    });
                }
                Err(error) => {
                    self.record_failure(LISTEN_ID, error);
                    return (None, ListenStatus::NoDevice);
                }
            }
        }
        (Some(plan), ListenStatus::Active)
    }

    /// Feed the listening output from the line it is listening to. Returns
    /// false while that line is not running.
    fn connect_listening(&mut self, plan: &ListenPlan) -> bool {
        let Some(listening) = &mut self.listening else { return false };
        let latency_ms = listening.latency_ms;
        match plan {
            ListenPlan::Line { source, link, branch } => {
                listening.feeds.retain(|key, (_, serial)| self.captures.get(key).is_some_and(|capture| capture.serial == *serial));
                let Some(source_shared) = self.plan.sources.get(source).cloned() else { return false };
                let link_shared = match link {
                    Some(link) => match self.plan.links.get(link) {
                        Some(shared) => shared.clone(),
                        None => return false,
                    },
                    None => Arc::default(),
                };
                let branch_shared = branch.and_then(|branch| self.plan.branches.get(&branch).cloned());
                if branch.is_some() && branch_shared.is_none() {
                    return false;
                }
                for (key, capture) in &self.captures {
                    if key.source != *source || listening.feeds.contains_key(key) {
                        continue;
                    }
                    let id = self.next_feed;
                    self.next_feed += 1;
                    let (tx, rx) = pipe::listen_feed(
                        id,
                        capture.rate,
                        listening.output.rate,
                        latency_ms,
                        source_shared.clone(),
                        link_shared.clone(),
                        Listen::Line,
                    );
                    let tx = match &branch_shared {
                        Some(branch) => tx.on_branch(branch.clone()),
                        None => tx,
                    };
                    listening.output.send(RenderCmd::AddFeed(Box::new(rx)));
                    capture.send(CaptureCmd::AddFeed(tx));
                    listening.feeds.insert(key.clone(), (id, capture.serial));
                }
                !listening.feeds.is_empty()
            }
            ListenPlan::Mix { sink } => {
                let Some(running) = self.sinks.get(sink) else {
                    listening.tap = None;
                    return false;
                };
                let Some(sink_shared) = self.plan.sinks.get(sink).cloned() else { return false };
                if listening.tap.is_none_or(|(_, serial)| serial != running.serial) {
                    if let Some((feed, _)) = listening.tap {
                        listening.output.send(RenderCmd::RemoveFeed(feed));
                    }
                    let id = self.next_feed;
                    self.next_feed += 1;
                    let (tx, rx) = pipe::listen_feed(
                        id,
                        running.handle.rate,
                        listening.output.rate,
                        latency_ms,
                        Arc::default(),
                        Arc::default(),
                        Listen::Mix(sink_shared),
                    );
                    listening.output.send(RenderCmd::AddFeed(Box::new(rx)));
                    running.handle.send(RenderCmd::SetTap(Some(tx)));
                    listening.tap = Some((id, running.serial));
                }
                true
            }
        }
    }
}
