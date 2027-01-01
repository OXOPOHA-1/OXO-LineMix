//! Run a recording through a chain of effects taken from a configuration,
//! as a line would (10 ms blocks), and tell what came out past full scale
//! and where it clicks; then once more with every effect switched off and
//! on again and again, as a user clicking through them:
//! `cargo run --release --example chain_file -- <config.json> <block id> <in.wav> <out folder> [gain dB]`.
//! Plugins are left out: they are not ours to run here.

use std::io::Write;

use linemix_engine::dsp::Guard;
use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};

fn read_wav(path: &str) -> (Vec<f32>, u32, usize) {
    let bytes = std::fs::read(path).expect("read the recording");
    let (mut at, mut rate, mut channels, mut samples) = (12usize, 0u32, 0usize, Vec::new());
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        if id == b"fmt " {
            channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
        } else if id == b"data" {
            samples = body.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        }
        at += 8 + size + size % 2;
    }
    (samples, rate, channels)
}

fn write_wav(path: &str, stereo: &[f32], rate: u32) {
    let data: Vec<u8> = stereo.iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut head = Vec::new();
    head.extend_from_slice(b"RIFF");
    head.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    head.extend_from_slice(&16u32.to_le_bytes());
    head.extend_from_slice(&3u16.to_le_bytes());
    head.extend_from_slice(&2u16.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&(rate * 8).to_le_bytes());
    head.extend_from_slice(&8u16.to_le_bytes());
    head.extend_from_slice(&32u16.to_le_bytes());
    head.extend_from_slice(b"data");
    head.extend_from_slice(&(data.len() as u32).to_le_bytes());
    let mut file = std::fs::File::create(path).expect("create");
    file.write_all(&head).and_then(|()| file.write_all(&data)).expect("write");
}

/// Times (s) of samples that jump far more than those around them.
fn clicks(mono: &[f32], rate: u32) -> Vec<f32> {
    let steps: Vec<f32> = mono.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
    let around = 48;
    let mut found = Vec::new();
    let mut last = 0usize;
    for n in around..steps.len().saturating_sub(around) {
        let local = (steps[n - around..n + around].iter().map(|v| v * v).sum::<f32>() / (2 * around) as f32).sqrt();
        if local > 1e-4 && steps[n] > 8.0 * local && n > last + 480 {
            found.push(n as f32 / rate as f32);
            last = n;
        }
    }
    found
}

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

struct Outcome {
    peak: f32,
    over: usize,
    clicks: Vec<f32>,
}

fn run(spec: &ChainSpec, stereo: &[f32], rate: u32, toggle_every: Option<usize>, name: &str, folder: &str) -> Outcome {
    let shared = ChainShared::new();
    shared.set(spec);
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    let mut audio = stereo.to_vec();
    let block = (rate / 100) as usize * 2;
    let mut toggled = spec.clone();
    for (n, chunk) in audio.chunks_mut(block).enumerate() {
        if let Some(every) = toggle_every
            && n % every == 0
            && n > 0
        {
            // One effect after another goes off, then on again.
            let enabled: Vec<usize> = (0..spec.slots.len()).filter(|i| spec.slots[*i].enabled).collect();
            let which = enabled[(n / every / 2) % enabled.len()];
            toggled.slots[which].enabled = !toggled.slots[which].enabled;
            shared.set(&toggled);
        }
        state.process(&shared, chunk);
    }
    write_wav(&format!("{folder}/{name}-raw.wav"), &audio, rate);
    let peak = audio.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let over = audio.iter().filter(|v| v.abs() > 1.0).count();
    // What the output delivers: held below full scale by the guard, or,
    // as before it, cut off there.
    let delivered: Vec<f32> = if std::env::var_os("CUT").is_some() {
        audio.iter().map(|v| v.clamp(-1.0, 1.0)).collect()
    } else {
        let mut guard = Guard::new(rate);
        // FOLDED: as into a cable that carries a voice.
        guard.hold_folded(std::env::var_os("FOLDED").is_some());
        let mut held = audio.clone();
        for chunk in held.chunks_mut(block) {
            guard.run(chunk);
        }
        held
    };
    let mono: Vec<f32> = delivered.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect();
    write_wav(&format!("{folder}/{name}.wav"), &delivered, rate);
    Outcome { peak, over, clicks: clicks(&mono, rate) }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [config, block, input, folder, rest @ ..] = arguments.as_slice() else {
        eprintln!("usage: chain_file <config.json> <block id> <in.wav> <out folder> [gain dB]");
        std::process::exit(2);
    };
    let gain_db: f32 = rest.first().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(config).expect("read config")).expect("parse config");
    let mut spec = find_chain(&value, block.parse().expect("block id")).expect("no chain with that id");
    spec.slots.retain(|slot| !matches!(slot.effect, Effect::Plugin(_)));
    let (samples, rate, channels) = read_wav(input);
    let gain = 10f32.powf(gain_db / 20.0);
    let stereo: Vec<f32> = match channels {
        1 => samples.iter().flat_map(|v| [*v * gain, *v * gain]).collect(),
        _ => samples.chunks_exact(channels).flat_map(|f| [f[0] * gain, f[1] * gain]).collect(),
    };
    let mono: Vec<f32> = stereo.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect();
    let before = clicks(&mono, rate);
    let in_peak = stereo.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    println!("in: peak {:.1} dBFS, {} clicks of its own", 20.0 * in_peak.log10(), before.len());
    let report = |name: &str, outcome: &Outcome| {
        let new: Vec<String> =
            outcome.clicks.iter().filter(|t| !before.iter().any(|b| (*b - **t).abs() < 0.06)).map(|t| format!("{t:.2}")).collect();
        println!(
            "{name:<28} peak {:+5.1} dBFS, {:>6} samples past full scale, {:>3} new clicks {}",
            20.0 * outcome.peak.max(1e-9).log10(),
            outcome.over,
            new.len(),
            new.iter().take(10).cloned().collect::<Vec<_>>().join(" ")
        );
    };
    // The whole chain, then the chain up to each effect.
    report("whole chain", &run(&spec, &stereo, rate, None, "whole", folder));
    // LINEMIX_CHAIN_QUICK: besides the whole chain, only what reaches the
    // first voice effect, to compare its input with the result.
    if std::env::var_os("LINEMIX_CHAIN_QUICK").is_some() {
        let mut part = spec.clone();
        if let Some(at) = part.slots.iter().position(|slot| matches!(slot.effect, Effect::Voice(_))) {
            part.slots.truncate(at);
            report("before the voice", &run(&part, &stereo, rate, None, "before-voice", folder));
        }
        return;
    }
    for upto in 1..=spec.slots.len() {
        let mut part = spec.clone();
        part.slots.truncate(upto);
        if !part.slots[upto - 1].enabled {
            continue;
        }
        let kind = format!("{:?}", std::mem::discriminant(&part.slots[upto - 1].effect));
        let label = match &part.slots[upto - 1].effect {
            Effect::Eq(_) => "eq",
            Effect::Compressor(_) => "compressor",
            Effect::Denoise(_) => "denoise",
            Effect::Multiband(_) => "multiband",
            Effect::Voice(_) => "voice",
            _ => kind.as_str(),
        };
        report(&format!("up to {upto} ({label})"), &run(&part, &stereo, rate, None, &format!("upto{upto}"), folder));
    }
    report("whole, toggling every 0.3 s", &run(&spec, &stereo, rate, Some(30), "toggling", folder));
}
