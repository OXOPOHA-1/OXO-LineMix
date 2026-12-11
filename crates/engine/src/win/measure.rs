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
    /// The round trips of a series of clicks: the middle one, the shortest
    /// and the longest, ms, and how many of how many came back. How far
    /// they are apart is how much the delay wanders.
    Series { middle: f32, least: f32, most: f32, heard: usize, sent: usize },
    /// The first click did not come back in a second and a half: the input
    /// did not hear the output (or the way between them is slower still).
    NoReturn,
    /// A device could not be opened.
    Failed(String),
}

/// How long the input is listened to before the first click, to learn how
/// loud the room is; how many clicks, how far apart at the least; how long
/// a click is waited for before it is given up; and how long a click heard
/// rings on, not to be taken for the next.
const QUIET_BEFORE: Duration = Duration::from_millis(400);
const CLICKS: usize = 8;
const CLICK_EVERY: Duration = Duration::from_millis(700);
const LISTEN_AFTER: Duration = Duration::from_millis(1500);
const TAIL: Duration = Duration::from_millis(150);

/// A length of time on the clock Windows stamps captured sound with.
fn ticks(time: Duration) -> u64 {
    time.as_nanos() as u64 / 100
}

/// The clicks of one measurement: when each left the output, and how long
/// it took to come back, if it has. Times are those of the capture clock,
/// in 100 ns units.
///
/// A click leaves `CLICK_EVERY` after the one before, but not while that
/// one may still come back: each is back, or given up, before the next
/// leaves, so a sound heard is the return of the last click sent. The
/// clicks used to leave every 700 ms whatever came back: over a way slower
/// than that (a network or wireless output) each return was taken for the
/// next click's, and 750 ms read as 50. The first click decides whether
/// anything comes back at all: without it no more are sent.
struct Series {
    sent: Vec<u64>,
    back: Vec<Option<f32>>,
    /// Until when a sound heard is the tail of the click just heard.
    deaf_until: u64,
}

impl Series {
    fn new() -> Self {
        Self { sent: Vec::with_capacity(CLICKS), back: Vec::with_capacity(CLICKS), deaf_until: 0 }
    }

    /// Whether the click before the next is back or has been waited for
    /// long enough at `now`. None before it: nothing to wait for.
    fn last_settled(&self, now: u64) -> bool {
        self.sent.last().zip(self.back.last()).is_none_or(|(left, back)| back.is_some() || now > left + ticks(LISTEN_AFTER))
    }

    /// Whether the next click may leave at `now`; the listening began at
    /// `started`. Not while the one just heard rings on: sent then, a
    /// click that comes straight back would be taken for that ringing.
    fn next_may_leave(&self, started: u64, now: u64) -> bool {
        match self.sent.last() {
            None => now >= started + ticks(QUIET_BEFORE),
            Some(left) => {
                self.sent.len() < CLICKS && self.back[0].is_some() && now >= left + ticks(CLICK_EVERY) && self.last_settled(now) && now >= self.deaf_until
            }
        }
    }

    /// A click leaves the output at `at`.
    fn left(&mut self, at: u64) {
        self.sent.push(at);
        self.back.push(None);
    }

    /// A sound above the room was heard at `at`.
    fn heard(&mut self, at: u64) {
        if at < self.deaf_until {
            return;
        }
        // The last click sent before this, if it is not heard yet. A click
        // that never came back is simply left out: the next leaves only
        // once it is given up.
        let waiting = self.sent.iter().rposition(|left| *left < at).filter(|click| self.back[*click].is_none());
        if let Some(click) = waiting {
            self.back[click] = Some(((at - self.sent[click]) as f64 / 10_000.0) as f32);
            self.deaf_until = at + ticks(TAIL);
        }
    }

    /// Whether the measurement, begun at `started`, is over at `now`: every
    /// click is back or given up, or the first one never came. Or it has
    /// gone on longer than all the clicks can take (and one click's wait
    /// more): an output that takes no sound never lets a click leave, and
    /// would be waited on for ever.
    fn over(&self, started: u64, now: u64) -> bool {
        let stuck = now > started + ticks(QUIET_BEFORE + (LISTEN_AFTER + TAIL) * CLICKS as u32 + LISTEN_AFTER);
        let done = !self.sent.is_empty() && self.last_settled(now) && (self.sent.len() == CLICKS || self.back[0].is_none());
        done || stuck
    }
}

impl Measured {
    /// What the round trips heard (`None`: that click did not come back)
    /// come to.
    fn of(back: &[Option<f32>]) -> Self {
        let mut heard: Vec<f32> = back.iter().flatten().copied().collect();
        if heard.is_empty() {
            return Measured::NoReturn;
        }
        heard.sort_by(f32::total_cmp);
        let middle = if heard.len() % 2 == 1 { heard[heard.len() / 2] } else { 0.5 * (heard[heard.len() / 2 - 1] + heard[heard.len() / 2]) };
        Measured::Series { middle, least: heard[0], most: heard[heard.len() - 1], heard: heard.len(), sent: back.len() }
    }
}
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
/// endpoint `input`, by a series of clicks. Blocks for some six seconds
/// (two when nothing comes back, more when clicks are slow to return or
/// get lost); call it on a thread of its own.
pub fn round_trip(output: &str, input: &str) -> Measured {
    let _com = ComGuard::new();
    let failed = |error: OpenError| match error {
        OpenError::Missing => Measured::Failed("device not found".into()),
        OpenError::Failed(reason) => Measured::Failed(reason),
    };
    unsafe {
        let capture = match capture::open(&CaptureTarget::Endpoint(input.to_owned(), false)) {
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
    let started = now_100ns();
    let mut series = Series::new();
    let mut click_left = 0usize;
    let mut room = 0.0f32;
    let mut stereo: Vec<f32> = Vec::new();
    let mut mix: Vec<f32> = Vec::new();
    unsafe {
        loop {
            if series.over(started, now_100ns()) {
                return Measured::of(&series.back);
            }
            // ---- Out: silence, and a click every so often. ----
            if let Ok(padding) = render.client.GetCurrentPadding() {
                let free = render.buffer_frames.saturating_sub(padding) as usize;
                if free > 0
                    && let Ok(data) = render.render.GetBuffer(free as u32)
                {
                    mix.clear();
                    mix.resize(free * CHANNELS, 0.0);
                    let now = now_100ns();
                    if click_left == 0 && series.next_may_leave(started, now) {
                        // It plays once what is queued before it has.
                        series.left(now + (padding as f64 / rate as f64 * 10_000_000.0) as u64);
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

            // ---- In: the room, then each click coming back. ----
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
                if series.sent.is_empty() {
                    let loudest = stereo.iter().fold(0.0f32, |most, value| most.max(value.abs()));
                    room = room.max(loudest);
                    continue;
                }
                if !stamped {
                    continue;
                }
                let threshold = (room * ABOVE_ROOM).max(LEAST_HEARD);
                for (index, frame) in stereo.chunks_exact(CHANNELS).enumerate() {
                    if frame[0].abs() <= threshold {
                        continue;
                    }
                    series.heard(qpc + (index as f64 / in_rate * 10_000_000.0) as u64);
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
            capture::open(&CaptureTarget::Endpoint(input.to_owned(), false)).map_err(failed)?,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_comes_to_its_middle_spread_and_count() {
        let back = [Some(12.0), Some(10.0), None, Some(30.0), Some(11.0)];
        assert_eq!(Measured::of(&back), Measured::Series { middle: 11.5, least: 10.0, most: 30.0, heard: 4, sent: 5 });
        assert_eq!(Measured::of(&[None, None]), Measured::NoReturn);
        assert_eq!(Measured::of(&[Some(7.0)]), Measured::Series { middle: 7.0, least: 7.0, most: 7.0, heard: 1, sent: 1 });
    }

    /// A measurement over a way that brings click number `n` back
    /// `delay(n)` milliseconds after it left (`None`: never), the clock
    /// going a millisecond at a time: what it comes to, and how many
    /// milliseconds it took.
    fn over_a_way(delay: impl Fn(usize) -> Option<u64>) -> (Measured, u64) {
        let ms = ticks(Duration::from_millis(1));
        let started = 1_000_000 * ms;
        let mut series = Series::new();
        let mut on_the_way: Vec<u64> = Vec::new();
        let mut now = started;
        while !series.over(started, now) {
            if series.next_may_leave(started, now) {
                on_the_way.extend(delay(series.sent.len()).map(|delay| now + delay * ms));
                series.left(now);
            }
            on_the_way.sort();
            while on_the_way.first().is_some_and(|at| *at <= now) {
                series.heard(on_the_way.remove(0));
            }
            now += ms;
            assert!(now < started + 60_000 * ms, "the measurement never ends");
        }
        (Measured::of(&series.back), (now - started) / ms)
    }

    fn all_back_after(ms: f32) -> Measured {
        Measured::Series { middle: ms, least: ms, most: ms, heard: CLICKS, sent: CLICKS }
    }

    #[test]
    fn a_short_delay_is_measured_by_clicks_700_ms_apart_as_before() {
        let (measured, took) = over_a_way(|_| Some(20));
        assert_eq!(measured, all_back_after(20.0));
        assert!((5300..5400).contains(&took), "{took} ms");
    }

    #[test]
    fn a_delay_longer_than_the_clicks_are_apart_is_not_read_as_a_short_one() {
        // Each return used to be taken for that of the click sent 700 ms
        // after its own: these read 50 ms and 700 ms, with one click lost.
        assert_eq!(over_a_way(|_| Some(750)).0, all_back_after(750.0));
        assert_eq!(over_a_way(|_| Some(1400)).0, all_back_after(1400.0));
        assert_eq!(over_a_way(|_| Some(1500)).0, all_back_after(1500.0), "the slowest way there is time for");
        // And 2 s, slower than a click is waited for at all, read 600 ms.
        let (measured, took) = over_a_way(|_| Some(2000));
        assert_eq!(measured, Measured::NoReturn);
        assert!(took < 2000, "nothing more is sent once the first click is given up: {took} ms");
    }

    #[test]
    fn a_click_that_never_comes_back_is_left_out_and_those_after_it_read_right() {
        let (measured, _) = over_a_way(|click| (click != 3).then_some(20));
        assert_eq!(measured, Measured::Series { middle: 20.0, least: 20.0, most: 20.0, heard: CLICKS - 1, sent: CLICKS });
        // One that comes late, after the next would have left, is its own.
        let (measured, _) = over_a_way(|click| Some(if click == 3 { 900 } else { 20 }));
        assert_eq!(measured, Measured::Series { middle: 20.0, least: 20.0, most: 900.0, heard: CLICKS, sent: CLICKS });
        // The last one lost does not keep the measurement waiting for ever.
        let (measured, _) = over_a_way(|click| (click != CLICKS - 1).then_some(20));
        assert_eq!(measured, Measured::Series { middle: 20.0, least: 20.0, most: 20.0, heard: CLICKS - 1, sent: CLICKS });
    }

    #[test]
    fn an_output_that_takes_no_sound_does_not_keep_the_measurement_waiting_for_ever() {
        let second = ticks(Duration::from_secs(1));
        // No click could leave at all.
        let mut series = Series::new();
        assert!(!series.over(0, 10 * second), "a slow way takes longer than this");
        assert!(series.over(0, 16 * second));
        // The first left and came back, and no other could leave.
        series.left(second);
        series.heard(second + second / 50);
        assert!(!series.over(0, 10 * second));
        assert!(series.over(0, 16 * second));
    }
}
