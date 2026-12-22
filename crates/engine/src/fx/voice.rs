//! Voice changer: the voice made into a character's in one step. A woman's
//! or a man's, a child's or a giant's, a robot's, an alien's, a ghost's, a
//! voice over a radio, a demon's.
//!
//! What makes a voice a woman's rather than a man's is not only that it is
//! higher, but that the throat and mouth it rings through are shorter, so
//! its formants (those ringings) sit higher too, though by much less than
//! the pitch. Raise both together and the voice turns into a cartoon. So
//! the pitch and the formants are moved apart (see `psola`): a woman's
//! voice here is ten semitones up with the formants up by a little over a
//! fifth, a man's five down with the formants a seventh lower, and so on.
//!
//! The other characters add simple parts: a fixed pitch (a robot speaks on
//! one note), the voice multiplied by a slow tone (the ring modulation
//! behind a robot's buzz), a short metallic echo, a wobble of the level,
//! gentle overdrive, and a few equaliser filters for the tone. "Amount" is
//! how far of the way to the character the voice goes; the pitch and the
//! formants can be moved further by hand. (Which voice is chosen, and what
//! was set for the others, is in `voice_choice`.)
//!
//! The method is classical signal processing, written for this project.
//!
//! There is a second way, beside all this and instead of it: a small neural
//! network that says what is said in another person's voice (see
//! `voice_net` and [`VoiceWay`]).

use serde::{Deserialize, Serialize};

use super::eq::{self, Band, BandKind, Coefficients};
use super::pitch::{MAX_SEMITONES, PitchSpec, PitchUnit};
use super::psola::Psola;
use super::voice_choice::TunedVoices;
use super::voice_net::{self, NetVoice};
use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// The characters to choose from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceCharacter {
    /// No character: only plain pitch, if any. (Settings saved with the
    /// "model" character, a trial that was taken out, open as this.)
    #[default]
    #[serde(alias = "model")]
    NoCharacter,
    /// One's own: the pitch and the timbre set by hand.
    Own,
    Woman,
    Man,
    Child,
    Giant,
    Robot,
    Alien,
    Ghost,
    Radio,
    /// The low, rough voice of an old prank call.
    #[serde(alias = "demon")]
    Anonymous,
}

/// Which way the voice is changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceWay {
    /// The voice there is, moved: its pitch and its formants, and all the
    /// other knobs of [`VoiceSpec`].
    #[default]
    Shift,
    /// The voice made anew by a neural network, a woman's, on the
    /// speaker's own tune. None of the other knobs has a say in it.
    Network,
}

impl VoiceWay {
    pub const ALL: [Self; 2] = [Self::Shift, Self::Network];
}

/// How a character is made.
struct Recipe {
    /// Pitch moved, semitones; formants moved, as a ratio.
    semitones: f32,
    formant: f32,
    /// A robot's one note, Hz (0: the voice keeps its own melody).
    monotone: f32,
    /// A second voice this many semitones lower, at this level (a demon's).
    below: f32,
    below_level: f32,
    /// The voice multiplied by a tone of this many Hz, this much of it.
    ring_hz: f32,
    ring_mix: f32,
    /// The level wobbling this many times a second, this deep.
    wobble_hz: f32,
    wobble_depth: f32,
    /// A short echo this far back (s) and this strong.
    echo: f32,
    echo_gain: f32,
    /// Overdrive, 1 for none; the level put back after it all.
    drive: f32,
    makeup: f32,
    /// How the voice moved up is smoothed (see `Psola::shape`): its pulses
    /// evened out, made from the two each grain falls between, and kept
    /// from falling below a floor, Hz, by this much of the way.
    evening: f32,
    interpolate: bool,
    floor: f32,
    floor_strength: f32,
    /// How long, s, a voice lost at the end of a sound keeps its last pitch.
    hold: f32,
}

impl VoiceCharacter {
    /// The characters offered, in their order.
    pub const ALL: [VoiceCharacter; 10] = [
        VoiceCharacter::Woman,
        VoiceCharacter::Man,
        VoiceCharacter::Child,
        VoiceCharacter::Giant,
        VoiceCharacter::Robot,
        VoiceCharacter::Alien,
        VoiceCharacter::Ghost,
        VoiceCharacter::Radio,
        VoiceCharacter::Anonymous,
        VoiceCharacter::Own,
    ];

    fn recipe(self) -> Recipe {
        let plain = Recipe {
            semitones: 0.0,
            formant: 1.0,
            monotone: 0.0,
            below: 0.0,
            below_level: 0.0,
            ring_hz: 0.0,
            ring_mix: 0.0,
            wobble_hz: 0.0,
            wobble_depth: 0.0,
            echo: 0.0,
            echo_gain: 0.0,
            drive: 1.0,
            makeup: 1.0,
            evening: 0.0,
            interpolate: false,
            floor: 0.0,
            floor_strength: 0.0,
            hold: 0.0,
        };
        match self {
            VoiceCharacter::NoCharacter | VoiceCharacter::Own => plain,
            // About ten semitones up (a man's 120 Hz to a woman's 210) with
            // the formants up a little over a fifth.
            // Smoothed as a woman's voice is: chosen by ear, against
            // recordings of a man's voice, over the plain shift.
            VoiceCharacter::Woman => Recipe { semitones: 10.0, formant: 1.22, evening: 0.8, interpolate: true, floor: 245.0, floor_strength: 0.6, hold: 0.02, ..plain },
            VoiceCharacter::Man => Recipe { semitones: -5.0, formant: 0.86, ..plain },
            VoiceCharacter::Child => Recipe { semitones: 8.0, formant: 1.3, ..plain },
            VoiceCharacter::Giant => Recipe { semitones: -9.0, formant: 0.76, makeup: 1.1, ..plain },
            // One even note, through a short metal tube.
            VoiceCharacter::Robot => Recipe { monotone: 100.0, echo: 0.005, echo_gain: 0.6, drive: 1.5, makeup: 1.0, ..plain },
            VoiceCharacter::Alien => {
                Recipe { semitones: 5.0, formant: 1.35, ring_hz: 220.0, ring_mix: 0.3, wobble_hz: 5.5, wobble_depth: 0.35, echo: 0.004, echo_gain: 0.25, makeup: 1.1, ..plain }
            }
            VoiceCharacter::Ghost => Recipe { formant: 1.12, wobble_hz: 3.0, wobble_depth: 0.45, echo: 0.03, echo_gain: 0.55, makeup: 1.1, ..plain },
            VoiceCharacter::Radio => Recipe { drive: 4.0, makeup: 0.9, ..plain },
            VoiceCharacter::Anonymous => Recipe { semitones: -7.0, formant: 0.8, below: 12.0, below_level: 0.7, drive: 1.6, makeup: 0.8, ..plain },
        }
    }

    /// The tone of the character, a few equaliser filters, made into `out`
    /// (which has room for them: it runs on the sound's thread).
    fn filters(self, rate: u32, out: &mut Vec<Filter>) {
        type F = (BandKind, f32, f32, f32);
        let list: &[F] = match self {
            VoiceCharacter::NoCharacter | VoiceCharacter::Own => &[],
            VoiceCharacter::Woman => &[(BandKind::HighPass, 140.0, 0.0, 0.707), (BandKind::Peak, 3200.0, 3.0, 1.0), (BandKind::HighShelf, 8000.0, 3.0, 0.707)],
            VoiceCharacter::Man => &[(BandKind::LowShelf, 180.0, 2.5, 0.707), (BandKind::Peak, 2800.0, -1.5, 1.0)],
            VoiceCharacter::Child => &[(BandKind::HighPass, 200.0, 0.0, 0.707), (BandKind::Peak, 3500.0, 2.0, 1.0)],
            VoiceCharacter::Giant => &[(BandKind::LowShelf, 150.0, 3.0, 0.707), (BandKind::LowPass, 7000.0, 0.0, 0.707)],
            VoiceCharacter::Robot => &[(BandKind::HighPass, 200.0, 0.0, 0.707), (BandKind::Peak, 1500.0, 4.0, 1.2), (BandKind::LowPass, 6000.0, 0.0, 0.707)],
            VoiceCharacter::Alien => &[(BandKind::HighPass, 250.0, 0.0, 0.707), (BandKind::Peak, 4000.0, 4.0, 1.5)],
            VoiceCharacter::Ghost => &[(BandKind::HighPass, 300.0, 0.0, 0.707), (BandKind::HighShelf, 5000.0, 3.0, 0.707)],
            VoiceCharacter::Radio => &[
                (BandKind::HighPass, 450.0, 0.0, 0.9),
                (BandKind::HighPass, 450.0, 0.0, 0.9),
                (BandKind::LowPass, 2800.0, 0.0, 0.9),
                (BandKind::LowPass, 2800.0, 0.0, 0.9),
                (BandKind::Peak, 1500.0, 4.0, 1.0),
            ],
            VoiceCharacter::Anonymous => &[(BandKind::LowShelf, 140.0, 4.0, 0.707), (BandKind::LowPass, 6000.0, 0.0, 0.707)],
        };
        out.clear();
        out.extend(list.iter().map(|&(kind, freq, gain, q)| Filter::new(kind, freq, gain, q, rate)));
    }
}

/// The window plain pitch is moved through, ms; half of it is its delay.
const PITCH_WINDOW_MS: f32 = 40.0;

/// The most the pitch is moved by hand on top of the character's own, semitones.
pub const MAX_VOICE_SHIFT: f32 = 12.0;
/// The most the formants are moved by hand, as a share either way.
pub const MAX_VOICE_FORMANT: f32 = 0.3;
/// The slowest autotune gets to a note, ms.
pub const MAX_TUNE_SPEED_MS: f32 = 400.0;
/// The strength at which autotune pulls the voice all the way to the note
/// (at the speed set); stronger, it gets there faster. (Pulled the way by
/// the strength alone, its full strength was a gentle touch, near the
/// third of other autotunes.)
pub const TUNE_FULL_PULL: f32 = 0.3;
/// The most autotune's strength goes to: past 1 (where it lands on the
/// notes at once) it is made harder up to 2, and past 2 the steps grow:
/// fewer notes to land on, so the voice jumps further, see
/// [`VoiceSpec::tune`].
pub const MAX_TUNE: f32 = 5.0;
/// Where the steps grow, strength: from the key's notes to its pentatonic,
/// to the notes of its chord, to its root and fifth. (In speech the voice
/// moves by a semitone or two within a syllable: landed on every note of a
/// key, it hardly changes, and the autotune was all but unheard however
/// strong.)
const TUNE_STEPS: [f32; 3] = [2.5, 3.5, 4.5];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSpec {
    /// Which way the voice is changed. With the network, everything below
    /// is left alone, but kept: back at [`VoiceWay::Shift`] it is all as it
    /// was set.
    pub way: VoiceWay,
    pub character: VoiceCharacter,
    /// How far the voice is changed, 0 to 1: its pitch and formants are
    /// moved that much of the way (a robot's one note held that much of
    /// the way), and that much of the character's tone is laid on. Never by
    /// mixing in the voice as it was: under a voice moved in pitch that was
    /// heard as the speaker's real voice in the background (at 0.9, 19 dB
    /// under it). At 0 the voice passes as it was.
    pub amount: f32,
    /// The pitch moved further by hand, semitones.
    pub shift: f32,
    /// The formants moved further by hand, as a share (0.1 is 10% higher).
    pub formant: f32,
    /// Plain pitch, semitones: the whole voice higher or lower, its timbre
    /// with it, before any character.
    pub pitch: f32,
    /// Autotune's strength, 0 (none) to 1: up to [`TUNE_FULL_PULL`] the
    /// voice is pulled more and more of the way to the nearest note of the
    /// key, at the speed below; past it, all the way and ever faster, until
    /// at 1 it lands on the note at once: the hard, robotic sound. Up to 2
    /// it is made harder still: the note is chosen from the voice as it is
    /// and left sooner, so the tune goes in clean steps. Up to
    /// [`MAX_TUNE`] the steps grow (see [`TUNE_STEPS`]).
    pub tune: f32,
    /// The key: 0 is C, 11 B; below 0, every note (no key).
    pub tune_key: i32,
    /// Minor rather than major.
    pub tune_minor: bool,
    /// How fast the voice gets to the note, ms: 0 at once (the hard, robotic
    /// sound), more for a softer touch.
    pub tune_speed_ms: f32,
    /// What was set by hand for the voices not chosen now (see
    /// [`VoiceSpec::choose`]). The sound does not depend on it.
    #[serde(skip_serializing_if = "TunedVoices::is_empty")]
    pub tuned: TunedVoices,
}

impl Default for VoiceSpec {
    fn default() -> Self {
        Self { way: VoiceWay::Shift, character: VoiceCharacter::NoCharacter, amount: 1.0, shift: 0.0, formant: 0.0, pitch: 0.0, tune: 0.0, tune_key: -1, tune_minor: false, tune_speed_ms: 20.0, tuned: TunedVoices::default() }
    }
}

impl VoiceSpec {
    pub fn sanitised(self) -> Self {
        let amount = if self.amount.is_finite() { self.amount.clamp(0.0, 1.0) } else { 1.0 };
        let shift = if self.shift.is_finite() { self.shift.clamp(-MAX_VOICE_SHIFT, MAX_VOICE_SHIFT) } else { 0.0 };
        let formant = if self.formant.is_finite() { self.formant.clamp(-MAX_VOICE_FORMANT, MAX_VOICE_FORMANT) } else { 0.0 };
        let pitch = if self.pitch.is_finite() { self.pitch.clamp(-MAX_SEMITONES, MAX_SEMITONES) } else { 0.0 };
        let tune = if self.tune.is_finite() { self.tune.clamp(0.0, MAX_TUNE) } else { 0.0 };
        let tune_key = if (0..12).contains(&self.tune_key) { self.tune_key } else { -1 };
        let tune_speed_ms = if self.tune_speed_ms.is_finite() { self.tune_speed_ms.clamp(0.0, MAX_TUNE_SPEED_MS) } else { 20.0 };
        Self { way: self.way, character: self.character, amount, shift, formant, pitch, tune, tune_key, tune_minor: self.tune_minor, tune_speed_ms, tuned: self.tuned }
    }

    /// How far of the way to the note autotune pulls (0 to 1), and how long
    /// it takes to get there, s: see [`VoiceSpec::tune`].
    pub fn tune_pull(&self) -> (f32, f32) {
        let spec = self.sanitised();
        let share = (spec.tune / TUNE_FULL_PULL).min(1.0);
        let faster = ((1.0 - spec.tune) / (1.0 - TUNE_FULL_PULL)).clamp(0.0, 1.0);
        (share, spec.tune_speed_ms / 1000.0 * faster * faster)
    }

    /// How much harder than landing on the notes autotune is, 0 to 1.
    pub fn tune_hardness(&self) -> f32 {
        (self.sanitised().tune - 1.0).clamp(0.0, 1.0)
    }

    /// The notes autotune pulls to: a bit for each of the twelve, C first.
    pub fn tune_notes(&self) -> u16 {
        let spec = self.sanitised();
        // How far past 2 the strength is: 0 the key's notes, then the
        // pentatonic, the chord, the root and fifth.
        let stage = TUNE_STEPS.iter().filter(|from| spec.tune >= **from).count();
        let steps: &[u32] = match (spec.tune_key >= 0, spec.tune_minor, stage) {
            // No key: every note, then even steps of two, three, four
            // semitones.
            (false, _, 0) => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            (false, _, 1) => &[0, 2, 4, 6, 8, 10],
            (false, _, 2) => &[0, 3, 6, 9],
            (false, _, _) => &[0, 4, 8],
            (true, false, 0) => &[0, 2, 4, 5, 7, 9, 11],
            (true, true, 0) => &[0, 2, 3, 5, 7, 8, 10],
            (true, false, 1) => &[0, 2, 4, 7, 9],
            (true, true, 1) => &[0, 3, 5, 7, 10],
            (true, false, 2) => &[0, 4, 7],
            (true, true, 2) => &[0, 3, 7],
            (true, _, _) => &[0, 7],
        };
        let root = spec.tune_key.max(0) as u32;
        steps.iter().fold(0u16, |notes, step| notes | 1 << ((root + step) % 12))
    }

    /// Whether plain pitch is moved.
    fn pitched(&self) -> bool {
        self.way == VoiceWay::Shift && self.sanitised().pitch != 0.0
    }

    /// Whether the voice itself is reworked (pitch, formants, one note):
    /// that holds it back by the reworking's delay.
    fn reworks(&self) -> bool {
        let spec = self.sanitised();
        if spec.way == VoiceWay::Network {
            return false;
        }
        if spec.character == VoiceCharacter::NoCharacter {
            return spec.tune > 0.0;
        }
        let recipe = spec.character.recipe();
        recipe.semitones + spec.shift != 0.0 || recipe.formant * (1.0 + spec.formant) != 1.0 || recipe.monotone > 0.0 || recipe.below_level > 0.0 || spec.tune > 0.0
    }

    /// The delay, ms: the reworking's, which is a lowest voice's period and a
    /// little more, or the network's.
    pub fn latency_ms(&self) -> f32 {
        if self.way == VoiceWay::Network {
            return voice_net::LATENCY_MS;
        }
        let pitch = if self.pitched() { PITCH_WINDOW_MS / 2.0 } else { 0.0 };
        let character = if self.reworks() { super::psola::LATENCY_SECONDS * 1000.0 } else { 0.0 };
        pitch + character
    }
}

/// One equaliser filter on both channels.
#[derive(Clone, Copy)]
struct Filter {
    c: Coefficients,
    state: [[f64; 2]; CHANNELS],
}

impl Filter {
    fn new(kind: BandKind, freq: f32, gain_db: f32, q: f32, rate: u32) -> Self {
        Self { c: eq::coefficients(&Band::new(kind, freq, gain_db, q), f64::from(rate)), state: [[0.0; 2]; CHANNELS] }
    }

    #[inline]
    fn run(&mut self, channel: usize, x: f32) -> f32 {
        let c = &self.c;
        let s = &mut self.state[channel];
        let x = f64::from(x);
        let y = c[0] * x + s[0];
        s[0] = c[1] * x - c[3] * y + s[1];
        s[1] = c[2] * x - c[4] * y;
        y as f32
    }
}

/// The most filters a character's tone is made of.
const MOST_FILTERS: usize = 5;

/// The voice changed by moving it ([`VoiceWay::Shift`]).
struct Shifted {
    rate: u32,
    spec: VoiceSpec,
    recipe: Recipe,
    /// Plain pitch, before the character.
    plain: PitchUnit,
    /// The voice reworked, and the demon's second voice below it.
    reworked: Psola,
    below: Psola,
    filters: Vec<Filter>,
    /// The character the filters were made for: made again only when it
    /// changes (made again at every turn of any knob, their memory was
    /// lost each time, a click).
    filters_for: Option<VoiceCharacter>,
    /// How much of the character is heard, as it is now: a new amount is
    /// glided to over a block.
    amount_now: f32,
    ring_phase: f32,
    wobble_phase: f32,
    /// The short echo's memory and where it is.
    echo: [Vec<f32>; CHANNELS],
    echo_at: usize,
    /// The voice as it was, held back as long as the reworked one, for
    /// "Amount" to mix with in step.
    dry: [Vec<f32>; CHANNELS],
    dry_at: usize,
    /// Room for the reworked voices, so that nothing is asked for while sound flows.
    moved: Vec<f32>,
    lower: Vec<f32>,
    /// Which parts ran last time: one woken again is cleared first, or it
    /// would give out the voice it held from before.
    awake: [bool; 3],
}

impl Shifted {
    fn new(rate: u32) -> Self {
        let reworked = Psola::new(rate);
        let plain = PitchUnit::new(rate);
        let mut widest = plain;
        widest.apply(&Effect::Pitch(PitchSpec { semitones: 1.0, mix: 1.0, window_ms: PITCH_WINDOW_MS }));
        // Room for the longest the voice can be held back: both together.
        let delay = reworked.latency() + widest.latency() + 1;
        let mut unit = Self {
            rate,
            spec: VoiceSpec { amount: f32::NAN, ..VoiceSpec::default() },
            recipe: VoiceCharacter::Woman.recipe(),
            below: Psola::new(rate),
            plain: widest,
            reworked,
            filters: Vec::with_capacity(MOST_FILTERS),
            filters_for: None,
            amount_now: f32::NAN,
            ring_phase: 0.0,
            wobble_phase: 0.0,
            echo: [vec![0.0; (rate / 20) as usize + 2], vec![0.0; (rate / 20) as usize + 2]],
            echo_at: 0,
            dry: [vec![0.0; delay.max(1)], vec![0.0; delay.max(1)]],
            dry_at: 0,
            moved: Vec::with_capacity(rate as usize / 5 * CHANNELS),
            lower: Vec::with_capacity(rate as usize / 5 * CHANNELS),
            awake: [false; 3],
        };
        unit.configure(&VoiceSpec::default());
        unit
    }

    fn configure(&mut self, spec: &VoiceSpec) {
        self.spec = *spec;
        let spec = spec.sanitised();
        let recipe = spec.character.recipe();
        // "Amount" is how far the voice goes (see `VoiceSpec::amount`); at
        // 1 every number here is the character's own.
        let amount = spec.amount;
        // Without a character what was set by hand for one has no say:
        // nothing in the window shows it.
        let (shift, by_hand) = if spec.character == VoiceCharacter::NoCharacter { (0.0, 0.0) } else { (spec.shift, spec.formant) };
        let pitch = 2f32.powf((recipe.semitones + shift) * amount / 12.0);
        let formant = (recipe.formant * (1.0 + by_hand)).powf(amount);
        self.reworked.set(pitch, formant, recipe.monotone);
        self.reworked.hold_note(amount);
        self.reworked.shape(recipe.evening * amount, recipe.interpolate, recipe.floor, recipe.floor_strength * amount, recipe.hold);
        self.below.set(pitch * 2f32.powf(-recipe.below / 12.0), formant * 0.9, 0.0);
        let notes = if spec.tune > 0.0 { spec.tune_notes() } else { 0 };
        let (share, speed) = spec.tune_pull();
        let share = share * amount;
        self.reworked.tune(share, notes, speed);
        self.below.tune(share, notes, speed);
        let hardness = spec.tune_hardness();
        self.reworked.tune_hardness(hardness);
        self.below.tune_hardness(hardness);
        if self.filters_for != Some(spec.character) {
            spec.character.filters(self.rate, &mut self.filters);
            self.filters_for = Some(spec.character);
        }
        self.recipe = recipe;
        self.plain.apply(&Effect::Pitch(PitchSpec { semitones: spec.pitch * amount, mix: 1.0, window_ms: PITCH_WINDOW_MS }));
    }

    /// Frames the voice is held back by: plain pitch's and the character's.
    fn delay(&self) -> usize {
        let pitch = if self.spec.pitched() { self.plain.latency() } else { 0 };
        let character = if self.spec.reworks() { self.reworked.latency() } else { 0 };
        pitch + character
    }

    /// Begin again from silence, with the amount set there at once.
    fn start(&mut self) {
        self.clear();
        self.amount_now = f32::NAN;
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let spec = self.spec.sanitised();
        let reworks = spec.reworks();
        let delay = self.delay();
        let recipe = &self.recipe;
        self.moved.clear();
        self.moved.extend_from_slice(stereo);
        let pitched = spec.pitched();
        let layered = recipe.below_level > 0.0;
        if pitched && !self.awake[0] {
            self.plain.clear();
        }
        if layered && !self.awake[1] {
            self.below.clear();
        }
        if reworks && !self.awake[2] {
            self.reworked.clear();
        }
        self.awake = [pitched, layered, reworks];
        // Plain pitch first, then the character on what it made.
        if pitched {
            self.plain.run(&mut self.moved);
        }
        if layered {
            self.lower.clear();
            self.lower.extend_from_slice(&self.moved);
            self.below.run(&mut self.lower);
        }
        if reworks {
            self.reworked.run(&mut self.moved);
        }
        let rate = self.rate as f32;
        let echo_len = self.echo[0].len();
        let echo_back = ((recipe.echo * rate) as usize).clamp(1, echo_len - 1);
        let dry_len = self.dry[0].len();
        let frames = (stereo.len() / CHANNELS).max(1);
        let asked = spec.amount;
        if !self.amount_now.is_finite() {
            self.amount_now = asked;
        }
        let amount_step = (asked - self.amount_now) / frames as f32;
        // At no amount the voice passes as it was, held back; coming from
        // or going to it, the two are crossed over a block (the voice moved
        // by nothing yet is all but the voice as it was).
        let (from_dry, to_dry) = (self.amount_now <= 0.0, asked <= 0.0);
        for (index, frame) in stereo.chunks_exact_mut(CHANNELS).enumerate() {
            let amount = self.amount_now + amount_step * (index + 1) as f32;
            let along = (index + 1) as f32 / frames as f32;
            let changed = match (from_dry, to_dry) {
                (true, true) => 0.0,
                (true, false) => along,
                (false, true) => 1.0 - along,
                (false, false) => 1.0,
            };
            let ring = (std::f32::consts::TAU * self.ring_phase).sin();
            let wobble = 1.0 - recipe.wobble_depth * (0.5 + 0.5 * (std::f32::consts::TAU * self.wobble_phase).sin());
            for (channel, sample) in frame.iter_mut().enumerate() {
                // The voice as it was, held back with the reworked one.
                let dry = if delay > 0 {
                    let line = &mut self.dry[channel];
                    line[self.dry_at] = *sample;
                    line[(self.dry_at + dry_len - delay) % dry_len]
                } else {
                    *sample
                };
                // The voice moved, before the character's tone: what less
                // than the whole amount leaves more of.
                let moved = self.moved[index * CHANNELS + channel];
                let mut wet = moved;
                if layered {
                    wet = 0.8 * wet + recipe.below_level * self.lower[index * CHANNELS + channel];
                }
                if recipe.ring_mix > 0.0 {
                    wet = wet * (1.0 - recipe.ring_mix) + wet * ring * recipe.ring_mix;
                }
                if recipe.echo_gain > 0.0 {
                    let line = &mut self.echo[channel];
                    let back = line[(self.echo_at + echo_len - echo_back) % echo_len];
                    let out = wet + recipe.echo_gain * back;
                    line[self.echo_at] = out * 0.5;
                    wet = out;
                }
                for filter in &mut self.filters {
                    wet = filter.run(channel, wet);
                }
                if recipe.drive > 1.0 {
                    wet = (wet * recipe.drive).tanh() / recipe.drive.tanh();
                }
                wet *= wobble * recipe.makeup;
                *sample = dry * (1.0 - changed) + (moved * (1.0 - amount) + wet * amount) * changed;
            }
            self.dry_at = (self.dry_at + 1) % dry_len;
            self.echo_at = (self.echo_at + 1) % echo_len;
            self.ring_phase = (self.ring_phase + recipe.ring_hz / rate).fract();
            self.wobble_phase = (self.wobble_phase + recipe.wobble_hz / rate).fract();
        }
        self.amount_now = asked;
    }

    fn clear(&mut self) {
        self.plain.clear();
        self.reworked.clear();
        self.below.clear();
        self.awake = [false; 3];
        for filter in &mut self.filters {
            filter.state = [[0.0; 2]; CHANNELS];
        }
        for line in self.echo.iter_mut().chain(self.dry.iter_mut()) {
            line.fill(0.0);
        }
    }
}

/// How long the sound takes to go over from one way to the other.
const CROSS_SECONDS: f32 = 0.02;

/// The voice changer: either way, and the going over from one to the other.
///
/// The two hold the voice back by different times, and each begins with
/// nothing. So the way left plays on until the other has something to say,
/// and only then the sound crosses over: no hole and no click.
pub(crate) struct VoiceUnit {
    spec: VoiceSpec,
    shifted: Shifted,
    network: NetVoice,
    /// Frames until the crossing begins, and until it ends (none left of
    /// either: only the way asked for runs), and how long one is.
    waiting: usize,
    crossing: usize,
    cross: usize,
    /// The way being left, while they cross.
    left: Vec<f32>,
    /// Whether any sound went through: before that there is nothing to
    /// cross over from.
    ran: bool,
}

impl VoiceUnit {
    pub(crate) fn new(rate: u32) -> Self {
        let rate = rate.max(8000);
        Self {
            spec: VoiceSpec::default(),
            shifted: Shifted::new(rate),
            network: NetVoice::new(rate),
            waiting: 0,
            crossing: 0,
            cross: ((rate as f32 * CROSS_SECONDS) as usize).max(1),
            left: Vec::with_capacity(rate as usize / 5 * CHANNELS),
            ran: false,
        }
    }

    /// Go over to the way in `self.spec` from the other one.
    fn turn(&mut self) {
        if !self.ran {
            return;
        }
        if self.waiting > 0 {
            // Turned back before the other was heard at all.
            (self.waiting, self.crossing) = (0, 0);
        } else if self.crossing > 0 {
            // Turned back halfway: from where it is.
            self.crossing = self.cross - self.crossing;
        } else {
            match self.spec.way {
                VoiceWay::Shift => self.shifted.start(),
                VoiceWay::Network => self.network.clear(),
            }
            self.waiting = self.latency();
            self.crossing = self.cross;
        }
    }

    fn run_way(&mut self, way: VoiceWay, stereo: &mut [f32]) {
        match way {
            VoiceWay::Shift => self.shifted.run(stereo),
            VoiceWay::Network => self.network.run(stereo),
        }
    }
}

impl Processor for VoiceUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Voice(spec) = effect
            && *spec != self.spec
        {
            let turned = spec.way != self.spec.way;
            self.spec = *spec;
            // With the network on, the knobs of the other way wait: it may
            // still be heard, on its way out.
            if spec.way == VoiceWay::Shift {
                self.shifted.configure(spec);
            }
            if turned {
                self.turn();
            }
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        self.ran = true;
        if self.crossing == 0 {
            return self.run_way(self.spec.way, stereo);
        }
        let leaving = match self.spec.way {
            VoiceWay::Shift => VoiceWay::Network,
            VoiceWay::Network => VoiceWay::Shift,
        };
        let mut left = std::mem::take(&mut self.left);
        left.clear();
        left.extend_from_slice(stereo);
        self.run_way(leaving, &mut left);
        self.run_way(self.spec.way, stereo);
        for (frame, left) in stereo.chunks_exact_mut(CHANNELS).zip(left.chunks_exact(CHANNELS)) {
            if self.waiting > 0 {
                self.waiting -= 1;
                frame.copy_from_slice(left);
                continue;
            }
            self.crossing = self.crossing.saturating_sub(1);
            // The two are different sounds: their powers add up to one.
            let along = std::f32::consts::FRAC_PI_2 * (1.0 - self.crossing as f32 / self.cross as f32);
            let (come, go) = along.sin_cos();
            for (value, left) in frame.iter_mut().zip(left) {
                *value = *value * come + left * go;
            }
        }
        self.left = left;
    }

    fn clear(&mut self) {
        self.shifted.clear();
        self.network.clear();
        (self.waiting, self.crossing) = (0, 0);
    }

    fn latency(&self) -> usize {
        match self.spec.way {
            VoiceWay::Shift => self.shifted.delay(),
            VoiceWay::Network => self.network.latency(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autotune_at_full_strength_lands_on_the_notes_and_a_third_pulls_softly() {
        // Full strength was a pull all the way in 20 ms: a vibrato voice kept
        // half its swing, a gentle touch. Now that is about a third, and full
        // strength lands on the notes at once, whatever the speed.
        use super::super::psola::tests::{off_the_notes, sung_line};
        let rate = 48_000;
        let input = sung_line(rate);
        let off = |tune: f32| {
            let mut unit = VoiceUnit::new(rate);
            unit.apply(&Effect::Voice(VoiceSpec { tune, ..VoiceSpec::default() }));
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            off_the_notes(&audio.iter().step_by(CHANNELS).copied().collect::<Vec<_>>(), rate)
        };
        let (full, third, sixth) = (off(1.0), off(TUNE_FULL_PULL), off(TUNE_FULL_PULL / 2.0));
        assert!(full < 2.0, "full strength: {full:.1} cents off");
        assert!(third > 8.0 && third < 18.0, "a third: {third:.1} cents off");
        assert!(sixth > third && sixth < 28.0, "a sixth: {sixth:.1} cents off");
        let (share, speed) = VoiceSpec { tune: 0.65, ..VoiceSpec::default() }.tune_pull();
        assert_eq!(share, 1.0);
        assert!((speed - 0.005).abs() < 1e-4, "{speed}");
    }

    #[test]
    fn past_two_hundred_percent_the_steps_grow() {
        // C major: every note of the key up to 250%, then its pentatonic,
        // its chord, and at 500% the root and fifth alone; with no key,
        // even steps of one, two, three and four semitones.
        let notes = |tune: f32, tune_key: i32| {
            let spec = VoiceSpec { tune, tune_key, ..VoiceSpec::default() };
            (0..12).filter(|n| spec.tune_notes() & (1 << n) != 0).collect::<Vec<u32>>()
        };
        assert_eq!(notes(2.0, 0), [0, 2, 4, 5, 7, 9, 11]);
        assert_eq!(notes(3.0, 0), [0, 2, 4, 7, 9]);
        assert_eq!(notes(4.0, 0), [0, 4, 7]);
        assert_eq!(notes(5.0, 0), [0, 7]);
        assert_eq!(notes(5.0, 2), [2, 9]);
        assert_eq!(notes(2.0, -1).len(), 12);
        assert_eq!(notes(3.0, -1), [0, 2, 4, 6, 8, 10]);
        assert_eq!(notes(5.0, -1), [0, 4, 8]);
        assert_eq!(VoiceSpec { tune: 9.0, ..VoiceSpec::default() }.sanitised().tune, MAX_TUNE);
    }

    #[test]
    fn a_part_woken_again_starts_from_silence_not_from_old_sound() {
        // Plain pitch, the reworking and the second voice each run only while
        // asked for; a knob turned back to zero and away again must not wake
        // one up with the voice it held from before.
        let rate = 48_000;
        let input = voice(rate, 0.5);
        for (first, between) in [
            (VoiceSpec { pitch: 7.0, ..VoiceSpec::default() }, VoiceSpec::default()),
            (VoiceSpec { character: VoiceCharacter::Own, shift: 5.0, ..VoiceSpec::default() }, VoiceSpec { character: VoiceCharacter::Own, ..VoiceSpec::default() }),
            (VoiceSpec { character: VoiceCharacter::Anonymous, ..VoiceSpec::default() }, VoiceSpec { character: VoiceCharacter::Own, ..VoiceSpec::default() }),
        ] {
            let mut unit = VoiceUnit::new(rate);
            unit.apply(&Effect::Voice(first));
            let mut audio = input.clone();
            unit.run(&mut audio);
            unit.apply(&Effect::Voice(between));
            let mut quiet = vec![0.0f32; rate as usize / 2 * CHANNELS];
            unit.run(&mut quiet);
            unit.apply(&Effect::Voice(first));
            let mut after = vec![0.0f32; rate as usize / 2 * CHANNELS];
            unit.run(&mut after);
            let loudest = after.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(loudest < 1e-4, "{first:?}: woke with old sound, {loudest:.3}");
        }
    }

    /// A voice-like sound: a buzz at 140 Hz with its overtones.
    fn voice(rate: u32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let value: f32 = (1..30).map(|h| 0.3 / h as f32 * (std::f32::consts::TAU * 140.0 * h as f32 * t).sin()).sum();
                [value, value]
            })
            .collect()
    }

    #[test]
    fn every_character_changes_the_voice_and_keeps_it_sound() {
        let rate = 48_000;
        let input = voice(rate, 1.0);
        let power = |audio: &[f32]| audio[rate as usize / 5 * CHANNELS..].iter().map(|v| v * v).sum::<f32>();
        for character in VoiceCharacter::ALL {
            let mut unit = VoiceUnit::new(rate);
            // "Own" changes only what is set by hand.
            let shift = if character == VoiceCharacter::Own { -5.0 } else { 0.0 };
            unit.apply(&Effect::Voice(VoiceSpec { character, shift, ..VoiceSpec::default() }));
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            assert!(audio.iter().all(|v| v.is_finite() && v.abs() < 4.0), "{character:?} went wild");
            let difference: f32 = audio.iter().zip(&input).map(|(a, b)| (a - b).powi(2)).sum();
            assert!(difference > 0.01 * power(&input), "{character:?} did nothing");
            let change = 10.0 * (power(&audio) / power(&input)).log10();
            assert!(change.abs() < 9.0, "{character:?} changed the level by {change:.1} dB");
        }
    }

    #[test]
    fn plain_pitch_alone_and_with_a_character_holds_the_voice_in_step() {
        let rate = 48_000;
        let input = voice(rate, 0.6);
        for character in [VoiceCharacter::NoCharacter, VoiceCharacter::Radio, VoiceCharacter::Woman] {
            let mut unit = VoiceUnit::new(rate);
            unit.apply(&Effect::Voice(VoiceSpec { character, pitch: -5.0, amount: 0.0, ..VoiceSpec::default() }));
            let delay = unit.latency();
            assert!(delay > 0, "{character:?}");
            let mut audio = input.clone();
            unit.run(&mut audio);
            let worst = (0..input.len() / CHANNELS - delay).map(|n| (audio[(n + delay) * CHANNELS] - input[n * CHANNELS]).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-6, "{character:?}: the voice as it was is not held back by {delay}");
        }
    }

    /// The pitch of the voice in the middle of `audio`, Hz.
    fn pitch_of(audio: &[f32], rate: u32) -> f32 {
        let mono: Vec<f32> = audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect();
        let part = &mono[mono.len() / 2..mono.len() / 2 + rate as usize / 5];
        let score = |lag: usize| -> f32 {
            let (mut c, mut a, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for i in lag..part.len() {
                c += part[i] * part[i - lag];
                a += part[i] * part[i];
                b += part[i - lag] * part[i - lag];
            }
            c / (a * b).sqrt().max(1e-12)
        };
        let scores: Vec<(usize, f32)> = ((rate as usize / 600)..(rate as usize / 60)).map(|lag| (lag, score(lag))).collect();
        let best = scores.iter().map(|(_, s)| *s).fold(0.0f32, f32::max);
        rate as f32 / scores.iter().find(|(_, s)| *s >= 0.97 * best).unwrap().0 as f32
    }

    /// How strong a tone of `hz` is in the second half of `audio`.
    fn tone_in(audio: &[f32], rate: u32, hz: f32) -> f32 {
        let mono: Vec<f32> = audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect();
        let part = &mono[mono.len() / 2..];
        let (mut sin, mut cos) = (0.0f64, 0.0f64);
        for (n, v) in part.iter().enumerate() {
            let phase = std::f64::consts::TAU * f64::from(hz) * n as f64 / f64::from(rate);
            sin += f64::from(*v) * phase.sin();
            cos += f64::from(*v) * phase.cos();
        }
        (2.0 * (sin * sin + cos * cos).sqrt() / part.len() as f64) as f32
    }

    #[test]
    fn less_amount_moves_the_voice_less_and_mixes_none_of_it_in() {
        // A man's voice is five semitones down; at half the amount, two and
        // a half, and at nine tenths nothing of the voice as it was is left
        // under it. (Mixed in, as "Amount" was, the speaker's own voice was
        // heard behind the changed one: a tenth of it, 19 dB under.)
        let rate = 48_000;
        let input = voice(rate, 2.0);
        let run = |amount: f32| {
            let mut unit = VoiceUnit::new(rate);
            unit.apply(&Effect::Voice(VoiceSpec { character: VoiceCharacter::Man, amount, ..VoiceSpec::default() }));
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            audio
        };
        let semitones = |audio: &[f32]| 12.0 * (pitch_of(audio, rate) / 140.0).log2();
        let (whole, half) = (semitones(&run(1.0)), semitones(&run(0.5)));
        assert!((whole + 5.0).abs() < 0.3, "the whole of it moved the voice by {whole:.2} semitones");
        assert!((half + 2.5).abs() < 0.3, "half of it moved the voice by {half:.2} semitones");
        let most = run(0.9);
        let (own, was) = (tone_in(&most, rate, 140.0), tone_in(&input, rate, 140.0));
        println!("the voice's own note under the changed one: {:.1} dB", 20.0 * (own / was).log10());
        assert!(own < was * 0.01, "the voice as it was is heard under the changed one: {own} of {was}");
    }

    #[test]
    fn a_robot_at_half_the_amount_keeps_half_its_tune() {
        // A robot's one note (100 Hz) held half of the way: a voice at 140 Hz
        // comes out between the two, evenly by pitch.
        let rate = 48_000;
        let mut unit = VoiceUnit::new(rate);
        unit.apply(&Effect::Voice(VoiceSpec { character: VoiceCharacter::Robot, amount: 0.5, ..VoiceSpec::default() }));
        let mut audio = voice(rate, 2.0);
        for block in audio.chunks_mut(480 * CHANNELS) {
            unit.run(block);
        }
        let heard = pitch_of(&audio, rate);
        let between = (100.0f32 * 140.0).sqrt();
        assert!((heard / between - 1.0).abs() < 0.03, "{heard:.1} Hz, between the note and the voice is {between:.1}");
    }

    #[test]
    fn a_setting_saved_with_the_model_voice_opens_with_no_character() {
        // The "model" character was a trial and was taken out: what was
        // saved with it (its own knobs too) still opens, as no character.
        let saved = r#"{"character":"model","amount":1.0,"shift":2.0,"formant":0.0,"pitch":0.0,"tune":0.0,"tune_key":-1,"tune_minor":false,"tune_speed_ms":20.0,"air":1.0,"tilt":0.0,"pin_hz":150.0,"melody":0.33}"#;
        let spec: VoiceSpec = serde_json::from_str(saved).expect("the setting opens");
        assert_eq!(spec.character, VoiceCharacter::NoCharacter);
        assert_eq!(serde_json::to_value(spec).unwrap()["character"], "no_character");
    }

    #[test]
    fn a_character_taken_off_leaves_nothing_of_its_knobs_in_autotune() {
        // Versions up to 1.0.5 kept the pitch and the timbre set for a
        // character when it was taken off, and autotune then sang with them.
        let rate = 48_000;
        let sung = |shift: f32, formant: f32| {
            let mut unit = VoiceUnit::new(rate);
            unit.apply(&Effect::Voice(VoiceSpec { shift, formant, tune: 1.0, ..VoiceSpec::default() }));
            let mut audio = voice(rate, 1.0);
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            audio
        };
        assert!(sung(-4.0, -0.06) == sung(0.0, 0.0));
    }

    #[test]
    fn at_no_amount_the_voice_passes_as_it_was_only_held_back() {
        let rate = 48_000;
        let input = voice(rate, 0.5);
        let mut unit = VoiceUnit::new(rate);
        unit.apply(&Effect::Voice(VoiceSpec { character: VoiceCharacter::Woman, amount: 0.0, ..VoiceSpec::default() }));
        let delay = unit.latency();
        let mut audio = input.clone();
        unit.run(&mut audio);
        let worst = (0..input.len() / CHANNELS - delay).map(|n| (audio[(n + delay) * CHANNELS] - input[n * CHANNELS]).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-6, "differs by {worst}");
        // A character that reworks nothing (a radio) adds no delay.
        let mut radio = VoiceUnit::new(rate);
        radio.apply(&Effect::Voice(VoiceSpec { character: VoiceCharacter::Radio, ..VoiceSpec::default() }));
        assert_eq!(radio.latency(), 0);
    }

    #[test]
    fn a_setting_saved_before_there_were_two_ways_opens_as_the_one_there_was() {
        let saved = r#"{"character":"woman","amount":0.8,"shift":2.0,"formant":0.1,"pitch":0.0,"tune":0.0,"tune_key":-1,"tune_minor":false,"tune_speed_ms":20.0}"#;
        let spec: VoiceSpec = serde_json::from_str(saved).expect("the setting opens");
        assert_eq!(spec, VoiceSpec { character: VoiceCharacter::Woman, amount: 0.8, shift: 2.0, formant: 0.1, ..VoiceSpec::default() });
        assert_eq!(spec.way, VoiceWay::Shift);
        // The network keeps the other way's knobs, and they hold nothing back.
        let spec = VoiceSpec { way: VoiceWay::Network, pitch: 3.0, ..spec };
        assert_eq!(serde_json::to_value(spec).unwrap()["way"], "network");
        assert_eq!(serde_json::from_value::<VoiceSpec>(serde_json::to_value(spec).unwrap()).unwrap(), spec);
        assert_eq!(spec.sanitised(), spec);
        assert_eq!(spec.latency_ms(), voice_net::LATENCY_MS);
        assert_eq!(VoiceSpec { way: VoiceWay::Shift, ..spec }.latency_ms(), 20.0 + super::super::psola::LATENCY_SECONDS * 1000.0);
    }

    /// The largest step from one sample to the next.
    fn steepest(audio: &[f32]) -> f32 {
        audio.chunks_exact(CHANNELS).map(|frame| frame[0]).collect::<Vec<_>>().windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn going_over_to_the_network_and_back_neither_clicks_nor_leaves_a_hole() {
        voice_net::warm();
        let rate = 48_000;
        let input = voice(rate, 4.0);
        let man = VoiceSpec { character: VoiceCharacter::Man, ..VoiceSpec::default() };
        let network = VoiceSpec { way: VoiceWay::Network, ..man };
        let play = |spec: &dyn Fn(usize) -> VoiceSpec, block: usize| {
            let mut unit = VoiceUnit::new(rate);
            let mut audio = input.clone();
            for (n, block) in audio.chunks_mut(block * CHANNELS).enumerate() {
                unit.apply(&Effect::Voice(spec(n)));
                unit.run(block);
            }
            audio
        };
        let level = |audio: &[f32]| (audio.iter().map(|v| v * v).sum::<f32>() / audio.len() as f32).sqrt();
        let (shifted, made) = (play(&|_| man, 480), play(&|_| network, 480));
        let at = |seconds: f32| (seconds * rate as f32) as usize * CHANNELS;
        // The steepest either gets on its own, once settled.
        let settled = steepest(&shifted[at(1.0)..]).max(steepest(&made[at(1.0)..]));
        for block in [480, 97] {
            let blocks = |seconds: f32| (seconds * rate as f32) as usize / block;
            // Over at 1 s and back at 2 s; at 3 s over and at once back, at
            // different places of the going over.
            for turned_back in [0.005f32, 0.02, 0.03] {
                let both = play(
                    &|n| if (blocks(1.0)..blocks(2.0)).contains(&n) || (blocks(3.0)..blocks(3.0 + turned_back)).contains(&n) { network } else { man },
                    block,
                );
                for turn in [1.0f32, 2.0, 3.0] {
                    let part = &both[at(turn - 0.01)..at(turn + 0.12)];
                    assert!(steepest(part) < settled * 1.5, "blocks of {block}, at {turn} s: a step of {} where {settled} is usual", steepest(part));
                    let quietest = part.chunks(at(0.01)).filter(|part| part.len() == at(0.01)).map(&level).fold(f32::MAX, f32::min);
                    let usual = shifted[at(1.0)..].chunks(at(0.01)).chain(made[at(1.0)..].chunks(at(0.01))).map(&level).fold(f32::MAX, f32::min);
                    assert!(quietest > usual * 0.4, "blocks of {block}, at {turn} s: a hole, {quietest} where the quietest is {usual}");
                }
            }
        }
    }

    #[test]
    fn the_network_has_nothing_of_the_voice_as_it_was_and_no_use_for_the_knobs() {
        // One note, 140 Hz: the voice made anew is an octave up, and the
        // speaker's own note is not under it. The other way's knobs change
        // nothing, not a bit of it.
        voice_net::warm();
        let rate = 48_000;
        let input = voice(rate, 3.0);
        let run = |spec: VoiceSpec| {
            let mut unit = VoiceUnit::new(rate);
            unit.apply(&Effect::Voice(spec));
            let mut audio = input.clone();
            for block in audio.chunks_mut(480 * CHANNELS) {
                unit.run(block);
            }
            assert_eq!(unit.latency(), unit.network.latency());
            audio
        };
        let network = VoiceSpec { way: VoiceWay::Network, ..VoiceSpec::default() };
        let made = run(network);
        let knobs = VoiceSpec { character: VoiceCharacter::Robot, amount: 0.3, shift: 4.0, formant: 0.2, pitch: -7.0, tune: 2.0, ..network };
        assert!(run(knobs) == made);
        let (own, was, note) = (tone_in(&made, rate, 140.0), tone_in(&input, rate, 140.0), pitch_of(&made, rate));
        assert!((note / 280.0 - 1.0).abs() < 0.05, "the voice made anew is at {note:.0} Hz");
        assert!(own < was * 0.01, "the voice as it was is heard under the one made: {own} of {was}");
    }
}
