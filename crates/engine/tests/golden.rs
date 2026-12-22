//! Does every effect still sound as it did? A fixed voice-like sound goes
//! through each, and the output is compared bit for bit with the output of
//! release 1.0.3 (the voices tuned by ear, by blind listening): any change,
//! even one too small to see in a test of its own, shows here. A change
//! meant to change the sound updates the fingerprint below, saying why in
//! its commit.

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};
use serde_json::{Value, json};

const RATE: u32 = 48_000;
const BLOCK: usize = 480;

/// Glottal pulses with a slow glide and vibrato, through two formants,
/// with breath noise, phrases and pauses: something a voice effect works on.
fn voice(seconds: f32) -> Vec<f32> {
    let frames = (RATE as f32 * seconds) as usize;
    let mut seed = 0x2468_ace1u32;
    let mut phase = 0.0f32;
    let (mut f1, mut f2) = ([0.0f32; 2], [0.0f32; 2]);
    let mut out = Vec::with_capacity(frames * 2);
    for n in 0..frames {
        let t = n as f32 / RATE as f32;
        let pitch = 120.0 + 25.0 * (std::f32::consts::TAU * 0.35 * t).sin() + 3.0 * (std::f32::consts::TAU * 5.5 * t).sin();
        phase += pitch / RATE as f32;
        let pulse = if phase >= 1.0 {
            phase -= 1.0;
            1.0
        } else {
            0.0
        };
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let breath = (seed as f32 / u32::MAX as f32 - 0.5) * 0.02;
        // Phrases of 1.2 s with 0.3 s pauses.
        let place = t % 1.5;
        let on = if place < 1.2 { (place / 0.03).min(1.0) * ((1.2 - place) / 0.05).min(1.0) } else { 0.0 };
        let x = pulse * on + breath * (0.3 + on);
        // Two resonators: about 700 Hz and 1200 Hz.
        let resonate = |state: &mut [f32; 2], hz: f32, r: f32, x: f32| {
            let c = 2.0 * r * (std::f32::consts::TAU * hz / RATE as f32).cos();
            let y = x + c * state[0] - r * r * state[1];
            state[1] = state[0];
            state[0] = y;
            y
        };
        let y = 0.06 * resonate(&mut f1, 700.0, 0.995, x) + 0.04 * resonate(&mut f2, 1200.0, 0.993, x);
        out.extend([y, y]);
    }
    out
}

fn effects() -> Vec<(&'static str, Value)> {
    vec![
        ("woman", json!({ "type": "voice", "character": "woman" })),
        ("man", json!({ "type": "voice", "character": "man" })),
        ("child", json!({ "type": "voice", "character": "child" })),
        ("robot", json!({ "type": "voice", "character": "robot" })),
        ("radio", json!({ "type": "voice", "character": "radio" })),
        ("demon", json!({ "type": "voice", "character": "demon" })),
        ("pitch -4", json!({ "type": "pitch", "semitones": -4.0 })),
        ("pitch +7", json!({ "type": "pitch", "semitones": 7.0 })),
        ("eq", json!({ "type": "eq", "enabled": true, "preamp_db": -2.0, "bands": [ { "kind": "low_shelf", "freq": 120.0, "gain_db": 4.0, "q": 0.7 }, { "kind": "peak", "freq": 1000.0, "gain_db": -5.0, "q": 1.4 }, { "kind": "high_pass", "freq": 60.0, "q": 0.7, "slope_db": 24 } ] })),
        ("compressor", json!({ "type": "compressor", "threshold_db": -30.0, "ratio": 4.0 })),
        // A meter changes nothing: its fingerprint is the input's own.
        ("meter", json!({ "type": "meter" })),
        ("multiband", json!({ "type": "multiband" })),
        ("limiter", json!({ "type": "limiter", "ceiling_db": -12.0, "gain_db": 6.0 })),
        ("echo", json!({ "type": "echo", "wet_db": -6.0, "taps": [ { "time_ms": 180.0, "feedback": 0.4, "lowpass_hz": 5000.0 } ] })),
        ("denoise", json!({ "type": "denoise" })),
        ("declick", json!({ "type": "declick" })),
        ("gate", json!({ "type": "gate", "threshold_db": -40.0 })),
        ("spectral", json!({ "type": "spectral" })),
        ("amp crunch", json!({"type": "amp"})),
        ("strip plain", json!({ "type": "strip" })),
        ("strip own", json!({ "type": "strip", "body_db": 3.0, "clean_db": 2.5, "presence_db": 0.5, "air_db": 2.5, "tube": 0.5, "density": 0.45 })),
        ("light chorus", json!({ "type": "modulation" })),
        ("robot vocoder", json!({ "type": "voice_synth", "mode": "vocoder" })),
        ("synth lead", json!({ "type": "voice_synth" })),
        ("reverb room", json!({ "type": "reverb" })),
        ("tape", json!({ "type": "tape" })),
    ]
}


/// The fingerprint of each output: FNV-1a over the bits of every sample.
const HEARD: [(&str, u64); 25] = [
    ("woman", 0xdfa3c5aac558d2ff),
    ("man", 0xcdf49ef4d327974d),
    ("child", 0xe7909db99bf62eb7),
    ("robot", 0x9cf4929690785f6b),
    ("radio", 0x1cd38b854d44c79d),
    ("demon", 0x38aefc73dd44310d),
    ("pitch -4", 0x449569d906d328e3),
    ("pitch +7", 0xb833ad2171e2686b),
    ("eq", 0xece4392e5567d2b3),
    ("compressor", 0x9bf51c68f3367db3),
    ("multiband", 0x2dc7ad2d09778181),
    ("limiter", 0x299900dfd6cd4c1f),
    ("echo", 0xd57e95f22084f871),
    ("denoise", 0xee52cf6bf3300bef),
    ("declick", 0x9189c3e5cae7af2d),
    ("gate", 0x6ff68e684ae6ee1f),
    ("spectral", 0xd08c2f2fb15718e7),
    ("strip plain", 0xdaccac9efa7640d5),
    ("strip own", 0xcd565587f72dfba1),
    ("amp crunch", 0x713b68553d78f5bf),
    ("light chorus", 0x6bb8c1b8a93a6078),
    ("robot vocoder", 0xc4821d97a932d92f),
    ("synth lead", 0xcba4e87515c7f33f),
    ("reverb room", 0x8eea22de3be4fa25),
    ("tape", 0xa59b2afff777cf73),
];

#[test]
fn every_effect_sounds_as_it_did() {
    let input = voice(4.0);
    let fingerprint = |audio: &[f32]| audio.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ u64::from(v.to_bits())).wrapping_mul(0x100_0000_01b3));
    let unchanged = fingerprint(&input);
    let mut changed = Vec::new();
    for (name, effect) in effects() {
        let effect: Effect = serde_json::from_value(effect).unwrap();
        let spec: ChainSpec = serde_json::from_value(json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).unwrap();
        let shared = ChainShared::new();
        shared.set(&spec);
        let mut state = ChainState::new(RATE);
        state.prepare(&shared);
        let mut audio = input.clone();
        for block in audio.chunks_mut(BLOCK * 2) {
            state.process(&shared, block);
        }
        let heard = fingerprint(&audio);
        let was = if name == "meter" { Some(unchanged) } else { HEARD.iter().find(|(n, _)| *n == name).map(|(_, h)| *h) };
        if was != Some(heard) {
            changed.push(format!("{name}: was {was:016x?}, now {heard:016x}"));
        }
    }
    assert!(changed.is_empty(), "{}", changed.join("
"));
}
