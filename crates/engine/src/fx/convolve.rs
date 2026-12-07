//! Convolution with an impulse response from a WAV file.
//!
//! An impulse response is a recording of what something does to a single
//! click: a room, a speaker cabinet, a correction filter measured for a pair
//! of headphones. Convolving with it makes everything sound as if it had
//! passed through that thing.
//!
//! The file is read, brought to the stream's sample rate and cut into blocks
//! on a thread of its own; the audio thread only ever receives the finished
//! result. Until it arrives the sound passes unchanged. The work per block
//! is one transform in, one sum over the blocks of the response, and one
//! transform out, which adds one block (about 5 ms) of delay.
//!
//! A file of four channels is a true stereo response: what the left input
//! does to the left and the right output, and what the right input does to
//! each (in that order: LL, LR, RL, RR), as a stereo room or a pair of
//! speakers heard by two ears is measured. One file was chosen over a pair
//! of stereo files: one path to keep, one dialog, and the usual way such
//! responses are handed out.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use crossbeam_channel::{Sender, bounded, select, unbounded};
use parking_lot::Mutex;
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};

use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// What is used of a longer response.
pub const MAX_IMPULSE_SECONDS: f32 = 10.0;
/// The largest sample of an impulse response that is taken as it is.
const MAX_SAMPLE: f32 = 64.0;
/// A file larger than this is not an impulse response.
const MAX_FILE_BYTES: u64 = 64 << 20;
/// Delay added, in milliseconds (one block; a little more at 44.1 kHz).
pub(crate) const LATENCY_MS: f32 = 5.3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConvolveSpec {
    /// The WAV file with the impulse response.
    pub path: String,
    /// Level of the convolved sound, dB.
    pub wet_db: f32,
    /// Level of the original mixed in, dB; at the bottom it is off.
    pub dry_db: f32,
    /// Level of the response itself, dB: for files recorded too quiet or
    /// too loud. Applies on top of `wet_db`.
    pub gain_db: f32,
    /// Leave out this much of the start of the response, ms: silence before
    /// the sound, or the sound's own direct part.
    pub trim_start_ms: f32,
    /// Leave out this much of its end, ms.
    pub trim_end_ms: f32,
    /// Bring the response to a level at which no frequency comes out louder
    /// than it went in.
    pub normalise: bool,
}

impl Default for ConvolveSpec {
    fn default() -> Self {
        Self { path: String::new(), wet_db: 0.0, dry_db: Self::OFF_DB, gain_db: 0.0, trim_start_ms: 0.0, trim_end_ms: 0.0, normalise: false }
    }
}

impl ConvolveSpec {
    pub const OFF_DB: f32 = -60.0;
    pub const MAX_GAIN_DB: f32 = 24.0;
    pub const MAX_TRIM_MS: f32 = 10_000.0;

    fn levels(&self) -> (f32, f32) {
        let level = |db: f32, fallback: f32| {
            let db = if db.is_finite() { db.clamp(Self::OFF_DB, 24.0) } else { fallback };
            if db <= Self::OFF_DB { 0.0 } else { 10f32.powf(db / 20.0) }
        };
        let gain = if self.gain_db.is_finite() { 10f32.powf(self.gain_db.clamp(-Self::MAX_GAIN_DB, Self::MAX_GAIN_DB) / 20.0) } else { 1.0 };
        (level(self.wet_db, 0.0) * gain, level(self.dry_db, Self::OFF_DB))
    }

    /// What is done to the file when it is read: the part used, and whether
    /// it is brought to a level.
    fn shaping(&self) -> Shaping {
        let trim = |ms: f32| if ms.is_finite() { ms.clamp(0.0, Self::MAX_TRIM_MS) } else { 0.0 };
        Shaping { trim_start_ms: trim(self.trim_start_ms), trim_end_ms: trim(self.trim_end_ms), normalise: self.normalise }
    }
}

/// The part of a file that changes the response itself, as opposed to the
/// levels around it: a change here means reading the file again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Shaping {
    trim_start_ms: f32,
    trim_end_ms: f32,
    normalise: bool,
}

/// What is known about an impulse response file.
#[derive(Clone, Debug, PartialEq)]
pub enum ImpulseStatus {
    Loading,
    Ready {
        /// Length used, seconds.
        seconds: f32,
        /// Channels used: 1, 2, or 4 for a true stereo response.
        channels: u16,
        /// The file's own sample rate.
        rate: u32,
    },
    Failed(String),
}

static STATUS: LazyLock<Mutex<HashMap<String, ImpulseStatus>>> = LazyLock::new(Default::default);

/// The state of the file at `path`, if any effect has asked for it.
pub fn impulse_status(path: &str) -> Option<ImpulseStatus> {
    STATUS.lock().get(path).cloned()
}

type Mailbox = Arc<Mutex<Option<Box<Convolver>>>>;

struct Request {
    path: String,
    rate: u32,
    shaping: Shaping,
    mailbox: Mailbox,
}

/// The loading thread, and the way to it.
struct Loader {
    requests: Sender<Request>,
    /// Responses no longer wanted, to be freed there: ten seconds of a true
    /// stereo response cut into blocks is many megabytes, which is no thing
    /// to give back on the audio thread. Room is made once, so that sending
    /// does not allocate.
    graveyard: Sender<Box<Convolver>>,
}

static LOADER: LazyLock<Loader> = LazyLock::new(|| {
    let (requests, wanted) = unbounded::<Request>();
    let (graveyard, buried) = bounded::<Box<Convolver>>(16);
    let _ = std::thread::Builder::new().name("linemix-impulse".into()).spawn(move || {
        loop {
            select! {
                recv(wanted) -> request => {
                    let Ok(request) = request else { return };
                    serve(request);
                }
                // Only to be dropped, here.
                recv(buried) -> convolver => {
                    if convolver.is_err() {
                        return;
                    }
                }
            }
        }
    });
    Loader { requests, graveyard }
});

/// Read the file a request asks for and leave the result in its mailbox.
fn serve(request: Request) {
    // Nobody waits for this one any more: a newer setting (a trim being
    // dragged) has asked again since.
    if Arc::strong_count(&request.mailbox) == 1 {
        return;
    }
    STATUS.lock().insert(request.path.clone(), ImpulseStatus::Loading);
    let status = match load(&request.path, request.rate, request.shaping) {
        Ok((convolver, status)) => {
            *request.mailbox.lock() = Some(Box::new(convolver));
            status
        }
        Err(reason) => {
            log::warn!("impulse response {} is unusable: {reason}", request.path);
            ImpulseStatus::Failed(reason)
        }
    };
    STATUS.lock().insert(request.path, status);
}

/// Give a response up without freeing it on this thread. If the way to the
/// loading thread is full, it is freed here after all: that is rare.
fn bury(convolver: Option<Box<Convolver>>) {
    if let Some(convolver) = convolver {
        drop(LOADER.graveyard.try_send(convolver));
    }
}

fn load(path: &str, rate: u32, shaping: Shaping) -> Result<(Convolver, ImpulseStatus), String> {
    let size = std::fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > MAX_FILE_BYTES {
        return Err("the file is too large".into());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let wave = read_wav(&bytes)?;
    let channels = shape(&wave, rate, shaping)?;
    let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
    let status = ImpulseStatus::Ready { seconds: frames as f32 / rate as f32, channels: channels.len() as u16, rate: wave.rate };
    Ok((Convolver::new(&channels, rate), status))
}

/// The response as it is used at `rate`: trimmed, brought to the rate, cut
/// to [`MAX_IMPULSE_SECONDS`] and, if asked, to a level.
fn shape(wave: &Wave, rate: u32, shaping: Shaping) -> Result<Vec<Vec<f32>>, String> {
    let longest = (MAX_IMPULSE_SECONDS * rate as f32) as usize;
    let in_file = |ms: f32| (ms as f64 * 0.001 * wave.rate as f64).round() as usize;
    let fade_out = |channel: &mut Vec<f32>| {
        // Cut off, not chopped off: the last 10 ms fade out.
        let fade = (rate as usize / 100).min(channel.len());
        let start = channel.len() - fade;
        for (index, sample) in channel[start..].iter_mut().enumerate() {
            *sample *= 1.0 - (index + 1) as f32 / fade as f32;
        }
    };
    let mut channels: Vec<Vec<f32>> = wave
        .channels
        .iter()
        .map(|channel| {
            let end = channel.len().saturating_sub(in_file(shaping.trim_end_ms));
            let start = in_file(shaping.trim_start_ms).min(end);
            let part = &channel[start..end];
            let mut channel = resample(used_part(part, wave.rate, rate, longest), wave.rate, rate);
            if channel.len() > longest {
                channel.truncate(longest);
                fade_out(&mut channel);
            } else if shaping.trim_end_ms > 0.0 {
                fade_out(&mut channel);
            }
            if shaping.trim_start_ms > 0.0 {
                // Started in the middle of a sound: half a millisecond to
                // come in, not a click.
                let fade = (rate as usize / 2000).min(channel.len());
                for (index, sample) in channel[..fade].iter_mut().enumerate() {
                    *sample *= index as f32 / fade as f32;
                }
            }
            channel
        })
        .collect();
    let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
    if frames == 0 || channels.iter().all(|channel| channel.iter().all(|sample| *sample == 0.0)) {
        return Err("the file is silent".into());
    }
    if shaping.normalise {
        let loudest = loudest_gain(&channels);
        if loudest > 0.0 {
            for sample in channels.iter_mut().flatten() {
                *sample /= loudest;
            }
        }
    }
    Ok(channels)
}

/// The most a response raises any frequency, as a gain. With four channels
/// (true stereo) the two paths into each output are added, as a sound in
/// the middle would take both.
fn loudest_gain(channels: &[Vec<f32>]) -> f32 {
    let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
    let size = (frames * 2).next_power_of_two();
    let mut planner = RealFftPlanner::<f32>::new();
    let forward = planner.plan_fft_forward(size);
    let spectra: Vec<Vec<Complex<f32>>> = channels
        .iter()
        .map(|channel| {
            let mut time = vec![0.0f32; size];
            time[..channel.len()].copy_from_slice(channel);
            let mut spectrum = forward.make_output_vec();
            let _ = forward.process(&mut time, &mut spectrum);
            spectrum
        })
        .collect();
    let paths: Vec<Vec<usize>> = if spectra.len() == 4 { vec![vec![0, 2], vec![1, 3]] } else { (0..spectra.len()).map(|channel| vec![channel]).collect() };
    let mut loudest = 0.0f32;
    for path in paths {
        let bins = size / 2 + 1;
        loudest = (0..bins).map(|bin| path.iter().map(|channel| spectra[*channel][bin]).sum::<Complex<f32>>().norm()).fold(loudest, f32::max);
    }
    loudest
}

// ------------------------------------------------------------ WAV file ----

pub(super) struct Wave {
    pub(super) rate: u32,
    /// One or two channels of samples.
    pub(super) channels: Vec<Vec<f32>>,
}

/// Read a RIFF WAVE file: whole-number samples of 8 to 32 bits, or floating
/// point of 32 or 64 bits. Four channels are kept (a true stereo response);
/// of any other number past two, the first two are used.
pub(super) fn read_wav(bytes: &[u8]) -> Result<Wave, String> {
    read_wav_part(bytes, f32::INFINITY)
}

/// [`read_wav`], keeping no more than the first `most_seconds` of the file:
/// for a caller that would cut the rest off anyway, so that it is never
/// held in memory.
pub(super) fn read_wav_part(bytes: &[u8], most_seconds: f32) -> Result<Wave, String> {
    let word = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let long = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a WAV file".into());
    }
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut data: Option<&[u8]> = None;
    let mut at = 12;
    while let (Some(tag), Some(length)) = (bytes.get(at..at + 4), long(at + 4)) {
        let start = at + 8;
        let end = start.saturating_add(length as usize).min(bytes.len());
        match tag {
            b"fmt " => {
                let (Some(mut kind), Some(channels), Some(rate), Some(bits)) = (word(start), word(start + 2), long(start + 4), word(start + 14)) else {
                    return Err("the format header is cut short".into());
                };
                // The extended header names the real format further on.
                if kind == 0xFFFE {
                    kind = word(start + 24).ok_or("the format header is cut short")?;
                }
                format = Some((kind, channels, rate, bits));
            }
            b"data" => data = Some(&bytes[start.min(bytes.len())..end]),
            _ => {}
        }
        // Chunks are padded to an even length.
        at = start.saturating_add(length as usize).saturating_add(length as usize & 1);
    }
    let (kind, channels, rate, bits) = format.ok_or("no format header")?;
    let data = data.ok_or("no audio data")?;
    if channels == 0 || !(8000..=768_000).contains(&rate) {
        return Err("an impossible format".into());
    }
    let width = (bits / 8) as usize;
    let decode: fn(&[u8]) -> f32 = match (kind, bits) {
        (1, 8) => |b| (b[0] as f32 - 128.0) / 128.0,
        (1, 16) => |b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (1, 24) => |b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (1, 32) => |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (3, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (3, 64) => |b| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        _ => return Err(format!("a sample format this cannot read ({bits} bit, type {kind})")),
    };
    let frame = width * channels as usize;
    let used = if channels == 4 { 4 } else { (channels as usize).min(CHANNELS) };
    // A number past what a frame count can hold (forever) becomes the most.
    let most = (most_seconds as f64 * rate as f64) as usize;
    // (`vec![x; n]` would give every copy but the last no room of its own.)
    let mut out: Vec<Vec<f32>> = (0..used).map(|_| Vec::with_capacity((data.len() / frame).min(most))).collect();
    for samples in data.chunks_exact(frame).take(most) {
        for (channel, out) in out.iter_mut().enumerate() {
            let value = decode(&samples[channel * width..(channel + 1) * width]);
            // A response is never louder than a few dozen times the original;
            // larger values would only overflow somewhere in the sums.
            out.push(if value.is_finite() { value.clamp(-MAX_SAMPLE, MAX_SAMPLE) } else { 0.0 });
        }
    }
    Ok(Wave { rate, channels: out })
}

/// How far on each side of a sample the resampler looks, in source samples.
const HALF_WIDTH: isize = 32;

/// The start of a response that is enough for `wanted` samples at the new
/// rate, with what the resampler reads beyond them. A long file at a low rate
/// brought to a high one would otherwise be stretched in full, gigabytes of
/// it, only to be cut afterwards.
fn used_part(samples: &[f32], from: u32, to: u32, wanted: usize) -> &[f32] {
    let ratio = to as f64 / from as f64;
    let reach = (HALF_WIDTH as f64 / ratio.min(1.0)).ceil();
    let needed = (wanted as f64 / ratio).ceil() + reach + 1.0;
    &samples[..samples.len().min(needed as usize)]
}

/// Bring an impulse response to another sample rate, keeping what it does
/// to the level: fewer, larger samples or more, smaller ones.
pub(super) fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() {
        return samples.to_vec();
    }
    let ratio = to as f64 / from as f64;
    // Going down, everything above the new limit has to go first.
    let cutoff = ratio.min(1.0);
    let frames = (samples.len() as f64 * ratio).ceil() as usize;
    let reach = (HALF_WIDTH as f64 / cutoff).ceil() as isize;
    let mut out = Vec::with_capacity(frames);
    for n in 0..frames {
        let position = n as f64 / ratio;
        let centre = position.floor() as isize;
        let mut sum = 0.0f64;
        for k in centre - reach + 1..=centre + reach {
            if k < 0 || k as usize >= samples.len() {
                continue;
            }
            let x = (position - k as f64) * cutoff;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            let window = 0.5 + 0.5 * (std::f64::consts::PI * x / HALF_WIDTH as f64).cos();
            sum += samples[k as usize] as f64 * sinc * window * cutoff;
        }
        out.push((sum / ratio) as f32);
    }
    out
}

// ---------------------------------------------------------- convolver ----

/// An impulse response ready to be applied, with the state of one stream.
struct Convolver {
    block: usize,
    partitions: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Per channel of the response: the spectrum of each of its blocks.
    /// One or two channels: one per side; four: from each input to each
    /// output (LL, LR, RL, RR).
    impulse: Vec<Vec<Complex<f32>>>,
    /// Per channel of the stream: the spectra of its last blocks, as a ring.
    history: [Vec<Complex<f32>>; CHANNELS],
    head: usize,
    /// How many blocks in a row have been the same on both sides.
    alike: usize,
    /// Per channel: the previous block and the one being filled.
    window: [Vec<f32>; CHANNELS],
    /// Per channel: the finished block being handed out.
    out: [Vec<f32>; CHANNELS],
    fill: usize,
    time: Vec<f32>,
    sum: Vec<Complex<f32>>,
}

impl Convolver {
    fn new(impulse: &[Vec<f32>], rate: u32) -> Self {
        let block = (rate as usize / 200).next_power_of_two().max(64);
        let bins = block + 1;
        let longest = impulse.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let partitions = longest.div_ceil(block);
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(2 * block);
        let inverse = planner.plan_fft_inverse(2 * block);
        let mut scratch = vec![Complex::default(); forward.get_scratch_len().max(inverse.get_scratch_len())];
        let mut time = vec![0.0f32; 2 * block];
        let used = if impulse.len() == 4 { 4 } else { impulse.len().min(CHANNELS) };
        let spectra = impulse
            .iter()
            .take(used)
            .map(|channel| {
                let mut spectra = vec![Complex::default(); partitions * bins];
                for (index, spectrum) in spectra.chunks_exact_mut(bins).enumerate() {
                    time.fill(0.0);
                    let from = index * block;
                    if from < channel.len() {
                        let part = &channel[from..(from + block).min(channel.len())];
                        time[..part.len()].copy_from_slice(part);
                    }
                    let _ = forward.process_with_scratch(&mut time, spectrum, &mut scratch);
                }
                spectra
            })
            .collect();
        Self {
            block,
            partitions,
            forward,
            inverse,
            scratch,
            impulse: spectra,
            history: [vec![Complex::default(); partitions * bins], vec![Complex::default(); partitions * bins]],
            head: 0,
            alike: 0,
            window: [vec![0.0; 2 * block], vec![0.0; 2 * block]],
            out: [vec![0.0; block], vec![0.0; block]],
            fill: 0,
            time,
            sum: vec![Complex::default(); bins],
        }
    }

    /// One block is complete: work out the next block of output.
    fn turn(&mut self) {
        let bins = self.block + 1;
        // The same on both sides with a one-channel response: do it once, but
        // only when the sides have been the same for the whole history. Older
        // blocks still in it may differ (one side played, then silence), and
        // the tail of those must stay on its own side.
        let alike = self.impulse.len() == 1 && self.window[0] == self.window[1];
        self.alike = if alike { self.alike + 1 } else { 0 };
        let same = self.alike > self.partitions;
        if self.impulse.len() == 4 {
            self.turn_true_stereo();
            return;
        }
        for channel in 0..CHANNELS {
            if channel == 1 && same {
                let (left, right) = self.out.split_at_mut(1);
                right[0].copy_from_slice(&left[0]);
                let (left, right) = self.history.split_at_mut(1);
                let at = self.head * bins;
                right[0][at..at + bins].copy_from_slice(&left[0][at..at + bins]);
            } else {
                self.time.copy_from_slice(&self.window[channel]);
                let at = self.head * bins;
                let _ = self.forward.process_with_scratch(&mut self.time, &mut self.history[channel][at..at + bins], &mut self.scratch);
                let impulse = &self.impulse[channel.min(self.impulse.len() - 1)];
                self.sum.fill(Complex::default());
                for (index, part) in impulse.chunks_exact(bins).enumerate() {
                    // The block that arrived `index` blocks ago.
                    let from = (self.head + self.partitions - index) % self.partitions * bins;
                    let heard = &self.history[channel][from..from + bins];
                    for ((sum, x), h) in self.sum.iter_mut().zip(heard).zip(part) {
                        *sum += x * h;
                    }
                }
                let _ = self.inverse.process_with_scratch(&mut self.sum, &mut self.time, &mut self.scratch);
                let scale = 1.0 / (2 * self.block) as f32;
                for (out, sample) in self.out[channel].iter_mut().zip(&self.time[self.block..]) {
                    *out = sample * scale;
                }
            }
            self.window[channel].copy_within(self.block.., 0);
        }
        self.head = (self.head + 1) % self.partitions;
    }

    /// [`Convolver::turn`] for a true stereo response: each output is the
    /// sum of both inputs, each through its own path.
    fn turn_true_stereo(&mut self) {
        let bins = self.block + 1;
        let at = self.head * bins;
        for channel in 0..CHANNELS {
            self.time.copy_from_slice(&self.window[channel]);
            let _ = self.forward.process_with_scratch(&mut self.time, &mut self.history[channel][at..at + bins], &mut self.scratch);
        }
        for output in 0..CHANNELS {
            self.sum.fill(Complex::default());
            for input in 0..CHANNELS {
                let impulse = &self.impulse[input * CHANNELS + output];
                for (index, part) in impulse.chunks_exact(bins).enumerate() {
                    let from = (self.head + self.partitions - index) % self.partitions * bins;
                    let heard = &self.history[input][from..from + bins];
                    for ((sum, x), h) in self.sum.iter_mut().zip(heard).zip(part) {
                        *sum += x * h;
                    }
                }
            }
            let _ = self.inverse.process_with_scratch(&mut self.sum, &mut self.time, &mut self.scratch);
            let scale = 1.0 / (2 * self.block) as f32;
            for (out, sample) in self.out[output].iter_mut().zip(&self.time[self.block..]) {
                *out = sample * scale;
            }
        }
        for window in &mut self.window {
            window.copy_within(self.block.., 0);
        }
        self.head = (self.head + 1) % self.partitions;
    }

    fn run(&mut self, stereo: &mut [f32], wet: f32, dry: f32) {
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            for (channel, sample) in frame.iter_mut().enumerate() {
                self.window[channel][self.block + self.fill] = *sample;
                // The original from one block ago keeps step with the result.
                *sample = self.out[channel][self.fill] * wet + self.window[channel][self.fill] * dry;
            }
            self.fill += 1;
            if self.fill == self.block {
                self.fill = 0;
                self.turn();
            }
        }
    }

    fn clear(&mut self) {
        for channel in 0..CHANNELS {
            self.history[channel].fill(Complex::default());
            self.window[channel].fill(0.0);
            self.out[channel].fill(0.0);
        }
        self.head = 0;
        self.alike = 0;
        self.fill = 0;
    }
}

pub(crate) struct ConvolveUnit {
    rate: u32,
    spec: ConvolveSpec,
    convolver: Option<Box<Convolver>>,
    mailbox: Mailbox,
    wet: f32,
    dry: f32,
}

impl ConvolveUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self { rate: sample_rate, spec: ConvolveSpec::default(), convolver: None, mailbox: Mailbox::default(), wet: 1.0, dry: 0.0 }
    }

    fn configure(&mut self, spec: &ConvolveSpec) {
        if spec.path != self.spec.path || spec.shaping() != self.spec.shaping() {
            // Another file, or another part of it: the old response is out,
            // the new one is asked for.
            self.give_up();
            self.mailbox = Mailbox::default();
            if !spec.path.is_empty() {
                let _ = LOADER.requests.send(Request { path: spec.path.clone(), rate: self.rate, shaping: spec.shaping(), mailbox: self.mailbox.clone() });
            }
        }
        (self.wet, self.dry) = spec.levels();
        self.spec.clone_from(spec);
    }

    /// Hand the response in use, and one that arrived but was not taken
    /// yet, to the loading thread to free. (If the loading thread is just
    /// putting one into the mailbox, it holds the mailbox too, and the
    /// response is freed there when it lets go.)
    fn give_up(&mut self) {
        bury(self.convolver.take());
        bury(self.mailbox.try_lock().and_then(|mut waiting| waiting.take()));
    }
}

impl Drop for ConvolveUnit {
    fn drop(&mut self) {
        // The effect taken out of its chain, on the audio thread.
        self.give_up();
    }
}

impl Processor for ConvolveUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Convolve(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        if self.convolver.is_none()
            && let Some(mut mailbox) = self.mailbox.try_lock()
        {
            self.convolver = mailbox.take();
        }
        // Without a response there is nothing to do, and nothing is done.
        if let Some(convolver) = &mut self.convolver {
            convolver.run(stereo, self.wet, self.dry);
        }
    }

    fn clear(&mut self) {
        if let Some(convolver) = &mut self.convolver {
            convolver.clear();
        }
    }

    fn latency(&self) -> usize {
        self.convolver.as_ref().map_or(0, |convolver| convolver.block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Noise(u32);

    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as f32 / (1 << 23) as f32 - 1.0
        }
    }

    fn stereo(frames: usize, seed: u32) -> Vec<f32> {
        let mut noise = Noise(seed);
        (0..frames * CHANNELS).map(|_| noise.next() * 0.5).collect()
    }

    fn through(convolver: &mut Convolver, mut audio: Vec<f32>) -> Vec<f32> {
        for block in audio.chunks_mut(441 * CHANNELS) {
            convolver.run(block, 1.0, 0.0);
        }
        audio
    }

    #[test]
    fn a_single_click_as_response_is_a_delay() {
        for rate in [44100u32, 48000, 192000] {
            // Half as loud, 1000 samples late: across several blocks.
            let mut impulse = vec![0.0f32; 1001];
            impulse[1000] = 0.5;
            let mut convolver = Convolver::new(&[impulse], rate);
            let delay = convolver.block + 1000;
            let original = stereo(rate as usize / 4, 7);
            let audio = through(&mut convolver, original.clone());
            let mut worst = 0.0f32;
            for n in delay..original.len() / CHANNELS {
                for channel in 0..CHANNELS {
                    worst = worst.max((audio[n * CHANNELS + channel] - 0.5 * original[(n - delay) * CHANNELS + channel]).abs());
                }
            }
            assert!(worst < 1e-5, "{rate}: off by {worst}");
        }
    }

    #[test]
    fn it_matches_convolution_done_the_long_way() {
        let rate = 48000u32;
        let mut noise = Noise(3);
        let left: Vec<f32> = (0..700).map(|n| noise.next() * (-(n as f32) / 150.0).exp()).collect();
        let right: Vec<f32> = (0..433).map(|n| noise.next() * (-(n as f32) / 90.0).exp()).collect();
        let mut convolver = Convolver::new(&[left.clone(), right.clone()], rate);
        let block = convolver.block;
        let original = stereo(4000, 11);
        let audio = through(&mut convolver, original.clone());
        for n in (block..4000).step_by(37) {
            for (channel, impulse) in [&left, &right].into_iter().enumerate() {
                let at = n - block;
                let expected: f64 =
                    impulse.iter().enumerate().filter(|(k, _)| *k <= at).map(|(k, h)| *h as f64 * original[(at - k) * CHANNELS + channel] as f64).sum();
                let got = audio[n * CHANNELS + channel] as f64;
                assert!((got - expected).abs() < 2e-4, "frame {n} channel {channel}: {got} against {expected}");
            }
        }
        // The original, mixed in, arrives in step with the result.
        let mut convolver = Convolver::new(&[vec![0.0f32; 8]], rate);
        let mut audio = original.clone();
        convolver.run(&mut audio, 1.0, 1.0);
        assert_eq!(audio[(block + 5) * CHANNELS], original[5 * CHANNELS]);
    }

    #[test]
    fn a_true_stereo_response_feeds_each_input_to_both_outputs() {
        let rate = 48000u32;
        let mut noise = Noise(21);
        let mut path = |length: usize, decay: f32| -> Vec<f32> { (0..length).map(|n| noise.next() * (-(n as f32) / decay).exp()).collect() };
        // Left to left, left to right, right to left, right to right.
        let paths = [path(600, 120.0), path(300, 60.0), path(450, 90.0), path(700, 150.0)];
        let mut convolver = Convolver::new(&paths, rate);
        let block = convolver.block;
        let original = stereo(4000, 13);
        let audio = through(&mut convolver, original.clone());
        for n in (block..4000).step_by(41) {
            for output in 0..CHANNELS {
                let at = n - block;
                let expected: f64 = (0..CHANNELS)
                    .map(|input| {
                        let impulse = &paths[input * CHANNELS + output];
                        impulse.iter().enumerate().filter(|(k, _)| *k <= at).map(|(k, h)| *h as f64 * original[(at - k) * CHANNELS + input] as f64).sum::<f64>()
                    })
                    .sum();
                let got = audio[n * CHANNELS + output] as f64;
                assert!((got - expected).abs() < 3e-4, "frame {n} output {output}: {got} against {expected}");
            }
        }
    }

    #[test]
    fn a_response_can_be_trimmed_and_brought_to_a_level() {
        // A click 10 ms in at a quarter, a second one at 50 ms, at 48 kHz.
        let mut samples = vec![0.0f32; 4800];
        samples[480] = 0.25;
        samples[2400] = 0.25;
        let wave = Wave { rate: 48000, channels: vec![samples] };
        let plain = shape(&wave, 48000, Shaping::default()).unwrap();
        assert_eq!(plain[0].len(), 4800);
        // Nine milliseconds off the start: the first click comes after one;
        // the half millisecond the start fades in over does not reach it.
        let trimmed = shape(&wave, 48000, Shaping { trim_start_ms: 9.0, ..Shaping::default() }).unwrap();
        assert_eq!(trimmed[0].len(), 4800 - 432);
        assert_eq!(trimmed[0][48], 0.25);
        assert_eq!(trimmed[0][2400 - 432], 0.25);
        // Off the end: the second click is gone.
        let short = shape(&wave, 48000, Shaping { trim_end_ms: 60.0, ..Shaping::default() }).unwrap();
        assert_eq!(short[0].len(), 4800 - 2880);
        assert!(short[0][..1900].iter().all(|sample| *sample <= 0.25) && short[0][480] > 0.2);
        // The two clicks together raise some frequencies to 0.5: normalised,
        // those come out at full level, and so each click at 0.5.
        let level = shape(&wave, 48000, Shaping { normalise: true, ..Shaping::default() }).unwrap();
        assert!((loudest_gain(&level) - 1.0).abs() < 1e-3, "{}", loudest_gain(&level));
        assert!((level[0][480] - 0.5).abs() < 1e-3);
        // Everything trimmed away is no response.
        assert!(shape(&wave, 48000, Shaping { trim_start_ms: 60.0, ..Shaping::default() }).is_err());
        // Gain is a level on top, and old settings read back without it.
        let spec = ConvolveSpec { gain_db: -6.0206, wet_db: 0.0, ..ConvolveSpec::default() };
        assert!((spec.levels().0 - 0.5).abs() < 1e-4);
        let old: ConvolveSpec = serde_json::from_str(r#"{"path":"x.wav","wet_db":-3.0}"#).unwrap();
        assert_eq!((old.gain_db, old.trim_start_ms, old.trim_end_ms, old.normalise), (0.0, 0.0, 0.0, false));
    }

    #[test]
    fn the_tail_of_a_one_sided_sound_stays_on_its_side() {
        let rate = 48000u32;
        let mut noise = Noise(9);
        let impulse: Vec<f32> = (0..2000).map(|n| noise.next() * (-(n as f32) / 500.0).exp()).collect();
        let mut convolver = Convolver::new(&[impulse], rate);
        // Sound on the left only, then silence on both sides: while the
        // silence is the same on both, the tail is still the left one's.
        let mut audio = stereo(2400, 4);
        for frame in audio.chunks_exact_mut(CHANNELS) {
            frame[1] = 0.0;
        }
        audio.extend(std::iter::repeat_n(0.0, 4800 * CHANNELS));
        let audio = through(&mut convolver, audio);
        let right: f32 = audio.chunks_exact(CHANNELS).map(|frame| frame[1].abs()).fold(0.0, f32::max);
        let left: f32 = audio.chunks_exact(CHANNELS).skip(2400 + 300).map(|frame| frame[0].abs()).fold(0.0, f32::max);
        assert!(left > 1e-3, "the tail should be there at all: {left}");
        assert!(right < 1e-6, "the tail jumped to the other side: {right}");
    }

    #[test]
    fn identical_sides_are_still_done_once() {
        let rate = 48000u32;
        let mut noise = Noise(2);
        let impulse: Vec<f32> = (0..700).map(|n| noise.next() * (-(n as f32) / 200.0).exp()).collect();
        let mut convolver = Convolver::new(&[impulse], rate);
        let mut audio = stereo(6000, 8);
        for frame in audio.chunks_exact_mut(CHANNELS) {
            frame[1] = frame[0];
        }
        let audio = through(&mut convolver, audio);
        assert!(convolver.alike > convolver.partitions);
        assert!(audio.chunks_exact(CHANNELS).all(|frame| frame[0] == frame[1]));
    }

    #[test]
    fn a_long_file_is_cut_before_it_is_stretched() {
        // Ten minutes at 8 kHz for a 192 kHz stream: only the first ten
        // seconds (and what the resampler reads beyond) are of any use.
        let samples = vec![0.1f32; 8000 * 600];
        let wanted = (MAX_IMPULSE_SECONDS * 192000.0) as usize;
        let part = used_part(&samples, 8000, 192000, wanted);
        assert!(part.len() >= (MAX_IMPULSE_SECONDS * 8000.0) as usize + 32);
        assert!(part.len() < 8000 * 11);
        // A short file is left whole, and going down the reach is wider.
        assert_eq!(used_part(&samples[..100], 8000, 192000, wanted).len(), 100);
        assert!(used_part(&vec![0.0f32; 400000], 192000, 8000, 16000).len() > 192000 / 8000 * 16000);
        // Cut or not, the first `wanted` samples come out the same.
        let long: Vec<f32> = (0..20000).map(|n| (n as f32 * 0.01).sin()).collect();
        let whole = resample(&long, 8000, 24000);
        let cut = resample(used_part(&long, 8000, 24000, 6000), 8000, 24000);
        assert_eq!(whole[..6000], cut[..6000]);
    }

    #[test]
    fn absurd_samples_are_held_in_range() {
        let floats: Vec<u8> = [1.0e30f32, -1.0e30, f32::INFINITY, 0.5].iter().flat_map(|s| s.to_le_bytes()).collect();
        let wave = read_wav(&wav(3, 1, 48000, 32, &floats)).unwrap();
        assert_eq!(wave.channels[0], [MAX_SAMPLE, -MAX_SAMPLE, 0.0, 0.5]);
    }

    fn wav(kind: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * channels as u32 * bits as u32 / 8).to_le_bytes());
        bytes.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        bytes
    }

    #[test]
    fn wav_files_of_the_usual_kinds_are_read() {
        let sixteen: Vec<u8> = [16384i16, -32768, 0].iter().flat_map(|s| s.to_le_bytes()).collect();
        let wave = read_wav(&wav(1, 1, 44100, 16, &sixteen)).unwrap();
        assert_eq!((wave.rate, wave.channels.len()), (44100, 1));
        assert_eq!(wave.channels[0], [0.5, -1.0, 0.0]);

        let floats: Vec<u8> = [0.25f32, -0.75, 1.0, 0.125].iter().flat_map(|s| s.to_le_bytes()).collect();
        let wave = read_wav(&wav(3, 2, 96000, 32, &floats)).unwrap();
        assert_eq!(wave.channels, [vec![0.25, 1.0], vec![-0.75, 0.125]]);

        let twenty_four = [0x00, 0x00, 0x40, 0x00, 0x00, 0xC0];
        let wave = read_wav(&wav(1, 1, 48000, 24, &twenty_four)).unwrap();
        assert_eq!(wave.channels[0], [0.5, -0.5]);

        // Four channels are a true stereo response and are all kept; three
        // are not, and the first two are taken.
        let four: Vec<u8> = [1i16, 2, 3, 4, 5, 6, 7, 8].iter().flat_map(|s| (s * 3276).to_le_bytes()).collect();
        let wave = read_wav(&wav(1, 4, 48000, 16, &four)).unwrap();
        assert_eq!(wave.channels.len(), 4);
        assert_eq!(wave.channels[3].len(), 2);
        let three: Vec<u8> = [1i16, 2, 3, 4, 5, 6].iter().flat_map(|s| (s * 3276).to_le_bytes()).collect();
        assert_eq!(read_wav(&wav(1, 3, 48000, 16, &three)).unwrap().channels.len(), 2);

        assert!(read_wav(b"not a wav at all").is_err());
        assert!(read_wav(&wav(7, 1, 48000, 16, &sixteen)).is_err());
        assert!(read_wav(&wav(1, 0, 48000, 16, &sixteen)).is_err());
        assert!(read_wav(&wav(1, 1, 48000, 16, &sixteen)[..30]).is_err());
    }

    #[test]
    fn a_response_keeps_its_level_at_another_rate() {
        // A decaying response; what it does to a steady level is its sum.
        let original: Vec<f32> = (0..2000).map(|n| (-(n as f32) / 300.0).exp() * 0.01).collect();
        let sum = |samples: &[f32]| samples.iter().map(|sample| *sample as f64).sum::<f64>();
        for to in [44100u32, 96000, 192000] {
            let moved = resample(&original, 48000, to);
            let expected = (original.len() as f64 * to as f64 / 48000.0).ceil() as usize;
            assert_eq!(moved.len(), expected);
            assert!((sum(&moved) / sum(&original) - 1.0).abs() < 0.01, "{to}: {} against {}", sum(&moved), sum(&original));
        }
        assert_eq!(resample(&original, 48000, 48000), original);
    }

    #[test]
    fn a_file_is_loaded_in_the_background_and_a_missing_one_changes_nothing() {
        let rate = 48000u32;
        let dir = std::env::temp_dir().join(format!("linemix-impulse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("click.wav");
        // A click a quarter as loud, recorded at 96 kHz.
        let mut samples = [0i16; 64];
        samples[0] = 8192;
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(&path, wav(1, 1, 96000, 16, &data)).unwrap();
        let path = path.to_string_lossy().into_owned();

        let mut unit = ConvolveUnit::new(rate);
        unit.apply(&Effect::Convolve(ConvolveSpec { path: path.clone(), ..Default::default() }));
        let mut waited = 0;
        while unit.convolver.is_none() && waited < 300 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            unit.run(&mut [0.0; 2]);
            waited += 1;
        }
        assert!(unit.convolver.is_some(), "the response never arrived");
        assert!(matches!(impulse_status(&path), Some(ImpulseStatus::Ready { channels: 1, rate: 96000, .. })));
        unit.clear();
        // A steady level comes out a quarter as high: the click's own level,
        // kept through the change of rate.
        let mut audio = vec![0.8f32; 9600 * CHANNELS];
        unit.run(&mut audio);
        let settled = audio[9000 * CHANNELS];
        assert!((settled - 0.2).abs() < 0.004, "{settled}");
        assert!(unit.latency() > 0);

        let missing = dir.join("nothing-here.wav").to_string_lossy().into_owned();
        let mut unit = ConvolveUnit::new(rate);
        unit.apply(&Effect::Convolve(ConvolveSpec { path: missing.clone(), ..Default::default() }));
        let original = stereo(4800, 5);
        let mut audio = original.clone();
        let mut waited = 0;
        while !matches!(impulse_status(&missing), Some(ImpulseStatus::Failed(_))) && waited < 300 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            waited += 1;
        }
        unit.run(&mut audio);
        assert_eq!(audio, original);
        assert!(matches!(impulse_status(&missing), Some(ImpulseStatus::Failed(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
