//! Recordings through the network way of "Voice and pitch", as a line would
//! play them (at their own rate, in 10 ms blocks), each written as a wave
//! file under the same name; the chain's delay is taken off the front:
//! `cargo run --release --example voice_net_file -- <out folder> <in.wav>...`.
//! `GAIN_DB=-20` plays them that much louder or quieter first.

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect, Slot, VoiceSpec, VoiceWay};

/// The samples of a wave file (16, 24 or 32 bits, or floats), its rate and
/// its channels.
fn read_wav(path: &str) -> (Vec<f32>, u32, usize) {
    let bytes = std::fs::read(path).expect("read the recording");
    let (mut at, mut rate, mut channels, mut bits, mut floats, mut samples) = (12usize, 0u32, 0usize, 0u16, false, Vec::new());
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        if id == b"fmt " {
            let word = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
            (channels, bits) = (word(2) as usize, word(14));
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            // An "extensible" header says it further on.
            floats = if word(0) == 0xfffe { word(24) == 3 } else { word(0) == 3 };
        } else if id == b"data" {
            samples = match (floats, bits) {
                (true, 32) => body.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect(),
                (false, 16 | 24 | 32) => {
                    // The sample in the top bytes of a 32-bit number.
                    let width = usize::from(bits / 8);
                    let whole = |b: &[u8]| {
                        let mut wide = [0u8; 4];
                        wide[4 - width..].copy_from_slice(b);
                        i32::from_le_bytes(wide)
                    };
                    body.chunks_exact(width).map(|b| whole(b) as f32 / 2_147_483_648.0).collect()
                }
                _ => panic!("{path}: neither whole numbers nor 32-bit floats"),
            };
        }
        at += 8 + size + size % 2;
    }
    (samples, rate, channels)
}

fn write_wav(path: &Path, stereo: &[f32], rate: u32) {
    let data: Vec<u8> = stereo.iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut head = Vec::new();
    head.extend_from_slice(b"RIFF");
    head.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    head.extend_from_slice(&16u32.to_le_bytes());
    for word in [3u16, 2] {
        head.extend_from_slice(&word.to_le_bytes());
    }
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&(rate * 8).to_le_bytes());
    for word in [8u16, 32] {
        head.extend_from_slice(&word.to_le_bytes());
    }
    head.extend_from_slice(b"data");
    head.extend_from_slice(&(data.len() as u32).to_le_bytes());
    let mut file = std::fs::File::create(path).expect("create");
    file.write_all(&head).and_then(|()| file.write_all(&data)).expect("write");
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some((folder, inputs)) = arguments.split_first().filter(|(_, inputs)| !inputs.is_empty()) else {
        eprintln!("usage: voice_net_file <out folder> <in.wav>...");
        std::process::exit(2);
    };
    let gain = std::env::var("GAIN_DB").ok().and_then(|db| db.parse::<f32>().ok()).map_or(1.0, |db| 10f32.powf(db / 20.0));
    for input in inputs {
        let (samples, rate, channels) = read_wav(input);
        let effect = Effect::Voice(VoiceSpec { way: VoiceWay::Network, ..VoiceSpec::default() });
        let shared = ChainShared::new();
        shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() }]));
        let mut state = ChainState::new(rate);
        state.prepare(&shared);
        let delay = state.latency();
        // The first two channels; silence after it, for the delay.
        let mut audio: Vec<f32> = samples.chunks_exact(channels).flat_map(|f| [f[0] * gain, f[channels.min(2) - 1] * gain]).collect();
        audio.resize(audio.len() + delay * 2, 0.0);
        let (mut total, mut worst) = (0.0f64, 0.0f64);
        for block in audio.chunks_mut((rate / 100) as usize * 2) {
            let started = Instant::now();
            state.process(&shared, block);
            let took = started.elapsed().as_secs_f64();
            total += took;
            worst = worst.max(took);
        }
        let name = Path::new(input).file_name().expect("a file");
        write_wav(&Path::new(folder).join(name), &audio[delay * 2..], rate);
        let seconds = audio.len() as f64 / 2.0 / f64::from(rate);
        println!("{}: {rate} Hz, delay {delay} frames, {:.1}% of a core, the worst block {:.2} ms", name.to_string_lossy(), total / seconds * 100.0, worst * 1000.0);
    }
}
