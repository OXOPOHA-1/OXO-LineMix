//! How loud each source is right now, for effects on other lines that react
//! to it: music that steps back while somebody speaks, a line that opens
//! only while another one is live.
//!
//! A source's capture thread writes its level here once per block; a gate or
//! compressor that was told to listen to that source reads it. The level is
//! that of the captured signal, before the source's own effects, times its
//! volume, and zero while it is muted or not running. It is taken before the
//! effects so that nothing can be keyed to its own result: a gate keyed to
//! its own line would stay shut for good (shut means no level means never
//! open), and so would two lines keyed to each other.
//!
//! A source can be captured by several streams at once (an application has
//! one per process) and they all write into the same cell. A quiet one does
//! not get to overwrite a loud one's level for a moment, and a level nobody
//! has refreshed for a while is taken as silence: the source stopped.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use parking_lot::Mutex;

use crate::model::Id;

/// A lower level replaces the one in the cell only when that was written
/// longer ago than this, ms.
const OVERWRITE_AFTER_MS: u64 = 150;
/// A level older than this is no longer a level, ms.
const STALE_AFTER_MS: u64 = 500;

static LEVELS: LazyLock<Mutex<HashMap<Id, Arc<KeyCell>>>> = LazyLock::new(Default::default);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Milliseconds since the first one was asked for.
fn now_ms() -> u64 {
    START.elapsed().as_millis() as u64
}

/// The level of one source and when it was written. Reading and writing
/// take neither locks nor memory, so the audio threads may use it.
#[derive(Default)]
pub(crate) struct KeyCell {
    /// Linear, 1.0 = full scale, as the bits of an `f32`.
    level: AtomicU32,
    stamp: AtomicU64,
    /// Effects that follow this level (see [`Follow`]).
    followers: AtomicU32,
}

impl KeyCell {
    /// Offer the level of one block.
    pub(crate) fn publish(&self, level: f32) {
        self.publish_at(level, now_ms());
    }

    /// The level now; zero once nobody has written for a while.
    pub(crate) fn read(&self) -> f32 {
        self.read_at(now_ms())
    }

    fn publish_at(&self, level: f32, now: u64) {
        let level = if level.is_finite() { level.max(0.0) } else { 0.0 };
        let held = f32::from_bits(self.level.load(Ordering::Relaxed));
        let written = self.stamp.load(Ordering::Relaxed);
        if level >= held || now.saturating_sub(written) > OVERWRITE_AFTER_MS {
            self.level.store(level.to_bits(), Ordering::Relaxed);
            self.stamp.store(now, Ordering::Relaxed);
        }
    }

    fn read_at(&self, now: u64) -> f32 {
        if now.saturating_sub(self.stamp.load(Ordering::Relaxed)) > STALE_AFTER_MS {
            return 0.0;
        }
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Set the level whatever is in the cell, for tests.
    #[cfg(test)]
    pub(crate) fn force(&self, level: f32) {
        self.level.store(level.to_bits(), Ordering::Relaxed);
        self.stamp.store(now_ms(), Ordering::Relaxed);
    }
}

/// An effect's hold on the level of the source it follows. While there is
/// one, the source keeps running even when nothing it feeds is heard: the
/// effect needs its level.
pub(crate) struct Follow(Arc<KeyCell>);

impl Follow {
    /// The level now (see [`KeyCell::read`]).
    pub(crate) fn read(&self) -> f32 {
        self.0.read()
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.0.followers.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Follow the level of source `id`. Takes a lock, as [`level_of`] does.
pub(crate) fn follow(id: Id) -> Follow {
    let cell = level_of(id);
    cell.followers.fetch_add(1, Ordering::Relaxed);
    Follow(cell)
}

impl KeyCell {
    /// Whether an effect follows this level.
    pub(crate) fn is_followed(&self) -> bool {
        self.followers.load(Ordering::Relaxed) > 0
    }
}

/// The cell of source `id`. The same one for everybody who asks, whoever
/// asks first. Asking takes a lock: do it when setting up, not per block.
pub(crate) fn level_of(id: Id) -> Arc<KeyCell> {
    // The clock starts here, not on the audio thread.
    LazyLock::force(&START);
    LEVELS.lock().entry(id).or_default().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_followed_while_an_effect_follows_it() {
        let id = 9_000_777;
        assert!(!level_of(id).is_followed());
        let one = follow(id);
        let two = follow(id);
        assert!(level_of(id).is_followed());
        drop(one);
        assert!(level_of(id).is_followed());
        drop(two);
        assert!(!level_of(id).is_followed());
    }

    #[test]
    fn a_quiet_writer_does_not_flicker_over_a_loud_one() {
        let cell = KeyCell::default();
        cell.publish_at(0.5, 1000);
        // Another capture of the same source, idle, writes zero in between.
        cell.publish_at(0.0, 1100);
        assert_eq!(cell.read_at(1100), 0.5);
        // The loud one itself goes quiet: it follows once the old level is
        // older than the grace time.
        cell.publish_at(0.1, 1140);
        assert_eq!(cell.read_at(1140), 0.5);
        cell.publish_at(0.1, 1200);
        assert_eq!(cell.read_at(1200), 0.1);
        // A louder one is taken at once.
        cell.publish_at(0.9, 1201);
        assert_eq!(cell.read_at(1201), 0.9);
    }

    #[test]
    fn a_level_nobody_refreshes_is_silence() {
        let cell = KeyCell::default();
        cell.publish_at(0.7, 5000);
        assert_eq!(cell.read_at(5400), 0.7);
        assert_eq!(cell.read_at(5600), 0.0);
        // Never written: silence, not a stray value.
        assert_eq!(KeyCell::default().read_at(10), 0.0);
        // Rubbish is silence too.
        cell.publish_at(f32::NAN, 6000);
        assert_eq!(cell.read_at(6000), 0.0);
    }

    #[test]
    fn the_same_source_has_the_same_cell() {
        let one = level_of(8_100_001);
        let two = level_of(8_100_001);
        assert!(Arc::ptr_eq(&one, &two));
        one.publish(0.25);
        assert_eq!(two.read(), 0.25);
    }
}
