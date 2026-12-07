//! Click suppressor: keyboard and mouse clicks, knocks on the desk.
//!
//! A click is told apart from speech by how it starts and how it ends. It
//! jumps out of whatever was there before in a fraction of a millisecond,
//! with much of its energy above 5 kHz where a vowel has little, and its
//! edge is gone again within a few milliseconds. A voice grows into its
//! syllables, brings its low harmonics along, and lasts.
//!
//! Listening happens on the waveform itself, in steps of about 0.3 ms: the
//! level between 5 and 16 kHz is compared with the loudest it has been over
//! the last 25 ms (so the pulses of a voice do not count as news). A step
//! far above that starts a click. The click is then watched as it develops,
//! and dropped as soon as it turns out to be something else: if it keeps
//! growing, if it does not die away, if it comes back again and again like
//! the pulses of a voice, or if the low frequencies rise with it the way a
//! vowel's do. A start of a vowel is usually recognised before anything is
//! done at all.
//!
//! What is done to a click is to put each frequency back where it was just
//! before the click: the spectrum of the moment before is measured, and while
//! the click lasts every band is held down to that level, never by more than
//! the set depth. In a pause the click thus sinks into the room tone, without
//! a hole in it. On top of a word the voice is in the measurement, so the
//! bands the voice fills pass untouched and only those the click dominates
//! (mostly its upper part) are cleaned: such a click goes only partly. Once
//! the edge is gone, what is left below (a knock's thump) is followed while
//! it keeps dying away.
//!
//! The work is done in short frames (5 ms, four of them overlapping), and
//! the sound is delayed by one frame, 5 ms, which is also what lets the
//! cleaning be in place when the click comes out. What is subtracted is
//! computed only while a click is under way; the rest of the time the output
//! is the input, delayed and bit for bit, and costs no transform at all.
//!
//! The method is classical signal processing, written for this project.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};

use super::eq::{self, Band, BandKind, Coefficients};
use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// Delay added, to within a tenth of a millisecond at every common rate.
pub(crate) const LATENCY_MS: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeclickSpec {
    /// How readily a sudden sound counts as a click, 0 to 1 (shown as a
    /// percentage). Higher also catches quieter clicks, and clicks on top of
    /// louder speech.
    pub sensitivity: f32,
    /// How far a click is turned down at most, dB. In a pause it never goes
    /// below the room tone anyway; 0 switches the effect off.
    pub depth_db: f32,
}

impl Default for DeclickSpec {
    fn default() -> Self {
        Self { sensitivity: 0.5, depth_db: 40.0 }
    }
}

impl DeclickSpec {
    pub const MAX_SENSITIVITY: f32 = 1.0;
    pub const MAX_DEPTH_DB: f32 = 60.0;

    pub fn sanitised(self) -> Self {
        let d = Self::default();
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        Self {
            sensitivity: finite(self.sensitivity, d.sensitivity).clamp(0.0, Self::MAX_SENSITIVITY),
            depth_db: finite(self.depth_db, d.depth_db).clamp(0.0, Self::MAX_DEPTH_DB),
        }
    }
}

/// Length of a frame: short enough for a small delay, long enough to tell
/// a click's upper frequencies from a voice's lower ones.
const WINDOW_SECONDS: f64 = 0.005;
/// A frame is cut into this many listening steps, and frames start this many
/// steps apart.
const BLOCKS_PER_FRAME: usize = 16;
const BLOCKS_PER_HOP: usize = 4;
/// Hann windows overlapping by three quarters, analysis times synthesis,
/// add up to this.
const OVERLAP_SUM: f32 = 1.5;

/// Where a click is listened for: above a vowel's formants, where a voice
/// is weak and a click is not, and below where microphones give up.
const HIGH_FROM_HZ: f32 = 5000.0;
const HIGH_TO_HZ: f32 = 16000.0;
/// Where a vowel announces itself.
const LOW_TO_HZ: f32 = 1000.0;

/// A click has to stand out of the loudest moment of this past stretch.
/// Longer than the pitch period of the lowest voice, so its pulses are
/// always in it.
const HOLD_SECONDS: f64 = 0.025;
/// How far above that a click has to be, dB, at sensitivity 0; full
/// sensitivity asks for this much less (18 to 6 dB, 12 by default).
const TRIGGER_DB: f32 = 18.0;
const TRIGGER_DB_RANGE: f32 = 12.0;
/// Below this power nothing is a click (about -110 dBFS).
const QUIET_POWER: f32 = 1e-11;

/// A click reaches its peak within this time...
const ONSET_SECONDS: f64 = 0.0006;
/// ...is at least 6 dB down this long after it (above 5 kHz even a
/// keycap's ring is over this soon; a consonant's burst holds on)...
const SUSTAIN_SECONDS: f64 = 0.0025;
/// ...and back to what was there before, or 20 dB down, after this long.
const RETURN_SECONDS: f64 = 0.015;
/// Nothing lasts longer than this, however it behaves.
const LONGEST_SECONDS: f64 = 0.08;
/// Once its edge is gone, a click's low end (a knock's thump) is followed
/// for as long as the frames still lose more than this (dB)...
const FADING_DB: f32 = 3.0;
/// ...and what they lose keeps falling from its peak by at least this much
/// per millisecond, give or take the tolerance: it is dying away, which a
/// voice that happens to have grown meanwhile does not.
const FADING_DB_PER_MS: f32 = 0.3;
const FADING_TOLERANCE_DB: f32 = 3.0;
/// A key can snap and then bottom out: two impacts are one click. More are
/// the pulses of a voice, or a rattle.
const MAX_IMPACTS: usize = 2;
/// A new impact jumps at least this much (power) from one step to the next;
/// anything slower is a sound growing.
const IMPACT_JUMP: f32 = 16.0;

/// Time constants of the level followers.
const HIGH_FAST_SECONDS: f64 = 0.001;
const LOW_FAST_SECONDS: f64 = 0.005;
const SLOW_SECONDS: f64 = 0.02;
/// A vowel: low frequencies grow by more than 3 dB (more than a voice's own
/// ripple) and bring at least ten times the energy that appeared up high.
const LOW_GROWTH: f32 = 2.0;
const LOW_SHARE: f32 = 10.0;

/// The moment before a click is measured over this many frames, half a frame
/// apart (17.5 ms in all, two pitch periods of a low voice), and every band
/// keeps the highest of them: the natural ups and downs of a voice are part
/// of what is kept.
const REFERENCE_FRAMES: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Listening.
    Idle,
    /// A click is under way: frames are being cleaned.
    Click,
    /// Its edge is gone. Frames are cleaned for as many hops as a frame
    /// is long, since they still hold its end, and after that for as long
    /// as what is left of it keeps dying away. Counts the hops.
    Fading(usize),
}

/// What is known about the click under way.
#[derive(Clone, Copy, Debug, Default)]
struct Event {
    /// The trigger's reference: fed to the hold while the click lasts, so
    /// that the click does not raise the bar for the next one.
    hold: f32,
    /// Slow levels of the high and low band before the click.
    high_before: f32,
    low_before: f32,
    /// Loudest step, loudest hop, and the most the fast high level has risen.
    peak: f32,
    peak_hop: f32,
    high_rise: f32,
    /// Steps since the click (or the latest one in the remains of an
    /// earlier one) began, and since its latest impact.
    age: usize,
    since_impact: usize,
    impacts: usize,
    /// Steps since the first click began.
    life: usize,
    /// An earlier click has already proven itself: if a later one in its
    /// remains turns out to be nothing, the remains are still followed.
    proven: bool,
    /// The most a frame has lost, dB, and hops since.
    most_lost: f32,
    since_most_lost: usize,
}

/// A biquad in transposed direct form II.
#[derive(Clone, Copy)]
struct Filter {
    c: Coefficients,
    s1: f64,
    s2: f64,
}

impl Filter {
    fn new(kind: BandKind, freq: f32, rate: f64) -> Self {
        let band = Band::new(kind, freq, 0.0, std::f32::consts::FRAC_1_SQRT_2);
        Self { c: eq::coefficients(&band, rate), s1: 0.0, s2: 0.0 }
    }

    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let c = &self.c;
        let y = c[0] * x + self.s1;
        self.s1 = c[1] * x - c[3] * y + self.s2;
        self.s2 = c[2] * x - c[4] * y;
        y
    }

    /// Let a dying tail reach exact zero, so that silence costs nothing.
    fn flush(&mut self) {
        if self.s1.abs() < 1e-30 {
            self.s1 = 0.0;
        }
        if self.s2.abs() < 1e-30 {
            self.s2 = 0.0;
        }
    }

    fn at_rest(&self) -> bool {
        self.s1 == 0.0 && self.s2 == 0.0
    }

    fn reset(&mut self) {
        self.s1 = 0.0;
        self.s2 = 0.0;
    }
}

pub(crate) struct DeclickUnit {
    spec: DeclickSpec,
    /// Trigger level (power ratio) and the lowest gain a band may get.
    threshold: f32,
    floor: f32,

    /// Frame length, step between frames, listening step, history length.
    size: usize,
    hop: usize,
    block_len: usize,
    capacity: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,

    /// The input, as rings of `capacity` samples; `write` is the newest.
    history: [Vec<f32>; CHANNELS],
    write: usize,
    /// What is to be subtracted from the output, as rings of `size` samples
    /// indexed like the input; `newest` is where the newest sample's goes.
    removal: [Vec<f32>; CHANNELS],
    newest: usize,
    /// Output samples still to come that may have something subtracted.
    removal_left: usize,
    /// Consecutive samples in which both channels were identical / silent.
    equal_run: usize,
    silent_run: usize,

    time: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    power: Vec<f32>,
    /// Each band's level just before the click, per channel, and for how
    /// many channels it was measured.
    reference: [Vec<f32>; CHANNELS],
    measured: usize,

    /// The listening filters: high band (fourth order below, second above)
    /// and low band.
    high_band: [Filter; 3],
    low_band: Filter,
    high_sum: f64,
    low_sum: f64,
    block_fill: usize,
    blocks_done: usize,
    previous_block: f32,
    high_fast: f32,
    low_fast: f32,
    high_slow: f32,
    low_slow: f32,
    high_fast_rate: f32,
    low_fast_rate: f32,
    slow_rate: f32,
    hop_max: f32,
    hop_sum: f32,
    /// Loudest step of each of the last hops, and the loudest of them.
    hold: Vec<f32>,
    hold_at: usize,
    hold_max: f32,
    /// Hops to go before anything may count as a click: after a start or a
    /// stretch of digital silence the hold does not know the room yet.
    warm: usize,

    phase: Phase,
    event: Event,
    /// A click has begun and the moment before it is still to be measured
    /// (normally at once, in the hop it began in).
    unmeasured: bool,
    onset_blocks: usize,
    sustain_blocks: usize,
    return_blocks: usize,
    longest_blocks: usize,
    tail_hops: usize,
    fading_per_hop: f32,

    /// Largest reduction of a frame since the meter last looked, dB.
    reduction: f32,
    #[cfg(test)]
    events: usize,
    #[cfg(test)]
    dropped: usize,
    /// Why candidates were let go, for studying recordings: vowel-like at
    /// the start, too many impacts, still growing, vowel-like while
    /// followed, staying, a word beginning in the remains.
    #[cfg(test)]
    why: [usize; 6],
}

impl DeclickUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000) as f64;
        let block_len = ((rate * WINDOW_SECONDS / BLOCKS_PER_FRAME as f64).round() as usize).max(1);
        let size = block_len * BLOCKS_PER_FRAME;
        let hop = block_len * BLOCKS_PER_HOP;
        // Room for the frame being delayed and for the frames measured
        // before a click, which end a hop back and reach further by half a
        // frame for each one but the first, and a whole one for that.
        let capacity = hop + size + (REFERENCE_FRAMES - 1) * size / 2;
        let bins = size / 2 + 1;

        let window: Vec<f32> =
            (0..size).map(|n| (0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / size as f64).cos()) as f32).collect();
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch_len = forward.get_scratch_len().max(inverse.get_scratch_len());

        let block_seconds = block_len as f64 / rate;
        let hop_seconds = hop as f64 / rate;
        let blocks = |seconds: f64| ((seconds / block_seconds).round() as usize).max(1);
        let rate_for = |seconds: f64| (1.0 - (-block_seconds / seconds).exp()) as f32;
        let hold_hops = ((HOLD_SECONDS / hop_seconds).ceil() as usize).max(1);

        let mut unit = Self {
            spec: DeclickSpec::default(),
            threshold: 1.0,
            floor: 1.0,
            size,
            hop,
            block_len,
            capacity,
            forward,
            inverse,
            window,
            history: [vec![0.0; capacity], vec![0.0; capacity]],
            write: 0,
            removal: [vec![0.0; size], vec![0.0; size]],
            newest: 0,
            removal_left: 0,
            equal_run: 0,
            silent_run: capacity,
            time: vec![0.0; size],
            spectrum: vec![Complex::default(); bins],
            scratch: vec![Complex::default(); scratch_len],
            power: vec![0.0; bins],
            reference: [vec![0.0; bins], vec![0.0; bins]],
            measured: 0,
            high_band: [
                Filter::new(BandKind::HighPass, HIGH_FROM_HZ, rate),
                Filter::new(BandKind::HighPass, HIGH_FROM_HZ, rate),
                Filter::new(BandKind::LowPass, HIGH_TO_HZ, rate),
            ],
            low_band: Filter::new(BandKind::LowPass, LOW_TO_HZ, rate),
            high_sum: 0.0,
            low_sum: 0.0,
            block_fill: 0,
            blocks_done: 0,
            previous_block: 0.0,
            high_fast: 0.0,
            low_fast: 0.0,
            high_slow: 0.0,
            low_slow: 0.0,
            high_fast_rate: rate_for(HIGH_FAST_SECONDS),
            low_fast_rate: rate_for(LOW_FAST_SECONDS),
            slow_rate: rate_for(SLOW_SECONDS),
            hop_max: 0.0,
            hop_sum: 0.0,
            hold: vec![0.0; hold_hops],
            hold_at: 0,
            hold_max: 0.0,
            warm: hold_hops,
            phase: Phase::Idle,
            event: Event::default(),
            unmeasured: false,
            onset_blocks: blocks(ONSET_SECONDS),
            sustain_blocks: blocks(SUSTAIN_SECONDS),
            return_blocks: blocks(RETURN_SECONDS),
            longest_blocks: blocks(LONGEST_SECONDS),
            tail_hops: BLOCKS_PER_FRAME / BLOCKS_PER_HOP,
            fading_per_hop: FADING_DB_PER_MS * (hop_seconds * 1000.0) as f32,
            reduction: 0.0,
            #[cfg(test)]
            events: 0,
            #[cfg(test)]
            why: [0; 6],
            #[cfg(test)]
            dropped: 0,
        };
        unit.configure(&DeclickSpec::default());
        unit
    }

    fn configure(&mut self, spec: &DeclickSpec) {
        // Kept exactly as given, so that the same setting is recognised.
        self.spec = *spec;
        let spec = spec.sanitised();
        let trigger_db = TRIGGER_DB - spec.sensitivity * TRIGGER_DB_RANGE;
        self.threshold = 10f32.powf(trigger_db / 10.0);
        self.floor = 10f32.powf(-spec.depth_db / 20.0);
    }

    /// One listening step is complete: `high` and `low` are the mean power
    /// of the two bands over it.
    fn listen(&mut self, high: f32, low: f32) {
        self.high_fast += (high - self.high_fast) * self.high_fast_rate;
        self.low_fast += (low - self.low_fast) * self.low_fast_rate;
        self.hop_max = self.hop_max.max(high);
        self.hop_sum += high;
        let previous = std::mem::replace(&mut self.previous_block, high);
        match self.phase {
            Phase::Idle | Phase::Fading(_) => {
                // Measured against what was there before the click under
                // way, if there is one.
                let (high_before, low_before) = match self.phase {
                    Phase::Idle => (self.high_slow, self.low_slow),
                    _ => (self.event.high_before, self.event.low_before),
                };
                let loud = self.warm == 0 && high >= self.threshold * self.hold_max.max(QUIET_POWER);
                #[cfg(test)]
                if loud && self.vowel_like(low_before, self.high_fast - high_before) {
                    self.why[0] += 1;
                }
                if loud && !self.vowel_like(low_before, self.high_fast - high_before) {
                    self.begin(high);
                } else if self.phase == Phase::Idle {
                    self.high_slow += (high - self.high_slow) * self.slow_rate;
                    self.low_slow += (low - self.low_slow) * self.slow_rate;
                } else if self.vowel_like(low_before, self.event.high_rise) {
                    // A word begins while the click's remains are followed.
                    #[cfg(test)]
                    {
                        self.why[5] += 1;
                    }
                    self.drop_event();
                }
            }
            Phase::Click => self.follow(high, previous),
        }
    }

    /// Whether the low frequencies have risen the way a vowel's do: clearly
    /// above their level `before`, by far more than `high_rise`.
    fn vowel_like(&self, before: f32, high_rise: f32) -> bool {
        self.low_fast > LOW_GROWTH * before && self.low_fast - before > LOW_SHARE * high_rise.max(0.0)
    }

    fn begin(&mut self, high: f32) {
        #[cfg(test)]
        {
            self.events += 1;
        }
        if self.phase == Phase::Idle {
            self.event = Event {
                hold: self.hold_max.max(QUIET_POWER),
                high_before: self.high_slow,
                low_before: self.low_slow,
                ..Event::default()
            };
            self.unmeasured = true;
        } else {
            // A click in the remains of the previous one is measured against
            // what was there before that one.
            self.event.proven = true;
        }
        let event = &mut self.event;
        event.peak = high;
        event.peak_hop = 0.0;
        event.age = 0;
        event.since_impact = 0;
        event.impacts = 1;
        self.phase = Phase::Click;
    }

    /// Watch a click develop, step by step, and drop it the moment it turns
    /// out to be a sound that is meant to be there.
    fn follow(&mut self, high: f32, previous: f32) {
        let event = &mut self.event;
        event.age += 1;
        event.life += 1;
        event.since_impact += 1;
        event.high_rise = event.high_rise.max(self.high_fast - event.high_before);
        let mut drop = false;
        if event.age <= self.onset_blocks {
            event.peak = event.peak.max(high);
        } else if previous <= 0.25 * event.peak && high >= IMPACT_JUMP * previous.max(QUIET_POWER) {
            // Struck again once it had died down: a key bottoming out, or the
            // next pulse of a voice.
            event.impacts += 1;
            event.peak = event.peak.max(high);
            event.since_impact = 0;
            drop = event.impacts > MAX_IMPACTS;
            #[cfg(test)]
            if drop {
                self.why[1] += 1;
            }
        } else if high > 2.0 * event.peak {
            // Still growing after its onset: a consonant, a word.
            drop = true;
            #[cfg(test)]
            {
                self.why[2] += 1;
            }
        }
        let (low_before, high_rise) = (event.low_before, event.high_rise);
        // The low frequencies rise with it the way a vowel's do.
        #[cfg(test)]
        if !drop && self.vowel_like(low_before, high_rise) {
            self.why[3] += 1;
        }
        drop |= self.vowel_like(low_before, high_rise);
        if drop {
            self.not_a_click();
        }
    }

    /// What started as a click is not one. If it began in the remains of
    /// an earlier click, those are still followed; otherwise cleaning stops.
    fn not_a_click(&mut self) {
        if self.event.proven {
            self.phase = Phase::Fading(self.tail_hops);
        } else {
            self.drop_event();
        }
    }

    /// Stop cleaning. What was cleaned so far was the part the frames weigh
    /// least, and the frames still to come carry the sound back in.
    fn drop_event(&mut self) {
        self.phase = Phase::Idle;
        // The sound that was there all along becomes what the next click
        // has to stand out of, at once: it is likely still going on.
        let last = (self.hold_at + self.hold.len() - 1) % self.hold.len();
        self.hold[last] = self.hold[last].max(self.event.peak);
        self.hold_max = self.hold_max.max(self.event.peak);
        #[cfg(test)]
        {
            self.dropped += 1;
        }
    }

    /// A hop is complete: judge the click by its course, and clean the
    /// newest frame while one is under way.
    fn step(&mut self) {
        let power = self.hop_sum / BLOCKS_PER_HOP as f32;
        let loudest = self.hop_max;
        self.hop_sum = 0.0;
        self.hop_max = 0.0;
        self.hold[self.hold_at] = if self.phase == Phase::Idle { loudest } else { self.event.hold };
        self.hold_at = (self.hold_at + 1) % self.hold.len();
        self.hold_max = self.hold.iter().copied().fold(0.0, f32::max);
        if self.silent_run >= self.hop {
            self.warm = self.hold.len();
        } else {
            self.warm = self.warm.saturating_sub(1);
        }

        match self.phase {
            Phase::Click => {
                let event = &mut self.event;
                event.peak_hop = event.peak_hop.max(power);
                if power <= (event.peak_hop * 0.01).max(event.high_before * 2.0) {
                    // Its edge is gone, 20 dB down or back to what was there
                    // before; what is left of it below may still be dying.
                    self.phase = Phase::Fading(0);
                } else if (event.since_impact >= self.sustain_blocks && power > event.peak_hop * 0.25)
                    || event.since_impact >= self.return_blocks
                {
                    // It stays: not a click.
                    #[cfg(test)]
                    {
                        self.why[4] += 1;
                    }
                    self.not_a_click();
                } else if event.life >= self.longest_blocks {
                    self.phase = Phase::Fading(0);
                }
            }
            Phase::Fading(hops) => {
                self.phase = Phase::Fading(hops + 1);
                self.event.life += BLOCKS_PER_HOP;
            }
            Phase::Idle => {}
        }
        let lost = if self.phase != Phase::Idle && self.floor < 1.0 && self.silent_run < self.size { self.suppress() } else { 0.0 };
        let event = &mut self.event;
        if lost > event.most_lost {
            event.most_lost = lost;
            event.since_most_lost = 0;
        } else {
            event.since_most_lost += 1;
        }
        if let Phase::Fading(hops) = self.phase
            && hops >= self.tail_hops
        {
            let expected = event.most_lost - self.fading_per_hop * event.since_most_lost as f32 + FADING_TOLERANCE_DB;
            let dying = lost > FADING_DB && lost <= expected;
            if !dying || event.life >= self.longest_blocks {
                self.phase = Phase::Idle;
            }
        }
    }

    /// Clean the newest frame. Returns how much it lost, dB.
    fn suppress(&mut self) -> f32 {
        // Two identical channels (a mono microphone) need only one.
        let mono = self.equal_run >= self.capacity;
        let channels = if mono { 1 } else { CHANNELS };
        if self.unmeasured {
            self.unmeasured = false;
            for channel in 0..channels {
                self.measure(channel);
            }
            self.measured = channels;
        }
        let mut worst = 0.0f32;
        for channel in 0..channels {
            let reference = if channel < self.measured { channel } else { 0 };
            worst = worst.max(self.clean(channel, reference, mono));
        }
        self.reduction = self.reduction.max(worst);
        worst
    }

    /// Window the frame of a channel that ends at `end` (an index into its
    /// history) and take its spectrum.
    fn analyse(&mut self, channel: usize, end: usize) {
        let start = (end + 1 + self.capacity - self.size) % self.capacity;
        let history = &self.history[channel];
        let first = (self.capacity - start).min(self.size);
        for ((out, sample), window) in self.time[..first].iter_mut().zip(&history[start..start + first]).zip(&self.window) {
            *out = sample * window;
        }
        let rest = self.size - first;
        for ((out, sample), window) in self.time[first..].iter_mut().zip(&history[..rest]).zip(&self.window[first..]) {
            *out = sample * window;
        }
        let _ = self.forward.process_with_scratch(&mut self.time, &mut self.spectrum, &mut self.scratch);
    }

    /// Measure the moment before the click: the frames that end where the
    /// hop it began in starts.
    fn measure(&mut self, channel: usize) {
        let bins = self.power.len();
        self.reference[channel].fill(0.0);
        for frame in 0..REFERENCE_FRAMES {
            let back = self.hop + frame * self.size / 2;
            let end = (self.write + self.capacity - back) % self.capacity;
            self.analyse(channel, end);
            for (power, bin) in self.power.iter_mut().zip(&self.spectrum) {
                *power = bin.norm_sqr();
            }
            // Neighbouring bands smoothed together: one band alone is a
            // noisy estimate.
            for (k, reference) in self.reference[channel].iter_mut().enumerate() {
                let smoothed = 0.25 * self.power[k.saturating_sub(1)] + 0.5 * self.power[k] + 0.25 * self.power[(k + 1).min(bins - 1)];
                *reference = reference.max(smoothed);
            }
        }
    }

    /// Hold every band of the newest frame of a channel down to its level
    /// before the click, and add what that takes away to what the output
    /// loses. Returns the reduction of the frame, dB.
    fn clean(&mut self, channel: usize, reference: usize, mono: bool) -> f32 {
        self.analyse(channel, self.write);
        let (mut total, mut kept, mut any) = (0.0f32, 0.0f32, false);
        for (bin, level) in self.spectrum.iter_mut().zip(&self.reference[reference]) {
            let power = bin.norm_sqr();
            total += power;
            if power > *level {
                let gain = (level / power).sqrt().max(self.floor);
                kept += gain * gain * power;
                *bin *= 1.0 - gain;
                any = true;
            } else {
                kept += power;
                *bin = Complex::default();
            }
        }
        if !any {
            return 0.0;
        }
        let last = self.spectrum.len() - 1;
        self.spectrum[0].im = 0.0;
        self.spectrum[last].im = 0.0;
        let _ = self.inverse.process_with_scratch(&mut self.spectrum, &mut self.time, &mut self.scratch);

        let scale = 1.0 / (OVERLAP_SUM * self.size as f32);
        // The frame's oldest sample is the one that goes out next.
        let first = if self.newest + 1 == self.size { 0 } else { self.newest + 1 };
        let targets = if mono { 0..CHANNELS } else { channel..channel + 1 };
        for target in targets {
            let removal = &mut self.removal[target];
            // The frame starts at `first` and wraps round to the beginning.
            let (wrapped, ahead) = removal.split_at_mut(first);
            let (early, late) = self.time.split_at(self.size - first);
            let (early_window, late_window) = self.window.split_at(self.size - first);
            for ((out, sample), window) in ahead.iter_mut().zip(early).zip(early_window) {
                *out += sample * window * scale;
            }
            for ((out, sample), window) in wrapped.iter_mut().zip(late).zip(late_window) {
                *out += sample * window * scale;
            }
        }
        self.removal_left = self.size;
        let reduction = 10.0 * (total / kept.max(1e-30)).log10();
        if reduction.is_finite() { reduction.max(0.0) } else { 0.0 }
    }

    fn filters_at_rest(&self) -> bool {
        self.high_band.iter().all(Filter::at_rest) && self.low_band.at_rest()
    }
}

impl Processor for DeclickUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Declick(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            // A sample that is not a number would stay in the history.
            let left = if frame[0].is_finite() { frame[0] } else { 0.0 };
            let right = if frame[1].is_finite() { frame[1] } else { 0.0 };
            self.write += 1;
            if self.write == self.capacity {
                self.write = 0;
            }
            self.history[0][self.write] = left;
            self.history[1][self.write] = right;
            self.newest += 1;
            if self.newest == self.size {
                self.newest = 0;
            }
            self.equal_run = if left == right { self.equal_run.saturating_add(1) } else { 0 };
            self.silent_run = if left == 0.0 && right == 0.0 { self.silent_run.saturating_add(1) } else { 0 };

            // Listen to the middle of the two channels: a click is in both.
            let mid = 0.5 * (left as f64 + right as f64);
            if mid != 0.0 || !self.filters_at_rest() {
                let high = self.high_band.iter_mut().fold(mid, |sample, filter| filter.run(sample));
                let low = self.low_band.run(mid);
                self.high_sum += high * high;
                self.low_sum += low * low;
            }
            self.block_fill += 1;
            if self.block_fill == self.block_len {
                self.block_fill = 0;
                let high = (self.high_sum / self.block_len as f64) as f32;
                let low = (self.low_sum / self.block_len as f64) as f32;
                self.high_sum = 0.0;
                self.low_sum = 0.0;
                for filter in self.high_band.iter_mut().chain(std::iter::once(&mut self.low_band)) {
                    filter.flush();
                }
                self.listen(high, low);
                self.blocks_done += 1;
                if self.blocks_done == BLOCKS_PER_HOP {
                    self.blocks_done = 0;
                    self.step();
                }
            }

            // Out goes the sample one frame back, less what was found to be click.
            let read = if self.write + 1 >= self.size { self.write + 1 - self.size } else { self.write + 1 + self.capacity - self.size };
            let mut out = [self.history[0][read], self.history[1][read]];
            if self.removal_left > 0 {
                self.removal_left -= 1;
                let index = if self.newest + 1 == self.size { 0 } else { self.newest + 1 };
                for (sample, removal) in out.iter_mut().zip(&mut self.removal) {
                    *sample -= removal[index];
                    removal[index] = 0.0;
                }
            }
            frame[0] = out[0];
            frame[1] = out[1];
        }
    }

    fn clear(&mut self) {
        for channel in 0..CHANNELS {
            self.history[channel].fill(0.0);
            self.removal[channel].fill(0.0);
        }
        self.write = 0;
        self.newest = 0;
        self.removal_left = 0;
        self.equal_run = 0;
        self.silent_run = self.capacity;
        self.measured = 0;
        for filter in self.high_band.iter_mut().chain(std::iter::once(&mut self.low_band)) {
            filter.reset();
        }
        self.high_sum = 0.0;
        self.low_sum = 0.0;
        self.block_fill = 0;
        self.blocks_done = 0;
        self.previous_block = 0.0;
        self.high_fast = 0.0;
        self.low_fast = 0.0;
        self.high_slow = 0.0;
        self.low_slow = 0.0;
        self.hop_max = 0.0;
        self.hop_sum = 0.0;
        self.hold.fill(0.0);
        self.hold_at = 0;
        self.hold_max = 0.0;
        self.warm = self.hold.len();
        self.phase = Phase::Idle;
        self.unmeasured = false;
        self.reduction = 0.0;
    }

    fn latency(&self) -> usize {
        self.size - 1
    }

    fn reduction_db(&mut self) -> f32 {
        std::mem::take(&mut self.reduction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not a check: a look at a real recording, given as a 32-bit float WAV
    /// in LINEMIX_DECLICK_WAV, of what was caught and why the rest was let go.
    #[test]
    #[ignore]
    fn study_a_recording() {
        let Some(path) = std::env::var_os("LINEMIX_DECLICK_WAV") else { return };
        let bytes = std::fs::read(path).unwrap();
        let wave = super::super::convolve::read_wav_part(&bytes, 600.0).unwrap();
        let sensitivity = std::env::var("LINEMIX_DECLICK_SENSITIVITY").ok().and_then(|v| v.parse().ok()).unwrap_or(0.5);
        let mut unit = DeclickUnit::new(wave.rate);
        unit.configure(&DeclickSpec { sensitivity, depth_db: 40.0 });
        let left = &wave.channels[0];
        let right = wave.channels.get(1).unwrap_or(left);
        let mut stereo: Vec<f32> = left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).collect();
        for chunk in stereo.chunks_mut(960) {
            unit.run(chunk);
        }
        println!(
            "candidates {}  let go {}  why: vowel at start {}, impacts {}, growing {}, vowel while followed {}, staying {}, word in remains {}",
            unit.events, unit.dropped, unit.why[0], unit.why[1], unit.why[2], unit.why[3], unit.why[4], unit.why[5]
        );
    }

    const TAU: f64 = std::f64::consts::TAU;

    struct Noise(u32);

    impl Noise {
        fn uniform(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as f32 / u32::MAX as f32 - 0.5
        }

        /// Roughly Gaussian white noise with an RMS of `level`.
        fn next(&mut self, level: f32) -> f32 {
            // Four uniform values have a variance of 4/12.
            (0..4).map(|_| self.uniform()).sum::<f32>() * level * 3f32.sqrt()
        }
    }

    fn shape(samples: &mut [f32], kind: BandKind, freq: f32, rate: u32) {
        let mut filter = Filter::new(kind, freq, rate as f64);
        for sample in samples {
            *sample = filter.run(*sample as f64) as f32;
        }
    }

    fn at(rate: u32, seconds: f64) -> usize {
        (seconds * rate as f64) as usize
    }

    /// A power ratio in dB.
    fn db(ratio: f64) -> f64 {
        10.0 * ratio.max(1e-30).log10()
    }

    fn energy(samples: &[f32], ranges: &[(usize, usize)]) -> f64 {
        ranges.iter().flat_map(|&(from, to)| &samples[from..to.min(samples.len())]).map(|s| (*s as f64).powi(2)).sum()
    }

    fn mix(parts: &[&[f32]]) -> Vec<f32> {
        let mut out = vec![0.0f32; parts[0].len()];
        for part in parts {
            for (out, sample) in out.iter_mut().zip(part.iter()) {
                *out += sample;
            }
        }
        out
    }

    fn minus(a: &[f32], b: &[f32]) -> Vec<f32> {
        a.iter().zip(b).map(|(a, b)| a - b).collect()
    }

    /// Room tone: white noise, equally loud per hertz at every rate.
    fn room(rate: u32, frames: usize, seed: u32) -> Vec<f32> {
        let mut noise = Noise(seed);
        let level = 0.0003 * (rate as f32 / 48000.0).sqrt();
        (0..frames).map(|_| noise.next(level)).collect()
    }

    /// Syllables of a voice: harmonics up to 8 kHz falling 6 dB an octave,
    /// 12 above 1 kHz, a gliding pitch, a 15 ms swell and a 30 ms fade,
    /// shaped by four formants. The harmonics start in phase, so every pitch
    /// period begins with a pulse that rings in the formants, as a real
    /// voice's does: the easiest thing to mistake for a click. About -26 dBFS
    /// RMS while speaking.
    fn voice(rate: u32, frames: usize, syllables: &[(usize, usize)]) -> Vec<f32> {
        let mut out = vec![0.0f32; frames];
        let mut phase = 0.0f64;
        for (index, out) in out.iter_mut().enumerate() {
            let t = index as f64 / rate as f64;
            let pitch = 125.0 + 25.0 * (TAU * 0.7 * t).sin() + 10.0 * (TAU * 3.3 * t).sin();
            phase = (phase + TAU * pitch / rate as f64) % TAU;
            let Some(&(start, end)) = syllables.iter().find(|(start, end)| (*start..*end).contains(&index)) else { continue };
            let since = (index - start) as f64 / rate as f64;
            let until = (end - index) as f64 / rate as f64;
            let rise = 0.5 - 0.5 * (std::f64::consts::PI * (since / 0.015).min(1.0)).cos();
            let fall = 0.5 - 0.5 * (std::f64::consts::PI * (until / 0.03).min(1.0)).cos();
            // sin(h * phase) by recurrence.
            let twice_cos = 2.0 * phase.cos();
            let (mut before, mut now) = (0.0f64, phase.sin());
            let mut sum = 0.0;
            let mut harmonic = 1.0;
            while harmonic * pitch < 8000.0 {
                let freq = harmonic * pitch;
                sum += now / harmonic * (1000.0 / freq).min(1.0);
                (before, now) = (now, twice_cos * now - before);
                harmonic += 1.0;
            }
            *out = (sum * rise * fall) as f32;
        }
        for (freq, gain_db, q) in [(700.0, 10.0, 3.0), (1200.0, 8.0, 4.0), (2600.0, 8.0, 6.0), (3400.0, 6.0, 6.0)] {
            let band = Band::new(BandKind::Peak, freq, gain_db, q);
            let mut formant = Filter { c: eq::coefficients(&band, rate as f64), s1: 0.0, s2: 0.0 };
            for sample in out.iter_mut() {
                *sample = formant.run(*sample as f64) as f32;
            }
        }
        let rms = (energy(&out, syllables) / syllables.iter().map(|(from, to)| to - from).sum::<usize>().max(1) as f64).sqrt();
        out.iter_mut().for_each(|sample| *sample *= (0.05 / rms.max(1e-9)) as f32);
        out
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Kind {
        /// A key's plastic snap, and the key bottoming out 4 ms later.
        Tick,
        /// Keycap and case ringing at 2.4, 4.3 and 6.9 kHz for a few ms.
        Clack,
        /// A knuckle on the desk: a hollow thump under a short crack.
        Knock,
    }

    const KINDS: [Kind; 3] = [Kind::Tick, Kind::Clack, Kind::Knock];

    /// 40 ms holding one click at its start.
    fn click(kind: Kind, rate: u32, noise: &mut Noise) -> Vec<f32> {
        let frames = at(rate, 0.04);
        // A 50 µs attack from `start`, then an exponential fall.
        let decay = |t: f64, start: f64, tau: f64| {
            if t < start { 0.0 } else { ((t - start) / 0.00005).min(1.0) * (-(t - start) / tau).exp() }
        };
        let mut out: Vec<f32> = (0..frames)
            .map(|index| {
                let t = index as f64 / rate as f64;
                let grain = noise.next(1.0) as f64;
                match kind {
                    Kind::Tick => grain * (decay(t, 0.0, 0.0008) + 0.5 * decay(t, 0.004, 0.0006)),
                    Kind::Clack => {
                        [(2400.0, 0.0025, 1.0), (4300.0, 0.0018, 0.7), (6900.0, 0.0012, 0.5)]
                            .iter()
                            .map(|(freq, tau, gain)| gain * decay(t, 0.0, *tau) * (TAU * freq * t).sin())
                            .sum::<f64>()
                            + 0.8 * grain * decay(t, 0.0, 0.0003)
                    }
                    Kind::Knock => 0.7 * decay(t, 0.0, 0.01) * (TAU * 170.0 * t).sin() + grain * decay(t, 0.0, 0.001),
                }
            })
            .map(|value| value as f32)
            .collect();
        // What a microphone a little way off makes of it.
        shape(&mut out, BandKind::LowPass, 18000.0, rate);
        let peak = out.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        let wanted = if kind == Kind::Knock { 0.15 } else { 0.1 };
        out.iter_mut().for_each(|sample| *sample *= wanted / peak);
        out
    }

    struct Scene {
        voice: Vec<f32>,
        room: Vec<f32>,
        clicks: Vec<f32>,
        syllables: Vec<(usize, usize)>,
        /// Where each click is, from 1 ms before it to 35 ms after.
        in_pauses: Vec<(usize, usize, Kind)>,
        on_words: Vec<(usize, usize, Kind)>,
    }

    /// Every second: three syllables, a 300 ms pause with two clicks in it,
    /// and a click on one of the syllables; at slightly irregular moments,
    /// the kinds of click taking turns.
    fn scene(rate: u32, seconds: usize) -> Scene {
        let frames = rate as usize * seconds;
        let mut jitter = Noise(77);
        let mut grain = Noise(4242);
        let mut syllables = Vec::new();
        let mut in_pauses = Vec::new();
        let mut on_words = Vec::new();
        let mut clicks = vec![0.0f32; frames];
        let mut count = 0;
        let mut place = |clicks: &mut Vec<f32>, seconds: f64| {
            // Three clicks a second: shifted by one every second, so that
            // every kind lands both in pauses and on words.
            let kind = KINDS[(count + count / 3) % KINDS.len()];
            count += 1;
            let start = at(rate, seconds);
            for (out, sample) in clicks[start..].iter_mut().zip(click(kind, rate, &mut grain)) {
                *out += sample;
            }
            (start - at(rate, 0.001), start + at(rate, 0.035), kind)
        };
        for second in 0..seconds {
            let base = second as f64;
            for offset in [0.06, 0.31, 0.56] {
                syllables.push((at(rate, base + offset), at(rate, base + offset + 0.19)));
            }
            let word = [0.06, 0.31, 0.56][second % 3];
            on_words.push(place(&mut clicks, base + word + 0.06 + 0.02 * jitter.uniform() as f64));
            in_pauses.push(place(&mut clicks, base + 0.80 + 0.02 * jitter.uniform() as f64));
            in_pauses.push(place(&mut clicks, base + 0.92 + 0.02 * jitter.uniform() as f64));
        }
        Scene { voice: voice(rate, frames, &syllables), room: room(rate, frames, 99), clicks, syllables, in_pauses, on_words }
    }

    /// Run two channels through the effect in blocks of odd size, as a
    /// device would deliver them, and return both with the delay taken off.
    fn process_stereo(rate: u32, spec: DeclickSpec, left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>, DeclickUnit) {
        let mut unit = DeclickUnit::new(rate);
        unit.apply(&Effect::Declick(spec));
        let delay = unit.latency();
        let mut audio = vec![0.0f32; (left.len() + delay) * CHANNELS];
        for (frame, (l, r)) in audio.chunks_exact_mut(CHANNELS).zip(left.iter().zip(right)) {
            frame[0] = *l;
            frame[1] = *r;
        }
        for block in audio.chunks_mut(441 * CHANNELS) {
            unit.run(block);
        }
        let out = &audio[delay * CHANNELS..];
        let channel = |c: usize| out.chunks_exact(CHANNELS).map(|frame| frame[c]).collect::<Vec<f32>>();
        (channel(0), channel(1), unit)
    }

    fn process(rate: u32, spec: DeclickSpec, input: &[f32]) -> (Vec<f32>, DeclickUnit) {
        let (left, right, unit) = process_stereo(rate, spec, input, input);
        assert_eq!(left, right, "{rate}: identical channels came out different");
        (left, unit)
    }

    fn ranges(of: &[(usize, usize, Kind)], kind: Option<Kind>) -> Vec<(usize, usize)> {
        of.iter().filter(|(_, _, k)| kind.is_none_or(|kind| kind == *k)).map(|&(from, to, _)| (from, to)).collect()
    }

    #[test]
    fn clicks_in_pauses_go_almost_entirely() {
        for rate in [48000u32, 192000] {
            let scene = scene(rate, 6);
            let background = mix(&[&scene.voice, &scene.room]);
            let input = mix(&[&background, &scene.clicks]);
            let (out, unit) = process(rate, DeclickSpec::default(), &input);
            println!("{rate} Hz: {} events, {} dropped", unit.events, unit.dropped);
            // What is left of the clicks: the output less what was there
            // without them. (The room tone under a click is changed a
            // little too, and counts as left over.)
            let residual = minus(&out, &background);
            let mut results = Vec::new();
            for kind in KINDS {
                let places = ranges(&scene.in_pauses, Some(kind));
                let reduction = db(energy(&scene.clicks, &places) / energy(&residual, &places));
                let overall = db(energy(&input, &places) / energy(&out, &places));
                let left = db(energy(&out, &places) / energy(&background, &places));
                println!(
                    "{rate} Hz, {kind:?} in pauses: the click {reduction:.1} dB down; the sound there {overall:.1} dB down, \
                     {left:.1} dB above the room tone alone"
                );
                results.push((kind, reduction, left));
            }
            for (kind, reduction, left) in results {
                assert!(reduction > 20.0, "{rate}: {kind:?} only {reduction:.1} dB down");
                assert!(left < 3.0, "{rate}: {kind:?} still {left:.1} dB above the room");
            }
        }
    }

    #[test]
    fn two_different_channels_are_cleaned_each_on_its_own() {
        let rate = 48000;
        let scene = scene(rate, 3);
        let left = mix(&[&scene.voice, &scene.room, &scene.clicks]);
        // The right one hears the same a little quieter, in its own room tone.
        let other_room = room(rate, left.len(), 5);
        let right: Vec<f32> = left.iter().zip(&other_room).map(|(l, r)| 0.7 * l + r).collect();
        let (out_left, out_right, _) = process_stereo(rate, DeclickSpec::default(), &left, &right);
        let places = ranges(&scene.in_pauses, Some(Kind::Tick));
        for (name, input, out) in [("left", &left, &out_left), ("right", &right, &out_right)] {
            let reduction = db(energy(input, &places) / energy(out, &places));
            println!("{name}: ticks {reduction:.1} dB down");
            assert!(reduction > 20.0, "{name}: only {reduction:.1} dB down");
        }
    }

    #[test]
    fn a_voice_alone_passes_unchanged() {
        for rate in [48000u32, 192000] {
            let scene = scene(rate, 6);
            // As recorded, 10 dB quieter, and 10 dB louder (about -16 dBFS
            // RMS while speaking); at the usual and at the highest sensitivity.
            for (gain, sensitivity) in [(1.0f32, 0.5f32), (0.316, 0.5), (3.16, 0.5), (1.0, 1.0), (3.16, 1.0)] {
                let voice: Vec<f32> = scene.voice.iter().map(|sample| sample * gain).collect();
                let input = mix(&[&voice, &scene.room]);
                let (out, unit) = process(rate, DeclickSpec { sensitivity, ..DeclickSpec::default() }, &input);
                let change = db(energy(&out, &scene.syllables) / energy(&input, &scene.syllables));
                let whole = [(0, input.len())];
                let difference = db(energy(&input, &whole) / energy(&minus(&out, &input), &whole));
                println!(
                    "{rate} Hz, voice alone x{gain}, sensitivity {sensitivity}: level {change:+.3} dB, \
                     difference {difference:.1} dB below the signal, {} events, {} dropped",
                    unit.events, unit.dropped
                );
                assert!(change.abs() < 0.5, "{rate}: the voice changed by {change:.2} dB");
                assert!(difference > 40.0, "{rate}: the voice was altered, only {difference:.1} dB below it");
                assert_eq!(unit.events, unit.dropped, "{rate}: something in the voice was taken for a click");
            }
        }
    }

    #[test]
    fn a_click_on_a_word_goes_partly_and_the_word_stays() {
        for rate in [48000u32, 192000] {
            let scene = scene(rate, 6);
            let background = mix(&[&scene.voice, &scene.room]);
            let input = mix(&[&background, &scene.clicks]);
            let (out, _) = process(rate, DeclickSpec::default(), &input);
            // What is left of the clicks, as a whole and above 4 kHz, where
            // a vowel is weak and a click's crack lives. (Whatever the voice
            // lost under a click counts as left over too.)
            let residual = minus(&out, &background);
            let above = |samples: &[f32]| {
                let mut samples = samples.to_vec();
                for _ in 0..2 {
                    shape(&mut samples, BandKind::HighPass, 4000.0, rate);
                }
                samples
            };
            let (clicks_above, residual_above) = (above(&scene.clicks), above(&residual));
            let mut results = Vec::new();
            for kind in KINDS {
                let places = ranges(&scene.on_words, Some(kind));
                let whole = db(energy(&scene.clicks, &places) / energy(&residual, &places));
                let high = db(energy(&clicks_above, &places) / energy(&residual_above, &places));
                println!("{rate} Hz, {kind:?} on words: {whole:.1} dB down, above 4 kHz {high:.1} dB down");
                results.push((kind, whole, high));
            }
            // The syllables that had a click on them, whole, and the voice
            // just where the clicks were.
            let places = ranges(&scene.on_words, None);
            let words: Vec<(usize, usize)> =
                scene.syllables.iter().copied().filter(|(from, to)| places.iter().any(|(at, _)| (*from..*to).contains(at))).collect();
            let level = db(energy(&out, &words) / energy(&background, &words));
            let under = db(energy(&out, &places) / energy(&background, &places));
            println!("{rate} Hz: the words with a click on them {level:+.2} dB, the voice where the clicks were {under:+.2} dB");
            for (kind, whole, high) in results {
                // A knock's thump sits right under a voice's lowest
                // harmonics: there it has to stay.
                let wanted = if kind == Kind::Knock { 1.0 } else { 4.0 };
                assert!(whole > wanted, "{rate}: {kind:?} on words only {whole:.1} dB down");
                assert!(high > 10.0, "{rate}: {kind:?} on words only {high:.1} dB down above 4 kHz");
            }
            assert!(level > -1.0, "{rate}: the words lost {level:.2} dB");
            assert!(under > -1.0, "{rate}: the voice under the clicks lost {under:.2} dB");
        }
    }

    /// Room tone with three consonants after pauses: a sustained "s", a
    /// "t" whose burst rises in 1.5 ms, and a harder one rising in 0.3 ms,
    /// each going over into breath and a vowel. Returns the sound and where
    /// each consonant begins.
    fn consonants(rate: u32) -> (Vec<f32>, [(usize, &'static str); 3]) {
        let frames = at(rate, 2.2);
        let mut noise = Noise(31);
        let mut sound = room(rate, frames, 17);
        let mut syllables = Vec::new();

        let hiss_at = at(rate, 0.3);
        let mut hiss: Vec<f32> = (0..at(rate, 0.17)).map(|_| noise.next(1.0)).collect();
        for _ in 0..2 {
            shape(&mut hiss, BandKind::HighPass, 4000.0, rate);
        }
        shape(&mut hiss, BandKind::LowPass, 9000.0, rate);
        let rms = (hiss.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / hiss.len() as f64).sqrt() as f32;
        let length = hiss.len() as f64 / rate as f64;
        for (index, sample) in hiss.iter_mut().enumerate() {
            let t = index as f64 / rate as f64;
            let rise = 0.5 - 0.5 * (std::f64::consts::PI * (t / 0.006).min(1.0)).cos();
            let fall = 0.5 - 0.5 * (std::f64::consts::PI * ((length - t) / 0.02).min(1.0)).cos();
            *sample *= 0.02 / rms * (rise * fall) as f32;
        }
        for (out, sample) in sound[hiss_at..].iter_mut().zip(&hiss) {
            *out += sample;
        }
        syllables.push((hiss_at + hiss.len(), hiss_at + hiss.len() + at(rate, 0.19)));

        let mut plosive = |start: usize, rise_seconds: f64, sound: &mut Vec<f32>| {
            let mut burst: Vec<f32> = (0..at(rate, 0.06)).map(|_| noise.next(1.0)).collect();
            shape(&mut burst, BandKind::HighPass, 1500.0, rate);
            shape(&mut burst, BandKind::LowPass, 7000.0, rate);
            let peak = burst.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            for (index, sample) in burst.iter_mut().enumerate() {
                let t = index as f64 / rate as f64;
                let rise = 0.5 - 0.5 * (std::f64::consts::PI * (t / rise_seconds).min(1.0)).cos();
                // The burst dies into breath, which fades as the vowel comes.
                let body = 0.25 + 0.75 * (-(t - rise_seconds).max(0.0) / 0.004).exp();
                let fade = ((0.06 - t) / 0.015).clamp(0.0, 1.0);
                *sample *= 0.08 / peak * (rise * body * fade) as f32;
            }
            for (out, sample) in sound[start..].iter_mut().zip(&burst) {
                *out += sample;
            }
            syllables.push((start + at(rate, 0.045), start + at(rate, 0.045 + 0.19)));
        };
        let soft_at = at(rate, 0.9);
        let hard_at = at(rate, 1.5);
        plosive(soft_at, 0.0015, &mut sound);
        plosive(hard_at, 0.0003, &mut sound);
        let vowels = voice(rate, frames, &syllables);
        (mix(&[&sound, &vowels]), [(hiss_at, "s"), (soft_at, "t, 1.5 ms rise"), (hard_at, "t, 0.3 ms rise")])
    }

    #[test]
    fn consonants_are_not_taken_for_clicks() {
        for rate in [48000u32, 192000] {
            let (input, places) = consonants(rate);
            let (out, unit) = process(rate, DeclickSpec::default(), &input);
            for (start, name) in places {
                let first = [(start, start + at(rate, 0.03))];
                let whole = [(start, start + at(rate, 0.2))];
                let early = db(energy(&out, &first) / energy(&input, &first));
                let all = db(energy(&out, &whole) / energy(&input, &whole));
                println!("{rate} Hz, \"{name}\": first 30 ms {early:+.2} dB, first 200 ms {all:+.2} dB");
                let (early_limit, all_limit) = if name.contains("0.3") { (-3.0, -1.0) } else { (-1.0, -0.5) };
                assert!(early > early_limit && all > all_limit, "{rate}: \"{name}\" lost {early:.2} dB, {all:.2} dB");
            }
            println!("{rate} Hz: {} events, {} dropped", unit.events, unit.dropped);
        }
    }

    #[test]
    fn with_nothing_to_do_it_is_a_pure_delay() {
        for rate in [44100u32, 48000, 88200, 96000, 192000] {
            let unit = DeclickUnit::new(rate);
            let delay = unit.latency();
            let reported = Effect::Declick(DeclickSpec::default()).latency_ms();
            let actual = delay as f32 * 1000.0 / rate as f32;
            assert!((actual - reported).abs() < 0.1, "{rate}: {delay} frames is {actual:.3} ms, reported {reported} ms");

            // A voice: nothing to do, so the output is the input, delayed, bit for bit.
            let scene = scene(rate, 2);
            let input = mix(&[&scene.voice, &scene.room]);
            let (out, unit) = process(rate, DeclickSpec::default(), &input);
            assert_eq!(unit.events, 0, "{rate}");
            assert!(out == input, "{rate}: not a pure delay of {delay} frames");

            // Clicks with no depth to take them away: the same.
            let input = mix(&[&input, &scene.clicks]);
            let (out, _) = process(rate, DeclickSpec { depth_db: 0.0, ..DeclickSpec::default() }, &input);
            assert!(out == input, "{rate}: with no depth, not a pure delay");
        }
    }

    #[test]
    fn identical_channels_stay_identical_and_silence_costs_nothing() {
        let rate = 48000;
        let scene = scene(rate, 2);
        // `process` checks that the channels stay identical.
        let (_, unit) = process(rate, DeclickSpec::default(), &mix(&[&scene.voice, &scene.room, &scene.clicks]));
        assert!(unit.events > 0);

        let silence = vec![0.0f32; rate as usize];
        let (out, unit) = process(rate, DeclickSpec::default(), &silence);
        assert!(out.iter().all(|sample| *sample == 0.0));
        assert_eq!(unit.events, 0);
        assert!(unit.filters_at_rest());

        // A click right as the microphone is unmuted is not judged against
        // a room that has not been heard yet.
        let mut unmuted = vec![0.0f32; rate as usize / 2];
        unmuted.extend(room(rate, rate as usize / 2, 3));
        let (out, unit) = process(rate, DeclickSpec::default(), &unmuted);
        assert_eq!(unit.events, 0);
        assert!(out == unmuted);
    }

    #[test]
    fn nonsense_settings_and_samples_do_no_harm() {
        let nonsense = DeclickSpec { sensitivity: f32::NAN, depth_db: f32::INFINITY };
        assert_eq!(nonsense.sanitised(), DeclickSpec { sensitivity: 0.5, depth_db: 40.0 });
        let huge = DeclickSpec { sensitivity: 1e9, depth_db: -1e9 }.sanitised();
        assert_eq!(huge, DeclickSpec { sensitivity: DeclickSpec::MAX_SENSITIVITY, depth_db: 0.0 });
        let read: DeclickSpec = serde_json::from_str("{}").unwrap();
        assert_eq!(read, DeclickSpec::default());

        let rate = 48000;
        let scene = scene(rate, 2);
        let input = mix(&[&scene.voice, &scene.room, &scene.clicks]);
        for spec in [nonsense, DeclickSpec { sensitivity: -1e9, depth_db: f32::NAN }, DeclickSpec { sensitivity: 1e9, depth_db: 1e9 }] {
            let (out, _) = process(rate, spec, &input);
            assert!(out.iter().all(|sample| sample.is_finite()), "{spec:?}");
        }

        // Samples that are not numbers come out as silence and leave
        // nothing behind: afterwards the output is what it would have been
        // with silence in their place.
        let mut broken = input.clone();
        let mut zeroed = input.clone();
        for index in [1000, 30000, 30001, 47000] {
            broken[index] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN][index % 4];
            zeroed[index] = 0.0;
        }
        let (out, _) = process(rate, DeclickSpec::default(), &broken);
        let (expected, _) = process(rate, DeclickSpec::default(), &zeroed);
        assert!(out.iter().all(|sample| sample.is_finite()));
        assert!(out == expected);
    }

    fn write_wav(path: &std::path::Path, rate: u32, channels: u16, samples: &[f32]) -> std::io::Result<()> {
        let data = (samples.len() * 4) as u32;
        let mut bytes = Vec::with_capacity(44 + data as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&3u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4 * channels as u32).to_le_bytes());
        bytes.extend_from_slice(&(4 * channels).to_le_bytes());
        bytes.extend_from_slice(&32u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes)
    }

    /// For trying it on a real recording:
    /// `LINEMIX_DECLICK_WAV=path/to/take.wav cargo test -p linemix-engine --lib declick -- --ignored --nocapture`
    /// writes `take.declick.wav` next to it.
    #[test]
    #[ignore]
    fn a_recording_named_in_linemix_declick_wav() {
        let Ok(path) = std::env::var("LINEMIX_DECLICK_WAV") else {
            println!("LINEMIX_DECLICK_WAV is not set: nothing to do");
            return;
        };
        let path = std::path::PathBuf::from(path);
        let wave = super::super::convolve::read_wav(&std::fs::read(&path).expect("the file cannot be read")).expect("not a usable WAV file");
        let frames = wave.channels[0].len();
        let right = wave.channels.get(1).unwrap_or(&wave.channels[0]);
        let mut unit = DeclickUnit::new(wave.rate);
        unit.apply(&Effect::Declick(DeclickSpec::default()));
        let delay = unit.latency();
        let mut audio = vec![0.0f32; (frames + delay) * CHANNELS];
        for (index, frame) in audio.chunks_exact_mut(CHANNELS).take(frames).enumerate() {
            frame[0] = wave.channels[0][index];
            frame[1] = right[index];
        }
        let original = audio.clone();
        let mut deepest = 0.0f32;
        for block in audio.chunks_mut(wave.rate as usize / 100 * CHANNELS) {
            unit.run(block);
            deepest = deepest.max(unit.reduction_db());
        }
        let out = &audio[delay * CHANNELS..];
        let removed: f64 = out.iter().zip(&original).map(|(o, i)| ((i - o) as f64).powi(2)).sum();
        let total: f64 = original.iter().map(|s| (*s as f64).powi(2)).sum();
        let written: Vec<f32> = if wave.channels.len() > 1 { out.to_vec() } else { out.chunks_exact(CHANNELS).map(|frame| frame[0]).collect() };
        let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let target = path.with_file_name(format!("{stem}.declick.wav"));
        write_wav(&target, wave.rate, wave.channels.len() as u16, &written).expect("the result cannot be written");
        println!(
            "{} Hz, {:.1} s: {} clicks taken out ({} more looked like one at first and were let through); \
             what was taken out is {:.1} dB below the whole; the deepest frame went {deepest:.1} dB down. Written to {}",
            wave.rate,
            frames as f64 / wave.rate as f64,
            unit.events.saturating_sub(unit.dropped),
            unit.dropped,
            db(total / removed.max(1e-30)),
            target.display()
        );
    }

    /// How much of one processor core it takes, at the highest rate. Run
    /// in release: `cargo test --release -p linemix-engine --lib declick::tests::cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn cost_at_192_khz() {
        let rate = 192000;
        let seconds = 10;
        let scene = scene(rate, seconds);
        let with_clicks = mix(&[&scene.voice, &scene.room, &scene.clicks]);
        let voice_alone = mix(&[&scene.voice, &scene.room]);
        let other_room = room(rate, with_clicks.len(), 8);
        let other: Vec<f32> = with_clicks.iter().zip(&other_room).map(|(l, r)| 0.7 * l + r).collect();
        let silence = vec![0.0f32; with_clicks.len()];
        for (name, left, right) in [
            ("one microphone on two channels, with clicks", &with_clicks, &with_clicks),
            ("one microphone on two channels, voice alone", &voice_alone, &voice_alone),
            ("two different channels, with clicks", &with_clicks, &other),
            ("digital silence", &silence, &silence),
        ] {
            let mut audio = vec![0.0f32; left.len() * CHANNELS];
            for (frame, (l, r)) in audio.chunks_exact_mut(CHANNELS).zip(left.iter().zip(right.iter())) {
                frame[0] = *l;
                frame[1] = *r;
            }
            let mut unit = DeclickUnit::new(rate);
            unit.apply(&Effect::Declick(DeclickSpec::default()));
            let started = std::time::Instant::now();
            for block in audio.chunks_mut(rate as usize / 100 * CHANNELS) {
                unit.run(block);
            }
            let per_second = started.elapsed().as_secs_f64() * 1000.0 / seconds as f64;
            println!("{name}: {per_second:.2} ms per second of audio ({:.2} % of one core), {} events", per_second / 10.0, unit.events);
        }
    }
}
