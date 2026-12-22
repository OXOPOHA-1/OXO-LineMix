//! The network itself: LLVC's streaming form, written again in Rust from its
//! published code (KoeAI/LLVC, `model.py`, the variant without the extra
//! layers before the encoder). Thirteen milliseconds go in, with two more
//! around them, and thirteen come out.
//!
//! What happens to a chunk:
//! 1. each of its thirteen frames, a window of 48 samples every 16, is
//!    turned into 512 numbers by a bank of filters;
//! 2. the encoder: eight layers, each looking back twice as far as the one
//!    before (the last sees half a second), every channel filtered on its
//!    own and then all of them mixed;
//! 3. the decoder, at half the width: each frame gathers what it needs from
//!    the chunk and the one before it ("attention"), first in what it
//!    decodes, then in what the encoder heard;
//! 4. what comes out is a mask: the first step's numbers are multiplied by
//!    it and laid down as sound again, 80 samples a frame, overlapping.
//!
//! Every layer keeps the past it looks back at, so nothing is worked out
//! twice, and nothing here asks for memory after [`Net::new`].

use super::kernel::Way;
use super::weights::{Attention, Norm, Pairs, Weights};

/// Samples from one frame to the next, and in the window a frame sees.
pub(super) const HOP: usize = 16;
pub(super) const WINDOW: usize = 3 * HOP;
/// Frames in a chunk, and the samples they stand for.
pub(super) const FRAMES: usize = 13;
pub(super) const STEP: usize = FRAMES * HOP;
/// Samples a chunk needs around its own: one hop before and one after.
pub(super) const AROUND: usize = WINDOW - HOP;
/// Numbers a frame is made of in the encoder and in the decoder.
pub(super) const WIDTH: usize = 512;
pub(super) const INNER: usize = 256;
pub(super) const LAYERS: usize = 8;
/// Samples a frame's sound goes on after its own hop.
pub(super) const TAIL: usize = 4 * HOP;
/// The frames the decoder sees: the chunk's and the chunk's before it.
const SEEN: usize = 2 * FRAMES;
/// The attention is split into this many, each over its own numbers.
const HEADS: usize = 8;
const HEAD: usize = INNER / HEADS;
/// Added to a variance before dividing by it, as where the network was made.
const EPSILON: f32 = 1e-5;
/// Chunks of silence after which nothing in the network changes any more:
/// the encoder looks back 510 frames, its last layer keeps 269 more and the
/// decoder a chunk.
pub(super) const SETTLED: usize = (510 + 269) / FRAMES + 3;

/// The past one encoder layer looks back at, and the chunk at hand.
struct Past {
    frames: Vec<f32>,
    /// How far back the layer's middle point looks, frames.
    apart: usize,
    /// Where the next chunk goes, in frames.
    at: usize,
}

impl Past {
    fn new(layer: usize) -> Self {
        let apart = 1 << layer;
        Self { frames: vec![0.0; (2 * apart + FRAMES) * WIDTH], apart, at: 0 }
    }

    fn len(&self) -> usize {
        2 * self.apart + FRAMES
    }

    /// The frame `ahead` frames after where the chunk at hand starts, `back`
    /// frames before it.
    fn frame(&self, ahead: usize, back: usize) -> &[f32] {
        let at = (self.at + ahead + self.len() - back) % self.len();
        &self.frames[at * WIDTH..(at + 1) * WIDTH]
    }
}

pub(super) struct Net {
    way: Way,
    past: Vec<Past>,
    /// What the encoder made of the last two chunks, and what the decoder
    /// was asked to work on, each at the decoder's width.
    memory: Vec<f32>,
    target: Vec<f32>,
    /// Sound already laid down past the end of the last chunk.
    tail: [f32; TAIL],
    /// Room to work in.
    heard: Vec<f32>,
    coded: Vec<f32>,
    filtered: Vec<f32>,
    mixed: Vec<f32>,
    decoded: Vec<f32>,
    asked: Vec<f32>,
    seen: Vec<f32>,
    keys: Vec<f32>,
    gathered: Vec<f32>,
    laid: Vec<f32>,
}

impl Net {
    pub(super) fn new() -> Self {
        Self::with_way(Way::best())
    }

    pub(super) fn with_way(way: Way) -> Self {
        let room = |frames: usize, width: usize| vec![0.0f32; frames * width];
        Self {
            way,
            past: (0..LAYERS).map(Past::new).collect(),
            memory: room(SEEN, INNER),
            target: room(SEEN, INNER),
            tail: [0.0; TAIL],
            heard: room(FRAMES, WIDTH),
            coded: room(FRAMES, WIDTH),
            filtered: room(FRAMES, WIDTH),
            mixed: room(FRAMES, WIDTH),
            decoded: room(FRAMES, INNER),
            asked: room(FRAMES, INNER),
            seen: room(SEEN, INNER),
            keys: room(SEEN, 2 * INNER),
            gathered: room(FRAMES, INNER),
            laid: room(FRAMES, HOP + TAIL),
        }
    }

    /// Forget all the sound so far.
    pub(super) fn clear(&mut self) {
        for past in &mut self.past {
            past.frames.fill(0.0);
            past.at = 0;
        }
        self.memory.fill(0.0);
        self.target.fill(0.0);
        self.tail = [0.0; TAIL];
    }

    /// One chunk of sound at 16 kHz: `sound` is the chunk with [`HOP`]
    /// samples before it and after it.
    pub(super) fn run(&mut self, weights: &Weights, sound: &[f32; STEP + AROUND], out: &mut [f32; STEP]) {
        let way = self.way;
        weights.first.multiply(way, sound, HOP, FRAMES, &mut self.heard);
        positive(&mut self.heard);
        self.encode(weights);
        self.decode(weights);
        // The mask, back at the encoder's width, and the sound through it.
        let frames = self.heard.chunks_exact_mut(WIDTH).zip(self.coded.chunks_exact(WIDTH)).zip(self.decoded.chunks_exact(INNER));
        for ((heard, coded), decoded) in frames {
            let pairs = &weights.from_decoder;
            for (n, heard) in heard.iter_mut().enumerate() {
                let mask = (pairs.weights[n] * decoded[n / 2] + pairs.offset[n]).max(0.0);
                *heard *= weights.label[n] * coded[n] + mask;
            }
        }
        weights.last.multiply(way, &self.heard, WIDTH, FRAMES, &mut self.laid);
        let mut sum = [0.0f32; STEP + TAIL];
        sum[..TAIL].copy_from_slice(&self.tail);
        for (frame, laid) in self.laid.chunks_exact(HOP + TAIL).enumerate() {
            for (sum, laid) in sum[frame * HOP..].iter_mut().zip(laid) {
                *sum += laid;
            }
        }
        for (out, sum) in out.iter_mut().zip(&sum) {
            *out = sum.tanh();
        }
        self.tail.copy_from_slice(&sum[STEP..]);
    }

    /// `heard` through the eight layers into `coded`.
    fn encode(&mut self, weights: &Weights) {
        self.coded.copy_from_slice(&self.heard);
        for (layer, past) in weights.layers.iter().zip(&mut self.past) {
            let len = past.len();
            for (ahead, frame) in self.coded.chunks_exact(WIDTH).enumerate() {
                let at = (past.at + ahead) % len;
                past.frames[at * WIDTH..(at + 1) * WIDTH].copy_from_slice(frame);
            }
            let (oldest, newer) = layer.filter.split_at(WIDTH);
            let (middle, newest) = newer.split_at(WIDTH);
            for (ahead, frame) in self.filtered.chunks_exact_mut(WIDTH).enumerate() {
                let (a, b, c) = (past.frame(ahead, 2 * past.apart), past.frame(ahead, past.apart), past.frame(ahead, 0));
                for (n, value) in frame.iter_mut().enumerate() {
                    *value = oldest[n] * a[n] + middle[n] * b[n] + newest[n] * c[n] + layer.filter_offset[n];
                }
            }
            past.at = (past.at + FRAMES) % len;
            normalise(&layer.filter_norm, &mut self.filtered);
            positive(&mut self.filtered);
            layer.mix.multiply(self.way, &self.filtered, WIDTH, FRAMES, &mut self.mixed);
            normalise(&layer.mix_norm, &mut self.mixed);
            for (coded, mixed) in self.coded.iter_mut().zip(&self.mixed) {
                *coded += mixed.max(0.0);
            }
        }
    }

    /// `coded` through the decoder into `decoded`, at its width.
    fn decode(&mut self, weights: &Weights) {
        // The chunk before moves to the front, this one comes after it.
        let newest = FRAMES * INNER;
        self.memory.copy_within(newest.., 0);
        self.target.copy_within(newest.., 0);
        let halves = |pairs: &Pairs, label: Option<&[f32]>, coded: &[f32], out: &mut [f32]| {
            for (coded, out) in coded.chunks_exact(WIDTH).zip(out.chunks_exact_mut(INNER)) {
                for (n, out) in out.iter_mut().enumerate() {
                    let (left, right) = match label {
                        Some(label) => (label[2 * n] * coded[2 * n], label[2 * n + 1] * coded[2 * n + 1]),
                        None => (coded[2 * n], coded[2 * n + 1]),
                    };
                    *out = (pairs.weights[2 * n] * left + pairs.weights[2 * n + 1] * right + pairs.offset[n]).max(0.0);
                }
            }
        };
        halves(&weights.to_memory, None, &self.coded, &mut self.memory[newest..]);
        halves(&weights.to_target, Some(&weights.label), &self.coded, &mut self.target[newest..]);
        // Each frame in what is being decoded, then in what was heard. The
        // place of a frame among the 26 is told by a pattern added to it.
        for ((seen, target), place) in self.seen.iter_mut().zip(&self.target).zip(&weights.positions) {
            *seen = target + place;
        }
        self.decoded.copy_from_slice(&self.seen[newest..]);
        self.attend(&weights.own, &weights.norms[0]);
        for ((seen, memory), place) in self.seen.iter_mut().zip(&self.memory).zip(&weights.positions) {
            *seen = memory + place;
        }
        self.attend(&weights.cross, &weights.norms[1]);
        // Each frame on its own.
        weights.wider.multiply(self.way, &self.decoded, INNER, FRAMES, &mut self.mixed);
        positive(&mut self.mixed);
        weights.narrower.multiply(self.way, &self.mixed, WIDTH, FRAMES, &mut self.gathered);
        add(&mut self.decoded, &self.gathered);
        normalise(&weights.norms[2], &mut self.decoded);
    }

    /// Each frame of `decoded` gathers from the frames of `seen`, the more
    /// from those that match what it asks for, and keeps what it gathered.
    fn attend(&mut self, attention: &Attention, norm: &Norm) {
        attention.query.multiply(self.way, &self.decoded, INNER, FRAMES, &mut self.asked);
        attention.key_value.multiply(self.way, &self.seen, INNER, SEEN, &mut self.keys);
        let calm = 1.0 / (HEAD as f32).sqrt();
        for (asked, out) in self.asked.chunks_exact(INNER).zip(self.mixed.chunks_exact_mut(INNER)) {
            for head in 0..HEADS {
                let (asked, out) = (&asked[head * HEAD..][..HEAD], &mut out[head * HEAD..][..HEAD]);
                let mut shares = [0.0f32; SEEN];
                for (share, keys) in shares.iter_mut().zip(self.keys.chunks_exact(2 * INNER)) {
                    *share = dot(asked, &keys[head * HEAD..][..HEAD]) * calm;
                }
                let most = shares.iter().copied().fold(f32::MIN, f32::max);
                let mut sum = 0.0;
                for share in &mut shares {
                    *share = (*share - most).exp();
                    sum += *share;
                }
                out.fill(0.0);
                for (share, keys) in shares.iter().zip(self.keys.chunks_exact(2 * INNER)) {
                    let share = share / sum;
                    for (out, value) in out.iter_mut().zip(&keys[INNER + head * HEAD..][..HEAD]) {
                        *out += share * value;
                    }
                }
            }
        }
        attention.out.multiply(self.way, &self.mixed, INNER, FRAMES, &mut self.gathered);
        add(&mut self.decoded, &self.gathered);
        normalise(norm, &mut self.decoded);
    }
}

fn positive(values: &mut [f32]) {
    for value in values {
        *value = value.max(0.0);
    }
}

fn add(values: &mut [f32], more: &[f32]) {
    for (value, more) in values.iter_mut().zip(more) {
        *value += more;
    }
}

/// Sums side by side: added up one after another, each would wait for the
/// one before.
#[inline]
fn lanes(count: usize, mut value: impl FnMut(usize) -> f32) -> f32 {
    let mut sums = [0.0f32; 16];
    for start in (0..count).step_by(16) {
        for (lane, sum) in sums.iter_mut().enumerate() {
            *sum += value(start + lane);
        }
    }
    sums.iter().sum()
}

#[inline]
pub(super) fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0f32; 16];
    let (mut a, mut b) = (a.chunks_exact(16), b.chunks_exact(16));
    for (a, b) in (&mut a).zip(&mut b) {
        for ((sum, a), b) in sums.iter_mut().zip(a).zip(b) {
            *sum += a * b;
        }
    }
    let rest: f32 = a.remainder().iter().zip(b.remainder()).map(|(a, b)| a * b).sum();
    sums.iter().sum::<f32>() + rest
}

/// Each frame brought to a mean of zero and a spread of one over its
/// channels, then scaled and moved.
fn normalise(norm: &Norm, frames: &mut [f32]) {
    let width = norm.scale.len();
    for frame in frames.chunks_exact_mut(width) {
        let mean = lanes(width, |n| frame[n]) / width as f32;
        let spread = lanes(width, |n| (frame[n] - mean) * (frame[n] - mean)) / width as f32;
        let turn = 1.0 / (spread + EPSILON).sqrt();
        for ((value, scale), offset) in frame.iter_mut().zip(&norm.scale).zip(&norm.offset) {
            *value = (*value - mean) * turn * scale + offset;
        }
    }
}
