//! Run the click suppressor over a recording and say what it did:
//! `cargo run --release --example declick_file -- <in.wav> <out.wav> [sensitivity 0..1] [depth dB]`.
//!
//! The recording is read as 32-bit float WAV (mono or stereo). Besides the
//! cleaned file, it lists the sudden sounds found in the recording by a
//! plain detector of its own (a sharp rise of the level above 2 kHz), and
//! whether the suppressor did anything at each of them: the way to see
//! which knocks and clicks it lets through.

use std::io::Write;

use linemix_engine::{ChainShared, ChainSpec, ChainState, DeclickSpec, Effect, Slot};

fn read_wav(path: &str) -> (Vec<f32>, u32, usize) {
    let bytes = std::fs::read(path).expect("read the recording");
    assert!(&bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE", "not a WAV file");
    let (mut at, mut rate, mut channels, mut samples) = (12usize, 0u32, 0usize, Vec::new());
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        if id == b"fmt " {
            channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let bits = u16::from_le_bytes([body[14], body[15]]);
            assert_eq!(bits, 32, "32-bit float wanted");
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
    let mut file = std::fs::File::create(path).expect("create the output");
    file.write_all(&head).and_then(|()| file.write_all(&data)).expect("write the output");
}

/// Sudden sounds: times (s) where the level above about 2 kHz in 1 ms jumps
/// far above what it was over the 50 ms before, and how far (dB).
fn onsets(mono: &[f32], rate: u32) -> Vec<(f32, f32)> {
    // A plain first-order high pass at about 2 kHz.
    let a = (-2.0 * std::f32::consts::PI * 2000.0 / rate as f32).exp();
    let (mut previous_in, mut previous_out) = (0.0f32, 0.0f32);
    let high: Vec<f32> = mono
        .iter()
        .map(|x| {
            let y = a * (previous_out + x - previous_in);
            previous_in = *x;
            previous_out = y;
            y
        })
        .collect();
    let step = (rate / 1000) as usize;
    let energy: Vec<f32> = high.chunks(step).map(|c| c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32 + 1e-12).collect();
    let mut found = Vec::new();
    let mut quiet_until = 0usize;
    for i in 50..energy.len() {
        if i < quiet_until {
            continue;
        }
        let mut before: Vec<f32> = energy[i - 50..i - 2].to_vec();
        before.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let floor = before[before.len() / 2];
        let rise = 10.0 * (energy[i] / floor).log10();
        if rise > 15.0 && energy[i] > 1e-7 {
            found.push((i as f32 / 1000.0, rise));
            // One sound, one entry.
            quiet_until = i + 60;
        }
    }
    found
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (Some(input), Some(output)) = (arguments.first(), arguments.get(1)) else {
        eprintln!("usage: declick_file <in.wav> <out.wav> [sensitivity 0..1] [depth dB]");
        std::process::exit(2);
    };
    let sensitivity: f32 = arguments.get(2).and_then(|v| v.parse().ok()).unwrap_or(DeclickSpec::default().sensitivity);
    let depth_db: f32 = arguments.get(3).and_then(|v| v.parse().ok()).unwrap_or(DeclickSpec::default().depth_db);
    let (samples, rate, channels) = read_wav(input);
    let stereo: Vec<f32> = match channels {
        1 => samples.iter().flat_map(|v| [*v, *v]).collect(),
        _ => samples.chunks_exact(channels).flat_map(|f| [f[0], f[1]]).collect(),
    };
    let mono: Vec<f32> = stereo.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect();

    let shared = ChainShared::new();
    shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Declick(DeclickSpec { sensitivity, depth_db }), key_id: 0, key: None, key_mode: Default::default() }]));
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    // Blocks of 10 ms, as a line runs; what was turned down in each.
    let block = (rate / 100) as usize * 2;
    let mut out = stereo.clone();
    let mut reduction = Vec::new();
    let mut acted: Vec<(f32, f32)> = Vec::new();
    for (n, chunk) in out.chunks_mut(block).enumerate() {
        state.process(&shared, chunk);
        shared.take_reduction(&mut reduction);
        let db = reduction.first().copied().unwrap_or(0.0);
        if db > 1.0 {
            acted.push((n as f32 * 0.01, db));
        }
    }
    write_wav(output, &out, rate);

    // What each sudden sound came out as: its energy over 40 ms, before and
    // after (the cleaned sound is 5 ms late), all of it and above 2 kHz.
    let found = onsets(&mono, rate);
    let out_mono: Vec<f32> = out.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect();
    let late = (rate as f32 * 0.005) as usize;
    let span = (rate as f32 * 0.04) as usize;
    let energy = |signal: &[f32], from: usize| signal[from.min(signal.len())..(from + span).min(signal.len())].iter().map(|v| v * v).sum::<f32>() + 1e-12;
    let verbose = std::env::var_os("VERBOSE").is_some();
    let mut drops: Vec<f32> = Vec::new();
    if verbose {
        println!("time s   rise dB   quieter dB");
    }
    for (time, rise) in &found {
        let at = (*time * rate as f32) as usize;
        let quieter = 10.0 * (energy(&mono, at) / energy(&out_mono, at + late)).log10();
        drops.push(quieter);
        if verbose {
            println!("{time:7.3}   {rise:6.1}   {quieter:6.1}");
        }
    }
    let mut sorted = drops.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let share = |db: f32| drops.iter().filter(|d| **d >= db).count() as f32 / drops.len().max(1) as f32 * 100.0;
    println!(
        "sudden sounds: {}  quieter by: median {:.1} dB, >=3 dB {:.0}%, >=10 dB {:.0}%, >=20 dB {:.0}%  (blocks acted on: {})",
        found.len(),
        sorted.get(sorted.len() / 2).copied().unwrap_or(0.0),
        share(3.0),
        share(10.0),
        share(20.0),
        acted.len()
    );
}
