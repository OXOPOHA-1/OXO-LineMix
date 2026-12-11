//! These five modulation sounds come from the author's Rebeat. Each mode keeps its
//! own controls and history so two sounds can overlap while the player switches modes.

mod settings;
#[cfg(test)]
mod tests;
pub use settings::*;

use super::amp::biquad::{Biquad, BiquadKind};
use super::reverb::{DelayLine, flush};
use super::{Effect, Processor};
use std::f32::consts::{PI, TAU};

type Stereo = [f32; 2];

/// Double precision keeps a slow sweep in time even at 192 kHz.
#[derive(Default)]
struct Clock(f64);

impl Clock {
    fn tick(&mut self, step: f64) -> f32 {
        let phase = self.0;
        self.0 += step;
        if self.0 >= 1.0 {
            self.0 -= 1.0;
        }
        phase as f32
    }
}

/// The endpoints are exact so that turning the mix down reaches a fully dry signal.
pub(super) struct Ramp<const N: usize> {
    value: [f32; N],
    start: [f32; N],
    target: [f32; N],
    position: u32,
    length: u32,
}

impl<const N: usize> Ramp<N> {
    pub(super) fn new(length: u32) -> Self {
        Self { value: [0.0; N], start: [0.0; N], target: [0.0; N], position: length, length }
    }

    pub(super) fn set(&mut self, target: [f32; N], audible: bool) {
        if !audible {
            self.value = target;
            self.position = self.length;
        } else if target != self.target {
            self.start = self.value;
            self.position = 0;
        }
        self.target = target;
    }

    /// Where the knobs are now.
    pub(super) fn now(&self) -> [f32; N] {
        self.value
    }

    pub(super) fn next(&mut self) -> [f32; N] {
        if self.position < self.length {
            self.position += 1;
            let t = eased(self.position as f32 / self.length as f32);
            self.value = if self.position == self.length {
                self.target
            } else {
                std::array::from_fn(|i| self.start[i] + t * (self.target[i] - self.start[i]))
            };
        }
        self.value
    }
}

fn eased(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn blend(input: Stereo, wet: Stereo, mix: f32) -> Stereo {
    if mix == 0.0 {
        return input;
    }
    std::array::from_fn(|c| input[c] + mix * (wet[c] - input[c]))
}

fn follow(value: &mut f32, target: f32, coefficient: f32) -> f32 {
    *value = flush(*value + coefficient * (target - *value));
    *value
}

struct Timing {
    rate: f32,
    seconds: f64,
    ms: f32,
    slew_2ms: f32,
    slew_3ms: f32,
}

impl Timing {
    fn new(rate: u32) -> Self {
        let rate = rate.max(1000) as f32;
        let slew = |seconds: f32| 1.0 - (-1.0 / (seconds * rate)).exp();
        Self { rate, seconds: 1.0 / f64::from(rate), ms: rate * 0.001, slew_2ms: slew(0.002), slew_3ms: slew(0.003) }
    }

    fn lines(&self, longest_ms: f32) -> [DelayLine; 2] {
        std::array::from_fn(|_| DelayLine::new(longest_ms * self.ms))
    }

    fn ramp<const N: usize>(&self) -> Ramp<N> {
        // Moving a delay head too quickly during a knob turn bends the note sharply.
        Ramp::new((0.100 * self.rate) as u32)
    }

    fn filter(&self, kind: BiquadKind, hz: f32, q: f32) -> Biquad {
        let mut filter = Biquad::default();
        filter.set(kind, hz, q, 0.0, self.rate);
        filter
    }
}

struct Chorus {
    knobs: Ramp<7>,
    clock: Clock,
    lines: [DelayLine; 2],
    cuts: [[Biquad; 2]; 2],
    sweep: [[f32; 3]; 2],
}

impl Chorus {
    fn frame(&mut self, input: Stereo, time: &Timing) -> Stereo {
        let [rate, depth, base, feedback, voices, spread, mix] = self.knobs.next();
        let phase = self.clock.tick(f64::from(rate) * time.seconds);
        // A new voice fades in while the existing voices move to their new spacing.
        let third = (voices - 2.0).max(0.0);
        let weights = [1.0, (voices - 1.0).min(1.0), third];
        let offsets = [0.0, 0.5 - third / 6.0, 2.0 / 3.0];
        let wet = std::array::from_fn(|c| {
            let mut sum = 0.0;
            for (v, weight) in weights.into_iter().enumerate() {
                if weight > 0.0 {
                    let wave = (TAU * (phase + c as f32 * spread + offsets[v])).sin();
                    let sweep = follow(&mut self.sweep[c][v], wave, time.slew_3ms);
                    sum += weight * self.lines[c].cubic((base + depth * sweep).max(time.ms));
                }
            }
            let [high_pass, low_pass] = &mut self.cuts[c];
            let voice = low_pass.process(high_pass.process(sum / voices));
            self.lines[c].push(input[c] + feedback * voice);
            voice
        });
        blend(input, wet, mix)
    }
}

struct Flanger {
    knobs: Ramp<6>,
    clock: Clock,
    lines: [DelayLine; 2],
    sweep: Stereo,
}

impl Flanger {
    fn frame(&mut self, input: Stereo, time: &Timing) -> Stereo {
        let [rate, log_base, octaves, feedback, spread, mix] = self.knobs.next();
        let phase = self.clock.tick(f64::from(rate) * time.seconds);
        let wet = std::array::from_fn(|c| {
            let wave = (TAU * (phase + c as f32 * spread)).sin();
            let sweep = follow(&mut self.sweep[c], wave, time.slew_2ms);
            // Equal time per octave makes the comb climb evenly in pitch.
            let delay = (log_base + 0.5 * octaves * (1.0 + sweep)).exp2();
            let sample = self.lines[c].cubic(delay.max(2.0));
            self.lines[c].push(input[c] + feedback * sample);
            sample
        });
        blend(input, wet, mix)
    }
}

#[derive(Default)]
struct PhaserState {
    clock: Clock,
    history: [[f32; 12]; 2],
    feedback: Stereo,
    corner: Stereo,
    coefficient: Stereo,
    counter: u8,
}

impl PhaserState {
    fn frame(&mut self, input: Stereo, time: &Timing, knobs: [f32; 7]) -> Stereo {
        let [rate, depth, center, feedback, stages, spread, mix] = knobs;
        let phase = self.clock.tick(f64::from(rate) * time.seconds);
        let wet = std::array::from_fn(|c| {
            if self.counter == 0 {
                let wave = (TAU * (phase + c as f32 * spread)).sin();
                let hz = (center * (2.0 * depth * wave).exp2()).clamp(30.0, time.rate * 0.45);
                let g = (PI * hz / time.rate).tan();
                self.corner[c] = (1.0 - g) / (1.0 + g);
            }
            let a = follow(&mut self.coefficient[c], self.corner[c], time.slew_2ms);
            let mut signal = input[c] + feedback * self.feedback[c];
            let mut tap = 0.0;
            for (i, memory) in self.history[c].iter_mut().enumerate() {
                let output = *memory - a * signal;
                *memory = flush(signal + a * output);
                signal = output;
                // Adjacent stage outputs share the return while the stage count glides.
                tap += signal * (1.0 - (stages - (i + 1) as f32).abs()).max(0.0);
            }
            self.feedback[c] = flush(tap);
            tap
        });
        self.counter = (self.counter + 1) & 15;
        blend(input, wet, mix)
    }
}

struct Ensemble {
    knobs: Ramp<4>,
    clocks: [Clock; 2],
    lines: [DelayLine; 2],
    cuts: [[Biquad; 2]; 2],
}

impl Ensemble {
    fn frame(&mut self, input: Stereo, time: &Timing) -> Stereo {
        let [rate, depth, width, mix] = self.knobs.next();
        let phase = self.clocks[0].tick(f64::from(rate) * time.seconds);
        let triangle = 1.0 - 4.0 * ((phase + 0.25).fract() - 0.5).abs();
        let fine = (TAU * self.clocks[1].tick(2.37 * time.seconds)).sin();
        let wet: Stereo = std::array::from_fn(|c| {
            let sweep = if c == 0 { depth } else { -depth };
            let first = self.lines[c].cubic(time.ms * (9.4 + sweep * triangle));
            let second = self.lines[c].cubic(time.ms * (1.43 * 9.4 - 0.42 * sweep * fine));
            self.lines[c].push(input[c]);
            let [low, high] = &mut self.cuts[c];
            high.process(low.process(0.69 * first + 0.31 * second))
        });
        let mid = 0.5 * (wet[0] + wet[1]);
        let side = 0.5 * (wet[0] - wet[1]) * width;
        blend(input, [mid + side, mid - side], mix)
    }
}

pub(super) struct ModulationUnit {
    /// The live spectrum of what comes out, for the window.
    watched: super::analyser::Watched,
    time: Timing,
    spec: ModulationSpec,
    current: ModulationMode,
    incoming: Option<ModulationMode>,
    fade_position: u32,
    fade_length: u32,
    sounding: bool,
    chorus: Chorus,
    flanger: Flanger,
    phaser: PhaserState,
    phaser_knobs: Ramp<7>,
    ensemble: Ensemble,
    tremolo: Clock,
    tremolo_knobs: Ramp<4>,
    chorus_filters: [Biquad; 2],
    ensemble_filters: [Biquad; 2],
}

impl ModulationUnit {
    pub(super) fn new(rate: u32) -> Self {
        let time = Timing::new(rate);
        let chorus_filters =
            [time.filter(BiquadKind::HighPass, 35.0, 0.707), time.filter(BiquadKind::LowPass, 17500.0, 0.707)];
        let ensemble_filters =
            [time.filter(BiquadKind::LowPass, 6500.0, 0.54), time.filter(BiquadKind::LowPass, 6500.0, 1.30)];
        let mut unit = Self {
            watched: super::analyser::Watched::default(),
            chorus: Chorus {
                knobs: time.ramp(),
                clock: Clock::default(),
                lines: time.lines(50.0),
                cuts: [chorus_filters; 2],
                sweep: [[0.0; 3]; 2],
            },
            flanger: Flanger { knobs: time.ramp(), clock: Clock::default(), lines: time.lines(20.0), sweep: [0.0; 2] },
            phaser: PhaserState::default(),
            phaser_knobs: time.ramp(),
            ensemble: Ensemble {
                knobs: time.ramp(),
                clocks: Default::default(),
                lines: time.lines(16.0),
                cuts: [ensemble_filters; 2],
            },
            tremolo: Clock::default(),
            tremolo_knobs: time.ramp(),
            fade_length: (0.020 * time.rate).round() as u32,
            time,
            chorus_filters,
            ensemble_filters,
            current: ModulationMode::Chorus,
            incoming: None,
            fade_position: 0,
            sounding: false,
            spec: ModulationSpec::default(),
        };
        unit.set_knobs();
        unit
    }

    fn set_knobs(&mut self) {
        use ModulationMode::*;
        let audible = |mode| self.sounding && (self.current == mode || self.incoming == Some(mode));
        let c = self.spec.chorus;
        self.chorus.knobs.set(
            [
                c.rate_hz,
                c.depth_ms * self.time.ms,
                c.delay_ms * self.time.ms,
                c.feedback,
                c.voices,
                c.spread * 0.5,
                c.mix,
            ],
            audible(Chorus),
        );
        let f = self.spec.flanger;
        self.flanger.knobs.set(
            [
                f.rate_hz,
                (f.delay_ms * self.time.ms).log2(),
                ((f.delay_ms + f.depth_ms) / f.delay_ms).log2(),
                f.feedback,
                f.spread * 0.5,
                f.mix,
            ],
            audible(Flanger),
        );
        let p = self.spec.phaser;
        self.phaser_knobs
            .set([p.rate_hz, p.depth, p.center_hz, p.feedback, p.stages, p.spread * 0.5, p.mix], audible(Phaser));
        let e = self.spec.ensemble;
        self.ensemble.knobs.set([e.rate_hz, e.depth * 2.7, e.width, e.mix], audible(Ensemble));
        let t = self.spec.tremolo;
        self.tremolo_knobs.set([t.rate_hz, t.depth, t.spread * 0.5, t.mix], audible(Tremolo));
    }

    fn frame(&mut self, mode: ModulationMode, input: Stereo) -> Stereo {
        match mode {
            ModulationMode::Chorus => self.chorus.frame(input, &self.time),
            ModulationMode::Flanger => self.flanger.frame(input, &self.time),
            ModulationMode::Phaser => self.phaser.frame(input, &self.time, self.phaser_knobs.next()),
            ModulationMode::Ensemble => self.ensemble.frame(input, &self.time),
            ModulationMode::Tremolo => {
                let [rate, depth, spread, mix] = self.tremolo_knobs.next();
                let step = f64::from(rate) * self.time.seconds;
                let phase = self.tremolo.tick(step) + step as f32;
                std::array::from_fn(|c| {
                    let wave = (TAU * (phase + c as f32 * spread)).cos();
                    input[c] * (1.0 - 0.5 * depth * mix * (1.0 - wave))
                })
            }
        }
    }

    fn clear_mode(&mut self, mode: ModulationMode) {
        match mode {
            ModulationMode::Chorus => {
                self.chorus.lines.iter_mut().for_each(DelayLine::clear);
                self.chorus.cuts = [self.chorus_filters; 2];
                self.chorus.clock = Clock::default();
                self.chorus.sweep = [[0.0; 3]; 2];
            }
            ModulationMode::Flanger => {
                self.flanger.lines.iter_mut().for_each(DelayLine::clear);
                self.flanger.clock = Clock::default();
                self.flanger.sweep = [0.0; 2];
            }
            ModulationMode::Phaser => self.phaser = PhaserState::default(),
            ModulationMode::Ensemble => {
                self.ensemble.lines.iter_mut().for_each(DelayLine::clear);
                self.ensemble.clocks = Default::default();
                self.ensemble.cuts = [self.ensemble_filters; 2];
            }
            ModulationMode::Tremolo => self.tremolo = Clock::default(),
        }
    }
}

impl Processor for ModulationUnit {
    fn apply(&mut self, effect: &Effect) {
        let Effect::Modulation(spec) = effect else { return };
        self.spec = spec.sanitised();
        if !self.sounding {
            self.current = self.spec.mode;
        }
        self.set_knobs();
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(2) {
            self.sounding = true;
            let input = [frame[0], frame[1]];
            let mut output = self.frame(self.current, input);
            // Finish the current fade before following another click on a mode chip.
            if self.incoming.is_none() && self.current != self.spec.mode {
                self.incoming = Some(self.spec.mode);
            }
            if let Some(mode) = self.incoming {
                let next = self.frame(mode, input);
                self.fade_position += 1;
                if self.fade_position == self.fade_length {
                    self.clear_mode(self.current);
                    self.current = mode;
                    self.incoming = None;
                    self.fade_position = 0;
                    output = next;
                } else {
                    output = blend(output, next, eased(self.fade_position as f32 / self.fade_length as f32));
                }
            }
            frame.copy_from_slice(&output);
        }
        self.watched.push(stereo);
    }

    fn watch(&mut self, on: bool) {
        self.watched.watch(on, self.time.rate as u32);
    }

    fn spectrum(&mut self) -> Option<&[f32; super::analyser::SPECTRUM_BANDS]> {
        self.watched.take()
    }

    fn clear(&mut self) {
        for mode in ModulationMode::ALL {
            self.clear_mode(mode);
        }
        self.current = self.spec.mode;
        self.incoming = None;
        self.fade_position = 0;
        self.sounding = false;
        self.set_knobs();
    }
}
