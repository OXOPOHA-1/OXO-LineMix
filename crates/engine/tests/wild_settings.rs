//! Does any setting break an effect? Settings come from files people edit
//! and share, and from sliders: every number of every effect's setting is
//! set to values at and past the edges (zero, tiny, huge, negative), many
//! times over in random mixes, changed while the sound runs. Nothing may
//! panic and the sound must stay sound. And no effect may break: put out
//! something that is not sound, or run away (a filter gone unstable grows
//! from any sound at all), which the chain then has to repair. That is
//! looked for with quiet sound, at -60 dBFS: loud sound can come out past
//! the chain's limit for what is sound from settings alone (an equaliser
//! may add 40 dB of preamp and 40 dB in a band).

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};
use serde_json::{Value, json};

const RATE: u32 = 48_000;
const BLOCK: usize = 480;

/// A small generator of its own, so every run tries the same mixes.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[(self.next() % from.len() as u64) as usize]
    }
}

fn sound(frames: usize, level: f32) -> Vec<f32> {
    (0..frames)
        .flat_map(|n| {
            let t = n as f32 / RATE as f32;
            let swell = (0.5 + 0.5 * (std::f32::consts::TAU * 1.3 * t).sin()).powi(2);
            let v = level * swell * ((std::f32::consts::TAU * 130.0 * t).sin() + 0.3 * (std::f32::consts::TAU * 2900.0 * t).sin());
            [v, -v * 0.8]
        })
        .collect()
}

/// Every number in `value` replaced by a wild one.
fn shake(value: &mut Value, dice: &mut Dice) {
    const WILD: [f64; 14] = [0.0, 1e-9, -1e-9, 0.5, 1.0, -1.0, 2.0, 7.0, -48.0, 100.0, 20_000.0, 1e6, -1e6, 1e12];
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if key != "type" {
                    shake(inner, dice);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|inner| shake(inner, dice)),
        // Some stay as they were, so the mixes are not all of edges.
        Value::Number(number) if !dice.next().is_multiple_of(3) => {
            let wild = dice.pick(&WILD);
            *value = if number.is_u64() && wild >= 0.0 { json!(wild.min(1e6) as u64) } else { json!(wild) };
        }
        _ => {}
    }
}

fn chain(effect: Value) -> Option<ChainSpec> {
    let effect: Effect = serde_json::from_value(effect).ok()?;
    serde_json::from_value(json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).ok()
}

fn effects() -> Vec<Value> {
    vec![
        json!({ "type": "eq", "enabled": true, "preamp_db": -2.0, "bands": [
            { "kind": "low_shelf", "freq": 120.0, "gain_db": 4.0, "q": 0.7 },
            { "kind": "peak", "freq": 1000.0, "gain_db": -5.0, "q": 1.4 },
            { "kind": "high_pass", "freq": 60.0, "q": 0.7, "slope_db": 24 } ] }),
        json!({ "type": "gate" }),
        json!({ "type": "compressor" }),
        json!({ "type": "multiband" }),
        json!({ "type": "leveller" }),
        json!({ "type": "echo", "taps": [ { "time_ms": 120.0, "feedback": 0.4 }, { "time_ms": 300.0 } ] }),
        json!({ "type": "delay" }),
        json!({ "type": "limiter" }),
        json!({ "type": "meter" }),
        json!({ "type": "denoise" }),
        json!({ "type": "declick" }),
        json!({ "type": "stereo" }),
        json!({ "type": "pitch" }),
        json!({ "type": "voice", "character": "woman", "tune": 0.5 }),
        json!({ "type": "voice", "character": "robot" }),
        json!({ "type": "voice", "way": "network", "character": "robot" }),
        json!({ "type": "spectral" }),
        json!({"type": "amp"}),
        json!({ "type": "strip" }),
        json!({ "type": "reverb" }),
        json!({ "type": "tape" }),
        json!({ "type": "modulation", "mode": "chorus" }),
        json!({ "type": "modulation", "mode": "flanger" }),
        json!({ "type": "modulation", "mode": "phaser" }),
        json!({ "type": "modulation", "mode": "ensemble" }),
        json!({ "type": "modulation", "mode": "tremolo" }),
        json!({ "type": "voice_synth" }),
        json!({ "type": "voice_synth", "mode": "vocoder", "vocoder": { "carrier": "chord", "minor": true, "drive": 1.0 } }),
        json!({ "type": "voice_synth", "mode": "vocoder", "vocoder": { "carrier": "noise" } }),
        json!({ "type": "voice_synth", "mode": "follower", "follower": { "voices": 7.0, "wobble_hz": 16.0, "wobble": 1.0, "drive": 1.0, "layer": 1.0, "attack_ms": 1.0, "release_ms": 2000.0, "resonance": 1.0 } }),
        json!({ "type": "voice_synth", "mode": "follower", "follower": { "wave": "square", "snap": true } }),
    ]
}

#[test]
fn no_setting_breaks_an_effect() {
    let mut dice = Dice(0x5eed_1234_abcd_0001);
    let loud = sound(RATE as usize / 5, 0.6);
    let quiet = sound(RATE as usize / 5, 0.001);
    let mut broke = Vec::new();
    for base in effects() {
        let name = base["type"].as_str().unwrap().to_string();
        // The setting with every default filled in, so every knob is shaken.
        let full = serde_json::to_value(serde_json::from_value::<Effect>(base).unwrap()).unwrap();
        for round in 0..96 {
            let mut first = full.clone();
            shake(&mut first, &mut dice);
            let mut second = full.clone();
            shake(&mut second, &mut dice);
            // A shaken setting the program would refuse to read is no test.
            let (Some(first_spec), Some(second_spec)) = (chain(first.clone()), chain(second.clone())) else { continue };
            for (input, strict) in [(&quiet, true), (&loud, false)] {
                let shared = ChainShared::new();
                shared.set(&first_spec);
                let mut state = ChainState::new(RATE);
                state.prepare(&shared);
                let mut audio = input.clone();
                for (index, block) in audio.chunks_mut(BLOCK * 2).enumerate() {
                    if index == 10 {
                        shared.set(&second_spec);
                    }
                    state.process(&shared, block);
                }
                let loudest = audio.iter().fold(0.0f32, |most, v| most.max(v.abs()));
                if (strict && shared.repairs() > 0) || !loudest.is_finite() {
                    let level = if strict { "quiet" } else { "loud" };
                    broke.push(format!("{name} round {round}, {level}: repaired {} times, loudest {loudest}\n  first {first}\n  then {second}", shared.repairs()));
                }
            }
        }
    }
    assert!(broke.is_empty(), "{}", broke.join("\n"));
}
