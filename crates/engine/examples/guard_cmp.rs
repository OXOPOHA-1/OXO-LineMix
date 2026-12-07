//! How much each way of holding sound below full scale changes it beyond
//! turning it down: the guard's output against the same sound turned down
//! by a slowly moving gain. What is left over is what a listener hears as
//! rasp. `cargo run --release --example guard_cmp -- <in.wav> [gain dB]`.

use linemix_engine::dsp::Guard;

fn read_wav(path: &str) -> (Vec<f32>, u32, usize) {
    let bytes = std::fs::read(path).expect("read");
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

/// Rasp, in dB below the sound: what the held sound has that the sound
/// turned down smoothly (gain followed at 20 Hz) has not.
fn rasp(raw: &[f32], held: &[f32], rate: u32) -> f32 {
    let keep = (-std::f32::consts::TAU * 20.0 / rate as f32).exp();
    let mut gain = 1.0f32;
    let (mut error, mut power) = (0.0f64, 0.0f64);
    for (r, h) in raw.iter().zip(held) {
        if r.abs() > 0.05 {
            gain = (h / r) + (gain - h / r) * keep;
        }
        let smooth = r * gain;
        error += f64::from((h - smooth) * (h - smooth));
        power += f64::from(h * h);
    }
    (10.0 * (error / power.max(1e-12)).log10()) as f32
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (samples, rate, channels) = read_wav(&arguments[0]);
    let gain = 10f32.powf(arguments.get(1).and_then(|v| v.parse().ok()).unwrap_or(0.0) / 20.0);
    let stereo: Vec<f32> = samples.chunks_exact(channels).flat_map(|f| [f[0] * gain, f[channels.min(2) - 1] * gain]).collect();
    let peak = stereo.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    println!("peak {:+.1} dBFS", 20.0 * peak.log10());
    let cut: Vec<f32> = stereo.iter().map(|v| v.clamp(-1.0, 1.0)).collect();
    let left = |audio: &[f32]| audio.iter().step_by(2).copied().collect::<Vec<f32>>();
    println!("cut off at full scale         rasp {:6.1} dB", rasp(&left(&stereo), &left(&cut), rate));
    for (hold, release) in [(0.005, 0.08), (0.025, 0.15), (0.05, 0.2), (0.05, 0.4)] {
        let mut guard = Guard::with_times(rate, hold, release);
        let mut held = stereo.clone();
        for block in held.chunks_mut(rate as usize / 100 * 2) {
            guard.run(block);
        }
        println!("guard hold {:>3} ms release {:>3} ms rasp {:6.1} dB", (hold * 1000.0) as u32, (release * 1000.0) as u32, rasp(&left(&stereo), &left(&held), rate));
    }
}
