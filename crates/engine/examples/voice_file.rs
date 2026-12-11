//! Run a recording through "Voice and pitch" in every setting, as a line
//! would (10 ms blocks), write each result, and list the clicks found in
//! it that were not in the recording:
//! `cargo run --release --example voice_file -- <in.wav> <out folder>`.

use std::io::Write;

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect, Slot, VoiceCharacter, VoiceSpec};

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

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (Some(input), Some(folder)) = (arguments.first(), arguments.get(1)) else {
        eprintln!("usage: voice_file <in.wav> <out folder>");
        std::process::exit(2);
    };
    let (samples, rate, channels) = read_wav(input);
    let stereo: Vec<f32> = match channels {
        1 => samples.iter().flat_map(|v| [*v, *v]).collect(),
        _ => samples.chunks_exact(channels).flat_map(|f| [f[0], f[1]]).collect(),
    };
    let mono = |audio: &[f32]| audio.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect::<Vec<f32>>();
    let before = clicks(&mono(&stereo), rate);
    println!("in the recording: {} clicks", before.len());
    let mut cases: Vec<(String, VoiceSpec)> = vec![
        ("pitch-5".into(), VoiceSpec { pitch: -5.0, ..VoiceSpec::default() }),
        ("pitch+6".into(), VoiceSpec { pitch: 6.0, ..VoiceSpec::default() }),
    ];
    for character in VoiceCharacter::ALL {
        cases.push((format!("{character:?}").to_lowercase(), VoiceSpec { character, shift: if character == VoiceCharacter::Own { -4.0 } else { 0.0 }, ..VoiceSpec::default() }));
    }
    for formant in [-0.01f32, -0.03, 0.03] {
        cases.push((format!("own-timbre{formant:+}"), VoiceSpec { character: VoiceCharacter::Own, formant, ..VoiceSpec::default() }));
    }
    if std::env::var_os("ONLY_TIMBRE").is_some() {
        cases.retain(|(name, _)| name.starts_with("own-timbre"));
    }
    let stem = std::path::Path::new(input).file_stem().unwrap().to_string_lossy().into_owned();
    for (name, spec) in cases {
        let shared = ChainShared::new();
        shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Voice(spec), key_id: 0, key: None, key_mode: Default::default() }]));
        let mut state = ChainState::new(rate);
        state.prepare(&shared);
        let mut audio = stereo.clone();
        for block in audio.chunks_mut((rate / 100) as usize * 2) {
            state.process(&shared, block);
        }
        let after = clicks(&mono(&audio), rate);
        let new: Vec<String> = after.iter().filter(|t| !before.iter().any(|b| (*b - **t).abs() < 0.06)).map(|t| format!("{t:.3}")).collect();
        println!("{name:<10} {:>3} clicks not in the recording{}{}", new.len(), if new.is_empty() { "" } else { ": " }, new.iter().take(12).cloned().collect::<Vec<_>>().join(" "));
        write_wav(&format!("{folder}/{stem}-{name}.wav"), &audio, rate);
    }
}
