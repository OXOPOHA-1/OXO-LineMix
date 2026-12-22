use super::net::{AROUND, HOP, Net, SETTLED, STEP};
use super::*;

/// Chunks the reference was made over, and those kept of them.
const CHUNKS: usize = 60;
const KEPT: [usize; 6] = [0, 1, 7, 30, 44, 59];

/// The sound of the reference, as `voice_like` of `tools/llvc.py` makes it:
/// a buzz with a vibrato, swelling, with pauses.
fn voice_like(samples: usize, rate: f64) -> Vec<f32> {
    use std::f64::consts::TAU;
    (0..samples)
        .map(|n| {
            let t = n as f64 / rate;
            let phase = TAU * 130.0 * t + 1.5 * (TAU * 4.0 * t).sin();
            let swell = (TAU * 1.6 * t).sin().max(0.0);
            (0.2 * swell * (1..24).map(|h| (f64::from(h) * phase).sin() / f64::from(h)).sum::<f64>()) as f32
        })
        .collect()
}

fn weights() -> &'static super::weights::Weights {
    warm();
    super::weights::ready().expect("the weights unpack")
}

/// The network over the reference's sound.
fn streamed(way: super::kernel::Way) -> Vec<[f32; STEP]> {
    let sound = voice_like(CHUNKS * STEP + AROUND, 16_000.0);
    let mut net = Net::with_way(way);
    (0..CHUNKS)
        .map(|chunk| {
            let mut out = [0.0; STEP];
            net.run(weights(), sound[chunk * STEP..].first_chunk().unwrap(), &mut out);
            out
        })
        .collect()
}

/// How far `a` is from `b`, dB under it.
fn off(a: &[f32], b: &[f32]) -> f32 {
    let power = |values: &mut dyn Iterator<Item = f32>| values.map(|v| v * v).sum::<f32>();
    10.0 * (power(&mut a.iter().zip(b).map(|(a, b)| a - b)) / power(&mut b.iter().copied())).log10()
}

#[test]
fn it_sounds_as_the_published_network_does() {
    // Six chunks of the published code's own streaming run (PyTorch): with
    // the weights rounded as the program has them, and as published.
    let reference: Vec<f32> = include_bytes!("llvc_reference.bin").chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let (rounded, published) = reference.split_at(KEPT.len() * STEP);
    for way in super::kernel::Way::all() {
        let out = streamed(way);
        let ours: Vec<f32> = KEPT.iter().flat_map(|chunk| out[*chunk]).collect();
        let (from_rounded, from_published) = (off(&ours, rounded), off(&ours, published));
        println!("{way:?}: {from_rounded:.1} dB from the reference with our weights, {from_published:.1} dB from the published");
        assert!(from_rounded < -95.0, "{way:?}: {from_rounded:.1} dB off");
        assert!(from_published < -60.0, "{way:?}: {from_published:.1} dB off");
    }
}

#[test]
fn every_way_of_multiplying_gives_the_same_voice() {
    let plain = streamed(super::kernel::Way::Plain).concat();
    for way in super::kernel::Way::all() {
        assert!(plain.iter().zip(streamed(way).as_flattened()).all(|(a, b)| (a - b).abs() < 1e-5), "{way:?}");
    }
}

fn stereo(mono: &[f32]) -> Vec<f32> {
    mono.iter().flat_map(|v| [*v, *v]).collect()
}

fn through(voice: &mut NetVoice, sound: &[f32], block: usize) -> Vec<f32> {
    let mut out = sound.to_vec();
    for block in out.chunks_mut(block * CHANNELS) {
        voice.run(block);
    }
    out
}

#[test]
fn blocks_of_any_size_give_the_same_sound() {
    warm();
    for rate in [16_000u32, 44_100, 48_000, 96_000] {
        let sound = stereo(&voice_like(rate as usize, f64::from(rate)));
        let whole = through(&mut NetVoice::new(rate), &sound, rate as usize);
        assert!(whole.iter().any(|v| v.abs() > 0.01));
        for block in [1, 7, 128, 441, 480, 1111] {
            let cut = through(&mut NetVoice::new(rate), &sound, block);
            assert!(cut == whole, "{rate} Hz in blocks of {block} differs");
        }
    }
}

#[test]
fn every_frame_is_there_when_it_is_due_at_any_rate() {
    warm();
    for rate in [8000u32, 11_025, 12_345, 16_000, 22_050, 24_000, 32_000, 44_100, 47_999, 48_000, 88_200, 96_000, 176_400, 192_000, 384_000] {
        let mut voice = NetVoice::new(rate);
        let ms = voice.latency() as f32 * 1000.0 / rate as f32;
        println!("{rate} Hz: held back by {} frames, {ms:.2} ms", voice.latency());
        if rate >= 16_000 {
            assert!((ms - LATENCY_MS).abs() < 0.12, "{rate} Hz: {ms} ms");
        }
        // One frame less would be too little: the figure is no guess.
        let mut frame = [0.1f32; CHANNELS];
        let mut spare = usize::MAX;
        for n in 0..rate as usize / 2 {
            voice.run(&mut frame);
            if n >= voice.latency() {
                spare = spare.min(voice.up.spare());
            }
            frame = [0.1; CHANNELS];
        }
        // (At odd rates the tightest frame may come later than this looks.)
        assert!(spare <= usize::from(!NET_RATE.is_multiple_of(rate as usize / 100)), "{rate} Hz: {spare} frames too early at the least");
    }
}

#[test]
fn it_is_the_bare_network_held_back_by_what_is_said_to_the_frame() {
    // The network alone at its own rate, sample for sample where it puts
    // them, against the whole at the stream's: the waveforms must lie on
    // each other just the claimed frames apart. The level it is fed at
    // differs a little, so the match is not perfect.
    let seconds = 3;
    // The first sample out belongs a hop into what goes in: the published
    // code puts a hop of nothing before the sound.
    let sound = [vec![0.0; HOP], voice_like(seconds * 16_000 + HOP, 16_000.0)].concat();
    warm();
    let mut net = Net::new();
    let bare: Vec<f32> = (0..seconds * 16_000 / STEP)
        .flat_map(|chunk| {
            let mut out = [0.0; STEP];
            net.run(weights(), sound[chunk * STEP..].first_chunk().unwrap(), &mut out);
            out
        })
        .collect();
    for rate in [16_000usize, 48_000, 96_000, 192_000] {
        let mut voice = NetVoice::new(rate as u32);
        let latency = voice.latency();
        let made = through(&mut voice, &stereo(&voice_like(seconds * rate, rate as f64)), rate / 100);
        let match_at = |off: isize| {
            let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
            for (n, a) in bare.iter().enumerate().take(bare.len() - 600).skip(16_000) {
                let b = made[(n * (rate / 16_000) + latency).wrapping_add_signed(off) * CHANNELS];
                ab += f64::from(a * b);
                aa += f64::from(a * a);
                bb += f64::from(b * b);
            }
            ab / (aa * bb).sqrt()
        };
        let best = (-40..=40).max_by(|a, b| match_at(*a).total_cmp(&match_at(*b))).unwrap();
        println!("{rate} Hz: {best} frames from the {latency} said, a match of {:.3}", match_at(best));
        assert!(match_at(best) > 0.9, "{rate} Hz: not the network's voice");
        assert!(best.abs() <= 1, "{rate} Hz: {best} frames off the delay it says");
    }
}

#[test]
fn silence_gives_silence_and_the_voice_after_it_is_the_same_as_before() {
    warm();
    let rate = 48_000;
    let mut voice = NetVoice::new(rate);
    // Three seconds: well past where the network is let rest.
    const { assert!(SETTLED * STEP < 2 * NET_RATE) };
    let quiet = through(&mut voice, &vec![0.0; 3 * rate as usize * CHANNELS], 480);
    assert!(quiet.iter().all(|v| *v == 0.0));
    let sound = stereo(&voice_like(rate as usize, f64::from(rate)));
    let after = through(&mut voice, &sound, 480);
    // The same but for where the chunks fall: three seconds are 230 chunks
    // and a part. After 2.99 s of silence, a whole number, it is the same.
    let mut whole = NetVoice::new(rate);
    let out = through(&mut whole, &vec![0.0; 624 * 230 * CHANNELS], 480);
    assert!(out.iter().all(|v| *v == 0.0));
    let rested = through(&mut whole, &sound, 480);
    // And a network that was never let rest, over the same silence.
    let mut awake = NetVoice::new(rate);
    awake.never_rest = true;
    through(&mut awake, &vec![0.0; 624 * 230 * CHANNELS], 480);
    assert!(rested == through(&mut awake, &sound, 480));
    assert!(after.iter().any(|v| v.abs() > 0.01));
    // Silence again: the voice dies away for good.
    let end = through(&mut voice, &vec![0.0; rate as usize * CHANNELS], 480);
    assert!(end[rate as usize / 10 * CHANNELS..].iter().all(|v| *v == 0.0));
}

/// Loudness, dB, K-weighted, of the frames from `from` seconds on.
fn loudness(sound: &[f32], rate: u32, from: f32) -> f32 {
    let mut weigh = crate::fx::k_weight::KWeight::new(rate as f32);
    let weighed: Vec<f32> = sound.iter().step_by(CHANNELS).map(|v| weigh.tick(*v)).collect();
    let part = &weighed[(from * rate as f32) as usize..];
    10.0 * (part.iter().map(|v| v * v).sum::<f32>() / part.len() as f32).max(1e-20).log10()
}

#[test]
fn it_comes_out_as_loud_as_it_went_in_however_loud_that_was() {
    warm();
    let rate = 48_000;
    let sound = stereo(&voice_like(rate as usize * 10, f64::from(rate)));
    for gain in [0.03f32, 0.1, 0.5, 1.0, 3.0] {
        let sound: Vec<f32> = sound.iter().map(|v| v * gain).collect();
        let out = through(&mut NetVoice::new(rate), &sound, 480);
        let (came, went) = (loudness(&sound, rate, 5.0), loudness(&out, rate, 5.0));
        println!("in {came:.1} dB, out {went:.1} dB");
        assert!((went - came).abs() < 1.0, "in {came:.1} dB, out {went:.1} dB");
    }
}

#[test]
fn background_noise_is_not_made_louder_alone_or_in_a_pause() {
    warm();
    let rate = 48_000u32;
    let mut seed = 99u32;
    let mut noise = |level: f32, frames: usize| -> Vec<f32> {
        (0..frames)
            .flat_map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                [(seed as f32 / u32::MAX as f32 - 0.5) * 3.46 * level; 2]
            })
            .collect()
    };
    for level in [-90.0f32, -75.0, -60.0, -50.0] {
        let level = 10f32.powf(level / 20.0);
        // Noise alone; then a quiet voice over it (all the gain it needs),
        // and the pause after it.
        let mut voice = NetVoice::new(rate);
        let alone = noise(level, 3 * rate as usize);
        let out = through(&mut voice, &alone, 480);
        assert!(loudness(&out, rate, 1.0) <= loudness(&alone, rate, 1.0) + 0.5, "noise alone: {} from {}", loudness(&out, rate, 1.0), loudness(&alone, rate, 1.0));
        let said: Vec<f32> = stereo(&voice_like(4 * rate as usize, f64::from(rate))).iter().zip(noise(level, 4 * rate as usize)).map(|(v, n)| 0.1 * v + n).collect();
        through(&mut voice, &said, 480);
        // The last of the voice still comes with the first of the pause.
        through(&mut voice, &noise(level, rate as usize / 10), 480);
        let gain = voice.level.gain();
        let pause = noise(level, 3 * rate as usize);
        let out = through(&mut voice, &pause, 480);
        assert_eq!(voice.level.gain(), gain, "the level moved in a pause");
        assert!(loudness(&out, rate, 1.0) <= loudness(&pause, rate, 1.0) + 0.5, "noise in a pause: {} from {}", loudness(&out, rate, 1.0), loudness(&pause, rate, 1.0));
    }
}

/// `cargo test --release -p linemix-engine voice_net_cost -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, not a check"]
fn voice_net_cost() {
    use std::time::Instant;
    let started = Instant::now();
    let weights = weights();
    println!("weights unpacked in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
    let sound = voice_like(1000 * STEP + AROUND, 16_000.0);
    for way in super::kernel::Way::all() {
        let mut net = Net::with_way(way);
        let mut times: Vec<f64> = (0..1000)
            .map(|chunk| {
                let mut out = [0.0; STEP];
                let one = Instant::now();
                net.run(weights, sound[chunk * STEP..].first_chunk().unwrap(), &mut out);
                std::hint::black_box(out);
                one.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        times.sort_by(f64::total_cmp);
        println!("{way:?}: a chunk takes {mean:.3} ms ({:.1}% of a core), 99 of 100 under {:.3}, the worst {:.3}", mean / 13.0 * 100.0, times[990], times[999]);
    }
    for rate in [44_100u32, 48_000, 96_000, 192_000] {
        let started = Instant::now();
        let mut voice = NetVoice::new(rate);
        let made = started.elapsed().as_secs_f64() * 1000.0;
        let mut audio = stereo(&voice_like(rate as usize * 10, f64::from(rate)));
        let (mut total, mut worst) = (0.0f64, 0.0f64);
        for block in audio.chunks_mut(rate as usize / 100 * CHANNELS) {
            let one = Instant::now();
            voice.run(block);
            let took = one.elapsed().as_secs_f64() * 1000.0;
            total += took;
            worst = worst.max(took);
        }
        println!("{rate} Hz, all of it: made in {made:.2} ms, {:.1}% of a core, the worst 10 ms block {worst:.2} ms", total / 100.0);
    }
}
