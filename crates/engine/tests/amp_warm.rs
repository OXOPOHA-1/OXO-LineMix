//! Is everything an amplifier needs once in the program's life worked out
//! where its setting is given, and none of it left to the sound's thread?
//! An amplifier added to a line that is running is made there, in the
//! middle of the sound: the first of the program must ask for no more
//! memory at that moment than any later one does. (A table built on first
//! use is asked for by whoever comes first.)
//!
//! Alone in its file, and so in its process: a test beside it that made an
//! amplifier earlier would have built everything already.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use linemix_engine::{ChainShared, ChainSpec, ChainState};
use serde_json::json;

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
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// How many times `run` asked for memory.
fn asked(run: impl FnOnce()) -> usize {
    ASKED.with(|asked| asked.set(0));
    WATCHING.with(|watching| watching.set(true));
    run();
    WATCHING.with(|watching| watching.set(false));
    ASKED.with(Cell::get)
}

/// A line with one plain effect, and with an amplifier (its pedal on) after it.
fn chain(with_amp: bool) -> ChainSpec {
    let mut slots = vec![json!({ "id": 1, "enabled": true, "effect": { "type": "stereo", "width": 1.2 } })];
    if with_amp {
        slots.push(json!({ "id": 2, "enabled": true, "effect": { "type": "amp", "pedal": true } }));
    }
    serde_json::from_value(json!({ "slots": slots })).unwrap()
}

#[test]
fn the_first_amplifier_added_to_a_running_line_asks_for_no_more_than_the_next() {
    let added = || {
        let shared = ChainShared::new();
        shared.set(&chain(false));
        let mut state = ChainState::new(48_000);
        state.prepare(&shared);
        let mut block = vec![0.1f32; 960];
        state.process(&shared, &mut block);
        // The amplifier's setting is given here; the amplifier itself is
        // made with the next block of sound.
        shared.set(&chain(true));
        asked(|| state.process(&shared, &mut block))
    };
    let (first, next) = (added(), added());
    assert!(next > 0, "the amplifier was not made where this test looks");
    assert_eq!(first, next, "the first amplifier of the program built something of its own on the sound's thread");
}
