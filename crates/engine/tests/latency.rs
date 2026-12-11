//! Is the delay an effect says it adds the delay it adds? The chain
//! reports it to the rest of the program (lines kept in step, the latency
//! shown), so a wrong figure puts lines out of step. Noise goes through each
//! effect with a setting that leaves it recognisable; the delay is where the
//! output matches the input best. `LATENCY_REPORT=1` prints each.

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};
use serde_json::{Value, json};

const RATE: u32 = 48_000;
const BLOCK: usize = 480;

#[path = "common/convolution.rs"]
mod convolution;

#[test]
fn a_loaded_convolution_delays_both_channels_by_its_reported_block() {
    let (shared, mut state) = convolution::loaded();
    let delay = state.latency();
    assert_eq!(delay, 256);
    let effect: Effect = serde_json::from_value(json!({ "type": "convolve", "path": "room.wav", "auto_level": false })).unwrap();
    assert_eq!(effect.latency_ms(), 5.3);
    let input = noise(4 * BLOCK);
    let mut output = input.clone();
    for block in output.chunks_mut(BLOCK * 2) {
        state.process(&shared, block);
    }
    for (i, sample) in output.into_iter().enumerate() {
        let expected = i.checked_sub(delay * 2).map_or(0.0, |at| 0.5 * input[at]);
        assert!((sample - expected).abs() < 1e-6, "sample {i}: {sample} against {expected}");
    }
}

fn noise(frames: usize) -> Vec<f32> {
    let mut seed = 0x1234_5678u32;
    let mut low = 0.0f32;
    (0..frames)
        .flat_map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let white = seed as f32 / u32::MAX as f32 - 0.5;
            // A little darker than white: like a voice, and the match is
            // still sharp.
            low = 0.6 * white + 0.4 * low;
            let v = 0.5 * low;
            [v, v]
        })
        .collect()
}

/// The delay measured and the delays claimed: by the chain as it runs, in
/// frames, and by the setting, in milliseconds.
fn measure(effect: &Value) -> (usize, usize, f32) {
    let effect: Effect = serde_json::from_value(effect.clone()).expect("the setting reads");
    let claimed_ms = effect.latency_ms();
    let spec: ChainSpec = serde_json::from_value(json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).unwrap();
    let shared = ChainShared::new();
    shared.set(&spec);
    let mut state = ChainState::new(RATE);
    state.prepare(&shared);
    let input = noise(RATE as usize);
    let mut out = input.clone();
    for block in out.chunks_mut(BLOCK * 2) {
        state.process(&shared, block);
    }
    let claimed = state.latency();
    // The best match, over the second half (whatever the effect does at
    // first has settled), at every delay up to twice the claim and more.
    let from = RATE as usize / 2;
    let most = (claimed * 2 + 2000).min(from);
    let mut best = (0usize, f64::MIN);
    for lag in 0..=most {
        let score: f64 = (from..RATE as usize).map(|n| f64::from(out[n * 2]) * f64::from(input[(n - lag) * 2])).sum();
        if score > best.1 {
            best = (lag, score);
        }
    }
    (best.0, claimed, claimed_ms)
}

/// Effects with a setting that leaves the noise recognisable.
fn effects() -> Vec<(&'static str, Value)> {
    vec![
        ("eq", json!({ "type": "eq", "enabled": true, "bands": [ { "kind": "peak", "freq": 1000.0, "gain_db": -3.0, "q": 1.0 } ] })),
        ("gate", json!({ "type": "gate", "threshold_db": -80.0 })),
        ("gate ahead", json!({ "type": "gate", "threshold_db": -80.0, "lookahead_ms": 5.0 })),
        ("compressor", json!({ "type": "compressor", "threshold_db": -30.0, "ratio": 2.0 })),
        ("compressor ahead", json!({ "type": "compressor", "threshold_db": -30.0, "ratio": 2.0, "lookahead_ms": 3.0 })),
        ("compressor x2", json!({ "type": "compressor", "threshold_db": -30.0, "ratio": 2.0, "oversampling": "x2" })),
        ("compressor x4", json!({ "type": "compressor", "threshold_db": -30.0, "ratio": 2.0, "oversampling": "x4", "lookahead_ms": 1.0 })),
        ("multiband", json!({ "type": "multiband" })),
        ("leveller", json!({ "type": "leveller" })),
        ("delay", json!({ "type": "delay", "left_ms": 25.0, "right_ms": 25.0 })),
        ("limiter", json!({ "type": "limiter", "ceiling_db": -1.0 })),
        ("limiter ahead", json!({ "type": "limiter", "ceiling_db": -1.0, "lookahead_ms": 4.0 })),
        ("limiter true peaks", json!({ "type": "limiter", "ceiling_db": -1.0, "lookahead_ms": 1.0, "true_peak": true })),
        ("denoise", json!({ "type": "denoise" })),
        ("declick", json!({ "type": "declick" })),
        ("stereo", json!({ "type": "stereo", "width": 1.2 })),
        ("pitch", json!({ "type": "pitch", "semitones": 0.0 })),
        ("pitch long", json!({ "type": "pitch", "semitones": 0.0, "window_ms": 80.0 })),
        ("spectral", json!({ "type": "spectral" })),
        ("amp", json!({"type": "amp", "channel": "clean", "input_volts": 0.1})),
        ("strip", json!({ "type": "strip", "density": 0.0 })),
        ("vocoder", json!({ "type": "voice_synth", "mode": "vocoder", "vocoder": { "mix": 0.5 } })),
        ("follower", json!({ "type": "voice_synth", "mode": "follower", "follower": { "mix": 0.5 } })),
        ("chorus", json!({ "type": "modulation", "mode": "chorus" })),
        ("flanger", json!({ "type": "modulation", "mode": "flanger" })),
        ("phaser", json!({ "type": "modulation", "mode": "phaser" })),
        ("ensemble", json!({ "type": "modulation", "mode": "ensemble" })),
        ("tremolo", json!({ "type": "modulation", "mode": "tremolo" })),
        ("reverb", json!({ "type": "reverb", "pre_delay_ms": 250.0 })),
    ]
}

#[test]
fn every_effect_adds_the_delay_it_says() {
    let report = std::env::var_os("LATENCY_REPORT").is_some();
    let mut wrong = Vec::new();
    for (name, effect) in effects() {
        let (measured, claimed, claimed_ms) = measure(&effect);
        if name == "amp" {
            assert_eq!(claimed, 43);
            assert_eq!(claimed_ms, 43.0 * 1000.0 / RATE as f32);
        }
        let claimed_frames_ms = claimed as f32 * 1000.0 / RATE as f32;
        let line = format!("{name}: measured {measured} frames, the chain says {claimed}, the setting says {claimed_ms:.2} ms ({claimed_frames_ms:.2} ms)");
        if report {
            println!("{line}");
        }
        // A frame either way for effects whose filters turn the phase a
        // little; the setting's figure within a frame's worth. The
        // multiband's crossovers and the channel strip's way up to twice
        // the rate and back hold nothing back but turn the phase (they are
        // filters that answer at once, not a buffer): the best match lands a
        // little later, under half a millisecond. The amp cabinet also turns
        // the phase after its fixed oversampling delay.
        let slack = if matches!(name, "multiband" | "strip" | "amp") { RATE as usize / 2000 } else { 1 };
        if measured.abs_diff(claimed) > slack || (claimed_ms - claimed_frames_ms).abs() > 1000.0 / RATE as f32 + 0.01 {
            wrong.push(line);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
