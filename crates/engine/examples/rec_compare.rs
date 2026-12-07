//! Record a microphone and what plays on an output side by side, write both,
//! and list where the output clicks or drops out while the microphone did
//! not: `cargo run --release --example rec_compare -- <input id> <output id> <seconds> <out folder>`.
//! Nothing is played; both devices are only listened to.

use std::io::Write;

use linemix_engine::record_both;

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

fn mono(stereo: &[f32]) -> Vec<f32> {
    stereo.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect()
}

/// Times (s) of samples that jump far more than those around them.
fn clicks(mono: &[f32], rate: u32) -> Vec<f32> {
    let steps: Vec<f32> = mono.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
    let around = 48;
    let mut found = Vec::new();
    let mut last = 0usize;
    for n in around..steps.len().saturating_sub(around) {
        let local = (steps[n - around..n + around].iter().map(|v| v * v).sum::<f32>() / (2 * around) as f32).sqrt();
        if local > 1e-4 && steps[n] > 8.0 * local && n > last + rate as usize / 100 {
            found.push(n as f32 / rate as f32);
            last = n;
        }
    }
    found
}

/// Times (s) where sound stops dead for at least half a millisecond between
/// two stretches of sound: a hole, not a pause.
fn holes(mono: &[f32], rate: u32) -> Vec<f32> {
    let least = (rate as usize / 2000).max(8);
    let mut found = Vec::new();
    let mut run = 0usize;
    for (n, value) in mono.iter().enumerate() {
        if *value == 0.0 {
            run += 1;
            continue;
        }
        if run >= least && run < rate as usize / 5 && n > run + 1 && mono[n - run - 1].abs() > 1e-3 && value.abs() > 1e-3 {
            found.push((n - run) as f32 / rate as f32);
        }
        run = 0;
    }
    found
}

/// Times (s) of 10 ms stretches that reach full scale.
fn full_scale(mono: &[f32], rate: u32) -> Vec<f32> {
    let block = rate as usize / 100;
    mono.chunks(block).enumerate().filter(|(_, b)| b.iter().any(|v| v.abs() >= 0.999)).map(|(i, _)| (i * block) as f32 / rate as f32).collect()
}

fn list(times: &[f32]) -> String {
    let shown: Vec<String> = times.iter().take(40).map(|t| format!("{t:.2}")).collect();
    format!("{}{}", shown.join(" "), if times.len() > 40 { " …" } else { "" })
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, seconds, folder] = arguments.as_slice() else {
        eprintln!("usage: rec_compare <input id> <output id> <seconds> <out folder>");
        std::process::exit(2);
    };
    let seconds: f32 = seconds.parse().expect("seconds");
    println!("recording {seconds} s…");
    let recorded = record_both(input, output, seconds).expect("record");
    write_wav(&format!("{folder}/in.wav"), &recorded.input, recorded.input_rate);
    write_wav(&format!("{folder}/out.wav"), &recorded.output, recorded.output_rate);
    for (name, audio, rate, lost) in [
        ("in ", &recorded.input, recorded.input_rate, &recorded.input_lost_at),
        ("out", &recorded.output, recorded.output_rate, &recorded.output_lost_at),
    ] {
        let mono = mono(audio);
        let peak = mono.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        println!(
            "{name}: {rate} Hz, {:.1} s, peak {:+.1} dBFS",
            mono.len() as f32 / rate as f32,
            20.0 * peak.max(1e-9).log10()
        );
        println!("   lost by Windows ({}): {}", lost.len(), list(lost));
        let found = clicks(&mono, rate);
        println!("   clicks ({}): {}", found.len(), list(&found));
        let found = holes(&mono, rate);
        println!("   holes ({}): {}", found.len(), list(&found));
        let found = full_scale(&mono, rate);
        println!("   at full scale ({}): {}", found.len(), list(&found));
    }
}
