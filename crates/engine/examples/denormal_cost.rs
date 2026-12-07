//! How much slower effects run on a sound that dies away into near silence
//! (where numbers too small to matter appear), with and without the
//! processor told to treat them as zero:
//! `cargo run --release --example denormal_cost`.

use std::time::Instant;

use linemix_engine::{
    ChainShared, ChainSpec, ChainState, CompressorSpec, DenoiseSpec, EchoSpec, Effect, EqSpec, Slot, VoiceCharacter, VoiceSpec,
};

fn chain() -> ChainSpec {
    let effects = [
        Effect::Denoise(DenoiseSpec::default()),
        Effect::Eq(EqSpec::default()),
        Effect::Compressor(CompressorSpec::default()),
        Effect::Echo(EchoSpec::default()),
        Effect::Voice(VoiceSpec { character: VoiceCharacter::Woman, ..VoiceSpec::default() }),
    ];
    ChainSpec {
        slots: effects
            .into_iter()
            .enumerate()
            .map(|(i, effect)| Slot { id: i as u64 + 1, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() })
            .collect(),
    }
}

/// A second of voice, then a slow fade far below anything audible.
fn sound(rate: u32) -> Vec<f32> {
    let frames = rate as usize * 4;
    (0..frames)
        .flat_map(|n| {
            let t = n as f32 / rate as f32;
            let voice: f32 = (1..15).map(|h| (std::f32::consts::TAU * 150.0 * h as f32 * t).sin() / h as f32).sum::<f32>() * 0.2;
            let fade = if t < 1.0 { 1.0 } else { (-(t - 1.0) * 30.0).exp() };
            [voice * fade, voice * fade]
        })
        .collect()
}

fn measure(rate: u32) -> (f64, f64) {
    let shared = ChainShared::new();
    shared.set(&chain());
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    let mut audio = sound(rate);
    let block = (rate / 100) as usize * 2;
    let (mut loud, mut quiet) = (0.0f64, 0.0f64);
    for (n, chunk) in audio.chunks_mut(block).enumerate() {
        let started = Instant::now();
        state.process(&shared, chunk);
        let took = started.elapsed().as_secs_f64();
        // The first second, and the last second (deep in the fade).
        if n < 100 {
            loud = loud.max(took);
        } else if n >= 300 {
            quiet = quiet.max(took);
        }
    }
    (loud * 1000.0, quiet * 1000.0)
}

fn main() {
    let rate = 48_000;
    let (loud, quiet) = measure(rate);
    println!("as is:              slowest 10 ms block while speaking {loud:.2} ms, in the silence after {quiet:.2} ms");
    #[cfg(target_arch = "x86_64")]
    #[allow(deprecated)]
    unsafe {
        use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
        _mm_setcsr(_mm_getcsr() | 0x8040);
    }
    let (loud, quiet) = measure(rate);
    println!("tiny numbers as 0:  slowest 10 ms block while speaking {loud:.2} ms, in the silence after {quiet:.2} ms");
}
