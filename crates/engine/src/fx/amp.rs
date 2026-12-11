//! This guitar amplifier comes from the author's Rebeat. The pedal, valve preamp
//! and push-pull power stage run at four times the stream rate. The cabinet
//! colours their mono output, and the gate listens at the input jack.

pub(super) mod biquad;
mod cabinet;
mod circuits;
mod cone_fits;
mod halfband;
mod pedal;
mod power;
mod tone_stack;
mod triode;

pub use cabinet::Cabinet;
use cabinet::CabinetFilter;
pub use circuits::Circuit;
use circuits::{BRIGHT_SHELF_MAX, CircuitParts};
pub(super) use halfband::LATENCY;
use halfband::RoundTrip;
use pedal::{Pedal, audio_taper};
use power::{Power, PowerCurve};
use tone_stack::ToneStack;
use triode::{Curve, OperatingPoint, StageCoefs, StageState, one_pole, operating_points, parallel};

use super::{Effect, Processor};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const MAX_STAGES: usize = 5;
const OS: usize = 4;
const OUTPUT_SCALE: f32 = 0.5;
const CONTROL_EVERY: u32 = 16;

#[inline]
fn flush(value: f32) -> f32 {
    if value.abs() < 1e-30 { 0.0 } else { value }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmpChannel {
    Clean,
    Lead,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmpSpec {
    /// This is the voltage at the guitar jack for a full-scale input sample.
    pub input_volts: f32,
    pub pedal: bool,
    pub drive: f32,
    pub pedal_tone: f32,
    pub pedal_level_db: f32,
    pub channel: AmpChannel,
    pub clean: ChannelKnobs,
    pub lead: ChannelKnobs,
    pub cabinet: Cabinet,
    /// The gate listens before the pedal so that distortion cannot hold it open.
    pub gate_db: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelKnobs {
    pub circuit: Circuit,
    pub gain: f32,
    pub bass: f32,
    pub middle: f32,
    pub treble: f32,
    pub presence: f32,
    pub resonance: f32,
    pub master: f32,
}

impl Default for ChannelKnobs {
    fn default() -> Self {
        Self {
            circuit: Circuit::CleanScooped,
            gain: 4.0,
            bass: 0.5,
            middle: 0.5,
            treble: 0.6,
            presence: 0.3,
            resonance: 0.3,
            master: 0.75,
        }
    }
}

impl Default for AmpSpec {
    fn default() -> Self {
        AmpPreset::Crunch.spec()
    }
}

fn within(value: f32, range: (f32, f32), fallback: f32) -> f32 {
    if value.is_finite() { value.clamp(range.0, range.1) } else { fallback }
}

impl ChannelKnobs {
    fn sanitised(self, default: Self) -> Self {
        let knob = |v, fallback| within(v, (0.0, 1.0), fallback);
        Self {
            gain: within(self.gain, (0.0, 10.0), default.gain),
            bass: knob(self.bass, default.bass),
            middle: knob(self.middle, default.middle),
            treble: knob(self.treble, default.treble),
            presence: knob(self.presence, default.presence),
            resonance: knob(self.resonance, default.resonance),
            master: knob(self.master, default.master),
            ..self
        }
    }
}

impl AmpSpec {
    pub const VOLTS: (f32, f32) = (0.01, 20.0);
    pub const PEDAL_DB: (f32, f32) = (-40.0, 24.0);
    pub const GATE_DB: (f32, f32) = (-90.0, 0.0);

    pub fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            input_volts: within(self.input_volts, Self::VOLTS, d.input_volts),
            drive: within(self.drive, (0.0, 1.0), d.drive),
            pedal_tone: within(self.pedal_tone, (0.0, 1.0), d.pedal_tone),
            pedal_level_db: within(self.pedal_level_db, Self::PEDAL_DB, d.pedal_level_db),
            clean: self.clean.sanitised(d.clean),
            lead: self.lead.sanitised(d.lead),
            gate_db: within(self.gate_db, Self::GATE_DB, d.gate_db),
            ..self
        }
    }
    pub fn preset(&self) -> Option<AmpPreset> {
        AmpPreset::ALL.into_iter().find(|preset| {
            let mut recalled = *self;
            preset.apply_to(&mut recalled);
            recalled == *self
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AmpPreset {
    Clean,
    Crunch,
    Lead,
    Heavy,
}

impl AmpPreset {
    pub const ALL: [Self; 4] = [Self::Clean, Self::Crunch, Self::Lead, Self::Heavy];

    /// A sound chosen: everything of the amp but the input level, which is
    /// set once for the guitar and the interface it is plugged into, not
    /// for a sound. When a sound brought its own, a level found by ear went
    /// back to 1 V unseen (its knob is folded away) and the amp was driven
    /// harder or softer than the sound means.
    pub fn apply_to(self, spec: &mut AmpSpec) {
        let input_volts = spec.input_volts;
        *spec = self.spec();
        spec.input_volts = input_volts;
    }

    pub fn spec(self) -> AmpSpec {
        let clean = ChannelKnobs::default();
        let mut lead = ChannelKnobs {
            circuit: Circuit::CrunchHot,
            gain: 6.0,
            bass: 0.55,
            middle: 0.6,
            treble: 0.5,
            presence: 0.5,
            resonance: 0.4,
            master: 0.4,
        };
        let mut cabinet = Cabinet::ClosedFour;
        match self {
            Self::Clean => cabinet = Cabinet::OpenSingle,
            Self::Crunch => {
                lead.circuit = Circuit::CrunchWarm;
                lead.gain = 5.0;
                lead.master = 0.55;
            }
            Self::Lead => {}
            Self::Heavy => {
                lead.circuit = Circuit::HighGainFive;
                lead.gain = 8.0;
            }
        }
        AmpSpec {
            input_volts: 1.0,
            pedal: self == Self::Heavy,
            drive: 0.5,
            pedal_tone: 0.5,
            pedal_level_db: 0.0,
            channel: if self == Self::Clean { AmpChannel::Clean } else { AmpChannel::Lead },
            clean,
            lead,
            cabinet,
            gate_db: if self == Self::Heavy { -68.0 } else { -90.0 },
        }
    }
}

/// All instances share the load-line solutions because they depend only on component values.
struct Prepared {
    power_curve: PowerCurve,
    parts: CircuitParts,
    points: Vec<OperatingPoint>,
    curves: Vec<Curve>,
    /// The preceding plate and the grid stopper set each grid network’s source resistance.
    sources: Vec<f64>,
}

/// Work the circuits' tables out now, on the thread that asks: some six
/// million evaluations, a third of a second or so, once in the program's
/// life. Left to the first amplifier built, that was the audio thread, and
/// the sound stood still meanwhile. The two smaller tables an amplifier
/// reads are built here as well (the pedal's diodes and the taps of the
/// rate changers): they too were left to the first amplifier built.
pub(super) fn warm() {
    prepared();
    pedal::warm();
    halfband::warm();
}

fn prepared() -> &'static [Prepared; Circuit::ALL.len()] {
    static CIRCUITS: OnceLock<[Prepared; Circuit::ALL.len()]> = OnceLock::new();
    CIRCUITS.get_or_init(|| {
        Circuit::ALL.map(|c| {
            let parts = c.parts();
            let points = operating_points(parts.supply, parts.stages);
            let curves = parts.stages.iter().zip(&points).map(|(s, op)| Curve::build(s, op)).collect();
            let sources = (0..parts.stages.len())
                .map(|k| {
                    if k == 0 {
                        parts.stages[0].r_stop
                    } else {
                        parallel(parts.stages[k - 1].r_plate, points[k - 1].r_internal) + parts.stages[k].r_stop
                    }
                })
                .collect();
            Prepared { power_curve: PowerCurve::new(&parts.power), parts, points, curves, sources }
        })
    })
}

/// A smoothstep makes both ends of a switch fade meet the waveform tangentially.
#[inline]
fn eased(f: f32) -> f32 {
    f * f * (3.0 - 2.0 * f)
}

#[inline]
fn smooth(v: &mut f32, target: f32, a: f32) {
    let next = *v + (target - *v) * a;
    *v = if next == *v || (next - target).abs() < 1e-6 { target } else { next };
}

/// One preamp + tone stack + power channel at the oversampled rate.
#[derive(Clone)]
struct Channel {
    circuit: Circuit,
    model: &'static Prepared,
    coefs: [StageCoefs; MAX_STAGES],
    states: [StageState; MAX_STAGES],
    stack: ToneStack,
    power: Power,
    pot_lp: f32,
    pot_depth: f32,
    pot_state: f32,
    bright: bool,
    /// The measured circuits use a shelving filter across the gain pot.
    shelf: bool,
    /// A separate noise sequence for each channel models thermal noise at the first grid.
    rng: u32,

    gain: f32,
    master: f32,
    bass: f32,
    middle: f32,
    treble: f32,
    presence: f32,
    resonance: f32,
    set_tone: [f32; 3],
    last_gain: f32,
    /// Circuit changes reach silence before the next circuit starts.
    fade: f32,

    /// A resting channel can adopt its settings before the first audible sample.
    resting: bool,
    /// Caching the two pot tapers avoids exponentiation between knob changes.
    tapers: [f32; 2],
    taper_of: (f32, f32),
}

impl Channel {
    fn new(circuit: Circuit, fs: f64, seed: u32) -> Self {
        let mut ch = Self {
            circuit,
            model: &prepared()[circuit.index()],
            coefs: [StageCoefs::default(); MAX_STAGES],
            states: [StageState::default(); MAX_STAGES],
            stack: ToneStack::default(),
            power: Power::default(),
            pot_lp: 0.0,
            pot_depth: 0.0,
            pot_state: 0.0,
            bright: false,
            shelf: false,

            rng: seed,
            gain: 0.0,
            master: 0.0,
            bass: 0.0,
            middle: 0.0,
            treble: 0.0,
            presence: 0.0,
            resonance: 0.0,
            set_tone: [f32::NAN; 3],
            last_gain: f32::NAN,
            fade: 1.0,

            resting: true,
            tapers: [0.0; 2],
            taper_of: (f32::NAN, f32::NAN),
        };
        ch.configure(fs);
        ch
    }

    fn configure(&mut self, fs: f64) {
        let prep = self.model;
        for (k, s) in prep.parts.stages.iter().enumerate() {
            self.coefs[k] =
                StageCoefs::new(s, &prep.points[k], prep.sources[k], fs, if k == 0 { s.r_stop } else { 0.0 });
            self.coefs[k].wide = self.circuit.measured();
            if let Some(&[share, charge, leak]) = prep.parts.knees.get(k) {
                self.coefs[k].set_knee(prep.points[k].vk, 0.3, share, charge, leak, fs);
            }
        }
        self.power = Power::new(&prep.parts.power, fs);

        self.bright = prep.parts.bright > 0.0;
        self.shelf = prep.parts.bright_shelf_hz > 0.0;
        self.clear();
    }

    fn clear(&mut self) {
        self.states = self.coefs.map(|c| c.rest());
        self.stack.reset();
        self.power.reset();
        self.pot_state = 0.0;
        self.resting = true;
    }

    /// A silent channel can initialise its pots immediately. Audible changes glide.
    fn follow(&mut self, knobs: &ChannelKnobs, a: f32, jump: bool) {
        let a = if jump { 1.0 } else { a };
        if (knobs.gain, knobs.master) != self.taper_of {
            self.taper_of = (knobs.gain, knobs.master);
            self.tapers =
                [audio_taper(f64::from(knobs.gain / 10.0)) as f32, audio_taper(f64::from(knobs.master)) as f32];
        }
        smooth(&mut self.gain, self.tapers[0], a);
        smooth(&mut self.master, self.tapers[1], a);
        smooth(&mut self.bass, knobs.bass, a);
        smooth(&mut self.middle, knobs.middle, a);
        smooth(&mut self.treble, knobs.treble, a);
        smooth(&mut self.presence, knobs.presence, a);
        smooth(&mut self.resonance, knobs.resonance, a);
        self.power.set_knobs(self.presence, self.resonance);
    }

    /// Updating at control rate keeps tone-stack design out of the oversampled loop.
    fn control(&mut self, fs: f64) {
        let prep = self.model;
        let tone = [self.treble, self.middle, self.bass];
        if tone != self.set_tone {
            self.stack.set(&prep.parts.stack, f64::from(tone[0]), f64::from(tone[1]), f64::from(tone[2]), fs);
            self.set_tone = tone;
        }
        if self.gain != self.last_gain {
            let t = f64::from(self.gain).clamp(0.0, 1.0);
            if self.bright {
                // pot top (1 - t) R bridged by Cb, bottom t R: y = x - (1 - t) LP(x), pole 1 / (Cb (R_top || R_bottom))
                let r = (1.0 - t) * t * prep.parts.r_pot;
                let hz = if r > 0.0 { 1.0 / (std::f64::consts::TAU * prep.parts.bright * r) } else { 0.49 * fs };
                self.pot_lp = one_pole(hz, fs);
                self.pot_depth = (1.0 - t) as f32;
            } else if self.shelf {
                self.pot_lp = one_pole(prep.parts.bright_shelf_hz, fs);
                self.pot_depth = ((1.0 / t.max(1e-6)).min(BRIGHT_SHELF_MAX) - 1.0) as f32;
            }
            self.last_gain = self.gain;
        }
    }

    #[inline]
    fn gauss(&mut self) -> f32 {
        // the sum of four uniform 16-bit draws (two halves of two 32-bit xorshift steps), variance 1
        let mut sum = 0u32;
        for _ in 0..2 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 17;
            self.rng ^= self.rng << 5;
            sum += (self.rng >> 16) + (self.rng & 0xffff);
        }
        (sum as f32 * (1.0 / 65_536.0) - 2.0) * 1.732_050_8
    }

    #[inline]
    fn tick(&mut self, mut x: f32) -> f32 {
        let prep = self.model;
        self.resting = false;
        let parts = &prep.parts;
        for k in 0..parts.stages.len() {
            if k == parts.gain_before {
                x = if self.bright {
                    let v = (x - self.pot_state) * self.pot_lp;
                    let lp = v + self.pot_state;
                    self.pot_state = lp + v;
                    x - self.pot_depth * lp
                } else if self.shelf {
                    let v = (x - self.pot_state) * self.pot_lp;
                    let lp = v + self.pot_state;
                    self.pot_state = lp + v;
                    self.gain * (x + self.pot_depth * (x - lp))
                } else {
                    x * self.gain
                };
            }
            let noise = if k == 0 { self.gauss() } else { 0.0 };
            let vg = self.coefs[k].grid(&mut self.states[k], x, noise);
            x = prep.curves[k].averaged(&mut self.states[k], vg);
            if k == parts.stack_after {
                x = self.stack.process(x);
            }
        }
        self.power.process(x * self.master, &prep.power_curve)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Gate {
    env: f32,
    open: bool,
    hold: u32,
    gain: f32,
    env_fall: f32,
    rise: f32,
    fall: f32,
    threshold: f32,
    target: f32,
    hold_frames: u32,
}

impl Gate {
    fn new(rate: f32) -> Self {
        let step = |seconds: f32| 1.0 - (-1.0 / (seconds * rate)).exp();
        Self {
            open: true,
            gain: 1.0,
            env_fall: 1.0 - step(0.005),
            rise: step(0.0005),
            fall: step(0.04),
            hold_frames: (0.030 * rate) as u32,
            ..Self::default()
        }
    }

    fn set(&mut self, db: f32) {
        self.target = if db <= AmpSpec::GATE_DB.0 { 0.0 } else { 10f32.powf(db / 20.0) };
    }

    #[inline]
    fn process(&mut self, key: f32, glide: f32) -> f32 {
        self.env = flush(key.abs().max(self.env * self.env_fall));
        smooth(&mut self.threshold, self.target, glide);
        if self.threshold == 0.0 || self.env > self.threshold {
            self.open = true;
            self.hold = self.hold_frames;
        } else if self.env < self.threshold * 0.501_187_2 {
            // Six decibels of hysteresis keep a fading note from opening the gate again.
            if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.open = false;
            }
        }
        if self.open {
            self.gain += (1.0 - self.gain) * self.rise;
        } else {
            self.gain -= self.gain * self.fall;
            if self.gain < 1e-6 {
                self.gain = 0.0;
            }
        }
        self.gain
    }
}

struct CabinetModel {
    filter: CabinetFilter,
    load: ([f64; 4], [f64; 4]),
}

pub(crate) struct AmpUnit {
    /// The live spectrum of what comes out, for the window.
    watched: super::analyser::Watched,
    spec: AmpSpec,
    rate: f32,
    tube_rate: f64,
    trip: RoundTrip,
    pedal: Pedal,
    pedal_knobs: [f32; 3],
    pedal_mix: f32,
    prepared_channels: Box<[Channel]>,
    channels: [Channel; 2],
    channel_mix: f32,
    cabinets: [CabinetModel; Cabinet::ALL.len()],
    cabinet: Cabinet,
    filter: CabinetFilter,
    cabinet_fade: f32,
    volts: f32,
    gate: Gate,
    smooth: f32,
    fade_step: f32,
    pedal_step: f32,
    clock: u32,
    started: bool,
}

impl AmpUnit {
    pub(super) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(1) as f32;
        let tube_rate = f64::from(rate) * OS as f64;
        let spec = AmpSpec::default();
        let prepared_channels: Box<[_]> = Circuit::ALL.into_iter().map(|c| Channel::new(c, tube_rate, 1)).collect();
        let cabinets = Cabinet::ALL.map(|cabinet| {
            let filter = CabinetFilter::new(cabinet, f64::from(rate));
            let unity = [1.0, 0.0, 0.0, 0.0];
            let load = cabinet.speaker().map_or((unity, unity), |speaker| speaker.digital(tube_rate));
            CabinetModel { filter, load }
        });
        let channels = [spec.clean, spec.lead].map(|k| prepared_channels[k.circuit.index()].clone());
        Self {
            watched: super::analyser::Watched::default(),
            rate,
            tube_rate,
            trip: RoundTrip::new(),
            pedal: Pedal::new(tube_rate),
            pedal_knobs: [f32::NAN; 3],
            pedal_mix: 0.0,
            channels,
            prepared_channels,
            channel_mix: 0.0,
            cabinet: spec.cabinet,
            filter: cabinets[spec.cabinet as usize].filter,
            cabinets,
            cabinet_fade: 1.0,
            volts: spec.input_volts,
            gate: Gate::new(rate),
            smooth: 1.0 - (-1.0 / (0.02 * rate)).exp(),
            fade_step: 1.0 / (0.006 * rate),
            pedal_step: 1.0 / (0.010 * rate),
            clock: 0,
            started: false,
            spec,
        }
    }

    fn start(&mut self) {
        let p = self.spec;
        self.cabinet = p.cabinet;
        let cabinet = &self.cabinets[self.cabinet as usize];
        self.filter = cabinet.filter;
        self.cabinet_fade = 1.0;
        self.gate.set(p.gate_db);
        self.gate.threshold = self.gate.target;
        self.volts = p.input_volts;
        self.channel_mix = f32::from(p.channel == AmpChannel::Lead);
        self.pedal_mix = f32::from(p.pedal);
        self.pedal_knobs = [p.drive, p.pedal_tone, p.pedal_level_db];
        self.pedal.set(p.drive.into(), p.pedal_tone.into(), p.pedal_level_db.into(), self.tube_rate);
        for (i, knobs) in [p.clean, p.lead].iter().enumerate() {
            let ch = &mut self.channels[i];
            ch.clone_from(&self.prepared_channels[knobs.circuit.index()]);
            ch.rng = [0x6A09_E667, 0xBB67_AE85][i];
            ch.follow(knobs, 1.0, true);
            ch.control(self.tube_rate);
            ch.power.set_load(cabinet.load);
        }
        self.started = true;
    }
}

impl Processor for AmpUnit {
    fn latency(&self) -> usize {
        LATENCY
    }

    fn clear(&mut self) {
        self.trip.clear();
        self.pedal.reset();
        self.gate = Gate::new(self.rate);
        self.clock = 0;
        self.started = false;
        for ch in &mut self.channels {
            ch.clear();
        }
        self.filter = self.cabinets[self.cabinet as usize].filter;
    }

    fn apply(&mut self, effect: &Effect) {
        if let Effect::Amp(spec) = effect {
            self.spec = spec.sanitised();
            self.gate.set(self.spec.gate_db);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        if stereo.len() < 2 {
            return;
        }
        if !self.started {
            self.start();
        }
        let p = self.spec;
        let targets = [p.drive, p.pedal_tone, p.pedal_level_db];
        let pedal_target = f32::from(p.pedal);
        let channel_target = f32::from(p.channel == AmpChannel::Lead);
        for frame in stereo.chunks_exact_mut(2) {
            smooth(&mut self.volts, p.input_volts, self.smooth);
            if self.pedal_mix != pedal_target {
                self.pedal_mix += (pedal_target - self.pedal_mix).clamp(-self.pedal_step, self.pedal_step);
                if self.pedal_mix == 0.0 {
                    self.pedal.reset();
                }
            }
            if self.clock == 0 && self.pedal_knobs != targets {
                for (value, target) in self.pedal_knobs.iter_mut().zip(targets) {
                    smooth(value, target, self.smooth * CONTROL_EVERY as f32);
                }
                let [drive, tone, level] = self.pedal_knobs;
                self.pedal.set(drive.into(), tone.into(), level.into(), self.tube_rate);
            }

            if self.cabinet != p.cabinet {
                self.cabinet_fade = (self.cabinet_fade - self.fade_step).max(0.0);
                if self.cabinet_fade == 0.0 {
                    self.cabinet = p.cabinet;
                    let cabinet = &self.cabinets[self.cabinet as usize];
                    self.filter = cabinet.filter;
                    for ch in &mut self.channels {
                        ch.power.set_load(cabinet.load);
                    }
                }
            } else {
                self.cabinet_fade = (self.cabinet_fade + self.fade_step).min(1.0);
            }
            self.channel_mix += (channel_target - self.channel_mix).clamp(-self.fade_step * 0.3, self.fade_step * 0.3);
            let mut weights = match self.channel_mix {
                0.0 => [1.0, 0.0],
                1.0 => [0.0, 1.0],
                mix => {
                    let (b, a) = (eased(mix) * std::f32::consts::FRAC_PI_2).sin_cos();
                    [a, b]
                }
            };
            for (i, knobs) in [p.clean, p.lead].iter().enumerate() {
                let ch = &mut self.channels[i];
                if weights[i] == 0.0 {
                    if !ch.resting {
                        ch.clear();
                    }
                    continue;
                }
                if ch.circuit != knobs.circuit {
                    ch.fade = (ch.fade - self.fade_step).max(0.0);
                    if ch.fade == 0.0 || ch.resting {
                        let rng = ch.rng;
                        ch.clone_from(&self.prepared_channels[knobs.circuit.index()]);
                        ch.power.set_load(self.cabinets[self.cabinet as usize].load);
                        ch.rng = rng;
                        ch.fade = 0.0;
                    }
                } else {
                    ch.fade = (ch.fade + self.fade_step).min(1.0);
                }
                ch.follow(knobs, self.smooth, ch.resting);
                if self.clock == 0 || ch.resting {
                    ch.control(self.tube_rate);
                }
                weights[i] *= eased(ch.fade);
            }
            self.clock = (self.clock + 1) % CONTROL_EVERY;
            let x = flush((0.5 * frame[0] + 0.5 * frame[1]) * self.volts);
            let gate = self.gate.process(x, self.smooth);
            let up = self.trip.up(x);
            let out = up.map(|mut v| {
                if self.pedal_mix > 0.0 {
                    v += (self.pedal.process(v) - v) * eased(self.pedal_mix);
                }
                let mut sum = 0.0;
                for (ch, weight) in self.channels.iter_mut().zip(weights) {
                    if weight != 0.0 {
                        sum += weight * ch.tick(v);
                    }
                }
                sum
            });
            let y = self.filter.process(self.trip.down(out)) * eased(self.cabinet_fade) * gate * OUTPUT_SCALE;
            frame.fill(flush(y));
        }
        self.pedal.flush_tail();
        for ch in &mut self.channels {
            ch.pot_state = flush(ch.pot_state);
            ch.power.flush_tail();
            ch.stack.flush_tail();
            for state in &mut ch.states {
                state.flush_tail();
            }
        }
        self.watched.push(stereo);
    }

    fn watch(&mut self, on: bool) {
        self.watched.watch(on, self.rate as u32);
    }

    fn spectrum(&mut self) -> Option<&[f32; super::analyser::SPECTRUM_BANDS]> {
        self.watched.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn tone(rate: u32, frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let sample = amplitude * (TAU * 200.0 * i as f64 / f64::from(rate)).sin() as f32;
                [sample, sample]
            })
            .collect()
    }

    fn render(unit: &mut AmpUnit, audio: &mut [f32]) {
        for block in audio.chunks_mut(480 * 2) {
            unit.run(block);
        }
    }

    #[test]
    fn clean_and_heavy_have_distinct_harmonic_content() {
        let rate = 48_000;
        for preset in [AmpPreset::Clean, AmpPreset::Heavy] {
            let mut unit = AmpUnit::new(rate);
            unit.apply(&Effect::Amp(preset.spec()));
            let mut audio = tone(rate, rate as usize, 0.03);
            render(&mut unit, &mut audio);
            // The last half-second contains a whole number of periods at every harmonic.
            let power = |harmonic: usize| {
                let mut re = 0.0;
                let mut im = 0.0;
                for (i, &v) in audio[rate as usize..].iter().step_by(2).enumerate() {
                    let (sin, cos) = (TAU * 200.0 * (harmonic * i) as f64 / f64::from(rate)).sin_cos();
                    re += cos * f64::from(v);
                    im += sin * f64::from(v);
                }
                re * re + im * im
            };
            let fundamental = power(1);
            let thd = ((2..=10).map(power).sum::<f64>() / fundamental).sqrt();
            eprintln!("{preset:?} harmonic distortion {thd:.5}");
            assert!(fundamental > 0.01);
            match preset {
                AmpPreset::Clean => assert!(thd < 0.03, "{thd}"),
                AmpPreset::Heavy => assert!(thd > 0.15, "{thd}"),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn loud_guitar_stays_below_full_scale_on_every_preset() {
        for rate in [44_100, 48_000, 96_000, 192_000] {
            let mut unit = AmpUnit::new(rate);
            for preset in AmpPreset::ALL {
                let mut audio = tone(rate, rate as usize / 4, 1.5);
                unit.apply(&Effect::Amp(preset.spec()));
                render(&mut unit, &mut audio);
                assert!(
                    audio.chunks_exact(2).all(|pair| pair[0] == pair[1] && pair[0].abs() < 1.0),
                    "{rate} {preset:?}"
                );
            }
        }
    }

    #[test]
    fn all_circuits_and_speaker_loads_stay_stable_at_the_rate_limits() {
        for rate in [44_100, 192_000] {
            let mut unit = AmpUnit::new(rate);
            let input = tone(rate, rate as usize / 8, 1.25);
            for circuit in Circuit::ALL {
                for cabinet in Cabinet::ALL {
                    let lead = ChannelKnobs {
                        circuit,
                        gain: 10.0,
                        master: 1.0,
                        presence: 1.0,
                        resonance: 1.0,
                        bass: 1.0,
                        middle: 0.0,
                        treble: 1.0,
                    };
                    let spec = AmpSpec {
                        lead,
                        cabinet,
                        input_volts: 20.0,
                        drive: 1.0,
                        pedal_level_db: 24.0,
                        ..AmpPreset::Heavy.spec()
                    };
                    unit.apply(&Effect::Amp(spec));
                    let mut audio = input.clone();
                    render(&mut unit, &mut audio);
                    assert!(audio.iter().all(|v| v.is_finite() && v.abs() < 4.0), "{rate} {circuit:?} {cabinet:?}");
                }
            }
        }
    }

    #[test]
    fn gate_closes_on_input_noise_after_a_note() {
        let mut unit = AmpUnit::new(48_000);
        unit.apply(&Effect::Amp(AmpSpec { gate_db: -55.0, ..AmpPreset::Heavy.spec() }));
        let mut note = tone(48_000, 12_000, 0.1);
        render(&mut unit, &mut note);
        assert!(note.iter().any(|v| v.abs() > 0.01));
        let mut seed = 1_u32;
        let mut noise: Vec<_> = (0..48_000)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                [1e-6 * (seed as i32 as f32 / i32::MAX as f32); 2]
            })
            .collect();
        render(&mut unit, &mut noise);
        assert!(noise[80_000..].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn presets_round_trip_and_clear_restarts_the_same_rig() {
        let mut unit = AmpUnit::new(48_000);
        for preset in AmpPreset::ALL {
            let spec = preset.spec();
            assert_eq!(spec.sanitised().preset(), Some(preset));
            unit.apply(&Effect::Amp(spec));
            unit.clear();
            let mut fresh = AmpUnit::new(48_000);
            fresh.apply(&Effect::Amp(spec));
            let mut a = tone(48_000, 4096, 0.2);
            let mut b = a.clone();
            render(&mut unit, &mut a);
            render(&mut fresh, &mut b);
            assert_eq!(a, b);
        }
        assert_eq!(AmpSpec::default().preset(), Some(AmpPreset::Crunch));
    }

    #[test]
    fn a_sound_chosen_keeps_the_input_level_set_for_the_guitar() {
        // A hot interface: the level turned down to 0.3 V, the gate set by hand.
        let mut spec = AmpSpec { input_volts: 0.3, gate_db: -50.0, ..AmpPreset::Crunch.spec() };
        assert_eq!(spec.preset(), None, "a gate moved by hand is not the sound any more");
        for preset in AmpPreset::ALL {
            preset.apply_to(&mut spec);
            // The sound whole, gate and pedal with it, at the player's level.
            assert_eq!(spec, AmpSpec { input_volts: 0.3, ..preset.spec() });
            assert_eq!(spec.preset(), Some(preset), "the level alone does not make it the player's own sound");
        }
    }

    #[test]
    #[ignore = "Measures CPU time on the machine running the release build."]
    fn ten_seconds_of_crunch() {
        use windows::Win32::{
            Foundation::FILETIME,
            System::Threading::{GetCurrentThread, GetThreadTimes},
        };
        fn cpu_seconds() -> f64 {
            let (mut created, mut exited, mut kernel, mut user) =
                (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            // The pseudo-handle belongs to this thread and needs no cleanup.
            unsafe {
                GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user).unwrap();
            }
            let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
            (ticks(user) + ticks(kernel)) as f64 * 1e-7
        }
        let mut unit = AmpUnit::new(48_000);
        let mut audio = tone(48_000, 480_000, 0.2);
        let start = cpu_seconds();
        render(&mut unit, &mut audio);
        std::hint::black_box(&audio);
        let elapsed = cpu_seconds() - start;
        eprintln!("Crunch: {elapsed:.4} CPU seconds for 10 s of audio, {:.2}% of one core", elapsed * 10.0);
    }
}
