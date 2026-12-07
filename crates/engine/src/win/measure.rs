//! How long sound takes to go out of one device and come back in through
//! another: a short click is played on the output while the input records,
//! and the time from the moment it leaves to the moment it is heard is read
//! from Windows' own clock. With a microphone near the speakers, or an
//! output wired (or a LineMix cable connected) to an input, that is the
//! round trip a voice or a sound makes.
//!
//! Both devices are opened in shared mode beside whatever else uses them;
//! the click is short and not loud.

use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use super::capture::{self, CaptureTarget};
use super::{ComGuard, OpenError, format, render};
use crate::dsp::CHANNELS;
use crate::model::ChannelMode;

/// What a measurement came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Measured {
    /// The round trip, in milliseconds.
    Millis(f32),
    /// The click never came back: the input did not hear the output.
    NoReturn,
    /// A device could not be opened.
    Failed(String),
}

/// How long the input is listened to before the click, to learn how loud
/// the room is, and how long after it for the click to come back.
const QUIET_BEFORE: Duration = Duration::from_millis(400);
const LISTEN_AFTER: Duration = Duration::from_millis(1500);
/// The click: a few milliseconds of a 2 kHz tone, softly shaped.
const CLICK_HZ: f32 = 2000.0;
const CLICK_SECONDS: f32 = 0.004;
const CLICK_LEVEL: f32 = 0.5;
/// How far above the room the click must rise to count as heard.
const ABOVE_ROOM: f32 = 8.0;
const LEAST_HEARD: f32 = 0.01;

/// Now on the clock Windows stamps captured sound with, in 100 ns units.
fn now_100ns() -> u64 {
    let (mut counter, mut frequency) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut counter);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    if frequency <= 0 {
        return 0;
    }
    (counter as i128 * 10_000_000 / frequency as i128) as u64
}

/// Measure the round trip from the render endpoint `output` to the capture
/// endpoint `input`. Blocks for about two seconds; call it on a thread of
/// its own.
pub fn round_trip(output: &str, input: &str) -> Measured {
    let _com = ComGuard::new();
    let failed = |error: OpenError| match error {
        OpenError::Missing => Measured::Failed("device not found".into()),
        OpenError::Failed(reason) => Measured::Failed(reason),
    };
    unsafe {
        let capture = match capture::open(&CaptureTarget::Endpoint(input.to_owned())) {
            Ok(stream) => stream,
            Err(error) => return failed(error),
        };
        let render = match render::open(output) {
            Ok(stream) => stream,
            Err(error) => return failed(error),
        };
        if capture.client.Start().is_err() || render.client.Start().is_err() {
            return Measured::Failed("the devices would not start".into());
        }
        let result = run(&capture, &render);
        let _ = render.client.Stop();
        let _ = capture.client.Stop();
        result
    }
}

unsafe fn run(capture: &capture::Stream, render: &render::Stream) -> Measured {
    let rate = render.format.rate as f32;
    let click: Vec<f32> = {
        let length = (CLICK_SECONDS * rate) as usize;
        (0..length)
            .map(|index| {
                let t = index as f32 / rate;
                let shape = (std::f32::consts::PI * index as f32 / length as f32).sin();
                CLICK_LEVEL * shape * (std::f32::consts::TAU * CLICK_HZ * t).sin()
            })
            .collect()
    };
    let started = Instant::now();
    // When the click leaves the output, on the capture clock.
    let mut sent_at: Option<u64> = None;
    let mut click_left = 0usize;
    let mut room = 0.0f32;
    let mut stereo: Vec<f32> = Vec::new();
    let mut mix: Vec<f32> = Vec::new();
    unsafe {
        loop {
            if started.elapsed() > QUIET_BEFORE + LISTEN_AFTER {
                return Measured::NoReturn;
            }
            // ---- Out: silence, then the click once. ----
            if let Ok(padding) = render.client.GetCurrentPadding() {
                let free = render.buffer_frames.saturating_sub(padding) as usize;
                if free > 0
                    && let Ok(data) = render.render.GetBuffer(free as u32)
                {
                    mix.clear();
                    mix.resize(free * CHANNELS, 0.0);
                    if sent_at.is_none() && started.elapsed() >= QUIET_BEFORE {
                        // It plays once what is queued before it has.
                        sent_at = Some(now_100ns() + (padding as f64 / rate as f64 * 10_000_000.0) as u64);
                        click_left = click.len();
                    }
                    if click_left > 0 {
                        let from = click.len() - click_left;
                        let take = click_left.min(free);
                        for (index, value) in click[from..from + take].iter().enumerate() {
                            mix[index * CHANNELS] = *value;
                            mix[index * CHANNELS + 1] = *value;
                        }
                        click_left -= take;
                    }
                    format::encode_from_stereo(&render.format, &mix, data);
                    let _ = render.render.ReleaseBuffer(free as u32, 0);
                }
            }

            // ---- In: the room, then the click coming back. ----
            while let Ok(size) = capture.capture.GetNextPacketSize() {
                if size == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
                if capture.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)).is_err() {
                    break;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                let stamped = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
                if silent {
                    stereo.clear();
                    stereo.resize(frames as usize * CHANNELS, 0.0);
                } else {
                    format::decode_to_stereo(&capture.format, data, frames as usize, ChannelMode::Mono, 0, &mut stereo);
                }
                let _ = capture.capture.ReleaseBuffer(frames);
                let in_rate = capture.format.rate as f64;
                match sent_at {
                    None => {
                        let loudest = stereo.iter().fold(0.0f32, |most, value| most.max(value.abs()));
                        room = room.max(loudest);
                    }
                    Some(sent) if stamped => {
                        let threshold = (room * ABOVE_ROOM).max(LEAST_HEARD);
                        if let Some(index) = stereo.chunks_exact(CHANNELS).position(|frame| frame[0].abs() > threshold) {
                            let heard = qpc + (index as f64 / in_rate * 10_000_000.0) as u64;
                            if heard > sent {
                                return Measured::Millis(((heard - sent) as f64 / 10_000.0) as f32);
                            }
                        }
                    }
                    Some(_) => {}
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// What [`record_both`] heard: each side as stereo at its own rate, and the
/// seconds at which Windows said it had lost sound on that side.
#[derive(Clone, Debug, Default)]
pub struct Recorded {
    pub input: Vec<f32>,
    pub input_rate: u32,
    pub input_lost_at: Vec<f32>,
    pub output: Vec<f32>,
    pub output_rate: u32,
    pub output_lost_at: Vec<f32>,
}

/// Record the capture endpoint `input` and what plays on the render
/// endpoint `output` (as Windows mixes it, before it reaches the device)
/// side by side for `seconds`: to compare what came in with what went out,
/// sample by sample. Nothing is played and nothing is changed; both are
/// opened in shared mode beside whatever uses them.
pub fn record_both(input: &str, output: &str, seconds: f32) -> Result<Recorded, String> {
    let _com = ComGuard::new();
    let failed = |error: OpenError| match error {
        OpenError::Missing => "device not found".to_owned(),
        OpenError::Failed(reason) => reason,
    };
    unsafe {
        let streams = [
            capture::open(&CaptureTarget::Endpoint(input.to_owned())).map_err(failed)?,
            capture::open(&CaptureTarget::Loopback(output.to_owned())).map_err(failed)?,
        ];
        for stream in &streams {
            stream.client.Start().map_err(|e| e.message())?;
        }
        let mut sides: [(Vec<f32>, Vec<f32>); 2] = Default::default();
        let mut block: Vec<f32> = Vec::new();
        let started = Instant::now();
        while started.elapsed().as_secs_f32() < seconds {
            for (stream, (audio, lost)) in streams.iter().zip(&mut sides) {
                while let Ok(size) = stream.capture.GetNextPacketSize() {
                    if size == 0 {
                        break;
                    }
                    let mut data = std::ptr::null_mut();
                    let (mut frames, mut flags) = (0u32, 0u32);
                    if stream.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                        break;
                    }
                    if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 && !audio.is_empty() {
                        lost.push((audio.len() / CHANNELS) as f32 / stream.format.rate as f32);
                    }
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        block.clear();
                        block.resize(frames as usize * CHANNELS, 0.0);
                    } else {
                        format::decode_to_stereo(&stream.format, data, frames as usize, ChannelMode::Stereo, 0, &mut block);
                    }
                    let _ = stream.capture.ReleaseBuffer(frames);
                    audio.extend_from_slice(&block);
                }
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        for stream in &streams {
            let _ = stream.client.Stop();
        }
        let [(input_audio, input_lost), (output_audio, output_lost)] = sides;
        Ok(Recorded {
            input: input_audio,
            input_rate: streams[0].format.rate,
            input_lost_at: input_lost,
            output: output_audio,
            output_rate: streams[1].format.rate,
            output_lost_at: output_lost,
        })
    }
}
