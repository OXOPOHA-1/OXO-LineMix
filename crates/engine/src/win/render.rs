//! Render streams: one realtime thread per open sink. This is where the
//! cables that end in a sink are mixed together.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_NOPERSIST, IAudioClient,
    IAudioRenderClient,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};

use super::format::{self, StreamFormat};
use super::{ComGuard, Event, OpenError, ProAudioPriority, Wake, devices, wait_audio_or_stop};
use crate::dsp::{CHANNELS, Guard, OverloadNote, Ramp};
use crate::fx::ChainState;
use crate::pipe::{FeedRx, FeedTx, SinkShared, Waker};

pub(crate) enum RenderCmd {
    AddFeed(Box<FeedRx>),
    RemoveFeed(u64),
    /// Send a copy of the finished mix (after effects, before the sink's own
    /// volume) into this feed, or stop doing so.
    SetTap(Option<FeedTx>),
}

/// A running render thread. Dropping it stops the stream.
pub(crate) struct RenderHandle {
    /// Sample rate the sink mixes at.
    pub rate: u32,
    commands: Sender<RenderCmd>,
    stop: Arc<Event>,
    alive: Arc<AtomicBool>,
    /// What the thread was opened with, and goes by for as long as it lives.
    pub shared: Arc<SinkShared>,
    thread: Option<JoinHandle<()>>,
}

impl RenderHandle {
    /// An output without a device: whoever holds the other end does what
    /// the thread would.
    #[cfg(test)]
    pub(crate) fn without_device(rate: u32, shared: Arc<SinkShared>) -> (Self, Receiver<RenderCmd>) {
        let (commands, taken) = unbounded();
        let stop = Arc::new(Event::new_manual().unwrap());
        (RenderHandle { rate, commands, stop, alive: Arc::new(AtomicBool::new(true)), shared, thread: None }, taken)
    }

    pub(crate) fn send(&self, command: RenderCmd) {
        let _ = self.commands.send(command);
    }

    /// False once the thread has ended (device removed or reconfigured).
    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Drop for RenderHandle {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Open the render endpoint `endpoint` and start playing. `on_exit` runs on
/// the render thread if the stream ends on its own.
pub(crate) fn spawn(
    endpoint: String,
    shared: Arc<SinkShared>,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<RenderHandle, OpenError> {
    let stop = Arc::new(Event::new_manual().map_err(|e| OpenError::from_win("event", &e))?);
    let alive = Arc::new(AtomicBool::new(true));
    let (commands, command_rx) = unbounded();
    let (ready_tx, ready_rx) = bounded(1);

    let thread = std::thread::Builder::new()
        .name("linemix-render".into())
        .spawn({
            let stop = stop.clone();
            let alive = alive.clone();
            let shared = shared.clone();
            move || {
                let _com = ComGuard::new();
                let stopped_by_owner = run(&endpoint, &shared, &command_rx, &stop, ready_tx);
                alive.store(false, Ordering::Release);
                if !stopped_by_owner {
                    on_exit();
                }
            }
        })
        .map_err(|e| OpenError::Failed(e.to_string()))?;

    match ready_rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(rate)) => Ok(RenderHandle { rate, commands, stop, alive, shared, thread: Some(thread) }),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            stop.set();
            Err(OpenError::Failed("the audio service did not respond".into()))
        }
    }
}

pub(super) struct Stream {
    pub(super) client: IAudioClient,
    pub(super) render: IAudioRenderClient,
    pub(super) format: StreamFormat,
    pub(super) buffer_frames: u32,
    /// What the device takes at a time.
    pub(super) period_frames: u32,
    pub(super) event: Event,
}

pub(super) unsafe fn open(endpoint: &str) -> Result<Stream, OpenError> {
    let fail = |context: &'static str| move |e: windows::core::Error| OpenError::from_win(context, &e);
    unsafe {
        let event = Event::new().map_err(fail("event"))?;
        let device = devices::open_device(endpoint).map_err(fail("open device"))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(fail("activate"))?;
        let mix = client.GetMixFormat().map_err(fail("mix format"))?;
        let parsed = format::parse(mix);
        let result = match parsed {
            // NOPERSIST: the volume and mute of our own session are never
            // remembered by Windows, so nothing we do can outlive the app.
            Some(_) => client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                0,
                0,
                mix,
                None,
            ),
            None => Ok(()),
        };
        CoTaskMemFree(Some(mix as *const _));
        let format = parsed.ok_or_else(|| OpenError::Failed("unsupported device format".into()))?;
        result.map_err(fail("initialize"))?;

        let buffer_frames = client.GetBufferSize().map_err(fail("buffer size"))?;
        let mut period = 0i64;
        // Not told: taken for the whole buffer, which is how every output
        // is filled that is not a prompt one.
        let period_frames = match client.GetDevicePeriod(Some(&mut period), None) {
            Ok(()) if period > 0 => ((period as u64 * format.rate as u64).div_ceil(10_000_000) as u32).min(buffer_frames),
            _ => buffer_frames,
        };
        client.SetEventHandle(event.handle()).map_err(fail("event handle"))?;
        let render: IAudioRenderClient = client.GetService().map_err(fail("render service"))?;
        Ok(Stream { client, render, format, buffer_frames, period_frames, event })
    }
}

/// Returns true if the loop ended because the owner asked it to.
fn run(
    endpoint: &str,
    shared: &SinkShared,
    commands: &Receiver<RenderCmd>,
    stop: &Event,
    ready: Sender<Result<u32, OpenError>>,
) -> bool {
    let stream = match unsafe { open(endpoint) } {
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
    log::info!("render {endpoint} started: {} Hz, {} channels", stream.format.rate, stream.format.channels);

    let _priority = ProAudioPriority::enter();
    let rate = stream.format.rate;
    let capacity = stream.buffer_frames as usize * CHANNELS;
    let mut mix = vec![0.0f32; capacity];
    let mut scratch = vec![0.0f32; capacity];
    let mut feeds: Vec<FeedRx> = Vec::with_capacity(32);
    let mut gain = Ramp::new(stream.format.rate, shared.gain.get());
    let mut chain = ChainState::new(stream.format.rate);
    chain.prepare(&shared.chain);
    // From here on sound runs: an effect added is built on another thread.
    chain.build_aside();
    let mut guard = Guard::new(stream.format.rate);
    let mut overload = OverloadNote::new(format!("output {endpoint}"));
    let mut tap: Option<FeedTx> = None;
    // Sleeping: the stream is closed because nobody records what it plays
    // (see `pipe::Demand`), so that Windows stops sending sound to the
    // device altogether; a program that starts recording wakes it here.
    let Ok(wake) = Event::new().map(Arc::new) else {
        unsafe {
            let _ = stream.client.Stop();
        }
        return false;
    };
    let waker: Waker = {
        let wake = wake.clone();
        Arc::new(move || wake.set())
    };
    shared.demand.subscribe(&waker);
    let mut stream = Some(stream);
    let mut unwanted_since: Option<Instant> = None;
    // The device is empty after a start: that is no gap.
    let mut fresh = true;
    // What a prompt output keeps in its device beyond what the device takes
    // at a time (see `SinkSpec::prompt`).
    let mut reserve = rate * PROMPT_RESERVE_MS / 1000;

    let stopped_by_owner = loop {
        let woke = match &stream {
            Some(stream) => wait_audio_or_stop(&stream.event, stop, 200),
            None => wait_audio_or_stop(&wake, stop, 200),
        };
        if let Wake::Stop = woke {
            break true;
        }
        while let Ok(command) = commands.try_recv() {
            match command {
                RenderCmd::AddFeed(mut feed) => {
                    feed.build_aside();
                    feeds.push(*feed);
                }
                RenderCmd::RemoveFeed(id) => feeds.retain(|feed| feed.id != id),
                RenderCmd::SetTap(feed) => tap = feed,
            }
        }
        feeds.retain(|feed| !feed.is_finished());
        if tap.as_ref().is_some_and(FeedTx::is_abandoned) {
            tap = None;
        }

        // Somebody listening in on this mix wants it too.
        let unwanted = shared.demand.unwanted() && tap.is_none();
        if !unwanted {
            unwanted_since = None;
        } else if unwanted_since.is_none() {
            unwanted_since = Some(Instant::now());
        }
        if unwanted_since.is_some_and(|since| since.elapsed() >= SLEEP_AFTER)
            && let Some(open) = stream.take()
        {
            unsafe {
                let _ = open.client.Stop();
            }
            drop(open);
            shared.demand.set_asleep(true);
            log::info!("render {endpoint} sleeps: nothing records from it");
            continue;
        }
        let stream = match &mut stream {
            Some(stream) => &*stream,
            None if unwanted => continue,
            None => {
                // Everything queued is old: the lines start over and fade in.
                for feed in &mut feeds {
                    feed.restart();
                }
                chain.prepare(&shared.chain);
                chain.clear();
                guard.clear();
                let woken = match unsafe { open(endpoint) } {
                    Ok(woken) if woken.format.rate == rate => woken,
                    // The device was set to another rate meanwhile: the
                    // lines into it have to be built anew.
                    Ok(_) => break false,
                    Err(error) => {
                        log::info!("render {endpoint} could not wake: {error:?}");
                        break false;
                    }
                };
                let room = woken.buffer_frames as usize * CHANNELS;
                if room > mix.len() {
                    mix.resize(room, 0.0);
                    scratch.resize(room, 0.0);
                }
                if let Err(error) = unsafe { woken.client.Start() } {
                    log::info!("render {endpoint} could not wake: {}", error.message());
                    break false;
                }
                fresh = true;
                shared.demand.set_asleep(false);
                log::info!("render {endpoint} woke");
                &*stream.insert(woken)
            }
        };

        let mut state =
            Mixer { mix: &mut mix, scratch: &mut scratch, gain: &mut gain, chain: &mut chain, guard: &mut guard, overload: &mut overload };
        let most = match shared.prompt.load(Ordering::Relaxed) {
            true => stream.period_frames.saturating_add(reserve).min(stream.buffer_frames),
            false => stream.buffer_frames,
        };
        match unsafe { fill(stream, shared, &mut feeds, &mut state, tap.as_mut(), fresh, most) } {
            Err(_) => break false,
            // It ran dry with that little in it: this computer is late now
            // and then, and the output keeps more from here on.
            Ok(true) if most < stream.buffer_frames => {
                reserve += rate * PROMPT_RESERVE_MS / 1000;
                log::info!("render {endpoint}: ran dry, now keeps {} ms beyond what the device takes", reserve * 1000 / rate);
            }
            Ok(_) => {}
        }
        fresh = false;
    };

    if let Some(stream) = stream {
        unsafe {
            let _ = stream.client.Stop();
        }
    }
    // The lines into it are no longer held back by its sleep.
    shared.demand.set_asleep(false);
    match stopped_by_owner {
        true => log::info!("render {endpoint} closed: no longer wanted"),
        false => log::info!("render {endpoint} closed: it ended (opened again if still wanted)"),
    }
    stopped_by_owner
}

/// How long nobody has to record from a cable before the output into it
/// sleeps. A program that stops and starts again (one take after another, one
/// voice message after another) finds it awake, and with it the microphone,
/// which takes a quarter of a second to start: the first word of every take
/// was at its mercy when this was three seconds.
const SLEEP_AFTER: Duration = Duration::from_secs(60);

/// The render thread's working memory.
struct Mixer<'a> {
    mix: &'a mut [f32],
    scratch: &'a mut [f32],
    /// The sink's own volume, gliding to every new setting.
    gain: &'a mut Ramp,
    chain: &'a mut ChainState,
    /// Holds the sound below full scale on its way out.
    guard: &'a mut Guard,
    overload: &'a mut OverloadNote,
}

/// What a prompt output keeps in its device beyond what the device takes at
/// a time, and by how much more each time it runs dry, ms.
const PROMPT_RESERVE_MS: u32 = 3;

/// Mix all feeds into the device buffer, until it holds `most` frames (all
/// it has room for, or less for a prompt output). Says whether the device
/// had run dry.
unsafe fn fill(
    stream: &Stream,
    shared: &SinkShared,
    feeds: &mut [FeedRx],
    state: &mut Mixer,
    tap: Option<&mut FeedTx>,
    fresh: bool,
    most: u32,
) -> windows::core::Result<bool> {
    unsafe {
        let padding = stream.client.GetCurrentPadding()?;
        // Nothing left in the device: it played a gap before this fill
        // (unless it has only just started).
        let dry = padding == 0 && !fresh;
        if dry {
            shared.health.glitch("an output ran dry: it was not filled in time");
        }
        let frames = most.saturating_sub(padding) as usize;
        if frames == 0 {
            return Ok(dry);
        }
        let data = stream.render.GetBuffer(frames as u32)?;

        let mix = &mut state.mix[..frames * CHANNELS];
        mix.fill(0.0);
        for feed in feeds.iter_mut() {
            feed.mix_into(mix, state.scratch);
        }

        state.chain.process(&shared.chain, mix);
        if let Some(tap) = tap {
            tap.push(mix);
        }

        // The master gain glides to a new setting so changes never click.
        state.gain.set(shared.gain.get());
        state.gain.apply(mix);
        // The meter shows the sound as it was made, past full scale too, so
        // that an overload is seen; the device gets it held below, a
        // millisecond later (see `Guard`).
        state.guard.hold_folded(shared.folded.load(Ordering::Relaxed));
        let loudest = state.guard.run(mix);
        if crate::tap::on() {
            crate::tap::record("9-output", mix, stream.format.rate);
        }
        shared.meter.report(loudest);
        state.overload.report(loudest);
        if let Some(kept) = shared.rewind.try_lock()
            && let Some(rewind) = kept.as_ref()
        {
            rewind.push(mix, stream.format.rate);
        }

        format::encode_from_stereo(&stream.format, mix, data);
        stream.render.ReleaseBuffer(frames as u32, 0)?;
        // What the device holds now and what the guard holds back: the
        // delay this output adds.
        let held = padding as usize + frames + state.guard.delay_frames();
        shared.health.set_latency(held as f32 / stream.format.rate as f32 * 1000.0);
        shared.health.flowing();
        Ok(dry)
    }
}
