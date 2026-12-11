//! How much of one processor core the voice changer takes, character by
//! character: `cargo run --release --example voice_cost`.

use std::time::Instant;

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect, Slot, VoiceCharacter, VoiceSpec};

fn main() {
    for rate in [48_000u32, 96_000] {
        let seconds = 10.0;
        let frames = (rate as f32 * seconds) as usize;
        let mut audio: Vec<f32> = (0..frames)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let hz = 140.0 + 40.0 * (t * 2.0).sin();
                let value: f32 = (1..20).map(|h| (std::f32::consts::TAU * hz * h as f32 * t).sin() / h as f32).sum::<f32>() * 0.1;
                [value, value]
            })
            .collect();
        let cases: Vec<(String, VoiceSpec)> = std::iter::once(("pitch -5".to_owned(), VoiceSpec { pitch: -5.0, ..VoiceSpec::default() }))
            .chain(VoiceCharacter::ALL.iter().map(|c| (format!("{c:?}"), VoiceSpec { character: *c, shift: if *c == VoiceCharacter::Own { 3.0 } else { 0.0 }, ..VoiceSpec::default() })))
            .collect();
        for (name, spec) in cases {
            let shared = ChainShared::new();
            shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Voice(spec), key_id: 0, key: None, key_mode: Default::default() }]));
            let mut state = ChainState::new(rate);
            state.prepare(&shared);
            let block = (rate / 100) as usize * 2;
            let mut slowest = 0.0f64;
            let started = Instant::now();
            for chunk in audio.chunks_mut(block) {
                let one = Instant::now();
                state.process(&shared, chunk);
                slowest = slowest.max(one.elapsed().as_secs_f64());
            }
            let load = started.elapsed().as_secs_f64() / f64::from(seconds) * 100.0;
            // A 10 ms block must be done well within 10 ms.
            println!("{rate} Hz  {name:<12} {load:5.2}% of a core, slowest 10 ms block {:.2} ms", slowest * 1000.0);
        }
    }
}
