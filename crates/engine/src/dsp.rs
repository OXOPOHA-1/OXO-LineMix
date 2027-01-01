//! Sample-rate conversion used to join two audio clocks.
//!
//! Every device runs on its own crystal, so even two "48 kHz" devices drift
//! apart by a few samples per second. Each cable therefore owns a [`Resampler`]
//! whose ratio is nudged continuously to keep the buffer between the two sides
//! at a constant fill level. The same resampler also handles real rate changes
//! (44.1 kHz -> 48 kHz and so on).
//!
//! The filter is a Kaiser-windowed sinc, stored as a polyphase table and
//! linearly interpolated between phases, which gives an arbitrary and smoothly
//! variable ratio at a fixed, small cost per output frame.

/// Number of interleaved channels the engine mixes in.
pub const CHANNELS: usize = 2;

/// Taps per phase when the input rate is not higher than the output rate.
const BASE_TAPS: usize = 48;
/// Upper bound for taps when decimating heavily (e.g. 192 kHz -> 44.1 kHz).
const MAX_TAPS: usize = 256;
/// Sub-sample positions stored in the table.
const PHASES: usize = 256;
/// Kaiser window shape; ~90 dB stop-band attenuation.
const KAISER_BETA: f64 = 9.0;
/// Extra frames of input kept in the window so refills are batched.
const WINDOW_SLACK: usize = 1024;

pub struct Resampler {
    taps: usize,
    /// `(PHASES + 1) * taps` coefficients; row `p` is the filter for a
    /// sub-sample offset of `p / PHASES`.
    table: Vec<f32>,
    /// Interleaved input window.
    window: Vec<f32>,
    /// Valid frames in `window`.
    len: usize,
    /// Frame index of the first tap for the next output frame.
    pos: usize,
    /// Sub-frame position in `[0, 1)`.
    frac: f64,
}

impl Resampler {
    /// `nominal_ratio` is input frames per output frame (`in_rate / out_rate`).
    pub fn new(nominal_ratio: f64) -> Self {
        // When decimating, the cutoff moves down with the output Nyquist and
        // the filter gets proportionally longer to keep the same steepness.
        let decimation = nominal_ratio.max(1.0);
        let taps = (((BASE_TAPS as f64 * decimation).ceil() as usize + 1) & !1).min(MAX_TAPS);
        let cutoff = 1.0 / decimation;
        let table = build_table(taps, cutoff);
        Self {
            taps,
            table,
            window: vec![0.0; (taps + WINDOW_SLACK) * CHANNELS],
            len: 0,
            pos: 0,
            frac: 0.0,
        }
    }

    /// How many input frames each output frame is made from.
    pub fn taps(&self) -> usize {
        self.taps
    }

    /// Frames of input that are buffered inside the resampler and not yet
    /// fully consumed.
    pub fn buffered(&self) -> usize {
        self.len - self.pos
    }

    /// Forget all buffered input.
    pub fn reset(&mut self) {
        self.len = 0;
        self.pos = 0;
        self.frac = 0.0;
    }

    /// Fill `out` (interleaved, `CHANNELS` per frame) at `ratio` input frames
    /// per output frame. `pull` is asked for more input and returns the number
    /// of *frames* it wrote into the slice it was given.
    ///
    /// Returns the number of output frames produced. This is less than
    /// requested only when `pull` ran dry.
    pub fn process(&mut self, ratio: f64, out: &mut [f32], mut pull: impl FnMut(&mut [f32]) -> usize) -> usize {
        let taps = self.taps;
        let frames = out.len() / CHANNELS;
        let mut produced = 0;

        while produced < frames {
            if self.pos + taps > self.len {
                self.compact();
                let got = pull(&mut self.window[self.len * CHANNELS..]);
                self.len += got;
                if self.pos + taps > self.len {
                    break;
                }
            }

            let phase = self.frac * PHASES as f64;
            let index = phase as usize;
            let blend = (phase - index as f64) as f32;
            let row0 = &self.table[index * taps..(index + 1) * taps];
            let row1 = &self.table[(index + 1) * taps..(index + 2) * taps];
            let input = &self.window[self.pos * CHANNELS..(self.pos + taps) * CHANNELS];

            let mut left = 0.0f32;
            let mut right = 0.0f32;
            for ((frame, &c0), &c1) in input.chunks_exact(CHANNELS).zip(row0).zip(row1) {
                let coeff = c0 + (c1 - c0) * blend;
                left += frame[0] * coeff;
                right += frame[1] * coeff;
            }
            out[produced * CHANNELS] = left;
            out[produced * CHANNELS + 1] = right;
            produced += 1;

            self.frac += ratio;
            let whole = self.frac as usize;
            self.pos += whole;
            self.frac -= whole as f64;
        }
        produced
    }

    /// Move the unread tail of the window to the front to make room.
    fn compact(&mut self) {
        if self.pos == 0 {
            return;
        }
        // `pos` advances by at most `ceil(ratio)` per output frame and an
        // output frame is only produced while `pos + taps <= len`, so with
        // `taps` far larger than any supported ratio it never passes `len`.
        debug_assert!(self.pos <= self.len);
        self.window.copy_within(self.pos * CHANNELS..self.len * CHANNELS, 0);
        self.len -= self.pos;
        self.pos = 0;
    }
}

/// Bring a whole recording, interleaved stereo, from rate `from` to rate
/// `to` at once: for sounds read from files, which are converted before
/// they are played. The same filter as a cable's, built once for the fixed
/// ratio, so that minutes of sound take a second or two rather than minutes.
pub(crate) fn resample_all(stereo: &[f32], from: u32, to: u32) -> Vec<f32> {
    let frames_in = stereo.len() / CHANNELS;
    if from == to || frames_in == 0 || from == 0 || to == 0 {
        return stereo[..frames_in * CHANNELS].to_vec();
    }
    let ratio = from as f64 / to as f64;
    let mut resampler = Resampler::new(ratio);
    let taps = resampler.taps;
    // The filter's middle lies `lead` frames into what it reads: that much
    // silence in front lines the output up with the input, and a filter's
    // length of it behind lets the last frames out.
    let lead = taps / 2 - 1;
    let total = lead + frames_in + taps;
    let frames_out = (frames_in as f64 / ratio).ceil() as usize;
    let mut out = vec![0.0f32; frames_out * CHANNELS];
    let mut fed = 0;
    let produced = resampler.process(ratio, &mut out, |buffer| {
        let frames = (buffer.len() / CHANNELS).min(total - fed);
        for (offset, frame) in buffer[..frames * CHANNELS].chunks_exact_mut(CHANNELS).enumerate() {
            match (fed + offset).checked_sub(lead).filter(|at| *at < frames_in) {
                Some(at) => frame.copy_from_slice(&stereo[at * CHANNELS..(at + 1) * CHANNELS]),
                None => frame.fill(0.0),
            }
        }
        fed += frames;
        frames
    });
    out.truncate(produced * CHANNELS);
    out
}

fn build_table(taps: usize, cutoff: f64) -> Vec<f32> {
    let half = taps as f64 / 2.0;
    let window_norm = bessel_i0(KAISER_BETA);
    let mut table = vec![0.0f32; (PHASES + 1) * taps];
    let mut row = vec![0.0f64; taps];

    for phase in 0..=PHASES {
        let offset = phase as f64 / PHASES as f64;
        let mut sum = 0.0;
        for (k, value) in row.iter_mut().enumerate() {
            // Distance from the interpolated instant to tap `k`.
            let x = half - 1.0 + offset - k as f64;
            let t = x / half;
            let window = if t.abs() >= 1.0 { 0.0 } else { bessel_i0(KAISER_BETA * (1.0 - t * t).sqrt()) / window_norm };
            *value = cutoff * sinc(cutoff * x) * window;
            sum += *value;
        }
        // Unity gain at DC for every phase, so there is no amplitude ripple.
        for (k, value) in row.iter().enumerate() {
            table[phase * taps + k] = (value / sum) as f32;
        }
    }
    table
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Zeroth-order modified Bessel function of the first kind (power series).
fn bessel_i0(x: f64) -> f64 {
    let half = x / 2.0;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..64 {
        term *= (half / k as f64) * (half / k as f64);
        sum += term;
        if term < sum * 1e-16 {
            break;
        }
    }
    sum
}

/// Largest absolute sample value in a block.
pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |max, s| max.max(s.abs()))
}

/// Where the guard holds sound: just below full scale (-0.3 dBFS), so that
/// what comes between samples on the way to the speaker does not clip either.
pub const GUARD_CEILING: f32 = 0.966;

/// What each side counts for in the one channel a program makes of a stereo
/// recording. OpenAL Soft, which Telegram records with, adds the two sides
/// up and takes sqrt(1/2) of the sum (`ChannelConverter::convert` in its
/// `core/converter.cpp`): a voice, the same on both sides, gains 3 dB there
/// and what went past full scale was cut off, though it had left here held
/// below it. No louder than this can a program make it that keeps the
/// power; one that takes the average stays below.
const FOLD: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// How far ahead the guard looks, s: the gain glides down over this time
/// before a peak instead of cutting it. Weighed on speech through a chain of
/// effects at +2, +6 and +11 dB of overload (`examples/guard_lab.rs`) and in a
/// blind listening check: 1 ms took away the rasp of 1.0.5's guard (rasp
/// above 3 kHz -44 / -27 / -24 dB against -21 / -14 / -11), 2 ms was heard
/// no better, and no guard without look-ahead came near: the first peak of
/// each syllable has to be cut.
pub const GUARD_AHEAD_SECONDS: f32 = 0.001;
/// How long, at least, the gain stays down after a peak, s: longer than
/// one period of a low voice (110 Hz: 9 ms; 80 Hz: 12.5 ms), so
/// that it does not creep up between two pitch peaks, ripple at the pitch
/// and rasp. At most it stays a quarter longer. Not longer than that: a
/// syllable's first peak is often its loudest (the compressor before lets
/// it through), and a long hold keeps the rest of the vowel down with it,
/// heard as a dip and then a swell (20 ms: swell 2.7 dB against 2.5).
const GUARD_HOLD_SECONDS: f32 = 0.013;
/// How fast the quick part comes back once the hold is over: the time to
/// cover two thirds of the way. Quick, so that a syllable's loud start
/// does not take the rest of it down (with 60 ms its first 100 ms came out
/// 1.3 dB softer than its body at +6 dB, with 15 ms 0.8 dB; 1.0.5: 1.2).
const GUARD_RELEASE_SECONDS: f32 = 0.015;
/// The slow part: how fast it takes on an overload that goes on for two
/// hold times in a row (a syllable does, a click does not), and how fast
/// it lets go, s. It keeps the level of a loud phrase steady from syllable
/// to syllable and brings it back over a few hundred ms (a 0.5 s loud
/// phrase: back within 0.5 dB in 450 ms) instead of at once. The one
/// heard as moving the level settled over 0.2 s and let go over 1 s: the
/// voice stayed up to 0.5 dB lower on average and came back after 1.3 s.
const GUARD_SETTLE_SECONDS: f32 = 0.1;
const GUARD_RECOVER_SECONDS: f32 = 0.3;
/// The hold is kept as the loudest need in each of this many stretches.
const GUARD_STRETCHES: usize = 5;

/// A moving average of a fixed length that is exactly 0 when all it holds
/// is 0.
#[derive(Clone, Debug)]
struct Average {
    values: Vec<f64>,
    at: usize,
    sum: f64,
    busy: usize,
}

impl Average {
    fn new(length: usize) -> Self {
        Self { values: vec![0.0; length.max(1)], at: 0, sum: 0.0, busy: 0 }
    }

    #[inline]
    fn push(&mut self, value: f64) -> f64 {
        let old = self.values[self.at];
        self.busy = self.busy + usize::from(value != 0.0) - usize::from(old != 0.0);
        self.sum += value - old;
        self.values[self.at] = value;
        self.at = (self.at + 1) % self.values.len();
        if self.busy == 0 {
            self.sum = 0.0;
        }
        self.sum / self.values.len() as f64
    }

    fn clear(&mut self) {
        self.values.fill(0.0);
        (self.at, self.sum, self.busy) = (0, 0.0, 0);
    }
}

/// The last thing sound passes before it leaves for a device or a cable.
/// Past full scale a sample can only be cut off, and a voice cut off at
/// every loud syllable crackles (an equaliser that lifts, a compressor's
/// make-up, several sources mixed). The guard delays the sound by
/// [`GUARD_AHEAD_SECONDS`] and, before a peak gets out, turns it down along
/// a smooth S-curve that arrives at what the peak needs as it gets out; it
/// keeps that for longer than a pitch period and lets go smoothly. Below
/// the ceiling the sound comes out as it went in, bit for bit, only later.
/// It allocates only when made.
#[derive(Clone, Debug)]
pub struct Guard {
    ahead: usize,
    /// Hold the two sides folded into one below the ceiling too (see
    /// [`Guard::hold_folded`]).
    folded: bool,
    /// The delayed sound, interleaved, `ahead` frames round.
    delayed: Vec<f32>,
    delayed_at: usize,
    /// The deepest need over the last `ahead + 1` frames or a little more,
    /// kept as two stretches of that length.
    ahead_now: f32,
    ahead_before: f32,
    ahead_left: usize,
    /// The deepest need in each stretch of the hold, the one at
    /// `stretch_at` running now.
    stretches: [f32; GUARD_STRETCHES],
    stretch_at: usize,
    stretch_left: usize,
    stretch_frames: usize,
    /// The deepest need in the hold-long window running now and in the
    /// two before it: an overload in both of those lasts.
    windows: [f32; 3],
    window_left: usize,
    window_frames: usize,
    /// How far below 1 the gain heads, before the glide, as the quick and
    /// the slow part. Kept as depths, not as the gain, so that letting go
    /// shrinks a small number: the gain itself, so near 1, would stop
    /// moving short of it.
    quick: f32,
    slow: f32,
    /// Per frame: what the quick part keeps of its way back, what the slow
    /// part takes of its way down and keeps of its way back.
    release_keep: f32,
    settle_take: f32,
    recover_keep: f32,
    /// Two moving averages of the depth, half the look-ahead each: the
    /// glide, an S-curve that reaches each peak's depth in time (every
    /// depth it averages was taken over a span reaching that peak).
    glide: [Average; 2],
}

impl Guard {
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(1) as f32;
        let ahead = ((rate * GUARD_AHEAD_SECONDS) as usize).max(1);
        let keep = |seconds: f32| (-1.0 / (rate * seconds).max(1.0)).exp();
        let stretch_frames = ((rate * GUARD_HOLD_SECONDS / (GUARD_STRETCHES - 1) as f32) as usize).max(1);
        let window_frames = stretch_frames * (GUARD_STRETCHES - 1);
        Self {
            ahead,
            folded: false,
            delayed: vec![0.0; ahead * CHANNELS],
            delayed_at: 0,
            ahead_now: 0.0,
            ahead_before: 0.0,
            ahead_left: ahead + 1,
            stretches: [0.0; GUARD_STRETCHES],
            stretch_at: 0,
            stretch_left: stretch_frames,
            stretch_frames,
            windows: [0.0; 3],
            window_left: window_frames,
            window_frames,
            quick: 0.0,
            slow: 0.0,
            release_keep: keep(GUARD_RELEASE_SECONDS),
            settle_take: 1.0 - keep(GUARD_SETTLE_SECONDS),
            recover_keep: keep(GUARD_RECOVER_SECONDS),
            // Lengths `a` and `b` with `a + b - 1 = ahead`.
            glide: [Average::new(ahead / 2 + 1), Average::new(ahead - ahead / 2)],
        }
    }

    /// How late the sound comes out, in frames.
    pub fn delay_frames(&self) -> usize {
        self.ahead
    }

    /// Whether the sound is to stay below the ceiling as well once a
    /// program has folded its two sides into one (see [`FOLD`]): for a
    /// cable that carries a voice, which programs record into one channel.
    /// What is quieter than that comes out untouched all the same. May
    /// change while sound runs.
    pub fn hold_folded(&mut self, folded: bool) {
        self.folded = folded;
    }

    /// How loud a frame is to whoever takes it.
    #[inline]
    fn top_of(&self, left: f32, right: f32) -> f32 {
        let sides = left.abs().max(right.abs());
        if self.folded { sides.max((left + right).abs() * FOLD) } else { sides }
    }

    /// Forget all sound held, as when an output starts again.
    pub fn clear(&mut self) {
        self.delayed.fill(0.0);
        self.delayed_at = 0;
        (self.ahead_now, self.ahead_before, self.ahead_left) = (0.0, 0.0, self.ahead + 1);
        self.stretches = [0.0; GUARD_STRETCHES];
        (self.stretch_at, self.stretch_left) = (0, self.stretch_frames);
        (self.windows, self.window_left) = ([0.0; 3], self.window_frames);
        (self.quick, self.slow) = (0.0, 0.0);
        self.glide.iter_mut().for_each(Average::clear);
    }

    /// Hold interleaved stereo below full scale, in place, `delay_frames`
    /// late. Gives the loudest sample as it came in, so that a caller can
    /// tell the user that the sound before it went past full scale.
    pub fn run(&mut self, stereo: &mut [f32]) -> f32 {
        let mut loudest = 0.0f32;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            loudest = loudest.max(frame[0].abs().max(frame[1].abs()));
            let peak = self.top_of(frame[0], frame[1]);
            let need = if peak > GUARD_CEILING { 1.0 - GUARD_CEILING / peak } else { 0.0 };
            self.ahead_now = self.ahead_now.max(need);
            self.ahead_left -= 1;
            if self.ahead_left == 0 {
                self.ahead_before = self.ahead_now;
                self.ahead_now = 0.0;
                self.ahead_left = self.ahead + 1;
            }
            // What the next `ahead + 1` frames to get out ask for at most.
            let ahead = self.ahead_now.max(self.ahead_before);
            let depth = if self.quick == 0.0 && self.slow == 0.0 && ahead == 0.0 { 0.0 } else { self.hold(ahead) };
            let [first, second] = &mut self.glide;
            let glided = second.push(first.push(f64::from(depth)));
            let slot = self.delayed_at * CHANNELS;
            let (left, right) = (self.delayed[slot], self.delayed[slot + 1]);
            self.delayed[slot] = frame[0];
            self.delayed[slot + 1] = frame[1];
            self.delayed_at = (self.delayed_at + 1) % self.ahead;
            if self.glide[1].busy == 0 {
                frame[0] = left;
                frame[1] = right;
            } else {
                let mut gain = 1.0 - glided as f32;
                // Far past full scale (+60 dB and more) the depth, so near 1,
                // keeps too few digits to land on the ceiling by itself.
                let top = self.top_of(left, right);
                if top * gain > GUARD_CEILING {
                    gain = GUARD_CEILING / top;
                }
                frame[0] = left * gain;
                frame[1] = right * gain;
            }
        }
        loudest
    }

    /// The depth for a frame whose look-ahead asks for `need`: at once down
    /// to it, held, then let go.
    #[inline]
    fn hold(&mut self, need: f32) -> f32 {
        let here = &mut self.stretches[self.stretch_at];
        *here = here.max(need);
        self.stretch_left -= 1;
        self.windows[0] = self.windows[0].max(need);
        self.window_left -= 1;
        if self.window_left == 0 {
            self.windows = [0.0, self.windows[0], self.windows[1]];
            self.window_left = self.window_frames;
        }
        let lasting = self.windows[1].min(self.windows[2]);
        if self.stretch_left == 0 {
            self.stretch_at = (self.stretch_at + 1) % GUARD_STRETCHES;
            self.stretches[self.stretch_at] = 0.0;
            self.stretch_left = self.stretch_frames;
        }
        let held = self.stretches.iter().fold(0.0f32, |most, v| most.max(*v));
        self.quick = if held >= self.quick { held } else { held + (self.quick - held) * self.release_keep };
        if lasting > self.slow {
            self.slow += (lasting - self.slow) * self.settle_take;
        } else {
            self.slow = lasting + (self.slow - lasting) * self.recover_keep;
        }
        let depth = self.quick.max(self.slow);
        // Back at exactly 1 once the rest is a step of 0.0001 dB, far below
        // hearing.
        if depth < 1e-5 && need == 0.0 {
            (self.quick, self.slow) = (0.0, 0.0);
            self.stretches = [0.0; GUARD_STRETCHES];
            self.windows = [0.0; 3];
            return 0.0;
        }
        depth
    }
}

/// Tells the log, at most once in a while for one output, that its sound
/// went past full scale and the guard had to hold it back: the cause of a
/// "crackle" is then plain to see (a chain that lifts too much).
pub struct OverloadNote {
    place: String,
    last: Option<std::time::Instant>,
    loudest: f32,
}

impl OverloadNote {
    pub fn new(place: impl Into<String>) -> Self {
        Self { place: place.into(), last: None, loudest: 0.0 }
    }

    /// The loudest sample of a block as it came to the guard.
    pub fn report(&mut self, loudest: f32) {
        if loudest <= 1.0 {
            return;
        }
        self.loudest = self.loudest.max(loudest);
        let now = std::time::Instant::now();
        if self.last.is_none_or(|last| now.duration_since(last).as_secs() >= 5) {
            log::warn!(
                "overload at {}: the sound went {:+.1} dB past full scale and was held back; lower what lifts it",
                self.place,
                20.0 * self.loudest.log10()
            );
            self.last = Some(now);
            self.loudest = 0.0;
        }
    }
}

/// How long a gain takes to glide to a new value: long enough that a mute,
/// an unmute or a jump in volume never clicks, short enough to feel instant.
pub const RAMP_SECONDS: f32 = 0.008;

/// A gain that moves to each new value in a straight line over
/// [`RAMP_SECONDS`] instead of jumping, however the audio is cut into
/// blocks. It never allocates, so it can live on a realtime thread. The
/// value it arrives at is exactly the one it was given.
#[derive(Clone, Copy, Debug)]
pub struct Ramp {
    current: f32,
    target: f32,
    /// Change per frame while on the way.
    step: f32,
    /// Frames the whole way takes.
    frames: f32,
}

impl Ramp {
    /// A ramp at rest at `value`, for audio at `sample_rate`.
    pub fn new(sample_rate: u32, value: f32) -> Self {
        Self { current: value, target: value, step: 0.0, frames: (sample_rate as f32 * RAMP_SECONDS).max(1.0) }
    }

    /// Head for `target`; the way there takes the full ramp time from
    /// wherever the gain is now.
    pub fn set(&mut self, target: f32) {
        if target != self.target {
            self.target = target;
            self.step = (target - self.current) / self.frames;
        }
    }

    /// Be at `value` at once, at rest.
    pub fn jump(&mut self, value: f32) {
        self.current = value;
        self.target = value;
        self.step = 0.0;
    }

    /// The gain right now.
    pub fn value(&self) -> f32 {
        self.current
    }

    /// Whether the gain has arrived where it was sent.
    pub fn is_settled(&self) -> bool {
        self.current == self.target
    }

    fn advance(&mut self) -> f32 {
        if self.current != self.target {
            let next = self.current + self.step;
            let passed = if self.step > 0.0 { next >= self.target } else { next <= self.target };
            self.current = if passed || self.step == 0.0 { self.target } else { next };
        }
        self.current
    }

    /// Multiply interleaved stereo frames by the gain, gliding as it goes.
    pub fn apply(&mut self, stereo: &mut [f32]) {
        if self.is_settled() {
            let gain = self.current;
            if gain != 1.0 {
                stereo.iter_mut().for_each(|sample| *sample *= gain);
            }
            return;
        }
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let gain = self.advance();
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ratio: f64, in_rate: f64, freq: f64, out_frames: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(ratio);
        let mut n = 0u64;
        let mut out = vec![0.0f32; out_frames * CHANNELS];
        let mut done = 0;
        while done < out_frames {
            let end = (done + 480).min(out_frames);
            let got = resampler.process(ratio, &mut out[done * CHANNELS..end * CHANNELS], |buf| {
                // Deliver input in uneven packets, like a real device does.
                let frames = (buf.len() / CHANNELS).min(441);
                for frame in buf[..frames * CHANNELS].chunks_exact_mut(CHANNELS) {
                    let v = (2.0 * std::f64::consts::PI * freq * n as f64 / in_rate).sin() as f32;
                    frame[0] = v;
                    frame[1] = -v;
                    n += 1;
                }
                frames
            });
            assert!(got > 0, "resampler made no progress");
            done += got;
        }
        out
    }

    /// RMS error against the ideal sine, after fitting amplitude and phase.
    fn residual(out: &[f32], out_rate: f64, freq: f64) -> (f64, f64) {
        let skip = 2000;
        let left: Vec<f64> = out.chunks_exact(CHANNELS).skip(skip).map(|f| f[0] as f64).collect();
        let w = 2.0 * std::f64::consts::PI * freq / out_rate;
        let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, y) in left.iter().enumerate() {
            let (s, c) = (w * i as f64).sin_cos();
            ss += s * s;
            cc += c * c;
            sc += s * c;
            ys += y * s;
            yc += y * c;
        }
        let det = ss * cc - sc * sc;
        let a = (ys * cc - yc * sc) / det;
        let b = (yc * ss - ys * sc) / det;
        let mut err = 0.0;
        for (i, y) in left.iter().enumerate() {
            let (s, c) = (w * i as f64).sin_cos();
            let d = y - (a * s + b * c);
            err += d * d;
        }
        ((a * a + b * b).sqrt(), (err / left.len() as f64).sqrt())
    }

    #[test]
    fn drift_compensation_is_transparent() {
        // Two 48 kHz clocks that disagree by 300 ppm.
        let ratio = 1.0003;
        for freq in [100.0, 1000.0, 10000.0, 18000.0] {
            let out = run(ratio, 48000.0, freq, 48000);
            let (amplitude, error) = residual(&out, 48000.0 / ratio, freq);
            assert!((amplitude - 1.0).abs() < 0.01, "{freq} Hz amplitude {amplitude}");
            assert!(error < 1e-3, "{freq} Hz error {error}");
        }
    }

    #[test]
    fn upsampling_44k_to_48k() {
        let ratio = 44100.0 / 48000.0;
        for freq in [440.0, 5000.0, 15000.0] {
            let out = run(ratio, 44100.0, freq, 48000);
            let (amplitude, error) = residual(&out, 48000.0, freq);
            assert!((amplitude - 1.0).abs() < 0.01, "{freq} Hz amplitude {amplitude}");
            assert!(error < 1e-3, "{freq} Hz error {error}");
        }
    }

    #[test]
    fn downsampling_96k_to_48k_removes_aliases() {
        let ratio = 2.0;
        let out = run(ratio, 96000.0, 1000.0, 48000);
        let (amplitude, error) = residual(&out, 48000.0, 1000.0);
        assert!((amplitude - 1.0).abs() < 0.01, "amplitude {amplitude}");
        assert!(error < 1e-3, "error {error}");

        // 30 kHz is above the 24 kHz output Nyquist and must not fold back.
        let out = run(ratio, 96000.0, 30000.0, 48000);
        let level = peak(&out[4000..]);
        assert!(level < 0.01, "alias level {level}");
    }

    #[test]
    fn a_whole_recording_is_brought_to_another_rate_in_step() {
        // A sine taken from one rate to another: as long as it should be,
        // at its level, not shifted in time, the sides kept apart.
        let freq = 1000.0;
        for (from, to) in [(44100u32, 48000u32), (96000, 48000), (24000, 48000)] {
            let input: Vec<f32> = (0..from)
                .flat_map(|n| {
                    let v = (2.0 * std::f64::consts::PI * freq * n as f64 / from as f64).sin() as f32 * 0.5;
                    [v, -v]
                })
                .collect();
            let out = resample_all(&input, from, to);
            assert_eq!(out.len() / CHANNELS, to as usize, "{from} -> {to}");
            for (n, frame) in out.chunks_exact(CHANNELS).enumerate().skip(1000).take(to as usize - 2000) {
                let want = (2.0 * std::f64::consts::PI * freq * n as f64 / to as f64).sin() as f32 * 0.5;
                assert!((frame[0] - want).abs() < 5e-3 && (frame[1] + want).abs() < 5e-3, "{from} -> {to}, frame {n}: {frame:?} for {want}");
            }
        }
        // The same rate is left alone.
        let few = [0.25f32, -0.25, 0.5, -0.5];
        assert_eq!(resample_all(&few, 48000, 48000), few);
    }

    #[test]
    fn opposite_channels_stay_separate() {
        let out = run(1.0001, 48000.0, 1000.0, 9600);
        for frame in out.chunks_exact(CHANNELS).skip(2000) {
            assert!((frame[0] + frame[1]).abs() < 1e-5);
        }
    }

    /// Run a steady signal through a ramp in blocks of `block` frames,
    /// changing the target at the given frames, and return the left channel.
    fn ramped(start: f32, changes: &[(usize, f32)], frames: usize, block: usize) -> Vec<f32> {
        let mut ramp = Ramp::new(48000, start);
        let mut out = Vec::new();
        let mut done = 0;
        while done < frames {
            for (at, target) in changes {
                if *at == done {
                    ramp.set(*target);
                }
            }
            let mut buffer = vec![0.5f32; block * CHANNELS];
            ramp.apply(&mut buffer);
            out.extend(buffer.chunks_exact(CHANNELS).map(|frame| frame[0]));
            done += block;
        }
        out
    }

    fn largest_step(samples: &[f32]) -> f32 {
        samples.windows(2).fold(0.0f32, |max, pair| max.max((pair[1] - pair[0]).abs()))
    }

    #[test]
    fn a_ramp_glides_over_a_few_milliseconds_and_arrives_exactly() {
        // Mute, unmute, and a jump in volume, in blocks small and large.
        for block in [32, 480, 1024] {
            let out = ramped(1.0, &[(0, 0.0), (block * 20, 1.0), (block * 40, 3.0)], block * 60, block);
            // A jump of 0.5 (the whole signal) spread over 8 ms at 48 kHz
            // is 0.0013 per frame; nothing comes near a click.
            assert!(largest_step(&out) < 0.005, "block {block}: step {}", largest_step(&out));
            // Every level is the one asked for, exactly, once the ramp is done.
            assert_eq!(out[block * 20 - 1], 0.0);
            assert_eq!(out[block * 40 - 1], 0.5);
            assert_eq!(*out.last().unwrap(), 1.5);
        }
        // The way takes the ramp time: about 384 frames at 48 kHz.
        let out = ramped(0.0, &[(0, 1.0)], 960, 32);
        let arrived = out.iter().position(|v| *v == 0.5).unwrap();
        assert!((380..=390).contains(&arrived), "arrived after {arrived} frames");
        // A change of mind half-way turns round where the gain is, without a jump.
        let out = ramped(0.0, &[(0, 1.0), (192, 0.0)], 960, 32);
        assert!(largest_step(&out) < 0.005);
        assert_eq!(*out.last().unwrap(), 0.0);
    }

    #[test]
    fn a_settled_ramp_leaves_unity_alone_and_scales_otherwise() {
        let mut ramp = Ramp::new(48000, 1.0);
        let mut buffer = [0.25f32, -0.5];
        ramp.apply(&mut buffer);
        assert_eq!(buffer, [0.25, -0.5]);
        let mut ramp = Ramp::new(48000, 0.5);
        ramp.apply(&mut buffer);
        assert_eq!(buffer, [0.125, -0.25]);
        assert!(ramp.is_settled());
        assert_eq!(ramp.value(), 0.5);
    }

    const RATES: [u32; 7] = [8_000, 22_050, 44_100, 48_000, 96_000, 192_000, 384_000];

    /// Stereo through a guard in blocks of `block` frames.
    fn guarded(guard: &mut Guard, stereo: &[f32], block: usize) -> Vec<f32> {
        let mut out = stereo.to_vec();
        for chunk in out.chunks_mut(block * CHANNELS) {
            guard.run(chunk);
        }
        out
    }

    /// A voice-like tone: a fundamental and seven harmonics falling off,
    /// the same on both sides, peaking at `peak`.
    fn voiced(rate: u32, hz: f32, seconds: f32, peak: f32) -> Vec<f32> {
        let frames = (rate as f32 * seconds) as usize;
        let wave = |n: usize| (1..=8).map(|k| (std::f32::consts::TAU * hz * k as f32 * n as f32 / rate as f32).sin() / k as f32).sum::<f32>();
        let top = (0..rate as usize).map(|n| wave(n).abs()).fold(0.0f32, f32::max);
        (0..frames).flat_map(|n| [wave(n) * peak / top, wave(n) * peak / top]).collect()
    }

    /// Pseudo-random numbers in [-1, 1), the same every run.
    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    }

    /// The guard's gain on each frame of the input, in dB, where the sound
    /// is loud enough to tell (the output is `delay` frames late).
    fn gain_db(input: &[f32], output: &[f32], delay: usize) -> Vec<Option<f32>> {
        input
            .chunks_exact(CHANNELS)
            .zip(output[delay * CHANNELS..].chunks_exact(CHANNELS))
            .map(|(i, o)| (i[0].abs() > 0.05).then(|| 20.0 * (o[0] / i[0]).log10()))
            .collect()
    }

    #[test]
    fn the_guard_delays_sound_up_to_the_ceiling_by_what_it_reports_and_leaves_it_alone() {
        for rate in RATES {
            let mut guard = Guard::new(rate);
            let delay = guard.delay_frames();
            assert_eq!(delay, ((rate as f32 * GUARD_AHEAD_SECONDS) as usize).max(1), "{rate} Hz");
            // A lone sample comes out exactly `delay` frames later.
            let mut click = vec![0.0f32; 4 * delay * CHANNELS + 2];
            click[0] = 0.5;
            click[1] = -0.25;
            let out = guarded(&mut guard, &click, 7);
            assert_eq!(out.iter().position(|v| *v != 0.0), Some(delay * CHANNELS), "{rate} Hz");
            assert_eq!((out[delay * CHANNELS], out[delay * CHANNELS + 1]), (0.5, -0.25));
            // Noise and a tone reaching the ceiling exactly, never past it:
            // what comes out is what went in, bit for bit, `delay` later.
            let mut guard = Guard::new(rate);
            let mut seed = 7;
            let mut quiet: Vec<f32> = (0..rate as usize).flat_map(|_| [GUARD_CEILING * noise(&mut seed), 0.5 * noise(&mut seed)]).collect();
            quiet.extend(voiced(rate, 100.0, 0.5, GUARD_CEILING).iter().map(|v| v.clamp(-GUARD_CEILING, GUARD_CEILING)));
            quiet.extend([GUARD_CEILING, -GUARD_CEILING, GUARD_CEILING, GUARD_CEILING]);
            let tail = vec![0.0f32; delay * CHANNELS];
            let out = guarded(&mut guard, &[quiet.clone(), tail.clone()].concat(), 480);
            assert_eq!(out[delay * CHANNELS..], quiet[..], "{rate} Hz");
            // Twice past full scale: held below it, and back to nothing
            // done once the sound has been quiet for a few seconds (the slow
            // part comes back from 6 dB to 0.0001 dB in 3.2 s).
            let mut loud = voiced(rate, 100.0, 1.0, 2.0);
            assert!(guard.run(&mut loud) > 1.9);
            assert!(loud.iter().all(|v| v.abs() <= GUARD_CEILING * (1.0 + 1e-6)), "{rate} Hz");
            guarded(&mut guard, &vec![0.0; 4 * rate as usize * CHANNELS], 480);
            let out = guarded(&mut guard, &[quiet.clone(), tail].concat(), 333);
            assert_eq!(out[delay * CHANNELS..], quiet[..], "{rate} Hz, after an overload");
        }
    }

    #[test]
    fn a_voice_folded_into_one_channel_is_not_cut_off_there() {
        let folded = |stereo: &[f32]| stereo.chunks_exact(CHANNELS).fold(0.0f32, |m, f| m.max(((f[0] + f[1]) * FOLD).abs()));
        for rate in RATES {
            // A voice 10 dB past full scale, the same on both sides, comes
            // out of the plain guard fit for two ears and 2.7 dB past full
            // scale for a program that makes one channel of them.
            let loud = voiced(rate, 110.0, 1.0, 3.2);
            assert!(folded(&guarded(&mut Guard::new(rate), &loud, 480)) > 1.3, "{rate} Hz");
            let mut guard = Guard::new(rate);
            guard.hold_folded(true);
            let delay = guard.delay_frames();
            let out = guarded(&mut guard, &loud, 480);
            assert!(folded(&out) <= GUARD_CEILING * (1.0 + 1e-6), "{rate} Hz: {}", folded(&out));
            assert!(folded(&out) > GUARD_CEILING * 0.99, "{rate} Hz: held further down than needed, {}", folded(&out));
            // What fits passes bit for bit: a voice below it, and a sound at
            // the ceiling on one side, or the other way up on the other.
            let mut fits = voiced(rate, 110.0, 0.3, GUARD_CEILING * FOLD * 0.999);
            fits.extend([GUARD_CEILING, 0.0, 0.0, -GUARD_CEILING, GUARD_CEILING, -GUARD_CEILING]);
            fits.extend(vec![0.0; delay * CHANNELS]);
            let mut guard = Guard::new(rate);
            guard.hold_folded(true);
            let out = guarded(&mut guard, &fits, 333);
            assert_eq!(out[delay * CHANNELS..], fits[..fits.len() - delay * CHANNELS], "{rate} Hz");
            // Asked for while sound runs, it holds from the next frame out.
            let mut guard = Guard::new(rate);
            guarded(&mut guard, &loud, 480);
            guard.hold_folded(true);
            assert!(folded(&guarded(&mut guard, &loud, 480)) <= GUARD_CEILING * (1.0 + 1e-6), "{rate} Hz, switched while it runs");
        }
    }

    #[test]
    fn nothing_leaves_the_guard_above_the_ceiling() {
        for rate in RATES {
            let frames = rate as usize / 2;
            let mut seed = 99;
            let cases: Vec<Vec<f32>> = vec![
                // Noise with rare spikes of +80 dB, one side only.
                (0..frames)
                    .flat_map(|n| {
                        let spike = if n % 997 == 0 { 1e4 } else { 1.0 };
                        [noise(&mut seed) * 3.0 * spike, noise(&mut seed) * 0.1]
                    })
                    .collect(),
                // A ramp that grows on every frame: a new peak each time.
                (0..frames).flat_map(|n| [n as f32 * 1e-3, -(n as f32) * 1e-3]).collect(),
                // Full-size steps of alternating sign.
                (0..frames).flat_map(|n| if n % 2 == 0 { [50.0, -50.0] } else { [-50.0, 50.0] }).collect(),
                // A voiced tone growing to +40 dB, then a click on top.
                voiced(rate, 100.0, 0.5, 1.0)
                    .chunks_exact(CHANNELS)
                    .enumerate()
                    .flat_map(|(n, f)| {
                        let grow = 1.0 + 99.0 * n as f32 / frames as f32;
                        let click = if n == frames / 2 { 1e4 } else { 0.0 };
                        [f[0] * grow + click, f[1] * grow]
                    })
                    .collect(),
            ];
            for (case, input) in cases.iter().enumerate() {
                for block in [1, 64, 480] {
                    let out = guarded(&mut Guard::new(rate), input, block);
                    let top = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                    assert!(top <= GUARD_CEILING * (1.0 + 1e-6), "{rate} Hz, case {case}, block {block}: {top}");
                }
            }
        }
    }

    #[test]
    fn an_overloaded_voice_is_held_down_without_rippling_at_its_pitch() {
        // 1.0.5's guard held a peak for 5 ms only: on a voice of 100 Hz the
        // gain crept back up between two pitch peaks and the next one was
        // cut again, every period. Now, once down, the gain stays put
        // across pitch periods, down to 80 Hz.
        for rate in [44_100, 48_000, 96_000, 192_000] {
            for hz in [80.0, 100.0, 150.0] {
                let input = voiced(rate, hz, 1.5, 2.0);
                let mut guard = Guard::new(rate);
                let delay = guard.delay_frames();
                let out = guarded(&mut guard, &[input.clone(), vec![0.0; delay * CHANNELS]].concat(), 480);
                let settled = rate as usize / 2;
                let gains: Vec<f32> = gain_db(&input, &out, delay)[settled..].iter().flatten().copied().collect();
                let (low, high) = gains.iter().fold((f32::MAX, f32::MIN), |(l, h), g| (l.min(*g), h.max(*g)));
                assert!(high - low < 0.01, "{rate} Hz, {hz} Hz voice: the gain moves by {} dB", high - low);
                // Down by what the peaks need and no more.
                assert!((high + 20.0 * (2.0 / GUARD_CEILING).log10()).abs() < 0.05, "{rate} Hz, {hz} Hz voice: {high} dB");
            }
        }
    }

    #[test]
    fn a_lone_click_lets_the_voice_back_at_once_and_a_loud_phrase_smoothly() {
        for rate in [44_100, 48_000, 96_000, 192_000] {
            let ms = |n: f32| (rate as f32 * n / 1000.0) as usize;
            // A voice below the ceiling with a 1 ms click 6 dB past it.
            let mut input = voiced(rate, 110.0, 1.0, 0.5);
            for n in ms(200.0)..ms(201.0) {
                input[n * CHANNELS] += 1.5;
            }
            let mut guard = Guard::new(rate);
            let delay = guard.delay_frames();
            let out = guarded(&mut guard, &[input.clone(), vec![0.0; delay * CHANNELS]].concat(), 480);
            let gains = gain_db(&input, &out, delay);
            let worst_after = |from: usize| gains[from..].iter().flatten().fold(0.0f32, |m, g| m.min(*g));
            // Back within 0.5 dB 100 ms after it, and all the way within
            // 300 ms: nothing of the click lingers.
            assert!(worst_after(ms(300.0)) > -0.5, "{rate} Hz: {} dB 100 ms after a click", worst_after(ms(300.0)));
            assert!(worst_after(ms(500.0)) > -0.01, "{rate} Hz: {} dB 300 ms after a click", worst_after(ms(500.0)));

            // Half a second of voice 6 dB past the ceiling, then 6 dB below.
            let input: Vec<f32> = voiced(rate, 110.0, 2.0, 1.0)
                .chunks_exact(CHANNELS)
                .enumerate()
                .flat_map(|(n, f)| if n < ms(500.0) { [f[0] * 2.0, f[1] * 2.0] } else { [f[0] * 0.5, f[1] * 0.5] })
                .collect();
            let mut guard = Guard::new(rate);
            let out = guarded(&mut guard, &[input.clone(), vec![0.0; delay * CHANNELS]].concat(), 480);
            let level = |at: usize| {
                let (a, b) = (at..at + ms(20.0)).fold((0.0f64, 0.0f64), |(a, b), n| {
                    (a + f64::from(out[(n + delay) * CHANNELS]).powi(2), b + f64::from(input[n * CHANNELS]).powi(2))
                });
                (10.0 * (a / b).log10()) as f32
            };
            // The level does not jump back the moment the phrase ends...
            assert!(level(ms(550.0)) < -1.0, "{rate} Hz: {} dB 50 ms after a loud phrase", level(ms(550.0)));
            // ...it comes back smoothly, no faster than 1.5 dB in 20 ms...
            let steps: Vec<f32> = (0..40).map(|k| level(ms(500.0 + 20.0 * (k + 1) as f32)) - level(ms(500.0 + 20.0 * k as f32))).collect();
            assert!(steps.iter().all(|s| s.abs() < 1.5), "{rate} Hz: {steps:?}");
            // ...back within 0.5 dB in 700 ms and within 0.1 dB in 1.3 s.
            assert!(level(ms(1200.0)) > -0.5, "{rate} Hz: {} dB 700 ms after a loud phrase", level(ms(1200.0)));
            assert!(level(ms(1800.0)) > -0.1, "{rate} Hz: {} dB 1.3 s after a loud phrase", level(ms(1800.0)));
        }
    }
}
