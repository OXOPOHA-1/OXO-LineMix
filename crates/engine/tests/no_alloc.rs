//! Does the sound go through without asking for memory? Asking can wait on
//! a lock held by another thread: a stream that does it now and then drops
//! out now and then. Every effect runs, and has its knobs turned while
//! running, with an allocator that counts what the running thread asks for.
//!
//! Not counted, by design: an effect added to a chain is made on the sound's
//! thread, and an echo or a delay set longer than ever before grows its ring
//! there (by half as much again, so a slider dragged up asks a few times,
//! not at every step). The turns here stay within what each already has.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use linemix_engine::{ChainShared, ChainSpec, ChainState, Effect};
use serde_json::{Value, json};

#[path = "common/convolution.rs"]
mod convolution;

struct Counting;

thread_local! {
    static WATCHING: Cell<bool> = const { Cell::new(false) };
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

fn note() {
    // `try_with`: the thread may be going away.
    let _ = WATCHING.try_with(|watching| {
        if watching.get() {
            let _ = ASKED.try_with(|asked| asked.set(asked.get() + 1));
        }
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note();
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// How many times `run` asked for memory (or gave some back).
fn asked(run: impl FnOnce()) -> usize {
    ASKED.with(|asked| asked.set(0));
    WATCHING.with(|watching| watching.set(true));
    run();
    WATCHING.with(|watching| watching.set(false));
    ASKED.with(Cell::get)
}

#[test]
fn a_long_true_stereo_convolution_runs_without_allocating() {
    let (shared, mut state) = convolution::loaded();
    let mut audio = sound(480_000 + 1024, 0);
    assert_eq!(asked(|| {
        for block in audio.chunks_mut(480 * 2) {
            state.process(&shared, block);
        }
    }), 0);
}

fn chain(effect: &Value) -> ChainSpec {
    let effect: Effect = serde_json::from_value(effect.clone()).expect("the setting reads");
    serde_json::from_value(json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).unwrap()
}

fn sound(frames: usize, from: usize) -> Vec<f32> {
    (from..from + frames)
        .flat_map(|n| {
            let t = n as f32 / 48_000.0;
            let swell = 0.5 + 0.5 * (std::f32::consts::TAU * 0.9 * t).sin();
            let v = 0.3 * swell * ((std::f32::consts::TAU * 140.0 * t).sin() + 0.4 * (std::f32::consts::TAU * 2300.0 * t).sin());
            [v, v * 0.9]
        })
        .collect()
}

/// Each effect, as set, and with a knob or two turned.
fn effects() -> Vec<(&'static str, Value, Value)> {
    vec![
        ("voice synth", json!({ "type": "voice_synth" }), json!({ "type": "voice_synth", "mode": "follower", "follower": { "wave": "square", "sub": 0.5 } })),
        ("voice synth chord", json!({ "type": "voice_synth", "mode": "follower" }), json!({ "type": "voice_synth", "mode": "vocoder", "vocoder": { "carrier": "chord", "sharpness": 0.9, "drive": 0.5 } })),
        ("eq", json!({ "type": "eq", "enabled": true, "bands": [ { "kind": "peak", "freq": 1000.0, "gain_db": -3.0, "q": 1.0 } ] }),
            json!({ "type": "eq", "enabled": true, "preamp_db": -2.0, "bands": [ { "kind": "peak", "freq": 1500.0, "gain_db": 4.0, "q": 2.0 }, { "kind": "high_pass", "freq": 80.0, "q": 0.7, "slope_db": 48 } ] })),
        ("gate", json!({ "type": "gate" }), json!({ "type": "gate", "threshold_db": -30.0, "lookahead_ms": 5.0 })),
        ("compressor", json!({ "type": "compressor", "threshold_db": -24.0, "ratio": 4.0 }),
            json!({ "type": "compressor", "threshold_db": -20.0, "ratio": 6.0, "oversampling": "x4", "lookahead_ms": 2.0 })),
        ("multiband", json!({ "type": "multiband" }), json!({ "type": "multiband", "gain_db": 3.0 })),
        ("leveller", json!({ "type": "leveller" }), json!({ "type": "leveller", "target_db": -14.0 })),
        ("echo", json!({ "type": "echo", "wet_db": -6.0, "taps": [ { "time_ms": 120.0, "feedback": 0.4 } ] }),
            json!({ "type": "echo", "wet_db": -3.0, "taps": [ { "time_ms": 90.0, "feedback": 0.6, "lowpass_hz": 4000.0 } ] })),
        ("delay", json!({ "type": "delay", "left_ms": 20.0, "right_ms": 20.0 }), json!({ "type": "delay", "left_ms": 15.0, "right_ms": 8.0 })),
        ("limiter", json!({ "type": "limiter", "ceiling_db": -6.0 }), json!({ "type": "limiter", "ceiling_db": -3.0, "lookahead_ms": 4.0 })),
        ("denoise", json!({ "type": "denoise" }), json!({ "type": "denoise", "amount": 0.5 })),
        ("declick", json!({ "type": "declick" }), json!({ "type": "declick", "amount": 0.5 })),
        ("stereo", json!({ "type": "stereo", "width": 1.5 }), json!({ "type": "stereo", "width": 0.5, "balance": 0.3 })),
        ("stereo bass", json!({ "type": "stereo", "width": 1.8, "mono_safe": true, "mono_below_hz": 120.0 }), json!({ "type": "stereo", "widen": 0.5, "mono_safe": true, "mono_below_hz": 200.0 })),
        ("pitch", json!({ "type": "pitch", "semitones": -4.0 }), json!({ "type": "pitch", "semitones": 5.0, "window_ms": 70.0 })),
        ("voice", json!({ "type": "voice", "character": "woman" }), json!({ "type": "voice", "character": "woman", "tune": 1.0, "amount": 0.7 })),
        ("voice robot", json!({ "type": "voice", "character": "robot" }), json!({ "type": "voice", "character": "child" })),
        ("voice network", json!({ "type": "voice", "way": "network" }), json!({ "type": "voice", "way": "shift", "character": "woman" })),
        ("voice to network", json!({ "type": "voice", "character": "woman" }), json!({ "type": "voice", "way": "network", "character": "woman" })),
        ("spectral", json!({ "type": "spectral" }), json!({ "type": "spectral", "mix": 0.5 })),
        ("amp", json!({"type":"amp"}), json!({"type":"amp", "channel":"clean", "clean":{"circuit":"tight_high"}, "cabinet":"cone_four", "pedal":true})),
        ("strip", json!({ "type": "strip" }), json!({ "type": "strip", "tube": 0.9, "air_db": 8.0, "density": 0.9 })),
        ("chorus", json!({ "type": "modulation", "mode": "chorus" }), json!({ "type": "modulation", "mode": "flanger", "flanger": { "rate_hz": 2.0 } })),
        ("flanger", json!({ "type": "modulation", "mode": "flanger" }), json!({ "type": "modulation", "mode": "phaser", "phaser": { "rate_hz": 2.0 } })),
        ("phaser", json!({ "type": "modulation", "mode": "phaser" }), json!({ "type": "modulation", "mode": "ensemble", "ensemble": { "rate_hz": 2.0 } })),
        ("ensemble", json!({ "type": "modulation", "mode": "ensemble" }), json!({ "type": "modulation", "mode": "tremolo", "tremolo": { "rate_hz": 2.0 } })),
        ("tremolo", json!({ "type": "modulation", "mode": "tremolo" }), json!({ "type": "modulation", "mode": "chorus", "chorus": { "rate_hz": 2.0 } })),
        ("meter", json!({ "type": "meter" }), json!({ "type": "meter" })),
        ("tape", json!({ "type": "tape" }), json!({ "type": "tape", "drive": 1.0, "mix": 0.6 })),
        ("reverb", json!({ "type": "reverb" }), json!({ "type": "reverb", "size": 2.0, "pre_delay_ms": 250.0, "decay_seconds": 30.0, "damping": 1.0, "width": 1.5, "wet_db": 0.0, "dry_db": -60.0 })),
    ]
}

#[test]
fn the_sound_goes_through_without_asking_for_memory() {
    let mut found = Vec::new();
    for (name, first, second) in effects() {
        let (first, second) = (chain(&first), chain(&second));
        let shared = ChainShared::new();
        shared.set(&first);
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        // The blocks are made beforehand: only the processing is watched.
        let mut blocks: Vec<Vec<f32>> = (0..200).map(|index| sound(480, index * 480)).collect();
        let (before, after) = blocks.split_at_mut(100);
        let running = asked(|| before.iter_mut().for_each(|block| state.process(&shared, block)));
        // The setting is handed over by the window's thread (it may ask);
        // the sound's thread picks it up.
        shared.set(&second);
        let turned = asked(|| after.iter_mut().for_each(|block| state.process(&shared, block)));
        if running + turned > 0 {
            found.push(format!("{name}: asked {running} times running, {turned} after a turn"));
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[test]
fn comparing_a_chain_and_starting_a_meter_over_ask_for_no_memory() {
    // A chain with a delay of its own, compared and not, its meter started
    // over in between: the input is held in room made when the chain was.
    let spec: ChainSpec = serde_json::from_value(json!({ "slots": [
        { "id": 1, "enabled": true, "effect": { "type": "limiter", "ceiling_db": -6.0, "lookahead_ms": 4.0 } },
        { "id": 2, "enabled": true, "effect": { "type": "eq", "enabled": true, "preamp_db": 3.0 } },
        { "id": 3, "enabled": true, "effect": { "type": "meter" } }
    ] }))
    .unwrap();
    let shared = ChainShared::new();
    shared.set(&spec);
    let mut state = ChainState::new(48_000);
    state.prepare(&shared);
    let mut blocks: Vec<Vec<f32>> = (0..300).map(|index| sound(480, index * 480)).collect();
    let asked = asked(|| {
        for (index, block) in blocks.iter_mut().enumerate() {
            shared.watch_compare();
            shared.set_comparing(index % 100 >= 50);
            if index == 150 {
                shared.start_over(3);
            }
            state.process(&shared, block);
            std::hint::black_box(shared.take_readings(2));
        }
    });
    assert_eq!(asked, 0);
}
