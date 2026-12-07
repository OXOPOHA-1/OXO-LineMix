//! Plays the sounds that answer hotkeys (see `crate::cue`) on one device,
//! away from the lines. A thread of its own keeps the device open for a few
//! seconds after a sound, so that a quick run of presses is answered at
//! once, and lets it go when the keys are quiet.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};

use super::{ComGuard, devices, format, render};
use crate::cue::CueSound;
use crate::dsp::{CHANNELS, resample_all};

/// How long the device stays open after the last sound.
const KEEP_OPEN: Duration = Duration::from_secs(5);
/// How often the sound being played is topped up.
const TOP_UP: Duration = Duration::from_millis(4);

struct Play {
    /// The render endpoint; `None` is the one Windows plays on.
    endpoint: Option<String>,
    sound: Arc<CueSound>,
    gain: f32,
}

/// Plays hotkey sounds. Cheap to make: the thread starts with the first
/// sound. A new sound cuts off the one before it.
#[derive(Default)]
pub struct CuePlayer {
    sender: Option<Sender<Play>>,
}

impl CuePlayer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Play `sound` at linear `gain` on `endpoint` (`None`: the Windows
    /// default output). Returns at once.
    pub fn play(&mut self, endpoint: Option<&str>, sound: &Arc<CueSound>, gain: f32) {
        let play = Play { endpoint: endpoint.map(str::to_owned), sound: sound.clone(), gain };
        if let Some(sender) = &self.sender {
            match sender.send(play) {
                Ok(()) => return,
                // The thread is gone; a new one takes the sound.
                Err(error) => return self.start(error.into_inner()),
            }
        }
        self.start(play);
    }

    fn start(&mut self, first: Play) {
        let (sender, receiver) = unbounded();
        let _ = sender.send(first);
        match std::thread::Builder::new().name("linemix-cue".into()).spawn(move || run(&receiver)) {
            Ok(_) => self.sender = Some(sender),
            Err(error) => log::warn!("hotkey sounds: no thread: {error}"),
        }
    }
}

/// The device open right now.
struct Open {
    endpoint: String,
    stream: render::Stream,
}

fn run(receiver: &Receiver<Play>) {
    let _com = ComGuard::new();
    let mut open: Option<Open> = None;
    // What is still to be played, interleaved stereo at the device's rate.
    let mut queue: Vec<f32> = Vec::new();
    let mut at = 0usize;
    let mut quiet_since = Instant::now();
    let mut mix: Vec<f32> = Vec::new();
    loop {
        let playing = at < queue.len();
        let next = if playing {
            receiver.recv_timeout(TOP_UP)
        } else if open.is_some() {
            receiver.recv_timeout(KEEP_OPEN.saturating_sub(quiet_since.elapsed()).max(TOP_UP))
        } else {
            receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match next {
            Ok(play) => {
                let Some(endpoint) = play.endpoint.or_else(devices::default_render_id) else { continue };
                if open.as_ref().is_none_or(|open| open.endpoint != endpoint) {
                    if let Some(old) = open.take() {
                        unsafe {
                            let _ = old.stream.client.Stop();
                        }
                    }
                    open = match unsafe { render::open(&endpoint) } {
                        Ok(stream) if unsafe { stream.client.Start() }.is_ok() => Some(Open { endpoint, stream }),
                        Ok(_) => None,
                        Err(error) => {
                            log::warn!("hotkey sounds: the device would not open: {error:?}");
                            None
                        }
                    };
                }
                let Some(device) = &open else { continue };
                let stereo: Vec<f32> = play.sound.samples.iter().flat_map(|value| [*value * play.gain; CHANNELS]).collect();
                queue = resample_all(&stereo, play.sound.rate, device.stream.format.rate);
                at = 0;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        let Some(device) = &open else { continue };
        if at < queue.len() {
            quiet_since = Instant::now();
            let stream = &device.stream;
            unsafe {
                let Ok(padding) = stream.client.GetCurrentPadding() else {
                    open = None;
                    continue;
                };
                let free = stream.buffer_frames.saturating_sub(padding) as usize;
                let frames = free.min((queue.len() - at) / CHANNELS);
                if frames > 0
                    && let Ok(data) = stream.render.GetBuffer(frames as u32)
                {
                    mix.clear();
                    mix.extend_from_slice(&queue[at..at + frames * CHANNELS]);
                    format::encode_from_stereo(&stream.format, &mix, data);
                    let _ = stream.render.ReleaseBuffer(frames as u32, 0);
                    at += frames * CHANNELS;
                }
            }
        } else if quiet_since.elapsed() >= KEEP_OPEN {
            if let Some(old) = open.take() {
                unsafe {
                    let _ = old.stream.client.Stop();
                }
            }
            queue.clear();
            at = 0;
        }
    }
}
