//! Lets the user hear the sounds of the soundboards on the listening device:
//! the sounds alone, not the line they are mixed into, which carries the
//! user's own voice as well.
//!
//! The sounds are played here a second time, by the same rules as in the
//! line (`crate::fx::soundboard`), on a thread and a device of their own: so
//! they are heard whatever the line is doing, even one connected to nothing,
//! and as they are, without the effects of the line. The device is opened
//! with the first sound and let go of a few seconds after the last.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};

use super::{ComGuard, Event, ProAudioPriority, devices, format, render, wait_audio_or_stop};
use crate::dsp::{CHANNELS, Guard};
use crate::fx::{Effect, PadAction, PadHearers, PadPlaying, Processor, SoundboardSpec, SoundboardUnit};

/// How long the device stays open after the last sound.
const KEEP_OPEN: Duration = Duration::from_secs(5);
/// The rate the sounds are read at while the device cannot say its own.
const USUAL_RATE: u32 = 48_000;

/// Which soundboard: the chain it is in and its slot there.
pub type BoardId = (u64, u64);

/// What is heard, and where.
#[derive(Clone, Debug, Default, PartialEq)]
struct Setup {
    /// The render endpoint; `None` is the one Windows plays on.
    endpoint: Option<String>,
    gain: f32,
    boards: Vec<(BoardId, SoundboardSpec)>,
}

enum Order {
    Set(Setup),
    Act(BoardId, u64, PadAction),
}

/// What passes between the window and the thread.
struct Shared {
    orders: Mutex<Vec<Order>>,
    wake: Event,
    /// What is playing, with the board it is on.
    playing: Mutex<Vec<(BoardId, PadPlaying)>>,
    closed: AtomicBool,
}

/// The user's own hearing of the soundboards. Cheap to make: the thread
/// starts once there is a board to be heard.
#[derive(Default)]
pub struct PadMonitor {
    shared: Option<Arc<Shared>>,
    setup: Setup,
}

impl PadMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// The boards the user hears, on `endpoint` (`None`: the Windows default
    /// output), at linear `gain`. One no longer among them falls silent.
    /// Returns at once; cheap to call with nothing changed.
    pub fn set(&mut self, endpoint: Option<&str>, gain: f32, boards: Vec<(BoardId, SoundboardSpec)>) {
        let setup = Setup { endpoint: endpoint.map(str::to_owned), gain, boards };
        if setup == self.setup {
            return;
        }
        if self.shared.is_none() && !setup.boards.is_empty() {
            self.shared = start();
        }
        if let Some(shared) = &self.shared {
            shared.orders.lock().push(Order::Set(setup.clone()));
            shared.wake.set();
        }
        self.setup = setup;
    }

    /// Whether `board` is among those heard.
    pub fn hears(&self, board: BoardId) -> bool {
        self.shared.is_some() && self.setup.boards.iter().any(|(id, _)| *id == board)
    }

    /// Do `action` with sound `pad` of `board`.
    pub fn act(&self, board: BoardId, pad: u64, action: PadAction) {
        let Some(shared) = self.shared.as_ref().filter(|_| self.hears(board)) else { return };
        // Told as done already: opening a device takes a moment, and a click
        // made in it has to find the sound the one before started.
        let mut orders = shared.orders.lock();
        let mut playing = shared.playing.lock();
        let of_pad = |entry: &(BoardId, PadPlaying)| entry.0 == board && entry.1.pad == pad;
        match action {
            PadAction::Stop => playing.retain(|entry| !of_pad(entry)),
            PadAction::StopAll => playing.retain(|entry| entry.0 != board),
            PadAction::Start | PadAction::StartAt(_) => {
                playing.retain(|entry| !of_pad(entry));
                let progress = if let PadAction::StartAt(from) = action { f32::from(from) / f32::from(u16::MAX) } else { 0.0 };
                playing.push((board, PadPlaying { slot: board.1, pad, progress, paused: false }));
            }
            PadAction::Pause | PadAction::Resume => {
                playing.iter_mut().filter(|entry| of_pad(entry)).for_each(|entry| entry.1.paused = action == PadAction::Pause);
            }
            // Known once it is played: one played while held or once more on
            // top is told of beside what is there.
            PadAction::Press if !playing.iter().any(of_pad) => {
                playing.push((board, PadPlaying { slot: board.1, pad, progress: 0.0, paused: false }));
            }
            PadAction::Press | PadAction::Release | PadAction::StartOver => {}
        }
        orders.push(Order::Act(board, pad, action));
        drop(playing);
        drop(orders);
        shared.wake.set();
    }

    /// What `board` is playing to the user: sound, how far through (0 to 1),
    /// whether paused.
    pub fn playing(&self, board: BoardId) -> Vec<(u64, f32, bool)> {
        let Some(shared) = &self.shared else { return Vec::new() };
        shared.playing.lock().iter().filter(|(id, _)| *id == board).map(|(_, p)| (p.pad, p.progress, p.paused)).collect()
    }
}

impl Drop for PadMonitor {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            shared.closed.store(true, Ordering::Release);
            shared.wake.set();
        }
    }
}

fn start() -> Option<Arc<Shared>> {
    let wake = Event::new().map_err(|error| log::warn!("hearing the soundboards: {}", error.message())).ok()?;
    let shared = Arc::new(Shared { orders: Mutex::default(), wake, playing: Mutex::default(), closed: AtomicBool::new(false) });
    let thread = std::thread::Builder::new().name("linemix-pads".into()).spawn({
        let shared = shared.clone();
        move || run(&shared)
    });
    match thread {
        Ok(_) => Some(shared),
        Err(error) => {
            log::warn!("hearing the soundboards: no thread: {error}");
            None
        }
    }
}

struct Board {
    id: BoardId,
    unit: SoundboardUnit,
    /// No longer heard: here until what it plays has faded out.
    leaving: bool,
}

/// The boards heard, played into one: everything but the device.
struct Desk {
    rate: u32,
    boards: Vec<Board>,
    gain: f32,
    /// The gain the last block ended with, to go on from without a step.
    gain_now: f32,
    guard: Guard,
}

impl Desk {
    fn new(rate: u32) -> Self {
        Self { rate, boards: Vec::new(), gain: 1.0, gain_now: 1.0, guard: Guard::new(rate) }
    }

    fn set(&mut self, gain: f32, boards: &[(BoardId, SoundboardSpec)]) {
        self.gain = gain;
        for board in &mut self.boards {
            if !board.leaving && !boards.iter().any(|(id, _)| *id == board.id) {
                board.leaving = true;
                board.unit.event(0, PadAction::StopAll);
            }
        }
        for (id, spec) in boards {
            // Heard here whoever else hears it, and as it is.
            let spec = SoundboardSpec { hearers: PadHearers::Everyone, through_effects: false, ..spec.clone() };
            let index = match self.boards.iter().position(|board| board.id == *id) {
                Some(index) => index,
                None => {
                    self.boards.push(Board { id: *id, unit: SoundboardUnit::new(self.rate), leaving: false });
                    self.boards.len() - 1
                }
            };
            self.boards[index].leaving = false;
            self.boards[index].unit.apply(&Effect::Soundboard(spec));
        }
        self.let_go();
    }

    fn act(&mut self, id: BoardId, pad: u64, action: PadAction) {
        if let Some(board) = self.boards.iter_mut().find(|board| board.id == id && !board.leaving) {
            board.unit.event(pad, action);
        }
    }

    /// The same boards at another `rate`, with what they play going on
    /// where it is (once its file is read at that rate).
    fn change_rate(&mut self, rate: u32, gain: f32, boards: &[(BoardId, SoundboardSpec)]) {
        let mut playing = Vec::new();
        self.tell(&mut playing);
        *self = Desk { gain_now: gain, ..Desk::new(rate) };
        self.set(gain, boards);
        for (board, sound) in playing {
            self.act(board, sound.pad, PadAction::StartAt((sound.progress.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16));
            if sound.paused {
                self.act(board, sound.pad, PadAction::Pause);
            }
        }
    }

    fn makes_sound(&self) -> bool {
        self.boards.iter().any(|board| board.unit.makes_sound())
    }

    /// Everything cut off: the device it was heard on is gone.
    fn silence(&mut self) {
        self.boards.iter_mut().for_each(|board| board.unit.clear());
        self.guard.clear();
        self.let_go();
    }

    fn let_go(&mut self) {
        self.boards.retain(|board| !board.leaving || board.unit.makes_sound());
    }

    fn mix(&mut self, stereo: &mut [f32]) {
        stereo.fill(0.0);
        for board in &mut self.boards {
            board.unit.run(stereo);
            board.unit.mix_after(stereo);
        }
        let frames = (stereo.len() / CHANNELS).max(1) as f32;
        let step = (self.gain - self.gain_now) / frames;
        for (index, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
            let gain = self.gain_now + step * (index + 1) as f32;
            frame.iter_mut().for_each(|value| *value *= gain);
        }
        self.gain_now = self.gain;
        self.guard.run(stereo);
        self.let_go();
    }

    fn tell(&mut self, playing: &mut Vec<(BoardId, PadPlaying)>) {
        playing.clear();
        for board in self.boards.iter_mut().filter(|board| !board.leaving) {
            let id = board.id;
            if let Some(sounds) = board.unit.playing(id.1) {
                playing.extend(sounds.iter().map(|sound| (id, *sound)));
            }
        }
    }
}

/// The rate `endpoint` plays at, without opening it.
fn rate_of(endpoint: &str) -> Option<u32> {
    unsafe {
        let device = devices::open_device(endpoint).ok()?;
        let client: windows::Win32::Media::Audio::IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
        let mix = client.GetMixFormat().ok()?;
        let parsed = format::parse(mix);
        CoTaskMemFree(Some(mix as *const _));
        parsed.map(|format| format.rate)
    }
}

struct Open {
    endpoint: String,
    stream: render::Stream,
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = self.stream.client.Stop();
        }
    }
}

fn run(shared: &Shared) {
    let _com = ComGuard::new();
    let _priority = ProAudioPriority::enter();
    let mut setup = Setup::default();
    let mut desk = Desk::new(USUAL_RATE);
    // Where the desk's rate was asked: again when the endpoint changes.
    let mut rated: Option<Option<String>> = None;
    let mut open: Option<Open> = None;
    let mut quiet_since = Instant::now();
    // When a device lost in the middle of a sound was last replaced.
    let mut replaced: Option<Instant> = None;
    let mut mix: Vec<f32> = Vec::new();
    loop {
        match &open {
            Some(open) => {
                let _ = wait_audio_or_stop(&open.stream.event, &shared.wake, 200);
            }
            None => {
                let _ = shared.wake.wait(u32::MAX);
            }
        }
        if shared.closed.load(Ordering::Acquire) {
            return;
        }
        let orders = std::mem::take(&mut *shared.orders.lock());
        for order in orders {
            match order {
                Order::Set(next) => {
                    let mut moved = false;
                    if rated.as_ref() != Some(&next.endpoint) {
                        rated = Some(next.endpoint.clone());
                        let rate = next.endpoint.clone().or_else(devices::default_render_id).as_deref().and_then(rate_of);
                        moved = open.take().is_some();
                        if let Some(rate) = rate.filter(|rate| *rate != desk.rate) {
                            desk.change_rate(rate, next.gain, &next.boards);
                        }
                    }
                    desk.set(next.gain, &next.boards);
                    setup = next;
                    // What was heard on the one device goes on on the other.
                    if moved && desk.makes_sound() {
                        open = open_device(&setup, &mut desk);
                        quiet_since = Instant::now();
                        if open.is_none() {
                            desk.silence();
                        }
                    }
                }
                Order::Act(board, pad, action) => {
                    let begins = matches!(action, PadAction::Press | PadAction::Start | PadAction::StartAt(_) | PadAction::Resume);
                    if begins && open.is_none() {
                        open = open_device(&setup, &mut desk);
                        quiet_since = Instant::now();
                    }
                    if open.is_some() || !begins {
                        desk.act(board, pad, action);
                    }
                }
            }
        }
        if let Some(device) = &open
            && let Err(error) = fill(&device.stream, &mut desk, &mut mix)
        {
            log::info!("hearing the soundboards: the device {} is gone: {}", device.endpoint, error.message());
            open = None;
            // Taken away in the middle of a sound: on where it is heard now,
            // if anywhere, but not over and over.
            if desk.makes_sound() && replaced.is_none_or(|at| at.elapsed() >= KEEP_OPEN) {
                replaced = Some(Instant::now());
                open = open_device(&setup, &mut desk);
            }
            if open.is_none() {
                desk.silence();
            }
        }
        if desk.makes_sound() {
            quiet_since = Instant::now();
        } else if open.is_some() && quiet_since.elapsed() >= KEEP_OPEN {
            open = None;
        }
        // Not over what was told of an order that has come meanwhile.
        let orders = shared.orders.lock();
        if orders.is_empty() {
            desk.tell(&mut shared.playing.lock());
        }
    }
}

/// Open the device the boards are heard on, and bring the desk to its rate.
fn open_device(setup: &Setup, desk: &mut Desk) -> Option<Open> {
    let endpoint = setup.endpoint.clone().or_else(devices::default_render_id).filter(|endpoint| !endpoint.is_empty())?;
    let stream = match unsafe { render::open(&endpoint) } {
        Ok(stream) => stream,
        Err(error) => {
            log::warn!("hearing the soundboards: the device would not open: {error:?}");
            return None;
        }
    };
    if stream.format.rate != desk.rate {
        desk.change_rate(stream.format.rate, setup.gain, &setup.boards);
    }
    desk.guard.clear();
    // Filled before it starts, so that it does not begin with a gap.
    if let Err(error) = fill(&stream, desk, &mut Vec::new()).and_then(|()| unsafe { stream.client.Start() }) {
        log::warn!("hearing the soundboards: the device would not start: {}", error.message());
        return None;
    }
    log::info!("the sounds of the soundboards are heard on {endpoint}: {} Hz", stream.format.rate);
    Some(Open { endpoint, stream })
}

/// Fill what the device has room for.
fn fill(stream: &render::Stream, desk: &mut Desk, mix: &mut Vec<f32>) -> windows::core::Result<()> {
    unsafe {
        let free = stream.buffer_frames.saturating_sub(stream.client.GetCurrentPadding()?);
        if free > 0 {
            let data = stream.render.GetBuffer(free)?;
            mix.resize(free as usize * CHANNELS, 0.0);
            desk.mix(mix);
            format::encode_from_stereo(&stream.format, mix, data);
            stream.render.ReleaseBuffer(free, 0)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::Pad;

    const BOARD: BoardId = (30, 7);

    /// A board with one sound of a steady 0.5, `frames` long, read already.
    fn steady(name: &str, frames: usize) -> (std::path::PathBuf, SoundboardSpec) {
        let path = std::env::temp_dir().join(format!("linemix-monitor-{name}-{}.wav", std::process::id()));
        let data = (frames * 4) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        for value in [1u16, 2] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        for value in [48000u32, 192_000] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        for value in [4u16, 16] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        for _ in 0..frames * 2 {
            wav.extend_from_slice(&16384i16.to_le_bytes());
        }
        std::fs::write(&path, &wav).unwrap();
        let pad = Pad { id: 9, name: "x".into(), path: path.to_string_lossy().into_owned(), ..Pad::default() };
        (path, SoundboardSpec { pads: vec![pad], ..SoundboardSpec::default() })
    }

    /// Blocks out of `desk` until one sounds.
    fn wait_for_sound(desk: &mut Desk) -> Vec<f32> {
        let mut audio = vec![0.0f32; 960];
        for _ in 0..500 {
            desk.mix(&mut audio);
            if audio[900] != 0.0 {
                return audio;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the sound was never heard");
    }

    #[test]
    fn a_board_is_heard_as_it_is_even_one_for_the_user_alone_and_fades_when_let_go() {
        let (path, spec) = steady("desk", 480_000);
        let mut desk = Desk::new(48000);
        // Kept out of the line, or sent through its effects: here it is
        // heard, and plain, all the same.
        let spec = SoundboardSpec { hearers: PadHearers::Me, through_effects: true, ..spec };
        desk.set(0.5, &[(BOARD, spec.clone())]);
        desk.act(BOARD, 9, PadAction::Start);
        wait_for_sound(&mut desk);
        let mut audio = vec![0.0f32; 960];
        desk.mix(&mut audio);
        assert!(audio.iter().all(|value| (*value - 0.25).abs() < 0.001), "{:?}", &audio[..8]);
        let mut told = Vec::new();
        desk.tell(&mut told);
        assert!(told.len() == 1 && told[0].0 == BOARD && told[0].1.pad == 9 && told[0].1.progress > 0.0);
        // Another board's orders do not touch it.
        desk.act((31, 7), 0, PadAction::StopAll);
        assert!(desk.makes_sound());
        // No longer heard: not told of at once, faded, then gone.
        desk.set(0.5, &[]);
        desk.tell(&mut told);
        assert!(told.is_empty());
        let mut last = 0.25;
        for _ in 0..4 {
            desk.mix(&mut audio);
            for frame in audio.chunks_exact(2) {
                assert!((frame[0] - last).abs() < 0.01, "a step from {last} to {}", frame[0]);
                last = frame[0];
            }
        }
        assert_eq!(last, 0.0);
        assert!(desk.boards.is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_sound_goes_on_at_another_rate_and_a_paused_one_is_let_go_of_with_no_device() {
        let (path, spec) = steady("rate", 480_000);
        let boards = [(BOARD, spec)];
        let mut desk = Desk::new(48000);
        desk.set(1.0, &boards);
        desk.act(BOARD, 9, PadAction::Start);
        wait_for_sound(&mut desk);
        let mut told = Vec::new();
        (0..300).for_each(|_| desk.mix(&mut [0.0; 960]));
        desk.tell(&mut told);
        let before = told[0].1.progress;
        assert!(before > 0.25);
        desk.change_rate(44100, 1.0, &boards);
        wait_for_sound(&mut desk);
        desk.tell(&mut told);
        assert!(told.len() == 1 && told[0].1.progress >= before && told[0].1.progress < before + 0.1, "{before} {told:?}");
        // Paused, then the board goes while nothing plays: it is not kept.
        desk.act(BOARD, 9, PadAction::Pause);
        (0..5).for_each(|_| desk.mix(&mut [0.0; 960]));
        assert!(!desk.makes_sound());
        desk.set(1.0, &[]);
        assert!(desk.boards.is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn many_loud_sounds_at_once_stay_below_full_scale() {
        let (path, mut spec) = steady("loud", 480_000);
        spec.volume_db = 12.0;
        let mut desk = Desk::new(48000);
        desk.set(1.0, &[(BOARD, spec)]);
        for _ in 0..8 {
            desk.act(BOARD, 9, PadAction::Start);
        }
        wait_for_sound(&mut desk);
        let mut audio = vec![0.0f32; 960];
        for _ in 0..50 {
            desk.mix(&mut audio);
            assert!(audio.iter().all(|value| value.abs() <= 1.0));
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn what_was_asked_is_told_at_once() {
        // Boards of nothing: no device is opened for them until played.
        let mut monitor = PadMonitor::new();
        monitor.set(Some("no such device"), 1.0, Vec::new());
        assert!(monitor.shared.is_none(), "no thread for nothing");
        monitor.act(BOARD, 9, PadAction::Start);
        assert!(monitor.playing(BOARD).is_empty());
        // The order is held here, as by a thread busy opening a device.
        let shared = Arc::new(Shared { orders: Mutex::default(), wake: Event::new().unwrap(), playing: Mutex::default(), closed: AtomicBool::new(false) });
        monitor.shared = Some(shared);
        monitor.set(Some("no such device"), 1.0, vec![(BOARD, SoundboardSpec::default())]);
        monitor.act(BOARD, 9, PadAction::Start);
        assert_eq!(monitor.playing(BOARD), [(9, 0.0, false)]);
        monitor.act(BOARD, 9, PadAction::Pause);
        assert_eq!(monitor.playing(BOARD), [(9, 0.0, true)]);
        monitor.act(BOARD, 9, PadAction::Resume);
        monitor.act(BOARD, 10, PadAction::Start);
        monitor.act(BOARD, 9, PadAction::Stop);
        assert_eq!(monitor.playing(BOARD), [(10, 0.0, false)]);
        monitor.act(BOARD, 0, PadAction::StopAll);
        assert!(monitor.playing(BOARD).is_empty());
        assert_eq!(monitor.shared.as_ref().unwrap().orders.lock().len(), 7);
    }

    #[test]
    fn a_device_that_is_not_there_leaves_nothing_playing() {
        let (path, spec) = steady("nowhere", 48_000);
        let mut monitor = PadMonitor::new();
        monitor.set(Some("no such device"), 1.0, vec![(BOARD, spec)]);
        monitor.act(BOARD, 9, PadAction::Start);
        for _ in 0..500 {
            if monitor.playing(BOARD).is_empty() {
                let _ = std::fs::remove_file(path);
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("told to play where nothing can");
    }
}
