//! One attached cable: answers the host's USB requests and moves audio from
//! the playback endpoint to the capture endpoint in step with a frame clock.
//!
//! A real USB device completes one isochronous packet per bus frame (1 ms;
//! at high speed, per 125 µs microframe).
//! The class driver derives the audio clock from when those completions
//! arrive, so the emulation has to pace them in real time: answer too early
//! and the stream runs fast, too late and it stutters. Both endpoints are
//! paced by the *same* clock, so the two sides of a cable can never drift
//! apart.

use std::collections::VecDeque;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    AVRT_PRIORITY_HIGH, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, CreateEventW, CreateWaitableTimerExW, INFINITE,
    SetEvent, SetWaitableTimer, WaitForMultipleObjects,
};
use windows::core::{PCWSTR, w};

use crate::uac1::{self, CableSpec, EP_CAPTURE, EP_PLAYBACK, IF_CAPTURE, IF_PLAYBACK};
use crate::uac2;
use crate::usbip::{self, Command, DIR_IN, DIR_OUT, ECONNRESET, EPIPE, IsoPacket, Submit};

/// Little-endian signed PCM of 2 or 3 bytes a sample to floats.
fn decode(wire: &[u8], sample_bytes: usize, samples: &mut Vec<f32>) {
    samples.clear();
    decode_more(wire, sample_bytes, samples);
}

/// The same, added to what `samples` holds.
fn decode_more(wire: &[u8], sample_bytes: usize, samples: &mut Vec<f32>) {
    if sample_bytes == 2 {
        samples.extend(wire.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0));
    } else {
        // Sign-extend 24 bits through the top byte of an `i32`.
        samples.extend(wire.chunks_exact(3).map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0));
    }
}

/// Floats back to little-endian signed PCM, clipping what does not fit.
fn encode(samples: &[f32], sample_bytes: usize, wire: &mut Vec<u8>) {
    wire.clear();
    if sample_bytes == 2 {
        for sample in samples {
            let value = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            wire.extend_from_slice(&value.to_le_bytes());
        }
    } else {
        for sample in samples {
            let value = (sample * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            wire.extend_from_slice(&value.to_le_bytes()[..3]);
        }
    }
}

/// Counts packet slots: USB frames (milliseconds) at full speed,
/// microframes (125 µs) at high speed.
///
/// Frame numbers are milliseconds since boot, taken from the system's
/// interrupt time. That is the clock the USB/IP host controller driver
/// answers "what frame is it" with, and class drivers compare the two, so
/// they have to share an origin. A slot number is the frame number times the
/// slots per frame, plus the slot within the frame.
struct FrameClock {
    origin: Instant,
    base: i64,
    /// Length of a slot, in nanoseconds.
    slot_ns: u64,
    /// Slots per frame (millisecond).
    per_frame: i64,
}

impl FrameClock {
    fn new(per_frame: u32) -> Self {
        let slot_ns = 1_000_000 / per_frame as u64;
        Self { origin: Instant::now(), base: interrupt_time_100ns() / (slot_ns as i64 / 100), slot_ns, per_frame: per_frame as i64 }
    }

    /// The slot that is in progress right now.
    fn now(&self) -> i64 {
        self.base + (self.origin.elapsed().as_nanos() / self.slot_ns as u128) as i64
    }

    /// When `slot` begins.
    fn start_of(&self, slot: i64) -> Instant {
        self.origin + Duration::from_nanos((slot - self.base).max(0) as u64 * self.slot_ns)
    }

    /// The first slot of the frame after the one in progress: where
    /// transfers on an idle endpoint start. High-speed transfers cover whole
    /// frames, so they start on a frame boundary.
    fn next_frame_start(&self) -> i64 {
        (self.now().div_euclid(self.per_frame) + 1) * self.per_frame
    }

    /// The frame number a slot lies in, as reported to the host.
    fn frame_of(&self, slot: i64) -> i32 {
        slot.div_euclid(self.per_frame) as i32
    }
}

/// Time since boot in 100 ns units, as the kernel's `KeQueryInterruptTime`
/// counts.
fn interrupt_time_100ns() -> i64 {
    // `InterruptTime` in the page every process has mapped at this fixed
    // address (KUSER_SHARED_DATA). The layout has been stable since NT 4.
    const INTERRUPT_TIME: *const u32 = 0x7FFE_0008 as *const u32;
    loop {
        // Low, high, and a second copy of high that is written last; equal
        // highs mean the pair was not torn by a concurrent update.
        let (low, high, check) = unsafe {
            (
                std::ptr::read_volatile(INTERRUPT_TIME),
                std::ptr::read_volatile(INTERRUPT_TIME.add(1)),
                std::ptr::read_volatile(INTERRUPT_TIME.add(2)),
            )
        };
        if high == check {
            return (((high as u64) << 32) | low as u64) as i64;
        }
        std::hint::spin_loop();
    }
}

/// Puts the current thread in the multimedia scheduler's "Pro Audio" class
/// for as long as the guard lives. A cable's timing is the audio clock of
/// every program using it: a thread at normal priority waits its turn
/// behind a busy compiler, and the stream glitches. Without the scheduler
/// service (it can be disabled) the thread just keeps its priority.
struct ProAudioPriority(HANDLE);

impl ProAudioPriority {
    fn enter() -> Option<Self> {
        let mut task_index = 0u32;
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index) } {
            Ok(handle) => {
                // High within the task: busy programs come after the cable.
                unsafe {
                    let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH);
                }
                Some(Self(handle))
            }
            Err(error) => {
                log::warn!("cable thread runs at normal priority: {error}");
                None
            }
        }
    }
}

impl Drop for ProAudioPriority {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// Sleeps until a deadline with sub-millisecond accuracy, or until woken.
struct Waiter {
    timer: HANDLE,
    event: HANDLE,
}

unsafe impl Send for Waiter {}
unsafe impl Sync for Waiter {}

impl Waiter {
    fn new() -> windows::core::Result<Self> {
        const HIGH_RESOLUTION: u32 = 0x2;
        const TIMER_ALL_ACCESS: u32 = 0x1F_0003;
        unsafe {
            // High-resolution timers are precise without raising the global
            // timer frequency, which would cost battery system-wide. Older
            // Windows 10 builds lack them; fall back to an ordinary timer.
            let timer = CreateWaitableTimerExW(None, PCWSTR::null(), HIGH_RESOLUTION, TIMER_ALL_ACCESS)
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS))?;
            let event = CreateEventW(None, false, false, PCWSTR::null())?;
            Ok(Self { timer, event })
        }
    }

    fn wake(&self) {
        unsafe {
            let _ = SetEvent(self.event);
        }
    }

    /// Wait for `deadline` (or forever if `None`); returns early when woken.
    fn wait(&self, deadline: Option<Instant>) {
        unsafe {
            match deadline {
                None => {
                    WaitForMultipleObjects(&[self.event], false, INFINITE);
                }
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return;
                    }
                    // Negative means relative, in 100 ns units.
                    let due = -((remaining.as_nanos() / 100).max(1) as i64);
                    if SetWaitableTimer(self.timer, &due, 0, None, None, false).is_err() {
                        std::thread::sleep(remaining);
                        return;
                    }
                    WaitForMultipleObjects(&[self.event, self.timer], false, INFINITE);
                }
            }
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.timer);
            let _ = CloseHandle(self.event);
        }
    }
}

/// An isochronous transfer waiting for its slots to come round.
struct IsoUrb {
    seqnum: u32,
    devid: u32,
    /// Slot of the first packet.
    first_slot: i64,
    /// Packets already transferred.
    done: usize,
    packets: Vec<IsoPacket>,
    /// Playback: audio from the host. Capture: audio collected for the host.
    data: Vec<u8>,
    /// Playback: the cable's effect has yet to work on the audio.
    raw: bool,
}

impl IsoUrb {
    fn next_slot(&self) -> i64 {
        self.first_slot + self.done as i64
    }
}

#[derive(Default)]
struct Endpoint {
    queue: VecDeque<IsoUrb>,
    /// First slot not yet claimed by a queued transfer.
    next_free: i64,
}

/// Something that works on the audio passing through a cable.
pub trait Insert: Send {
    /// Whether there is anything to do right now. While there is not, the
    /// audio passes through bit for bit and nothing is computed.
    fn is_active(&self) -> bool;
    /// Process interleaved stereo samples in place, at the cable's rate.
    fn process(&mut self, stereo: &mut [f32]);
}

/// Makes the insert of a cable each time the cable is plugged in, given the
/// cable's sample rate.
pub type InsertFactory = Arc<dyn Fn(u32) -> Box<dyn Insert> + Send + Sync>;

/// Told, from the cable's own thread, whenever a program starts (`true`) or
/// stops (`false`) recording from the cable. Must return quickly.
pub type RecordingWatch = Arc<dyn Fn(bool) + Send + Sync>;

/// Told, from a cable's own thread, whenever Windows starts (`true`) or
/// stops (`false`) playing into a cable, by the cable's number. Must
/// return quickly.
pub type PlaybackHook = Arc<dyn Fn(u32, bool) + Send + Sync>;

static PLAYBACK_HOOK: std::sync::OnceLock<PlaybackHook> = std::sync::OnceLock::new();

/// Have `hook` told whenever Windows starts or stops playing into any cable
/// (for the log: who plays into a cable is asked of Windows then). Only the
/// first hook given is kept.
pub fn on_playback(hook: PlaybackHook) {
    let _ = PLAYBACK_HOOK.set(hook);
}

/// Something that is given what Windows plays into a cable the moment it
/// arrives, ahead of the cable's recording side (which gets it when it is
/// due, a transfer later, and hands it on through Windows): for a listener
/// inside the program that wants it with no delay it can do without.
/// Called from the cable's own thread; must return quickly.
pub trait Tap: Send + Sync {
    /// Interleaved stereo at the cable's rate, as it was played: before
    /// whatever the cable itself does to the sound on its way through.
    fn sound(&self, stereo: &[f32]);
    /// Windows stopped playing into the cable.
    fn stopped(&self);
}

/// Where in its transfer the audio of a playback packet lies: whole sample
/// frames only, whatever the host sent. None if the packet points outside
/// the transfer.
fn audio_of(spec: &CableSpec, packet: &IsoPacket, transfer: usize) -> Option<Range<usize>> {
    let (from, length) = (packet.offset as usize, packet.length as usize);
    (from + length <= transfer).then(|| from..from + length - length % spec.frame_bytes())
}

/// One playback packet entering the cable. Marks it transferred and gives
/// its audio, or marks it failed if it points outside the transfer.
fn admit<'a>(spec: &CableSpec, packet: &mut IsoPacket, data: &'a [u8]) -> Option<&'a [u8]> {
    let Some(audio) = audio_of(spec, packet, data.len()) else {
        packet.status = -EPIPE;
        return None;
    };
    packet.actual_length = packet.length;
    packet.status = 0;
    Some(&data[audio])
}

/// The processing applied to the audio on its way through a cable, if any,
/// and the working memory for it.
struct Work {
    insert: Option<Box<dyn Insert>>,
    samples: Vec<f32>,
    wire: Vec<u8>,
}

impl Work {
    fn new(insert: Option<Box<dyn Insert>>) -> Self {
        Self { insert, samples: Vec::with_capacity(4096), wire: Vec::with_capacity(16384) }
    }

    /// Process the audio of a playback transfer where it stands, packet by
    /// packet. While the insert is idle it stays as it is, bit for bit.
    fn run(&mut self, spec: &CableSpec, packets: &[IsoPacket], data: &mut [u8]) {
        let Some(insert) = &mut self.insert else { return };
        let sample_bytes = spec.quality.sample_bytes();
        for packet in packets {
            if insert.is_active()
                && let Some(audio) = audio_of(spec, packet, data.len())
            {
                let audio = &mut data[audio];
                decode(audio, sample_bytes, &mut self.samples);
                insert.process(&mut self.samples);
                encode(&self.samples, sample_bytes, &mut self.wire);
                audio.copy_from_slice(&self.wire);
            }
        }
    }
}

/// Playback audio on its way to the recording side in prompt mode (see
/// [`CableSpec::prompt`]).
///
/// Windows sends each playback transfer about one transfer (10 ms) before
/// it is due to be played. Normally its audio enters the cable when it is
/// due; in prompt mode it is used as soon as it is here: the recording
/// packet of slot `c` carries the playback packet of slot `c + advance`.
///
/// Every packet is kept with the slot it belongs to, so the pairing never
/// drifts. A playback transfer that arrives too late costs silence for the
/// packets it should have filled, nothing more: what arrives afterwards
/// lands in the same place it always would have, and audio whose moment
/// has passed is dropped rather than queued up as extra delay.
///
/// Each such gap also takes [`CUSHION_STEP_MS`] off `advance` for the rest
/// of the session: a system busy enough to be late once is likely to be
/// late again, so the cable trades a little of its speed for reserve.
struct Early {
    /// `(slot, bytes)` of each packet in `audio`, oldest first.
    packets: VecDeque<(i64, usize)>,
    audio: VecDeque<u8>,
    /// How many slots early playback audio reaches the recording side.
    advance: i64,
    /// Audio has reached the recording side since playback (re)started; a
    /// packet missing from now on is a gap rather than silence.
    flowing: bool,
    /// Recording packets are being filled with silence for want of audio.
    starved: bool,
}

/// How far ahead of its nominal moment prompt mode uses playback audio: a
/// little less than the one transfer (10 ms) Windows sends it in advance.
const PROMPT_ADVANCE_MS: i64 = 8;
/// Reserve added after each gap in prompt mode.
const CUSHION_STEP_MS: i64 = 2;

impl Early {
    fn new(packets_per_ms: i64) -> Self {
        Self {
            packets: VecDeque::new(),
            audio: VecDeque::new(),
            advance: PROMPT_ADVANCE_MS * packets_per_ms,
            flowing: false,
            starved: false,
        }
    }

    /// Playback stopped or was reconfigured: forget its audio, keep the
    /// cushion learnt so far.
    fn clear(&mut self) {
        self.packets.clear();
        self.audio.clear();
        self.flowing = false;
        self.starved = false;
    }

    fn put(&mut self, slot: i64, audio: impl IntoIterator<Item = u8>) {
        let before = self.audio.len();
        self.audio.extend(audio);
        self.packets.push_back((slot, self.audio.len() - before));
    }

    /// Forget audio meant for slots before `slot`.
    fn drop_before(&mut self, slot: i64) {
        while let Some(&(at, length)) = self.packets.front()
            && at < slot
        {
            self.packets.pop_front();
            self.audio.drain(..length);
        }
    }

    /// Append the recording packet of `slot`, `wanted` bytes, to `out`.
    /// Returns true when it ends a gap: audio flows again after packets
    /// went without. A stream that simply stopped does not count.
    fn take(&mut self, slot: i64, wanted: usize, out: &mut Vec<u8>, packets_per_ms: i64) -> bool {
        let ended_gap = self.starved && self.has(slot + self.advance);
        if ended_gap {
            // Grow the cushion. The audio this steps back over was used or
            // dropped already, so the gap just lasts a little longer; the
            // pairing stays exact. That extra silence is the cushion being
            // laid, not another gap.
            self.advance = (self.advance - CUSHION_STEP_MS * packets_per_ms).max(0);
            self.starved = false;
            self.flowing = false;
        }
        let source = slot + self.advance;
        self.drop_before(source);
        match self.packets.front() {
            Some(&(at, length)) if at == source => {
                self.packets.pop_front();
                let used = length.min(wanted);
                out.extend(self.audio.drain(..used));
                self.audio.drain(..length - used);
                out.resize(out.len() + wanted - used, 0);
                self.flowing = true;
            }
            _ => {
                // Nothing playing, or playback is late: silence.
                out.resize(out.len() + wanted, 0);
                self.starved = self.flowing;
            }
        }
        ended_gap
    }

    /// Whether the audio of `slot` is here (dropping anything older).
    fn has(&mut self, slot: i64) -> bool {
        self.drop_before(slot);
        self.packets.front().is_some_and(|&(at, _)| at == slot)
    }
}

struct State {
    playback: Endpoint,
    capture: Endpoint,
    /// Audio in flight inside the cable, in wire format.
    ring: VecDeque<u8>,
    /// The same in prompt mode.
    early: Early,
    configuration: u8,
    playback_alt: u8,
    capture_alt: u8,
}

/// Audio kept while nobody is recording, so a recorder that starts gets
/// current sound rather than a backlog.
const IDLE_KEEP_MS: usize = 2;
/// Upper bound on audio in flight; beyond it the oldest is dropped.
const MAX_KEEP_MS: usize = 60;

pub(crate) struct Session {
    spec: CableSpec,
    clock: FrameClock,
    state: Mutex<State>,
    /// Used by one thread only: the clock's, or in prompt mode the one that
    /// takes in the transfers.
    work: Mutex<Work>,
    writer: Mutex<TcpStream>,
    waiter: Waiter,
    stop: AtomicBool,
    /// LineMix itself asked the driver to unplug the cable (see
    /// `CableHost::expect_unplug`): the connection closing is no failure.
    unplug_asked: AtomicBool,
    /// Gaps in prompt mode: spans the recording side had to fill with
    /// silence because playback audio came too late.
    gaps: AtomicU32,
    /// Told when recording starts or stops. Held while it is told, so that
    /// what it is told comes in the order it happened.
    watch: Mutex<Option<RecordingWatch>>,
    /// Given the playback audio as it arrives, and working memory for it.
    tap: Option<Arc<dyn Tap>>,
    tapped: Mutex<Vec<f32>>,
}

impl Session {
    pub(crate) fn new(
        spec: CableSpec,
        stream: &TcpStream,
        insert: Option<Box<dyn Insert>>,
        watch: Option<RecordingWatch>,
        tap: Option<Arc<dyn Tap>>,
    ) -> std::io::Result<Arc<Self>> {
        let packets_per_ms = spec.quality.packets_per_ms();
        Ok(Arc::new(Self {
            clock: FrameClock::new(packets_per_ms),
            spec,
            state: Mutex::new(State {
                playback: Endpoint::default(),
                capture: Endpoint::default(),
                ring: VecDeque::new(),
                early: Early::new(packets_per_ms as i64),
                configuration: 0,
                playback_alt: 0,
                capture_alt: 0,
            }),
            work: Mutex::new(Work::new(insert)),
            writer: Mutex::new(stream.try_clone()?),
            waiter: Waiter::new().map_err(std::io::Error::other)?,
            stop: AtomicBool::new(false),
            unplug_asked: AtomicBool::new(false),
            gaps: AtomicU32::new(0),
            watch: Mutex::new(watch),
            tap,
            tapped: Mutex::new(Vec::with_capacity(4096)),
        }))
    }

    /// Tell the watch that recording started or stopped.
    fn recording(&self, on: bool) {
        log::info!("cable {}: {}", self.spec.id, if on { "a program records from it" } else { "nothing records from it" });
        if let Some(watch) = &*self.watch.lock() {
            watch(on);
        }
    }

    /// Give the cable another watch, told at once whether a program records
    /// from the cable now; or none.
    pub(crate) fn set_watch(&self, watch: Option<RecordingWatch>) {
        let mut held = self.watch.lock();
        *held = watch;
        if let Some(watch) = &*held {
            watch(self.is_recorded());
        }
    }

    /// Whether a program records from the cable now.
    pub(crate) fn is_recorded(&self) -> bool {
        self.state.lock().capture_alt == 1
    }

    /// How many gaps prompt mode has had so far (see [`Early`]).
    pub(crate) fn gaps(&self) -> u32 {
        self.gaps.load(Ordering::Relaxed)
    }

    /// LineMix is about to have the driver unplug the cable: the connection
    /// closing then is expected.
    pub(crate) fn expect_unplug(&self) {
        self.unplug_asked.store(true, Ordering::Release);
    }

    /// Unplug: closing the connection makes the host remove the device.
    pub(crate) fn disconnect(&self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.writer.lock().shutdown(Shutdown::Both);
        self.waiter.wake();
    }

    fn send(&self, bytes: &[u8]) {
        if let Err(error) = self.writer.lock().write_all(bytes)
            && !self.stop.swap(true, Ordering::AcqRel)
        {
            log::warn!("cable {}: could not answer the driver: {error}", self.spec.id);
        }
    }

    /// Serve the host until it disconnects. Blocks the calling thread.
    pub(crate) fn run(self: &Arc<Self>, mut stream: TcpStream) {
        // This thread takes in the transfers: playback audio that arrives
        // late is audio the recording side may have to do without. (In
        // prompt mode it also runs the insert.) Listing devices and the
        // import before this stay at normal priority.
        let _priority = ProAudioPriority::enter();
        let pacer = {
            let session = self.clone();
            std::thread::Builder::new().name("linemix-cable-clock".into()).spawn(move || session.pace())
        };
        while !self.stop.load(Ordering::Acquire) {
            match usbip::read_command(&mut stream) {
                Ok(Command::Submit(submit)) => self.submit(submit),
                Ok(Command::Unlink { seqnum, devid, target }) => self.unlink(seqnum, devid, target),
                Err(error) => {
                    // Why the cable went, for the log: the driver let go of
                    // it (Windows took the device away, or found it too slow
                    // to answer), or the connection broke.
                    if self.unplug_asked.load(Ordering::Acquire) {
                        log::info!("cable {}: unplugged, as asked", self.spec.id);
                    } else if !self.stop.load(Ordering::Acquire) {
                        log::warn!("cable {}: the driver closed the connection: {error}", self.spec.id);
                    }
                    break;
                }
            }
        }
        self.disconnect();
        if let Ok(pacer) = pacer {
            let _ = pacer.join();
        }
        // Unplugged: nothing plays into it any more.
        if let Some(tap) = &self.tap {
            tap.stopped();
        }
    }

    /// Hand the audio of a playback transfer to the tap.
    fn tap(&self, tap: &dyn Tap, packets: &[IsoPacket], data: &[u8]) {
        let sample_bytes = self.spec.quality.sample_bytes();
        let mut samples = self.tapped.lock();
        samples.clear();
        for packet in packets {
            let Some(audio) = audio_of(&self.spec, packet, data.len()) else { continue };
            decode_more(&data[audio], sample_bytes, &mut samples);
        }
        if !samples.is_empty() {
            tap.sound(&samples);
        }
    }

    fn submit(&self, submit: Submit) {
        let endpoint = submit.endpoint as u8;
        if endpoint == 0 {
            let reply = match self.control(&submit) {
                Ok(data) => {
                    let length = if submit.direction == DIR_IN { data.len() } else { submit.buffer_length };
                    usbip::submit_reply(submit.seqnum, submit.devid, submit.direction, 0, 0, length, 0, &data, &[])
                }
                // A stall: the standard way of saying "not supported".
                Err(()) => usbip::submit_reply(submit.seqnum, submit.devid, submit.direction, 0, -EPIPE, 0, 0, &[], &[]),
            };
            self.send(&reply);
            return;
        }

        let is_playback = endpoint == EP_PLAYBACK && submit.direction == DIR_OUT;
        let is_capture = endpoint == EP_CAPTURE && submit.direction == DIR_IN;
        if submit.packets.is_empty() || !(is_playback || is_capture) {
            let reply = usbip::submit_reply(
                submit.seqnum,
                submit.devid,
                submit.direction,
                submit.endpoint,
                -EPIPE,
                0,
                0,
                &[],
                &[],
            );
            self.send(&reply);
            return;
        }

        // "As soon as possible": right after what is already queued, or at
        // the start of the next frame if the endpoint was idle. Counted from
        // when the transfer came, not from when the state is free.
        let earliest = self.clock.next_frame_start();
        let mut state = self.state.lock();
        let queue = if is_playback { &mut state.playback } else { &mut state.capture };
        let late = earliest - queue.next_free;
        let first_slot = if is_playback && self.spec.prompt && late > 0 && late <= submit.packets.len() as i64 {
            // Prompt mode: a playback transfer that comes a little late
            // still belongs where it was meant to go. Its overdue packets
            // pass at once (their audio is too late and is dropped), and
            // the rest of the stream stays where it was instead of all of
            // it moving later for good.
            queue.next_free
        } else {
            queue.next_free.max(earliest)
        };
        queue.next_free = first_slot + submit.packets.len() as i64;
        let mut data = if is_playback { submit.data } else { Vec::with_capacity(submit.buffer_length) };
        let mut packets = submit.packets;
        if is_playback && let Some(tap) = &self.tap {
            self.tap(&**tap, &packets, &data);
        }
        if is_playback && self.spec.prompt {
            // Prompt mode: the audio is ready for the recording side now.
            // (Which needs it next, and waits while an effect works on it.)
            self.work.lock().run(&self.spec, &packets, &mut data);
            for (index, packet) in packets.iter_mut().enumerate() {
                if let Some(audio) = admit(&self.spec, packet, &data) {
                    state.early.put(first_slot + index as i64, audio.iter().copied());
                }
            }
        }
        let queue = if is_playback { &mut state.playback } else { &mut state.capture };
        let raw = is_playback && !self.spec.prompt;
        queue.queue.push_back(IsoUrb { seqnum: submit.seqnum, devid: submit.devid, first_slot, done: 0, packets, data, raw });
        drop(state);
        self.waiter.wake();
    }

    fn unlink(&self, seqnum: u32, devid: u32, target: u32) {
        let mut state = self.state.lock();
        let mut cancelled = false;
        let State { playback, capture, .. } = &mut *state;
        for endpoint in [playback, capture] {
            if let Some(index) = endpoint.queue.iter().position(|urb| urb.seqnum == target) {
                endpoint.queue.remove(index);
                cancelled = true;
                if endpoint.queue.is_empty() {
                    endpoint.next_free = 0;
                }
            }
        }
        drop(state);
        self.send(&usbip::unlink_reply(seqnum, devid, if cancelled { -ECONNRESET } else { 0 }));
    }

    /// Handle a request on the control endpoint. `Err` stalls it.
    fn control(&self, submit: &Submit) -> Result<Vec<u8>, ()> {
        let setup = submit.setup;
        let (request_type, request) = (setup[0], setup[1]);
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let limited = |mut data: Vec<u8>| {
            data.truncate(length);
            data
        };

        let uac2 = self.spec.quality.is_uac2();
        match (request_type, request) {
            // GET_DESCRIPTOR
            (0x80, 0x06) => match ((value >> 8) as u8, uac2) {
                (0x01, false) => Ok(limited(uac1::device_descriptor().to_vec())),
                (0x02, false) => Ok(limited(uac1::configuration_descriptor(&self.spec))),
                (0x01, true) => Ok(limited(uac2::device_descriptor().to_vec())),
                (0x02, true) => Ok(limited(uac2::configuration_descriptor(&self.spec))),
                // Only a high-speed device has a qualifier.
                (0x06, true) => Ok(limited(uac2::device_qualifier().to_vec())),
                (0x03, _) => uac1::string_descriptor(&self.spec, value as u8).map(limited).ok_or(()),
                _ => Err(()),
            },
            // UAC2 class requests to the audio control interface. The UAC1
            // device declares no controls and refuses them all.
            (0xA1 | 0x21, _) if uac2 => {
                uac2::class_request(&self.spec, request_type, request, value, index, &submit.data).map(limited).ok_or(())
            }
            // GET_STATUS: device (self powered), interface, endpoint.
            (0x80, 0x00) => Ok(limited(vec![1, 0])),
            (0x81, 0x00) | (0x82, 0x00) => Ok(limited(vec![0, 0])),
            // GET_CONFIGURATION / SET_CONFIGURATION
            (0x80, 0x08) => Ok(limited(vec![self.state.lock().configuration])),
            (0x00, 0x09) => {
                if value > 1 {
                    return Err(());
                }
                let mut state = self.state.lock();
                state.configuration = value as u8;
                let was_playing = std::mem::take(&mut state.playback_alt) == 1;
                let was_recording = std::mem::take(&mut state.capture_alt) == 1;
                state.ring.clear();
                state.early.clear();
                drop(state);
                if was_playing && let Some(tap) = &self.tap {
                    tap.stopped();
                }
                if was_recording {
                    self.recording(false);
                }
                Ok(Vec::new())
            }
            // GET_INTERFACE / SET_INTERFACE
            (0x81, 0x0A) => {
                let state = self.state.lock();
                match index as u8 {
                    IF_PLAYBACK => Ok(limited(vec![state.playback_alt])),
                    IF_CAPTURE => Ok(limited(vec![state.capture_alt])),
                    uac1::IF_CONTROL => Ok(limited(vec![0])),
                    _ => Err(()),
                }
            }
            (0x01, 0x0B) => {
                let mut state = self.state.lock();
                match (index as u8, value) {
                    (IF_PLAYBACK, 0 | 1) => {
                        if state.playback_alt != value as u8 {
                            log::info!("cable {}: Windows {} playing into it", self.spec.id, if value == 1 { "started" } else { "stopped" });
                            if let Some(hook) = PLAYBACK_HOOK.get() {
                                hook(self.spec.id, value == 1);
                            }
                        }
                        state.playback_alt = value as u8;
                        if value == 0 {
                            // Playback stopped; nothing stale may be heard
                            // when it starts again.
                            state.ring.clear();
                            state.early.clear();
                            if let Some(tap) = &self.tap {
                                tap.stopped();
                            }
                        }
                    }
                    (IF_CAPTURE, 0 | 1) => {
                        // Windows opens the recording side when a program
                        // starts recording from the cable and closes it
                        // when the last one stops.
                        let before = std::mem::replace(&mut state.capture_alt, value as u8);
                        if before != value as u8 {
                            drop(state);
                            self.recording(value == 1);
                        }
                    }
                    (uac1::IF_CONTROL, 0) => {}
                    _ => return Err(()),
                }
                Ok(Vec::new())
            }
            // CLEAR_FEATURE / SET_FEATURE on device or endpoint: nothing to do.
            (0x00 | 0x02, 0x01 | 0x03) => Ok(Vec::new()),
            _ => Err(()),
        }
    }

    /// Put the cable's effect to work on the oldest playback transfer it has
    /// not had yet: as soon as the transfer is here, well ahead of its time,
    /// so that nobody waits for the effect. And with the state free: an
    /// effect may take milliseconds (a neural network does), and what comes
    /// in meanwhile has to be taken in, or it would be late.
    fn work_ahead(&self) {
        let mut state = self.state.lock();
        let Some(urb) = state.playback.queue.iter_mut().find(|urb| urb.raw) else { return };
        let seqnum = urb.seqnum;
        let (packets, mut data) = (std::mem::take(&mut urb.packets), std::mem::take(&mut urb.data));
        drop(state);
        self.work.lock().run(&self.spec, &packets, &mut data);
        // Back where it was, unless the host has withdrawn it meanwhile.
        let mut state = self.state.lock();
        if let Some(urb) = state.playback.queue.iter_mut().find(|urb| urb.raw && urb.seqnum == seqnum) {
            (urb.packets, urb.data, urb.raw) = (packets, data, false);
        }
    }

    /// The frame clock: transfers each packet in its slot and completes
    /// transfers when their last slot has passed.
    fn pace(&self) {
        // This thread decides when every packet is due and answers for it.
        let _priority = ProAudioPriority::enter();
        let frame_bytes = self.spec.frame_bytes();
        // Exactly the sample rate: the same whole number of sample frames
        // in every packet.
        let per_packet = self.spec.packet_bytes();
        let per_ms = self.spec.quality.rate() as usize / 1000 * frame_bytes;
        let idle_keep = IDLE_KEEP_MS * per_ms;
        let max_keep = MAX_KEEP_MS * per_ms;
        let packets_per_ms = self.spec.quality.packets_per_ms() as i64;
        let mut replies: Vec<Vec<u8>> = Vec::new();

        while !self.stop.load(Ordering::Acquire) {
            self.work_ahead();
            let mut state = self.state.lock();
            // Up to now, or up to what the effect has yet to work on.
            let raw = state.playback.queue.iter().find(|urb| urb.raw).map(|urb| urb.first_slot);
            let current = raw.map_or(self.clock.now(), |slot| slot.min(self.clock.now()));

            // Transfer every packet whose frame is over, oldest frame first;
            // within a frame playback goes before capture, so audio can pass
            // through the cable in the very frame it arrives.
            loop {
                let playback = state.playback.queue.front().map(IsoUrb::next_slot).filter(|f| *f < current);
                let capture = state.capture.queue.front().map(IsoUrb::next_slot).filter(|f| *f < current);
                let take_playback = match (playback, capture) {
                    (Some(p), Some(c)) => p <= c,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => break,
                };
                let State { playback, capture, ring, early, .. } = &mut *state;
                if take_playback {
                    let recording = !capture.queue.is_empty();
                    let urb = playback.queue.front_mut().expect("checked above");
                    // In prompt mode the audio went on its way on arrival.
                    if !self.spec.prompt {
                        let packet = &mut urb.packets[urb.done];
                        if let Some(audio) = admit(&self.spec, packet, &urb.data) {
                            ring.extend(audio);
                        }
                        let keep = if recording { max_keep } else { idle_keep };
                        if ring.len() > keep {
                            ring.drain(..ring.len() - keep);
                        }
                    }
                    urb.done += 1;
                    if urb.done == urb.packets.len() {
                        let urb = playback.queue.pop_front().expect("checked above");
                        let sent: usize = urb.packets.iter().map(|p| p.actual_length as usize).sum();
                        replies.push(usbip::submit_reply(
                            urb.seqnum,
                            urb.devid,
                            DIR_OUT,
                            EP_PLAYBACK as u32,
                            0,
                            sent,
                            self.clock.frame_of(urb.first_slot),
                            &[],
                            &urb.packets,
                        ));
                    }
                } else {
                    let urb = capture.queue.front_mut().expect("checked above");
                    let packet = &mut urb.packets[urb.done];
                    let wanted = per_packet.min(packet.length as usize);
                    if self.spec.prompt {
                        let slot = urb.first_slot + urb.done as i64;
                        if early.take(slot, wanted, &mut urb.data, packets_per_ms) {
                            let gaps = self.gaps.fetch_add(1, Ordering::Relaxed) + 1;
                            log::warn!(
                                "cable {}: playback came late, {gaps} gap(s) so far; now {} ms ahead",
                                self.spec.id,
                                early.advance / packets_per_ms
                            );
                        }
                    } else {
                        let available = ring.len().min(wanted);
                        urb.data.extend(ring.drain(..available));
                        // Nothing playing: the cable carries silence.
                        urb.data.resize(urb.data.len() + wanted - available, 0);
                    }
                    packet.actual_length = wanted as u32;
                    packet.status = 0;
                    urb.done += 1;
                    if urb.done == urb.packets.len() {
                        let urb = capture.queue.pop_front().expect("checked above");
                        replies.push(usbip::submit_reply(
                            urb.seqnum,
                            urb.devid,
                            DIR_IN,
                            EP_CAPTURE as u32,
                            0,
                            urb.data.len(),
                            self.clock.frame_of(urb.first_slot),
                            &urb.data,
                            &urb.packets,
                        ));
                    }
                }
            }

            // Prompt mode with nobody recording: audio meant for a moment a
            // recorder can no longer reach is of no use. With a recorder
            // running, `Early::take` does this itself.
            if self.spec.prompt && state.capture.queue.is_empty() {
                let early = &mut state.early;
                early.drop_before(current + 1 + early.advance);
                if early.audio.len() > max_keep {
                    early.clear();
                }
            }

            // Sleep until the earliest queued transfer has run its course
            // (once per transfer, not once per frame). With nothing queued
            // the cable is idle and this thread does not run at all.
            let deadline = [&state.playback, &state.capture]
                .into_iter()
                .filter_map(|endpoint| endpoint.queue.front().map(|urb| urb.first_slot + urb.packets.len() as i64))
                .min()
                .map(|end| self.clock.start_of(end));
            drop(state);
            for reply in replies.drain(..) {
                self.send(&reply);
            }
            if raw.is_none() {
                self.waiter.wait(deadline);
            }
        }
    }
}
