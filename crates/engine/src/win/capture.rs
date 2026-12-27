//! Capture streams: one realtime thread per open source.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::core::{HRESULT, IUnknown, Interface, Ref, implement};

use super::format::{self, StreamFormat};
use super::{ComGuard, Event, OpenError, ProAudioPriority, Wake, devices, wait_audio_or_stop};
use crate::conceal::Conceal;
use crate::dsp::{CHANNELS, peak};
use crate::fx::{ChainShared, ChainState};
use crate::keys::KeyCell;
use crate::pipe::{FanOut, FeedTx, SourceShared};

/// What a capture stream records.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CaptureTarget {
    /// A capture endpoint; with `true`, as the device gives it, past the
    /// sound effects Windows puts on it (noise suppression, levelling: Voice
    /// Clarity and the like), where the device allows that.
    Endpoint(String, bool),
    /// What is being played on a render endpoint.
    Loopback(String),
    /// What a process and its children are playing.
    Process(u32),
    /// Silence, made here at a steady pace: for effects that make sound of
    /// their own on a block nothing is plugged into.
    Silence,
    /// What is pushed into the inlet of this name (see [`crate::inlet`]).
    Inlet(String),
}

pub(crate) enum CaptureCmd {
    AddFeed(FeedTx),
    RemoveFeed(u64),
}

/// A running capture thread. Dropping it stops the stream.
pub(crate) struct CaptureHandle {
    /// Sample rate of the frames this stream pushes into its feeds.
    pub rate: u32,
    /// Different for every stream ever opened; set by the engine. A feed
    /// remembers the stream it was plugged into by this.
    pub serial: u64,
    /// What the thread was opened with, and goes by for as long as it lives.
    pub shared: Arc<SourceShared>,
    commands: Sender<CaptureCmd>,
    stop: Arc<Event>,
    alive: Arc<AtomicBool>,
    /// The thread is in a call to Windows about the device that may take for
    /// ever (see [`Asking`]).
    asking: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// How long Windows is waited for when the stream is not wanted any more.
const WAITED_FOR: Duration = Duration::from_millis(500);

/// While it lives, the capture thread is opening its device or letting go
/// of it: a device that hangs may keep it there for minutes.
struct Asking<'a>(&'a AtomicBool);

impl<'a> Asking<'a> {
    fn begin(asking: &'a AtomicBool) -> Self {
        asking.store(true, Ordering::Release);
        Asking(asking)
    }
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl CaptureHandle {
    pub(crate) fn send(&self, command: CaptureCmd) {
        let _ = self.commands.send(command);
    }

    /// False once the thread has ended (device removed, process exited).
    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop.set();
        let Some(thread) = self.thread.take() else { return };
        // Kept in Windows by a device that hangs, the thread would keep
        // whoever changes the lines too. It is left to end by itself then:
        // it holds nothing that is needed.
        let mut asking_since = None;
        while !thread.is_finished() {
            if !self.asking.load(Ordering::Acquire) {
                asking_since = None;
            } else if asking_since.get_or_insert_with(Instant::now).elapsed() >= WAITED_FOR {
                log::warn!("capture: Windows does not answer for a device; the thread waiting for it is left to end by itself");
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = thread.join();
    }
}

/// Sample rate requested from process loopback, which has no native format.
const PROCESS_LOOPBACK_RATE: u32 = 48000;

/// Open `target` and start capturing. `tell` runs on the capture thread if
/// the stream ends on its own, and when its device falls silent for good or
/// gives sound again (see `SourceShared::silent`).
pub(crate) fn spawn(
    target: CaptureTarget,
    shared: Arc<SourceShared>,
    key: Arc<KeyCell>,
    tell: impl Fn() + Send + 'static,
) -> Result<CaptureHandle, OpenError> {
    let stop = Arc::new(Event::new_manual().map_err(|e| OpenError::from_win("event", &e))?);
    let alive = Arc::new(AtomicBool::new(true));
    let asking = Arc::new(AtomicBool::new(false));
    let (commands, command_rx) = unbounded();
    let (ready_tx, ready_rx) = bounded(1);

    let thread = std::thread::Builder::new()
        .name("linemix-capture".into())
        .spawn({
            let stop = stop.clone();
            let alive = alive.clone();
            let asking = asking.clone();
            let shared = shared.clone();
            move || {
                let _com = ComGuard::new();
                let stopped_by_owner = match &target {
                    CaptureTarget::Silence => run_silence(&shared, &command_rx, &stop, ready_tx),
                    CaptureTarget::Inlet(name) => run_inlet(name, &shared, &key, &command_rx, &stop, ready_tx),
                    _ => run(&target, &shared, &key, &command_rx, &stop, &asking, ready_tx, &tell),
                };
                // A source that is not running is silent to whoever follows it.
                key.publish(0.0);
                shared.silent.store(false, Ordering::Release);
                alive.store(false, Ordering::Release);
                if !stopped_by_owner {
                    tell();
                }
            }
        })
        .map_err(|e| OpenError::Failed(e.to_string()))?;

    match ready_rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(rate)) => Ok(CaptureHandle { rate, serial: 0, shared, commands, stop, alive, asking, thread: Some(thread) }),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            // The audio service is not answering. Leave the thread to finish
            // on its own; it holds nothing we need.
            stop.set();
            Err(OpenError::Failed("the audio service did not respond".into()))
        }
    }
}

pub(super) struct Stream {
    pub(super) client: IAudioClient,
    pub(super) capture: IAudioCaptureClient,
    pub(super) format: StreamFormat,
    pub(super) event: Event,
    /// Nothing has been read from it yet.
    pub(super) fresh: Cell<bool>,
    /// Where its next packet should begin, in the device's own count of
    /// frames, and when it was last looked into: they tell of lost sound how
    /// much of it is gone and who was late.
    next: Cell<u64>,
    /// When that packet should have been recorded, on Windows' clock, 100 ns.
    due: Cell<u64>,
    /// Silence was made in the place of its sound since that packet.
    filled: Cell<bool>,
    looked_at: Cell<Instant>,
    /// When the packet before came.
    came: Cell<Instant>,
    /// It is a microphone or another recording device, whose sound has no
    /// dead silence in it but where some was lost.
    device: bool,
    /// Frames of the hole its sound is in.
    hole: Cell<usize>,
    /// When a packet last kept us waiting, and how long.
    late: Cell<(Instant, Duration)>,
}

/// Returns true if the loop ended because the owner asked it to.
#[allow(clippy::too_many_arguments)]
fn run(
    target: &CaptureTarget,
    shared: &SourceShared,
    key: &KeyCell,
    commands: &Receiver<CaptureCmd>,
    stop: &Event,
    asking: &AtomicBool,
    ready: Sender<Result<u32, OpenError>>,
    tell: &dyn Fn(),
) -> bool {
    let stream = match unsafe { open(target) } {
        Ok(stream) => stream,
        Err(error) => {
            let _ = ready.send(Err(error));
            return true;
        }
    };
    if let Err(error) = unsafe { stream.client.Start() } {
        let _ = ready.send(Err(OpenError::from_win("start", &error)));
        return true;
    }
    let _ = ready.send(Ok(stream.format.rate));
    drop(ready);
    // Windows does not say when a source stops on purpose.
    shared.pauses.forget();
    shared.device_channels.store(stream.format.channels.min(u8::MAX as usize) as u8, std::sync::atomic::Ordering::Relaxed);
    log::info!("capture {target:?} started: {} Hz, {} channels", stream.format.rate, stream.format.channels);

    let _priority = ProAudioPriority::enter();
    let rate = stream.format.rate;
    let capacity = rate as usize * CHANNELS;
    let mut feeds = FanOut::new(rate, capacity);
    let mut block: Vec<f32> = Vec::with_capacity(capacity);
    let mut chain = SourceChain::new(rate);
    chain.state.prepare(&shared.chain);
    // From here on sound runs: an effect added is built on another thread.
    chain.state.build_aside();
    feeds.build_aside();
    let mut conceal = Conceal::new(rate);
    // When the device last delivered something, and up to when the feeds
    // have been given sound (the device's or silence made here).
    let mut last_real = Instant::now();
    let mut covered = last_real;
    // How often it was opened again since it last gave sound.
    let mut tries = 0;
    // Sleeping: every output this stream feeds sleeps (see `pipe::Demand`),
    // so the stream is closed, and Windows stops recording the device (and
    // running its processing) until one wakes.
    let Ok(wake) = Event::new().map(Arc::new) else {
        unsafe {
            let _ = stream.client.Stop();
        }
        return false;
    };
    feeds.wake_with({
        let wake = wake.clone();
        Arc::new(move || wake.set())
    });
    let mut stream = Some(stream);
    // When it last woke, until its first sound came.
    let mut woke_at: Option<Instant> = None;

    let stopped_by_owner = loop {
        // A source whose effects make sound of their own (a soundboard) has
        // to keep moving while nothing arrives.
        chain.state.update(&shared.chain);
        let generating = chain.state.has_generator() || feeds.has_generator();
        let woke = match &stream {
            Some(stream) => wait_audio_or_stop(&stream.event, stop, if generating { GENERATOR_TICK_MS } else { 100 }),
            None => wait_audio_or_stop(&wake, stop, 100),
        };
        if let Wake::Stop = woke {
            break true;
        }
        while let Ok(command) = commands.try_recv() {
            match command {
                CaptureCmd::AddFeed(feed) => feeds.add(feed),
                CaptureCmd::RemoveFeed(id) => feeds.remove(id),
            }
        }
        feeds.drop_abandoned();

        // An effect on another line that follows this source's level keeps
        // it awake.
        let sleepy = feeds.may_rest() && !key.is_followed() && !shared.stay_awake.load(Ordering::Acquire);
        if sleepy && let Some(open) = stream.take() {
            let asked = Asking::begin(asking);
            unsafe {
                let _ = open.client.Stop();
            }
            drop(open);
            drop(asked);
            key.publish(0.0);
            tries = 0;
            if shared.silent.swap(false, Ordering::AcqRel) {
                tell();
            }
            log::info!("capture {target:?} sleeps: nothing it feeds is recorded");
            continue;
        }
        let open_now = match &mut stream {
            Some(stream) => &*stream,
            None if sleepy => continue,
            None => {
                let began = Instant::now();
                let asked = Asking::begin(asking);
                let woken = match unsafe { open(target) } {
                    Ok(woken) if woken.format.rate == rate => woken,
                    // Set to another rate meanwhile: everything it feeds
                    // has to be built anew.
                    Ok(_) => break false,
                    Err(error) => {
                        log::info!("capture {target:?} could not wake: {error:?}");
                        break false;
                    }
                };
                let opening = began.elapsed();
                if let Err(error) = unsafe { woken.client.Start() } {
                    log::info!("capture {target:?} could not wake: {}", error.message());
                    break false;
                }
                drop(asked);
                shared.device_channels.store(woken.format.channels.min(u8::MAX as usize) as u8, std::sync::atomic::Ordering::Relaxed);
                last_real = Instant::now();
                covered = last_real;
                log::info!(
                    "capture {target:?} woke in {} ms (opening {} ms)",
                    began.elapsed().as_millis(),
                    opening.as_millis()
                );
                woke_at = Some(began);
                conceal.reset();
                chain.state.prepare(&shared.chain);
                feeds.prepare();
                let _ = stream.insert(woken);
                continue;
            }
        };

        // Even on a timeout: the device's packets come every 10 ms, as the
        // ticks do, and a packet can arrive just as the wait gives up.
        match unsafe { drain(open_now, shared, key, &mut feeds, &mut block, &mut chain, &mut conceal) } {
            Err(error) => {
                log::info!("capture {target:?} ended: {}", error.message());
                break false;
            }
            Ok(true) => {
                if tries > 0 {
                    log::info!("capture {target:?} gives sound again after {:.1} s, opened again {tries} times", last_real.elapsed().as_secs_f32());
                    tries = 0;
                }
                if shared.silent.swap(false, Ordering::AcqRel) {
                    tell();
                }
                last_real = Instant::now();
                covered = last_real;
                if let Some(began) = woke_at.take() {
                    log::info!("capture {target:?}: first sound {} ms after waking", began.elapsed().as_millis());
                }
                continue;
            }
            Ok(false) => {}
        }
        // Windows may go on calling with nothing to give.
        if matches!(woke, Wake::Audio) && last_real.elapsed() < STALLED {
            continue;
        }
        // A microphone sends a packet every few milliseconds, silence
        // included. One that has gone quiet for good is a stream Windows
        // has quietly let go of (its sound settings changed under it, say),
        // or the device itself hangs: a new one is opened in its place. Only
        // the stream: what it feeds and the effects on the way stay as they
        // are, or a microphone that hangs for minutes would have every
        // plugin loaded anew each time.
        let quiet = last_real.elapsed();
        if matches!(target, CaptureTarget::Endpoint(..)) && quiet >= reopen_after(tries) {
            if tries > 0 && !shared.silent.swap(true, Ordering::AcqRel) {
                log::warn!("capture {target:?} gives no sound, opened again or not: the device hangs (unplugging it and plugging it in again helps)");
                tell();
            }
            log::info!("capture {target:?} stalled: nothing for {} ms; opened again", quiet.as_millis());
            tries += 1;
            let _asked = Asking::begin(asking);
            // First let go of, all of it: a device nobody else records from
            // is stopped then, and started anew.
            if let Some(dead) = stream.take() {
                unsafe {
                    let _ = dead.client.Stop();
                }
            }
            match unsafe { open(target) } {
                // Set to another rate meanwhile: everything it feeds has to
                // be built anew.
                Ok(fresh) if fresh.format.rate != rate => break false,
                Ok(fresh) => {
                    if let Err(error) = unsafe { fresh.client.Start() } {
                        log::info!("capture {target:?} could not start again: {}", error.message());
                        break false;
                    }
                    shared.device_channels.store(fresh.format.channels.min(u8::MAX as usize) as u8, std::sync::atomic::Ordering::Relaxed);
                    fresh.filled.set(true);
                    conceal.reset();
                    stream = Some(fresh);
                }
                Err(error) => {
                    log::info!("capture {target:?} could not be opened again: {error:?}");
                    break false;
                }
            }
            continue;
        }
        // Nothing is arriving (a program that plays nothing sends
        // nothing): whoever follows this source hears silence.
        key.publish(0.0);
        if make_silence(generating, rate, last_real, &mut covered, shared, &mut feeds, &mut block, &mut chain) {
            // Made up for already: what comes next follows silence.
            open_now.filled.set(true);
            conceal.reset();
        }
    };

    if let Some(stream) = stream {
        let _asked = Asking::begin(asking);
        unsafe {
            let _ = stream.client.Stop();
        }
        drop(stream);
    }
    // Every way a stream that ran ends is said: one let go of without a
    // word could not be told apart from one still running when the log is
    // read.
    match stopped_by_owner {
        true => log::info!("capture {target:?} closed: no longer wanted (its source, or every line from it, taken away; or nothing it feeds open)"),
        false => log::info!("capture {target:?} closed: it ended (opened again if still wanted)"),
    }
    stopped_by_owner
}

/// Nothing arrives from the source. If something on it makes sound of its
/// own (`generating`), make silence in the place of the source's sound, for
/// the pad to play into; but only once the source has really gone quiet
/// (`last_real` is when it last gave anything), not between two of its
/// packets, or the silence would be put into the middle of live sound. Then
/// as much as the time gone by since `covered` calls for, so that the line
/// keeps its pace however late the wake-up. Says whether any was made.
#[allow(clippy::too_many_arguments)]
fn make_silence(
    generating: bool,
    rate: u32,
    last_real: Instant,
    covered: &mut Instant,
    shared: &SourceShared,
    feeds: &mut FanOut,
    block: &mut Vec<f32>,
    chain: &mut SourceChain,
) -> bool {
    let now = Instant::now();
    if !generating {
        // Nobody needs silence made: none is owed when somebody does.
        *covered = now;
        return false;
    }
    if now.duration_since(last_real) < Duration::from_millis(SILENCE_AFTER_MS) {
        return false;
    }
    let owed = (now.duration_since(*covered).as_secs_f64() * rate as f64) as usize;
    let most = rate as usize / 10;
    let frames = owed.min(most);
    if frames == 0 {
        return false;
    }
    *covered = if owed > most { now } else { *covered + Duration::from_secs_f64(frames as f64 / rate as f64) };
    block.clear();
    block.resize(frames * CHANNELS, 0.0);
    chain.run(&shared.chain, feeds.is_heard(), block);
    // Branches (blocks) run their own effects as the block is pushed.
    shared.meter.report(peak(block));
    feeds.push(block);
    true
}

/// The stream of a source that is handed its sound from inside the program
/// (see [`crate::inlet`]): whatever is pushed into the inlet called `name`,
/// through the source's effects, into the feeds. Returns true if it ended
/// because the owner asked.
fn run_inlet(
    name: &str,
    shared: &SourceShared,
    key: &KeyCell,
    commands: &Receiver<CaptureCmd>,
    stop: &Event,
    ready: Sender<Result<u32, OpenError>>,
) -> bool {
    let Some(inlet) = crate::inlet::find(name) else {
        let _ = ready.send(Err(OpenError::Missing));
        return true;
    };
    let rate = inlet.rate();
    let _ = ready.send(Ok(rate));
    drop(ready);
    shared.device_channels.store(CHANNELS as u8, Ordering::Relaxed);
    log::info!("inlet {name} started: {rate} Hz");

    let _priority = ProAudioPriority::enter();
    let capacity = rate as usize * CHANNELS;
    let mut feeds = FanOut::new(rate, capacity);
    let mut block: Vec<f32> = Vec::with_capacity(capacity);
    let mut chain = SourceChain::new(rate);
    chain.state.prepare(&shared.chain);
    chain.state.build_aside();
    feeds.build_aside();
    let mut last_real = Instant::now();
    let mut covered = last_real;
    // What was pushed while nobody read is old.
    inlet.discard();
    shared.pauses.set(inlet.is_stopped());

    loop {
        chain.state.update(&shared.chain);
        let generating = chain.state.has_generator() || feeds.has_generator();
        if let Wake::Stop = wait_audio_or_stop(inlet.arrived(), stop, if generating { GENERATOR_TICK_MS } else { 100 }) {
            return true;
        }
        while let Ok(command) = commands.try_recv() {
            match command {
                CaptureCmd::AddFeed(feed) => feeds.add(feed),
                CaptureCmd::RemoveFeed(id) => feeds.remove(id),
            }
        }
        feeds.drop_abandoned();

        block.clear();
        inlet.take(&mut block);
        // After the sound is taken: said in the order things happen, so
        // this is how the source stands now.
        shared.pauses.set(inlet.is_stopped());
        if block.is_empty() {
            key.publish(0.0);
            make_silence(generating, rate, last_real, &mut covered, shared, &mut feeds, &mut block, &mut chain);
            continue;
        }
        last_real = Instant::now();
        covered = last_real;
        shared.health.flowing();
        apply_channel_mode(shared.channel_mode(), &mut block);
        key.publish(peak(&block) * shared.gain.get());
        let ran = chain.run(&shared.chain, feeds.is_heard(), &mut block);
        shared.meter.report(peak(&block));
        if !ran {
            block.fill(0.0);
        }
        feeds.push(&block);
    }
}

/// What the source's channel setting makes of stereo that is already here.
fn apply_channel_mode(mode: crate::model::ChannelMode, stereo: &mut [f32]) {
    use crate::model::ChannelMode;
    if mode == ChannelMode::Stereo {
        return;
    }
    for frame in stereo.chunks_exact_mut(CHANNELS) {
        let (left, right) = (frame[0], frame[1]);
        (frame[0], frame[1]) = match mode {
            ChannelMode::Stereo => (left, right),
            ChannelMode::Mono => {
                let mid = (left + right) * 0.5;
                (mid, mid)
            }
            ChannelMode::Left => (left, left),
            ChannelMode::Right => (right, right),
            ChannelMode::Swap => (right, left),
        };
    }
}

/// How long a microphone may send nothing before its stream is taken for
/// dead and opened again.
const STALLED: Duration = Duration::from_millis(1500);
/// The longest wait between two tries at a microphone that stays silent.
const TRIED_EVERY: Duration = Duration::from_secs(10);

/// How long a microphone has to have been silent to be opened again, after
/// `tries` times of that already: each wait is twice the one before it, up
/// to [`TRIED_EVERY`]. Opening costs little, but a device that hangs may
/// hang for hours.
fn reopen_after(tries: u32) -> Duration {
    let mut wait = STALLED;
    let mut after = wait;
    for tried in 0..tries {
        wait = (wait * 2).min(TRIED_EVERY);
        after += wait;
        if wait == TRIED_EVERY {
            return after + TRIED_EVERY * (tries - tried - 1);
        }
    }
    after
}

/// How often a source that has to keep moving looks whether its device has
/// gone quiet, and makes silence in its place if so, ms.
const GENERATOR_TICK_MS: u32 = 10;
/// How long a device has to have delivered nothing before silence is made
/// in its place, ms: longer than the gap between two of its packets.
const SILENCE_AFTER_MS: u64 = 30;
/// The rate silence is made at.
const SILENCE_RATE: u32 = 48000;

/// The stream of a source of silence: blocks of nothing at a steady pace,
/// through the source's effects (of which a soundboard makes something),
/// into the feeds. Returns true if it ended because the owner asked.
fn run_silence(shared: &SourceShared, commands: &Receiver<CaptureCmd>, stop: &Event, ready: Sender<Result<u32, OpenError>>) -> bool {
    let _ = ready.send(Ok(SILENCE_RATE));
    drop(ready);
    let _priority = ProAudioPriority::enter();
    let capacity = SILENCE_RATE as usize * CHANNELS;
    let mut feeds = FanOut::new(SILENCE_RATE, capacity);
    let mut block: Vec<f32> = Vec::with_capacity(capacity);
    let mut chain = SourceChain::new(SILENCE_RATE);
    chain.state.prepare(&shared.chain);
    let started = Instant::now();
    let mut made: u64 = 0;
    loop {
        // Made by the clock, not by the wake-ups: a late wake makes more.
        let due = (started.elapsed().as_secs_f64() * SILENCE_RATE as f64) as u64;
        let wanted = due.saturating_sub(made).min(SILENCE_RATE as u64 / 10) as usize;
        if wanted > 0 {
            while let Ok(command) = commands.try_recv() {
                match command {
                    CaptureCmd::AddFeed(feed) => feeds.add(feed),
                    CaptureCmd::RemoveFeed(id) => feeds.remove(id),
                }
            }
            feeds.drop_abandoned();
            block.clear();
            block.resize(wanted * CHANNELS, 0.0);
            chain.run(&shared.chain, feeds.is_heard(), &mut block);
            shared.meter.report(peak(&block));
            feeds.push(&block);
            made = due;
        }
        if stop.wait(GENERATOR_TICK_MS) {
            return true;
        }
    }
}

/// The source's own effects on one stream.
struct SourceChain {
    state: ChainState,
    /// They were left out last time: nobody could hear the source.
    resting: bool,
}

impl SourceChain {
    fn new(rate: u32) -> Self {
        Self { state: ChainState::new(rate), resting: false }
    }

    /// Run the effects over `block` if anybody can hear it (`heard`), and
    /// say whether they ran. Effects that were left out for a while start
    /// again from nothing: a delay or an echo would otherwise bring back
    /// what was said before every cable was muted, which nobody was meant
    /// to hear.
    fn run(&mut self, shared: &ChainShared, heard: bool, block: &mut [f32]) -> bool {
        // Nor is it heard again before effects added meanwhile are there.
        if !heard || self.resting && !self.state.update(shared) {
            self.resting = true;
            return false;
        }
        if self.resting {
            self.resting = false;
            self.state.clear();
        }
        self.state.process(shared, block);
        true
    }
}

/// Move every packet that is ready from the device into the feeds. Says
/// whether there was any.
unsafe fn drain(
    stream: &Stream,
    shared: &SourceShared,
    key: &KeyCell,
    feeds: &mut FanOut,
    block: &mut Vec<f32>,
    chain: &mut SourceChain,
    conceal: &mut Conceal,
) -> windows::core::Result<bool> {
    let mut away = Duration::ZERO;
    unsafe {
        let mut any = false;
        loop {
            // The longest the device was kept waiting: since the last call,
            // or while the effects worked on the packet before this one.
            away = away.max(stream.looked_at.replace(Instant::now()).elapsed());
            if stream.capture.GetNextPacketSize()? == 0 {
                return Ok(any);
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            let mut position = 0u64;
            let mut recorded = 0u64;
            stream.capture.GetBuffer(&mut data, &mut frames, &mut flags, Some(&mut position), Some(&mut recorded))?;
            // Windows lost some of what was recorded before this packet
            // (the first packet of a stream says so too: nothing came
            // before it).
            let first = stream.fresh.replace(false);
            let expected = stream.next.replace(position.wrapping_add(u64::from(frames)));
            let rate = u64::from(stream.format.rate.max(1));
            let due = stream.due.replace(recorded.wrapping_add(u64::from(frames) * 10_000_000 / rate));
            let gap = (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 && !first).then(|| {
                // Some devices count only what they delivered: the clock
                // tells what their count does not, unless it is said to be
                // wrong.
                let late = match flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 {
                    0 => recorded.saturating_sub(due).min(10_000_000 * 60) * rate / 10_000_000,
                    _ => 0,
                };
                let late = if late * 1000 >= rate * CLOCK_LEEWAY_MS { late } else { 0 };
                position.saturating_sub(expected).max(late)
            });
            let now = Instant::now();
            let since = now - stream.came.replace(now);
            if since >= LATE {
                stream.late.set((now, since));
            }
            shared.health.flowing();
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                block.clear();
                block.resize(frames as usize * CHANNELS, 0.0);
            } else {
                format::decode_to_stereo(&stream.format, data, frames as usize, shared.channel_mode(), shared.pair(), block);
            }
            // Copied out: the device has its buffer back before the effects
            // take their time over the copy.
            stream.capture.ReleaseBuffer(frames)?;
            any = true;
            let filled = stream.filled.replace(false);
            // A mark with nothing missing by the count and the clock is told
            // of only where the wave is broken: mostly it stands beside a
            // hole, which is told of by itself.
            let gap = gap.filter(|lost| *lost > 0 || !goes_on(conceal, block));
            if let Some(lost) = gap {
                shared.health.glitch_told(|| lost_sound(lost, stream.format.rate, away));
            }
            let hole = stream.hole.take() + mend(conceal, block, gap.filter(|_| !filled), stream.format.rate, stream.device);
            if hole > 0 && conceal.is_bridging() {
                stream.hole.set(hole);
            } else if hole > 0 {
                let ms = hole as f64 * 1000.0 / rate as f64;
                // Longer, it is more likely a program that stopped, or a
                // switch on the microphone.
                if ms <= HOLE_AT_MOST_MS {
                    shared.health.glitch_told(|| {
                        let (when, waited) = stream.late.get();
                        let late = match when.elapsed() < Duration::from_millis(500) {
                            true => format!("a packet came {:.0} ms after the one before", waited.as_secs_f64() * 1000.0),
                            false => "every packet came in time".to_owned(),
                        };
                        format!("{ms:.1} ms of dead silence in place of sound the device did not send in time, bridged; {late}")
                    });
                }
            }
            if crate::tap::on() {
                crate::tap::record("0-microphone-from-windows", block, stream.format.rate);
            }
            // The level of what was captured, before the source's own effects
            // (see the keys module), times its volume; zero while muted.
            key.publish(peak(block) * shared.gain.get());
            // Silence goes through the effects too: they have tails and
            // delays that must keep moving.
            let ran = chain.run(&shared.chain, feeds.is_heard(), block);
            shared.meter.report(peak(block));
            if !ran {
                // Every cable is muted: show the level, spend nothing on
                // effects, and keep the feeds moving with silence so they
                // start cleanly when a cable is switched back on.
                block.fill(0.0);
            }
            feeds.push(block);
        }
    }
}

pub(super) unsafe fn open(target: &CaptureTarget) -> Result<Stream, OpenError> {
    let event = Event::new().map_err(|e| OpenError::from_win("event", &e))?;
    let (client, format) = unsafe {
        match target {
            CaptureTarget::Endpoint(id, raw) => match raw {
                true => open_endpoint(id, 0, true).or_else(|error| {
                    // Asked as it is and refused: taken as Windows gives it.
                    log::info!("capture {id}: not as it is ({error:?}); with Windows' effects");
                    open_endpoint(id, 0, false)
                })?,
                false => open_endpoint(id, 0, false)?,
            },
            CaptureTarget::Loopback(id) => open_endpoint(id, AUDCLNT_STREAMFLAGS_LOOPBACK, false)?,
            CaptureTarget::Process(pid) => open_process(*pid)?,
            CaptureTarget::Silence => return Err(OpenError::Failed("silence is made, not opened".into())),
            CaptureTarget::Inlet(_) => return Err(OpenError::Failed("an inlet is read, not opened".into())),
        }
    };
    unsafe {
        client.SetEventHandle(event.handle()).map_err(|e| OpenError::from_win("event handle", &e))?;
        let capture: IAudioCaptureClient =
            client.GetService().map_err(|e| OpenError::from_win("capture service", &e))?;
        Ok(Stream {
            client,
            capture,
            format,
            event,
            fresh: Cell::new(true),
            next: Cell::new(0),
            due: Cell::new(0),
            filled: Cell::new(false),
            looked_at: Cell::new(Instant::now()),
            came: Cell::new(Instant::now()),
            device: matches!(target, CaptureTarget::Endpoint(..)),
            hole: Cell::new(0),
            late: Cell::new((Instant::now(), Duration::ZERO)),
        })
    }
}

/// Up to how much missing sound is made up for, ms. More is no slip but a
/// pause (a program that played nothing), and is left out.
const MENDED_MS: u64 = 60;
/// A packet that comes so long after the one before it is late: they come
/// every 10 ms.
const LATE: Duration = Duration::from_millis(20);
/// The longest dead silence told of as lost sound, ms.
const HOLE_AT_MOST_MS: f64 = 250.0;
/// By how much the clock of the packets may be off without anything having
/// been lost, ms.
const CLOCK_LEEWAY_MS: u64 = 1;

/// Lay `block`, just recorded, over the end of what came before it, where
/// `gap` frames went missing between the two (`None`: nothing did). The
/// frames missing are made up for, so that whatever is fed from here does
/// not run short of them.
///
/// With `holes`, dead silence in the middle of the sound is made up for as
/// well; gives how many frames of it there were.
fn mend(conceal: &mut Conceal, block: &mut Vec<f32>, gap: Option<u64>, rate: u32, holes: bool) -> usize {
    let heard = |conceal: &mut Conceal, sound: &mut [f32]| match holes {
        true => conceal.heard_with_holes(sound),
        false => {
            conceal.heard(sound);
            0
        }
    };
    match gap {
        None => heard(conceal, block),
        Some(0) => {
            if !goes_on(conceal, block) {
                conceal.break_here();
            }
            heard(conceal, block)
        }
        Some(lost) if lost * 1000 > u64::from(rate) * MENDED_MS => {
            // What was before it is long over, and has nothing to do with it.
            conceal.reset();
            heard(conceal, block)
        }
        Some(lost) => {
            let room = lost as usize * CHANNELS;
            let came = block.len();
            block.resize(came + room, 0.0);
            block.copy_within(..came, room);
            let (missing, sound) = block.split_at_mut(room);
            conceal.bridge(missing);
            heard(conceal, sound)
        }
    }
}

/// Whether `block` goes on where the sound before it ended, or begins with
/// silence (what that is, is seen by its length).
fn goes_on(conceal: &Conceal, block: &[f32]) -> bool {
    block.iter().take(CHANNELS).all(|value| *value == 0.0) || conceal.is_bridging() || conceal.follows_on(block)
}

/// How much recorded sound Windows keeps for us, in units of 100 ns.
const CAPTURE_ROOM_100NS: i64 = 2_000_000;

/// What to say of `lost` frames missing from a recording that was last looked
/// into so long ago (`away`). Kept waiting for longer than there is room for,
/// the sound was lost here; else it never came, from Windows or the device.
fn lost_sound(lost: u64, rate: u32, away: Duration) -> String {
    let away = away.as_secs_f64() * 1000.0;
    let here = away * 10_000.0 >= CAPTURE_ROOM_100NS as f64;
    let how_much = match lost {
        0 => "some".to_owned(),
        lost => format!("{:.1} ms", lost as f64 * 1000.0 / f64::from(rate.max(1))),
    };
    if here {
        format!("{how_much} of recorded sound lost: LineMix came for it only after {away:.0} ms")
    } else {
        format!("{how_much} of recorded sound lost before it came to LineMix, by Windows or the device (last read {away:.0} ms before)")
    }
}

/// Whether a capture device can give its sound as it is, past Windows'
/// effects (`System.Devices.AudioDevice.RawProcessingSupported`).
unsafe fn gives_raw(device: &windows::Win32::Media::Audio::IMMDevice) -> bool {
    use windows::Win32::System::Com::STGM_READ;
    use windows::Win32::Foundation::PROPERTYKEY;
    const RAW_SUPPORTED: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x8943b373_388c_4395_b557_bc6dbaffafdb), pid: 2 };
    unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&RAW_SUPPORTED))
            .map(|value| bool::try_from(&value).unwrap_or(false))
            .unwrap_or(false)
    }
}

unsafe fn open_endpoint(id: &str, extra_flags: u32, raw: bool) -> Result<(IAudioClient, StreamFormat), OpenError> {
    unsafe {
        let device = devices::open_device(id).map_err(|e| OpenError::from_win("open device", &e))?;
        let client: IAudioClient =
            device.Activate(CLSCTX_ALL, None).map_err(|e| OpenError::from_win("activate", &e))?;
        if raw {
            if !gives_raw(&device) {
                return Err(OpenError::Failed("the device does not give its sound as it is".into()));
            }
            // Asked before the format, which may differ as it is.
            use windows::Win32::Media::Audio::{AUDCLNT_STREAMOPTIONS_RAW, AudioCategory_Other, AudioClientProperties, IAudioClient2};
            let properties = AudioClientProperties {
                cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: AudioCategory_Other,
                Options: AUDCLNT_STREAMOPTIONS_RAW,
            };
            let second: IAudioClient2 = client.cast().map_err(|e| OpenError::from_win("raw", &e))?;
            second.SetClientProperties(&properties).map_err(|e| OpenError::from_win("raw", &e))?;
            log::info!("capture {id}: as it is, past Windows' effects");
        }
        let mix = client.GetMixFormat().map_err(|e| OpenError::from_win("mix format", &e))?;
        let parsed = format::parse(mix);
        let result = match parsed {
            // Room for a fifth of a second: what comes in is still taken as
            // soon as it is there, so this adds no delay, but a thread that
            // is late for a moment finds the sound waiting instead of lost.
            Some(_) => client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | extra_flags,
                CAPTURE_ROOM_100NS,
                0,
                mix,
                None,
            ),
            None => Ok(()),
        };
        CoTaskMemFree(Some(mix as *const _));
        let format = parsed.ok_or_else(|| OpenError::Failed("unsupported device format".into()))?;
        result.map_err(|e| OpenError::from_win("initialize", &e))?;
        Ok((client, format))
    }
}

/// `PROPVARIANT` holding a `VT_BLOB`, laid out by hand because the safe
/// wrapper cannot construct one.
#[repr(C)]
struct BlobVariant {
    vt: u16,
    reserved: [u16; 3],
    size: u32,
    data: *mut u8,
}

const VT_BLOB: u16 = 65;

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationDone {
    done: Arc<Event>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationDone_Impl {
    fn ActivateCompleted(&self, _operation: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        self.done.set();
        Ok(())
    }
}

unsafe fn open_process(pid: u32) -> Result<(IAudioClient, StreamFormat), OpenError> {
    let fail = |context: &'static str| move |e: windows::core::Error| OpenError::from_win(context, &e);
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let variant = BlobVariant {
            vt: VT_BLOB,
            reserved: [0; 3],
            size: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            data: &mut params as *mut _ as *mut u8,
        };

        let done = Arc::new(Event::new().map_err(fail("event"))?);
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationDone { done: done.clone() }.into();
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&variant as *const BlobVariant as *const PROPVARIANT),
            &handler,
        )
        .map_err(fail("activate process loopback"))?;
        if !done.wait(5000) {
            return Err(OpenError::Failed("process loopback activation timed out".into()));
        }

        let mut status = HRESULT(0);
        let mut activated: Option<IUnknown> = None;
        operation.GetActivateResult(&mut status, &mut activated).map_err(fail("activation result"))?;
        status.ok().map_err(fail("process loopback"))?;
        let client: IAudioClient = activated
            .ok_or_else(|| OpenError::Failed("process loopback returned no client".into()))?
            .cast()
            .map_err(fail("audio client"))?;

        let wave = format::stereo_float(PROCESS_LOOPBACK_RATE);
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                200_000,
                0,
                &wave,
                None,
            )
            .map_err(fail("initialize process loopback"))?;
        let format = format::parse(&wave).expect("own format is valid");
        Ok((client, format))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A silent microphone is tried soon, then ever more seldom, and never
    /// given up.
    #[test]
    fn a_silent_microphone_is_tried_soon_and_then_seldom() {
        let after: Vec<u128> = (0..7).map(|tries| reopen_after(tries).as_millis()).collect();
        assert_eq!(after, [1_500, 4_500, 10_500, 20_500, 30_500, 40_500, 50_500]);
        assert_eq!(reopen_after(1_000).as_secs(), 9_980 + 10);
    }

    /// A stream whose device does not answer keeps nobody waiting; one that
    /// is only slow to end is waited for.
    #[test]
    fn a_stream_kept_in_windows_is_left_behind() {
        for asked in [true, false] {
            let stop = Arc::new(Event::new_manual().unwrap());
            let asking = Arc::new(AtomicBool::new(false));
            let ended = Arc::new(AtomicBool::new(false));
            let thread = std::thread::spawn({
                let (stop, asking, ended) = (stop.clone(), asking.clone(), ended.clone());
                move || {
                    while !stop.wait(1000) {}
                    let _asked = asked.then(|| Asking::begin(&asking));
                    std::thread::sleep(WAITED_FOR * 3);
                    ended.store(true, Ordering::Release);
                }
            });
            let handle = CaptureHandle { rate: 48_000, serial: 0, shared: Arc::default(), commands: unbounded().0, stop, alive: Arc::default(), asking, thread: Some(thread) };
            drop(handle);
            assert_eq!(ended.load(Ordering::Acquire), !asked);
        }
    }

    /// A gap in what was recorded is closed: its length is made up for, and
    /// nowhere does the wave break. What followed a pause is not lengthened.
    #[test]
    fn a_gap_in_the_recording_is_closed_and_a_pause_is_not_filled() {
        let tone = |from: usize, frames: usize| -> Vec<f32> {
            (from..from + frames).flat_map(|n| [0.3 * (n as f32 * 130.0 / 48_000.0 * std::f32::consts::TAU).sin(); CHANNELS]).collect()
        };
        let usual = 0.3 * 130.0 / 48_000.0 * std::f32::consts::TAU;
        for (missing, told, made_up) in [(480, 480, 480), (107, 0, 0), (24_000, 24_000, 0)] {
            let mut conceal = Conceal::new(48_000);
            let mut out = Vec::new();
            for n in 0..10 {
                let mut block = tone(n * 480, 480);
                mend(&mut conceal, &mut block, None, 48_000, true);
                out.extend_from_slice(&block);
            }
            assert!(out == tone(0, 4800), "sound that is whole is left alone");
            if told == 0 {
                // Marked by Windows with nothing gone.
                let mut block = tone(4800, 480);
                mend(&mut conceal, &mut block, Some(0), 48_000, true);
                assert!(block == tone(4800, 480), "nor is whole sound with a mark on it touched");
                conceal.reset();
                for n in 0..10 {
                    mend(&mut conceal, &mut tone(n * 480, 480), None, 48_000, true);
                }
            }
            let mut block = tone(4800 + missing, 480);
            mend(&mut conceal, &mut block, Some(told), 48_000, true);
            assert_eq!(block.len(), (480 + made_up) * CHANNELS);
            if told > 2880 {
                assert!(block == tone(4800 + missing, 480), "what follows a pause is left as it is");
                continue;
            }
            out.extend_from_slice(&block);
            let step = out.windows(CHANNELS + 1).step_by(CHANNELS).map(|w| (w[CHANNELS] - w[0]).abs()).fold(0.0, f32::max);
            assert!(step < usual * 2.0, "{missing} missing: a step of {step} against {usual}");
        }
    }

    /// Lost sound is told of with its length, and with whose fault it is: a
    /// log that blames LineMix for what Windows dropped sends one looking in
    /// the wrong place.
    #[test]
    fn lost_sound_is_told_with_its_length_and_its_fault() {
        let ms = Duration::from_millis;
        assert_eq!(
            lost_sound(480, 48_000, ms(12)),
            "10.0 ms of recorded sound lost before it came to LineMix, by Windows or the device (last read 12 ms before)"
        );
        assert_eq!(lost_sound(4_800, 48_000, ms(310)), "100.0 ms of recorded sound lost: LineMix came for it only after 310 ms");
        // A device that keeps no count of its frames still has it said.
        assert!(lost_sound(0, 48_000, ms(12)).starts_with("some of recorded sound lost before"));
        assert!(lost_sound(0, 48_000, ms(310)).starts_with("some of recorded sound lost: LineMix came"));
        // Nor is a rate of nothing a reason to stop.
        assert!(lost_sound(1, 0, ms(12)).starts_with("1000.0 ms"));
    }
}
