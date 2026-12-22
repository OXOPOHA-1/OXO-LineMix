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
        ("meter", json!({ "type": "meter" })),
        ("denoise", json!({ "type": "denoise" })),
        ("declick", json!({ "type": "declick" })),
        ("stereo", json!({ "type": "stereo", "width": 1.2 })),
        ("stereo bass", json!({ "type": "stereo", "width": 1.2, "mono_safe": true, "mono_below_hz": 120.0 })),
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
        ("tape", json!({ "type": "tape", "drive": 0.3 })),
    ]
}

#[test]
fn a_compared_chain_stays_in_step_with_itself_and_says_the_same_delay() {
    // A limiter that looks ahead 5 ms: compared, the chain plays its input
    // held back by those 5 ms, so the two takes line up at no lag at all,
    // and the delay the chain reports does not change.
    let spec: ChainSpec = serde_json::from_value(json!({ "slots": [
        { "id": 1, "enabled": true, "effect": { "type": "limiter", "ceiling_db": -1.0, "lookahead_ms": 5.0 } }
    ] }))
    .unwrap();
    let input = noise(RATE as usize);
    let play = |on: bool| {
        let shared = ChainShared::new();
        shared.set(&spec);
        shared.set_comparing(on);
        let mut state = ChainState::new(RATE);
        state.prepare(&shared);
        let mut out = input.clone();
        for block in out.chunks_mut(BLOCK * 2) {
            // The chain's window is open the whole time.
            shared.watch_compare();
            state.process(&shared, block);
        }
        (out, state.latency())
    };
    let ((effects, delay), (compared, compared_delay)) = (play(false), play(true));
    assert_eq!(delay, 240);
    assert_eq!(compared_delay, delay);
    let from = RATE as usize / 2;
    let score = |lag: isize| -> f64 {
        (from..RATE as usize - 200).map(|n| f64::from(effects[n * 2]) * f64::from(compared[(n as isize + lag) as usize * 2])).sum()
    };
    let best = (-100..=100).max_by(|a, b| score(*a).total_cmp(&score(*b))).unwrap();
    assert_eq!(best, 0);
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

#[test]
fn the_network_voice_comes_out_as_late_as_the_chain_says() {
    // Nothing of the waveform is left to match: the voice is made anew. Its
    // loudness follows the speaker's, though: syllables of uneven lengths
    // go in, and the rise and fall of what comes out must match theirs the
    // chain's delay later. And later by what the network itself takes to
    // answer such a sound: the published one alone, with nothing around it,
    // follows these syllables 5.0 ms late (real speech, over eleven
    // recordings, 0.1 ms late at the mean, from -2.5 to 2.5). To the frame
    // the delay is checked where the bare network can be reached: see
    // `it_is_the_bare_network_held_back_by_what_is_said_to_the_frame`.
    const ANSWERS_MS: f64 = 5.0;
    for rate in [44_100u32, 48_000, 96_000, 192_000] {
        let fs = f64::from(rate);
        let effect: Effect = serde_json::from_value(json!({ "type": "voice", "way": "network" })).unwrap();
        let claimed_ms = effect.latency_ms();
        let spec: ChainSpec = serde_json::from_value(json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).unwrap();
        let shared = ChainShared::new();
        shared.set(&spec);
        let mut state = ChainState::new(rate);
        state.prepare(&shared);
        let (mut phase, mut said, mut left, mut sounding, mut seed) = (0.0f64, 0.0f64, 0.0f64, false, 7u32);
        let input: Vec<f32> = (0..rate as usize * 4)
            .flat_map(|n| {
                left -= 1.0 / fs;
                if left <= 0.0 {
                    // The next syllable or gap, 60 to 180 ms.
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    left = 0.06 + 0.12 * f64::from(seed >> 16 & 0xff) / 255.0;
                    sounding = !sounding;
                }
                // Edges of some five milliseconds.
                said += ((if sounding { 1.0 } else { 0.0 }) - said) / (0.002 * fs);
                phase += (125.0 + 20.0 * (n as f64 / fs * 5.0).sin()) / fs;
                let v = (said * 0.12 * (1..30).map(|h| (std::f64::consts::TAU * f64::from(h) * phase).sin() / f64::from(h)).sum::<f64>()) as f32;
                [v, v]
            })
            .collect();
        let mut out = input.clone();
        for block in out.chunks_mut(rate as usize / 100 * 2) {
            state.process(&shared, block);
        }
        // Loudness every half a millisecond, over one period of the voice.
        let step = fs / 2000.0;
        let loudness = |sound: &[f32]| -> Vec<f64> {
            (0..7900)
                .map(|n| {
                    let from = (f64::from(n) * step) as usize;
                    sound[from * 2..(from + rate as usize / 125) * 2].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>().sqrt()
                })
                .collect()
        };
        let (came, went) = (loudness(&input), loudness(&out));
        let score = |lag: usize| {
            let pairs = || came[1000..7700].iter().zip(&went[1000 + lag..]);
            let count = 6700.0;
            let (a, b) = pairs().fold((0.0, 0.0), |(a, b), (x, y)| (a + x / count, b + y / count));
            let (ab, aa, bb) = pairs().fold((0.0, 0.0, 0.0), |(ab, aa, bb), (x, y)| (ab + (x - a) * (y - b), aa + (x - a).powi(2), bb + (y - b).powi(2)));
            ab / (aa * bb).sqrt()
        };
        let best = (0..200).max_by(|a, b| score(*a).total_cmp(&score(*b))).unwrap();
        let claimed = state.latency() as f64 * 1000.0 / fs;
        let heard = best as f64 / 2.0;
        if std::env::var_os("LATENCY_REPORT").is_some() {
            println!("network voice at {rate} Hz: the chain says {claimed:.2} ms, its loudness follows {heard:.1} ms later (match {:.2})", score(best));
        }
        assert!(score(best) > 0.8, "{rate} Hz: the loudness does not follow the voice");
        assert!((heard - claimed - ANSWERS_MS).abs() <= 1.5, "{rate} Hz: heard {heard} ms later, the chain says {claimed:.2}");
        assert!((f64::from(claimed_ms) - claimed).abs() < 0.05, "{rate} Hz: the setting says {claimed_ms} ms, the chain {claimed:.2}");
    }
}
