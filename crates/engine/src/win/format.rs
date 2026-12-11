//! Conversion between device sample formats and the engine's interleaved
//! stereo `f32`.

use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};

use crate::dsp::CHANNELS;
use crate::model::ChannelMode;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleKind {
    F32,
    I16,
    /// Three bytes per sample.
    I24,
    I32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamFormat {
    pub rate: u32,
    pub channels: usize,
    pub kind: SampleKind,
    /// Bytes per frame (all channels).
    pub frame_bytes: usize,
}

/// Interpret a format returned by WASAPI.
pub(crate) unsafe fn parse(format: *const WAVEFORMATEX) -> Option<StreamFormat> {
    if format.is_null() {
        return None;
    }
    // The structures are byte-packed.
    let base = unsafe { std::ptr::read_unaligned(format) };
    let mut tag = base.wFormatTag;
    if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        let ext = unsafe { std::ptr::read_unaligned(format as *const WAVEFORMATEXTENSIBLE) };
        // KSDATAFORMAT_SUBTYPE_PCM / _IEEE_FLOAT carry the classic tag in data1.
        let sub = ext.SubFormat;
        tag = sub.data1 as u16;
    }
    let bits = base.wBitsPerSample;
    let kind = match (tag, bits) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleKind::F32,
        (WAVE_FORMAT_PCM, 16) => SampleKind::I16,
        (WAVE_FORMAT_PCM, 24) => SampleKind::I24,
        (WAVE_FORMAT_PCM, 32) => SampleKind::I32,
        _ => return None,
    };
    let channels = base.nChannels as usize;
    let frame_bytes = base.nBlockAlign as usize;
    let rate = base.nSamplesPerSec;
    // A frame has to hold a sample of every channel: decoding and encoding
    // step through it by that, and a smaller one would read and write past
    // the device's buffer.
    if channels == 0 || frame_bytes == 0 || rate == 0 || frame_bytes < channels * kind.bytes() {
        return None;
    }
    Some(StreamFormat { rate, channels, kind, frame_bytes })
}

impl SampleKind {
    /// Bytes one sample takes.
    fn bytes(self) -> usize {
        match self {
            SampleKind::I16 => 2,
            SampleKind::I24 => 3,
            SampleKind::F32 | SampleKind::I32 => 4,
        }
    }
}

/// A plain stereo float format, used where we choose the format ourselves.
pub(crate) fn stereo_float(rate: u32) -> WAVEFORMATEX {
    let block = (CHANNELS * 4) as u16;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

#[inline]
unsafe fn read_sample(kind: SampleKind, at: *const u8) -> f32 {
    unsafe {
        match kind {
            SampleKind::F32 => std::ptr::read_unaligned(at as *const f32),
            SampleKind::I16 => std::ptr::read_unaligned(at as *const i16) as f32 / 32768.0,
            SampleKind::I24 => {
                let raw = (*at as i32) | ((*at.add(1) as i32) << 8) | ((*at.add(2) as i8 as i32) << 16);
                raw as f32 / 8_388_608.0
            }
            SampleKind::I32 => std::ptr::read_unaligned(at as *const i32) as f32 / 2_147_483_648.0,
        }
    }
}

#[inline]
unsafe fn write_sample(kind: SampleKind, at: *mut u8, value: f32) {
    unsafe {
        match kind {
            SampleKind::F32 => std::ptr::write_unaligned(at as *mut f32, value),
            SampleKind::I16 => {
                // Rounded, with a triangular dither of a step either way: cut
                // towards zero, a quiet tail turned into steps and went dead
                // a step before silence.
                let raw = (value.clamp(-1.0, 1.0) * 32767.0 + dither()).round().clamp(-32768.0, 32767.0);
                std::ptr::write_unaligned(at as *mut i16, raw as i16);
            }
            SampleKind::I24 => {
                let raw = (value.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                *at = raw as u8;
                *at.add(1) = (raw >> 8) as u8;
                *at.add(2) = (raw >> 16) as u8;
            }
            SampleKind::I32 => {
                let raw = (value.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0).round() as i32;
                std::ptr::write_unaligned(at as *mut i32, raw);
            }
        }
    }
}

/// Triangular noise of one step either way (the difference of two even
/// ones), from a generator kept per thread: the cheapest dither that makes
/// a 16-bit quantiser's error independent of the sound.
fn dither() -> f32 {
    thread_local! {
        static SEED: std::cell::Cell<u32> = const { std::cell::Cell::new(0x9e37_79b9) };
    }
    SEED.with(|seed| {
        let next = || {
            let mut x = seed.get();
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            seed.set(x);
            x as f32 / u32::MAX as f32
        };
        next() - next()
    })
}

fn sample_bytes(format: &StreamFormat) -> usize {
    format.frame_bytes / format.channels
}

/// Convert `frames` frames of device data into interleaved stereo.
///
/// `out` is resized to `frames * 2` samples.
pub(crate) unsafe fn decode_to_stereo(
    format: &StreamFormat,
    data: *const u8,
    frames: usize,
    mode: ChannelMode,
    pair: u8,
    out: &mut Vec<f32>,
) {
    out.clear();
    out.resize(frames * CHANNELS, 0.0);
    let step = sample_bytes(format);
    let kind = format.kind;
    // A pair other than the first, where the device has it: the inputs of
    // an interface as they are, nothing folded in.
    let first = pair as usize * 2;
    let picked = first > 0 && first < format.channels;
    let first = if picked { first } else { 0 };
    let second = if first + 1 < format.channels { (first + 1) * step } else { first * step };
    // In 5.1/7.1 layouts the third channel is the centre, which carries
    // dialogue; fold it into both sides so nothing is lost.
    let centre = if format.channels >= 6 && !picked { Some(2 * step) } else { None };

    for (index, frame) in out.chunks_exact_mut(CHANNELS).enumerate() {
        let at = unsafe { data.add(index * format.frame_bytes) };
        let mut left = unsafe { read_sample(kind, at.add(first * step)) };
        let mut right = unsafe { read_sample(kind, at.add(second)) };
        if let Some(offset) = centre {
            let c = unsafe { read_sample(kind, at.add(offset)) } * std::f32::consts::FRAC_1_SQRT_2;
            left += c;
            right += c;
        }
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

/// What may leave for a device: a sample that is not a number becomes
/// silence, and nothing goes past full scale. The last guard before the
/// speakers, whatever an effect or a plugin did.
#[inline]
fn deliverable(value: f32) -> f32 {
    if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 }
}

/// Convert interleaved stereo into the device format. Channels beyond the
/// first two are left silent; a mono device gets the average.
pub(crate) unsafe fn encode_from_stereo(format: &StreamFormat, stereo: &[f32], out: *mut u8) {
    let step = sample_bytes(format);
    let kind = format.kind;
    for (index, frame) in stereo.chunks_exact(CHANNELS).enumerate() {
        let at = unsafe { out.add(index * format.frame_bytes) };
        let (left, right) = (deliverable(frame[0]), deliverable(frame[1]));
        if format.channels == 1 {
            unsafe { write_sample(kind, at, (left + right) * 0.5) };
            continue;
        }
        unsafe {
            write_sample(kind, at, left);
            write_sample(kind, at.add(step), right);
            if format.channels > 2 {
                std::ptr::write_bytes(at.add(2 * step), 0, (format.channels - 2) * step);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_sound_is_rounded_not_cut_towards_zero() {
        // A third of a 16-bit step, written many times, comes out a third of
        // a step on average (dither); 24 bits round to the nearest step.
        let mut sum = 0i64;
        let mut cell = [0u8; 2];
        for _ in 0..20_000 {
            unsafe { write_sample(SampleKind::I16, cell.as_mut_ptr(), 0.3 / 32767.0) };
            sum += i64::from(i16::from_le_bytes(cell));
        }
        let mean = sum as f64 / 20_000.0;
        assert!((mean - 0.3).abs() < 0.03, "{mean}");
        let mut cell = [0u8; 3];
        unsafe { write_sample(SampleKind::I24, cell.as_mut_ptr(), -0.6 / 8_388_607.0) };
        let raw = i32::from_le_bytes([cell[0], cell[1], cell[2], if cell[2] & 0x80 != 0 { 0xff } else { 0 }]);
        assert_eq!(raw, -1);
        let mut cell = [0u8; 4];
        unsafe { write_sample(SampleKind::I32, cell.as_mut_ptr(), 1.0) };
        assert_eq!(i32::from_le_bytes(cell), 2_147_483_647);
    }

    #[test]
    fn a_pair_of_an_interface_inputs_is_taken_as_it_is() {
        let format = StreamFormat { rate: 48000, channels: 4, kind: SampleKind::F32, frame_bytes: 16 };
        let frames: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        let data = frames.as_ptr() as *const u8;
        let mut out = Vec::new();
        unsafe { decode_to_stereo(&format, data, 2, ChannelMode::Stereo, 1, &mut out) };
        assert_eq!(out, [0.3, 0.4, 0.7, 0.8]);
        unsafe { decode_to_stereo(&format, data, 2, ChannelMode::Stereo, 0, &mut out) };
        assert_eq!(out, [0.1, 0.2, 0.5, 0.6]);
        // Only the left of the pair, on both sides.
        unsafe { decode_to_stereo(&format, data, 2, ChannelMode::Left, 1, &mut out) };
        assert_eq!(out, [0.3, 0.3, 0.7, 0.7]);
        // A pair the device does not have: the first two.
        unsafe { decode_to_stereo(&format, data, 2, ChannelMode::Stereo, 5, &mut out) };
        assert_eq!(out, [0.1, 0.2, 0.5, 0.6]);
    }

    #[test]
    fn a_frame_too_small_for_its_channels_is_refused() {
        let mut wave = stereo_float(48000);
        assert!(unsafe { parse(&wave) }.is_some());
        // Two channels of four bytes need eight.
        wave.nBlockAlign = 4;
        assert!(unsafe { parse(&wave) }.is_none());
        wave.nBlockAlign = 0;
        assert!(unsafe { parse(&wave) }.is_none());
    }

    #[test]
    fn nothing_past_full_scale_or_not_a_number_reaches_a_device() {
        let format = unsafe { parse(&stereo_float(48000)) }.unwrap();
        let stereo = [f32::NAN, 3.0, -7.0, f32::INFINITY, 0.25, -0.5];
        let mut out = [9.0f32; 6];
        unsafe { encode_from_stereo(&format, &stereo, out.as_mut_ptr() as *mut u8) };
        assert_eq!(out, [0.0, 1.0, -1.0, 0.0, 0.25, -0.5]);
    }
}
