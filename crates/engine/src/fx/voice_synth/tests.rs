use super::*;
use crate::fx::psola::tests::{sung, sung_line};
use std::f32::consts::TAU;

const RATE: u32 = 48_000;

#[test]
fn tracker_hears_the_notes_and_rejects_noise() {
    for rate in [44_100, RATE, 96_000, 192_000] {
        let mut tracker = Tracker::new(rate);
        for (n, frame) in sung_line(rate).chunks_exact(2).enumerate() {
            tracker.push(frame[0]);
            if n > rate as usize / 10 && n % (rate as usize / 200) == 0 {
                // The estimate describes the centre of the analysis window.
                let t = n as f32 / rate as f32 - 0.011;
                let note = 57.3 + ((t - 0.8) / 0.2).clamp(0.0, 1.0) * 3.4 + 0.4 * (TAU * 5.5 * t).sin();
                let error = (69.0 + 12.0 * (tracker.hz / 440.0).log2() - note).abs();
                assert!(tracker.voiced && error < 0.25, "{rate} Hz at {t:.3} s: error {error} semitones");
            }
        }
        let mut seed = 3u32;
        for n in 0..rate / 2 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            tracker.push((seed >> 8) as f32 / 16777216.0 - 0.5);
            if n > rate / 20 {
                assert!(!tracker.voiced);
            }
        }
    }
}

fn configured(rate: u32, spec: VoiceSynthSpec) -> VoiceSynthUnit {
    let mut unit = VoiceSynthUnit::new(rate);
    unit.apply(&Effect::VoiceSynth(spec));
    unit
}

#[test]
fn follower_plays_the_sung_note_in_the_selected_octave() {
    let input = sung(RATE, 0.8, |_| 191.0);
    for octave in [-2.0, -1.0, 0.0, 1.0, 2.0] {
        for snap in [false, true] {
            let spec = VoiceSynthSpec {
                mode: VoiceSynthMode::Follower,
                follower: FollowerKnobs { octave, snap, sub: 0.0, detune_cents: 0.0, wave: SynthWave::Triangle, ..Default::default() },
                ..Default::default()
            };
            let mut audio = input.clone();
            configured(RATE, spec).run(&mut audio);
            let mono: Vec<_> = audio[RATE as usize / 2..].iter().step_by(2).copied().collect();
            let crossings: Vec<_> = mono.windows(2).enumerate().filter(|(_, w)| w[0] <= 0.0 && w[1] > 0.0).map(|(i, _)| i).collect();
            assert!(crossings.len() > 10);
            let heard = RATE as f32 * (crossings.len() - 1) as f32 / (crossings.last().unwrap() - crossings[0]) as f32;
            let wanted = if snap { 195.9977 } else { 191.0 } * octave.exp2();
            assert!((12.0 * (heard / wanted).log2()).abs() < 0.08, "heard {heard}, wanted {wanted}");
        }
    }
}

#[test]
fn vocoder_moves_the_voices_spectrum_onto_the_carrier() {
    use realfft::RealFftPlanner;
    let size = 8192;
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(size);
    // The same broadband whisper carrier must follow either end of the voice spectrum.
    for (hz, low) in [(160.0, true), (4800.0, false)] {
        let mut audio: Vec<_> = (0..RATE).flat_map(|n| [0.3 * (TAU * hz * n as f32 / RATE as f32).sin(); 2]).collect();
        configured(RATE, VoiceSynthPreset::WhisperVocoder.spec()).run(&mut audio);
        let mut samples: Vec<_> = audio
            .chunks_exact(2)
            .rev()
            .take(size)
            .enumerate()
            .map(|(i, frame)| frame[0] * (0.5 - 0.5 * (TAU * i as f32 / size as f32).cos()))
            .collect();
        let mut bins = fft.make_output_vec();
        fft.process(&mut samples, &mut bins).unwrap();
        let split = 1000 * size / RATE as usize;
        let energy = |bins: &[realfft::num_complex::Complex32]| bins.iter().map(|c| c.norm_sqr()).sum::<f32>();
        let (bass, treble) = (energy(&bins[..split]), energy(&bins[split..]));
        let (wanted, leak) = if low { (bass, treble) } else { (treble, bass) };
        assert!(wanted > 1.0 && wanted > 1000.0 * leak, "{hz} Hz input: low {bass}, high {treble}");
    }
}

#[test]
fn silence_dry_mix_and_clear_hold_for_every_preset() {
    let mut input = sung(RATE, 0.15, |_| 207.0);
    for frame in input.chunks_exact_mut(2) {
        frame[1] *= -0.4;
    }
    for preset in VoiceSynthPreset::ALL {
        let mut spec = preset.spec();
        let mut unit = configured(RATE, spec);
        let mut zeros = vec![0.0; 2 * RATE as usize];
        unit.run(&mut zeros);
        assert!(zeros.iter().all(|s| *s == 0.0));
        unit.clear();
        let mut first = input.clone();
        unit.run(&mut first);
        assert!(first.iter().any(|s| s.abs() > 0.002));
        // Silent again once its release has run out (a pad lingers): 16
        // time constants of the level, which falls at half the speed of the
        // power the release is set for.
        let release = if preset.mode() == VoiceSynthMode::Follower { spec.follower.release_ms } else { 12.0 };
        let tail = 0.5 + 32.0 * release / 1000.0;
        let mut silence = vec![0.0; 2 * (RATE as f32 * (tail + 0.5)) as usize];
        unit.run(&mut silence);
        let from = 2 * (RATE as f32 * tail) as usize;
        assert!(silence[from..].iter().all(|s| s.abs() < 1e-8), "{preset:?}");
        unit.clear();
        let mut repeated = input.clone();
        unit.run(&mut repeated);
        assert_eq!(first, repeated);
        spec.vocoder.mix = 0.0;
        spec.follower.mix = 0.0;
        let mut dry = input.clone();
        configured(RATE, spec).run(&mut dry);
        assert_eq!(dry, input);
    }
}

#[test]
fn consonant_noise_lifts_an_unpitched_hiss() {
    let mut seed = 17u32;
    let mut previous = 0.0;
    let input: Vec<_> = (0..RATE / 2)
        .flat_map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let white = (seed >> 8) as f32 / 16777216.0 - 0.5;
            let hiss = 0.3 * (white - previous);
            previous = white;
            [hiss; 2]
        })
        .collect();
    // The vocoder itself: the effect brings whatever it makes to the
    // voice's level, which would hide the difference.
    let energy = |consonants| {
        let knobs = VocoderKnobs { consonants, ..VocoderKnobs::default() };
        let mut vocoder = super::vocoder::Vocoder::new(RATE as f32, 1);
        vocoder.set(knobs, false);
        let out: Vec<f32> = input.chunks_exact(2).map(|frame| vocoder.frame(frame[0], 140.0, false, 1.0 / RATE as f32).0).collect();
        out[out.len() / 2..].iter().map(|x| x * x).sum::<f32>()
    };
    assert!(energy(1.0) > 4.0 * energy(0.0));
}

#[test]
fn the_vocoders_noise_is_as_strong_at_any_rate() {
    // A steady tone at 4 kHz holds one band open, and what comes out of it
    // is the noise alone: as the carrier, plain and overdriven, and as the
    // hiss that carries a consonant over a carrier with a pitch. Tuned at
    // 48 kHz, it was 3 dB weaker at 96 kHz and 6 dB weaker at 192 kHz.
    for knobs in [
        VocoderKnobs { carrier: VocoderCarrier::Noise, ..VocoderKnobs::default() },
        VocoderKnobs { carrier: VocoderCarrier::Noise, drive: 0.7, ..VocoderKnobs::default() },
        VocoderKnobs { consonants: 1.0, ..VocoderKnobs::default() },
    ] {
        let power = |rate: u32| {
            let mut vocoder = super::vocoder::Vocoder::new(rate as f32, 1);
            vocoder.set(knobs, false);
            let out: Vec<f32> = (0..2 * rate)
                .map(|n| {
                    let tone = 0.3 * (std::f64::consts::TAU * 4000.0 * f64::from(n) / f64::from(rate)).sin() as f32;
                    vocoder.frame(tone, 140.0, false, 1.0 / rate as f32).0
                })
                .collect();
            out[out.len() / 2..].iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / (out.len() / 2) as f64
        };
        let at_home = power(RATE);
        for rate in [44_100, 96_000, 192_000] {
            let apart = 10.0 * (power(rate) / at_home).log10();
            assert!(apart.abs() < 1.5, "{:?}, drive {}: at {rate} Hz the noise came out {apart:.1} dB apart", knobs.carrier, knobs.drive);
        }
    }
}

#[test]
fn the_note_shown_as_played_is_the_carriers_own() {
    // The window lit the voice's note whatever the carrier: a chord stands
    // on its own root, and noise plays no note at all.
    let line = sung(RATE, 1.0, |_| 191.0);
    let shown = |carrier| {
        let mut spec = VoiceSynthPreset::RobotVocoder.spec();
        // The chord on A, everything an octave up.
        spec.vocoder = VocoderKnobs { carrier, root: 9.0, octave: 1.0, ..spec.vocoder };
        let mut unit = configured(RATE, spec);
        unit.run(&mut line.clone());
        unit.readings().unwrap().played_hz
    };
    let semitones_from = |hz: f32, wanted: f32| (12.0 * (hz / wanted).log2()).abs();
    assert!(semitones_from(shown(VocoderCarrier::VoicePitch), 382.0) < 0.3, "{}", shown(VocoderCarrier::VoicePitch));
    assert!(semitones_from(shown(VocoderCarrier::Chord), 440.0) < 0.01, "{}", shown(VocoderCarrier::Chord));
    assert_eq!(shown(VocoderCarrier::Noise), 0.0);
}

#[test]
fn switching_modes_blends_for_twenty_milliseconds() {
    // Opposite stereo samples cancel at the tracker. A dry vocoder and wet
    // follower then expose the crossfade directly, independent of oscillator phase.
    let mut spec = VoiceSynthSpec { mode: VoiceSynthMode::Vocoder, ..VoiceSynthSpec::default() };
    spec.vocoder.mix = 0.0;
    let mut unit = configured(RATE, spec);
    unit.run(&mut [1.0, -1.0]);
    spec.mode = VoiceSynthMode::Follower;
    unit.apply(&Effect::VoiceSynth(spec));
    let mut audio = [1.0, -1.0].repeat(961);
    unit.run(&mut audio);
    assert!(audio[0] > 0.999);
    assert!((audio[479 * 2] - 0.5).abs() < 1e-6);
    assert_eq!(&audio[959 * 2..], &[0.0; 4]);
}

#[test]
fn the_mode_chips_keep_the_other_sound() {
    assert_eq!(VoiceSynthSpec::default().preset(), Some(VoiceSynthPreset::SynthLead));
    let mut spec = VoiceSynthPreset::RobotVocoder.spec();
    assert_eq!(spec.preset(), Some(VoiceSynthPreset::RobotVocoder));
    for preset in VoiceSynthPreset::ALL {
        assert_eq!(preset.spec().preset(), Some(preset));
    }
    spec.vocoder.brightness = 0.2;
    assert_eq!(spec.preset(), None);
    VoiceSynthPreset::SynthBass.apply_to(&mut spec);
    assert_eq!(spec.preset(), Some(VoiceSynthPreset::SynthBass));
    let mut loaded: VoiceSynthSpec = serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();
    assert_eq!(loaded, spec);
    loaded.mode = VoiceSynthMode::Vocoder;
    assert_eq!(loaded.vocoder.brightness, 0.2);
    loaded.follower.cutoff_hz = f32::NAN;
    loaded.vocoder.layer = f32::INFINITY;
    assert_eq!(loaded.sanitised().follower.cutoff_hz, FollowerKnobs::default().cutoff_hz);
    assert_eq!(loaded.sanitised().vocoder.layer, VocoderKnobs::default().layer);
}

#[test]
#[ignore = "Run in release mode to measure the share of one core."]
fn voice_synth_cpu() {
    use std::{hint::black_box, time::Instant};
    let input = sung(RATE, 10.0, |t| 180.0 + 60.0 * (2.0 * t).sin());
    let mut layered = VoiceSynthSpec::default();
    layered.vocoder.layer = 1.0;
    layered.vocoder.octave = 2.0;
    layered.follower.wave = SynthWave::Square;
    let cases = VoiceSynthPreset::ALL.map(|p| (format!("{p:?}"), p.spec(), false));
    for (name, spec, switching) in
        cases.into_iter().chain([("Layered vocoder".into(), layered, false), ("Continuous mode changes".into(), layered, true)])
    {
        let mut times = [0.0; 5];
        for duration in &mut times {
            let mut audio = input.clone();
            let mut unit = configured(RATE, spec);
            let start = Instant::now();
            for (i, block) in audio.chunks_mut(960).enumerate() {
                if switching {
                    // Reversing every 10 ms keeps both engines audible for the whole measurement.
                    let mode = if i % 2 == 0 { VoiceSynthMode::Vocoder } else { VoiceSynthMode::Follower };
                    unit.apply(&Effect::VoiceSynth(VoiceSynthSpec { mode, ..spec }));
                }
                unit.run(black_box(block));
            }
            *duration = start.elapsed().as_secs_f64();
            black_box(audio);
        }
        times.sort_by(f64::total_cmp);
        println!("{name}: {:.2} ms, {:.3}% of one core", 1000.0 * times[2], 10.0 * times[2]);
    }
}

#[test]
fn every_preset_is_as_loud_as_the_voice_and_a_knock_no_louder_than_it() {
    let line = sung_line(RATE);
    let power = |audio: &[f32]| audio.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / audio.len() as f64;
    for preset in VoiceSynthPreset::ALL {
        let mut unit = configured(RATE, preset.spec());
        // The line twice: the level is learnt over the first.
        let mut first = line.clone();
        unit.run(&mut first);
        let mut audio = line.clone();
        // A knock in the middle: a few samples far over the voice.
        let middle = (audio.len() / 2) & !1;
        for v in &mut audio[middle..middle + 16] {
            *v = 0.9;
        }
        let voice_peak = line.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        unit.run(&mut audio);
        let difference = 10.0 * (power(&audio) / power(&line)).log10();
        // Matched as the ear hears it; this is plain power, and a bass or a
        // wobble reads a little apart.
        assert!(difference.abs() < 3.0, "{preset:?}: {difference:.1} dB from the voice");
        let peak = audio.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak < 0.9 * 1.4, "{preset:?}: the knock came out at {peak}, the voice peaks at {voice_peak}");
    }
}

#[test]
fn any_sound_over_the_room_plays_the_synth() {
    // A sung note, then the room (a whisper of noise), then a clap: the
    // synth sounds on the note and on the clap, not on the room.
    let mut unit = configured(RATE, VoiceSynthPreset::SynthLead.spec());
    let mut audio = sung(RATE, 0.5, |_| 190.0);
    let mut seed = 9u32;
    let mut noise = |level: f32| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        level * ((seed >> 8) as f32 / 8_388_608.0 - 1.0)
    };
    let room = (RATE / 2) as usize;
    for _ in 0..room {
        let v = noise(0.0005);
        audio.extend([v, v]);
    }
    let clap = (RATE / 50) as usize;
    for n in 0..clap {
        let v = noise(0.4) * (1.0 - n as f32 / clap as f32);
        audio.extend([v, v]);
    }
    for _ in 0..(RATE / 10) as usize {
        let v = noise(0.0005);
        audio.extend([v, v]);
    }
    // Run in pieces, noting whether the synth is sounding at the end of the
    // room's part and in the clap.
    let sung_end = RATE as usize; // half a second, stereo
    let (before_clap, in_clap) = (sung_end + room * 2, sung_end + room * 2 + clap);
    unit.run(&mut audio[..before_clap]);
    assert!(!unit.follower.open, "it goes on sounding on the room");
    unit.run(&mut audio[before_clap..in_clap]);
    assert!(unit.follower.open, "the clap does not play it");
    unit.run(&mut audio[in_clap..]);
    let loudest = |part: &[f32]| part.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let room_part = &audio[sung_end + RATE as usize / 2..sung_end + room * 2];
    let clap_part = &audio[sung_end + room * 2..sung_end + room * 2 + RATE as usize / 5];
    assert!(loudest(&audio[RATE as usize / 4..sung_end]) > 0.01, "the note");
    assert!(loudest(room_part) < 0.002, "the room: {}", loudest(room_part));
    assert!(loudest(clap_part) > 0.01, "the clap: {}", loudest(clap_part));
}

#[test]
fn a_midi_keyboard_plays_the_synth_with_no_sound_coming_in() {
    let spec = VoiceSynthSpec { follower: FollowerKnobs { source: NoteSource::Midi, ..VoiceSynthPreset::SynthLead.spec().follower }, ..VoiceSynthPreset::SynthLead.spec() };
    let mut unit = configured(RATE, spec);
    // A3 held, hard: the synth plays 220 Hz into silence.
    crate::midi::play_for_test(Some((57, 120)));
    let mut audio = vec![0.0f32; RATE as usize];
    unit.run(&mut audio);
    assert!((unit.follower.hz - 220.0).abs() < 0.5, "{}", unit.follower.hz);
    assert!(audio[RATE as usize / 2..].iter().any(|v| v.abs() > 0.01), "nothing played");
    // Let go: it falls silent.
    crate::midi::play_for_test(None);
    let mut after = vec![0.0f32; RATE as usize];
    unit.run(&mut after);
    let left = after[after.len() * 3 / 4..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(left < 1e-6, "still sounding: {left} (level {})", unit.follower.level);
    // A wobble that follows loudness knows the voice's usual level; keys
    // come at some other, and it must not run at its limit for them.
    let following = VoiceSynthPreset::Dubstep.spec();
    let mut unit = configured(RATE, following);
    let mut quiet: Vec<f32> = sung(RATE, 3.0, |_| 150.0).iter().map(|v| v * 0.1).collect();
    unit.run(&mut quiet);
    unit.apply(&Effect::VoiceSynth(VoiceSynthSpec { follower: FollowerKnobs { source: NoteSource::Midi, ..following.follower }, ..following }));
    crate::midi::play_for_test(Some((45, 127)));
    let mut keys = vec![0.0f32; RATE as usize * 2];
    unit.run(&mut keys);
    crate::midi::play_for_test(None);
    assert!((unit.follower.wobble_speed - 1.0).abs() < 0.3, "from keys the wobble ran {} times as fast as set", unit.follower.wobble_speed);
    // A preset chosen keeps the keyboard.
    let mut chosen = spec;
    VoiceSynthPreset::Pad.apply_to(&mut chosen);
    assert_eq!(chosen.follower.source, NoteSource::Midi);
}

#[test]
fn a_synth_played_from_keys_keeps_a_source_moving_that_sends_nothing() {
    // A program that plays nothing sends nothing, and its effects were not
    // run at all: the keys made no sound until something else played there.
    // The stream asks its chain whether anything in it makes sound of its
    // own.
    let moving = |effect: serde_json::Value, enabled: bool| {
        let chain: crate::fx::ChainSpec = serde_json::from_value(serde_json::json!({ "slots": [ { "id": 1, "enabled": enabled, "effect": effect } ] })).unwrap();
        let shared = crate::fx::ChainShared::new();
        shared.set(&chain);
        let mut state = crate::fx::ChainState::new(RATE);
        state.prepare(&shared);
        state.has_generator()
    };
    let from_keys = serde_json::json!({ "type": "voice_synth", "mode": "follower", "follower": { "source": "midi" } });
    assert!(moving(from_keys.clone(), true));
    assert!(!moving(from_keys, false), "switched off it plays nothing");
    // Played by the sound coming in, it has nothing to play without it; and
    // the vocoder takes no notes from the keys.
    assert!(!moving(serde_json::json!({ "type": "voice_synth", "mode": "follower" }), true));
    assert!(!moving(serde_json::json!({ "type": "voice_synth", "mode": "vocoder", "follower": { "source": "midi" } }), true));
}

#[test]
fn a_stream_that_starts_with_the_room_does_not_play_it() {
    // The room from the first sample on (as when a line starts): the synth
    // stays shut, and the level match does not climb meanwhile.
    let mut unit = configured(RATE, VoiceSynthPreset::WobbleBass.spec());
    let mut seed = 5u32;
    let mut room: Vec<f32> = (0..RATE as usize * 3)
        .flat_map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let v = 0.002 * ((seed >> 8) as f32 / 8_388_608.0 - 1.0);
            [v, v]
        })
        .collect();
    let mut open_blocks = 0;
    for block in room.chunks_mut(960) {
        unit.run(block);
        open_blocks += usize::from(unit.follower.open);
    }
    assert!(open_blocks < 10, "sounding on the room in {open_blocks} of 300 blocks");
    assert!((unit.makeup - 1.0).abs() < 0.01, "{}", unit.makeup);
}

/// How many times a second the wobble turns over each stretch of the
/// sound, the stretches given by where they end, s.
fn wobble_speeds(spec: VoiceSynthSpec, input: &[f32], ends: &[f32]) -> Vec<f32> {
    let mut unit = configured(RATE, spec);
    let mut audio = input.to_vec();
    let (mut turns, mut before, mut from) = (0u32, 0.0f32, 0.0f32);
    let mut speeds = Vec::new();
    for (n, block) in audio.chunks_mut(96).enumerate() {
        unit.run(block);
        if unit.follower.wobble < before {
            turns += 1;
        }
        before = unit.follower.wobble;
        let now = (n + 1) as f32 * 48.0 / RATE as f32;
        if speeds.len() < ends.len() && now >= ends[speeds.len()] {
            speeds.push(turns as f32 / (now - from));
            (turns, from) = (0, now);
        }
    }
    speeds
}

#[test]
fn the_wobble_runs_faster_with_a_louder_or_higher_voice() {
    let wobbling = |wobble_follow| VoiceSynthSpec { follower: FollowerKnobs { wobble_hz: 4.0, wobble: 0.6, wobble_follow, ..Default::default() }, ..Default::default() };
    // A note sung evenly for four seconds, then three times as loud for one.
    let mut louder = sung(RATE, 5.0, |_| 150.0);
    for v in &mut louder[..RATE as usize * 8] {
        *v /= 3.0;
    }
    let speeds = wobble_speeds(wobbling(WobbleFollow::Off), &louder, &[2.0, 4.0, 4.5]);
    assert!(speeds.iter().all(|s| (s - 4.0).abs() < 0.6), "set to 4 a second and following nothing, it ran at {speeds:?}");
    let speeds = wobble_speeds(wobbling(WobbleFollow::Loudness), &louder, &[2.0, 4.0, 4.5]);
    assert!((speeds[1] - 4.0).abs() < 1.0, "at the usual loudness it ran at {} a second, set to 4", speeds[1]);
    assert!(speeds[2] > 2.0 * speeds[1], "three times as loud, it ran at {} a second against {}", speeds[2], speeds[1]);
    // A note sung for four seconds, then one seven semitones higher.
    let higher = sung(RATE, 5.0, |t| if t < 4.0 { 150.0 } else { 224.7 });
    let speeds = wobble_speeds(wobbling(WobbleFollow::Pitch), &higher, &[2.0, 4.0, 4.5]);
    assert!((speeds[1] - 4.0).abs() < 1.0, "on the usual note it ran at {} a second, set to 4", speeds[1]);
    assert!(speeds[2] > 1.7 * speeds[1], "a fifth higher, it ran at {} a second against {}", speeds[2], speeds[1]);
    // And slower: a third as loud, a fifth lower.
    let mut quieter = sung(RATE, 5.0, |_| 150.0);
    for v in &mut quieter[RATE as usize * 8..] {
        *v /= 3.0;
    }
    let speeds = wobble_speeds(wobbling(WobbleFollow::Loudness), &quieter, &[2.0, 4.0, 4.5]);
    assert!(speeds[2] < 0.75 * speeds[1], "a third as loud, it ran at {} a second against {}", speeds[2], speeds[1]);
}

#[test]
fn the_usual_note_is_learned_at_any_rate() {
    // At 192 kHz a step of the usual note is a millionth of the way: kept
    // in single precision it stood still, and a note held six semitones
    // over it ran the wobble twice as fast for ever.
    let rate = 192_000;
    let spec = VoiceSynthSpec { follower: FollowerKnobs { wobble_hz: 4.0, wobble: 0.6, wobble_follow: WobbleFollow::Pitch, snap: false, ..Default::default() }, ..Default::default() };
    let mut unit = configured(rate, spec);
    let mut audio = sung(rate, 34.0, |t| if t < 4.0 { 300.0 } else { 424.3 });
    let mut soon = 0.0;
    for (n, block) in audio.chunks_mut(1920).enumerate() {
        unit.run(block);
        // Blocks of 5 ms: 4.5 s in.
        if n == 900 {
            soon = unit.follower.wobble_speed;
        }
    }
    assert!(soon > 1.6, "half a second after going six semitones up it ran {soon} times as fast");
    assert!(unit.follower.wobble_speed < 1.1, "thirty seconds on that note it still ran {} times as fast", unit.follower.wobble_speed);
}

/// A plain voice-like tone: three harmonics.
fn tone(hz: f32, t: f32) -> f32 {
    0.3 * (TAU * hz * t).sin() + 0.2 * (TAU * 2.0 * hz * t).sin() + 0.1 * (TAU * 3.0 * hz * t).sin()
}

#[test]
fn a_moment_an_octave_up_is_not_followed_and_a_note_leapt_to_is() {
    // 110 Hz with 20 ms an octave up in the middle of it (what a reading
    // gone astray looks like), then a real leap up an octave that stays.
    let mut tracker = Tracker::new(RATE);
    let (mut stray, mut arrived) = (0.0f32, None);
    let mut phase = 0.0f32;
    for n in 0..RATE as usize * 2 {
        let t = n as f32 / RATE as f32;
        let hz = if (0.5..0.52).contains(&t) || t >= 1.0 { 220.0 } else { 110.0 };
        phase = (phase + hz / RATE as f32).fract();
        tracker.push(tone(1.0, phase));
        if (0.3..0.95).contains(&t) && tracker.voiced {
            stray = stray.max(tracker.hz);
        }
        if t >= 1.0 && arrived.is_none() && tracker.voiced && (tracker.hz - 220.0).abs() < 5.0 {
            arrived = Some(t - 1.0);
        }
    }
    assert!(stray < 125.0, "20 ms an octave up were read as {stray} Hz");
    assert!(arrived.is_some_and(|after| after < 0.08), "the leap was read after {arrived:?} s");
}

#[test]
fn a_low_voice_is_read_down_to_seventy_hertz() {
    let mut tracker = Tracker::new(RATE);
    let mut readings = Vec::new();
    for n in 0..RATE as usize {
        let t = n as f32 / RATE as f32;
        tracker.push(tone(72.0, t));
        if t > 0.2 && n % 240 == 0 {
            readings.push(if tracker.voiced { tracker.hz } else { 0.0 });
        }
    }
    assert!(readings.iter().all(|hz| (12.0 * (hz / 72.0).log2()).abs() < 0.3), "72 Hz was read as {:?}", &readings[..10]);
}

#[test]
fn a_burst_of_noise_before_a_note_does_not_play_a_stray_one() {
    // A consonant, then the vowel: the first readings of a word were as
    // often the consonant's, some note far above the voice.
    let mut tracker = Tracker::new(RATE);
    let mut seed = 9u32;
    let mut highest = 0.0f32;
    let mut pitched = 0;
    for word in 0..20 {
        let mut heard = false;
        for n in 0..RATE as usize / 4 {
            let t = n as f32 / RATE as f32;
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (seed >> 8) as f32 / 16777216.0 - 0.5;
            let hz = 100.0 + 3.0 * word as f32;
            let vowel = 0.3 * (TAU * hz * t).sin() + 0.2 * (TAU * 2.0 * hz * t).sin() + 0.1 * (TAU * 3.0 * hz * t).sin();
            // 40 ms of hiss, a vowel fading in over it, then silence.
            let sample = if t < 0.04 { 0.2 * noise } else if t < 0.2 { vowel * ((t - 0.04) / 0.02).min(1.0) + 0.02 * noise } else { 0.0 };
            tracker.push(sample);
            if tracker.voiced {
                highest = highest.max(tracker.hz);
                heard = true;
            }
        }
        pitched += usize::from(heard);
    }
    assert_eq!(pitched, 20, "only {pitched} of 20 vowels were read at all");
    assert!(highest < 165.0, "a note at {highest} Hz was read, the voice is under 160 Hz");
}

#[test]
fn only_the_wobble_sounds_wobble() {
    // Once every sound of the synth came out as a wobble bass: whatever else
    // changes, a sound that is not one of these three has no wobble in it.
    for preset in VoiceSynthPreset::ALL {
        let f = preset.spec().follower;
        let wobbles = f.wobble > 0.0 && f.wobble_hz > 0.0;
        let meant_to = matches!(preset, VoiceSynthPreset::WobbleBass | VoiceSynthPreset::Growl | VoiceSynthPreset::Dubstep);
        if preset.mode() == VoiceSynthMode::Follower {
            assert_eq!(wobbles, meant_to, "{preset:?}");
            assert!(wobbles || f.wobble_follow == WobbleFollow::Off, "{preset:?} follows the voice with a wobble it has not got");
        }
    }
    // And with the wobble's depth at nothing, nothing about the wobble is
    // heard: its speed and what it follows change not one sample.
    let input = sung_line(RATE);
    let played = |wobble, wobble_hz, wobble_follow| {
        let mut audio = input.clone();
        configured(RATE, VoiceSynthSpec { follower: FollowerKnobs { wobble, wobble_hz, wobble_follow, ..Default::default() }, ..Default::default() }).run(&mut audio);
        audio
    };
    let plain = played(0.0, 0.0, WobbleFollow::Off);
    assert!(plain == played(0.0, 7.0, WobbleFollow::Loudness) && plain == played(0.0, 3.5, WobbleFollow::Pitch));
    // The same with its speed at nothing ("Off" in the window): the depth
    // alone is no wobble, and held the filter down, a duller sound.
    assert!(plain == played(1.0, 0.0, WobbleFollow::Off) && plain == played(0.6, 0.0, WobbleFollow::Loudness));
    // A wobble stopped while it plays lets go of the filter too, wherever
    // its sweep had got to.
    let spec = VoiceSynthSpec { follower: FollowerKnobs { wobble: 1.0, wobble_hz: 3.0, ..Default::default() }, ..Default::default() };
    let mut unit = configured(RATE, spec);
    let mut audio = input.clone();
    unit.run(&mut audio[..RATE as usize]);
    unit.apply(&Effect::VoiceSynth(VoiceSynthSpec { follower: FollowerKnobs { wobble_hz: 0.0, ..spec.follower }, ..spec }));
    unit.run(&mut audio[RATE as usize..]);
    assert_eq!(unit.follower_knobs.now()[14], 0.0, "its speed at nothing, the wobble's depth still pulls the filter down");
}
