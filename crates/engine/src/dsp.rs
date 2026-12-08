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
const GUARD_CEILING: f32 = 0.966;
/// How long the guard holds back after a peak before letting go.
const GUARD_HOLD_SECONDS: f32 = 0.005;
/// How fast it lets go: the time to cover two thirds of the way back.
const GUARD_RELEASE_SECONDS: f32 = 0.08;

/// The last thing sound passes before it leaves for a device or a cable.
/// Past full scale a sample can only be cut off, and a voice cut off at
/// every loud syllable crackles (an equaliser that lifts, a compressor's
/// make-up, several sources mixed). The guard turns the sound down by just
/// as much as its loudest moment needs, at once, and lets go smoothly: no
/// crackle, nothing added to the delay. Below the ceiling it does nothing
/// at all, bit for bit. It never allocates.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    /// How far below 1 the gain is. Kept as a depth, not as the gain, so
    /// that letting go shrinks a small number: the gain itself, so near 1,
    /// would stop moving short of it for want of precision.
    depth: f32,
    hold: u32,
    hold_frames: u32,
    /// Kept from the gain's distance to where it heads, per frame.
    release_keep: f32,
}

impl Guard {
    pub fn new(sample_rate: u32) -> Self {
        Self::with_times(sample_rate, GUARD_HOLD_SECONDS, GUARD_RELEASE_SECONDS)
    }

    /// With its own hold and release, in seconds: for trying them out.
    pub fn with_times(sample_rate: u32, hold_seconds: f32, release_seconds: f32) -> Self {
        let rate = sample_rate.max(1) as f32;
        Self {
            depth: 0.0,
            hold: 0,
            hold_frames: (rate * hold_seconds) as u32,
            release_keep: (-1.0 / (rate * release_seconds)).exp(),
        }
    }

    /// Hold interleaved stereo below full scale, in place. Gives the
    /// loudest sample as it came in, so that a caller can tell the user
    /// that the sound before it went past full scale (above 1.0).
    pub fn run(&mut self, stereo: &mut [f32]) -> f32 {
        let mut loudest = 0.0f32;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let peak = frame[0].abs().max(frame[1].abs());
            loudest = loudest.max(peak);
            if self.depth == 0.0 && peak <= GUARD_CEILING {
                continue;
            }
            let needed = if peak > GUARD_CEILING { 1.0 - GUARD_CEILING / peak } else { 0.0 };
            if needed >= self.depth {
                self.depth = needed;
                self.hold = self.hold_frames;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.depth = needed + (self.depth - needed) * self.release_keep;
                if self.depth < 1e-6 {
                    self.depth = 0.0;
                }
            }
            let gain = 1.0 - self.depth;
            frame[0] *= gain;
            frame[1] *= gain;
        }
        loudest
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

    #[test]
    fn the_guard_leaves_sound_below_full_scale_alone_and_holds_the_rest_below_it() {
        let mut guard = Guard::new(48_000);
        let quiet: Vec<f32> = (0..9600).map(|n| 0.9 * (n as f32 * 0.05).sin()).collect();
        let mut passed = quiet.clone();
        assert!(guard.run(&mut passed) < 1.0);
        assert_eq!(passed, quiet);
        // Twice past full scale: held below it, and back to nothing done
        // once the sound is quiet again.
        let mut loud: Vec<f32> = (0..9600).map(|n| 2.0 * (n as f32 * 0.05).sin()).collect();
        assert!(guard.run(&mut loud) > 1.9);
        assert!(loud.iter().all(|v| v.abs() <= GUARD_CEILING + 1e-6));
        let mut after = vec![0.0f32; 4 * 48_000];
        guard.run(&mut after);
        let mut quiet_again = quiet.clone();
        guard.run(&mut quiet_again);
        assert_eq!(quiet_again, quiet);
    }
}
