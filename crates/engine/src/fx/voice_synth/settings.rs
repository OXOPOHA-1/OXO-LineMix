use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceSynthMode {
    Vocoder,
    /// The synth the voice plays: the first thing most people want.
    #[default]
    Follower,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VocoderCarrier {
    #[default]
    VoicePitch,
    Chord,
    Noise,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynthWave {
    #[default]
    Saw,
    Square,
    Triangle,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VocoderKnobs {
    pub carrier: VocoderCarrier,
    pub octave: f32,
    pub layer: f32,
    /// The held chord is rooted in the octave starting at C3.
    pub root: f32,
    pub minor: bool,
    pub sharpness: f32,
    pub consonants: f32,
    pub brightness: f32,
    pub mix: f32,
    /// The carrier overdriven, 0 to 1: a talking bass that growls.
    pub drive: f32,
}

impl Default for VocoderKnobs {
    fn default() -> Self {
        Self {
            carrier: VocoderCarrier::VoicePitch,
            octave: 0.0,
            layer: 0.0,
            root: 0.0,
            minor: false,
            sharpness: 0.48,
            consonants: 0.8,
            brightness: 0.55,
            mix: 1.0,
            drive: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FollowerKnobs {
    pub wave: SynthWave,
    pub octave: f32,
    pub snap: bool,
    pub glide_ms: f32,
    pub detune_cents: f32,
    pub sub: f32,
    pub cutoff_hz: f32,
    pub resonance: f32,
    pub envelope: f32,
    pub mix: f32,
    /// How many saws sound, 1 to 7, spread over the detune (2: the pair the
    /// lead and bass were made with; 7: a supersaw).
    pub voices: f32,
    /// A saw an octave up, 0 to 1 (an organ's brightness).
    pub layer: f32,
    /// The wobble: the filter swept down and up this many times a second (0:
    /// none), this deep, 0 to 1 (a dubstep bass).
    pub wobble_hz: f32,
    pub wobble: f32,
    /// Overdrive after the filter, 0 to 1 (a growl).
    pub drive: f32,
    /// How quickly the synth sounds and dies away after the voice, ms (a pad
    /// swells in and lingers).
    pub attack_ms: f32,
    pub release_ms: f32,
    /// Where the notes come from: the sound coming in (a voice, a guitar,
    /// anything with a pitch), or a MIDI keyboard.
    pub source: NoteSource,
    /// What speeds the wobble up and slows it down as the voice goes.
    pub wobble_follow: WobbleFollow,
}

/// Where the synth's notes come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteSource {
    #[default]
    Sound,
    Midi,
}

/// What the wobble's speed follows: nothing (it runs as set), how loud the
/// voice is, or how high.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WobbleFollow {
    #[default]
    Off,
    Loudness,
    Pitch,
}

impl Default for FollowerKnobs {
    fn default() -> Self {
        Self {
            wave: SynthWave::Saw,
            octave: 0.0,
            snap: false,
            // A lead after the usual analogue patch: two saws some 8 cents
            // apart, a glide long enough to carry the voice between its
            // notes (a short one followed every wobble of the voice, a
            // warble), the filter opening as the voice gets louder.
            glide_ms: 60.0,
            detune_cents: 8.0,
            sub: 0.12,
            cutoff_hz: 1800.0,
            resonance: 0.28,
            envelope: 0.65,
            mix: 1.0,
            voices: 2.0,
            layer: 0.0,
            wobble_hz: 0.0,
            wobble: 0.0,
            drive: 0.0,
            attack_ms: 8.0,
            release_ms: 12.0,
            source: NoteSource::Sound,
            wobble_follow: WobbleFollow::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSynthSpec {
    pub mode: VoiceSynthMode,
    pub vocoder: VocoderKnobs,
    pub follower: FollowerKnobs,
}

impl VoiceSynthSpec {
    pub const OCTAVE: (f32, f32) = (-2.0, 2.0);
    pub const UNIT: (f32, f32) = (0.0, 1.0);
    pub const GLIDE_MS: (f32, f32) = (0.0, 250.0);
    pub const DETUNE_CENTS: (f32, f32) = (0.0, 30.0);
    pub const CUTOFF_HZ: (f32, f32) = (60.0, 12000.0);
    pub const VOICES: (f32, f32) = (1.0, 7.0);
    pub const WOBBLE_HZ: (f32, f32) = (0.0, 16.0);
    pub const ATTACK_MS: (f32, f32) = (1.0, 1000.0);
    pub const RELEASE_MS: (f32, f32) = (5.0, 2000.0);

    pub fn sanitised(mut self) -> Self {
        let within = |v: f32, (lo, hi): (f32, f32), default: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { default }
        };
        let (v, d) = (&mut self.vocoder, VocoderKnobs::default());
        v.octave = within(v.octave, Self::OCTAVE, d.octave).round();
        v.layer = within(v.layer, Self::UNIT, d.layer);
        v.root = within(v.root, (0.0, 11.0), d.root).round();
        v.sharpness = within(v.sharpness, Self::UNIT, d.sharpness);
        v.consonants = within(v.consonants, Self::UNIT, d.consonants);
        v.brightness = within(v.brightness, Self::UNIT, d.brightness);
        v.mix = within(v.mix, Self::UNIT, d.mix);
        v.drive = within(v.drive, Self::UNIT, d.drive);
        let (f, d) = (&mut self.follower, FollowerKnobs::default());
        f.octave = within(f.octave, Self::OCTAVE, d.octave).round();
        f.glide_ms = within(f.glide_ms, Self::GLIDE_MS, d.glide_ms);
        f.detune_cents = within(f.detune_cents, Self::DETUNE_CENTS, d.detune_cents);
        f.sub = within(f.sub, Self::UNIT, d.sub);
        f.cutoff_hz = within(f.cutoff_hz, Self::CUTOFF_HZ, d.cutoff_hz);
        f.resonance = within(f.resonance, Self::UNIT, d.resonance);
        f.envelope = within(f.envelope, Self::UNIT, d.envelope);
        f.mix = within(f.mix, Self::UNIT, d.mix);
        f.voices = within(f.voices, Self::VOICES, d.voices);
        f.layer = within(f.layer, Self::UNIT, d.layer);
        f.wobble_hz = within(f.wobble_hz, Self::WOBBLE_HZ, d.wobble_hz);
        f.wobble = within(f.wobble, Self::UNIT, d.wobble);
        f.drive = within(f.drive, Self::UNIT, d.drive);
        f.attack_ms = within(f.attack_ms, Self::ATTACK_MS, d.attack_ms);
        f.release_ms = within(f.release_ms, Self::RELEASE_MS, d.release_ms);
        self
    }

    pub fn preset(&self) -> Option<VoiceSynthPreset> {
        VoiceSynthPreset::ALL.into_iter().find(|preset| {
            let mut recalled = *self;
            preset.apply_to(&mut recalled);
            recalled == *self
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceSynthPreset {
    RobotVocoder,
    ChoirOfRobots,
    WhisperVocoder,
    SynthLead,
    SynthBass,
    Supersaw,
    WobbleBass,
    Growl,
    Chiptune,
    Pad,
    Brass,
    Flute,
    SubBass,
    Organ,
    TalkingBass,
    Dubstep,
}

impl VoiceSynthPreset {
    pub const ALL: [Self; 16] = [
        Self::SynthLead,
        Self::SynthBass,
        Self::Supersaw,
        Self::WobbleBass,
        Self::Growl,
        Self::Chiptune,
        Self::Pad,
        Self::Brass,
        Self::Flute,
        Self::SubBass,
        Self::Organ,
        Self::Dubstep,
        Self::RobotVocoder,
        Self::ChoirOfRobots,
        Self::WhisperVocoder,
        Self::TalkingBass,
    ];

    /// The mode a preset is a sound of: the presets shown are those of the
    /// mode chosen (choosing one never moves to another mode).
    pub fn mode(self) -> VoiceSynthMode {
        match self {
            Self::RobotVocoder | Self::ChoirOfRobots | Self::WhisperVocoder | Self::TalkingBass => VoiceSynthMode::Vocoder,
            _ => VoiceSynthMode::Follower,
        }
    }

    pub fn spec(self) -> VoiceSynthSpec {
        let mut spec = VoiceSynthSpec::default();
        self.apply_to(&mut spec);
        spec
    }

    /// A preset recalls only its own mode so the player can return to the other sound.
    pub fn apply_to(self, spec: &mut VoiceSynthSpec) {
        // Where the notes come from is the player's, not the sound's.
        let source = spec.follower.source;
        self.apply_sound(spec);
        spec.follower.source = source;
    }

    fn apply_sound(self, spec: &mut VoiceSynthSpec) {
        match self {
            Self::TalkingBass => {
                // A bass that speaks: the carrier an octave under the voice,
                // an octave above it too, overdriven, the bands sharp; what
                // is said or growled ("yoi", "wow") shapes it.
                spec.mode = VoiceSynthMode::Vocoder;
                spec.vocoder = VocoderKnobs { octave: -1.0, layer: 0.3, sharpness: 0.7, consonants: 0.5, brightness: 0.62, drive: 0.7, ..Default::default() };
            }
            Self::RobotVocoder | Self::ChoirOfRobots | Self::WhisperVocoder => {
                spec.mode = VoiceSynthMode::Vocoder;
                spec.vocoder = VocoderKnobs {
                    carrier: match self {
                        Self::ChoirOfRobots => VocoderCarrier::Chord,
                        Self::WhisperVocoder => VocoderCarrier::Noise,
                        _ => VocoderCarrier::VoicePitch,
                    },
                    ..Default::default()
                };
            }
            Self::Supersaw | Self::WobbleBass | Self::Growl | Self::Chiptune | Self::Pad | Self::Brass | Self::Flute | Self::SubBass | Self::Organ | Self::Dubstep => {
                spec.mode = VoiceSynthMode::Follower;
                let f = FollowerKnobs::default();
                spec.follower = match self {
                    // Seven saws spread wide: the big trance lead.
                    Self::Supersaw => FollowerKnobs { snap: true, glide_ms: 40.0, detune_cents: 22.0, voices: 7.0, sub: 0.1, cutoff_hz: 4000.0, resonance: 0.15, envelope: 0.4, release_ms: 120.0, ..f },
                    // A low saw whose filter is swept three times a second,
                    // overdriven: dubstep's wobble. The filter swept from
                    // 700 Hz down three octaves, not five, and a clear
                    // sub-octave under it: the notes sung stay heard under
                    // the wobble (swept nearly shut, it was all wobble).
                    Self::WobbleBass => FollowerKnobs { octave: -1.0, snap: true, glide_ms: 30.0, voices: 3.0, sub: 0.7, cutoff_hz: 700.0, resonance: 0.45, envelope: 0.3, wobble_hz: 3.0, wobble: 0.6, drive: 0.5, ..f },
                    // A square an octave down, a fast shallow sweep, driven
                    // hard: a growl.
                    Self::Growl => FollowerKnobs { wave: SynthWave::Square, octave: -1.0, snap: true, glide_ms: 20.0, detune_cents: 12.0, sub: 0.6, cutoff_hz: 900.0, resonance: 0.6, envelope: 0.6, wobble_hz: 7.5, wobble: 0.4, drive: 0.8, ..f },
                    // One bare square, on the notes, no glide: an old games
                    // console.
                    Self::Chiptune => FollowerKnobs { wave: SynthWave::Square, snap: true, glide_ms: 0.0, detune_cents: 0.0, voices: 1.0, sub: 0.0, cutoff_hz: 12000.0, resonance: 0.0, envelope: 0.0, attack_ms: 1.0, release_ms: 30.0, ..f },
                    // Five soft saws swelling in and lingering.
                    Self::Pad => FollowerKnobs { snap: true, glide_ms: 80.0, detune_cents: 14.0, voices: 5.0, sub: 0.2, cutoff_hz: 1500.0, resonance: 0.1, envelope: 0.2, attack_ms: 250.0, release_ms: 350.0, ..f },
                    // Three saws, the filter opened by how hard the voice
                    // blows.
                    Self::Brass => FollowerKnobs { snap: true, glide_ms: 25.0, detune_cents: 10.0, voices: 3.0, sub: 0.0, cutoff_hz: 900.0, resonance: 0.2, envelope: 0.95, attack_ms: 40.0, release_ms: 150.0, ..f },
                    // A soft triangle an octave up.
                    Self::Flute => FollowerKnobs { wave: SynthWave::Triangle, octave: 1.0, snap: true, glide_ms: 50.0, detune_cents: 3.0, voices: 1.0, sub: 0.0, cutoff_hz: 5000.0, resonance: 0.05, envelope: 0.2, attack_ms: 30.0, release_ms: 100.0, ..f },
                    // Dubstep that goes with the voice: a deep wobble that
                    // runs faster the louder it is sung or said, slower as
                    // it dies away.
                    Self::Dubstep => FollowerKnobs { octave: -1.0, snap: true, glide_ms: 25.0, detune_cents: 14.0, voices: 3.0, sub: 0.7, cutoff_hz: 1400.0, resonance: 0.55, envelope: 0.2, wobble_hz: 4.0, wobble: 0.7, wobble_follow: WobbleFollow::Loudness, drive: 0.6, ..f },
                    // A plain deep bass: a triangle an octave down over its
                    // sub-octave.
                    Self::SubBass => FollowerKnobs { wave: SynthWave::Triangle, octave: -1.0, snap: true, glide_ms: 30.0, voices: 1.0, sub: 1.0, cutoff_hz: 300.0, resonance: 0.0, envelope: 0.1, ..f },
                    // A saw with its octave above and below, open: an organ.
                    _ => FollowerKnobs { snap: true, glide_ms: 0.0, detune_cents: 4.0, voices: 1.0, sub: 0.6, layer: 0.6, cutoff_hz: 3000.0, resonance: 0.0, envelope: 0.1, attack_ms: 5.0, release_ms: 60.0, ..f },
                };
            }
            Self::SynthLead | Self::SynthBass => {
                spec.mode = VoiceSynthMode::Follower;
                spec.follower = if self == Self::SynthBass {
                    // A bass the analogue way: a saw an octave down with a
                    // sub-octave under it, a low filter that the voice's
                    // loudness opens.
                    FollowerKnobs { octave: -1.0, wave: SynthWave::Saw, sub: 0.5, cutoff_hz: 320.0, resonance: 0.25, envelope: 0.8, glide_ms: 30.0, detune_cents: 6.0, ..Default::default() }
                } else {
                    FollowerKnobs::default()
                };
            }
        }
    }
}
