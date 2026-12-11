//! Leveller and echo.
//!
//! The leveller rides the volume: it measures how loud the signal is over
//! the last second or so and slowly turns it up or down towards a target,
//! the way a hand on a fader would. Unlike a compressor it does not change
//! the dynamics inside a phrase; it evens out the difference between
//! speaking softly and speaking up, or between leaning in and leaning back.
//!
//! The echo repeats the signal after a delay, each repeat quieter than the
//! one before.

use serde::{Deserialize, Serialize};

use super::eq::{self, Band, BandKind, Coefficients};
use super::{Effect, Processor};
use crate::dsp::CHANNELS;

fn db_to_gain(db: f32) -> f32 {
    (db * 0.115_129_255).exp()
}

fn smoothing(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 { 0.0 } else { (-1000.0 / (ms * sample_rate)).exp() }
}

fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

// ------------------------------------------------------------ leveller ----

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LevellerSpec {
    /// The loudness to aim for, dBFS (RMS).
    pub target_db: f32,
    /// How far it may turn the signal up, dB.
    pub max_boost_db: f32,
    /// How far it may turn the signal down, dB.
    pub max_cut_db: f32,
    /// How quickly it follows a change in loudness, ms.
    pub speed_ms: f32,
    /// Below this level it holds still: silence and background noise are
    /// not something to turn up.
    pub floor_db: f32,
    /// Measure as the ear hears (K-weighted, BS.1770): the target and the
    /// floor are then in LUFS, and rumble and a dull or bright microphone do
    /// not mislead it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub loudness: bool,
}

impl Default for LevellerSpec {
    fn default() -> Self {
        Self { target_db: -20.0, max_boost_db: 12.0, max_cut_db: 12.0, speed_ms: 900.0, floor_db: -50.0, loudness: false }
    }
}

impl LevellerSpec {
    pub fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            target_db: finite(self.target_db, d.target_db).clamp(-50.0, 0.0),
            max_boost_db: finite(self.max_boost_db, d.max_boost_db).clamp(0.0, 30.0),
            max_cut_db: finite(self.max_cut_db, d.max_cut_db).clamp(0.0, 30.0),
            speed_ms: finite(self.speed_ms, d.speed_ms).clamp(50.0, 10_000.0),
            floor_db: finite(self.floor_db, d.floor_db).clamp(-90.0, -10.0),
            loudness: self.loudness,
        }
    }
}

/// Window of the short-term loudness that decides whether there is signal.
const PRESENT_MS: f32 = 30.0;

pub(crate) struct LevellerUnit {
    sample_rate: f32,
    spec: LevellerSpec,
    present_keep: f32,
    average_keep: f32,
    gain_keep: f32,
    floor_power: f32,
    target_power: f32,
    lowest: f32,
    highest: f32,
    /// Short-term and long-term mean square.
    present: f32,
    average: f32,
    gain: f32,
    /// Largest cut since the meter was read, as a gain.
    deepest: f32,
    /// The ear's weighting of each channel, when it measures as the ear hears.
    weights: [super::k_weight::KWeight; CHANNELS],
}

impl LevellerUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let mut unit = Self {
            sample_rate: sample_rate as f32,
            spec: LevellerSpec::default(),
            present_keep: smoothing(PRESENT_MS, sample_rate as f32),
            average_keep: 0.0,
            gain_keep: 0.0,
            floor_power: 0.0,
            target_power: 0.0,
            lowest: 1.0,
            highest: 1.0,
            present: 0.0,
            average: 0.0,
            gain: 1.0,
            deepest: 1.0,
            weights: [super::k_weight::KWeight::new(sample_rate as f32); CHANNELS],
        };
        unit.configure(&LevellerSpec::default());
        unit
    }

    fn configure(&mut self, spec: &LevellerSpec) {
        let spec = spec.sanitised();
        if spec.loudness != self.spec.loudness {
            // Measured another way, the loudness so far means nothing: it
            // is learnt afresh (the gain glides from where it is).
            self.average = 0.0;
            for weight in &mut self.weights {
                weight.clear();
            }
        }
        self.spec = spec;
        self.average_keep = smoothing(spec.speed_ms, self.sample_rate);
        // The gain itself moves a little faster than the measurement, so
        // that the two together do not overshoot.
        self.gain_keep = smoothing(spec.speed_ms / 3.0, self.sample_rate);
        // As the ear hears: the two channels' mean squares added (a sound in
        // both is louder than in one), read in LUFS.
        let offset = if spec.loudness { -super::k_weight::LUFS_OFFSET_DB } else { 0.0 };
        self.floor_power = db_to_gain(spec.floor_db + offset).powi(2);
        self.target_power = db_to_gain(spec.target_db + offset).powi(2);
        self.lowest = db_to_gain(-spec.max_cut_db);
        self.highest = db_to_gain(spec.max_boost_db);
    }
}

impl Processor for LevellerUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Leveller(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let mut deepest = self.deepest;
        let loudness = self.spec.loudness;
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            let square = if loudness {
                let [left, right] = &mut self.weights;
                let (l, r) = (left.tick(frame[0]), right.tick(frame[1]));
                l * l + r * r
            } else {
                (frame[0] * frame[0] + frame[1] * frame[1]) * 0.5
            };
            self.present = square + (self.present - square) * self.present_keep;
            // Only what is clearly signal moves the long-term loudness; in a
            // pause everything holds still.
            if self.present > self.floor_power {
                if self.average == 0.0 {
                    self.average = self.present;
                }
                self.average = self.present + (self.average - self.present) * self.average_keep;
                let wanted = (self.target_power / self.average.max(1e-12)).sqrt().clamp(self.lowest, self.highest);
                self.gain = wanted + (self.gain - wanted) * self.gain_keep;
            }
            frame[0] *= self.gain;
            frame[1] *= self.gain;
            deepest = deepest.min(self.gain);
        }
        if self.present < 1e-30 {
            self.present = 0.0;
        }
        for weight in &mut self.weights {
            weight.flush();
        }
        self.deepest = deepest;
    }

    fn clear(&mut self) {
        self.present = 0.0;
        self.average = 0.0;
        self.gain = 1.0;
        self.deepest = 1.0;
        for weight in &mut self.weights {
            weight.clear();
        }
    }

    fn reduction_db(&mut self) -> f32 {
        let reduction = -20.0 * self.deepest.max(1e-9).log10();
        self.deepest = self.gain.min(1.0);
        reduction.max(0.0)
    }
}

// ---------------------------------------------------------------- echo ----

/// Longest time of one tap.
pub const MAX_ECHO_MS: f32 = 10_000.0;
/// Strongest feedback, either way: a repeat never comes back louder.
pub const MAX_FEEDBACK: f32 = 0.95;
/// Most taps in one echo.
pub const MAX_TAPS: usize = 8;
/// How fast a repeat's time follows a change (a time constant, s): the
/// repeats bend like a tape's on the way instead of being cut off.
const TIME_GLIDE_SECONDS: f32 = 0.06;
/// How long a repeat's filter takes to reach a new frequency, s.
const TONE_GLIDE_SECONDS: f32 = 0.005;
/// How fast a repeat's level, pan and width follow a change, s.
const LEVEL_GLIDE_SECONDS: f32 = 0.01;

/// One line of repeats: its own time, its own decay, its own place in the
/// stereo picture.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tap {
    pub enabled: bool,
    /// Time between repeats, ms.
    pub time_ms: f32,
    /// How much of each repeat goes into the next, -0.95 to 0.95; below
    /// zero every other repeat is upside down, which sounds hollower.
    pub feedback: f32,
    /// Level of this tap among the others, dB.
    pub level_db: f32,
    /// Left (-1) to right (+1).
    pub pan: f32,
    /// Stereo width of the repeats: 1 as it came in, 0 mono, -1 with the
    /// sides swapped.
    pub width: f32,
    /// Each repeat loses what is above / below these frequencies, as echoes
    /// in a room do; 0 = off.
    pub lowpass_hz: f32,
    pub highpass_hz: f32,
    /// Coarseness of the repeats, in bits per sample; 0 = untouched.
    pub bits: f32,
    /// The repeats go from side to side: the first on the left (on the
    /// right with the width turned round), the next on the other side, and
    /// so on. The line takes the middle of what comes in.
    pub ping_pong: bool,
}

impl Default for Tap {
    fn default() -> Self {
        Self {
            enabled: true,
            time_ms: 250.0,
            feedback: 0.35,
            level_db: 0.0,
            pan: 0.0,
            width: 1.0,
            lowpass_hz: 6000.0,
            highpass_hz: 0.0,
            bits: 0.0,
            ping_pong: false,
        }
    }
}

impl Tap {
    pub fn sanitised(self) -> Self {
        let d = Self::default();
        let bits = finite(self.bits, 0.0).round();
        Self {
            enabled: self.enabled,
            time_ms: finite(self.time_ms, d.time_ms).clamp(1.0, MAX_ECHO_MS),
            feedback: finite(self.feedback, d.feedback).clamp(-MAX_FEEDBACK, MAX_FEEDBACK),
            level_db: finite(self.level_db, d.level_db).clamp(EchoSpec::OFF_DB, 6.0),
            pan: finite(self.pan, 0.0).clamp(-1.0, 1.0),
            width: finite(self.width, 1.0).clamp(-1.0, 1.0),
            lowpass_hz: finite(self.lowpass_hz, 0.0).clamp(0.0, 20_000.0),
            highpass_hz: finite(self.highpass_hz, 0.0).clamp(0.0, 20_000.0),
            bits: if (2.0..24.0).contains(&bits) { bits } else { 0.0 },
            ping_pong: self.ping_pong,
        }
    }

    /// The time of `division` of a whole note (1 = whole, 0.25 = a
    /// quarter) at `bpm` beats of a quarter note per minute; `dotted` is
    /// half as long again, `triplet` two thirds.
    pub fn note_ms(bpm: f32, division: f32, dotted: bool, triplet: bool) -> f32 {
        let quarter = 60_000.0 / bpm.clamp(EchoSpec::MIN_BPM, EchoSpec::MAX_BPM);
        let mut ms = quarter * 4.0 * division;
        if dotted {
            ms *= 1.5;
        }
        if triplet {
            ms *= 2.0 / 3.0;
        }
        ms
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EchoSpec {
    /// Level of all the repeats together, dB.
    pub wet_db: f32,
    /// Level of the original, dB.
    pub dry_db: f32,
    /// One to [`MAX_TAPS`] lines of repeats, each fed from the input.
    pub taps: Vec<Tap>,
    /// Tempo the window's note buttons count in, beats per minute. Only a
    /// help for setting the times: the sound does not use it.
    pub bpm: f32,
    /// How much quieter the repeats are while the voice is heard, dB (0:
    /// not at all). They keep building up underneath and come up in the
    /// pauses: the words stay clear, the echo fills the gaps.
    pub duck_db: f32,
}

impl Default for EchoSpec {
    fn default() -> Self {
        Self { wet_db: -12.0, dry_db: 0.0, taps: vec![Tap::default()], bpm: 120.0, duck_db: 0.0 }
    }
}

impl EchoSpec {
    pub const OFF_DB: f32 = -60.0;
    /// The most the repeats are made quieter under the voice, dB.
    pub const MAX_DUCK_DB: f32 = 30.0;
    pub const MIN_BPM: f32 = 20.0;
    pub const MAX_BPM: f32 = 300.0;

    /// The same setting with every value in range and at least one tap.
    pub fn sanitised(&self) -> Self {
        let d = Self::default();
        let mut taps: Vec<Tap> = self.taps.iter().take(MAX_TAPS).map(|tap| tap.sanitised()).collect();
        if taps.is_empty() {
            taps.push(Tap::default());
        }
        Self {
            wet_db: finite(self.wet_db, d.wet_db).clamp(Self::OFF_DB, 6.0),
            dry_db: finite(self.dry_db, d.dry_db).clamp(Self::OFF_DB, 6.0),
            taps,
            bpm: finite(self.bpm, d.bpm).clamp(Self::MIN_BPM, Self::MAX_BPM),
            duck_db: finite(self.duck_db, d.duck_db).clamp(0.0, Self::MAX_DUCK_DB),
        }
    }
}

#[derive(Clone, Copy)]
struct Tone {
    c: Coefficients,
    state: [f64; 2],
    /// Moving to new coefficients: how much they change each sample, and
    /// for how many samples more (stepped at once, a filter rings: a click).
    step: Coefficients,
    gliding: u32,
}

impl Tone {
    #[inline]
    fn run(&mut self, input: f32) -> f32 {
        if self.gliding > 0 {
            for (c, step) in self.c.iter_mut().zip(self.step) {
                *c += step;
            }
            self.gliding -= 1;
        }
        let x = input as f64;
        let y = self.c[0] * x + self.state[0];
        self.state[0] = self.c[1] * x - self.c[3] * y + self.state[1];
        self.state[1] = self.c[2] * x - self.c[4] * y;
        y as f32
    }
}

/// One tap at work.
struct Line {
    /// The tap exactly as it was given, to recognise the same setting.
    given: Tap,
    /// The same with every value in range: what the line works from.
    tap: Tap,
    /// Whether it is switched on and audible.
    active: bool,
    /// What was played, as a ring of stereo frames. Empty until the tap is
    /// first used, and only as long as its time needs: an unused tap takes
    /// no memory, a short one little.
    /// The repeats' memory, written round and round at `write`; read
    /// `delay` frames behind, which glides to `frames` when the time is
    /// changed (as a tape's would), so that the repeats are never cut off.
    ring: Vec<f32>,
    write: usize,
    frames: usize,
    delay: f64,
    glide: f64,
    feedback: f32,
    ping_pong: bool,
    /// Level, pan and width in one: output = mix × repeat; and the mix as
    /// it is now, gliding to it (a step in the level is a click).
    mix: [[f32; CHANNELS]; CHANNELS],
    mix_now: [[f32; CHANNELS]; CHANNELS],
    mix_glide: f32,
    /// Whether sound has gone through since it was set up or cleared:
    /// before, a new setting is simply taken, there is nothing to glide from.
    sounding: bool,
    /// Steps per unit for coarse repeats; 0 = untouched.
    steps: f32,
    /// Low-pass and high-pass in the path from one repeat to the next.
    tone: [Option<[Tone; CHANNELS]>; 2],
    /// The frequency each of those was built for; 0 = there is none.
    built: [f32; 2],
}

impl Line {
    fn new() -> Self {
        Self {
            given: Tap { enabled: false, ..Tap::default() },
            tap: Tap { enabled: false, ..Tap::default() },
            active: false,
            ring: Vec::new(),
            write: 0,
            frames: 1,
            delay: 1.0,
            glide: 1.0,
            feedback: 0.0,
            ping_pong: false,
            mix: [[0.0; CHANNELS]; CHANNELS],
            mix_now: [[0.0; CHANNELS]; CHANNELS],
            mix_glide: 1.0,
            sounding: false,
            steps: 0.0,
            tone: [None, None],
            built: [0.0; 2],
        }
    }

    fn configure(&mut self, tap: Tap, sample_rate: f32) {
        let was = self.tap;
        self.tap = tap;
        self.active = tap.enabled && tap.level_db > EchoSpec::OFF_DB;
        if !self.active {
            // Whatever was ringing must not come back when it is switched on again.
            if was.enabled {
                self.clear();
            }
            return;
        }
        let longest = (MAX_ECHO_MS * 0.001 * sample_rate) as usize + 1;
        let frames = ((tap.time_ms * 0.001 * sample_rate).round() as usize).clamp(1, longest);
        self.glide = 1.0 - (-1.0 / (f64::from(TIME_GLIDE_SECONDS) * f64::from(sample_rate))).exp();
        self.mix_glide = 1.0 - (-1.0 / (LEVEL_GLIDE_SECONDS * sample_rate)).exp();
        // A knob turned changes one thing; more than one at once is another
        // tap moved into this line (one before it was removed): that one
        // starts afresh rather than gliding from what this line held.
        let changed = [
            was.time_ms != tap.time_ms,
            was.level_db != tap.level_db,
            was.feedback != tap.feedback,
            was.pan != tap.pan,
            was.width != tap.width,
            was.ping_pong != tap.ping_pong,
            was.lowpass_hz != tap.lowpass_hz,
            was.highpass_hz != tap.highpass_hz,
            was.bits != tap.bits,
        ]
        .iter()
        .filter(|changed| **changed)
        .count();
        let replaced = was.enabled && changed > 1;
        if replaced {
            self.ring.fill(0.0);
            for tone in self.tone.iter_mut().flatten().flatten() {
                tone.state = [0.0; 2];
            }
        }
        let starting = !was.enabled || self.ring.is_empty() || !self.sounding || replaced;
        // Room for the time asked and for the one being left.
        let needed = frames.max(self.delay.ceil() as usize) + 2;
        if self.ring.len() < needed * CHANNELS {
            // A tap switched on for the first time, or made longer than
            // ever: this happens on a change in the window, not while audio
            // just flows. A little more than asked, so that a slider dragged
            // upwards does not ask at every step; what is ringing is kept, in
            // order, oldest first.
            let room = needed.max(self.ring.len() / CHANNELS * 3 / 2).min(longest + 2);
            let mut ring = vec![0.0; room * CHANNELS];
            let old = self.ring.len() / CHANNELS;
            for k in 0..old {
                let from = ((self.write + k) % old) * CHANNELS;
                ring[k * CHANNELS..(k + 1) * CHANNELS].copy_from_slice(&self.ring[from..from + CHANNELS]);
            }
            self.ring = ring;
            self.write = old % room;
        }
        self.frames = frames;
        if starting {
            // Nothing ringing to glide from.
            self.delay = frames as f64;
        }
        self.feedback = tap.feedback;
        if tap.ping_pong != self.ping_pong {
            self.ping_pong = tap.ping_pong;
            self.ring.fill(0.0);
        }
        let level = db_to_gain(tap.level_db);
        let left = level * (1.0 - tap.pan).min(1.0);
        let right = level * (1.0 + tap.pan).min(1.0);
        let same = (1.0 + tap.width) * 0.5;
        let other = (1.0 - tap.width) * 0.5;
        self.mix = [[left * same, left * other], [right * other, right * same]];
        if starting {
            self.mix_now = self.mix;
        }
        self.steps = if tap.bits >= 2.0 { 2f32.powf(tap.bits - 1.0) } else { 0.0 };
        // Compared with what the filters were built for, not with the last
        // setting: a tap that was off in between stored its settings without
        // rebuilding anything.
        for (index, (kind, freq)) in [(BandKind::LowPass, tap.lowpass_hz), (BandKind::HighPass, tap.highpass_hz)].into_iter().enumerate() {
            if freq == self.built[index] {
                continue;
            }
            self.built[index] = freq;
            // Switched off, a filter that is sounding glides to one that
            // changes nothing, rather than dropping out.
            if freq <= 0.0 && (starting || self.tone[index].is_none()) {
                self.tone[index] = None;
                continue;
            }
            let c = if freq <= 0.0 {
                [1.0, 0.0, 0.0, 0.0, 0.0]
            } else {
                eq::coefficients(&Band::new(kind, freq, 0.0, std::f32::consts::FRAC_1_SQRT_2), sample_rate as f64)
            };
            match &mut self.tone[index] {
                // Moved: new coefficients, the memory kept (made anew, the
                // filter started from silence in the middle of the repeats,
                // a click).
                Some(filters) if !starting => {
                    let samples = (TONE_GLIDE_SECONDS * sample_rate).max(1.0) as u32;
                    for filter in filters.iter_mut() {
                        filter.step = std::array::from_fn(|k| (c[k] - filter.c[k]) / f64::from(samples));
                        filter.gliding = samples;
                    }
                }
                Some(filters) => {
                    for filter in filters.iter_mut() {
                        filter.c = c;
                        filter.gliding = 0;
                    }
                }
                None => self.tone[index] = Some([Tone { c, state: [0.0; 2], step: [0.0; 5], gliding: 0 }; CHANNELS]),
            }
        }
    }

    /// Takes one frame in, gives this tap's share of the output.
    #[inline]
    fn step(&mut self, input: [f32; CHANNELS]) -> [f32; CHANNELS] {
        self.sounding = true;
        let target = self.frames as f64;
        if self.delay != target {
            self.delay += (target - self.delay) * self.glide;
            if (target - self.delay).abs() < 1e-3 {
                self.delay = target;
            }
        }
        for (now, mix) in self.mix_now.iter_mut().flatten().zip(self.mix.iter().flatten()) {
            *now += (mix - *now) * self.mix_glide;
        }
        let room = self.ring.len() / CHANNELS;
        let back = (self.write as f64 - self.delay).rem_euclid(room as f64);
        let first = (back as usize).min(room - 1);
        let t = (back - first as f64) as f32;
        let mut repeat = if t == 0.0 {
            [self.ring[first * CHANNELS], self.ring[first * CHANNELS + 1]]
        } else {
            // Between frames while the time glides.
            let next = (first + 1) % room;
            let (a, b) = (first * CHANNELS, next * CHANNELS);
            [self.ring[a] + (self.ring[b] - self.ring[a]) * t, self.ring[a + 1] + (self.ring[b + 1] - self.ring[a + 1]) * t]
        };
        let at = self.write * CHANNELS;
        for filters in self.tone.iter_mut().flatten() {
            repeat[0] = filters[0].run(repeat[0]);
            repeat[1] = filters[1].run(repeat[1]);
        }
        if self.steps > 0.0 {
            repeat[0] = (repeat[0] * self.steps).round() / self.steps;
            repeat[1] = (repeat[1] * self.steps).round() / self.steps;
        }
        if self.ping_pong {
            // The middle goes in on the left; each repeat crosses over.
            self.ring[at] = (input[0] + input[1]) * 0.5 + repeat[1] * self.feedback;
            self.ring[at + 1] = repeat[0] * self.feedback;
        } else {
            self.ring[at] = input[0] + repeat[0] * self.feedback;
            self.ring[at + 1] = input[1] + repeat[1] * self.feedback;
        }
        self.write += 1;
        if self.write == room {
            self.write = 0;
        }
        let mix = &self.mix_now;
        [mix[0][0] * repeat[0] + mix[0][1] * repeat[1], mix[1][0] * repeat[0] + mix[1][1] * repeat[1]]
    }

    fn settle(&mut self) {
        for tone in self.tone.iter_mut().flatten().flatten() {
            for value in &mut tone.state {
                if value.abs() < 1e-30 {
                    *value = 0.0;
                }
            }
        }
    }

    fn clear(&mut self) {
        self.ring.fill(0.0);
        self.write = 0;
        self.delay = self.frames as f64;
        self.mix_now = self.mix;
        self.sounding = false;
        for tone in self.tone.iter_mut().flatten().flatten() {
            tone.state = [0.0; 2];
        }
    }
}

/// The echo's ducking: the voice is heard over this long, s; counted from
/// nothing at this level to all of it at that, dBFS; the repeats go down
/// this quickly when it comes, stay down this long after it (the gaps
/// between syllables are shorter: the echo does not blink through them),
/// and come back this quickly, s.
const DUCK_POWER_SECONDS: f32 = 0.01;
const DUCK_FROM_DB: f32 = -50.0;
const DUCK_FULL_DB: f32 = -30.0;
const DUCK_RISE_SECONDS: f32 = 0.01;
const DUCK_HOLD_SECONDS: f32 = 0.1;
const DUCK_FALL_SECONDS: f32 = 0.1;

pub(crate) struct EchoUnit {
    sample_rate: f32,
    lines: [Line; MAX_TAPS],
    /// How many of the lines the setting uses.
    count: usize,
    wet_db: f32,
    dry_db: f32,
    wet: f32,
    dry: f32,
    /// The levels as they are now: new ones are glided to over a block.
    wet_now: f32,
    dry_now: f32,
    /// How much quieter the repeats get under the voice, dB (as set, and
    /// as now), the power of the voice heard, and how much of the voice is
    /// there now (0 to 1).
    duck_db: f32,
    duck_now: f32,
    power: f32,
    presence: f32,
    /// Frames the repeats stay down for yet, the voice gone.
    holding: u32,
}

impl EchoUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let mut unit = Self {
            sample_rate: sample_rate as f32,
            lines: std::array::from_fn(|_| Line::new()),
            count: 0,
            wet_db: f32::NAN,
            dry_db: f32::NAN,
            wet: 0.0,
            dry: 1.0,
            wet_now: f32::NAN,
            dry_now: f32::NAN,
            duck_db: 0.0,
            duck_now: 0.0,
            power: 0.0,
            presence: 0.0,
            holding: 0,
        };
        unit.configure(&EchoSpec::default());
        unit
    }

    /// Whether the setting is the one already at work. Compares in place:
    /// this runs for every block of audio.
    fn matches(&self, spec: &EchoSpec) -> bool {
        spec.wet_db == self.wet_db
            && spec.dry_db == self.dry_db
            && spec.duck_db == self.duck_db
            && spec.taps.len() == self.count
            && spec.taps.iter().zip(&self.lines).all(|(tap, line)| *tap == line.given)
    }

    fn configure(&mut self, spec: &EchoSpec) {
        let level = |db: f32| if db <= EchoSpec::OFF_DB || !db.is_finite() { 0.0 } else { db_to_gain(db.min(6.0)) };
        // Remembered as given, so that the same setting is recognised next time.
        self.wet_db = spec.wet_db;
        self.dry_db = spec.dry_db;
        self.wet = level(spec.wet_db);
        self.dry = level(spec.dry_db);
        self.duck_db = spec.duck_db;
        self.count = spec.taps.len().min(MAX_TAPS);
        for (index, line) in self.lines.iter_mut().enumerate() {
            match spec.taps.get(index) {
                Some(tap) => {
                    line.configure(tap.sanitised(), self.sample_rate);
                    line.given = *tap;
                }
                None => line.configure(Tap { enabled: false, ..Tap::default() }, self.sample_rate),
            }
        }
    }
}

impl Processor for EchoUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Echo(spec) = effect
            && !self.matches(spec)
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let lines = &mut self.lines[..self.count];
        if !self.wet_now.is_finite() {
            (self.wet_now, self.dry_now) = (self.wet, self.dry);
        }
        let frames = (stereo.len() / CHANNELS).max(1) as f32;
        let (wet_step, dry_step) = ((self.wet - self.wet_now) / frames, (self.dry - self.dry_now) / frames);
        let duck_to = finite(self.duck_db, 0.0).clamp(0.0, EchoSpec::MAX_DUCK_DB);
        let duck_step = (duck_to - self.duck_now) / frames;
        let ducking = duck_to > 0.0 || self.duck_now > 0.0;
        let rate = self.sample_rate;
        let keep = |seconds: f32| (-1.0 / (seconds * rate)).exp();
        let (power_keep, rise, fall) = (keep(DUCK_POWER_SECONDS), keep(DUCK_RISE_SECONDS), keep(DUCK_FALL_SECONDS));
        let hold = (DUCK_HOLD_SECONDS * rate) as u32;
        for (index, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
            let (wet, dry) = (self.wet_now + wet_step * (index + 1) as f32, self.dry_now + dry_step * (index + 1) as f32);
            let input = [frame[0], frame[1]];
            // The voice heard, over 10 ms: how much of it is there, from
            // nothing at -50 dBFS to all of it at -30 dBFS; quick to come,
            // slow to go, so that the repeats come up in the pauses only.
            let wet = if ducking {
                self.duck_now += duck_step;
                let square = (input[0] * input[0]).max(input[1] * input[1]);
                self.power = square + (self.power - square) * power_keep;
                let level_db = 10.0 * self.power.max(1e-12).log10();
                let there = ((level_db - DUCK_FROM_DB) / (DUCK_FULL_DB - DUCK_FROM_DB)).clamp(0.0, 1.0);
                if there >= self.presence {
                    self.presence = there + (self.presence - there) * rise;
                    self.holding = hold;
                } else if self.holding > 0 {
                    self.holding -= 1;
                } else {
                    self.presence = there + (self.presence - there) * fall;
                }
                wet * db_to_gain(-self.duck_now * self.presence)
            } else {
                wet
            };
            let mut repeats = [0.0f32; CHANNELS];
            for line in lines.iter_mut().filter(|line| line.active) {
                let share = line.step(input);
                repeats[0] += share[0];
                repeats[1] += share[1];
            }
            frame[0] = input[0] * dry + repeats[0] * wet;
            frame[1] = input[1] * dry + repeats[1] * wet;
        }
        (self.wet_now, self.dry_now) = (self.wet, self.dry);
        self.duck_now = duck_to;
        if self.power < 1e-20 {
            self.power = 0.0;
        }
        for line in lines.iter_mut().filter(|line| line.active) {
            line.settle();
        }
    }

    fn clear(&mut self) {
        for line in &mut self.lines {
            line.clear();
        }
        self.power = 0.0;
        self.presence = 0.0;
        self.holding = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, amplitude: f32, frames: usize) -> Vec<f32> {
        let mut audio = vec![0.0f32; frames * CHANNELS];
        for (index, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
            let value = (std::f64::consts::TAU * 440.0 * index as f64 / rate as f64).sin() as f32 * amplitude;
            frame[0] = value;
            frame[1] = value;
        }
        audio
    }

    /// RMS of the last quarter, in dBFS.
    fn settled_db(audio: &[f32]) -> f32 {
        let tail = &audio[audio.len() * 3 / 4..];
        let energy: f64 = tail.iter().map(|sample| (*sample as f64).powi(2)).sum();
        (10.0 * (energy / tail.len() as f64).max(1e-20).log10()) as f32
    }

    #[test]
    fn ducked_repeats_are_quieter_under_the_voice_and_come_up_after() {
        // A word, then a pause: the repeat of the word heard during the next
        // word is ducked; the last repeat, in the pause, is whole.
        let rate = 48_000u32;
        let echo = |duck_db: f32| EchoSpec { wet_db: 0.0, dry_db: -60.0, taps: vec![Tap { time_ms: 500.0, feedback: 0.0, ..Tap::default() }], duck_db, ..EchoSpec::default() };
        // Words of 250 ms at 0.3, 50 ms apart, three of them, then quiet.
        let input: Vec<f32> = (0..rate as usize * 2)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let word = t < 0.9 && (t % 0.3) < 0.25;
                let v = if word { 0.3 * (std::f32::consts::TAU * 200.0 * t).sin() } else { 0.0 };
                [v, v]
            })
            .collect();
        let run = |spec: EchoSpec| {
            let mut unit = EchoUnit::new(rate);
            unit.apply(&Effect::Echo(spec));
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            audio
        };
        let level = |audio: &[f32], from: f32, to: f32| {
            let part = &audio[(from * rate as f32) as usize * 2..(to * rate as f32) as usize * 2];
            (part.iter().map(|v| v * v).sum::<f32>() / part.len() as f32).sqrt()
        };
        let (plain, ducked) = (run(echo(0.0)), run(echo(20.0)));
        // The first word's repeat sounds under the third word.
        let under = 20.0 * (level(&ducked, 0.62, 0.75) / level(&plain, 0.62, 0.75)).log10();
        assert!(under < -15.0, "under the voice: {under:.1} dB");
        // The last word's repeat, from 1.1 s, is in the pause: whole once
        // it has come back, 0.4 s after the voice stopped.
        let after = 20.0 * (level(&ducked, 1.25, 1.35) / level(&plain, 1.25, 1.35)).log10();
        assert!(after > -1.5, "in the pause: {after:.1} dB");
    }

    #[test]
    fn leveller_brings_quiet_and_loud_to_the_same_loudness() {
        for rate in [48000u32, 192000] {
            for amplitude in [0.02f32, 0.1, 0.5] {
                let mut unit = LevellerUnit::new(rate);
                unit.apply(&Effect::Leveller(LevellerSpec { target_db: -20.0, max_boost_db: 20.0, max_cut_db: 20.0, speed_ms: 300.0, ..Default::default() }));
                let mut audio = tone(rate, amplitude, rate as usize * 4);
                unit.run(&mut audio);
                let heard = settled_db(&audio);
                assert!((heard - -20.0).abs() < 0.3, "{rate}: {amplitude} came out at {heard:.2} dB");
            }
        }
    }

    #[test]
    fn as_the_ear_hears_a_bright_sound_is_turned_down_more_and_the_target_is_lufs() {
        let rate = 48_000;
        let settle = |hz: f64, loudness: bool| {
            let mut unit = LevellerUnit::new(rate);
            unit.apply(&Effect::Leveller(LevellerSpec { loudness, ..LevellerSpec::default() }));
            let mut audio: Vec<f32> = (0..rate as usize * 8)
                .flat_map(|n| {
                    let v = 0.1 * (std::f64::consts::TAU * hz * n as f64 / f64::from(rate)).sin() as f32;
                    [v, v]
                })
                .collect();
            unit.run(&mut audio);
            settled_db(&audio)
        };
        // Measured plainly, a tone at 1 kHz and one at 8 kHz end equal.
        assert!((settle(1000.0, false) - settle(8000.0, false)).abs() < 0.2);
        // As the ear hears, the bright one lower: the weighting lifts 8 kHz
        // by 4 dB and 1 kHz by 0.7...
        let (middle, bright) = (settle(1000.0, true), settle(8000.0, true));
        assert!((middle - bright - 3.3).abs() < 0.4, "1 kHz {middle}, 8 kHz {bright}");
        // ...and the 1 kHz tone in both channels at -20 LUFS: each channel's
        // weighted mean square half of 10^((-20 + 0.691) / 10).
        let expected = 10.0 * (0.5 * 10f32.powf((-20.0 + 0.691) / 10.0)).log10() - 0.69;
        assert!((middle - expected).abs() < 0.3, "{middle} against {expected}");
    }

    #[test]
    fn leveller_respects_its_limits_and_leaves_silence_alone() {
        let rate = 48000u32;
        // 40 dB too quiet, allowed to add 6: it adds exactly 6.
        let mut unit = LevellerUnit::new(rate);
        unit.apply(&Effect::Leveller(LevellerSpec { target_db: -10.0, max_boost_db: 6.0, speed_ms: 200.0, floor_db: -70.0, ..Default::default() }));
        let mut audio = tone(rate, 0.00447, rate as usize * 3);
        let before = settled_db(&audio);
        unit.run(&mut audio);
        assert!((settled_db(&audio) - before - 6.0).abs() < 0.2, "{}", settled_db(&audio) - before);

        // Background below the floor is not turned up, however long it lasts.
        let mut unit = LevellerUnit::new(rate);
        unit.apply(&Effect::Leveller(LevellerSpec { floor_db: -40.0, ..Default::default() }));
        let original = tone(rate, 0.001, rate as usize * 3);
        let mut audio = original.clone();
        unit.run(&mut audio);
        assert_eq!(audio, original);

        // And after speech, a pause keeps the gain where it was.
        let mut unit = LevellerUnit::new(rate);
        unit.apply(&Effect::Leveller(LevellerSpec { target_db: -20.0, speed_ms: 200.0, floor_db: -40.0, ..Default::default() }));
        let mut speech = tone(rate, 0.02, rate as usize * 2);
        unit.run(&mut speech);
        let gain_then = unit.gain;
        let mut pause = tone(rate, 0.0005, rate as usize * 2);
        unit.run(&mut pause);
        assert!((unit.gain - gain_then).abs() < 0.01 * gain_then, "the gain drifted from {gain_then} to {}", unit.gain);
        assert!(gain_then > 3.0);
    }

    fn one_tap(tap: Tap) -> EchoSpec {
        EchoSpec { wet_db: 0.0, dry_db: 0.0, taps: vec![tap], ..EchoSpec::default() }
    }

    fn plain(time_ms: f32, feedback: f32) -> Tap {
        Tap { time_ms, feedback, lowpass_hz: 0.0, ..Tap::default() }
    }

    /// One click on the left and its opposite on the right, then silence.
    fn click(frames: usize) -> Vec<f32> {
        let mut audio = vec![0.0f32; frames * CHANNELS];
        audio[0] = 1.0;
        audio[1] = -1.0;
        audio
    }

    #[test]
    fn echo_repeats_at_the_set_time_each_time_quieter() {
        for rate in [44100u32, 48000, 96000] {
            let mut unit = EchoUnit::new(rate);
            unit.apply(&Effect::Echo(one_tap(plain(100.0, 0.5))));
            let mut audio = click(rate as usize / 2);
            unit.run(&mut audio);
            let step = rate as usize / 10;
            assert_eq!(audio[0], 1.0);
            assert_eq!(audio[step * CHANNELS], 1.0, "{rate}: first repeat");
            assert_eq!(audio[step * CHANNELS + 1], -1.0, "{rate}: the channels stay apart");
            assert_eq!(audio[2 * step * CHANNELS], 0.5, "{rate}: second repeat");
            assert_eq!(audio[3 * step * CHANNELS], 0.25, "{rate}: third repeat");
            // Nothing in between.
            assert_eq!(audio[(step + 7) * CHANNELS], 0.0);
        }
    }

    #[test]
    fn echo_taps_each_keep_their_own_time_level_and_place() {
        let rate = 48000u32;
        let mut unit = EchoUnit::new(rate);
        let spec = EchoSpec {
            wet_db: 0.0,
            dry_db: 0.0,
            taps: vec![
                // 50 ms, hard left.
                Tap { pan: -1.0, ..plain(50.0, 0.0) },
                // 80 ms, half as loud, mono.
                Tap { level_db: -6.0206, width: 0.0, ..plain(80.0, 0.0) },
                // 120 ms, sides swapped.
                Tap { width: -1.0, ..plain(120.0, 0.0) },
                // Switched off: must not be heard at 20 ms.
                Tap { enabled: false, ..plain(20.0, 0.0) },
            ],
            ..EchoSpec::default()
        };
        unit.apply(&Effect::Echo(spec.clone()));
        // Left only, so that the place of each repeat can be told.
        let mut audio = vec![0.0f32; 9600 * CHANNELS];
        audio[0] = 1.0;
        unit.run(&mut audio);
        let at = |ms: usize| {
            let frame = ms * rate as usize / 1000;
            [audio[frame * CHANNELS], audio[frame * CHANNELS + 1]]
        };
        assert_eq!(at(20), [0.0, 0.0]);
        assert_eq!(at(50), [1.0, 0.0]);
        let [left, right] = at(80);
        assert!((left - 0.25).abs() < 1e-4 && (right - 0.25).abs() < 1e-4, "{left} {right}");
        assert_eq!(at(120), [0.0, 1.0]);

        // The same setting again changes nothing and rebuilds nothing.
        assert!(unit.matches(&spec));
        // Removing a tap silences it at once.
        let fewer = EchoSpec { taps: spec.taps[1..].to_vec(), ..spec };
        unit.apply(&Effect::Echo(fewer));
        let mut audio = vec![0.0f32; 9600 * CHANNELS];
        audio[0] = 1.0;
        unit.run(&mut audio);
        assert_eq!(audio[50 * 48 * CHANNELS], 0.0);
        assert!((audio[80 * 48 * CHANNELS] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn echo_time_turned_while_playing_bends_the_repeats_instead_of_cutting_them() {
        // The repeats' memory was wiped at every new time: while the knob
        // was dragged the echo fell silent, and came back with a click.
        let rate = 48000u32;
        let mut unit = EchoUnit::new(rate);
        let spec = |time: f32| EchoSpec { wet_db: 0.0, dry_db: EchoSpec::OFF_DB, taps: vec![Tap { feedback: 0.5, ..plain(time, 0.0) }], ..EchoSpec::default() };
        unit.apply(&Effect::Echo(spec(200.0)));
        let mut audio = tone(rate, 0.5, 24_000);
        unit.run(&mut audio);
        let level = |audio: &[f32]| (audio.iter().map(|v| v * v).sum::<f32>() / audio.len() as f32).sqrt();
        let before = level(&audio[audio.len() - 4800..]);
        unit.apply(&Effect::Echo(spec(300.0)));
        let mut after = tone(rate, 0.5, 4800);
        unit.run(&mut after);
        let now = level(&after);
        assert!(now > 0.5 * before, "the repeats fell from {before} to {now}");
        let steepest = after.chunks_exact(CHANNELS).map(|f| f[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        let usual = audio[audio.len() - 4800..].chunks_exact(CHANNELS).map(|f| f[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(steepest < 2.0 * usual, "a step of {steepest} against {usual} as it played");
    }

    #[test]
    fn echo_coarse_repeats_take_a_few_values_only() {
        let rate = 48000u32;
        let mut unit = EchoUnit::new(rate);
        unit.apply(&Effect::Echo(EchoSpec { wet_db: 0.0, dry_db: EchoSpec::OFF_DB, taps: vec![Tap { bits: 3.0, ..plain(10.0, 0.0) }], ..EchoSpec::default() }));
        let mut audio = tone(rate, 0.9, 9600);
        unit.run(&mut audio);
        let mut values: Vec<i32> = audio.iter().map(|sample| (sample * 1000.0).round() as i32).collect();
        values.sort_unstable();
        values.dedup();
        // Three bits: steps of a quarter.
        assert!(values.len() <= 9, "{values:?}");
        assert!(values.iter().all(|value| value % 250 == 0), "{values:?}");
    }

    #[test]
    fn echo_levels_filters_and_nonsense() {
        let rate = 48000u32;
        // With the repeats off it is the original, bit for bit.
        let mut unit = EchoUnit::new(rate);
        unit.apply(&Effect::Echo(EchoSpec { wet_db: EchoSpec::OFF_DB, ..Default::default() }));
        let original = tone(rate, 0.3, 9600);
        let mut audio = original.clone();
        unit.run(&mut audio);
        assert_eq!(audio, original);

        // A low-pass in the loop: a 5 kHz tone's repeats are far quieter
        // than a 200 Hz tone's.
        let level = |freq: f64| {
            let mut unit = EchoUnit::new(rate);
            let tap = Tap { lowpass_hz: 800.0, ..plain(50.0, 0.0) };
            unit.apply(&Effect::Echo(EchoSpec { wet_db: 0.0, dry_db: EchoSpec::OFF_DB, taps: vec![tap], ..EchoSpec::default() }));
            let mut audio = vec![0.0f32; 9600 * CHANNELS];
            for (index, frame) in audio.chunks_exact_mut(CHANNELS).enumerate() {
                let value = (std::f64::consts::TAU * freq * index as f64 / rate as f64).sin() as f32 * 0.5;
                frame[0] = value;
                frame[1] = value;
            }
            unit.run(&mut audio);
            settled_db(&audio)
        };
        assert!(level(200.0) - level(5000.0) > 25.0, "{} against {}", level(200.0), level(5000.0));

        let nan = f32::NAN;
        let mut unit = EchoUnit::new(rate);
        let wild = Tap { enabled: true, time_ms: nan, feedback: 9.0, level_db: 99.0, pan: nan, width: 7.0, lowpass_hz: nan, highpass_hz: -1.0, bits: nan, ping_pong: true };
        unit.apply(&Effect::Echo(EchoSpec { wet_db: nan, dry_db: 99.0, taps: vec![wild; 20], bpm: nan, duck_db: nan }));
        let mut audio = tone(rate, 0.5, 48000);
        unit.run(&mut audio);
        assert!(audio.iter().all(|sample| sample.is_finite() && sample.abs() < 400.0));
        // No taps at all is one default tap, not a crash.
        assert_eq!(EchoSpec { taps: Vec::new(), ..Default::default() }.sanitised().taps.len(), 1);
        let mut unit = EchoUnit::new(rate);
        unit.apply(&Effect::Echo(EchoSpec { taps: Vec::new(), ..Default::default() }));
        let mut audio = tone(rate, 0.5, 4800);
        unit.run(&mut audio);
    }

    #[test]
    fn ping_pong_repeats_go_from_side_to_side_and_feedback_can_turn_them_over() {
        for rate in [44100u32, 48000, 192000] {
            let step = rate as usize / 10;
            // A click in the middle, both sides alike.
            let click = |frames: usize| {
                let mut audio = vec![0.0f32; frames * CHANNELS];
                audio[0] = 1.0;
                audio[1] = 1.0;
                audio
            };
            let mut unit = EchoUnit::new(rate);
            unit.apply(&Effect::Echo(EchoSpec { dry_db: EchoSpec::OFF_DB, ..one_tap(Tap { ping_pong: true, ..plain(100.0, -0.5) }) }));
            let mut audio = click(step * 4 + 10);
            unit.run(&mut audio);
            let at = |n: usize| [audio[n * step * CHANNELS], audio[n * step * CHANNELS + 1]];
            // Left, right, left, the second upside down and so on.
            assert_eq!(at(1), [1.0, 0.0], "{rate}");
            assert_eq!(at(2), [0.0, -0.5], "{rate}");
            assert_eq!(at(3), [0.25, 0.0], "{rate}");
            // With the width turned round it starts on the right.
            let mut unit = EchoUnit::new(rate);
            unit.apply(&Effect::Echo(EchoSpec { dry_db: EchoSpec::OFF_DB, ..one_tap(Tap { ping_pong: true, width: -1.0, ..plain(100.0, 0.5) }) }));
            let mut audio = click(step * 3 + 10);
            unit.run(&mut audio);
            assert_eq!([audio[step * CHANNELS], audio[step * CHANNELS + 1]], [0.0, 1.0]);
            assert_eq!([audio[2 * step * CHANNELS], audio[2 * step * CHANNELS + 1]], [0.5, 0.0]);
        }
    }

    #[test]
    fn a_tap_can_be_ten_seconds_long_and_takes_only_the_memory_it_needs() {
        let rate = 48000u32;
        let mut unit = EchoUnit::new(rate);
        unit.apply(&Effect::Echo(EchoSpec { dry_db: EchoSpec::OFF_DB, ..one_tap(plain(20.0, 0.0)) }));
        assert!(unit.lines[0].ring.len() < rate as usize * CHANNELS / 2, "far less than ten seconds");
        unit.apply(&Effect::Echo(EchoSpec { dry_db: EchoSpec::OFF_DB, ..one_tap(plain(MAX_ECHO_MS, 0.0)) }));
        let mut audio = click(rate as usize * 10 + 100);
        unit.run(&mut audio);
        assert_eq!(audio[rate as usize * 10 * CHANNELS], 1.0);
        assert!(EchoSpec { taps: vec![plain(60_000.0, -3.0)], ..EchoSpec::default() }.sanitised().taps[0].time_ms == MAX_ECHO_MS);
        assert_eq!(plain(100.0, -3.0).sanitised().feedback, -MAX_FEEDBACK);
    }

    #[test]
    fn note_lengths_follow_the_tempo() {
        // At 120 a quarter is half a second.
        assert_eq!(Tap::note_ms(120.0, 0.25, false, false), 500.0);
        assert_eq!(Tap::note_ms(120.0, 1.0, false, false), 2000.0);
        assert_eq!(Tap::note_ms(120.0, 0.125, true, false), 375.0);
        assert!((Tap::note_ms(120.0, 0.25, false, true) - 333.333).abs() < 0.01);
        assert_eq!(Tap::note_ms(90.0, 0.0625, false, false), 1000.0 / 6.0);
        // An old echo without a tempo gets the usual one.
        let old: EchoSpec = serde_json::from_str(r#"{"wet_db":-10.0,"taps":[{"time_ms":300.0}]}"#).unwrap();
        assert_eq!(old.bpm, 120.0);
        assert!(!old.taps[0].ping_pong);
    }

    #[test]
    fn a_tap_switched_on_again_gets_the_filters_it_was_given_meanwhile() {
        let rate = 48000f32;
        let coefficients = |line: &Line| line.tone[0].expect("a low-pass")[0].c;
        let tap = |enabled: bool, lowpass_hz: f32| Tap { enabled, lowpass_hz, ..plain(50.0, 0.5) };
        let mut line = Line::new();
        line.configure(tap(true, 6000.0), rate);
        // Changed while off, then switched on with that same value.
        line.configure(tap(false, 800.0), rate);
        line.configure(tap(true, 800.0), rate);
        let mut fresh = Line::new();
        fresh.configure(tap(true, 800.0), rate);
        assert_eq!(coefficients(&line), coefficients(&fresh));
        // And the filter that was dropped while off stays dropped.
        line.configure(tap(false, 0.0), rate);
        line.configure(tap(true, 0.0), rate);
        assert!(line.tone[0].is_none());
    }
}
