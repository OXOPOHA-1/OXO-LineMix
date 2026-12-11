use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModulationMode {
    #[default]
    Chorus,
    Flanger,
    Phaser,
    Ensemble,
    Tremolo,
}

impl ModulationMode {
    pub const ALL: [Self; 5] = [Self::Chorus, Self::Flanger, Self::Phaser, Self::Ensemble, Self::Tremolo];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModulationSpec {
    pub mode: ModulationMode,
    pub chorus: ChorusKnobs,
    pub flanger: FlangerKnobs,
    pub phaser: PhaserKnobs,
    pub ensemble: EnsembleKnobs,
    pub tremolo: TremoloKnobs,
}

fn within(value: f32, range: (f32, f32), default: f32) -> f32 {
    if value.is_finite() { value.clamp(range.0, range.1) } else { default }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChorusKnobs {
    pub rate_hz: f32,
    pub depth_ms: f32,
    pub delay_ms: f32,
    pub feedback: f32,
    pub voices: f32,
    pub spread: f32,
    pub mix: f32,
}

impl Default for ChorusKnobs {
    fn default() -> Self {
        Self { rate_hz: 0.6, depth_ms: 1.5, delay_ms: 12.0, feedback: 0.1, voices: 2.0, spread: 0.5, mix: 0.28 }
    }
}

impl ChorusKnobs {
    fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            rate_hz: within(self.rate_hz, ModulationSpec::RATE, d.rate_hz),
            depth_ms: within(self.depth_ms, ModulationSpec::DEPTH_MS, d.depth_ms),
            delay_ms: within(self.delay_ms, ModulationSpec::CHORUS_DELAY, d.delay_ms),
            feedback: within(self.feedback, ModulationSpec::CHORUS_FEEDBACK, d.feedback),
            voices: within(self.voices, ModulationSpec::VOICES, d.voices).round(),
            spread: within(self.spread, ModulationSpec::UNIT, d.spread),
            mix: within(self.mix, ModulationSpec::UNIT, d.mix),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlangerKnobs {
    pub rate_hz: f32,
    pub depth_ms: f32,
    pub delay_ms: f32,
    pub feedback: f32,
    pub spread: f32,
    pub mix: f32,
}

impl Default for FlangerKnobs {
    fn default() -> Self {
        Self { rate_hz: 0.25, depth_ms: 5.0, delay_ms: 0.8, feedback: 0.65, spread: 0.5, mix: 0.5 }
    }
}

impl FlangerKnobs {
    fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            rate_hz: within(self.rate_hz, ModulationSpec::RATE, d.rate_hz),
            depth_ms: within(self.depth_ms, ModulationSpec::DEPTH_MS, d.depth_ms),
            delay_ms: within(self.delay_ms, ModulationSpec::FLANGER_DELAY, d.delay_ms),
            feedback: within(self.feedback, ModulationSpec::FEEDBACK, d.feedback),
            spread: within(self.spread, ModulationSpec::UNIT, d.spread),
            mix: within(self.mix, ModulationSpec::UNIT, d.mix),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhaserKnobs {
    pub rate_hz: f32,
    pub depth: f32,
    pub center_hz: f32,
    pub feedback: f32,
    pub stages: f32,
    pub spread: f32,
    pub mix: f32,
}

impl Default for PhaserKnobs {
    fn default() -> Self {
        Self { rate_hz: 0.35, depth: 0.7, center_hz: 800.0, feedback: 0.35, stages: 6.0, spread: 0.5, mix: 0.5 }
    }
}

impl PhaserKnobs {
    fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            rate_hz: within(self.rate_hz, ModulationSpec::RATE, d.rate_hz),
            depth: within(self.depth, ModulationSpec::UNIT, d.depth),
            center_hz: within(self.center_hz, ModulationSpec::CENTER_HZ, d.center_hz),
            feedback: within(self.feedback, ModulationSpec::FEEDBACK, d.feedback),
            stages: within(self.stages, ModulationSpec::STAGES, d.stages).round(),
            spread: within(self.spread, ModulationSpec::UNIT, d.spread),
            mix: within(self.mix, ModulationSpec::UNIT, d.mix),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnsembleKnobs {
    pub rate_hz: f32,
    pub depth: f32,
    pub width: f32,
    pub mix: f32,
}

impl Default for EnsembleKnobs {
    fn default() -> Self {
        Self { rate_hz: 0.79, depth: 0.85, width: 1.0, mix: 0.45 }
    }
}

impl EnsembleKnobs {
    fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            rate_hz: within(self.rate_hz, ModulationSpec::RATE, d.rate_hz),
            depth: within(self.depth, ModulationSpec::UNIT, d.depth),
            width: within(self.width, ModulationSpec::WIDTH, d.width),
            mix: within(self.mix, ModulationSpec::UNIT, d.mix),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TremoloKnobs {
    pub rate_hz: f32,
    pub depth: f32,
    pub spread: f32,
    pub mix: f32,
}

impl Default for TremoloKnobs {
    fn default() -> Self {
        Self { rate_hz: 5.0, depth: 0.7, spread: 0.0, mix: 1.0 }
    }
}

impl TremoloKnobs {
    fn sanitised(self) -> Self {
        let d = Self::default();
        Self {
            rate_hz: within(self.rate_hz, ModulationSpec::RATE, d.rate_hz),
            depth: within(self.depth, ModulationSpec::UNIT, d.depth),
            spread: within(self.spread, ModulationSpec::UNIT, d.spread),
            mix: within(self.mix, ModulationSpec::UNIT, d.mix),
        }
    }
}

impl ModulationSpec {
    pub const RATE: (f32, f32) = (0.05, 20.0);
    pub const UNIT: (f32, f32) = (0.0, 1.0);
    pub const DEPTH_MS: (f32, f32) = (0.0, 10.0);
    pub const CHORUS_DELAY: (f32, f32) = (2.0, 40.0);
    pub const FLANGER_DELAY: (f32, f32) = (0.1, 10.0);
    pub const CHORUS_FEEDBACK: (f32, f32) = (-0.9, 0.9);
    pub const FEEDBACK: (f32, f32) = (-0.95, 0.95);
    pub const CENTER_HZ: (f32, f32) = (40.0, 8000.0);
    pub const VOICES: (f32, f32) = (1.0, 3.0);
    pub const STAGES: (f32, f32) = (2.0, 12.0);
    pub const WIDTH: (f32, f32) = (0.0, 2.0);

    pub fn sanitised(self) -> Self {
        Self {
            mode: self.mode,
            chorus: self.chorus.sanitised(),
            flanger: self.flanger.sanitised(),
            phaser: self.phaser.sanitised(),
            ensemble: self.ensemble.sanitised(),
            tremolo: self.tremolo.sanitised(),
        }
    }

    pub fn preset(&self) -> Option<ModulationPreset> {
        ModulationPreset::ALL.into_iter().find(|preset| {
            let mut recalled = *self;
            preset.apply_to(&mut recalled);
            recalled == *self
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModulationPreset {
    LightChorus,
    DeepChorus,
    JetFlanger,
    SlowPhaser,
    StringEnsemble,
    PulseTremolo,
}

impl ModulationPreset {
    pub const ALL: [Self; 6] = [
        Self::LightChorus,
        Self::DeepChorus,
        Self::JetFlanger,
        Self::SlowPhaser,
        Self::StringEnsemble,
        Self::PulseTremolo,
    ];

    pub fn spec(self) -> ModulationSpec {
        let mut spec = ModulationSpec::default();
        self.apply_to(&mut spec);
        spec
    }

    /// The mode a preset is a sound of: the presets shown are those of the
    /// mode chosen (choosing one never moves to another mode).
    pub fn mode(self) -> ModulationMode {
        self.spec().mode
    }

    /// Recalling a sound preserves the knobs the musician set in other modes.
    pub fn apply_to(self, spec: &mut ModulationSpec) {
        spec.mode = match self {
            Self::LightChorus | Self::DeepChorus => {
                spec.chorus = if self == Self::LightChorus {
                    ChorusKnobs::default()
                } else {
                    ChorusKnobs { rate_hz: 0.85, depth_ms: 4.5, voices: 3.0, mix: 0.48, ..Default::default() }
                };
                ModulationMode::Chorus
            }
            Self::JetFlanger => {
                spec.flanger = FlangerKnobs::default();
                ModulationMode::Flanger
            }
            Self::SlowPhaser => {
                spec.phaser = PhaserKnobs::default();
                ModulationMode::Phaser
            }
            Self::StringEnsemble => {
                spec.ensemble = EnsembleKnobs::default();
                ModulationMode::Ensemble
            }
            Self::PulseTremolo => {
                spec.tremolo = TremoloKnobs::default();
                ModulationMode::Tremolo
            }
        };
    }
}
