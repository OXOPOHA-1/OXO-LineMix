//! The voices to choose from in the voice changer's window, and what was set
//! by hand for each of the characters.
//!
//! There are two kinds, and each has a pitch of its own. A character has one
//! that is moved with the timbre left where it is ([`VoiceSpec::shift`]).
//! Plain pitch moves the whole voice, timbre and all, as a tape played
//! slower or faster does ([`VoiceSpec::pitch`]): an emperor or a gnome is
//! nothing but a place on that slider with a name, and the slider works
//! under a character too.

use std::collections::BTreeMap;

use serde::de::{IntoDeserializer, value};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::voice::{VoiceCharacter, VoiceSpec};

/// A voice to choose, in the order they are offered: the characters, then
/// the voice as it is and the plain pitches with a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceChoice {
    Woman,
    Man,
    Child,
    Giant,
    Robot,
    Alien,
    Ghost,
    Radio,
    Anonymous,
    /// One's own, set by hand from nothing.
    Own,
    /// The voice as it is.
    AsIs,
    Emperor,
    Monster,
    Gnome,
    Chipmunk,
}

/// How near the pitch is to be to a named one to bear its name, semitones.
const NAMED_WITHIN: f32 = 0.05;

/// What is set by hand for a character: how much of it there is, its pitch
/// and its timbre on top of its own, and the plain pitch under it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Knobs {
    amount: f32,
    shift: f32,
    formant: f32,
    pitch: f32,
}

/// Before anyone touches them.
impl Default for Knobs {
    fn default() -> Self {
        Self { amount: 1.0, shift: 0.0, formant: 0.0, pitch: 0.0 }
    }
}

impl VoiceChoice {
    pub const CHARACTERS: [Self; 10] =
        [Self::Woman, Self::Man, Self::Child, Self::Giant, Self::Robot, Self::Alien, Self::Ghost, Self::Radio, Self::Anonymous, Self::Own];
    pub const PITCHES: [Self; 5] = [Self::AsIs, Self::Emperor, Self::Monster, Self::Gnome, Self::Chipmunk];

    /// Every one of them.
    pub fn all() -> impl DoubleEndedIterator<Item = Self> {
        Self::CHARACTERS.into_iter().chain(Self::PITCHES)
    }

    /// The character it is, [`VoiceCharacter::NoCharacter`] for the voice as
    /// it is and for plain pitch.
    pub fn character(self) -> VoiceCharacter {
        match self {
            Self::Woman => VoiceCharacter::Woman,
            Self::Man => VoiceCharacter::Man,
            Self::Child => VoiceCharacter::Child,
            Self::Giant => VoiceCharacter::Giant,
            Self::Robot => VoiceCharacter::Robot,
            Self::Alien => VoiceCharacter::Alien,
            Self::Ghost => VoiceCharacter::Ghost,
            Self::Radio => VoiceCharacter::Radio,
            Self::Anonymous => VoiceCharacter::Anonymous,
            Self::Own => VoiceCharacter::Own,
            Self::AsIs | Self::Emperor | Self::Monster | Self::Gnome | Self::Chipmunk => VoiceCharacter::NoCharacter,
        }
    }

    /// Its plain pitch, semitones: 0 for the voice as it is and for a
    /// character.
    pub fn semitones(self) -> f32 {
        match self {
            Self::Emperor => -5.0,
            Self::Monster => -9.0,
            Self::Gnome => 6.0,
            Self::Chipmunk => 12.0,
            _ => 0.0,
        }
    }
}

/// What was set by hand for the characters that are not chosen now, so that
/// each is found as it was left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TunedVoices([Option<Knobs>; VoiceChoice::CHARACTERS.len()]);

impl TunedVoices {
    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }
}

/// Saved by the characters' names: a place in a list would come to mean
/// another one once there are more of them.
impl Serialize for TunedVoices {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(VoiceChoice::CHARACTERS.iter().zip(self.0).filter_map(|(voice, knobs)| Some((voice.character(), knobs?))))
    }
}

impl<'de> Deserialize<'de> for TunedVoices {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut tuned = Self::default();
        for (name, knobs) in BTreeMap::<String, Knobs>::deserialize(deserializer)? {
            // A character this version does not have is passed over.
            let name: value::StringDeserializer<value::Error> = name.into_deserializer();
            if let Ok(character) = VoiceCharacter::deserialize(name)
                && let Some(place) = VoiceChoice::CHARACTERS.iter().position(|voice| voice.character() == character)
            {
                tuned.0[place] = Some(knobs);
            }
        }
        Ok(tuned)
    }
}

impl VoiceSpec {
    /// The voice chosen: the character, wherever the plain pitch is, or
    /// without one what stands where the plain pitch does. None where
    /// nothing with a name stands.
    pub fn choice(&self) -> Option<VoiceChoice> {
        VoiceChoice::all().find(|voice| {
            let named = (voice.semitones() - self.pitch).abs() < NAMED_WITHIN;
            voice.character() == self.character && (named || self.character != VoiceCharacter::NoCharacter)
        })
    }

    /// Choose a voice: a character as it was left, if it was set by hand
    /// before, else as it is made; plain pitch always where its name stands,
    /// also when it is chosen already and has been moved a little or made
    /// weaker. The character chosen until now keeps what was set for it.
    pub fn choose(&mut self, voice: VoiceChoice) {
        if voice.character() != VoiceCharacter::NoCharacter && self.choice() == Some(voice) {
            return;
        }
        let set = Knobs { amount: self.amount, shift: self.shift, formant: self.formant, pitch: self.pitch };
        // Without a character its pitch and its timbre have no say, but
        // versions before this one left them there when a character was taken
        // off: the next one chosen is given them, as it was then.
        let mut left = None;
        if let Some(place) = VoiceChoice::CHARACTERS.iter().position(|voice| voice.character() == self.character) {
            self.tuned.0[place] = (set != Knobs::default()).then_some(set);
        } else if (set.shift, set.formant) != (0.0, 0.0) {
            left = Some(Knobs { pitch: 0.0, ..set });
        }
        self.character = voice.character();
        let place = VoiceChoice::CHARACTERS.iter().position(|character| *character == voice);
        let knobs = match place {
            Some(place) => self.tuned.0[place].take().or(left).unwrap_or_default(),
            None => Knobs { pitch: voice.semitones(), ..left.map_or_else(Knobs::default, |left| Knobs { amount: 1.0, ..left }) },
        };
        (self.amount, self.shift, self.formant, self.pitch) = (knobs.amount, knobs.shift, knobs.formant, knobs.pitch);
    }
}

#[cfg(test)]
mod tests {
    use super::super::voice::VoiceWay;
    use super::*;

    #[test]
    fn every_character_and_every_named_pitch_is_offered_once() {
        for (place, voice) in VoiceChoice::all().enumerate() {
            assert_eq!(voice as usize, place, "{voice:?}");
            // Chosen, it is read back as itself.
            let mut spec = VoiceSpec::default();
            spec.choose(voice);
            assert_eq!(spec.choice(), Some(voice));
            assert_eq!((spec.character, spec.pitch), (voice.character(), voice.semitones()));
            // A character has no plain pitch until it is given one.
            assert!(voice.semitones() == 0.0 || voice.character() == VoiceCharacter::NoCharacter);
        }
        for character in VoiceCharacter::ALL {
            assert_eq!(VoiceChoice::CHARACTERS.iter().filter(|voice| voice.character() == character).count(), 1, "{character:?}");
        }
    }

    #[test]
    fn a_plain_pitch_chosen_again_is_where_its_name_stands() {
        // Made weaker, or a hair off its place, it still has its name: a
        // click on it puts it right.
        for (voice, moved) in [(VoiceChoice::Emperor, VoiceSpec { pitch: -5.0, amount: 0.5, ..VoiceSpec::default() }), (VoiceChoice::AsIs, VoiceSpec { pitch: 0.04, ..VoiceSpec::default() })] {
            let mut spec = moved;
            assert_eq!(spec.choice(), Some(voice));
            spec.choose(voice);
            assert_eq!(spec, VoiceSpec { pitch: voice.semitones(), ..VoiceSpec::default() });
        }
        // A character chosen again stays as it was set.
        let set = VoiceSpec { character: VoiceCharacter::Woman, amount: 0.5, shift: 2.0, pitch: 1.0, ..VoiceSpec::default() };
        let mut spec = set;
        spec.choose(VoiceChoice::Woman);
        assert_eq!(spec, set);
    }

    #[test]
    fn a_pitch_has_a_name_only_where_one_stands_and_a_character_keeps_its_own_at_any() {
        let at = |pitch| VoiceSpec { pitch, ..VoiceSpec::default() }.choice();
        for voice in VoiceChoice::PITCHES {
            assert_eq!(at(voice.semitones()), Some(voice));
        }
        for pitch in [-12.0, -9.1, -8.9, -5.1, -4.9, -0.1, 0.1, 3.0, 5.9, 6.1, 11.9] {
            assert_eq!(at(pitch), None, "at {pitch}");
        }
        for pitch in [-12.0, -5.0, 0.0, 6.0, 7.3] {
            assert_eq!(VoiceSpec { character: VoiceCharacter::Woman, pitch, ..VoiceSpec::default() }.choice(), Some(VoiceChoice::Woman));
        }
    }

    #[test]
    fn each_character_is_found_as_it_was_left_and_a_named_pitch_where_its_name_stands() {
        // Both her pitches are moved: her own, and that of the whole voice.
        let mut spec = VoiceSpec { character: VoiceCharacter::Woman, amount: 0.8, shift: -4.0, formant: -0.06, pitch: 2.0, ..VoiceSpec::default() };
        let woman = spec;
        spec.choose(VoiceChoice::Man);
        // Nothing of hers is left on him.
        assert_eq!((spec.character, spec.amount, spec.shift, spec.formant, spec.pitch), (VoiceCharacter::Man, 1.0, 0.0, 0.0, 0.0));
        spec.choose(VoiceChoice::Gnome);
        (spec.pitch, spec.amount) = (5.0, 0.5);
        spec.choose(VoiceChoice::AsIs);
        assert_eq!((spec.character, spec.amount, spec.shift, spec.formant, spec.pitch), (VoiceCharacter::NoCharacter, 1.0, 0.0, 0.0, 0.0));
        spec.choose(VoiceChoice::Gnome);
        assert_eq!((spec.amount, spec.pitch), (1.0, 6.0));
        // Kept in the settings file too.
        let mut spec: VoiceSpec = serde_json::from_value(serde_json::to_value(spec).unwrap()).unwrap();
        spec.choose(VoiceChoice::Woman);
        assert_eq!(spec, woman);
        // Chosen again, a voice stays as it is.
        spec.choose(VoiceChoice::Woman);
        assert_eq!(spec, woman);
    }

    #[test]
    fn the_other_settings_are_left_alone() {
        let start = VoiceSpec { way: VoiceWay::Shift, tune: 0.7, tune_key: 3, tune_minor: true, tune_speed_ms: 60.0, ..VoiceSpec::default() };
        for voice in VoiceChoice::all() {
            let mut spec = start;
            spec.choose(voice);
            assert_eq!((spec.way, spec.tune, spec.tune_key, spec.tune_minor, spec.tune_speed_ms), (start.way, 0.7, 3, true, 60.0));
        }
    }

    #[test]
    fn what_an_older_version_left_goes_to_the_character_chosen_next() {
        // Taken off by a second click there, the woman left her knobs behind.
        let saved = r#"{"character":"no_character","amount":0.8,"shift":-4.0,"formant":-0.06,"pitch":0.0}"#;
        let start: VoiceSpec = serde_json::from_str(saved).unwrap();
        let mut spec = start;
        spec.choose(VoiceChoice::Woman);
        assert_eq!((spec.amount, spec.shift, spec.formant), (0.8, -4.0, -0.06));
        // By way of a pitch they have no say in, too.
        let mut spec = start;
        spec.choose(VoiceChoice::Gnome);
        assert_eq!((spec.amount, spec.pitch), (1.0, 6.0));
        spec.choose(VoiceChoice::Woman);
        assert_eq!((spec.shift, spec.formant, spec.pitch), (-4.0, -0.06, 0.0));
    }

    #[test]
    fn a_file_has_only_the_characters_set_by_hand_and_those_unknown_are_passed_over() {
        let mut spec = VoiceSpec::default();
        spec.choose(VoiceChoice::Woman);
        spec.choose(VoiceChoice::Robot);
        assert!(serde_json::to_value(spec).unwrap().get("tuned").is_none());
        (spec.shift, spec.pitch) = (2.0, -3.0);
        spec.choose(VoiceChoice::Man);
        let saved = serde_json::to_value(spec).unwrap();
        assert_eq!(saved["tuned"], serde_json::json!({ "robot": { "amount": 1.0, "shift": 2.0, "formant": 0.0, "pitch": -3.0 } }));
        let newer = r#"{"character":"man","tuned":{"robot":{"shift":2.0,"pitch":-3.0,"breath":0.5},"dragon":{"amount":1.0,"shift":-3.0},"no_character":{"shift":1.0}}}"#;
        assert_eq!(serde_json::from_str::<VoiceSpec>(newer).unwrap(), spec);
    }
}
