//! Does turning a knob click? For every effect, with a setting that does
//! something, every number in its setting is moved, one at a time, while a
//! tone plays: a little either way and all the way to zero. Two chains play
//! the same sound; in one the knob is turned between two blocks. What the
//! turn changes must come in smoothly: the difference between the two
//! outputs may grow, but not leap from one sample to the next more than it
//! does once settled. A leap is a click. One test per effect, so they run
//! side by side; `KNOB_REPORT=1` prints every turn.

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};
use serde_json::Value;

const RATE: u32 = 48_000;
const BLOCK: usize = 480;
/// A step in the difference larger than this share of full scale is a click
/// (about -50 dBFS; Rebeat's knob test uses the same).
const CLICK: f32 = 0.0032;

/// Low, steady harmonics: a step in gain or filtering shows as a leap.
fn tone(frames: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|n| {
            let t = n as f32 / RATE as f32;
            let v = 0.25 * (std::f32::consts::TAU * 110.0 * t).sin() + 0.12 * (std::f32::consts::TAU * 330.0 * t).sin() + 0.05 * (std::f32::consts::TAU * 1250.0 * t).sin();
            [v, v * 0.95]
        })
        .collect()
}

fn chain(effect: &Value) -> Option<ChainSpec> {
    let effect: Effect = serde_json::from_value(effect.clone()).ok()?;
    serde_json::from_value(serde_json::json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).ok()
}

/// The output of `first` for `before` blocks, then of `second`.
fn play(first: &ChainSpec, second: &ChainSpec, input: &[f32], before: usize) -> Vec<f32> {
    let shared = ChainShared::new();
    shared.set(first);
    let mut state = ChainState::new(RATE);
    state.prepare(&shared);
    let mut out = input.to_vec();
    for (index, block) in out.chunks_mut(BLOCK * 2).enumerate() {
        if index == before {
            shared.set(second);
        }
        state.process(&shared, block);
    }
    out
}

/// Every number in a setting, by its path, moved to another sensible value.
fn knobs(value: &Value, path: &mut Vec<String>, out: &mut Vec<(Vec<String>, Value)>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if key == "type" || key == "id" {
                    continue;
                }
                path.push(key.clone());
                knobs(inner, path, out);
                path.pop();
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate() {
                path.push(index.to_string());
                knobs(inner, path, out);
                path.pop();
            }
        }
        Value::Number(number) => {
            let v = number.as_f64().unwrap_or(0.0);
            // A good turn, either way of zero, never to zero itself.
            let moved = if v == 0.0 { 0.3 } else if v.abs() < 1.0 { v * 1.6 } else { v * 1.3 + v.signum() * 1.0 };
            out.push((path.clone(), serde_json::json!(moved)));
            if v != 0.0 {
                // And all the way to zero: often a path of its own (off, unmoved).
                out.push((path.clone(), serde_json::json!(0.0)));
            }
        }
        _ => {}
    }
}

fn set(value: &mut Value, path: &[String], new: Value) {
    let mut at = value;
    for key in path {
        at = match at {
            Value::Object(map) => map.get_mut(key).unwrap(),
            Value::Array(items) => &mut items[key.parse::<usize>().unwrap()],
            _ => return,
        };
    }
    *at = new;
}

/// Effects with a setting that does something audible.
fn effect(name: &str) -> Value {
    effects().into_iter().find(|(n, _)| *n == name).map(|(_, v)| v).unwrap()
}

fn effects() -> Vec<(&'static str, Value)> {
    vec![
        ("vocoder", serde_json::json!({ "type": "voice_synth", "mode": "vocoder", "vocoder": { "octave": 1.0, "layer": 0.3 } })),
        ("chord", serde_json::json!({ "type": "voice_synth", "mode": "vocoder", "vocoder": { "carrier": "chord", "root": 4.0 } })),
        ("follower", serde_json::json!({ "type": "voice_synth", "mode": "follower", "follower": { "octave": -1.0 } })),
        ("eq", serde_json::json!({ "type": "eq", "enabled": true, "preamp_db": -2.0, "bands": [
            { "kind": "low_shelf", "freq": 120.0, "gain_db": 4.0, "q": 0.7 },
            { "kind": "peak", "freq": 1000.0, "gain_db": -5.0, "q": 1.4 },
            { "kind": "high_pass", "freq": 60.0, "q": 0.7, "slope_db": 24 } ] })),
        ("gate", serde_json::json!({ "type": "gate" })),
        ("compressor", serde_json::json!({ "type": "compressor", "threshold_db": -24.0, "ratio": 4.0 })),
        ("multiband", serde_json::json!({ "type": "multiband" })),
        ("leveller", serde_json::json!({ "type": "leveller" })),
        ("echo", serde_json::json!({ "type": "echo", "wet_db": -6.0, "dry_db": 0.0, "taps": [ { "time_ms": 120.0, "feedback": 0.4, "level_db": -3.0 } ] })),
        ("delay", serde_json::json!({ "type": "delay" })),
        ("limiter", serde_json::json!({ "type": "limiter", "ceiling_db": -6.0 })),
        ("denoise", serde_json::json!({ "type": "denoise" })),
        ("declick", serde_json::json!({ "type": "declick" })),
        ("stereo", serde_json::json!({ "type": "stereo", "width": 1.5, "balance": 0.2 })),
        ("pitch", serde_json::json!({ "type": "pitch", "semitones": -4.0 })),
        ("voice", serde_json::json!({ "type": "voice", "character": "woman" })),
        ("spectral", serde_json::json!({ "type": "spectral" })),
        ("amp clean", serde_json::json!({ "type": "amp", "channel": "clean" })),
        ("amp", serde_json::json!({"type": "amp", "pedal": true})),
        ("strip", serde_json::json!({ "type": "strip" })),
        ("chorus", serde_json::json!({ "type": "modulation", "mode": "chorus" })),
        ("flanger", serde_json::json!({ "type": "modulation", "mode": "flanger" })),
        ("phaser", serde_json::json!({ "type": "modulation", "mode": "phaser" })),
        ("ensemble", serde_json::json!({ "type": "modulation", "mode": "ensemble" })),
        ("tremolo", serde_json::json!({ "type": "modulation", "mode": "tremolo" })),
        ("reverb", serde_json::json!({ "type": "reverb", "dry_db": -2.0 })),
    ]
}


/// Every turn of every knob of one effect that clicks.
fn clicks(name: &str) -> Vec<String> {
    let report = std::env::var_os("KNOB_REPORT").is_some();
    let input = tone(RATE as usize * 8 / 10 + BLOCK);
    let before = 60; // blocks: 0.6 s, the effect settled
    let from = before * BLOCK;
    let first = chain(&effect(name)).expect("the setting reads");
    // The setting as the engine has it, every default filled in.
    let full = serde_json::to_value(&first.slots[0].effect).unwrap();
    let mut turns = Vec::new();
    if full["type"] == "voice_synth" {
        let mode = full["mode"].as_str().unwrap();
        knobs(&full[mode], &mut vec![mode.to_owned()], &mut turns);
        let other = if mode == "vocoder" { "follower" } else { "vocoder" };
        turns.push((vec!["mode".into()], Value::from(other)));
        let mut choice = |field: &str, value: Value| turns.push((vec![mode.into(), field.into()], value));
        if mode == "vocoder" {
            choice("carrier", Value::from("chord"));
            choice("carrier", Value::from("noise"));
            choice("minor", Value::Bool(true));
        } else {
            choice("wave", Value::from("square"));
            choice("wave", Value::from("triangle"));
            choice("snap", Value::Bool(true));
        }
    } else if full["type"] == "modulation" {
        knobs(&full[name], &mut vec![name.to_owned()], &mut turns);
        for mode in ["chorus", "flanger", "phaser", "ensemble", "tremolo"] {
            if mode != name {
                turns.push((vec!["mode".to_owned()], Value::from(mode)));
            }
        }
    } else {
        knobs(&full, &mut Vec::new(), &mut turns);
    }
    if name == "amp" {
        // The amp also fades switches that change the signal path while a note rings.
        turns.extend([
            (vec!["pedal".to_owned()], Value::Bool(false)),
            (vec!["channel".to_owned()], Value::from("clean")),
            (vec!["lead".to_owned(), "circuit".to_owned()], Value::from("plate_lead")),
            (vec!["cabinet".to_owned()], Value::from("cone_pair")),
        ]);
    }
    let still = play(&first, &first, &input, before);
    let mut found = Vec::new();
    for (path, new) in turns {
        let mut turned = full.clone();
        set(&mut turned, &path, new.clone());
        let Some(second) = chain(&turned) else { continue };
        let moved = play(&first, &second, &input, before);
        // The difference the turn makes, left channel, from the turn on.
        let difference: Vec<f32> = (from..from + BLOCK * 20).map(|n| moved[n * 2] - still[n * 2]).collect();
        // Its biggest leap from one sample to the next in the first 10 ms
        // after the turn, against the same once it has settled (the
        // difference of two sounds that differ moves on its own: only a
        // leap well beyond that is a click).
        let leap = |part: &[f32], first: bool| {
            let mut most = if first { part[0].abs() } else { 0.0f32 };
            for pair in part.windows(2) {
                most = most.max((pair[1] - pair[0]).abs());
            }
            most
        };
        let at_turn = leap(&difference[..BLOCK], true);
        let settled = leap(&difference[BLOCK * 15..], false);
        let click = at_turn > CLICK && at_turn > 2.0 * settled;
        let line = format!("{name} {} -> {new}: leap at the turn {at_turn:.4}, settled {settled:.4}", path.join("."));
        if report {
            println!("{line}{}", if click { "  CLICK" } else { "" });
        }
        if click {
            found.push(line);
        }
    }
    found
}

macro_rules! no_clicks {
    ($($test:ident: $name:literal),* $(,)?) => {
        $(
            #[test]
            fn $test() {
                let found = clicks($name);
                assert!(found.is_empty(), "{}", found.join("
"));
            }
        )*
        #[test]
        fn every_effect_with_a_setting_is_surveyed() {
            let tested = [$($name),*];
            for (name, _) in effects() {
                assert!(tested.contains(&name), "{name} has no test");
            }
        }
    };
}

no_clicks! {
    equaliser: "eq",
    gate: "gate",
    compressor: "compressor",
    multiband: "multiband",
    leveller: "leveller",
    echo: "echo",
    delay: "delay",
    limiter: "limiter",
    denoise: "denoise",
    declick: "declick",
    stereo: "stereo",
    pitch: "pitch",
    voice: "voice",
    spectral: "spectral",
    amp: "amp",
    amp_clean: "amp clean",
    strip: "strip",
    vocoder: "vocoder",
    chord: "chord",
    follower: "follower",
    chorus: "chorus",
    flanger: "flanger",
    phaser: "phaser",
    ensemble: "ensemble",
    tremolo: "tremolo",
    reverb: "reverb",
}
