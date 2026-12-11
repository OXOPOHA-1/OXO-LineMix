//! Does an effect give the same sound however the line cuts the sound into
//! blocks? Windows hands sound over in pieces of whatever length; an effect
//! that changes with how the sound is cut would crackle at random moments
//! that no test with even blocks shows:
//! `cargo run --release --example blocks_check -- <config.json> <block id>`.

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};

fn find_chain(value: &serde_json::Value, id: u64) -> Option<ChainSpec> {
    for group in ["sources", "sinks", "cables", "links", "blocks"] {
        for item in value[group].as_array().into_iter().flatten() {
            if item["id"].as_u64() == Some(id) {
                return serde_json::from_value(item["fx"].clone()).ok();
            }
        }
    }
    None
}

/// A voice-like sound that comes and goes over a little noise.
fn sound(rate: u32, seconds: usize) -> Vec<f32> {
    let mut seed = 12345u32;
    (0..rate as usize * seconds)
        .flat_map(|n| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 9) as f32 / (1 << 23) as f32 - 0.5;
            let t = n as f32 / rate as f32;
            let swell = (0.5 + 0.5 * (std::f32::consts::TAU * 0.7 * t).sin()).powi(2);
            let voice: f32 = (1..30).map(|k| (std::f32::consts::TAU * 140.0 * k as f32 * t).sin() / k as f32).sum();
            let v = 0.2 * swell * voice + 0.002 * noise;
            [v, v * 0.9]
        })
        .collect()
}

fn run(spec: &ChainSpec, input: &[f32], rate: u32, sizes: &mut dyn FnMut() -> usize) -> Vec<f32> {
    let shared = ChainShared::new();
    shared.set(spec);
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    let mut audio = input.to_vec();
    let mut at = 0;
    while at < audio.len() {
        let frames = sizes().max(1);
        let end = (at + frames * 2).min(audio.len());
        state.process(&shared, &mut audio[at..end]);
        at = end;
    }
    audio
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&arguments[0]).expect("config")).expect("json");
    let spec = find_chain(&value, arguments[1].parse().expect("id")).expect("no chain");
    for rate in [48_000u32, 44_100] {
        let input = sound(rate, 6);
        println!("at {rate} Hz: the largest difference between even 10 ms blocks and blocks of random length");
        for (index, slot) in spec.slots.iter().enumerate() {
            if matches!(slot.effect, Effect::Plugin(_)) {
                continue;
            }
            let mut one = slot.clone();
            one.enabled = true;
            let alone = ChainSpec::from_slots(vec![one]);
            let even = run(&alone, &input, rate, &mut || rate as usize / 100);
            let mut seed = 777u32;
            let ragged = run(&alone, &input, rate, &mut || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // Mostly ordinary pieces, now and then a tiny or a long one.
                match seed >> 28 {
                    0 => 1 + (seed >> 8) as usize % 8,
                    1 => 1500 + (seed >> 8) as usize % 1000,
                    _ => 100 + (seed >> 8) as usize % 900,
                }
            });
            let (mut worst, mut at) = (0.0f32, 0usize);
            for (n, (a, b)) in even.iter().zip(&ragged).enumerate() {
                if (a - b).abs() > worst {
                    worst = (a - b).abs();
                    at = n;
                }
            }
            let kind = match &slot.effect {
                Effect::Eq(_) => "eq",
                Effect::Compressor(_) => "compressor",
                Effect::Denoise(_) => "denoise",
                Effect::Multiband(_) => "multiband",
                Effect::Voice(_) => "voice",
                _ => "other",
            };
            println!(
                "  {:>2} {kind:<10} {}",
                index + 1,
                if worst == 0.0 { "identical".to_owned() } else { format!("differs by {:.1} dB at {:.3} s", 20.0 * worst.log10(), (at / 2) as f32 / rate as f32) }
            );
        }
    }
}
