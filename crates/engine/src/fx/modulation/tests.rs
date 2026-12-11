use super::*;

const RATE: u32 = 48_000;

fn render(spec: ModulationSpec, rate: u32, frames: usize, signal: impl Fn(usize) -> Stereo) -> Vec<f32> {
    let mut unit = ModulationUnit::new(rate);
    unit.apply(&Effect::Modulation(spec));
    let mut audio: Vec<_> = (0..frames).flat_map(signal).collect();
    unit.run(&mut audio);
    audio
}

fn tone(n: usize, hz: f32) -> Stereo {
    [(TAU * hz * (n as f32 / RATE as f32)).sin(); 2]
}

fn amplitude(audio: &[f32], hz: f64) -> f64 {
    let mut real = 0.0;
    let mut imaginary = 0.0;
    for (n, frame) in audio.chunks_exact(2).enumerate() {
        let phase = std::f64::consts::TAU * hz * n as f64 / f64::from(RATE);
        let (sin, cos) = phase.sin_cos();
        real += f64::from(frame[0]) * cos;
        imaginary += f64::from(frame[0]) * sin;
    }
    4.0 * real.hypot(imaginary) / audio.len() as f64
}

#[test]
fn moving_delay_taps_put_sidebands_on_a_pure_tone() {
    for mode in [ModulationMode::Chorus, ModulationMode::Flanger] {
        for depth in [0.0, 0.5] {
            let spec = ModulationSpec {
                mode,
                chorus: ChorusKnobs {
                    rate_hz: 4.0,
                    depth_ms: depth,
                    mix: 1.0,
                    feedback: 0.0,
                    voices: 1.0,
                    ..Default::default()
                },
                flanger: FlangerKnobs { rate_hz: 4.0, depth_ms: depth, mix: 1.0, feedback: 0.0, ..Default::default() },
                ..Default::default()
            };
            let audio = render(spec, RATE, RATE as usize * 2, |n| tone(n, 440.0));
            // A whole second contains an integer number of carrier and sweep cycles.
            for hz in [436.0, 444.0] {
                let sideband = amplitude(&audio[2 * RATE as usize..], hz);
                if depth == 0.0 {
                    assert!(sideband < 0.001, "{mode:?} stationary tap at {hz} Hz: {sideband}");
                } else {
                    assert!(sideband > 0.15, "{mode:?} moving tap at {hz} Hz: {sideband}");
                }
            }
        }
    }
}

#[test]
fn two_phaser_stages_sweep_a_notch_between_two_tones() {
    let spec = ModulationSpec {
        mode: ModulationMode::Phaser,
        phaser: PhaserKnobs {
            rate_hz: 0.5,
            depth: 1.0,
            center_hz: 1000.0,
            feedback: 0.0,
            stages: 2.0,
            spread: 0.0,
            mix: 0.5,
        },
        ..Default::default()
    };
    for (hz, notch, pass) in [(4000.0, 0.5, 1.5), (250.0, 1.5, 0.5)] {
        let audio = render(spec, RATE, RATE as usize * 2, |n| tone(n, hz));
        let level = |time: f32| {
            let center = (RATE as f32 * time) as usize;
            amplitude(&audio[2 * (center - 960)..2 * (center + 960)], f64::from(hz))
        };
        assert!(level(notch) < 0.02 && level(pass) > 0.9, "{hz} Hz: notch {}, pass {}", level(notch), level(pass));
    }
}

#[test]
fn tremolo_follows_the_selected_rate_depth_and_stereo_phase() {
    for (hz, depth) in [(3.0, 1.0), (8.0, 0.65)] {
        let spec = ModulationSpec {
            mode: ModulationMode::Tremolo,
            tremolo: TremoloKnobs { rate_hz: hz, depth, spread: 1.0, mix: 1.0 },
            ..Default::default()
        };
        let audio = render(spec, RATE, RATE as usize, |_| [1.0; 2]);
        let troughs = audio.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>();
        let count = troughs.windows(3).filter(|w| w[0] > w[1] && w[1] <= w[2]).count();
        assert_eq!(count, hz as usize);
        let min = troughs.iter().copied().fold(1.0, f32::min);
        let max = troughs.iter().copied().fold(0.0, f32::max);
        assert!((min - (1.0 - depth)).abs() < 1e-5 && (max - 1.0).abs() < 1e-5);
        assert!(audio.chunks_exact(2).all(|f| (f[0] + f[1] - (2.0 - depth)).abs() < 1e-5));
    }
}

#[test]
fn swept_feedback_decays_after_the_input_stops() {
    for feedback in [-0.95, 0.95] {
        for mode in [ModulationMode::Chorus, ModulationMode::Flanger, ModulationMode::Phaser] {
            let spec = ModulationSpec {
                mode,
                chorus: ChorusKnobs { rate_hz: 20.0, depth_ms: 10.0, feedback, mix: 1.0, ..Default::default() },
                flanger: FlangerKnobs { rate_hz: 20.0, depth_ms: 10.0, feedback, mix: 1.0, ..Default::default() },
                phaser: PhaserKnobs {
                    rate_hz: 20.0,
                    depth: 1.0,
                    center_hz: 80.0,
                    stages: 12.0,
                    feedback,
                    mix: 1.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let audio = render(spec, RATE, 6 * RATE as usize, |n| if n < 2400 { tone(n, 120.0) } else { [0.0; 2] });
            assert!(audio.iter().all(|s| s.is_finite() && s.abs() < 32.0), "{mode:?}, feedback {feedback}");
            let tail = &audio[10 * RATE as usize..];
            assert!(tail.iter().all(|s| s.abs() < 0.001), "{mode:?}, feedback {feedback}");
        }
    }
}

#[test]
fn every_mode_passes_the_original_stereo_samples_at_zero_mix() {
    let mut original: Vec<_> = (0..4800).map(|n| (0.13 * n as f32).sin()).collect();
    original[17] = -0.0;
    for mode in ModulationMode::ALL {
        let mut spec = ModulationSpec { mode, ..Default::default() };
        spec.chorus.mix = 0.0;
        spec.flanger.mix = 0.0;
        spec.phaser.mix = 0.0;
        spec.ensemble.mix = 0.0;
        spec.tremolo.mix = 0.0;
        let audio = render(spec, RATE, original.len() / 2, |n| [original[2 * n], original[2 * n + 1]]);
        assert!(audio.iter().zip(&original).all(|(a, b)| a.to_bits() == b.to_bits()));
    }
}

#[test]
fn clear_empties_each_mode_and_restarts_its_clocks() {
    for rate in [44_100, 48_000, 96_000, 192_000] {
        let mut unit = ModulationUnit::new(rate);
        for mode in ModulationMode::ALL {
            let mut spec = ModulationSpec { mode, ..Default::default() };
            spec.chorus.delay_ms = ModulationSpec::CHORUS_DELAY.1;
            spec.chorus.depth_ms = ModulationSpec::DEPTH_MS.1;
            spec.flanger.delay_ms = ModulationSpec::FLANGER_DELAY.1;
            spec.flanger.depth_ms = ModulationSpec::DEPTH_MS.1;
            spec.phaser.stages = ModulationSpec::STAGES.1;
            unit.apply(&Effect::Modulation(spec));
            unit.clear();
            let input: Vec<_> = (0..rate / 8).flat_map(|n| tone(n as usize, 330.0)).collect();
            let mut first = input.clone();
            unit.run(&mut first);
            unit.clear();
            let mut silence = vec![0.0; input.len()];
            unit.run(&mut silence);
            assert!(silence.iter().all(|&s| s == 0.0));
            unit.clear();
            let mut repeated = input;
            unit.run(&mut repeated);
            assert_eq!(first, repeated);
        }
    }
}

#[test]
fn a_second_mode_change_waits_for_the_first_fade_to_finish() {
    let mut unit = ModulationUnit::new(RATE);
    let mut dry = ModulationSpec::default();
    dry.chorus.mix = 0.0;
    unit.apply(&Effect::Modulation(dry));
    unit.run(&mut [1.0; 2]);
    let mut flanger = dry;
    ModulationPreset::JetFlanger.apply_to(&mut flanger);
    flanger.flanger.mix = 1.0;
    flanger.flanger.delay_ms = 10.0;
    flanger.flanger.depth_ms = 0.0;
    unit.apply(&Effect::Modulation(flanger));
    let mut first = [1.0; 480];
    unit.run(&mut first);
    // For these first five milliseconds the incoming delay is still empty.
    let last = first[first.len() - 1];
    assert!((last - (1.0 - eased(0.25))).abs() < 1e-6);
    unit.apply(&Effect::Modulation(ModulationPreset::PulseTremolo.spec()));
    unit.run(&mut [1.0; 1440]);
    assert_eq!(unit.current, ModulationMode::Flanger);
    unit.run(&mut [1.0; 1920]);
    assert_eq!(unit.current, ModulationMode::Tremolo);
    assert!(unit.incoming.is_none());
}

#[test]
#[ignore = "Run explicitly in release mode to measure the share of one core."]
fn ten_seconds_at_48_khz() {
    use std::hint::black_box;
    use std::time::Instant;

    let source: Vec<_> = (0..10 * RATE as usize).flat_map(|n| tone(n, 220.0)).collect();
    for preset in ModulationPreset::ALL {
        let mut spec = preset.spec();
        // All twelve stages run continuously so a live stage change has a warm history.
        if spec.mode == ModulationMode::Phaser {
            spec.phaser.stages = 12.0;
        }
        let mut times = [0.0; 9];
        for duration in &mut times {
            let mut unit = ModulationUnit::new(RATE);
            unit.apply(&Effect::Modulation(spec));
            let mut audio = source.clone();
            let start = Instant::now();
            for block in audio.chunks_mut(960) {
                unit.run(black_box(block));
            }
            *duration = start.elapsed().as_secs_f64();
            black_box(audio);
        }
        times.sort_by(f64::total_cmp);
        let seconds = times[times.len() / 2];
        println!("{preset:?}: {:.2} ms, {:.3}% of one core", seconds * 1000.0, seconds * 10.0);
    }
}

#[test]
fn preset_recall_and_serialisation_preserve_the_other_modes_knobs() {
    let mut spec = ModulationSpec::default();
    assert_eq!(spec.preset(), Some(ModulationPreset::LightChorus));
    for preset in ModulationPreset::ALL {
        assert_eq!(preset.spec().preset(), Some(preset));
    }
    spec.chorus.delay_ms = 19.5;
    assert_eq!(spec.preset(), None);
    ModulationPreset::SlowPhaser.apply_to(&mut spec);
    assert_eq!(spec.preset(), Some(ModulationPreset::SlowPhaser));
    let saved = serde_json::to_string(&spec).unwrap();
    let mut loaded: ModulationSpec = serde_json::from_str(&saved).unwrap();
    assert_eq!(spec, loaded);
    loaded.mode = ModulationMode::Chorus;
    assert_eq!(loaded.chorus.delay_ms, 19.5);
    assert_eq!(loaded.preset(), None);
    loaded.chorus.feedback = f32::NAN;
    loaded.phaser.stages = f32::INFINITY;
    assert_eq!(loaded.sanitised().chorus.feedback, ChorusKnobs::default().feedback);
    assert_eq!(loaded.sanitised().phaser.stages, PhaserKnobs::default().stages);
}
