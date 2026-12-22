//! The output guard weighed on a voice chain taken from a configuration:
//! the recording goes through the chain (plugins left out) at the input
//! gains that make it overload the output by +2, +6 and +11 dB after the
//! link gain, then through the guard of 1.0.5, the guard now, and the
//! look-ahead variants of it that were tried on the way. Writes the results
//! as 24-bit WAV at their true level, with a report of what each did beyond
//! turning the sound down and how much it moved the level:
//! `cargo run --release --example guard_lab -- <config.json> <block id> <in.wav> <out folder> [link gain] [variants]`.

use std::fmt::Write as _;
use std::io::Write as _;

use linemix_engine::dsp::{GUARD_CEILING, Guard};
use linemix_engine::{ChainShared, ChainSpec, ChainState};

/// The guard as it was in 1.0.5: instant catch, 5 ms hold, 80 ms release.
struct OldGuard {
    depth: f32,
    hold: u32,
    hold_frames: u32,
    release_keep: f32,
}

impl OldGuard {
    fn new(rate: u32) -> Self {
        Self { depth: 0.0, hold: 0, hold_frames: (rate as f32 * 0.005) as u32, release_keep: (-1.0 / (rate as f32 * 0.08)).exp() }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(2) {
            let peak = frame[0].abs().max(frame[1].abs());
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
    }
}

fn read_wav(path: &str) -> (Vec<f32>, u32) {
    let bytes = std::fs::read(path).expect("read the recording");
    let (mut at, mut rate, mut channels, mut bits, mut samples) = (12usize, 0u32, 1usize, 32u16, Vec::new());
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        if id == b"fmt " {
            channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            samples = match bits {
                24 => body.chunks_exact(3).map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0).collect(),
                _ => body.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect(),
            };
        }
        at += 8 + size + size % 2;
    }
    (samples.chunks_exact(channels).map(|f| f[0]).collect(), rate)
}

/// Mono, 24-bit, at the level given: what comes out of the output.
fn write_wav24(path: &str, mono: &[f32], rate: u32) {
    let data: Vec<u8> = mono
        .iter()
        .flat_map(|v| {
            let n = (f64::from(*v) * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            let b = n.to_le_bytes();
            [b[0], b[1], b[2]]
        })
        .collect();
    let mut head = Vec::new();
    head.extend_from_slice(b"RIFF");
    head.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    head.extend_from_slice(&16u32.to_le_bytes());
    head.extend_from_slice(&1u16.to_le_bytes());
    head.extend_from_slice(&1u16.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&(rate * 3).to_le_bytes());
    head.extend_from_slice(&3u16.to_le_bytes());
    head.extend_from_slice(&24u16.to_le_bytes());
    head.extend_from_slice(b"data");
    head.extend_from_slice(&(data.len() as u32).to_le_bytes());
    let mut file = std::fs::File::create(path).expect("create");
    file.write_all(&head).and_then(|()| file.write_all(&data)).expect("write");
}

/// The chain's slots as saved, plugins left out, with a change applied.
fn chain(slots: &[serde_json::Value], change: &dyn Fn(&mut Vec<serde_json::Value>)) -> ChainSpec {
    let mut slots: Vec<serde_json::Value> = slots.iter().filter(|slot| slot["effect"]["type"] != "plugin").cloned().collect();
    change(&mut slots);
    serde_json::from_value(serde_json::json!({ "slots": slots })).expect("chain")
}

/// Through the chain in 10 ms blocks; gives the left channel (the input is
/// mono, both sides are the same).
fn run_chain(spec: &ChainSpec, mono: &[f32], gain: f32, rate: u32) -> Vec<f32> {
    let shared = ChainShared::new();
    shared.set(spec);
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    let mut stereo: Vec<f32> = mono.iter().flat_map(|v| [v * gain, v * gain]).collect();
    for block in stereo.chunks_mut(rate as usize / 100 * 2) {
        state.process(&shared, block);
    }
    stereo.chunks_exact(2).map(|f| f[0]).collect()
}

fn peak(audio: &[f32]) -> f32 {
    audio.iter().fold(0.0f32, |m, v| m.max(v.abs()))
}

fn db(v: f64) -> f64 {
    20.0 * v.max(1e-12).log10()
}

/// Zero-phase one-pole low-pass (forward then backward).
fn smooth(x: &[f64], hz: f64, rate: u32) -> Vec<f64> {
    let keep = (-std::f64::consts::TAU * hz / f64::from(rate)).exp();
    let mut y = x.to_vec();
    let mut s = y.first().copied().unwrap_or(0.0);
    for v in y.iter_mut() {
        s = *v + (s - *v) * keep;
        *v = s;
    }
    let mut s = y.last().copied().unwrap_or(0.0);
    for v in y.iter_mut().rev() {
        s = *v + (s - *v) * keep;
        *v = s;
    }
    y
}

/// Fourth-order Butterworth-like high-pass (two second-order sections).
fn high_pass(x: &[f64], hz: f64, rate: u32) -> Vec<f64> {
    let w = std::f64::consts::TAU * hz / f64::from(rate);
    let mut y = x.to_vec();
    for q in [0.541_196, 1.306_563] {
        let alpha = w.sin() / (2.0 * q);
        let cos = w.cos();
        let a0 = 1.0 + alpha;
        let (b0, b1, b2) = ((1.0 + cos) / 2.0 / a0, -(1.0 + cos) / a0, (1.0 + cos) / 2.0 / a0);
        let (a1, a2) = (-2.0 * cos / a0, (1.0 - alpha) / a0);
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for v in y.iter_mut() {
            let out = b0 * *v + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
            x2 = x1;
            x1 = *v;
            y2 = y1;
            y1 = out;
            *v = out;
        }
    }
    y
}

/// A look-ahead guard with every choice open, for trying them out; with
/// the guard's own choices it must give what [`Guard`] gives, bit for bit
/// (checked in `main`).
#[derive(Clone, Copy, Debug)]
struct Shape {
    /// Look-ahead, s.
    ahead: f32,
    /// The glide down: one moving average as long as the look-ahead (a
    /// straight ramp), or two of half that each (an S-curve).
    s_curve: bool,
    /// The gain stays down for at least this long after a peak, s; the
    /// most it stays is this plus a quarter of it.
    hold: f32,
    /// Time to cover two thirds of the way back once the hold is over, s.
    release: f32,
    /// A slow part (settle, recover, s) that takes on an overload lasting
    /// two stretches of the hold; `None`: no slow part.
    slow: Option<(f32, f32)>,
}

struct Average {
    values: Vec<f64>,
    at: usize,
    sum: f64,
    busy: usize,
}

impl Average {
    fn new(length: usize) -> Self {
        Self { values: vec![0.0; length], at: 0, sum: 0.0, busy: 0 }
    }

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
}

const STRETCHES: usize = 5;

struct LabGuard {
    shape: Shape,
    delay: usize,
    delayed: Vec<f32>,
    delayed_at: usize,
    window_now: f32,
    window_before: f32,
    window_left: usize,
    stretches: [f32; STRETCHES],
    stretch_at: usize,
    stretch_left: usize,
    stretch_frames: usize,
    /// The deepest need in the hold window running now and in the two
    /// before it: an overload in two windows in a row lasts.
    long: [f32; 3],
    long_left: usize,
    long_frames: usize,
    quick: f32,
    slow: f32,
    release_keep: f32,
    settle_take: f32,
    recover_keep: f32,
    glide: Vec<Average>,
}

impl LabGuard {
    fn new(rate: u32, shape: Shape) -> Self {
        let r = rate as f32;
        let delay = ((r * shape.ahead) as usize).max(1);
        let keep = |s: f32| (-1.0 / (r * s).max(1.0)).exp();
        let stretch_frames = ((r * shape.hold / (STRETCHES - 1) as f32) as usize).max(1);
        let glide =
            if shape.s_curve { vec![Average::new(delay / 2 + 1), Average::new(delay - delay / 2 + 1 - 1)] } else { vec![Average::new(delay + 1)] };
        let (settle, recover) = shape.slow.unwrap_or((0.0, 1.0));
        Self {
            shape,
            delay,
            delayed: vec![0.0; delay * 2],
            delayed_at: 0,
            window_now: 0.0,
            window_before: 0.0,
            window_left: delay + 1,
            stretches: [0.0; STRETCHES],
            stretch_at: 0,
            stretch_left: stretch_frames,
            stretch_frames,
            long: [0.0; 3],
            long_left: stretch_frames * (STRETCHES - 1),
            long_frames: stretch_frames * (STRETCHES - 1),
            quick: 0.0,
            slow: 0.0,
            release_keep: keep(shape.release),
            settle_take: if shape.slow.is_some() { 1.0 - keep(settle) } else { 0.0 },
            recover_keep: keep(recover),
            glide,
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(2) {
            let peak = frame[0].abs().max(frame[1].abs());
            let need = if peak > GUARD_CEILING { 1.0 - GUARD_CEILING / peak } else { 0.0 };
            self.window_now = self.window_now.max(need);
            self.window_left -= 1;
            if self.window_left == 0 {
                self.window_before = self.window_now;
                self.window_now = 0.0;
                self.window_left = self.delay + 1;
            }
            let ahead = self.window_now.max(self.window_before);
            let depth = if self.quick == 0.0 && self.slow == 0.0 && ahead == 0.0 { 0.0 } else { self.step(ahead) };
            let mut glided = f64::from(depth);
            for average in &mut self.glide {
                glided = average.push(glided);
            }
            let slot = self.delayed_at * 2;
            let (left, right) = (self.delayed[slot], self.delayed[slot + 1]);
            self.delayed[slot] = frame[0];
            self.delayed[slot + 1] = frame[1];
            self.delayed_at = (self.delayed_at + 1) % self.delay;
            if self.glide.last().unwrap().busy == 0 {
                frame[0] = left;
                frame[1] = right;
            } else {
                let mut gain = 1.0 - glided as f32;
                let top = left.abs().max(right.abs());
                if top * gain > GUARD_CEILING {
                    gain = GUARD_CEILING / top;
                }
                frame[0] = left * gain;
                frame[1] = right * gain;
            }
        }
    }

    fn step(&mut self, need: f32) -> f32 {
        let s = &mut self.stretches;
        s[self.stretch_at] = s[self.stretch_at].max(need);
        self.stretch_left -= 1;
        self.long[0] = self.long[0].max(need);
        self.long_left -= 1;
        if self.long_left == 0 {
            self.long = [0.0, self.long[0], self.long[1]];
            self.long_left = self.long_frames;
        }
        let lasting = self.long[1].min(self.long[2]);
        if self.stretch_left == 0 {
            self.stretch_at = (self.stretch_at + 1) % STRETCHES;
            s[self.stretch_at] = 0.0;
            self.stretch_left = self.stretch_frames;
        }
        let held = s.iter().fold(0.0f32, |m, v| m.max(*v));
        self.quick = if held >= self.quick { held } else { held + (self.quick - held) * self.release_keep };
        if self.shape.slow.is_some() {
            if lasting > self.slow {
                self.slow += (lasting - self.slow) * self.settle_take;
            } else {
                self.slow = lasting + (self.slow - lasting) * self.recover_keep;
            }
        }
        let depth = self.quick.max(self.slow);
        if depth < 1e-5 && need == 0.0 {
            self.quick = 0.0;
            self.slow = 0.0;
            self.stretches = [0.0; STRETCHES];
            self.long = [0.0; 3];
            return 0.0;
        }
        depth
    }
}

#[derive(Default, Clone)]
struct Measures {
    /// Cuts: the gain fell on a sample pinned at the ceiling, per second,
    /// and those deeper than 0.5 dB.
    cuts_per_s: f64,
    deep_per_s: f64,
    /// The gain's movement faster than 20 Hz while it works, dB rms.
    ripple_db: f64,
    /// What the output has above 3 kHz that the input turned down by the
    /// 20 Hz-smooth gain has not, dB below the output's own.
    rasp_hf_db: f64,
    /// Turn-down: mean over voiced time, dB.
    mean_db: f64,
    /// How fast the smooth level moves while voiced, dB per second.
    move_db_s: f64,
    /// At the start of each overloaded syllable: how much deeper the level
    /// goes in its first 60 ms than over the 150-400 ms after (a dip, then
    /// a swell), dB, and how long until it is within 0.5 dB of that, ms.
    swell_db: f64,
    swell_ms: f64,
    /// How much more the first 100 ms of an overloaded syllable is turned
    /// down than its body (150-400 ms): its attack made softer, dB.
    soft_db: f64,
    onsets: usize,
}

/// Compare what came into the guard (`pre`) with what left it (`post`,
/// `delay` frames later); the guard only multiplies by a gain.
fn measure(pre: &[f32], post: &[f32], delay: usize, rate: u32) -> Measures {
    let n = pre.len().min(post.len().saturating_sub(delay));
    let mut gain = vec![1.0f64; n];
    let mut last = 1.0;
    for i in 0..n {
        if pre[i].abs() > 1e-3 {
            last = f64::from(post[i + delay]) / f64::from(pre[i]);
        }
        gain[i] = last;
    }
    let smooth_gain = smooth(&gain, 20.0, rate);
    let smooth_db: Vec<f64> = smooth_gain.iter().map(|g| db(*g)).collect();
    let window = rate as usize / 100;
    let rms: Vec<f64> = pre.chunks(window).map(|c| (c.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / c.len() as f64).sqrt()).collect();
    let loudest = rms.iter().cloned().fold(0.0, f64::max);
    let voiced = |i: usize| rms[i / window] > loudest * 0.01;
    let mut m = Measures::default();
    // Cuts.
    let top = f64::from(GUARD_CEILING) * (1.0 - 1e-5);
    let (mut count, mut deep, mut i) = (0usize, 0usize, 1usize);
    while i < n {
        if gain[i] < gain[i - 1] * (1.0 - 1e-7) && f64::from(post[i + delay].abs()) >= top {
            let (before, mut lowest, mut end, mut j) = (gain[i - 1], gain[i], i, i);
            while j < n && j <= end + 3 {
                if gain[j] < gain[j - 1] * (1.0 - 1e-7) && f64::from(post[j + delay].abs()) >= top {
                    lowest = lowest.min(gain[j]);
                    end = j;
                }
                j += 1;
            }
            count += 1;
            deep += usize::from(db(before / lowest) > 0.5);
            i = end + 1;
        } else {
            i += 1;
        }
    }
    let seconds = n as f64 / f64::from(rate);
    m.cuts_per_s = count as f64 / seconds;
    m.deep_per_s = deep as f64 / seconds;
    // Ripple, rasp, turn-down, movement.
    let (mut ripple, mut ripple_n, mut sum, mut moved, mut voiced_n) = (0.0f64, 0usize, 0.0f64, 0.0f64, 0usize);
    let mut error = vec![0.0f64; n];
    let mut out = vec![0.0f64; n];
    for i in 0..n {
        out[i] = f64::from(post[i + delay]);
        error[i] = out[i] - f64::from(pre[i]) * smooth_gain[i];
        if voiced(i) {
            sum -= smooth_db[i];
            voiced_n += 1;
            if i > 0 {
                moved += (smooth_db[i] - smooth_db[i - 1]).abs();
            }
            if gain[i] < 0.999_99 || smooth_gain[i] < 0.999_99 {
                ripple += (db(gain[i]) - smooth_db[i]).powi(2);
                ripple_n += 1;
            }
        }
    }
    m.ripple_db = (ripple / ripple_n.max(1) as f64).sqrt();
    m.mean_db = sum / voiced_n.max(1) as f64;
    m.move_db_s = moved * f64::from(rate) / voiced_n.max(1) as f64;
    let power = |x: &[f64]| x.iter().map(|v| v * v).sum::<f64>().max(1e-30);
    m.rasp_hf_db = 10.0 * (power(&high_pass(&error, 3000.0, rate)) / power(&high_pass(&out, 3000.0, rate))).log10();
    // Syllable starts: the level goes down after 100 ms of none.
    let ms = |v: f64| (v * f64::from(rate) / 1000.0) as usize;
    let (mut quiet_since, mut i) = (0usize, 0usize);
    let (mut swell, mut length, mut soft) = (0.0f64, 0.0f64, 0.0f64);
    while i + ms(400.0) < n {
        if smooth_db[i] > -0.1 {
            i += 1;
            continue;
        }
        if i - quiet_since >= ms(100.0) || quiet_since == 0 {
            let dip_at = (i..i + ms(60.0)).max_by(|a, b| smooth_db[*b].total_cmp(&smooth_db[*a])).unwrap();
            let body: Vec<f64> = (i + ms(150.0)..i + ms(400.0)).filter(|k| voiced(*k)).map(|k| -smooth_db[k]).collect();
            if !body.is_empty() {
                let body = body.iter().sum::<f64>() / body.len() as f64;
                let dip = -smooth_db[dip_at];
                let back = (dip_at..i + ms(400.0)).find(|k| -smooth_db[*k] <= body + 0.5).unwrap_or(i + ms(400.0));
                swell += (dip - body).max(0.0);
                soft += (i..i + ms(100.0)).map(|k| -smooth_db[k]).sum::<f64>() / ms(100.0) as f64 - body;
                length += (back - i) as f64 * 1000.0 / f64::from(rate);
                m.onsets += 1;
            }
        }
        // Skip to where the level is back up.
        while i < n && smooth_db[i] <= -0.1 {
            i += 1;
        }
        quiet_since = i;
    }
    m.swell_db = swell / m.onsets.max(1) as f64;
    m.swell_ms = length / m.onsets.max(1) as f64;
    m.soft_db = soft / m.onsets.max(1) as f64;
    m
}

/// A steady 110 Hz voiced tone with a 1 ms click on top at 0.5 s, and
/// 2.5 times louder from 3.0 to 3.5 s: how long until the level is back
/// within 0.5 dB after each, ms.
fn recoveries(rate: u32, run: &mut dyn FnMut(&mut [f32]), delay: usize) -> (f64, f64) {
    let r = rate as f32;
    let tone = |n: usize| (1..=8).map(|k| (std::f32::consts::TAU * 110.0 * k as f32 * n as f32 / r).sin() / k as f32).sum::<f32>() * 0.3;
    let total = 6 * rate as usize;
    let (at, width) = (rate as usize / 2, rate as usize / 1000);
    let mono: Vec<f32> = (0..total)
        .map(|n| {
            let click = if n >= at && n < at + width { 1.4 * (std::f32::consts::PI * (n - at) as f32 / width as f32).sin() } else { 0.0 };
            let loud = if (3 * rate as usize..7 * rate as usize / 2).contains(&n) { 2.5 } else { 1.0 };
            tone(n) * loud + click
        })
        .collect();
    let out = guarded(&mono, run);
    let period = rate as usize / 110 + 1;
    let level_at = |n: usize| {
        let (a, b) = (n..n + period).fold((0.0f64, 0.0f64), |(a, b), i| (a + f64::from(out[i + delay]).powi(2), b + f64::from(mono[i]).powi(2)));
        10.0 * (a / b).log10()
    };
    let back = |from: usize| {
        (from..(from + 2 * rate as usize).min(total - period - delay))
            .step_by(period)
            .find(|n| level_at(*n) > -0.5)
            .map_or(f64::NAN, |n| (n - from) as f64 * 1000.0 / f64::from(rate))
    };
    (back(at + width), back(7 * rate as usize / 2))
}

fn heading() -> String {
    format!(
        "{:<34} {:>6} {:>7} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6} {:>7} {:>7}",
        "", "deep/s", "rasp>3k", "ripple", "mean", "move", "swell", "swell", "soft", "click", "phrase"
    ) + &format!(
        "\n{:<34} {:>6} {:>7} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6} {:>7} {:>7}",
        "", "", "dB", "dB rms", "dB", "dB/s", "dB", "ms", "dB", "ms", "ms"
    )
}

fn line(name: &str, m: &Measures, back: (f64, f64)) -> String {
    format!(
        "{:<34} {:>6.1} {:>7.1} {:>7.3} {:>6.2} {:>6.2} {:>6.2} {:>6.0} {:>6.2} {:>7.0} {:>7.0}",
        name, m.deep_per_s, m.rasp_hf_db, m.ripple_db, m.mean_db, m.move_db_s, m.swell_db, m.swell_ms, m.soft_db, back.0, back.1
    )
}

/// Through a guard in 10 ms blocks at 48 kHz-sized steps, stereo as an
/// output has it; gives the left channel.
fn guarded(mono: &[f32], run: &mut dyn FnMut(&mut [f32])) -> Vec<f32> {
    let mut stereo: Vec<f32> = mono.iter().flat_map(|v| [*v, *v]).collect();
    for block in stereo.chunks_mut(960) {
        run(block);
    }
    stereo.chunks_exact(2).map(|f| f[0]).collect()
}

/// A guard to weigh: how it runs and the delay it adds.
type Runner = (Box<dyn FnMut(&mut [f32])>, usize);

fn lab(rate: u32, shape: Shape) -> Runner {
    let mut g = LabGuard::new(rate, shape);
    let delay = g.delay;
    (Box::new(move |b: &mut [f32]| g.run(b)), delay)
}

/// The variants tried, by name; the first three go to the WAV files.
fn variants() -> Vec<(&'static str, Shape)> {
    let base = Shape { ahead: 0.001, s_curve: false, hold: 0.013, release: 0.03, slow: None };
    vec![
        ("A: as heard (15/60 ms, slow 0.2/1 s)", Shape { hold: 0.015, release: 0.06, slow: Some((0.2, 1.0)), ..base }),
        ("B: no slow part, 15/60 ms", Shape { hold: 0.015, release: 0.06, ..base }),
        ("C: hold 13 ms, release 30 ms", base),
        ("D: hold 13 ms, release 15 ms", Shape { release: 0.015, ..base }),
        ("E: hold 13 ms, release 60 ms", Shape { release: 0.06, ..base }),
        ("F: hold 20 ms, release 30 ms", Shape { hold: 0.02, ..base }),
        ("G: C, light slow 0.1/0.15 s", Shape { slow: Some((0.1, 0.15)), ..base }),
        ("H: C, S-curve glide", Shape { s_curve: true, ..base }),
        ("I: C, 2 ms look-ahead", Shape { ahead: 0.002, ..base }),
        ("J: hold 13 ms, release 45 ms", Shape { release: 0.045, ..base }),
        ("K: release 15 ms, slow 0.05/0.2 s", Shape { release: 0.015, slow: Some((0.05, 0.2)), ..base }),
        ("L: release 15 ms, slow 0.1/0.3 s", Shape { release: 0.015, slow: Some((0.1, 0.3)), ..base }),
        ("M: release 30 ms, slow 0.05/0.3 s", Shape { slow: Some((0.05, 0.3)), ..base }),
        ("N: hold 16 ms, release 15 ms", Shape { hold: 0.016, release: 0.015, ..base }),
        ("H2: C with S-curve", Shape { s_curve: true, ..base }),
        ("K2: K with S-curve", Shape { release: 0.015, slow: Some((0.05, 0.2)), s_curve: true, ..base }),
        ("L2: L with S-curve", Shape { release: 0.015, slow: Some((0.1, 0.3)), s_curve: true, ..base }),
        ("L3: L2, slow 0.15/0.3 s", Shape { release: 0.015, slow: Some((0.15, 0.3)), s_curve: true, ..base }),
        ("L4: L2, slow 0.1/0.5 s", Shape { release: 0.015, slow: Some((0.1, 0.5)), s_curve: true, ..base }),
        ("L5: L2, release 25 ms", Shape { release: 0.025, slow: Some((0.1, 0.3)), s_curve: true, ..base }),
        ("B2: B with S-curve", Shape { hold: 0.015, release: 0.06, s_curve: true, ..base }),
    ]
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [config, block, input, folder, rest @ ..] = arguments.as_slice() else {
        eprintln!("usage: guard_lab <config.json> <block id> <in.wav> <out folder> [link gain] [variants]");
        std::process::exit(2);
    };
    let link: f32 = rest.first().and_then(|v| v.parse().ok()).unwrap_or(0.72);
    let all = rest.iter().any(|v| v == "variants");
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(config).expect("read config")).expect("parse config");
    let id: u64 = block.parse().expect("block id");
    let slots: Vec<serde_json::Value> = ["sources", "sinks", "cables", "links", "blocks"]
        .iter()
        .flat_map(|group| value[group].as_array().cloned().unwrap_or_default())
        .find(|item| item["id"].as_u64() == Some(id))
        .and_then(|item| item["fx"]["slots"].as_array().cloned())
        .expect("no chain with that id");
    let (mono, rate) = read_wav(input);
    let spec = chain(&slots, &|_| {});
    let mut report = String::new();
    let _ = writeln!(
        report,
        "input {input}: {:.1} s at {rate} Hz, peak {:.1} dBFS; link gain {link}",
        mono.len() as f64 / f64::from(rate),
        db(f64::from(peak(&mono)))
    );
    let _ = writeln!(report, "cuts: the gain fell on a sample pinned at the ceiling, per second; deep: those over 0.5 dB");
    let _ = writeln!(report, "rasp>3k: what is not the input turned down smoothly (20 Hz), above 3 kHz, dB below the output's own");
    let _ = writeln!(
        report,
        "ripple: the gain's movement faster than 20 Hz while it works; mean: turn-down over voiced time; move: how fast the smooth level moves while voiced"
    );
    let _ = writeln!(
        report,
        "swell: at each overloaded syllable start, how much deeper the level goes in the first 60 ms than over 150-400 ms after, and how long until within 0.5 dB of that"
    );
    let _ = writeln!(report, "click / phrase: a 110 Hz tone, back within 0.5 dB after a 1 ms click, and after 0.5 s 2.5x louder\n");

    // The guard itself must be the lab's chosen shape, bit for bit.
    let chosen = Shape { ahead: 0.001, s_curve: true, hold: 0.013, release: 0.015, slow: Some((0.1, 0.3)) };
    let shapes = variants();
    let _ = writeln!(report, "final: {chosen:?}\n");
    let mut text = String::new();
    for target in [2.0f64, 6.0, 11.0] {
        let (gain, pre) = calibrate(&spec, &mono, link, target, rate);
        let tag = format!("over{:02}", target as u32);
        let _ =
            writeln!(report, "== {tag}: input gain {:+.2} dB, out of the chain x link {:+.2} dBFS", db(f64::from(gain)), db(f64::from(peak(&pre))));
        let _ = writeln!(report, "{}", heading());
        let scale = GUARD_CEILING / peak(&pre);
        let reference: Vec<f32> = pre.iter().map(|v| v * scale).collect();
        write_wav24(&format!("{folder}/{tag}_pre.wav"), &reference, rate);

        let mut old = OldGuard::new(rate);
        let post = guarded(&pre, &mut |b| old.run(b));
        let mut old = OldGuard::new(rate);
        let _ = writeln!(report, "{}", line("1.0.5", &measure(&pre, &post, 0, rate), recoveries(rate, &mut |b| old.run(b), 0)));
        write_wav24(&format!("{folder}/{tag}_old.wav"), &post, rate);

        let mut guard = Guard::new(rate);
        let delay = guard.delay_frames();
        let post = guarded(&pre, &mut |b| {
            guard.run(b);
        });
        let (mut check, _) = lab(rate, chosen);
        assert!(guarded(&pre, &mut *check) == post, "the guard is not the lab's chosen shape");
        let mut guard = Guard::new(rate);
        let started = std::time::Instant::now();
        guarded(&pre, &mut |b| {
            guard.run(b);
        });
        let ns = started.elapsed().as_nanos() as f64 / pre.len() as f64;
        let mut old = OldGuard::new(rate);
        let started = std::time::Instant::now();
        guarded(&pre, &mut |b| old.run(b));
        let _ = writeln!(
            report,
            "time per frame (with this lab's copying): final {ns:.1} ns, 1.0.5 {:.1} ns",
            started.elapsed().as_nanos() as f64 / pre.len() as f64
        );
        let mut guard = Guard::new(rate);
        let back = recoveries(
            rate,
            &mut |b| {
                guard.run(b);
            },
            delay,
        );
        let _ = writeln!(report, "{}", line(&format!("final ({delay} frames late)"), &measure(&pre, &post, delay, rate), back));
        write_wav24(&format!("{folder}/{tag}_final.wav"), &post[delay..], rate);

        if all {
            for (name, shape) in &shapes {
                let (mut run, delay) = lab(rate, *shape);
                let post = guarded(&pre, &mut *run);
                let (mut again, _) = lab(rate, *shape);
                let _ = writeln!(report, "{}", line(name, &measure(&pre, &post, delay, rate), recoveries(rate, &mut *again, delay)));
                let file = match name.split(':').next() {
                    Some("H2") => Some("altA"),
                    Some("B2") => Some("altB"),
                    _ => None,
                };
                if let Some(file) = file {
                    write_wav24(&format!("{folder}/{tag}_{file}.wav"), &post[delay..], rate);
                }
            }
        }
        let _ = writeln!(report);
        print!("{report}");
        text.push_str(&report);
        report.clear();
    }
    std::fs::write(format!("{folder}/measures.txt"), &text).expect("write the report");
}

/// The input gain that makes the chain's output, after the link gain,
/// peak at `target_db` dBFS.
fn calibrate(spec: &ChainSpec, mono: &[f32], link: f32, target_db: f64, rate: u32) -> (f32, Vec<f32>) {
    let (mut low, mut high) = (-40.0f64, 30.0f64);
    let mut best = (1.0f32, Vec::new());
    for _ in 0..22 {
        let mid = 0.5 * (low + high);
        let gain = 10f64.powf(mid / 20.0) as f32;
        let out: Vec<f32> = run_chain(spec, mono, gain, rate).iter().map(|v| v * link).collect();
        let p = db(f64::from(peak(&out)));
        if p > target_db {
            high = mid;
        } else {
            low = mid;
        }
        best = (gain, out);
        if (p - target_db).abs() < 0.05 {
            break;
        }
    }
    best
}
