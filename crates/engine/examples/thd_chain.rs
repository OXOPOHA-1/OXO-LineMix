//! How much dirt (sound that was not in what came in) each effect of a chain
//! adds to a clean tone, alone, at a quiet, a middle and a loud level:
//! `cargo run --release --example thd_chain -- <config.json> <block id>`.
//! A clean effect leaves only the tone; one that rasps adds harmonics.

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

/// One period of a vowel: every harmonic of `hz` up to 6 kHz, shaped by
/// three formants. Repeated, it is exactly periodic.
fn vowel(hz: f32, rate: u32) -> Vec<f32> {
    let period = (rate as f32 / hz).round() as usize;
    let formant = |f: f32| -> f32 {
        [(700.0f32, 1.0f32), (1200.0, 0.5), (2600.0, 0.25)].iter().map(|(c, a)| a / (1.0 + ((f - c) / 120.0).powi(2))).sum::<f32>() + 0.02
    };
    (0..period)
        .map(|n| {
            (1..)
                .map(|k| k as f32 * hz)
                .take_while(|f| *f < 6000.0)
                .enumerate()
                .map(|(i, f)| formant(f) * (std::f32::consts::TAU * f * n as f32 / rate as f32 + i as f32 * 0.7).sin())
                .sum()
        })
        .collect()
}

/// What changes from one period to the next, in dB below the sound: a
/// steady vowel comes out of a clean effect as steady as it went in, so
/// all of it is rasp, flutter or crackle.
fn unsteady(mono: &[f32], period: usize) -> f32 {
    let (mut moved, mut all) = (0.0f64, 0.0f64);
    for n in period..mono.len() {
        let step = f64::from(mono[n] - mono[n - period]);
        moved += step * step / 2.0;
        all += f64::from(mono[n]) * f64::from(mono[n]);
    }
    (10.0 * (moved / all.max(1e-20)).log10()) as f32
}

fn run(spec: &ChainSpec, level_db: f32, hz: f32, rate: u32) -> (f32, f32) {
    let shared = ChainShared::new();
    shared.set(spec);
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    let seconds = 4;
    let wave = vowel(hz, rate);
    let peak = wave.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let amplitude = 10f32.powf(level_db / 20.0) / peak;
    let mut audio: Vec<f32> = (0..rate as usize * seconds)
        .flat_map(|n| {
            let v = amplitude * wave[n % wave.len()];
            [v, v]
        })
        .collect();
    for block in audio.chunks_mut(rate as usize / 100 * 2) {
        state.process(&shared, block);
    }
    let last: Vec<f32> = audio[audio.len() - rate as usize * 2..].iter().step_by(2).copied().collect();
    let peak = last.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    (20.0 * peak.max(1e-9).log10(), unsteady(&last, wave.len()))
}

fn label(effect: &Effect) -> &'static str {
    match effect {
        Effect::Eq(_) => "eq",
        Effect::Compressor(_) => "compressor",
        Effect::Denoise(_) => "denoise",
        Effect::Multiband(_) => "multiband",
        Effect::Voice(_) => "voice",
        Effect::Gate(_) => "gate",
        Effect::Limiter(_) => "limiter",
        Effect::Leveller(_) => "leveller",
        Effect::Plugin(_) => "plugin",
        _ => "other",
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&arguments[0]).expect("config")).expect("json");
    let spec = find_chain(&value, arguments[1].parse().expect("id")).expect("no chain");
    let rate = 48_000;
    let hz = 150.0;
    println!("a steady {hz} Hz vowel through each effect alone; dirt is what changes from period to period");
    for (index, slot) in spec.slots.iter().enumerate() {
        if matches!(slot.effect, Effect::Plugin(_)) {
            continue;
        }
        let mut one = slot.clone();
        one.enabled = true;
        let alone = ChainSpec::from_slots(vec![one]);
        let mut line = format!("{:>2} {:<10} {}", index + 1, label(&slot.effect), if slot.enabled { "on " } else { "off" });
        for level in [-45.0, -30.0, -15.0] {
            let (out, dirt) = run(&alone, level, hz, rate);
            line += &format!(" | in {level:>3.0} → out {out:>+6.1} dirt {dirt:>6.1} dB");
        }
        println!("{line}");
    }
    let mut on = spec.clone();
    on.slots.retain(|slot| !matches!(slot.effect, Effect::Plugin(_)));
    let mut line = "   whole chain (as switched)".to_owned();
    for level in [-45.0, -30.0, -15.0] {
        let (out, dirt) = run(&on, level, hz, rate);
        line += &format!(" | in {level:>3.0} → out {out:>+6.1} dirt {dirt:>6.1} dB");
    }
    println!("{line}");
}
