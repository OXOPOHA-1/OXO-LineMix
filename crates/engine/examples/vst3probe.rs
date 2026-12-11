//! Checks a plugin offline, through the same code the engine runs it with.
//!
//! `vst3probe <file.vst3> [rate]` loads the plugin, says what it is, runs a
//! tone followed by silence through it in blocks of an awkward size, moves a
//! parameter the way the plugin's window would, carries its settings over to
//! a second copy and compares the two, and opens its window in a parent
//! that is never shown. No audio device is opened and nothing appears on
//! screen. VST2 files work too, minus the parameter step.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use linemix_engine::plugin::Standalone;

/// Frames per call: not a power of two, and not a divisor of anything the
/// plugin is likely to use inside.
const BLOCK: usize = 441;

struct Levels {
    rms: f32,
    peak: f32,
}

fn levels(samples: &[f32]) -> Levels {
    let energy: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (energy / samples.len().max(1) as f64).sqrt() as f32;
    Levels { rms, peak: samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs())) }
}

fn db(value: f32) -> String {
    if value <= 1e-10 { "  -inf".into() } else { format!("{:6.1}", 20.0 * value.log10()) }
}

fn show(label: &str, samples: &[f32]) {
    let level = levels(samples);
    println!("  {label:<26} rms {} dBFS  peak {} dBFS", db(level.rms), db(level.peak));
}

/// `seconds` of a 440 Hz tone at -12 dBFS, interleaved stereo, the right
/// side a little later than the left.
fn tone(rate: u32, seconds: f32) -> Vec<f32> {
    let frames = (rate as f32 * seconds) as usize;
    let step = std::f32::consts::TAU * 440.0 / rate as f32;
    (0..frames).flat_map(|i| [(i as f32 * step).sin() * 0.25, (i as f32 * step - 0.7).sin() * 0.25]).collect()
}

/// Run `input` through the plugin in blocks of [`BLOCK`] frames; returns the
/// output and the number of samples that were not finite.
fn run(plugin: &Standalone, input: &[f32]) -> (Vec<f32>, usize) {
    let mut output = input.to_vec();
    let mut wrong = 0;
    for block in output.chunks_mut(BLOCK * 2) {
        wrong += plugin.process(block);
    }
    (output, wrong)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: vst3probe <plugin file> [sample rate]");
        return ExitCode::from(2);
    };
    let rate: u32 = args.next().and_then(|rate| rate.parse().ok()).unwrap_or(48_000);
    match probe(&path, rate) {
        Ok(()) => {
            println!("PASS");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            println!("FAIL: {reason}");
            ExitCode::FAILURE
        }
    }
}

fn probe(path: &str, rate: u32) -> Result<(), String> {
    println!("plugin {path} at {rate} Hz");
    let started = Instant::now();
    let plugin = Standalone::load(path, rate)?;
    println!("  loaded in {} ms", started.elapsed().as_millis());
    let (inputs, outputs) = plugin.channels();
    println!("  format      {}", plugin.format());
    println!("  name        {}", plugin.name().unwrap_or_default());
    println!("  channels    {inputs} in, {outputs} out");
    if let Some(controller) = plugin.controller() {
        println!("  controller  {controller}");
    }
    match plugin.parameter_count() {
        Some(count) => println!("  parameters  {count}"),
        None => println!("  parameters  (not asked)"),
    }
    println!("  latency     {} frames", plugin.latency());
    println!("  editor      {}", if plugin.has_editor() { "yes" } else { "no" });

    // A tone, then silence: the tail is what a reverb adds.
    let tone_seconds = 2.0;
    let mut input = tone(rate, tone_seconds);
    let tone_samples = input.len();
    input.resize(tone_samples + (rate as usize * 4) * 2, 0.0);
    let (output, wrong) = run(&plugin, &input);
    println!("tone and silence, blocks of {BLOCK} frames:");
    show("input, tone", &input[..tone_samples]);
    show("output, tone", &output[..tone_samples]);
    let second = rate as usize * 2;
    let tail = &output[tone_samples..tone_samples + second / 2];
    let late = &output[tone_samples + second * 3..];
    show("output, first 0.5 s after", tail);
    show("output, last second", late);
    if wrong > 0 {
        return Err(format!("{wrong} output samples were not finite"));
    }
    println!("  every output sample finite");
    if levels(tail).rms < 1e-5 {
        return Err("no tail after the tone stopped".into());
    }
    if levels(late).rms >= levels(tail).rms {
        return Err("the tail does not die away".into());
    }
    let baseline = levels(&output[..tone_samples]).rms;

    // One call longer than the plugin was prepared for.
    let mut long = tone(rate, 5000.0 / rate as f32);
    let wrong = plugin.process(&mut long);
    show("one call of 5000 frames", &long);
    if wrong > 0 || levels(&long).rms == 0.0 {
        return Err("a long block came out wrong".into());
    }

    if plugin.take_changed() {
        println!("  (the plugin reported a change while only processing)");
    }
    let count = plugin.parameter_count().unwrap_or(0);
    let mut moved_any = false;
    if count > 0 {
        let parameters: Vec<(String, f64)> = (0..count).filter_map(|index| plugin.parameter(index)).collect();
        let listed: Vec<String> = parameters.iter().map(|(name, value)| format!("{name}={value:.3}")).collect();
        println!("parameters: {}", listed.join(", "));
        // A control whose effect is plain to measure, else the first one.
        let index = parameters.iter().position(|(name, _)| name.to_lowercase().starts_with("dry")).unwrap_or(0);
        let (name, before) = parameters[index].clone();
        let value = if before > 0.5 { 0.0 } else { 1.0 };
        // As if the control were moved in the plugin's window: the
        // controller hears it and the edit travels to the processor.
        if !plugin.edit_parameter(index, value) {
            return Err(format!("parameter {index} could not be moved"));
        }
        println!("parameter {index} \"{name}\" moved {before:.3} -> {value} through the component handler:");
        println!("  settings reported as changed: {}", plugin.take_changed());
        println!("  controller now says {:.3}", plugin.parameter(index).map_or(f64::NAN, |(_, value)| value));
        let (moved, _) = run(&plugin, &input);
        show("output, tone", &moved[..tone_samples]);
        let after = levels(&moved[..tone_samples]).rms;
        println!("  tone level changed by {:+.1} dB", 20.0 * (after / baseline).log10());
        if (after / baseline - 1.0).abs() < 1e-3 {
            return Err("moving the parameter changed nothing".into());
        }
        moved_any = true;
    }

    // Settings carried over to fresh copies. A reverb's inner movement
    // depends on how much it has run, so two fresh copies restored from the
    // same settings are compared sample for sample, and against the
    // original by level.
    let state = plugin.state();
    println!("settings: {} characters of Base64", state.len());
    let copy = Standalone::load(path, rate)?;
    copy.set_state(&state);
    let twin = Standalone::load(path, rate)?;
    twin.set_state(&state);
    let plain = Standalone::load(path, rate)?;
    println!("  copy restored; its settings read back {}", if copy.state() == state { "identical" } else { "different" });
    // Let the original's echoes of earlier audio die out first.
    run(&plugin, &vec![0.0; rate as usize * 2 * 12]);
    let probe_input = tone(rate, 1.0);
    let (original, _) = run(&plugin, &probe_input);
    let (first, _) = run(&copy, &probe_input);
    let (second, _) = run(&twin, &probe_input);
    let (default, _) = run(&plain, &probe_input);
    show("original", &original);
    show("restored copy", &first);
    show("second restored copy", &second);
    show("copy with default settings", &default);
    let largest = |a: &[f32], b: &[f32]| a.iter().zip(b).fold(0.0f32, |most, (a, b)| most.max((a - b).abs()));
    let difference = largest(&first, &second);
    println!("  restored copies differ by at most {} dBFS", db(difference));
    if difference > 1e-4 {
        // Some plugins are not the same twice (random modulation): see
        // whether two untouched copies differ as well.
        let other = Standalone::load(path, rate)?;
        let (again, _) = run(&other, &probe_input);
        let untouched = largest(&default, &again);
        println!("  two copies with default settings differ by at most {} dBFS", db(untouched));
        if untouched < difference * 0.1 {
            return Err("two copies with the same settings sound different".into());
        }
        println!("  the plugin is not deterministic; comparing by level only");
    }
    let gap = |a: &[f32], b: &[f32]| (20.0 * (levels(a).rms / levels(b).rms).log10()).abs();
    println!("  restored vs original {:.2} dB, default vs original {:.2} dB", gap(&first, &original), gap(&default, &original));
    if gap(&first, &original) > 0.5 {
        return Err("the restored copy does not sound like the original".into());
    }
    if moved_any && gap(&default, &original) < 0.5 {
        return Err("the moved parameter did not survive in the settings".into());
    }
    drop((copy, twin, plain));
    println!("  copies unloaded");

    // Twice, since a window opened again after being closed is where
    // reference counting mistakes show.
    if plugin.has_editor() {
        editor(&plugin)?;
        editor(&plugin)?;
    }
    drop(plugin);
    println!("unloaded");
    chain(path, rate)
}

/// The same plugin in an effect chain, loaded by the engine's plugin thread
/// while this thread plays the audio thread.
fn chain(path: &str, rate: u32) -> Result<(), String> {
    use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect, PluginSpec, PluginStatus, Slot, plugin};

    println!("in an effect chain:");
    let shared = ChainShared::new();
    let spec = PluginSpec { instance: 1, path: path.to_owned(), ..Default::default() };
    shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Plugin(spec), key_id: 0, key: None, key_mode: Default::default() }]));
    let mut chain = ChainState::new(rate);
    chain.prepare(&shared);
    let started = Instant::now();
    let mut silence = vec![0.0; BLOCK * 2];
    loop {
        chain.process(&shared, &mut silence);
        match plugin::status(1) {
            Some(PluginStatus::Ready { name, has_editor }) => {
                println!("  ready after {} ms: {name}, editor {has_editor}", started.elapsed().as_millis());
                break;
            }
            Some(PluginStatus::Failed(reason)) => return Err(format!("the plugin thread could not load it: {reason}")),
            _ if started.elapsed() > Duration::from_secs(10) => return Err("the plugin thread did not load it in time".into()),
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    let mut input = tone(rate, 2.0);
    input.resize(input.len() + rate as usize * 2, 0.0);
    let mut output = input.clone();
    for block in output.chunks_mut(BLOCK * 2) {
        chain.process(&shared, block);
    }
    show("input", &input);
    show("output", &output);
    if output == input {
        return Err("the chain passed the audio through untouched".into());
    }
    if output.iter().any(|sample| !sample.is_finite()) {
        return Err("the chain put out samples that are not finite".into());
    }
    drop(chain);
    let started = Instant::now();
    while plugin::status(1).is_some() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    match plugin::status(1) {
        None => println!("  unloaded by the plugin thread"),
        Some(status) => return Err(format!("still there after the chain went: {status:?}")),
    }
    Ok(())
}

/// Open the plugin's window inside a parent that is never shown, read its
/// size, and close it again.
fn editor(plugin: &Standalone) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    // No WS_VISIBLE, and nothing ever shows it.
    let parent = unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("vst3probe"), WS_OVERLAPPEDWINDOW, 0, 0, 800, 600, None, None, None, None)
    }
    .map_err(|error| format!("no parent window: {error}"))?;
    let pump = |time: Duration| {
        let until = Instant::now() + time;
        while Instant::now() < until {
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    println!("editor in a hidden parent:");
    let size = plugin.open_editor(parent.0 as isize);
    pump(Duration::from_millis(300));
    let visible = unsafe { IsWindowVisible(parent) }.as_bool();
    match size {
        Some((width, height)) => println!("  attached, {width} x {height}"),
        None => println!("  the plugin did not attach its window or give a size"),
    }
    plugin.close_editor();
    pump(Duration::from_millis(100));
    unsafe {
        let _ = DestroyWindow(parent);
    }
    println!("  removed; parent was {}", if visible { "VISIBLE" } else { "never visible" });
    if size.is_none() {
        return Err("the editor did not open".into());
    }
    Ok(())
}
