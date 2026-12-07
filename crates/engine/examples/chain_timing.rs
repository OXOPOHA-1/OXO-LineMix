//! How long a chain of effects from a configuration takes per 10 ms block,
//! plugins included, over a stretch of time: the typical block, the slow
//! ones, and the slowest. A block that takes longer than the line's cushion
//! leaves a gap in the sound:
//! `cargo run --release --example chain_timing -- <config.json> <block id> [seconds]`.

use std::time::{Duration, Instant};

use linemix_engine::{ChainShared, ChainSpec, ChainState};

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

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&arguments[0]).expect("config")).expect("json");
    let spec = find_chain(&value, arguments[1].parse().expect("id")).expect("no chain");
    let seconds: u64 = arguments.get(2).and_then(|v| v.parse().ok()).unwrap_or(30);
    let rate = 48_000u32;
    let shared = ChainShared::new();
    shared.set(&spec);
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    // A voice-like sound that comes and goes, with a little noise.
    let mut seed = 1u32;
    let mut phase = 0.0f32;
    let block = rate as usize / 100;
    let mut audio = vec![0.0f32; block * 2];
    // Plugins load on a thread of their own: give them a moment.
    let warm = Instant::now();
    while warm.elapsed() < Duration::from_secs(2) {
        state.process(&shared, &mut audio);
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut took = Vec::new();
    let start = Instant::now();
    let mut next = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let t = start.elapsed().as_secs_f32();
        let swell = (0.5 + 0.5 * (t * 1.3).sin()).powi(2);
        for frame in audio.chunks_exact_mut(2) {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            phase = (phase + 140.0 / rate as f32).fract();
            let voice: f32 = (1..20).map(|k| (std::f32::consts::TAU * phase * k as f32).sin() / k as f32).sum();
            let value = 0.15 * swell * voice + 0.003 * ((seed >> 9) as f32 / (1 << 23) as f32 - 0.5);
            frame[0] = value;
            frame[1] = value;
        }
        let began = Instant::now();
        state.process(&shared, &mut audio);
        took.push(began.elapsed().as_secs_f64() * 1000.0);
        // In real time, as a line runs.
        next += Duration::from_millis(10);
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    took.sort_by(f64::total_cmp);
    let at = |share: f64| took[((took.len() - 1) as f64 * share) as usize];
    println!(
        "{} blocks of 10 ms: typical {:.2} ms, 99% under {:.2} ms, 99.9% under {:.2} ms, slowest {:.2} ms; over 5 ms: {}, over 10 ms: {}",
        took.len(),
        at(0.5),
        at(0.99),
        at(0.999),
        took[took.len() - 1],
        took.iter().filter(|t| **t > 5.0).count(),
        took.iter().filter(|t| **t > 10.0).count()
    );
}
