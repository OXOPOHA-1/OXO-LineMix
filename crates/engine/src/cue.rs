//! Short sounds that answer a hotkey: one when something goes on, another
//! when it goes off, so that the state is heard without looking. They are
//! heard many times a day, so they are short, quiet and soft: a rise for
//! "on" and a fall for "off" is all they say.
//!
//! The sounds are made here, except "classic" (a pair made earlier, kept
//! as it was) and the user's own files. `CuePlayer` plays them on the
//! device where lines are listened to, never into a line.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Which pair of sounds the hotkeys make.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CueStyle {
    /// A faint tick: the least there is to hear.
    Tick,
    /// Two soft notes, up or down.
    Soft,
    /// A drop of water: one note gliding up or down.
    Drop,
    /// A low, round bubble.
    Bubble,
    /// An earlier pair, kept as it was: the one heard unless another is chosen.
    #[default]
    Classic,
    /// The user's own two files.
    Custom,
}

impl CueStyle {
    /// The styles made here, in the order they are offered.
    pub const ALL: [CueStyle; 6] = [CueStyle::Tick, CueStyle::Soft, CueStyle::Drop, CueStyle::Bubble, CueStyle::Classic, CueStyle::Custom];
}

/// A sound ready to play: mono, at its own rate.
#[derive(Clone, Debug, PartialEq)]
pub struct CueSound {
    pub rate: u32,
    pub samples: Vec<f32>,
}

/// The rate the sounds are made at.
const RATE: u32 = 48_000;
/// How loud the made sounds peak: well under a voice, as notifications are.
const PEAK: f32 = 0.18;
/// The longest a file of one's own is played.
pub const LONGEST_CUE_SECONDS: f32 = 3.0;

/// The sound for `on` (true) or `off` in `style`. `None` for `Custom`,
/// which comes from files (`load_cue`).
pub fn cue_sound(style: CueStyle, on: bool) -> Option<Arc<CueSound>> {
    let samples = match style {
        CueStyle::Tick => tick(on),
        CueStyle::Soft => soft(on),
        CueStyle::Drop => drop_note(on),
        CueStyle::Bubble => bubble(on),
        CueStyle::Classic => classic(on),
        CueStyle::Custom => return None,
    };
    Some(Arc::new(CueSound { rate: RATE, samples }))
}

/// Read a sound file of one's own for a cue: anything Windows can read,
/// mono, at most `LONGEST_CUE_SECONDS`, the silence before it cut away so
/// that it answers at once.
pub fn load_cue(path: &str) -> Result<Arc<CueSound>, String> {
    let stereo = crate::fx::soundboard::load_for_cue(path, RATE)?;
    let longest = (LONGEST_CUE_SECONDS * RATE as f32) as usize;
    let mono: Vec<f32> = stereo.chunks_exact(2).take(longest).map(|frame| 0.5 * (frame[0] + frame[1])).collect();
    let samples = trimmed(mono);
    if samples.is_empty() {
        return Err("there is no sound in it".into());
    }
    Ok(Arc::new(CueSound { rate: RATE, samples }))
}

/// `samples` without the silence at either end (an encoder's lead-in), with
/// a short fade where it was cut so that the cut is not a click.
fn trimmed(samples: Vec<f32>) -> Vec<f32> {
    const QUIET: f32 = 0.003;
    let Some(first) = samples.iter().position(|value| value.abs() > QUIET) else { return Vec::new() };
    let last = samples.iter().rposition(|value| value.abs() > QUIET).unwrap_or(first);
    // A millisecond kept before the first sound, faded in.
    let start = first.saturating_sub(RATE as usize / 1000);
    let mut kept = samples[start..=last].to_vec();
    let fade = (first - start).min(kept.len());
    for (index, value) in kept.iter_mut().take(fade).enumerate() {
        *value *= index as f32 / fade as f32;
    }
    kept
}

// ------------------------------------------------------------- making ----

fn seconds(time: f32) -> usize {
    (time * RATE as f32) as usize
}

/// A note: `frequency`, `length` seconds long, a soft rise of `attack`
/// seconds, then dying away with time constant `decay`; `overtone` of its
/// octave mixed in for warmth, all at `level`.
#[derive(Clone, Copy)]
struct Tone {
    frequency: f32,
    length: f32,
    attack: f32,
    decay: f32,
    overtone: f32,
    level: f32,
}

/// `tone`, starting `at` seconds in, added to `out`.
fn note(out: &mut [f32], at: f32, tone: Tone) {
    let Tone { frequency, length, attack, decay, overtone, level } = tone;
    let start = seconds(at);
    let count = seconds(length);
    for index in 0..count {
        let Some(slot) = out.get_mut(start + index) else { break };
        let t = index as f32 / RATE as f32;
        let rise = if t < attack { 0.5 - 0.5 * (PI * t / attack).cos() } else { 1.0 };
        // The last few milliseconds close to nothing, whatever is left.
        let tail = ((length - t) / 0.004).clamp(0.0, 1.0);
        let envelope = rise * (-t / decay).exp() * tail;
        let phase = TAU * frequency * t;
        *slot += level * envelope * (phase.sin() + overtone * (2.0 * phase).sin());
    }
}

/// `out` scaled so that it peaks at `PEAK`.
fn to_peak(mut out: Vec<f32>) -> Vec<f32> {
    let loudest = out.iter().fold(0.0f32, |most, value| most.max(value.abs()));
    if loudest > 0.0 {
        for value in &mut out {
            *value *= PEAK / loudest;
        }
    }
    out
}

/// A faint tick, higher for on, lower for off: 30 ms.
fn tick(on: bool) -> Vec<f32> {
    let mut out = vec![0.0; seconds(0.03)];
    let frequency = if on { 1760.0 } else { 1175.0 };
    note(&mut out, 0.0, Tone { frequency, length: 0.03, attack: 0.0015, decay: 0.007, overtone: 0.0, level: 1.0 });
    note(&mut out, 0.0, Tone { frequency: frequency * 2.01, length: 0.03, attack: 0.0015, decay: 0.003, overtone: 0.0, level: 0.25 });
    // Ticks are short, so they are felt quieter: a little more of them.
    to_peak(out).into_iter().map(|value| value * 1.25).collect()
}

/// Two soft notes a fifth apart, rising for on and falling for off: 120 ms.
fn soft(on: bool) -> Vec<f32> {
    let (low, high) = (659.26, 987.77); // E5 and B5
    let (first, second) = if on { (low, high) } else { (high, low) };
    let mut out = vec![0.0; seconds(0.13)];
    note(&mut out, 0.0, Tone { frequency: first, length: 0.08, attack: 0.004, decay: 0.035, overtone: 0.12, level: 0.8 });
    note(&mut out, 0.045, Tone { frequency: second, length: 0.085, attack: 0.004, decay: 0.04, overtone: 0.12, level: 1.0 });
    to_peak(out)
}

/// One note gliding up an octave for on, down for off: 90 ms.
fn drop_note(on: bool) -> Vec<f32> {
    let length = 0.09;
    let (from, to): (f32, f32) = if on { (520.0, 1040.0) } else { (1040.0, 520.0) };
    let count = seconds(length);
    let mut phase = 0.0f32;
    let out = (0..count)
        .map(|index| {
            let t = index as f32 / RATE as f32;
            // The pitch moves fast at first and settles, as a drop does.
            let progress = 1.0 - (-t / 0.018).exp();
            let frequency = from * (to / from).powf(progress);
            phase = (phase + TAU * frequency / RATE as f32) % TAU;
            let rise = if t < 0.002 { 0.5 - 0.5 * (PI * t / 0.002).cos() } else { 1.0 };
            let tail = ((length - t) / 0.004).clamp(0.0, 1.0);
            rise * (-t / 0.028).exp() * tail * phase.sin()
        })
        .collect();
    to_peak(out)
}

/// A low round bubble: a short sine popping up for on, sinking for off;
/// the quietest-sounding of them for the same peak. 70 ms.
fn bubble(on: bool) -> Vec<f32> {
    let length = 0.07;
    let (from, to): (f32, f32) = if on { (330.0, 495.0) } else { (495.0, 330.0) };
    let count = seconds(length);
    let mut phase = 0.0f32;
    let out = (0..count)
        .map(|index| {
            let t = index as f32 / RATE as f32;
            let frequency = from + (to - from) * (t / length).sqrt();
            phase = (phase + TAU * frequency / RATE as f32) % TAU;
            let rise = if t < 0.006 { 0.5 - 0.5 * (PI * t / 0.006).cos() } else { 1.0 };
            let tail = ((length - t) / 0.012).clamp(0.0, 1.0);
            rise * (-t / 0.03).exp() * tail * (phase.sin() + 0.08 * (2.0 * phase).sin())
        })
        .collect();
    // Low notes are heard quieter than high ones at the same level.
    to_peak(out).into_iter().map(|value| value * 1.4).collect()
}

/// The earlier pair, as 16-bit mono at 48 kHz.
fn classic(on: bool) -> Vec<f32> {
    let bytes: &[u8] = if on { include_bytes!("../assets/cue/classic-on.pcm") } else { include_bytes!("../assets/cue/classic-off.pcm") };
    let samples = bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0).collect();
    trimmed(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_made_sound_is_short_quiet_and_ends_in_silence() {
        for style in CueStyle::ALL {
            for on in [true, false] {
                let Some(sound) = cue_sound(style, on) else {
                    assert_eq!(style, CueStyle::Custom);
                    continue;
                };
                let seconds = sound.samples.len() as f32 / sound.rate as f32;
                assert!(seconds > 0.01 && seconds < 0.5, "{style:?} {on}: {seconds} s");
                let loudest = sound.samples.iter().fold(0.0f32, |most, value| most.max(value.abs()));
                assert!(loudest > 0.05 && loudest < 0.3, "{style:?} {on}: peak {loudest}");
                let last = *sound.samples.last().unwrap();
                assert!(last.abs() < 0.01, "{style:?} {on} ends with a click: {last}");
                assert!(sound.samples[0].abs() < 0.01, "{style:?} {on} starts with a click");
            }
        }
    }

    #[test]
    fn on_and_off_differ() {
        for style in [CueStyle::Tick, CueStyle::Soft, CueStyle::Drop, CueStyle::Bubble, CueStyle::Classic] {
            assert_ne!(cue_sound(style, true), cue_sound(style, false), "{style:?}");
        }
    }

    #[test]
    fn the_classic_pair_answers_at_once() {
        // The files began with a pause of an encoder's; it is cut away.
        for on in [true, false] {
            let sound = cue_sound(CueStyle::Classic, on).unwrap();
            let first = sound.samples.iter().position(|value| value.abs() > 0.003).unwrap();
            assert!(first < 100, "starts after {first} samples");
        }
    }
}
