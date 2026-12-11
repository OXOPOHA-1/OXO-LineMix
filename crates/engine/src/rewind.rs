//! The last minutes of an output, kept to be saved by a key: what was just
//! said or played, after the fact.
//!
//! The output's own thread writes into a ring made beforehand, one frame at
//! a time, without asking for memory or waiting on anything; a copy of the
//! last minutes is taken from any other thread whenever it is asked for.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The rate a ring is sized at until the output's own is known.
pub const RATE_SIZED_FOR: u32 = 48_000;

pub struct Rewind {
    /// Frames as two 16-bit samples, left in the low half.
    frames: Box<[AtomicU32]>,
    /// Frames written since the rate last changed.
    written: AtomicU64,
    rate: AtomicU32,
}

impl Rewind {
    /// A ring for `seconds` of sound at `rate`, or `None` when there is no
    /// memory for it. Asked for, not taken for granted: ten minutes at
    /// 192 kHz are 460 MB, and a program that is refused memory it took for
    /// granted is ended on the spot, every line with it.
    pub fn new(seconds: u32, rate: u32) -> Option<Self> {
        let size = (seconds.max(1) as usize).checked_mul(rate.max(8000) as usize)?;
        let mut frames = Vec::new();
        frames.try_reserve_exact(size).ok()?;
        frames.resize_with(size, || AtomicU32::new(0));
        Some(Self { frames: frames.into_boxed_slice(), written: AtomicU64::new(0), rate: AtomicU32::new(0) })
    }

    /// How many frames the ring holds.
    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    /// The rate of the sound being kept (0: none yet).
    pub fn rate(&self) -> u32 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Keep interleaved stereo at `rate`: the output's thread, every block.
    /// A new rate starts the ring over: what came before was another sound.
    pub fn push(&self, stereo: &[f32], rate: u32) {
        if self.rate.load(Ordering::Relaxed) != rate {
            // Nothing kept first, then the new rate: a copy taken meanwhile
            // sees one or the other change and is thrown away (see `last`).
            self.written.store(0, Ordering::Release);
            self.rate.store(rate, Ordering::Release);
        }
        let size = self.frames.len() as u64;
        let start = self.written.load(Ordering::Relaxed);
        let sample = |value: f32| (value.clamp(-1.0, 1.0) * 32767.0).round() as i16 as u16 as u32;
        for (index, frame) in stereo.chunks_exact(2).enumerate() {
            let packed = sample(frame[0]) | sample(frame[1]) << 16;
            self.frames[((start + index as u64) % size) as usize].store(packed, Ordering::Relaxed);
        }
        self.written.store(start + (stereo.len() / 2) as u64, Ordering::Release);
    }

    /// Whether nothing has been kept yet.
    pub fn is_empty(&self) -> bool {
        self.rate.load(Ordering::Acquire) == 0 || self.written.load(Ordering::Acquire) == 0
    }

    /// The last `seconds` kept (as much as there is), interleaved 16-bit
    /// stereo, and its rate. Once the ring has gone round, its oldest second
    /// is left out: it may be written over while it is being copied.
    /// Nothing, too, when there is no memory for the copy (see `new`).
    pub fn last(&self, seconds: u32) -> (Vec<i16>, u32) {
        let rate = self.rate.load(Ordering::Acquire);
        let end = self.written.load(Ordering::Acquire);
        let size = self.frames.len() as u64;
        let kept = end.min(size.saturating_sub(rate as u64));
        let wanted = (seconds as u64 * rate as u64).min(kept);
        let mut out = Vec::new();
        if out.try_reserve_exact(wanted as usize * 2).is_err() {
            return (Vec::new(), rate);
        }
        for at in end - wanted..end {
            let packed = self.frames[(at % size) as usize].load(Ordering::Relaxed);
            out.push(packed as u16 as i16);
            out.push((packed >> 16) as u16 as i16);
        }
        // The output changed its format while this was copied: what was
        // copied is of two sounds, or labelled with the wrong rate.
        if self.rate.load(Ordering::Acquire) != rate || self.written.load(Ordering::Acquire) < end {
            return (Vec::new(), rate);
        }
        (out, rate)
    }
}

/// Write `stereo` (interleaved 16-bit) to `out` as a WAV file, a piece at a
/// time. The whole file used to be put together in memory first: a third
/// copy of the last minutes beside the ring and what was taken out of it,
/// 1.4 GB in all for ten minutes at 192 kHz.
pub fn write_wav(out: &mut impl std::io::Write, stereo: &[i16], rate: u32) -> std::io::Result<()> {
    let data = (stereo.len() * 2) as u32;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    header.extend_from_slice(&(rate * 4).to_le_bytes());
    header.extend_from_slice(&4u16.to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data.to_le_bytes());
    out.write_all(&header)?;
    let mut piece = [0u8; 1 << 16];
    for samples in stereo.chunks(piece.len() / 2) {
        for (bytes, sample) in piece.chunks_exact_mut(2).zip(samples) {
            bytes.copy_from_slice(&sample.to_le_bytes());
        }
        out.write_all(&piece[..samples.len() * 2])?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_seconds_come_back_in_order_past_a_full_turn() {
        let rewind = Rewind::new(3, 48_000).unwrap();
        // Five seconds of a ramp, left and right apart, in blocks of 10 ms:
        // the ring has gone round once and more.
        let rate = 48_000u32;
        let mut n = 0u32;
        for _ in 0..500 {
            let block: Vec<f32> = (0..480)
                .flat_map(|_| {
                    n += 1;
                    let v = (n % 30_000) as f32 / 32767.0;
                    [v, -v]
                })
                .collect();
            rewind.push(&block, rate);
        }
        let (last, got_rate) = rewind.last(1);
        assert_eq!(got_rate, rate);
        assert_eq!(last.len(), 48_000 * 2);
        // The newest frame is the last pushed; each before it one less.
        let expected = |back: u32| ((n - back) % 30_000) as i16;
        assert_eq!(last[last.len() - 2], expected(0));
        assert_eq!(last[last.len() - 1], -expected(0));
        assert_eq!(last[0], expected(47_999));
        // More than the ring holds gives what it holds, its oldest second
        // left out.
        let (all, _) = rewind.last(60);
        assert_eq!(all.len(), 2 * 48_000 * 2);
        // Another rate starts over: one frame kept, that frame.
        rewind.push(&[0.5, 0.5], 44_100);
        assert_eq!(rewind.last(60), (vec![16384, 16384], 44_100));
    }

    #[test]
    fn a_wav_is_what_players_read() {
        let mut file = Vec::new();
        write_wav(&mut file, &[1, -1, 2, -2], 48_000).unwrap();
        assert_eq!(&file[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(u32::from_le_bytes(file[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(file[40..44].try_into().unwrap()), 8);
        assert_eq!(file.len(), 44 + 8);
        assert_eq!(i16::from_le_bytes([file[46], file[47]]), -1);
    }

    #[test]
    fn a_long_wav_is_written_in_pieces_with_nothing_lost_between_them() {
        // More than one piece and not a whole number of them.
        let stereo: Vec<i16> = (0..100_001).map(|n| (n % 65_536 - 32_768) as i16).collect();
        let mut file = Vec::new();
        write_wav(&mut file, &stereo, 192_000).unwrap();
        assert_eq!(file.len(), 44 + stereo.len() * 2);
        assert_eq!(u32::from_le_bytes(file[40..44].try_into().unwrap()) as usize, stereo.len() * 2);
        let read: Vec<i16> = file[44..].chunks_exact(2).map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]])).collect();
        assert_eq!(read, stereo);
    }

    #[test]
    fn a_ring_there_is_no_memory_for_is_not_made_and_nothing_ends() {
        // More than any computer has: refused, and said so. (Taken for
        // granted, this ended the program.)
        assert!(Rewind::new(u32::MAX, 192_000).is_none());
        // Nothing kept is nothing to save.
        let rewind = Rewind::new(1, 48_000).unwrap();
        assert!(rewind.is_empty() && rewind.last(60).0.is_empty());
        rewind.push(&[0.5, 0.5], 48_000);
        assert!(!rewind.is_empty());
    }
}
