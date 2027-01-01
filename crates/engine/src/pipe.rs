//! The lock-free plumbing between a capture thread and a render thread.
//!
//! A *feed* is one direction of audio for one cable: the capture thread owns
//! the [`FeedTx`] half and pushes stereo frames at the source's sample rate,
//! the render thread owns the [`FeedRx`] half and pulls frames at its own
//! rate. In between sits a ring buffer; the receiving half resamples so that
//! the ring stays at its target fill level no matter how the two device
//! clocks drift.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;

use rtrb::{Consumer, Producer, RingBuffer};

use crate::conceal::Conceal;
use crate::dsp::{CHANNELS, Ramp, Resampler, peak};
use crate::fx::{ChainShared, ChainState};
use crate::model::ChannelMode;

/// An `f32` that can be shared with a realtime thread.
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(value: f32) -> Self {
        Self(AtomicU32::new(value.to_bits()))
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

/// How well sound is getting through one part of the graph: the glitches
/// counted since it started (a stretch of silence played for want of sound,
/// sound thrown away for want of room, a gap Windows reported), and the
/// delay it adds right now. Realtime threads write, the UI reads.
#[derive(Default)]
pub struct Health {
    glitches: AtomicU32,
    latency_ms: AtomicF32,
    started: std::sync::atomic::AtomicBool,
    /// When a glitch here was last written to the log, ms on the log clock.
    logged_at: std::sync::atomic::AtomicU64,
}

/// Milliseconds since the program started, for spacing out log lines.
fn log_clock_ms() -> u64 {
    static START: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

impl Default for AtomicF32 {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl Health {
    /// One more glitch, unless sound has not flowed yet: a start is no glitch.
    /// What happened (`why`) goes to the log, at most once a second from
    /// one place, so that a crackle heard can be matched to its cause.
    pub fn glitch(&self, why: &str) {
        self.glitch_told(|| why);
    }

    /// The same with the words put together only if they are written.
    pub fn glitch_told<W: std::fmt::Display>(&self, why: impl FnOnce() -> W) {
        if self.started.load(Ordering::Relaxed) {
            let count = self.glitches.fetch_add(1, Ordering::Relaxed) + 1;
            let now = log_clock_ms();
            let last = self.logged_at.load(Ordering::Relaxed);
            if now >= last + 1000 && self.logged_at.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                log::warn!("glitch ({count} here so far): {}", why());
            }
        }
    }

    /// Sound has flowed: from now on a gap counts.
    pub fn flowing(&self) {
        self.started.store(true, Ordering::Relaxed);
    }

    pub fn set_latency(&self, ms: f32) {
        self.latency_ms.set(ms);
    }

    /// Glitches so far, and the delay now in milliseconds.
    pub fn read(&self) -> (u32, f32) {
        (self.glitches.load(Ordering::Relaxed), self.latency_ms.get())
    }
}

/// Peak level since the meter was last read.
///
/// Realtime threads [`report`](Meter::report), the UI [`take`](Meter::take)s.
#[derive(Default)]
pub struct Meter(AtomicU32);

impl Meter {
    pub fn report(&self, level: f32) {
        // For non-negative floats the IEEE bit pattern is ordered like the
        // value, so an integer max is a float max.
        if level.is_finite() && level > 0.0 {
            self.0.fetch_max(level.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

/// Live parameters of a source, shared with its capture threads.
pub struct SourceShared {
    /// Effective gain (0 when muted).
    pub gain: AtomicF32,
    /// The gain setting on its own, whether muted or not. This is what a
    /// listener hears: listening in works on a muted line too.
    pub volume: AtomicF32,
    /// Level of the captured signal before gain.
    pub meter: Meter,
    pub chain: ChainShared,
    channels: AtomicU8,
    /// The pair of inputs taken (see `SourceSpec::pair`).
    pair: AtomicU8,
    /// How many channels the open device gives; 0 while none is open.
    pub device_channels: AtomicU8,
    /// Gaps Windows reported in what was recorded.
    pub health: Health,
    /// Never closed while what it feeds sleeps (see [`Demand`]): its first
    /// sound is there the moment a cable wakes, at the price of the device
    /// running all the time.
    pub stay_awake: AtomicBool,
    /// When its sound stops on purpose, where the source can tell.
    pub pauses: Pauses,
    /// The device is open and there, but gives nothing, not even silence,
    /// and opening it again did not help: it hangs.
    pub silent: AtomicBool,
}

/// A source that says when its sound stops on purpose (a program stopped
/// playing into its own output), so that a line running dry then is taken
/// for the pause it is, and not for sound that came late.
#[derive(Default)]
pub struct Pauses {
    told: AtomicBool,
    stopped: AtomicBool,
    count: AtomicU32,
}

impl Pauses {
    /// This source says when it stops; until it does, nothing is assumed.
    pub fn told(&self) -> bool {
        self.told.load(Ordering::Relaxed)
    }

    /// How things stand now: stopped, or sounding.
    pub fn set(&self, stopped: bool) {
        self.told.store(true, Ordering::Relaxed);
        if self.stopped.swap(stopped, Ordering::AcqRel) != stopped && stopped {
            self.count.fetch_add(1, Ordering::Release);
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// The source is taken another way now, one that tells nothing.
    pub fn forget(&self) {
        self.told.store(false, Ordering::Relaxed);
        self.stopped.store(false, Ordering::Release);
    }

    /// How many times it has stopped so far.
    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Acquire)
    }
}

impl SourceShared {
    pub fn new() -> Self {
        Self {
            gain: AtomicF32::new(1.0),
            volume: AtomicF32::new(1.0),
            meter: Meter::default(),
            chain: ChainShared::new(),
            channels: AtomicU8::new(0),
            pair: AtomicU8::new(0),
            device_channels: AtomicU8::new(0),
            health: Health::default(),
            stay_awake: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            pauses: Pauses::default(),
        }
    }

    pub fn channel_mode(&self) -> ChannelMode {
        ChannelMode::from_u8(self.channels.load(Ordering::Relaxed))
    }

    pub fn set_channel_mode(&self, mode: ChannelMode) {
        self.channels.store(mode.to_u8(), Ordering::Relaxed);
    }

    pub fn pair(&self) -> u8 {
        self.pair.load(Ordering::Relaxed)
    }

    pub fn set_pair(&self, pair: u8) {
        self.pair.store(pair, Ordering::Relaxed);
    }
}

impl Default for SourceShared {
    fn default() -> Self {
        Self::new()
    }
}

/// Live parameters of a link, shared with the render thread of its sink.
pub struct LinkShared {
    /// Effective gain (0 when muted).
    pub gain: AtomicF32,
    /// Level of what this link contributes to the sink, after all gains
    /// except the sink's own.
    pub meter: Meter,
    pub chain: ChainShared,
    /// The gain setting on its own, whether muted or not.
    pub volume: AtomicF32,
    /// Silence played for want of sound, sound dropped for want of room,
    /// and the cushion between source and output.
    pub health: Health,
}

impl LinkShared {
    pub fn new() -> Self {
        Self {
            gain: AtomicF32::new(1.0),
            meter: Meter::default(),
            chain: ChainShared::new(),
            volume: AtomicF32::new(1.0),
            health: Health::default(),
        }
    }
}

impl Default for LinkShared {
    fn default() -> Self {
        Self::new()
    }
}

/// Live parameters of a sink, shared with its render thread.
pub struct SinkShared {
    /// Effective gain (0 when muted).
    pub gain: AtomicF32,
    /// Level of what is sent to the device.
    pub meter: Meter,
    pub chain: ChainShared,
    /// The gain setting on its own, whether muted or not.
    pub volume: AtomicF32,
    /// Times the device's buffer ran dry, and how much it holds.
    pub health: Health,
    /// Whether anybody takes what it plays (see [`Demand`]).
    pub demand: Demand,
    /// Where its last minutes are kept, when they are (see
    /// [`crate::Engine::set_rewind`]). Its thread only tries the lock: a
    /// block missed while the ring is being changed is no harm.
    pub rewind: Mutex<Option<Arc<crate::rewind::Rewind>>>,
    /// Played as soon as it can be (see `SinkSpec::prompt`).
    pub prompt: AtomicBool,
    /// Recorded into one channel by programs (see `SinkSpec::folded`).
    pub folded: AtomicBool,
}

impl SinkShared {
    pub fn new() -> Self {
        Self {
            gain: AtomicF32::new(1.0),
            meter: Meter::default(),
            chain: ChainShared::new(),
            volume: AtomicF32::new(1.0),
            health: Health::default(),
            demand: Demand::default(),
            rewind: Mutex::new(None),
            prompt: AtomicBool::new(false),
            folded: AtomicBool::new(false),
        }
    }
}

/// Something to call to wake a waiting audio thread.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Whether what a sink plays is wanted. An output into one of LineMix's
/// own cables may sleep while no program records from the cable: its
/// stream stops, and so do the lines into it, their effects, and the
/// sources that have nothing else to feed. A program that starts recording
/// wakes it at once.
#[derive(Default)]
pub struct Demand {
    /// The sink is allowed to sleep.
    may_sleep: AtomicBool,
    /// A program records what it plays.
    recorded: AtomicBool,
    /// Its stream is stopped: nothing need be sent to it.
    asleep: AtomicBool,
    /// The threads waiting for a change here.
    wakers: Mutex<Vec<Weak<dyn Fn() + Send + Sync>>>,
}

impl Demand {
    /// Whether the sink may sleep, and whether a program records from it.
    pub fn set(&self, may_sleep: bool, recorded: bool) {
        let before = self.may_sleep.swap(may_sleep, Ordering::AcqRel);
        let was = self.recorded.swap(recorded, Ordering::AcqRel);
        if before != may_sleep || was != recorded {
            self.wake();
        }
    }

    /// Nobody wants the sound: the sink should sleep.
    pub fn unwanted(&self) -> bool {
        self.may_sleep.load(Ordering::Acquire) && !self.recorded.load(Ordering::Acquire)
    }

    /// The sink's stream is stopped.
    pub fn is_asleep(&self) -> bool {
        self.asleep.load(Ordering::Acquire)
    }

    /// Said by the sink's own thread when its stream stops or starts.
    pub fn set_asleep(&self, asleep: bool) {
        if self.asleep.swap(asleep, Ordering::AcqRel) != asleep {
            self.wake();
        }
    }

    /// Have `waker` called on every change.
    pub fn subscribe(&self, waker: &Waker) {
        let mut wakers = self.wakers.lock();
        wakers.retain(|known| known.strong_count() > 0);
        if !wakers.iter().any(|known| known.upgrade().is_some_and(|known| Arc::ptr_eq(&known, waker))) {
            wakers.push(Arc::downgrade(waker));
        }
    }

    fn wake(&self) {
        // Called outside the lock: a waker may take locks of its own.
        let wakers: Vec<Waker> = self.wakers.lock().iter().filter_map(Weak::upgrade).collect();
        for waker in wakers {
            waker();
        }
    }
}

impl Default for SinkShared {
    fn default() -> Self {
        Self::new()
    }
}

/// Live parameters of a branch: a second effect chain run on a copy of a
/// source, so that some of its cables carry the processed sound while the
/// source itself, and its other cables, stay as they are.
pub struct BranchShared {
    pub chain: ChainShared,
    /// Level of the branch after its effects.
    pub meter: Meter,
}

impl BranchShared {
    pub fn new() -> Self {
        Self { chain: ChainShared::new(), meter: Meter::default() }
    }
}

impl Default for BranchShared {
    fn default() -> Self {
        Self::new()
    }
}

/// Create the two halves of a feed.
///
/// `latency_ms` is the cushion kept in the ring. It has to cover the size of
/// one capture packet plus scheduling jitter of both threads.
pub fn feed(
    id: u64,
    src_rate: u32,
    dst_rate: u32,
    latency_ms: u32,
    source: Arc<SourceShared>,
    link: Arc<LinkShared>,
) -> (FeedTx, FeedRx) {
    build(id, src_rate, dst_rate, latency_ms, source, link, None)
}

/// What a listening feed carries besides the audio itself.
pub enum Listen {
    /// A source or a cable: the source's and the cable's own volume apply,
    /// their mute switches do not.
    Line,
    /// The finished mix of a sink, with that sink's volume.
    Mix(Arc<SinkShared>),
}

/// Create a feed for listening in on a line. It behaves like [`feed`] but
/// ignores mute switches and does not drive the line's level meter.
pub fn listen_feed(
    id: u64,
    src_rate: u32,
    dst_rate: u32,
    latency_ms: u32,
    source: Arc<SourceShared>,
    link: Arc<LinkShared>,
    listen: Listen,
) -> (FeedTx, FeedRx) {
    build(id, src_rate, dst_rate, latency_ms, source, link, Some(listen))
}

fn build(
    id: u64,
    src_rate: u32,
    dst_rate: u32,
    latency_ms: u32,
    source: Arc<SourceShared>,
    link: Arc<LinkShared>,
    listen: Option<Listen>,
) -> (FeedTx, FeedRx) {
    let target = (src_rate as usize * latency_ms as usize / 1000).max(64);
    // Room for the cushion plus generous headroom before the writer has to drop.
    let capacity_frames = target * 4 + src_rate as usize / 2;
    let (producer, consumer) = RingBuffer::<f32>::new(capacity_frames * CHANNELS);
    let nominal = src_rate as f64 / dst_rate as f64;
    // A listening feed is wanted whatever the mute switches say.
    let switches = listen.is_none().then(|| (source.clone(), link.clone()));
    let tx = FeedTx { id, producer, branch: None, switches, sink: None };
    let mut chain = ChainState::new(dst_rate);
    chain.prepare(&link.chain);
    let rx = FeedRx {
        id,
        consumer,
        resampler: Resampler::new(nominal),
        chain,
        listen,
        nominal,
        src_rate: src_rate as f64,
        target: target as f64,
        base_target: target as f64,
        calm: 0.0,
        needed: [0.0; 2],
        looked: 0.0,
        near: None,
        conceal: Conceal::new(dst_rate),
        fill: target as f64,
        running: false,
        parked: false,
        dry: None,
        // A new cable fades in rather than starting with a click.
        gain: Ramp::new(dst_rate, 0.0),
        source,
        link,
    };
    (tx, rx)
}

/// Writing half of a feed, owned by a capture thread.
pub struct FeedTx {
    pub id: u64,
    producer: Producer<f32>,
    /// The branch of its source this feed carries, if not the source itself.
    branch: Option<Arc<BranchShared>>,
    /// The gains that silence this feed when either is zero.
    switches: Option<(Arc<SourceShared>, Arc<LinkShared>)>,
    /// The sink it ends in, which may be asleep.
    sink: Option<Arc<SinkShared>>,
}

impl FeedTx {
    /// Make this feed carry a branch of its source.
    pub fn on_branch(mut self, branch: Arc<BranchShared>) -> Self {
        self.branch = Some(branch);
        self
    }

    /// Say which sink this feed ends in: while it sleeps, nothing is sent.
    pub fn into_sink(mut self, sink: Arc<SinkShared>) -> Self {
        self.sink = Some(sink);
        self
    }

    /// Its sink sleeps: nothing need be sent.
    fn is_asleep(&self) -> bool {
        self.sink.as_ref().is_some_and(|sink| sink.demand.is_asleep())
    }

    /// Nothing sent here is heard: muted, or its sink asleep.
    fn is_idle(&self) -> bool {
        self.is_silenced() || self.is_asleep()
    }

    /// Nobody can hear this feed right now: its source or its cable is muted.
    fn is_silenced(&self) -> bool {
        self.switches.as_ref().is_some_and(|(source, link)| source.gain.get() == 0.0 || link.gain.get() == 0.0)
    }

    fn is_on(&self, branch: &Arc<BranchShared>) -> bool {
        self.branch.as_ref().is_some_and(|own| Arc::ptr_eq(own, branch))
    }

    /// Queue interleaved stereo frames. If the reader has fallen behind and
    /// the ring is full, the excess is dropped.
    pub fn push(&mut self, stereo: &[f32]) {
        let count = stereo.len().min(self.producer.slots()) & !(CHANNELS - 1);
        if count < stereo.len()
            && let Some((_, link)) = &self.switches
        {
            link.health.glitch("a cable was full: its output did not take the sound in time");
        }
        if count == 0 {
            return;
        }
        if let Ok(mut chunk) = self.producer.write_chunk(count) {
            let (first, second) = chunk.as_mut_slices();
            first.copy_from_slice(&stereo[..first.len()]);
            second.copy_from_slice(&stereo[first.len()..count]);
            chunk.commit_all();
        }
    }

    /// The reading half is gone; this feed can be dropped.
    pub fn is_abandoned(&self) -> bool {
        self.producer.is_abandoned()
    }
}

struct BranchRun {
    shared: Arc<BranchShared>,
    chain: ChainState,
    buffer: Vec<f32>,
    /// Fades the branch in when somebody starts hearing it and out when
    /// the last one stops, so that its sound neither starts nor stops in
    /// the middle of a wave. The feeds' own gain ramps cannot do this: they
    /// glide over what is already queued, which is silence while the
    /// branch was idle.
    fade: Ramp,
    /// Its effects were not run on the last block (nobody heard it): when
    /// they run again they start from nothing, so that a delay or an echo
    /// does not bring back what was said before the mute.
    resting: bool,
}

/// Everything one capture stream feeds: its cables directly, and its
/// branches, each processed once however many cables hang off it.
pub struct FanOut {
    sample_rate: u32,
    /// Samples a block can hold without allocating.
    capacity: usize,
    feeds: Vec<FeedTx>,
    branches: Vec<BranchRun>,
    /// Wakes the stream's thread when a sink it feeds falls asleep or wakes.
    waker: Option<Waker>,
    /// New effects of running branches are built on another thread.
    aside: bool,
}

impl FanOut {
    pub fn new(sample_rate: u32, capacity: usize) -> Self {
        Self { sample_rate, capacity, feeds: Vec::with_capacity(16), branches: Vec::with_capacity(4), waker: None, aside: false }
    }

    /// Have new effects of its branches built away from the thread that
    /// runs them (see [`ChainState::build_aside`]).
    pub fn build_aside(&mut self) {
        self.aside = true;
    }

    /// Have `waker` called whenever a sink fed from here sleeps or wakes.
    pub fn wake_with(&mut self, waker: Waker) {
        for sink in self.feeds.iter().filter_map(|feed| feed.sink.as_ref()) {
            sink.demand.subscribe(&waker);
        }
        self.waker = Some(waker);
    }

    /// Every sink fed from here sleeps: the stream itself can stop until
    /// one wakes.
    pub fn is_asleep(&self) -> bool {
        !self.feeds.is_empty() && self.feeds.iter().all(FeedTx::is_asleep)
    }

    /// Every sink fed from here sleeps and is to go on sleeping. The stream
    /// wakes the moment one of them is wanted again, together with it rather
    /// than after it: a device takes far longer to start than an output.
    pub fn may_rest(&self) -> bool {
        self.is_asleep() && self.feeds.iter().all(|feed| feed.sink.as_ref().is_some_and(|sink| sink.demand.unwanted()))
    }

    pub fn add(&mut self, feed: FeedTx) {
        if let (Some(sink), Some(waker)) = (&feed.sink, &self.waker) {
            sink.demand.subscribe(waker);
        }
        if let Some(branch) = &feed.branch
            && !self.branches.iter().any(|run| Arc::ptr_eq(&run.shared, branch))
        {
            let mut chain = ChainState::new(self.sample_rate);
            chain.prepare(&branch.chain);
            if self.aside {
                chain.build_aside();
            }
            if crate::tap::on() {
                chain.tap_as(format!("block{}", self.branches.len() + 1));
            }
            self.branches.push(BranchRun {
                shared: branch.clone(),
                chain,
                buffer: Vec::with_capacity(self.capacity),
                fade: Ramp::new(self.sample_rate, 0.0),
                resting: false,
            });
        }
        self.feeds.push(feed);
    }

    pub fn remove(&mut self, id: u64) {
        self.feeds.retain(|feed| feed.id != id);
        self.forget_unused_branches();
    }

    /// Drop feeds whose reading half is gone.
    pub fn drop_abandoned(&mut self) {
        let before = self.feeds.len();
        self.feeds.retain(|feed| !feed.is_abandoned());
        if self.feeds.len() != before {
            self.forget_unused_branches();
        }
    }

    fn forget_unused_branches(&mut self) {
        let feeds = &self.feeds;
        self.branches.retain(|run| feeds.iter().any(|feed| feed.is_on(&run.shared)));
    }

    /// Take up the settings of every branch, new effects and all, before
    /// the stream sounds again after a sleep.
    pub fn prepare(&mut self) {
        for run in &mut self.branches {
            run.chain.prepare(&run.shared.chain);
        }
    }

    /// Whether a branch has an effect that makes sound of its own (a sound
    /// pad): the stream has to keep moving even when nothing comes in.
    pub fn has_generator(&mut self) -> bool {
        self.branches.iter_mut().any(|run| {
            run.chain.update(&run.shared.chain);
            run.chain.has_generator()
        })
    }

    /// Whether anything this stream feeds can be heard right now. While
    /// nothing can, the source's effects need not run.
    pub fn is_heard(&self) -> bool {
        self.feeds.iter().any(|feed| !feed.is_idle())
    }

    /// Send a block of the source (after its own effects) on its way.
    ///
    /// A branch whose cables are all muted is not processed: its effects
    /// cost nothing until one of them is switched back on (after a fade-out
    /// of a few milliseconds). Its feeds are kept moving with silence, so
    /// that they start cleanly, with a fade-in, when it is.
    pub fn push(&mut self, block: &[f32]) {
        for feed in self.feeds.iter_mut().filter(|feed| feed.branch.is_none() && !feed.is_asleep()) {
            feed.push(block);
        }
        for run in &mut self.branches {
            let heard = self.feeds.iter().any(|feed| feed.is_on(&run.shared) && !feed.is_idle());
            // At rest, it takes up its settings all the same, and is not
            // heard again before the effects added meanwhile are there.
            let heard = (!run.resting || run.chain.update(&run.shared.chain)) && heard;
            run.fade.set(if heard { 1.0 } else { 0.0 });
            run.buffer.clear();
            if heard || !run.fade.is_settled() {
                if run.resting {
                    run.resting = false;
                    run.chain.clear();
                }
                run.buffer.extend_from_slice(block);
                run.chain.process(&run.shared.chain, &mut run.buffer);
                run.fade.apply(&mut run.buffer);
                run.shared.meter.report(peak(&run.buffer));
            } else {
                run.resting = true;
                run.buffer.resize(block.len(), 0.0);
            }
            for feed in self.feeds.iter_mut().filter(|feed| feed.is_on(&run.shared) && !feed.is_asleep()) {
                feed.push(&run.buffer);
            }
        }
    }
}

/// A call that found little in the ring.
#[derive(Clone, Copy)]
struct Near {
    /// The cushion that would have been needed.
    needed: f64,
    /// How many times the source had stopped by then (see [`Pauses`]).
    stops: u32,
    /// What was left in the ring after it.
    left: f64,
}

/// Reading half of a feed, owned by a render thread.
pub struct FeedRx {
    pub id: u64,
    consumer: Consumer<f32>,
    resampler: Resampler,
    /// This cable's effects, running at the sink's rate.
    chain: ChainState,
    /// Set on feeds that exist for listening in.
    listen: Option<Listen>,
    /// Input frames per output frame when both clocks are exact.
    nominal: f64,
    src_rate: f64,
    /// Fill level (in source frames) the controller steers towards: the
    /// cushion. It starts at the delay the user set (`base_target`) and
    /// grows, up to a limit, when the line has come close to running dry,
    /// before it does, and by a little more each time it does. After a long
    /// calm it goes back down, slowly enough not to be heard, but no lower
    /// than what the calm itself has shown to be needed.
    target: f64,
    base_target: f64,
    /// Seconds of sound played since the cushion last grew.
    calm: f64,
    /// The largest cushion that was needed, in the present half of the time
    /// looked back over and in the half before.
    needed: [f64; 2],
    /// Seconds of sound in the present half.
    looked: f64,
    /// The line came close to running dry on the last call, or did run dry.
    /// Taken for lateness only when sound goes on coming: a source about to
    /// stop on purpose looks just the same.
    near: Option<Near>,
    /// Bridges what is missing when the line runs dry all the same.
    conceal: Conceal,
    /// Smoothed fill level.
    fill: f64,
    /// False while (re)building the cushion after a start or an underrun.
    running: bool,
    /// True while the link is fully muted and input is simply discarded.
    parked: bool,
    /// It ran dry and whether that was sound come late is not known yet:
    /// how many times its source had stopped by then (see [`Pauses`]).
    dry: Option<u32>,
    /// The gain being applied: glides to every new setting, so that
    /// volume and mute changes never click.
    gain: Ramp,
    source: Arc<SourceShared>,
    link: Arc<LinkShared>,
}

/// Correction applied per second of fill error; 10 ms too full speeds
/// consumption up by 0.1 %.
const DRIFT_GAIN: f64 = 0.1;
/// Never bend the pitch by more than this.
const DRIFT_LIMIT: f64 = 0.005;
/// Smoothing of the measured fill level per mix call.
const FILL_SMOOTHING: f64 = 0.02;
/// How much the cushion grows each time the line runs dry, and by how much
/// at most beyond the delay set, in seconds.
const CUSHION_STEP_SECONDS: f64 = 0.005;
const CUSHION_EXTRA_SECONDS: f64 = 0.03;
/// What has to be left in the ring after a call beyond what the call took,
/// in seconds: less, and the cushion grows.
const SPARE_SECONDS: f64 = 0.0025;
/// After this long without growing the cushion shrinks back towards the
/// delay set, by this much per second of sound. A computer that holds
/// everything up does so every few minutes, not every second: a minute of
/// calm says nothing.
const CALM_SECONDS: f64 = 300.0;
const CUSHION_RELAX_PER_SECOND: f64 = 0.0005;

impl FeedRx {
    /// Have new effects of this line built away from the thread that plays
    /// it (see [`ChainState::build_aside`]).
    pub fn build_aside(&mut self) {
        self.chain.build_aside();
    }

    /// The writing half is gone and everything it wrote has been played.
    pub fn is_finished(&self) -> bool {
        self.consumer.is_abandoned() && self.consumer.slots() < CHANNELS
    }

    fn available(&self) -> usize {
        self.consumer.slots() / CHANNELS + self.resampler.buffered()
    }

    fn discard(&mut self, frames: usize) {
        let count = (frames * CHANNELS).min(self.consumer.slots());
        if let Ok(chunk) = self.consumer.read_chunk(count) {
            chunk.commit_all();
        }
    }

    /// Start over after the sink slept: what is queued is old, the cushion
    /// is built anew, the effects start from nothing and the sound fades in.
    pub fn restart(&mut self) {
        let queued = self.consumer.slots() / CHANNELS;
        self.discard(queued);
        self.resampler.reset();
        self.running = false;
        self.dry = None;
        self.near = None;
        self.conceal.reset();
        self.fill = self.target;
        // Effects added while it slept are there before it is heard.
        self.chain.prepare(&self.link.chain);
        self.chain.clear();
        self.gain.jump(0.0);
    }

    /// The line ran dry because sound came late: a little more cushion from
    /// now on.
    fn late(&mut self) {
        self.grow_to(self.target + self.src_rate * CUSHION_STEP_SECONDS);
        if self.listen.is_none() {
            self.link.health.glitch("a cable ran dry: its source did not deliver in time");
        }
    }

    /// Keep a cushion of `frames` from now on, or as much of it as is let.
    fn grow_to(&mut self, frames: f64) {
        self.target = self.target.max(frames.min(self.base_target + self.src_rate * CUSHION_EXTRA_SECONDS));
        self.needed[0] = self.needed[0].max(self.target);
        self.calm = 0.0;
    }

    /// The source has not stopped, by its own word, since it had stopped
    /// `stops` times.
    fn went_on(&self, stops: u32) -> bool {
        self.source.pauses.count() == stops && !self.source.pauses.is_stopped()
    }

    /// What the call that is about to take `taken` frames out of `available`
    /// says about the cushion: how large it has to be for a call that finds
    /// this much less than usual to have something to spare. (One that finds
    /// more, because the output was late and the sound was not, needs less.)
    fn watch(&mut self, taken: f64, available: f64) {
        // The call before came close, and sound has gone on coming since.
        if let Some(near) = self.near.take()
            && available > near.left + 1.0
            && self.went_on(near.stops)
        {
            self.grow_to(near.needed);
        }
        let needed = taken + self.src_rate * SPARE_SECONDS + self.fill - available;
        if needed > self.target {
            self.near = Some(Near { needed, stops: self.source.pauses.count(), left: (available - taken).max(0.0) + self.resampler.taps() as f64 });
        } else {
            self.needed[0] = self.needed[0].max(needed);
        }
    }

    /// Add this feed's contribution to `acc` (interleaved stereo at the
    /// sink's rate). `scratch` must be at least as long as `acc`.
    pub fn mix_into(&mut self, acc: &mut [f32], scratch: &mut [f32]) {
        let gain = match &self.listen {
            None => self.source.gain.get() * self.link.gain.get(),
            Some(Listen::Line) => self.source.volume.get() * self.link.volume.get(),
            Some(Listen::Mix(sink)) => sink.volume.get(),
        };

        self.gain.set(gain);

        // Fully muted (and faded out): stay in sync by throwing input away
        // instead of resampling audio nobody will hear. Switched on again, it
        // waits for effects that were added meanwhile: the sound must not
        // get out past one that is still being made.
        let muted = gain == 0.0 && self.gain.is_settled();
        if (muted || self.parked) && !self.chain.update(&self.link.chain) || muted {
            if !self.parked {
                self.parked = true;
                self.resampler.reset();
            }
            let queued = self.consumer.slots() / CHANNELS;
            let keep = self.target as usize;
            if queued > keep {
                self.discard(queued - keep);
            }
            self.running = false;
            self.dry = None;
            self.near = None;
            self.conceal.reset();
            return;
        }
        if self.parked {
            // The cable's effects did not run while it was muted: they start
            // again from nothing, so that a delay or an echo does not bring
            // back what was said before the mute.
            self.parked = false;
            self.chain.clear();
        }

        // What this call takes, the resampler's own hold included.
        let frames = acc.len() / CHANNELS;
        let taken = frames as f64 * self.nominal + self.resampler.taps() as f64;
        if !self.running {
            let available = self.available() as f64;
            if self.conceal.is_bridging() {
                // It ran dry a moment ago. Sound that was late goes on as
                // soon as there is enough of it, right where it broke off:
                // the bridge has given the cushion the time it was short of.
                // Sound that was late comes faster than it is played; from a
                // source that had stopped, or whose sound is lost, nothing
                // catches up, and the cushion has to be built anew.
                let near = self.near;
                let came = available - near.map_or(available, |near| near.left);
                let late = near.is_some_and(|near| self.went_on(near.stops)) && came > frames as f64 * self.nominal * 1.25;
                let enough = available >= taken + self.src_rate * SPARE_SECONDS;
                if !(enough && (late || available >= self.target)) {
                    if let Some(near) = &mut self.near {
                        near.left = available;
                    }
                    if self.conceal.is_spent() {
                        // Not late: gone, for now.
                        self.near = None;
                        self.conceal.reset();
                        self.resampler.reset();
                    } else {
                        let out = &mut scratch[..acc.len()];
                        self.conceal.bridge(out);
                        self.finish(acc, out);
                    }
                    return;
                }
                self.fill = available;
                if let Some(near) = self.near.take()
                    && late
                {
                    self.grow_to(near.needed + self.src_rate * CUSHION_STEP_SECONDS);
                }
            } else if available < self.target {
                // Still building the cushion.
                return;
            } else {
                self.fill = self.target;
            }
            self.running = true;
            // It ran dry before this: late, unless its source has stopped
            // since (the word that it stopped may come after the sound ends).
            if self.dry.take().is_some_and(|stops| self.source.pauses.count() == stops) {
                self.late();
            }
        }

        // The reader stalled (device hiccup, suspended thread): jump back to
        // the target latency instead of slowly catching up for seconds.
        let available = self.available() as f64;
        let cut = available > self.target * 3.0 + self.src_rate * 0.05;
        if cut {
            // What the resampler holds is the oldest: it goes first, so that
            // the sound breaks where this block begins and is joined there.
            let drop = (available - self.target) as usize;
            self.discard(drop.saturating_sub(self.resampler.buffered()));
            self.resampler.reset();
            self.fill = self.target;
            self.link.health.glitch("a cable held too much and was cut back: its output fell behind");
        }

        let available = self.available() as f64;
        self.watch(taken, available);
        self.fill += (available - self.fill) * FILL_SMOOTHING;
        if self.listen.is_none() {
            self.link.health.set_latency((self.fill / self.src_rate * 1000.0) as f32);
            self.link.health.flowing();
        }
        let error_seconds = (self.fill - self.target) / self.src_rate;
        let correction = (error_seconds * DRIFT_GAIN).clamp(-DRIFT_LIMIT, DRIFT_LIMIT);
        let ratio = self.nominal * (1.0 + correction);

        let out = &mut scratch[..acc.len()];
        let consumer = &mut self.consumer;
        let produced = self.resampler.process(ratio, out, |buf| {
            let count = buf.len().min(consumer.slots()) & !(CHANNELS - 1);
            match consumer.read_chunk(count) {
                Ok(chunk) => {
                    let (first, second) = chunk.as_slices();
                    buf[..first.len()].copy_from_slice(first);
                    buf[first.len()..count].copy_from_slice(second);
                    chunk.commit_all();
                    count / CHANNELS
                }
                Err(_) => 0,
            }
        });

        let (sound, missing) = out.split_at_mut(produced * CHANNELS);
        if cut {
            self.conceal.joined(sound);
        } else if produced > 0 {
            self.conceal.heard(sound);
        }
        if produced < frames {
            // Underrun: the source is late, or it stopped delivering (an
            // application went quiet, a device was unplugged). Play what we
            // got and then its last moment on, dying away, until sound
            // comes again.
            self.conceal.bridge(missing);
            self.running = false;
            if !self.source.pauses.told() {
                self.late();
            } else if !self.source.pauses.is_stopped() {
                // Late, or a pause it has not told of yet: seen when sound
                // comes again.
                self.dry = Some(self.source.pauses.count());
            }
            let left = self.available() as f64;
            if let Some(near) = &mut self.near {
                near.left = left;
            }
        }
        if produced == frames {
            // Played in full: after a long calm, give back the cushion added.
            let seconds = frames as f64 * self.nominal / self.src_rate;
            self.calm += seconds;
            self.looked += seconds;
            if self.looked > CALM_SECONDS / 2.0 {
                self.looked = 0.0;
                self.needed = [0.0, self.needed[0]];
            }
            let floor = self.needed[0].max(self.needed[1]).max(self.base_target);
            if self.calm > CALM_SECONDS && self.target > floor {
                self.target = (self.target - self.src_rate * CUSHION_RELAX_PER_SECOND * seconds).max(floor);
            }
        }
        let out = &mut scratch[..acc.len()];
        self.finish(acc, out);
    }

    /// The line's own effects and gain over `out`, and into the mix.
    fn finish(&mut self, acc: &mut [f32], out: &mut [f32]) {
        self.chain.process(&self.link.chain, out);

        self.gain.apply(out);
        for (dst, src) in acc.iter_mut().zip(out.iter()) {
            *dst += *src;
        }
        if self.listen.is_none() {
            self.link.meter.report(peak(out));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a writer at `src_rate * (1 + drift)` against a reader at
    /// `dst_rate` and check that the ring settles at its target.
    fn simulate(src_rate: u32, dst_rate: u32, drift: f64) -> (f64, f64) {
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, src_rate, dst_rate, 20, source, link.clone());

        let packet = src_rate as usize / 100;
        let block = dst_rate as usize / 100;
        let mut phase = 0.0f64;
        let mut owed = 0.0f64;
        let mut acc = vec![0.0f32; block * CHANNELS];
        let mut scratch = vec![0.0f32; block * CHANNELS];
        let mut input = vec![0.0f32; packet * CHANNELS * 2];
        let mut level = 0.0f32;
        let mut silent_blocks = 0;

        for tick in 0..3000 {
            // The writer's clock runs slightly fast or slow.
            owed += packet as f64 * (1.0 + drift);
            let frames = owed as usize;
            owed -= frames as f64;
            for frame in input[..frames * CHANNELS].chunks_exact_mut(CHANNELS) {
                let v = (phase * std::f64::consts::TAU).sin() as f32 * 0.5;
                frame[0] = v;
                frame[1] = v;
                phase = (phase + 1000.0 / src_rate as f64).fract();
            }
            tx.push(&input[..frames * CHANNELS]);

            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            if tick > 1000 {
                let block_peak = peak(&acc);
                level = level.max(block_peak);
                if block_peak == 0.0 {
                    silent_blocks += 1;
                }
            }
        }
        assert_eq!(silent_blocks, 0, "dropouts after settling");
        assert!((level - 0.5).abs() < 0.02, "level {level}");
        assert!(link.meter.take() > 0.4);
        (rx.fill, rx.target)
    }

    #[test]
    fn ring_settles_with_matching_clocks() {
        let (fill, target) = simulate(48000, 48000, 0.0);
        assert!((fill - target).abs() < target * 0.5, "fill {fill} target {target}");
    }

    #[test]
    fn ring_settles_with_fast_source() {
        let (fill, target) = simulate(48000, 48000, 500e-6);
        assert!((fill - target).abs() < target * 0.6, "fill {fill} target {target}");
    }

    #[test]
    fn ring_settles_with_slow_source_and_rate_change() {
        let (fill, target) = simulate(44100, 48000, -500e-6);
        assert!((fill - target).abs() < target * 0.6, "fill {fill} target {target}");
    }

    #[test]
    fn muted_link_is_silent_and_recovers() {
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let input = vec![0.25f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];

        link.gain.set(0.0);
        for _ in 0..200 {
            tx.push(&input);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            assert_eq!(peak(&acc), 0.0);
        }
        link.gain.set(1.0);
        let mut heard = 0.0f32;
        for _ in 0..20 {
            tx.push(&input);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            heard = heard.max(peak(&acc));
        }
        assert!((heard - 0.25).abs() < 0.01, "heard {heard}");
    }

    /// Run a line whose source gives nothing for 100 ms out of every
    /// second, and say how many gaps were counted and how far the cushion
    /// grew, ms. `told`: whether the source says that it stopped, and when:
    /// before the line runs dry, or only when its sound comes again.
    fn with_pauses(told: Option<bool>) -> (u32, f64) {
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 15, source.clone(), link.clone());
        let packet = 480;
        let input = vec![0.25f32; packet * CHANNELS];
        let mut acc = vec![0.0f32; packet * CHANNELS];
        let mut scratch = vec![0.0f32; packet * CHANNELS];
        if told.is_some() {
            source.pauses.set(false);
        }
        for tick in 0..1000 {
            let at = tick % 100;
            if at < 90 {
                if at == 0 && told == Some(false) && tick > 0 {
                    // Only now does it say that it had stopped.
                    source.pauses.set(true);
                }
                if told.is_some() {
                    source.pauses.set(false);
                }
                tx.push(&input);
            } else if at == 90 && told == Some(true) {
                source.pauses.set(true);
            }
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
        }
        (link.health.read().0, (rx.target - rx.base_target) / 48.0)
    }

    #[test]
    fn a_pause_the_source_tells_of_is_not_taken_for_sound_come_late() {
        // Not told: every pause looks like lateness, and the cushion grows
        // to its limit (this is how every source was treated before).
        let (gaps, grown) = with_pauses(None);
        assert!(gaps >= 6 && grown == CUSHION_EXTRA_SECONDS * 1000.0, "{gaps} gaps, grown {grown} ms");
        // Told, before the line runs dry or only afterwards: no gap is
        // counted and the cushion stays what it was.
        for when in [true, false] {
            let (gaps, grown) = with_pauses(Some(when));
            assert!(gaps == 0 && grown == 0.0, "told {when}: {gaps} gaps, grown {grown} ms");
        }
        // Taken another way afterwards, it is a source that tells nothing.
        let pauses = Pauses::default();
        pauses.set(true);
        assert!(pauses.told() && pauses.is_stopped() && pauses.count() == 1);
        pauses.forget();
        assert!(!pauses.told() && !pauses.is_stopped());
    }

    #[test]
    fn a_source_that_tells_of_its_pauses_is_still_found_late_when_it_is() {
        // It says when it stops, and never stops: three packets late every
        // half second is lateness, counted when its sound comes again.
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 15, source.clone(), link.clone());
        source.pauses.set(false);
        let packet = 480;
        let input = vec![0.25f32; packet * CHANNELS];
        let mut acc = vec![0.0f32; packet * CHANNELS];
        let mut scratch = vec![0.0f32; packet * CHANNELS];
        let mut owed = 0;
        for tick in 0..300 {
            owed += 1;
            if tick % 50 >= 3 || tick < 50 {
                for _ in 0..owed {
                    tx.push(&input);
                }
                owed = 0;
            }
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
        }
        assert!(link.health.read().0 >= 1 && rx.target > rx.base_target, "{} gaps, cushion {}", link.health.read().0, rx.target);
    }

    #[test]
    fn a_source_late_now_and_then_soon_stops_being_heard() {
        // Every half second the source is 25 ms late (a busy system), then
        // catches up: more than the 20 ms cushion. The first times leave a
        // gap; the cushion grows, and from then on nothing is lost.
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let packet = 480;
        let input = vec![0.25f32; packet * CHANNELS];
        let mut acc = vec![0.0f32; packet * CHANNELS];
        let mut scratch = vec![0.0f32; packet * CHANNELS];
        let mut owed = 0;
        let mut gaps_late = 0;
        for tick in 0..3000 {
            // Ticks 0..2 of each 50 deliver nothing; tick 3 delivers all owed.
            owed += 1;
            if tick % 50 >= 3 || tick < 50 {
                for _ in 0..owed {
                    tx.push(&input);
                }
                owed = 0;
            }
            let before = link.health.read().0;
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            if tick > 1000 && link.health.read().0 > before {
                gaps_late += 1;
            }
        }
        let (all, ms) = link.health.read();
        assert!(all <= 6, "{all} gaps in all");
        assert_eq!(gaps_late, 0, "still gaps after the cushion grew");
        // The cushion grew by no more than it had to, within its limit.
        assert!(ms <= 20.0 + 30.0 + 1.0, "{ms} ms");
    }

    /// Twenty minutes of a voice on a computer that every so often holds
    /// everything up for 8 ms, as his does (measured on 24 Dec 2026: a few
    /// times a minute, at worst 7.8 ms, now and then two in a row): how many
    /// gaps were counted, how many of them after the third minute, the
    /// longest silence heard, ms, the steepest step in the wave against the
    /// steepest there is in it, and the cushion at the end, ms.
    fn held_up_now_and_then(latency_ms: u32) -> (u32, u32, f64, f32, f64) {
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, latency_ms, source, link.clone());
        const PACKET: usize = 480;
        let step = 130.0 / 48_000.0 * std::f64::consts::TAU;
        let mut acc = vec![0.0f32; PACKET * CHANNELS];
        let mut scratch = acc.clone();
        // When the computer stands: every 47 s, and twice in a row each
        // third time.
        let stands: Vec<(f64, f64)> = (1..26)
            .flat_map(|n| {
                let at = n as f64 * 47_000.0 + (n * 7 % 10) as f64;
                std::iter::once((at, 8.0)).chain((n % 3 == 0).then_some((at + 11.0, 8.0)))
            })
            .collect();
        // When a thread that has `work` ms to do from `at` on is done.
        let done = |at: f64, work: f64| {
            let mut end = at + work;
            for (from, long) in &stands {
                if *from < end && from + long > at {
                    end = end.max(*from + long + work);
                }
            }
            end
        };
        let (mut sent, mut last, mut quiet, mut longest, mut steepest) = (0usize, 0.0f32, 0usize, 0usize, 0.0f32);
        let mut early = 0;
        for pull in 0..120_000usize {
            // The output takes its sound right when the microphone's packet
            // is about to be ready: the worst the two can stand to each other.
            let now = done(pull as f64 * 10.0 + 4.6, 0.1);
            while done(sent as f64 * 10.0, 4.0 + (sent * 13 % 10) as f64 * 0.1) <= now {
                let block: Vec<f32> =
                    (sent * PACKET..(sent + 1) * PACKET).flat_map(|n| [(0.3 * (n as f64 * step).sin()) as f32; CHANNELS]).collect();
                tx.push(&block);
                sent += 1;
            }
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            if pull == 18_000 {
                early = link.health.read().0;
            }
            if pull < 100 {
                last = acc[acc.len() - CHANNELS];
                continue;
            }
            for frame in acc.chunks_exact(CHANNELS) {
                steepest = steepest.max((frame[0] - last).abs());
                last = frame[0];
                quiet = if frame[0].abs() < 1e-5 { quiet + 1 } else { 0 };
                longest = longest.max(quiet);
            }
        }
        let gaps = link.health.read().0;
        (gaps, gaps - early, longest as f64 / 48.0, steepest / (0.3 * step) as f32, rx.target / 48.0)
    }

    #[test]
    fn a_computer_that_stands_still_now_and_then_is_not_heard() {
        for latency_ms in [30, 20, 15, 10] {
            let (gaps, late, silence, step, cushion) = held_up_now_and_then(latency_ms);
            eprintln!("{latency_ms} ms: {gaps} gaps, {late} after the third minute, silence {silence:.1} ms, step {step:.1}, cushion {cushion:.1} ms");
            assert!(gaps <= 3 && late <= 1, "{latency_ms} ms: {gaps} gaps, {late} of them late");
            assert!(silence < 0.5, "{latency_ms} ms: {silence} ms of silence");
            assert!(step < 2.0, "{latency_ms} ms: a step {step} times the steepest there is");
            assert!(cushion < latency_ms as f64 + 25.0, "{latency_ms} ms: the cushion grew to {cushion} ms");
        }
    }

    /// An effect added while nobody hears the line (switched off, or its
    /// output asleep) is there before the line is heard again: what it is
    /// there to change never gets out unchanged, not for one block.
    #[test]
    fn an_effect_added_in_silence_is_there_before_the_sound_is() {
        use crate::fx::{ChainSpec, Effect, EqSpec, Slot};
        let soft = ChainSpec::from_slots(vec![Slot {
            id: 1,
            enabled: true,
            effect: Effect::Eq(EqSpec { enabled: true, preamp_db: -24.0, ..EqSpec::default() }),
            key_id: 0,
            key: None,
            key_mode: Default::default(),
        }]);
        let input = vec![0.25f32; 480 * CHANNELS];
        for slept in [false, true] {
            let source = Arc::new(SourceShared::new());
            let link = Arc::new(LinkShared::new());
            let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
            rx.build_aside();
            let mut scratch = input.clone();
            let mut run = |rx: &mut FeedRx| {
                tx.push(&input);
                let mut acc = vec![0.0f32; 480 * CHANNELS];
                rx.mix_into(&mut acc, &mut scratch);
                peak(&acc)
            };
            for _ in 0..50 {
                run(&mut rx);
            }
            assert!(run(&mut rx) > 0.24);
            if slept {
                link.chain.set(&soft);
                rx.restart();
            } else {
                link.gain.set(0.0);
                for _ in 0..10 {
                    run(&mut rx);
                }
                link.chain.set(&soft);
                link.gain.set(1.0);
            }
            let mut loudest = 0.0f32;
            for _ in 0..200 {
                loudest = loudest.max(run(&mut rx));
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(loudest > 0.01 && loudest < 0.02, "slept {slept}: {loudest}, {} with the effect", 0.25 * 0.063);
        }
    }

    #[test]
    fn a_late_output_and_a_paused_program_are_not_taken_for_late_sound() {
        // The output sleeps through a call now and then and takes two blocks
        // at once: the sound was there, the delay stays what it was.
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let input = vec![0.25f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 960 * CHANNELS];
        for tick in 0..3000 {
            tx.push(&input);
            if tick % 200 == 100 {
                continue;
            }
            let frames = if tick % 200 == 101 { 960 } else { 480 };
            rx.mix_into(&mut vec![0.0; frames * CHANNELS], &mut scratch);
        }
        assert_eq!((rx.target, link.health.read().0), (rx.base_target, 0));
        // A program that is paused and played again and tells nothing of it:
        // the one step it always was, no more.
        for _ in 0..50 {
            rx.mix_into(&mut vec![0.0; 960], &mut scratch);
        }
        for _ in 0..50 {
            tx.push(&input);
            rx.mix_into(&mut vec![0.0; 960], &mut scratch);
        }
        assert_eq!(rx.target - rx.base_target, 48000.0 * CUSHION_STEP_SECONDS);
        assert!(rx.running && rx.fill > rx.base_target, "the whole cushion is built after a pause: {}", rx.fill);
    }

    #[test]
    fn a_line_cut_back_is_joined_where_it_was_cut() {
        // The output stands still for 200 ms: the old sound is thrown away,
        // and the wave does not break where the rest of it begins.
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let step = 130.0 / 48_000.0 * std::f64::consts::TAU;
        let mut scratch = vec![0.0f32; 960];
        let mut out = Vec::new();
        for tick in 0..100usize {
            let block: Vec<f32> = (tick * 480..tick * 480 + 480).flat_map(|n| [(0.3 * (n as f64 * step).sin()) as f32; CHANNELS]).collect();
            tx.push(&block);
            if (50..70).contains(&tick) {
                continue;
            }
            let mut acc = vec![0.0; 960];
            rx.mix_into(&mut acc, &mut scratch);
            if tick > 10 {
                out.extend_from_slice(&acc);
            }
        }
        assert_eq!(link.health.read().0, 1);
        let steepest = out.windows(CHANNELS + 1).step_by(CHANNELS).map(|w| (w[CHANNELS] - w[0]).abs()).fold(0.0, f32::max);
        assert!(steepest < 0.3 * step as f32 * 2.0, "a step of {steepest}");
    }

    #[test]
    fn a_line_that_is_never_late_keeps_the_delay_that_was_set() {
        // Neither the size of a packet nor the usual unsteadiness of a
        // millisecond or two makes the cushion larger than it was asked for.
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let (mut tx, mut rx) = feed(1, 48000, 44100, 20, source, link.clone());
        let mut acc = vec![0.0f32; 441 * CHANNELS];
        let mut scratch = acc.clone();
        for _ in 0..6000 {
            tx.push(&[0.25; 480 * CHANNELS]);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
        }
        assert_eq!(rx.target, rx.base_target);
        assert_eq!(link.health.read().0, 0);
    }

    #[test]
    fn switching_a_line_off_and_on_is_no_glitch() {
        // A steady source, the line switched off and on every 0.3 s, as a
        // hotkey clicked again and again does: sound never stops coming, so
        // nothing may count as lost.
        for (src_rate, dst_rate) in [(48000u32, 48000u32), (48000, 44100), (44100, 48000)] {
            let source = Arc::new(SourceShared::new());
            let link = Arc::new(LinkShared::new());
            let (mut tx, mut rx) = feed(1, src_rate, dst_rate, 20, source, link.clone());
            let packet = src_rate as usize / 100;
            let block = dst_rate as usize / 100;
            let input = vec![0.25f32; packet * CHANNELS];
            let mut acc = vec![0.0f32; block * CHANNELS];
            let mut scratch = vec![0.0f32; block * CHANNELS];
            for tick in 0..600 {
                if tick % 30 == 0 && tick > 0 {
                    link.gain.set(if link.gain.get() > 0.0 { 0.0 } else { 1.0 });
                }
                tx.push(&input);
                acc.fill(0.0);
                rx.mix_into(&mut acc, &mut scratch);
            }
            let (glitches, _) = link.health.read();
            assert_eq!(glitches, 0, "{src_rate} -> {dst_rate}: {glitches} glitches counted");
        }
    }

    #[test]
    fn a_cable_applies_its_own_equaliser() {
        use crate::fx::{ChainSpec, Effect, EqSpec, Slot};
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let quieter = Effect::Eq(EqSpec { enabled: true, preamp_db: -6.0, ..EqSpec::default() });
        link.chain.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: quieter, key_id: 0, key: None, key_mode: Default::default() }]));
        let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let input = vec![0.5f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];
        let mut heard = 0.0f32;
        for _ in 0..30 {
            tx.push(&input);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            heard = heard.max(peak(&acc));
        }
        // -6 dB is a factor of 0.501.
        assert!((heard - 0.2506).abs() < 0.005, "heard {heard}");
    }

    #[test]
    fn a_branch_is_processed_once_and_only_its_cables_hear_it() {
        use crate::fx::{ChainSpec, Effect, EqSpec, Slot};
        let source = Arc::new(SourceShared::new());
        let branch = Arc::new(BranchShared::new());
        let quieter = Effect::Eq(EqSpec { enabled: true, preamp_db: -12.0, ..EqSpec::default() });
        branch.chain.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: quieter, key_id: 0, key: None, key_mode: Default::default() }]));

        // One cable straight from the source, two through the branch.
        let mut fan = FanOut::new(48000, 4800 * CHANNELS);
        let mut readers = Vec::new();
        for (id, through_branch) in [(1, false), (2, true), (3, true)] {
            let (tx, rx) = feed(id, 48000, 48000, 20, source.clone(), Arc::new(LinkShared::new()));
            fan.add(if through_branch { tx.on_branch(branch.clone()) } else { tx });
            readers.push(rx);
        }
        assert_eq!(fan.branches.len(), 1);

        let input = vec![0.5f32; 480 * CHANNELS];
        let mut heard = [0.0f32; 3];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];
        for _ in 0..30 {
            fan.push(&input);
            for (rx, heard) in readers.iter_mut().zip(&mut heard) {
                acc.fill(0.0);
                rx.mix_into(&mut acc, &mut scratch);
                *heard = heard.max(peak(&acc));
            }
        }
        assert!((heard[0] - 0.5).abs() < 0.005, "the direct cable heard {}", heard[0]);
        // -12 dB is a factor of 0.251.
        assert!((heard[1] - 0.1256).abs() < 0.003, "the first branch cable heard {}", heard[1]);
        assert!((heard[2] - 0.1256).abs() < 0.003, "the second branch cable heard {}", heard[2]);
        assert!((branch.meter.take() - 0.1256).abs() < 0.003);

        // With both of its cables muted the branch is not processed at all.
        let links: Vec<Arc<LinkShared>> =
            fan.feeds.iter().filter_map(|feed| feed.switches.as_ref().map(|(_, link)| link.clone())).collect();
        links[1].gain.set(0.0);
        fan.push(&input);
        assert!(branch.meter.take() > 0.1, "one cable is still on");
        links[2].gain.set(0.0);
        // One more block fades it out (8 ms fit in these 10)...
        fan.push(&input);
        branch.meter.take();
        // ...and from then on it rests.
        fan.push(&input);
        assert_eq!(branch.meter.take(), 0.0, "the branch ran with nobody listening");
        assert!(fan.is_heard(), "the direct cable is still on");
        source.gain.set(0.0);
        assert!(!fan.is_heard());
        source.gain.set(1.0);

        // With its cables gone the branch is no longer run.
        fan.remove(2);
        fan.remove(3);
        assert!(fan.branches.is_empty());
        assert_eq!(fan.feeds.len(), 1);
    }

    #[test]
    fn muting_and_unmuting_a_cable_or_a_branch_never_clicks() {
        // A steady signal shows any jump as it is: a click is a large step
        // from one sample to the next.
        let source = Arc::new(SourceShared::new());
        let branch = Arc::new(BranchShared::new());
        let mut fan = FanOut::new(48000, 4800 * CHANNELS);
        let mut readers = Vec::new();
        let mut links = Vec::new();
        for (id, through_branch) in [(1, false), (2, true)] {
            let link = Arc::new(LinkShared::new());
            let (tx, rx) = feed(id, 48000, 48000, 20, source.clone(), link.clone());
            fan.add(if through_branch { tx.on_branch(branch.clone()) } else { tx });
            readers.push(rx);
            links.push(link);
        }
        let input = vec![0.5f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];
        let mut heard: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        // On, muted, on again, muted again, on again: each for half a second.
        for phase in 0..5 {
            let gain = if phase % 2 == 0 { 1.0 } else { 0.0 };
            for link in &links {
                link.gain.set(gain);
            }
            for _ in 0..50 {
                fan.push(&input);
                for (rx, heard) in readers.iter_mut().zip(&mut heard) {
                    acc.fill(0.0);
                    rx.mix_into(&mut acc, &mut scratch);
                    heard.extend(acc.chunks_exact(CHANNELS).map(|frame| frame[0]));
                }
            }
        }
        for (which, heard) in ["the direct cable", "the branch cable"].iter().zip(&heard) {
            let step = heard.windows(2).fold(0.0f32, |max, pair| max.max((pair[1] - pair[0]).abs()));
            // The whole signal is 0.5; spread over the ramp, a step is ~0.0013.
            assert!(step < 0.01, "{which} jumped by {step}");
            // It was really switched: silent in the middle, whole at the end.
            assert_eq!(heard[24000 * 3 / 2 - 1], 0.0, "{which} was not silenced");
            assert!((heard.last().unwrap() - 0.5).abs() < 0.005, "{which} did not come back");
        }
    }

    /// A chain that holds the line back by 50 ms.
    fn delayed() -> crate::fx::ChainSpec {
        use crate::fx::{ChainSpec, DelaySpec, Effect, Slot};
        let delay = Effect::Delay(DelaySpec { left_ms: 50.0, ..DelaySpec::default() });
        ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: delay, key_id: 0, key: None, key_mode: Default::default() }])
    }

    #[test]
    fn a_cable_muted_while_its_delay_held_speech_does_not_play_it_when_unmuted() {
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        link.chain.set(&delayed());
        let (mut tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let speech = vec![0.5f32; 480 * CHANNELS];
        let quiet = vec![0.0f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];
        // Speech goes in; the cushion fills, and the delay takes some of it.
        for _ in 0..5 {
            tx.push(&speech);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
        }
        // Muted, and quiet from then on.
        link.gain.set(0.0);
        for _ in 0..10 {
            tx.push(&quiet);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
        }
        assert!(rx.parked);
        link.gain.set(1.0);
        for _ in 0..30 {
            tx.push(&quiet);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            assert_eq!(peak(&acc), 0.0, "what was said before the mute came out");
        }
    }

    #[test]
    fn a_branch_muted_while_its_delay_held_speech_does_not_play_it_when_unmuted() {
        let source = Arc::new(SourceShared::new());
        let branch = Arc::new(BranchShared::new());
        branch.chain.set(&delayed());
        let link = Arc::new(LinkShared::new());
        let (tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let mut fan = FanOut::new(48000, 4800 * CHANNELS);
        fan.add(tx.on_branch(branch.clone()));
        let speech = vec![0.5f32; 480 * CHANNELS];
        let quiet = vec![0.0f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];
        for _ in 0..3 {
            fan.push(&speech);
        }
        link.gain.set(0.0);
        // One block to fade out, then it rests.
        for _ in 0..3 {
            fan.push(&quiet);
        }
        assert!(fan.branches[0].resting);
        branch.meter.take();
        link.gain.set(1.0);
        for _ in 0..30 {
            fan.push(&quiet);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
        }
        assert_eq!(branch.meter.take(), 0.0, "what was said before the mute came out");
    }

    #[test]
    fn listening_in_ignores_mute_but_follows_the_volume() {
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        // Muted cable set to half volume.
        link.gain.set(0.0);
        link.volume.set(0.5);
        let (mut tx, mut rx) = listen_feed(1, 48000, 48000, 20, source, link.clone(), Listen::Line);
        let input = vec![0.5f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];
        let mut heard = 0.0f32;
        for _ in 0..30 {
            tx.push(&input);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            heard = heard.max(peak(&acc));
        }
        assert!((heard - 0.25).abs() < 0.005, "heard {heard}");
        // The cable's own meter shows what the cable carries: nothing.
        assert_eq!(link.meter.take(), 0.0);
    }

    #[test]
    fn a_sleeping_output_takes_nothing_and_starts_clean_when_it_wakes() {
        use std::sync::atomic::AtomicUsize;
        let source = Arc::new(SourceShared::new());
        let link = Arc::new(LinkShared::new());
        let sink = Arc::new(SinkShared::new());
        let (tx, mut rx) = feed(1, 48000, 48000, 20, source, link.clone());
        let mut fan = FanOut::new(48000, 48000 * CHANNELS);
        fan.add(tx.into_sink(sink.clone()));
        let woken = Arc::new(AtomicUsize::new(0));
        fan.wake_with({
            let woken = woken.clone();
            Arc::new(move || {
                woken.fetch_add(1, Ordering::Relaxed);
            })
        });
        let block = vec![0.5f32; 480 * CHANNELS];
        let mut acc = vec![0.0f32; 480 * CHANNELS];
        let mut scratch = vec![0.0f32; 480 * CHANNELS];

        // Allowed to sleep but recorded from: awake, the sound goes through.
        sink.demand.set(true, true);
        assert!(!sink.demand.unwanted());
        for _ in 0..10 {
            fan.push(&block);
            rx.mix_into(&mut acc, &mut scratch);
        }
        assert!(peak(&acc) > 0.4);
        assert!(fan.is_heard() && !fan.is_asleep());

        // Nothing records: the output falls asleep and the line stops.
        sink.demand.set(true, false);
        assert!(sink.demand.unwanted());
        let before = woken.load(Ordering::Relaxed);
        sink.demand.set_asleep(true);
        assert!(woken.load(Ordering::Relaxed) > before, "the source's thread was not woken");
        assert!(fan.is_asleep() && fan.may_rest() && !fan.is_heard());
        let queued = rx.consumer.slots();
        for _ in 0..50 {
            fan.push(&block);
        }
        assert_eq!(rx.consumer.slots(), queued, "sound was sent to a sleeping output");

        // A program records again: the line starts from nothing and fades in.
        sink.demand.set(true, true);
        // The source wakes at once, before the output has.
        assert!(fan.is_asleep() && !fan.may_rest());
        rx.restart();
        sink.demand.set_asleep(false);
        assert!(!fan.is_asleep());
        assert_eq!(rx.consumer.slots(), 0, "old sound was kept");
        let mut first = None;
        let mut heard_all = Vec::new();
        for tick in 0..20 {
            fan.push(&block);
            acc.fill(0.0);
            rx.mix_into(&mut acc, &mut scratch);
            if first.is_none() && peak(&acc) > 0.0 {
                first = Some(tick);
                // The first sound after waking starts from silence.
                assert!(acc[0].abs() < 0.01, "no fade-in: {}", acc[0]);
            }
            heard_all.extend_from_slice(&acc);
        }
        // Back within the cushion (20 ms = two blocks), plus a block.
        assert!(first.is_some_and(|tick| tick <= 3), "woke after {first:?} blocks");
        let (glitches, _) = link.health.read();
        assert_eq!(glitches, 0, "a sleep counted as a glitch");
    }

    #[test]
    fn an_output_that_may_not_sleep_never_wants_to() {
        let sink = SinkShared::new();
        assert!(!sink.demand.unwanted());
        sink.demand.set(false, false);
        assert!(!sink.demand.unwanted());
        sink.demand.set(true, false);
        assert!(sink.demand.unwanted());
    }
}
