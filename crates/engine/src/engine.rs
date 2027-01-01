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

/// What a feed is made of. Its two halves keep these for as long as they
/// live, so a feed is only right while a new one would be made of the very
/// same: a cable whose beginning is moved to another block of the same
/// source keeps its id, its source and its sink, and carries another sound.
#[derive(Clone)]
struct Parts {
    source: Arc<SourceShared>,
    /// Not there when a source or a block is listened to by itself.
    link: Option<Arc<LinkShared>>,
    branch: Option<Arc<BranchShared>>,
    /// Not there in a feed for listening.
    sink: Option<Arc<SinkShared>>,
}

impl PartialEq for Parts {
    /// The same ones, not alike ones.
    fn eq(&self, other: &Self) -> bool {
        fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        Arc::ptr_eq(&self.source, &other.source)
            && same(&self.link, &other.link)
            && same(&self.branch, &other.branch)
            && same(&self.sink, &other.sink)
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

impl Plan {
    /// What a feed from `source` is to be made of now. `None` if any of it
    /// is missing: rather no sound than the sound without its effects.
    fn parts(&self, source: Id, link: Option<Id>, branch: Option<Id>, sink: Option<Id>) -> Option<Parts> {
        fn part<T>(all: &HashMap<Id, Arc<T>>, id: Option<Id>) -> Option<Option<Arc<T>>> {
            match id {
                Some(id) => all.get(&id).cloned().map(Some),
                None => Some(None),
            }
        }
        Some(Parts {
            source: self.sources.get(&source)?.clone(),
            link: part(&self.links, link)?,
            branch: part(&self.branches, branch)?,
            sink: part(&self.sinks, sink)?,
        })
    }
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
            shared.folded.store(sink.folded, std::sync::atomic::Ordering::Relaxed);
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
    /// Feeds from the capture streams of the source being listened to.
    feeds: HashMap<CaptureKey, ListenFeed>,
    /// Feed from the mix of the sink being listened to: `(feed, sink serial)`.
    tap: Option<(u64, u64)>,
}

struct ListenFeed {
    id: u64,
    /// The stream it was handed to.
    capture_serial: u64,
    parts: Parts,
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
    parts: Parts,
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
                    Message::Apply(plan) => self.take(*plan),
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

    fn take(&mut self, plan: Plan) {
        // Another device in the place of one that failed is tried at once,
        // and does not go by the name of the other's trouble.
        let (old, new) = (&self.plan.structure, &plan.structure);
        let mut other: Vec<Id> = Vec::new();
        other.extend(new.sources.iter().filter(|source| !old.sources.contains(source)).map(|(id, _)| *id));
        other.extend(new.sinks.iter().filter(|sink| !old.sinks.contains(sink)).map(|(id, _)| *id));
        if new.listen.as_ref().map(|(_, endpoint)| endpoint) != old.listen.as_ref().map(|(_, endpoint)| endpoint) {
            other.push(LISTEN_ID);
        }
        for id in other {
            self.opened(id);
        }
        self.plan = plan;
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
            running.handle.is_alive()
                && wanted_sinks.get(id).is_some_and(|kind| **kind == running.kind)
                && self.plan.sinks.get(id).is_some_and(|shared| Arc::ptr_eq(shared, &running.handle.shared))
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
        self.captures.retain(|key, handle| {
            handle.is_alive()
                && wanted_captures.contains(key)
                && self.plan.sources.get(&key.source).is_some_and(|shared| Arc::ptr_eq(shared, &handle.shared))
        });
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
        let mut wanted_feeds: HashMap<(CaptureKey, Id), (Id, Parts)> = HashMap::new();
        for key in self.captures.keys() {
            for (link, source, sink) in &links {
                if *source == key.source
                    && self.sinks.contains_key(sink)
                    && let Some(parts) = self.plan.parts(*source, Some(*link), structure.branch_of_link(*link), Some(*sink))
                {
                    wanted_feeds.insert((key.clone(), *link), (*sink, parts));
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
                    || wanted_feeds.get(*key).is_none_or(|(sink, parts)| *sink != feed.sink || *parts != feed.parts)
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
        for (key, (sink_id, parts)) in wanted_feeds {
            if self.feeds.contains_key(&key) {
                continue;
            }
            let (Some(capture), Some(sink)) = (self.captures.get(&key.0), self.sinks.get(&sink_id)) else {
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
                parts.source.clone(),
                parts.link.clone().unwrap_or_default(),
            );
            let tx = match &parts.branch {
                Some(branch) => tx.on_branch(branch.clone()),
                None => tx,
            };
            let tx = match &parts.sink {
                Some(shared) => tx.into_sink(shared.clone()),
                None => tx,
            };
            // Reader first, so the writer never sees an abandoned ring.
            sink.handle.send(RenderCmd::AddFeed(Box::new(rx)));
            capture.send(CaptureCmd::AddFeed(tx));
            self.feeds.insert(key, Feed { id, sink: sink_id, capture_serial: capture.serial, sink_serial: sink.serial, parts });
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
        for (key, feed) in &listening.feeds {
            if let Some(capture) = self.captures.get(key) {
                capture.send(CaptureCmd::RemoveFeed(feed.id));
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
                let parts = self.plan.parts(*source, *link, *branch, None);
                // The line listened to may have been moved to another
                // source or another block meanwhile.
                listening.feeds.retain(|key, feed| {
                    let capture = self.captures.get(key).filter(|capture| capture.serial == feed.capture_serial);
                    let stays = capture.is_some() && key.source == *source && parts.as_ref() == Some(&feed.parts);
                    if !stays {
                        if let Some(capture) = capture {
                            capture.send(CaptureCmd::RemoveFeed(feed.id));
                        }
                        listening.output.send(RenderCmd::RemoveFeed(feed.id));
                    }
                    stays
                });
                let Some(parts) = parts else { return false };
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
                        parts.source.clone(),
                        parts.link.clone().unwrap_or_default(),
                        Listen::Line,
                    );
                    let tx = match &parts.branch {
                        Some(branch) => tx.on_branch(branch.clone()),
                        None => tx,
                    };
                    listening.output.send(RenderCmd::AddFeed(Box::new(rx)));
                    capture.send(CaptureCmd::AddFeed(tx));
                    listening.feeds.insert(key.clone(), ListenFeed { id, capture_serial: capture.serial, parts: parts.clone() });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::{ChainSpec, Effect, EqSpec, Slot};
    use crate::inlet::{self, Inlet};
    use crate::model::{BranchSpec, LinkSpec, ListenSpec, SinkSpec, SourceSpec};
    use crate::pipe::FeedRx;

    const RATE: u32 = 48_000;
    const TICK_FRAMES: usize = RATE as usize / 100;
    const MIC: Id = 1;
    const OTHER_MIC: Id = 2;
    const OUT: Id = 20;
    const OTHER_OUT: Id = 21;
    const LINE: Id = 40;
    /// Blocks and how loud each leaves the sound.
    const QUIET: Id = 11;
    const QUIETER: Id = 12;

    /// An output that plays nowhere: what its thread would do, by hand.
    struct Speakers {
        taken: Receiver<RenderCmd>,
        feeds: Vec<FeedRx>,
    }

    impl Speakers {
        fn play(&mut self) -> f32 {
            for command in self.taken.try_iter() {
                match command {
                    RenderCmd::AddFeed(feed) => self.feeds.push(*feed),
                    RenderCmd::RemoveFeed(id) => self.feeds.retain(|feed| feed.id != id),
                    RenderCmd::SetTap(_) => {}
                }
            }
            self.feeds.retain(|feed| !feed.is_finished());
            let (mut mix, mut scratch) = (vec![0.0; TICK_FRAMES * 2], vec![0.0; TICK_FRAMES * 2]);
            for feed in &mut self.feeds {
                feed.mix_into(&mut mix, &mut scratch);
            }
            mix[mix.len() - 1]
        }
    }

    /// The engine with its control thread done by hand, two microphones that
    /// are inlets, and outputs without devices. Everything else is the real
    /// thing, the capture threads too.
    struct Bench {
        engine: Engine,
        control: Control,
        inbox: Receiver<Message>,
        mics: [Arc<Inlet>; 2],
        graph: GraphSpec,
        outs: HashMap<Id, Speakers>,
        ear: Option<Speakers>,
    }

    fn block(id: Id, db: f32) -> BranchSpec {
        let effect = Effect::Eq(EqSpec { enabled: true, preamp_db: db, ..EqSpec::default() });
        BranchSpec { id, fx: ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() }]) }
    }

    fn sink(id: Id) -> SinkSpec {
        let kind = SinkKind::Device { endpoint: format!("no device {id}") };
        SinkSpec { id, kind, gain: 1.0, muted: false, fx: ChainSpec::default(), sleeps_with: None, prompt: false, folded: false }
    }

    impl Bench {
        /// `name` is the test's own: inlets are known by their names.
        fn new(name: &str) -> Self {
            let shared = Arc::new(Shared {
                registry: Mutex::new(Registry::default()),
                status: Mutex::new(HashMap::new()),
                listen_status: Mutex::new(ListenStatus::Off),
                notify: Box::new(|_| {}),
            });
            let (sender, inbox) = unbounded();
            let names = [format!("test: {name} 1"), format!("test: {name} 2")];
            let mics = [0, 1].map(|n| inlet::open(&names[n], RATE).unwrap());
            let mic = |id: Id, name: &String, branches| SourceSpec {
                id,
                kind: SourceKind::Inlet { name: name.clone() },
                gain: 1.0,
                muted: false,
                channels: Default::default(),
                pair: 0,
                fx: ChainSpec::default(),
                branches,
            };
            let graph = GraphSpec {
                sources: vec![mic(MIC, &names[0], vec![block(QUIET, -6.0), block(QUIETER, -20.0)]), mic(OTHER_MIC, &names[1], Vec::new())],
                sinks: vec![sink(OUT), sink(OTHER_OUT)],
                links: vec![LinkSpec { id: LINE, source: MIC, sink: OUT, gain: 1.0, muted: false, fx: ChainSpec::default(), branch: Some(QUIETER) }],
                ..GraphSpec::default()
            };
            Self {
                engine: Engine { shared: shared.clone(), control: sender.clone(), thread: None },
                control: Control::new(shared, sender),
                inbox,
                mics,
                graph,
                outs: HashMap::new(),
                ear: None,
            }
        }

        /// What the control thread does with everything asked so far.
        fn settle(&mut self) {
            for message in self.inbox.try_iter() {
                if let Message::Apply(plan) = message {
                    self.control.take(*plan);
                }
            }
            // An output is only opened anew if it does not stand already.
            for sink in &self.graph.sinks {
                let shared = self.control.plan.sinks[&sink.id].clone();
                if self.control.sinks.get(&sink.id).is_none_or(|running| !Arc::ptr_eq(&running.handle.shared, &shared)) {
                    let (handle, taken) = RenderHandle::without_device(RATE, shared);
                    self.control.next_serial += 1;
                    self.control.sinks.insert(sink.id, RunningSink { kind: sink.kind.clone(), handle, serial: self.control.next_serial });
                    self.outs.insert(sink.id, Speakers { taken, feeds: Vec::new() });
                }
            }
            if let Some(listen) = &self.graph.listen
                && self.control.listening.is_none()
            {
                let (output, taken) = RenderHandle::without_device(RATE, self.control.plan.listen.clone());
                let (target, endpoint) = (listen.target, listen.endpoint.clone().unwrap());
                let latency_ms = self.graph.latency_ms;
                self.control.listening = Some(Listening { target, endpoint, latency_ms, output, feeds: HashMap::new(), tap: None });
                self.ear = Some(Speakers { taken, feeds: Vec::new() });
            }
            self.control.reconcile();
        }

        fn apply(&mut self) {
            self.engine.apply(&self.graph);
            self.settle();
        }

        /// A third of a second of sound, the microphones at 0.8 and 0.4: how
        /// loud each output and the ear are at the end of it.
        fn heard(&mut self) -> (f32, f32, f32) {
            let mut levels = (0.0, 0.0, 0.0);
            for _ in 0..34 {
                for (mic, level) in self.mics.iter().zip([0.8, 0.4]) {
                    mic.push(&[level; TICK_FRAMES * 2]);
                }
                std::thread::sleep(Duration::from_millis(10));
                let [first, second] = [OUT, OTHER_OUT].map(|id| self.outs.get_mut(&id).map_or(0.0, Speakers::play));
                levels = (first, second, self.ear.as_mut().map_or(0.0, Speakers::play));
            }
            levels
        }

        fn listen(&mut self, target: ListenTarget) {
            self.graph.listen = Some(ListenSpec { target, endpoint: Some("no ear".into()), gain: 1.0 });
        }
    }

    fn close(heard: f32, wanted: f32) -> bool {
        (heard - wanted).abs() < 0.02
    }
    const THROUGH_QUIET: f32 = 0.8 * 0.501;
    const THROUGH_QUIETER: f32 = 0.8 * 0.1;

    /// Found by the owner on 27 Dec 2026: the picture showed the cable at
    /// the other block, and the sound went on through the first.
    #[test]
    fn a_cable_moved_to_another_block_of_the_same_source_carries_that_block() {
        let mut bench = Bench::new("moved between blocks");
        bench.listen(ListenTarget::Link(LINE));
        bench.apply();
        let (out, _, ear) = bench.heard();
        assert!(close(out, THROUGH_QUIETER) && close(ear, THROUGH_QUIETER), "at first {out}, by ear {ear}");

        for (branch, wanted) in [(Some(QUIET), THROUGH_QUIET), (None, 0.8), (Some(QUIETER), THROUGH_QUIETER)] {
            bench.graph.links[0].branch = branch;
            bench.apply();
            let (out, _, ear) = bench.heard();
            assert!(close(out, wanted), "moved to {branch:?}, the output has {out}, not {wanted}");
            assert!(close(ear, wanted), "moved to {branch:?}, the ear has {ear}, not {wanted}");
        }
    }

    #[test]
    fn a_cable_moved_to_another_source_or_output_is_heard_there_only() {
        let mut bench = Bench::new("moved elsewhere");
        // The first microphone goes on being used by a line of its own.
        let own = LinkSpec { id: LINE + 1, sink: OTHER_OUT, branch: None, ..bench.graph.links[0].clone() };
        bench.graph.links.push(own);
        bench.listen(ListenTarget::Link(LINE));
        bench.apply();
        bench.heard();

        (bench.graph.links[0].source, bench.graph.links[0].branch) = (OTHER_MIC, None);
        bench.apply();
        let (out, other, ear) = bench.heard();
        assert!(close(out, 0.4) && close(other, 0.8), "the outputs have {out} and {other}");
        assert!(close(ear, 0.4), "the ear has {ear}: the source the line was moved from is still in it");

        bench.graph.links[0].sink = OTHER_OUT;
        bench.apply();
        let (out, other, ear) = bench.heard();
        assert!(close(out, 0.0) && close(other, 1.2) && close(ear, 0.4), "{out}, {other}, by ear {ear}");
    }

    #[test]
    fn a_block_listened_to_is_heard_from_the_source_it_is_moved_to() {
        let mut bench = Bench::new("a block moved");
        bench.listen(ListenTarget::Branch(QUIET));
        bench.apply();
        assert!(close(bench.heard().2, THROUGH_QUIET));
        let moved = bench.graph.sources[0].branches.remove(0);
        bench.graph.sources[1].branches.push(moved);
        bench.apply();
        let (out, _, ear) = bench.heard();
        assert!(close(ear, THROUGH_QUIET / 2.0), "the ear has {ear}");
        assert!(close(out, THROUGH_QUIETER), "the line of the other block has {out}");
    }

    /// Taken away and brought back (undo, a profile and back) while the
    /// control thread was busy opening a device: it sees only the last
    /// state, which looks the same and is made of new parts.
    #[test]
    fn what_was_taken_away_and_brought_back_at_once_still_obeys() {
        let mut bench = Bench::new("away and back");
        bench.apply();
        bench.heard();
        let whole = bench.graph.clone();
        bench.engine.apply(&GraphSpec::default());
        bench.engine.apply(&whole);
        bench.settle();
        assert!(close(bench.heard().0, THROUGH_QUIETER));

        // Each knob on the way still turns.
        bench.graph.sources[0].branches[1] = block(QUIETER, -6.0);
        bench.apply();
        let block_turned = bench.heard().0;
        assert!(close(block_turned, THROUGH_QUIET), "the block's effects are not taken up: {block_turned}");
        bench.graph.sources[0].gain = 0.5;
        bench.apply();
        let source_turned = bench.heard().0;
        assert!(close(source_turned, THROUGH_QUIET / 2.0), "the source's volume is not taken up: {source_turned}");
        bench.graph.sources[0].fx = block(0, -6.0).fx;
        bench.apply();
        let source_changed = bench.heard().0;
        assert!(close(source_changed, THROUGH_QUIET / 4.0), "the source's effects are not taken up: {source_changed}");
        bench.graph.links[0].muted = true;
        bench.apply();
        let line_muted = bench.heard().0;
        assert!(close(line_muted, 0.0), "the line does not obey its mute: {line_muted}");
    }

    #[test]
    fn another_device_does_not_wait_for_the_one_that_failed() {
        let mut bench = Bench::new("another device");
        bench.apply();
        bench.control.record_failure(OUT, OpenError::Missing);
        bench.control.record_failure(OTHER_OUT, OpenError::Missing);
        bench.graph.sinks[0].kind = SinkKind::Device { endpoint: "another".into() };
        bench.engine.apply(&bench.graph);
        for message in bench.inbox.try_iter() {
            if let Message::Apply(plan) = message {
                bench.control.take(*plan);
            }
        }
        assert!(bench.control.may_try(OUT), "the new device waits out the old one's failure");
        assert!(!bench.control.may_try(OTHER_OUT), "a device nobody changed is tried without a pause");
    }

    /// A change that is none of a line's business does not break it off.
    #[test]
    fn a_line_nobody_touched_keeps_its_feed() {
        let mut bench = Bench::new("untouched");
        bench.listen(ListenTarget::Link(LINE));
        bench.apply();
        let feed = |bench: &Bench| {
            let ear: Vec<u64> = bench.control.listening.iter().flat_map(|listening| listening.feeds.values().map(|feed| feed.id)).collect();
            let line = bench.control.feeds.iter().find(|((_, link), _)| *link == LINE).map(|(_, feed)| feed.id);
            (line, ear)
        };
        let before = feed(&bench);
        assert!(before.0.is_some() && before.1.len() == 1);
        let other = LinkSpec { id: LINE + 1, sink: OTHER_OUT, branch: Some(QUIET), ..bench.graph.links[0].clone() };
        bench.graph.links.push(other);
        bench.graph.sources[0].branches.push(block(13, 0.0));
        bench.apply();
        bench.graph.links[1].branch = Some(QUIETER);
        bench.apply();
        assert_eq!(feed(&bench), before);
    }
}
