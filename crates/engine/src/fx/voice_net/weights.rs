//! The network's numbers, out of the file built into the program (made by
//! `tools/llvc.py`, which says how it is laid out).

use std::sync::OnceLock;

use super::kernel::Matrix;
use super::net::{FRAMES, HOP, INNER, LAYERS, TAIL, WIDTH, WINDOW};

/// The file: 16-bit numbers, six megabytes.
static FILE: &[u8] = include_bytes!("llvc.bin");
const MAGIC: &[u8; 8] = b"LLVCNET1";

/// Every channel brought to the same spread, then scaled and moved.
pub(super) struct Norm {
    pub(super) scale: Vec<f32>,
    pub(super) offset: Vec<f32>,
}

/// One layer of the encoder: each channel's own three-point filter, then
/// all channels mixed.
pub(super) struct Layer {
    /// The filters' points, oldest first, a row of all channels each.
    pub(super) filter: Vec<f32>,
    pub(super) filter_offset: Vec<f32>,
    pub(super) filter_norm: Norm,
    pub(super) mix: Matrix,
    pub(super) mix_norm: Norm,
}

/// Each inner channel out of two of the encoder's, or back.
pub(super) struct Pairs {
    pub(super) weights: Vec<f32>,
    pub(super) offset: Vec<f32>,
}

pub(super) struct Attention {
    pub(super) query: Matrix,
    /// Key and value side by side: they are always asked of the same rows.
    pub(super) key_value: Matrix,
    pub(super) out: Matrix,
}

pub(super) struct Weights {
    pub(super) first: Matrix,
    pub(super) label: Vec<f32>,
    pub(super) layers: Vec<Layer>,
    pub(super) to_memory: Pairs,
    pub(super) to_target: Pairs,
    pub(super) from_decoder: Pairs,
    pub(super) positions: Vec<f32>,
    pub(super) own: Attention,
    pub(super) cross: Attention,
    pub(super) wider: Matrix,
    pub(super) narrower: Matrix,
    pub(super) norms: [Norm; 3],
    pub(super) last: Matrix,
}

/// The weights, unpacked by [`warm`] once in the program's life and shared
/// by every voice; nothing until then. Never waits: the sound's thread asks.
pub(super) fn ready() -> Option<&'static Weights> {
    WEIGHTS.get()?.as_ref()
}

static WEIGHTS: OnceLock<Option<Weights>> = OnceLock::new();

/// Unpack the weights now, on the thread that asks.
pub(super) fn warm() {
    WEIGHTS.get_or_init(|| {
        Weights::read(FILE).inspect_err(|problem| log::error!("the network voice cannot be used, its weights are damaged: {problem}")).ok()
    });
}

/// A 64-bit FNV-1a, eight bytes at a time.
pub(super) fn checksum(data: &[u8]) -> u64 {
    data.chunks(8).fold(0xcbf2_9ce4_8422_2325, |sum, bytes| {
        let mut word = [0u8; 8];
        word[..bytes.len()].copy_from_slice(bytes);
        (sum ^ u64::from_le_bytes(word)).wrapping_mul(0x100_0000_01b3)
    })
}

/// The tables of the file, one after another.
struct Tables<'a> {
    left: &'a [u8],
    read: usize,
}

impl<'a> Tables<'a> {
    fn take(&mut self, bytes: usize) -> Result<&'a [u8], String> {
        let (taken, left) = self.left.split_at_checked(bytes).ok_or_else(|| format!("table {} is cut short", self.read))?;
        self.left = left;
        Ok(taken)
    }

    fn number(&mut self) -> Result<usize, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "no number")?) as usize)
    }

    fn floats(&mut self, count: usize) -> Result<Vec<f32>, String> {
        let values: Vec<f32> = self.take(count * 4)?.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        // Real weights are below thirty.
        match values.iter().all(|value| value.abs() < 1000.0) {
            true => Ok(values),
            false => Err(format!("table {} holds what is not a weight", self.read)),
        }
    }

    /// The next table, which must be `rows` by `columns`, row after row.
    fn next(&mut self, rows: usize, columns: usize) -> Result<Vec<f32>, String> {
        self.read += 1;
        let kind = self.take(1)?[0];
        let shape = (self.number()?, self.number()?);
        if shape != (rows, columns) {
            return Err(format!("table {} is {} by {}, not {rows} by {columns}", self.read, shape.0, shape.1));
        }
        match kind {
            0 => self.floats(rows * columns),
            1 => {
                let scales = self.floats(rows)?;
                let numbers = self.take(rows * columns * 2)?;
                let rows = numbers.chunks_exact(columns * 2).zip(scales);
                Ok(rows.flat_map(|(row, scale)| row.chunks_exact(2).map(move |b| scale * f32::from(i16::from_le_bytes([b[0], b[1]])))).collect())
            }
            _ => Err(format!("table {} is of an unknown kind, {kind}", self.read)),
        }
    }

    fn norm(&mut self, channels: usize) -> Result<Norm, String> {
        Ok(Norm { scale: self.next(1, channels)?, offset: self.next(1, channels)? })
    }

    fn matrix(&mut self, outputs: usize, inputs: usize) -> Result<Matrix, String> {
        let weights = self.next(outputs, inputs)?;
        Ok(Matrix::new(&weights, &self.next(1, outputs)?, inputs))
    }

    fn attention(&mut self) -> Result<Attention, String> {
        let weights = self.next(3 * INNER, INNER)?;
        let offsets = self.next(1, 3 * INNER)?;
        let (query, key_value) = weights.split_at(INNER * INNER);
        Ok(Attention {
            query: Matrix::new(query, &offsets[..INNER], INNER),
            key_value: Matrix::new(key_value, &offsets[INNER..], INNER),
            out: self.matrix(INNER, INNER)?,
        })
    }
}

impl Weights {
    pub(super) fn read(file: &[u8]) -> Result<Self, String> {
        let head = file.split_at_checked(16).ok_or("the file is cut short")?;
        let ((magic, sum), body) = (head.0.split_at(8), head.1);
        if magic != MAGIC {
            return Err("it is not a file of weights".to_owned());
        }
        if sum != checksum(body).to_le_bytes() {
            return Err("its checksum does not match".to_owned());
        }
        let mut tables = Tables { left: body, read: 0 };
        let weights = Self {
            first: Matrix::new(&tables.next(WIDTH, WINDOW)?, &[], WINDOW),
            label: tables.next(1, WIDTH)?,
            layers: (0..LAYERS)
                .map(|_| {
                    Ok(Layer {
                        filter: tables.next(3, WIDTH)?,
                        filter_offset: tables.next(1, WIDTH)?,
                        filter_norm: tables.norm(WIDTH)?,
                        mix: tables.matrix(WIDTH, WIDTH)?,
                        mix_norm: tables.norm(WIDTH)?,
                    })
                })
                .collect::<Result<_, String>>()?,
            to_memory: Pairs { weights: tables.next(INNER, 2)?, offset: tables.next(1, INNER)? },
            to_target: Pairs { weights: tables.next(INNER, 2)?, offset: tables.next(1, INNER)? },
            from_decoder: Pairs { weights: tables.next(1, WIDTH)?, offset: tables.next(1, WIDTH)? },
            positions: tables.next(2 * FRAMES, INNER)?,
            own: tables.attention()?,
            cross: tables.attention()?,
            wider: tables.matrix(WIDTH, INNER)?,
            narrower: tables.matrix(INNER, WIDTH)?,
            norms: [tables.norm(INNER)?, tables.norm(INNER)?, tables.norm(INNER)?],
            last: Matrix::new(&tables.next(HOP + TAIL, WIDTH)?, &[], WIDTH),
        };
        match tables.left.len() {
            0 => Ok(weights),
            more => Err(format!("{more} bytes too many")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `file` with its checksum made right again: what is wrong with it has
    /// to be found by the reading itself.
    fn signed(mut file: Vec<u8>) -> Vec<u8> {
        if file.len() >= 16 {
            let sum = checksum(&file[16..]).to_le_bytes();
            file[8..16].copy_from_slice(&sum);
        }
        file
    }

    #[test]
    fn damaged_weights_are_an_error_and_never_a_panic() {
        assert!(Weights::read(FILE).is_ok());
        let error = |file: &[u8]| Weights::read(file).err().expect("a damaged file was taken for a good one");
        // One bit anywhere, the checksum finds.
        for at in [0, 9, 16, 17, 21, 1000, FILE.len() / 2, FILE.len() - 1] {
            let mut file = FILE.to_vec();
            file[at] ^= 0x10;
            error(&file);
        }
        // Cut short, or with something after it, even with a right checksum.
        for keep in [0, 5, 15, 16, 17, 20, 24, 25, 30, 1000, 3_000_000, FILE.len() - 1] {
            error(&signed(FILE[..keep].to_vec()));
        }
        error(&signed([FILE, &[0; 3]].concat()));
        // A table of an unknown kind, of a huge size, and one that holds
        // what is not a number.
        for (at, bytes) in [(16, [7u8, 0, 2, 0]), (17, [255; 4]), (21, [255; 4]), (25, f32::NAN.to_le_bytes()), (25, f32::INFINITY.to_le_bytes())] {
            let mut file = FILE.to_vec();
            file[at..at + 4].copy_from_slice(&bytes);
            error(&signed(file));
        }
    }
}
