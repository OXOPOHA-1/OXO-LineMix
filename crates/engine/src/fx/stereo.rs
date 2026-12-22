//! Channel tools: the small jobs done to the pair of channels itself.
//!
//! A microphone that sits on the left channel only, a headset wired the
//! wrong way round, a pair of speakers at different distances, headphones
//! that pull every sound hard to one ear: each is one switch or one dial
//! here. With everything at rest the signal passes untouched, bit for bit.

use serde::{Deserialize, Serialize};

use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// Longest delay of one channel.
pub const MAX_CHANNEL_DELAY_MS: f32 = 50.0;

/// How long the other ear waits for a sound when crossfeed is on, by
/// default: about the time sound takes to travel round a head; and the
/// range it can be set in.
const CROSSFEED_DELAY_MS: f32 = 0.27;
pub const CROSSFEED_DELAY_RANGE_MS: (f32, f32) = (0.05, 1.5);
/// What reaches the other ear has lost its highs on the way: above this
/// frequency, by default, and the range it can be set in.
const CROSSFEED_CUTOFF_HZ: f32 = 700.0;
pub const CROSSFEED_CUTOFF_RANGE_HZ: (f32, f32) = (200.0, 3000.0);
/// How long the widener holds its copy of the middle back, by default and
/// at most: long enough to be heard as width, short enough not to be heard
/// as an echo.
const WIDEN_MS: f32 = 12.0;
pub const WIDEN_RANGE_MS: (f32, f32) = (1.0, 30.0);
/// The smooth widener's chain of all-pass filters: the share of the
/// widening time each one rings for, and how strongly. Lengths that share
/// no factor keep the ripple they leave on each side irregular, with no
/// comb of evenly spaced notches.
const SMOOTH_SHARES: [f32; 4] = [0.113, 0.229, 0.367, 0.509];
const SMOOTH_GAIN: f32 = 0.6;
/// Bass in mono: the frequency it starts at when switched on, and the range
/// it can be set in. Below about 40 Hz there is little to place anyway;
/// above 300 Hz a voice's own body would start to narrow.
pub const MONO_BASS_HZ: f32 = 120.0;
pub const MONO_BASS_RANGE_HZ: (f32, f32) = (40.0, 300.0);
/// How long switching bass in mono or mono-safe width on or off takes, ms:
/// short, but long enough not to click.
const SWITCH_MS: f32 = 20.0;
/// How quickly the bass frequency follows its knob, ms.
const BASS_GLIDE_MS: f32 = 30.0;
/// Mono-safe width: how long it listens to judge the balance of middle and
/// sides, how fast it holds the widening back, and how slowly it lets go.
const SAFE_LISTEN_MS: f32 = 50.0;
const SAFE_DOWN_MS: f32 = 20.0;
const SAFE_BACK_MS: f32 = 300.0;

/// Which of the incoming channels to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Take {
    /// Both, as they are.
    #[default]
    Both,
    /// The left one, on both sides.
    Left,
    /// The right one, on both sides.
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StereoSpec {
    pub take: Take,
    /// Left and right change places.
    pub swap: bool,
    /// Turn a channel upside down (fixes a pair wired out of phase).
    pub invert_left: bool,
    pub invert_right: bool,
    /// Hold a channel back, ms.
    pub delay_left_ms: f32,
    pub delay_right_ms: f32,
    /// 0 mono, 1 as it came in, 2 twice as wide.
    pub width: f32,
    /// How much of each side leaks into the other ear, 0 to 1. For
    /// headphones: makes hard-panned sound less tiring.
    pub crossfeed: f32,
    /// Left (-1) to right (+1): the far side is turned down.
    pub balance: f32,
    /// Level of the result, dB.
    pub gain_db: f32,
    /// Crossfeed: how long the other ear waits, ms...
    pub crossfeed_delay_ms: f32,
    /// ...and above which frequency it hears less.
    pub crossfeed_hz: f32,
    /// Make a mono sound (or the middle of a stereo one) wide, 0 to 1: a
    /// copy of the middle, held back a little, is added to one side and
    /// taken from the other. The two sides added together are exactly what
    /// they were, so nothing is lost when the result is played in mono.
    pub widen: f32,
    /// How long that copy is held back, ms.
    pub widen_ms: f32,
    /// Hold the copy back through a chain of all-pass filters instead of a
    /// plain delay: each side's sound then has no regular comb of notches.
    pub widen_smooth: bool,
    /// Bass in mono, Hz (0: off, otherwise 40 to 300): below this the two
    /// sides are made the same, so the bass sits in the middle and nothing
    /// of it is lost when the sound is played in mono. Higher up the sound
    /// keeps its width and its timing.
    pub mono_below_hz: f32,
    /// While the sound is widened (width past 100% or the widener on), hold
    /// the widening back whenever the sides would come to outweigh the
    /// middle: the sound then never thins out in mono. It never makes the
    /// sound narrower than it came in.
    pub mono_safe: bool,
}

impl Default for StereoSpec {
    fn default() -> Self {
        Self {
            take: Take::Both,
            swap: false,
            invert_left: false,
            invert_right: false,
            delay_left_ms: 0.0,
            delay_right_ms: 0.0,
            width: 1.0,
            crossfeed: 0.0,
            balance: 0.0,
            gain_db: 0.0,
            crossfeed_delay_ms: CROSSFEED_DELAY_MS,
            crossfeed_hz: CROSSFEED_CUTOFF_HZ,
            widen: 0.0,
            widen_ms: WIDEN_MS,
            widen_smooth: false,
            mono_below_hz: 0.0,
            mono_safe: false,
        }
    }
}

impl StereoSpec {
    pub fn sanitised(self) -> Self {
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        Self {
            delay_left_ms: finite(self.delay_left_ms, 0.0).clamp(0.0, MAX_CHANNEL_DELAY_MS),
            delay_right_ms: finite(self.delay_right_ms, 0.0).clamp(0.0, MAX_CHANNEL_DELAY_MS),
            width: finite(self.width, 1.0).clamp(0.0, 2.0),
            crossfeed: finite(self.crossfeed, 0.0).clamp(0.0, 1.0),
            balance: finite(self.balance, 0.0).clamp(-1.0, 1.0),
            gain_db: finite(self.gain_db, 0.0).clamp(-24.0, 24.0),
            crossfeed_delay_ms: finite(self.crossfeed_delay_ms, CROSSFEED_DELAY_MS).clamp(CROSSFEED_DELAY_RANGE_MS.0, CROSSFEED_DELAY_RANGE_MS.1),
            crossfeed_hz: finite(self.crossfeed_hz, CROSSFEED_CUTOFF_HZ).clamp(CROSSFEED_CUTOFF_RANGE_HZ.0, CROSSFEED_CUTOFF_RANGE_HZ.1),
            widen: finite(self.widen, 0.0).clamp(0.0, 1.0),
            widen_ms: finite(self.widen_ms, WIDEN_MS).clamp(WIDEN_RANGE_MS.0, WIDEN_RANGE_MS.1),
            mono_below_hz: match finite(self.mono_below_hz, 0.0) {
                hz if hz > 0.0 => hz.clamp(MONO_BASS_RANGE_HZ.0, MONO_BASS_RANGE_HZ.1),
                _ => 0.0,
            },
            ..self
        }
    }

    /// Whether the setting changes anything at all. The crossfeed's and the
    /// widener's own times do nothing while those are off, and mono-safe
    /// width does nothing while nothing is widened.
    pub fn is_neutral(&self) -> bool {
        let d = Self::default();
        Self { crossfeed_delay_ms: d.crossfeed_delay_ms, crossfeed_hz: d.crossfeed_hz, widen_ms: d.widen_ms, widen_smooth: d.widen_smooth, mono_safe: d.mono_safe, ..*self } == d
    }

    /// Whether the sides come out wider than they went in.
    fn widens(&self) -> bool {
        self.width > 1.0 || self.widen > 0.0
    }
}

/// The share of the way a smoothed value moves each frame to settle in
/// about `ms`.
fn step_for(ms: f32, rate: f32) -> f32 {
    1.0 - (-1.0 / (ms * 0.001 * rate)).exp()
}

/// One second-order filter section, worked in double precision: bass
/// filters at a high sample rate need it to stay exact.
#[derive(Clone, Copy, Default)]
struct Section {
    b: [f64; 3],
    a: [f64; 2],
    state: [f64; 2],
}

impl Section {
    /// The section as a high-pass (`all_pass` false) or an all-pass at
    /// `hz`, both of the Butterworth shape. Two such high-passes in a row
    /// fall at 24 dB per octave, and the one all-pass turns the phase
    /// exactly as they do: what passes through either stays in step.
    fn tune(&mut self, all_pass: bool, hz: f64, rate: f64) {
        let w = std::f64::consts::TAU * hz / rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin * std::f64::consts::FRAC_1_SQRT_2;
        let norm = 1.0 / (1.0 + alpha);
        self.b = if all_pass {
            [(1.0 - alpha) * norm, -2.0 * cos * norm, 1.0]
        } else {
            let edge = (1.0 + cos) * 0.5 * norm;
            [edge, -2.0 * edge, edge]
        };
        self.a = [-2.0 * cos * norm, (1.0 - alpha) * norm];
    }

    #[inline]
    fn run(&mut self, input: f64) -> f64 {
        let output = self.b[0] * input + self.state[0];
        self.state[0] = self.b[1] * input - self.a[0] * output + self.state[1];
        self.state[1] = self.b[2] * input - self.a[1] * output;
        output
    }

    fn clear(&mut self) {
        self.state = [0.0; 2];
    }

    /// Drop values too small to hear, which would slow the processor down.
    fn flush(&mut self) {
        for value in &mut self.state {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
}

/// Bass in mono: the difference between the sides loses its bass, and the
/// middle is turned in phase to match, so above the frequency the two still
/// add up to the same left and right.
struct MonoBass {
    rate: f64,
    /// Switched on, and how far it has faded in (0 to 1).
    on: bool,
    amount: f32,
    fade: f32,
    /// The frequency now, gliding to the one set.
    hz: f64,
    target_hz: f64,
    glide: f64,
    side: [Section; 2],
    middle: Section,
}

impl MonoBass {
    fn new(rate: f32) -> Self {
        Self {
            rate: f64::from(rate),
            on: false,
            amount: 0.0,
            fade: 1.0 / (SWITCH_MS * 0.001 * rate),
            hz: f64::from(MONO_BASS_HZ),
            target_hz: f64::from(MONO_BASS_HZ),
            glide: f64::from(step_for(BASS_GLIDE_MS, rate)),
            side: [Section::default(); 2],
            middle: Section::default(),
        }
    }

    fn set(&mut self, hz: f32) {
        if hz <= 0.0 {
            // Fades out at the frequency it had.
            self.on = false;
            return;
        }
        self.target_hz = f64::from(hz);
        if !self.on && self.amount == 0.0 {
            // Coming in from off: straight at its frequency, from silence.
            self.hz = self.target_hz;
            self.retune();
            self.clear();
        }
        self.on = true;
    }

    fn retune(&mut self) {
        for section in &mut self.side {
            section.tune(false, self.hz, self.rate);
        }
        self.middle.tune(true, self.hz, self.rate);
    }

    fn is_running(&self) -> bool {
        self.on || self.amount > 0.0
    }

    /// The middle and the difference of one frame, with the bass made mono.
    #[inline]
    fn run(&mut self, middle: f32, side: f32) -> (f32, f32) {
        if self.hz != self.target_hz {
            // Glides on a scale of octaves, as the ear hears a sweep.
            self.hz *= (self.target_hz / self.hz).powf(self.glide);
            if (self.hz / self.target_hz - 1.0).abs() < 1e-5 {
                self.hz = self.target_hz;
            }
            self.retune();
        }
        self.amount = if self.on { (self.amount + self.fade).min(1.0) } else { (self.amount - self.fade).max(0.0) };
        let thin = self.side.iter_mut().fold(f64::from(side), |sound, section| section.run(sound)) as f32;
        let turned = self.middle.run(f64::from(middle)) as f32;
        (middle + (turned - middle) * self.amount, side + (thin - side) * self.amount)
    }

    fn clear(&mut self) {
        for section in self.side.iter_mut().chain([&mut self.middle]) {
            section.clear();
        }
    }

    fn flush(&mut self) {
        for section in self.side.iter_mut().chain([&mut self.middle]) {
            section.flush();
        }
    }
}

/// Mono-safe width: a gentle limiter on the widening alone. It listens to
/// the middle, to the sides as they would be unwidened, and to what the
/// widening adds; when the sides would come to outweigh both the middle and
/// what came in, it turns the added part down just enough, quickly, and
/// gives it back slowly.
struct Safe {
    on: bool,
    amount: f32,
    fade: f32,
    listen: f32,
    down: f32,
    back: f32,
    /// Running averages: the middle's power, the unwidened sides' power,
    /// the added part's power, and how much the two parts of the sides
    /// move together.
    middle: f32,
    plain: f32,
    added: f32,
    together: f32,
    /// How much of the added part is let through, 0 to 1.
    gain: f32,
}

impl Safe {
    fn new(rate: f32) -> Self {
        Self {
            on: false,
            amount: 0.0,
            fade: 1.0 / (SWITCH_MS * 0.001 * rate),
            listen: step_for(SAFE_LISTEN_MS, rate),
            down: step_for(SAFE_DOWN_MS, rate),
            back: step_for(SAFE_BACK_MS, rate),
            middle: 0.0,
            plain: 0.0,
            added: 0.0,
            together: 0.0,
            gain: 1.0,
        }
    }

    fn is_running(&self) -> bool {
        self.on || self.amount > 0.0
    }

    /// The sides of one frame, from the unwidened sides and the widened.
    #[inline]
    fn run(&mut self, middle: f32, plain: f32, wide: f32) -> f32 {
        let added = wide - plain;
        let listen = self.listen;
        self.middle += listen * (middle * middle - self.middle);
        self.plain += listen * (plain * plain - self.plain);
        self.added += listen * (added * added - self.added);
        self.together += listen * (plain * added - self.together);
        // The sides with a share g of the added part carry
        // plain + 2 g together + g² added; the largest g that keeps that
        // within what is allowed is the larger root of the quadratic.
        let allowed = self.middle.max(self.plain);
        let whole = self.plain + 2.0 * self.together + self.added;
        let want = if whole <= allowed || self.added <= 1e-12 {
            1.0
        } else {
            let room = (self.together * self.together + self.added * (allowed - self.plain)).max(0.0);
            ((room.sqrt() - self.together) / self.added).clamp(0.0, 1.0)
        };
        self.gain += if want < self.gain { self.down } else { self.back } * (want - self.gain);
        self.amount = if self.on { (self.amount + self.fade).min(1.0) } else { (self.amount - self.fade).max(0.0) };
        plain + added * (1.0 + self.amount * (self.gain - 1.0))
    }

    fn clear(&mut self) {
        self.middle = 0.0;
        self.plain = 0.0;
        self.added = 0.0;
        self.together = 0.0;
        self.gain = 1.0;
    }

    fn flush(&mut self) {
        for value in [&mut self.middle, &mut self.plain, &mut self.added, &mut self.together] {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
}

/// A ring holding one channel back by a whole number of frames.
struct Hold {
    ring: Vec<f32>,
    position: usize,
    frames: usize,
}

impl Hold {
    fn new(longest: usize) -> Self {
        Self { ring: vec![0.0; longest.max(1)], position: 0, frames: 0 }
    }

    fn set(&mut self, frames: usize) {
        let frames = frames.min(self.ring.len());
        if frames != self.frames {
            self.frames = frames;
            self.ring.fill(0.0);
            self.position = 0;
        }
    }

    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        if self.frames == 0 {
            return input;
        }
        let output = self.ring[self.position];
        self.ring[self.position] = input;
        self.position += 1;
        if self.position == self.frames {
            self.position = 0;
        }
        output
    }

    fn clear(&mut self) {
        self.ring.fill(0.0);
        self.position = 0;
    }
}

/// One all-pass filter of the smooth widener: every frequency passes at its
/// level, each turned in phase by its own amount.
struct AllPass {
    hold: Hold,
}

impl AllPass {
    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        // v[n] = x[n] + g v[n-D];  y[n] = v[n-D] - g v[n]
        let late = if self.hold.frames == 0 { 0.0 } else { self.hold.ring[self.hold.position] };
        let inner = input + SMOOTH_GAIN * late;
        self.hold.run(inner);
        late - SMOOTH_GAIN * inner
    }
}

pub(crate) struct StereoUnit {
    sample_rate: f32,
    spec: StereoSpec,
    neutral: bool,
    delay: [Hold; CHANNELS],
    /// The path to the other ear: a short wait and a gentle low-pass.
    across: [Hold; CHANNELS],
    across_state: [f32; CHANNELS],
    across_keep: f32,
    /// Which input each side starts from, with its sign.
    pick: [[f32; CHANNELS]; CHANNELS],
    /// Width, balance and level in one: out = mix × picked.
    mix: [[f32; CHANNELS]; CHANNELS],
    /// How much leaks across: now, gliding to the share set, by so much a
    /// frame.
    feed: f32,
    feed_target: f32,
    feed_step: f32,
    /// The widener: the plain delay, or the chain of all-passes.
    widen: f32,
    smooth: bool,
    widen_delay: Hold,
    widen_chain: [AllPass; SMOOTH_SHARES.len()],
    /// Width and balance as they would be with no widening: for mono-safe
    /// width, what came in.
    plain: [[f32; CHANNELS]; CHANNELS],
    safe: Safe,
    bass: MonoBass,
}

impl StereoUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate as f32;
        let frames = |ms: f32| (ms * 0.001 * rate) as usize + 1;
        let longest = frames(MAX_CHANNEL_DELAY_MS);
        // Every line as long as its longest setting, now: changing a time
        // later never asks for memory.
        let across = frames(CROSSFEED_DELAY_RANGE_MS.1);
        let across_lines = [Hold::new(across), Hold::new(across)];
        let widest = frames(WIDEN_RANGE_MS.1);
        let mut unit = Self {
            sample_rate: rate,
            spec: StereoSpec::default(),
            neutral: true,
            delay: [Hold::new(longest), Hold::new(longest)],
            across: across_lines,
            across_state: [0.0; CHANNELS],
            across_keep: 0.0,
            pick: [[1.0, 0.0], [0.0, 1.0]],
            mix: [[1.0, 0.0], [0.0, 1.0]],
            feed: 0.0,
            feed_target: 0.0,
            feed_step: 0.5 / (SWITCH_MS * 0.001 * rate),
            widen: 0.0,
            smooth: false,
            widen_delay: Hold::new(widest),
            widen_chain: SMOOTH_SHARES.map(|share| AllPass { hold: Hold::new((widest as f32 * share) as usize + 1) }),
            plain: [[1.0, 0.0], [0.0, 1.0]],
            safe: Safe::new(rate),
            bass: MonoBass::new(rate),
        };
        unit.configure(&StereoSpec::default());
        unit
    }

    fn configure(&mut self, spec: &StereoSpec) {
        let spec = spec.sanitised();
        self.spec = spec;
        self.neutral = spec.is_neutral();
        self.delay[0].set((spec.delay_left_ms * 0.001 * self.sample_rate).round() as usize);
        self.delay[1].set((spec.delay_right_ms * 0.001 * self.sample_rate).round() as usize);

        // Which input each side starts from, with its sign.
        let (from_left, from_right) = match (spec.take, spec.swap) {
            (Take::Left, _) => (0, 0),
            (Take::Right, _) => (1, 1),
            (Take::Both, false) => (0, 1),
            (Take::Both, true) => (1, 0),
        };
        let sign = |inverted: bool| if inverted { -1.0f32 } else { 1.0 };
        let mut pick = [[0.0f32; CHANNELS]; CHANNELS];
        pick[0][from_left] = sign(spec.invert_left);
        pick[1][from_right] = sign(spec.invert_right);
        self.pick = pick;

        let gain = 10f32.powf(spec.gain_db / 20.0);
        let left = gain * (1.0 - spec.balance).min(1.0);
        let right = gain * (1.0 + spec.balance).min(1.0);
        let mix = |width: f32| {
            let same = (1.0 + width) * 0.5;
            let other = (1.0 - width) * 0.5;
            [[left * same, left * other], [right * other, right * same]]
        };
        self.mix = mix(spec.width);
        self.plain = mix(spec.width.min(1.0));
        let safe = spec.mono_safe && spec.widens();
        if !spec.widens() {
            // Nothing is widened: nothing to hold back, and the sound
            // passes exactly as without it.
            self.safe.amount = 0.0;
        }
        if safe && !self.safe.is_running() {
            self.safe.clear();
        }
        self.safe.on = safe;
        self.bass.set(spec.mono_below_hz);
        self.feed_target = spec.crossfeed * 0.5;
        let across = ((spec.crossfeed_delay_ms * 0.001 * self.sample_rate).round() as usize).max(1);
        for line in &mut self.across {
            line.set(across);
        }
        self.across_keep = (-std::f32::consts::TAU * spec.crossfeed_hz / self.sample_rate).exp();
        if self.feed == 0.0 {
            // Coming in from off: the path across starts from silence.
            self.across_state = [0.0; CHANNELS];
            for line in &mut self.across {
                line.clear();
            }
        }
        self.widen = spec.widen;
        self.smooth = spec.widen_smooth;
        let widen_frames = (spec.widen_ms * 0.001 * self.sample_rate).round() as usize;
        self.widen_delay.set(widen_frames.max(1));
        for (filter, share) in self.widen_chain.iter_mut().zip(SMOOTH_SHARES) {
            filter.hold.set(((widen_frames as f32 * share).round() as usize).max(1));
        }
        if self.widen == 0.0 {
            self.widen_delay.clear();
            for filter in &mut self.widen_chain {
                filter.hold.clear();
            }
        }
    }
}

impl Processor for StereoUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Stereo(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        // Crossfeed or bass in mono still on its way out keeps the effect
        // running.
        if self.neutral && self.feed == 0.0 && !self.bass.is_running() {
            return;
        }
        let pick = self.pick;
        let mix = self.mix;
        let plain = self.plain;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let input = [frame[0], frame[1]];
            let picked = [
                self.delay[0].run(pick[0][0] * input[0] + pick[0][1] * input[1]),
                self.delay[1].run(pick[1][0] * input[0] + pick[1][1] * input[1]),
            ];
            let mut left = mix[0][0] * picked[0] + mix[0][1] * picked[1];
            let mut right = mix[1][0] * picked[0] + mix[1][1] * picked[1];
            if self.widen > 0.0 {
                // The middle, held back, added to one side and taken from
                // the other: the sum of the sides does not change.
                let mid = (left + right) * 0.5;
                let late = if self.smooth {
                    self.widen_chain.iter_mut().fold(mid, |sound, filter| filter.run(sound))
                } else {
                    self.widen_delay.run(mid)
                };
                left += late * self.widen;
                right -= late * self.widen;
            }
            if self.safe.is_running() {
                // The sides as they would be unwidened, and as widened: only
                // what the widening added is held back.
                let unwidened = 0.5 * ((plain[0][0] - plain[1][0]) * picked[0] + (plain[0][1] - plain[1][1]) * picked[1]);
                let middle = (left + right) * 0.5;
                let side = self.safe.run(middle, unwidened, (left - right) * 0.5);
                left = middle + side;
                right = middle - side;
            }
            if self.bass.is_running() {
                let (middle, side) = self.bass.run((left + right) * 0.5, (left - right) * 0.5);
                left = middle + side;
                right = middle - side;
            }
            if self.feed > 0.0 || self.feed_target > 0.0 {
                self.feed = if self.feed < self.feed_target {
                    (self.feed + self.feed_step).min(self.feed_target)
                } else {
                    (self.feed - self.feed_step).max(self.feed_target)
                };
                // Each ear also hears the other side, later and duller.
                let late = [self.across[0].run(left), self.across[1].run(right)];
                self.across_state[0] = late[0] + (self.across_state[0] - late[0]) * self.across_keep;
                self.across_state[1] = late[1] + (self.across_state[1] - late[1]) * self.across_keep;
                let (to_right, to_left) = (self.across_state[0], self.across_state[1]);
                // What leaks across is added, so the whole is turned down to match.
                let scale = 1.0 / (1.0 + self.feed);
                left = (left + to_left * self.feed) * scale;
                right = (right + to_right * self.feed) * scale;
            }
            frame[0] = left;
            frame[1] = right;
        }
        for value in &mut self.across_state {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
        self.safe.flush();
        self.bass.flush();
    }

    fn clear(&mut self) {
        for line in self.delay.iter_mut().chain(&mut self.across).chain([&mut self.widen_delay]) {
            line.clear();
        }
        for filter in &mut self.widen_chain {
            filter.hold.clear();
        }
        self.across_state = [0.0; CHANNELS];
        self.safe.clear();
        self.bass.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(spec: StereoSpec) -> StereoUnit {
        let mut unit = StereoUnit::new(48000);
        unit.apply(&Effect::Stereo(spec));
        unit
    }

    /// Left carries a ramp upwards, right a different ramp downwards.
    fn ramps(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|n| [0.001 * (n + 1) as f32, -0.002 * (n + 1) as f32]).collect()
    }

    #[test]
    fn at_rest_nothing_changes() {
        let original = ramps(480);
        let mut audio = original.clone();
        unit(StereoSpec::default()).run(&mut audio);
        assert_eq!(audio, original);
        assert!(StereoSpec::default().is_neutral());
    }

    #[test]
    fn channels_are_picked_swapped_and_turned_over() {
        let original = ramps(64);
        let run = |spec: StereoSpec| {
            let mut audio = original.clone();
            unit(spec).run(&mut audio);
            audio
        };
        let swapped = run(StereoSpec { swap: true, ..Default::default() });
        assert_eq!((swapped[10], swapped[11]), (original[11], original[10]));
        let left_only = run(StereoSpec { take: Take::Left, ..Default::default() });
        assert_eq!((left_only[10], left_only[11]), (original[10], original[10]));
        let right_only = run(StereoSpec { take: Take::Right, ..Default::default() });
        assert_eq!((right_only[10], right_only[11]), (original[11], original[11]));
        let turned = run(StereoSpec { invert_right: true, ..Default::default() });
        assert_eq!((turned[10], turned[11]), (original[10], -original[11]));
    }

    #[test]
    fn width_balance_and_gain() {
        let original = ramps(64);
        let run = |spec: StereoSpec| {
            let mut audio = original.clone();
            unit(spec).run(&mut audio);
            audio
        };
        let mono = run(StereoSpec { width: 0.0, ..Default::default() });
        let middle = (original[10] + original[11]) * 0.5;
        assert!((mono[10] - middle).abs() < 1e-6 && (mono[11] - middle).abs() < 1e-6);
        let right = run(StereoSpec { balance: 1.0, ..Default::default() });
        assert_eq!((right[10], right[11]), (0.0, original[11]));
        let half_left = run(StereoSpec { balance: -0.5, ..Default::default() });
        assert!((half_left[10] - original[10]).abs() < 1e-7 && (half_left[11] - original[11] * 0.5).abs() < 1e-7);
        let louder = run(StereoSpec { gain_db: 6.0206, ..Default::default() });
        assert!((louder[10] - original[10] * 2.0).abs() < 1e-5);
        // Twice as wide: the difference between the sides doubles, their sum stays.
        let wide = run(StereoSpec { width: 2.0, ..Default::default() });
        assert!(((wide[10] - wide[11]) - 2.0 * (original[10] - original[11])).abs() < 1e-6);
        assert!(((wide[10] + wide[11]) - (original[10] + original[11])).abs() < 1e-6);
    }

    #[test]
    fn a_channel_is_held_back_by_the_set_time() {
        for rate in [44100u32, 48000, 192000] {
            let mut unit = StereoUnit::new(rate);
            unit.apply(&Effect::Stereo(StereoSpec { delay_right_ms: 10.0, ..Default::default() }));
            let frames = rate as usize / 10;
            let mut audio = vec![0.0f32; frames * CHANNELS];
            audio[0] = 1.0;
            audio[1] = 1.0;
            unit.run(&mut audio);
            let late = (rate as f32 * 0.01).round() as usize;
            assert_eq!(audio[0], 1.0, "{rate}: left is on time");
            assert_eq!(audio[1], 0.0);
            assert_eq!(audio[late * CHANNELS + 1], 1.0, "{rate}: right comes 10 ms later");
        }
    }

    #[test]
    fn crossfeed_brings_one_side_to_the_other_ear_and_keeps_the_level() {
        let rate = 48000u32;
        let mut unit = StereoUnit::new(rate);
        unit.apply(&Effect::Stereo(StereoSpec { crossfeed: 1.0, ..Default::default() }));
        // A low tone on the left only.
        let mut audio = vec![0.0f32; rate as usize * CHANNELS];
        for (n, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            frame[0] = (std::f64::consts::TAU * 150.0 * n as f64 / rate as f64).sin() as f32 * 0.5;
        }
        unit.run(&mut audio);
        let rms = |channel: usize| {
            let tail = &audio[audio.len() / 2..];
            (tail.chunks_exact(CHANNELS).map(|frame| (frame[channel] as f64).powi(2)).sum::<f64>() / (tail.len() / 2) as f64).sqrt()
        };
        let (left, right) = (rms(0), rms(1));
        assert!(right > 0.08 && right < left, "left {left}, right {right}");
        assert!(left < 0.5 * std::f64::consts::FRAC_1_SQRT_2 + 1e-3);

        let nan = f32::NAN;
        let mut unit = StereoUnit::new(rate);
        let wild = StereoSpec { width: nan, balance: 9.0, gain_db: nan, delay_left_ms: 1e9, crossfeed: nan, crossfeed_delay_ms: 1e9, crossfeed_hz: nan, widen: nan, widen_ms: -4.0, mono_below_hz: nan, ..Default::default() };
        unit.apply(&Effect::Stereo(wild));
        let mut audio = ramps(4800);
        unit.run(&mut audio);
        assert!(audio.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn the_crossfeed_waits_and_dulls_as_set() {
        for rate in [44100u32, 48000, 192000] {
            let mut unit = StereoUnit::new(rate);
            unit.apply(&Effect::Stereo(StereoSpec { crossfeed: 1.0, crossfeed_delay_ms: 1.0, crossfeed_hz: 3000.0, ..Default::default() }));
            let mut audio = vec![0.0f32; rate as usize / 50 * CHANNELS];
            audio[0] = 1.0;
            unit.run(&mut audio);
            let first = audio.chunks_exact(CHANNELS).position(|frame| frame[1] != 0.0).unwrap();
            assert_eq!(first, (rate as f32 * 0.001).round() as usize, "{rate}");
        }
        // A lower cutoff lets less of a high tone across.
        let across = |hz: f32| {
            let rate = 48000u32;
            let mut unit = StereoUnit::new(rate);
            unit.apply(&Effect::Stereo(StereoSpec { crossfeed: 1.0, crossfeed_hz: hz, ..Default::default() }));
            let mut audio: Vec<f32> = (0..rate as usize / 2).flat_map(|n| [(std::f32::consts::TAU * 4000.0 * n as f32 / rate as f32).sin(), 0.0]).collect();
            unit.run(&mut audio);
            audio[audio.len() / 2..].chunks_exact(CHANNELS).map(|frame| frame[1].abs()).fold(0.0f32, f32::max)
        };
        assert!(across(300.0) < across(3000.0) * 0.2, "{} {}", across(300.0), across(3000.0));
        // An old setting without these gets the old fixed values.
        let old: StereoSpec = serde_json::from_str(r#"{"crossfeed":0.5}"#).unwrap();
        assert_eq!((old.crossfeed_delay_ms, old.crossfeed_hz), (CROSSFEED_DELAY_MS, CROSSFEED_CUTOFF_HZ));
        assert!(StereoSpec { crossfeed_hz: 1000.0, widen_ms: 3.0, ..Default::default() }.is_neutral());
    }

    #[test]
    fn widening_a_mono_sound_keeps_it_whole_in_mono() {
        let mut noise = 1u32;
        let mut next = || {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            noise as f32 / u32::MAX as f32 - 0.5
        };
        for rate in [44100u32, 48000, 192000] {
            let original: Vec<f32> = (0..rate as usize / 2).flat_map(|_| {
                let value = next() * 0.5;
                [value, value]
            }).collect();
            for smooth in [false, true] {
                let mut unit = StereoUnit::new(rate);
                unit.apply(&Effect::Stereo(StereoSpec { widen: 1.0, widen_smooth: smooth, ..Default::default() }));
                let mut audio = original.clone();
                unit.run(&mut audio);
                // Added together, the sides are the mono sound, sample for
                // sample: no cancelling, no comb.
                let mut worst = 0.0f32;
                for (out, input) in audio.chunks_exact(CHANNELS).zip(original.chunks_exact(CHANNELS)) {
                    worst = worst.max(((out[0] + out[1]) * 0.5 - input[0]).abs());
                }
                assert!(worst < 1e-6, "{rate} smooth {smooth}: the mono sum is off by {worst}");
                // And the sides are no longer the same: wide.
                let (mut both, mut left, mut right) = (0.0f64, 0.0f64, 0.0f64);
                for frame in audio.chunks_exact(CHANNELS).skip(rate as usize / 10) {
                    both += frame[0] as f64 * frame[1] as f64;
                    left += (frame[0] as f64).powi(2);
                    right += (frame[1] as f64).powi(2);
                }
                let correlation = both / (left * right).sqrt();
                assert!(correlation < 0.2, "{rate} smooth {smooth}: still {correlation:.2} alike");
            }
        }
    }

    /// A stereo pair built from a middle and a difference.
    fn from_middle_and_side(middle: impl Fn(usize) -> f32, side: impl Fn(usize) -> f32, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|n| [middle(n) + side(n), middle(n) - side(n)]).collect()
    }

    /// Level of the middle and of the difference over the frames from `from`, dB.
    fn middle_and_side_db(audio: &[f32], from: usize) -> (f64, f64) {
        let frames = &audio[from * CHANNELS..];
        let count = (frames.len() / CHANNELS) as f64;
        let power = |pick: fn(&[f32]) -> f64| frames.chunks_exact(CHANNELS).map(|frame| pick(frame).powi(2)).sum::<f64>() / count;
        let middle = power(|frame| 0.5 * (frame[0] as f64 + frame[1] as f64));
        let side = power(|frame| 0.5 * (frame[0] as f64 - frame[1] as f64));
        (10.0 * middle.log10(), 10.0 * side.log10())
    }

    /// Correlation of left and right over the frames from `from`: 1 alike,
    /// 0 unrelated, below 0 leaning out of phase.
    fn correlation(audio: &[f32], from: usize) -> f64 {
        let (mut both, mut left, mut right) = (0.0f64, 0.0f64, 0.0f64);
        for frame in audio[from * CHANNELS..].chunks_exact(CHANNELS) {
            both += frame[0] as f64 * frame[1] as f64;
            left += (frame[0] as f64).powi(2);
            right += (frame[1] as f64).powi(2);
        }
        both / (left * right).sqrt()
    }

    #[test]
    fn bass_in_mono_takes_the_bass_out_of_the_difference_and_nothing_else() {
        let rate = 48000usize;
        for hz in [30.0f64, 1000.0] {
            let sine = |phase: f64| move |n: usize| (std::f64::consts::TAU * hz * n as f64 / rate as f64 + phase).sin() as f32 * 0.3;
            let original = from_middle_and_side(sine(0.0), sine(1.0), rate * 2);
            let mut audio = original.clone();
            unit(StereoSpec { mono_below_hz: 120.0, ..Default::default() }).run(&mut audio);
            // A whole second, a whole number of periods of either tone.
            let (middle_in, side_in) = middle_and_side_db(&original, rate);
            let (middle_out, side_out) = middle_and_side_db(&audio, rate);
            let (middle, side) = (middle_out - middle_in, side_out - side_in);
            println!("{hz} Hz: middle {middle:+.4} dB, difference {side:+.4} dB");
            assert!(middle.abs() < 0.01, "{hz} Hz: the middle moved by {middle:.4} dB");
            if hz < 100.0 {
                assert!(side < -40.0, "{hz} Hz: the difference only fell by {side:.1} dB");
            } else {
                assert!(side.abs() < 0.1, "{hz} Hz: the difference moved by {side:.3} dB");
            }
        }
        // Above the bass the sides keep their timing: middle and difference
        // are turned in phase alike, so left and right are only turned too.
        let tone = |n: usize| (std::f64::consts::TAU * 2000.0 * n as f64 / rate as f64).sin() as f32 * 0.3;
        let mut audio: Vec<f32> = (0..rate / 2).flat_map(|n| [tone(n), 0.0]).collect();
        unit(StereoSpec { mono_below_hz: 120.0, ..Default::default() }).run(&mut audio);
        let right = audio[rate / 4 * CHANNELS..].chunks_exact(CHANNELS).fold(0.0f32, |most, frame| most.max(frame[1].abs()));
        assert!(right < 0.3 * 0.002, "a left-only tone leaks {right} into the right");
    }

    #[test]
    fn with_the_new_switches_off_or_idle_nothing_changes() {
        let original = ramps(480);
        // Mono-safe width with nothing widened is at rest.
        let idle = StereoSpec { mono_safe: true, ..Default::default() };
        assert!(idle.is_neutral());
        let mut audio = original.clone();
        unit(idle).run(&mut audio);
        assert_eq!(audio, original);
        assert!(!StereoSpec { mono_below_hz: 80.0, ..Default::default() }.is_neutral());
        // Bass in mono switched on and off again: once it has faded out, the
        // sound passes bit for bit once more.
        let mut unit = unit(StereoSpec { mono_below_hz: 120.0, ..Default::default() });
        let mut audio = ramps(4800);
        unit.run(&mut audio);
        unit.apply(&Effect::Stereo(StereoSpec::default()));
        let mut audio = ramps(4800);
        unit.run(&mut audio);
        let mut audio = original.clone();
        unit.run(&mut audio);
        assert_eq!(audio, original);
        // Old settings read with both off.
        let old: StereoSpec = serde_json::from_str(r#"{"width":1.5}"#).unwrap();
        assert_eq!((old.mono_below_hz, old.mono_safe), (0.0, false));
        // Below the range is the lowest frequency; not a number is off.
        assert_eq!(StereoSpec { mono_below_hz: 1.0, ..Default::default() }.sanitised().mono_below_hz, MONO_BASS_RANGE_HZ.0);
        assert_eq!(StereoSpec { mono_below_hz: f32::NAN, ..Default::default() }.sanitised().mono_below_hz, 0.0);
    }

    #[test]
    fn mono_safe_width_holds_the_widening_back_where_mono_would_suffer() {
        let rate = 48000usize;
        let noise = |seed: u32| {
            let mut state = seed;
            (0..rate * 2)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    state as f32 / u32::MAX as f32 - 0.5
                })
                .collect::<Vec<f32>>()
        };
        let (middle, side) = (noise(7), noise(99));
        // The sides carry a little less than the middle: still in phase,
        // just, until widened twice over.
        let leaning = from_middle_and_side(|n| middle[n] * 0.5, |n| side[n] * 0.5 * 0.7f32.sqrt(), rate * 2);
        let run = |spec: StereoSpec, input: &[f32]| {
            let mut audio = input.to_vec();
            unit(spec).run(&mut audio);
            audio
        };
        let wide = StereoSpec { width: 2.0, ..Default::default() };
        let came_in = correlation(&leaning, rate);
        let unguarded = correlation(&run(wide, &leaning), rate);
        let guarded = correlation(&run(StereoSpec { mono_safe: true, ..wide }, &leaning), rate);
        println!("correlation: in {came_in:.3}, widened {unguarded:.3}, widened mono-safe {guarded:.3}");
        assert!(came_in > 0.0 && unguarded < -0.3, "in {came_in}, widened {unguarded}");
        assert!(guarded > -0.03, "mono-safe still {guarded:.3}");
        // The same with the widener in place of the width.
        let widener = StereoSpec { widen: 1.0, ..Default::default() };
        let unguarded = correlation(&run(widener, &leaning), rate);
        let guarded = correlation(&run(StereoSpec { mono_safe: true, ..widener }, &leaning), rate);
        println!("widener: widened {unguarded:.3}, widened mono-safe {guarded:.3}");
        assert!(unguarded < -0.1 && guarded > -0.03, "widener {unguarded}, mono-safe {guarded}");

        // Sound already leaning out of phase is never made narrower than it came.
        let outward = from_middle_and_side(|n| middle[n] * 0.5, |n| side[n] * 0.5 * 1.5f32.sqrt(), rate * 2);
        let (_, side_in) = middle_and_side_db(&outward, rate);
        let (_, side_out) = middle_and_side_db(&run(StereoSpec { mono_safe: true, ..wide }, &outward), rate);
        println!("already out of phase: difference {:+.2} dB", side_out - side_in);
        assert!(side_out - side_in > -0.1, "narrowed by {:.2} dB", side_in - side_out);

        // Nothing widened: exactly as without it.
        let narrow = StereoSpec { width: 1.0, balance: 0.3, ..Default::default() };
        assert_eq!(run(StereoSpec { mono_safe: true, ..narrow }, &leaning), run(narrow, &leaning));
    }
}
