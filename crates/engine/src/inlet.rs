//! Sound handed to the engine from inside the program.
//!
//! A source usually comes from Windows: a device, a program. Sound that
//! LineMix already holds itself (what Windows plays into one of its own
//! cables) can be handed over directly instead of being recorded back from
//! Windows, which costs a device period and more of delay. Whoever has the
//! sound opens an inlet by name and pushes into it; a source of the kind
//! [`crate::SourceKind::Inlet`] with that name plays what is pushed.
//!
//! One writer and one reader at a time; both sides only ever take a lock
//! nobody else holds.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::dsp::CHANNELS;
use crate::win::Event;

/// Sound on its way into the engine: interleaved stereo at `rate`.
pub struct Inlet {
    rate: u32,
    producer: Mutex<Producer<f32>>,
    consumer: Mutex<Consumer<f32>>,
    /// Set whenever something was pushed, or the sound stopped.
    arrived: Event,
    /// The sound has stopped (see [`Inlet::stopped`]) and nothing has been
    /// pushed since.
    stopped: AtomicBool,
}

static INLETS: LazyLock<Mutex<HashMap<String, Arc<Inlet>>>> = LazyLock::new(Default::default);

/// How much an inlet holds for a reader that is not reading, seconds.
const ROOM_SECONDS: f64 = 0.5;

/// The inlet called `name`, carrying sound at `rate`; made if there is none
/// yet (or it was made for another rate). `None` only if Windows gives no
/// event to wake its reader with.
pub fn open(name: &str, rate: u32) -> Option<Arc<Inlet>> {
    let mut inlets = INLETS.lock();
    if let Some(inlet) = inlets.get(name).filter(|inlet| inlet.rate == rate) {
        return Some(inlet.clone());
    }
    let (producer, consumer) = RingBuffer::new((rate as f64 * ROOM_SECONDS) as usize * CHANNELS);
    let inlet = Arc::new(Inlet {
        rate,
        producer: Mutex::new(producer),
        consumer: Mutex::new(consumer),
        arrived: Event::new().ok()?,
        stopped: AtomicBool::new(false),
    });
    inlets.insert(name.to_owned(), inlet.clone());
    Some(inlet)
}

/// The inlet called `name`, if one was opened.
pub fn find(name: &str) -> Option<Arc<Inlet>> {
    INLETS.lock().get(name).cloned()
}

impl Inlet {
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Hand over interleaved stereo. With no room left (nobody is reading)
    /// what does not fit is dropped: a reader that starts gets it fresh.
    pub fn push(&self, stereo: &[f32]) {
        let mut producer = self.producer.lock();
        let count = stereo.len().min(producer.slots()) & !(CHANNELS - 1);
        if let Ok(mut chunk) = producer.write_chunk(count) {
            let (first, second) = chunk.as_mut_slices();
            let split = first.len();
            first.copy_from_slice(&stereo[..split]);
            second.copy_from_slice(&stereo[split..count]);
            chunk.commit_all();
        }
        drop(producer);
        self.stopped.store(false, Ordering::Release);
        self.arrived.set();
    }

    /// The sound stopped on purpose (the program stopped playing): what
    /// follows is a pause, not sound that came late.
    pub fn stopped(&self) {
        self.stopped.store(true, Ordering::Release);
        self.arrived.set();
    }

    /// The sound has stopped and has not started again. The writer says
    /// both in the order they happen, so this is how things stand now.
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(crate) fn arrived(&self) -> &Event {
        &self.arrived
    }

    /// Move everything that has been pushed to the end of `block`.
    pub(crate) fn take(&self, block: &mut Vec<f32>) {
        let mut consumer = self.consumer.lock();
        let count = consumer.slots() & !(CHANNELS - 1);
        if let Ok(chunk) = consumer.read_chunk(count) {
            let (first, second) = chunk.as_slices();
            block.extend_from_slice(first);
            block.extend_from_slice(second);
            chunk.commit_all();
        }
    }

    /// Forget what has been pushed and not read: it is old.
    pub(crate) fn discard(&self) {
        let mut consumer = self.consumer.lock();
        let count = consumer.slots();
        if let Ok(chunk) = consumer.read_chunk(count) {
            chunk.commit_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_pushed_comes_out_in_order_and_whole_frames_only() {
        let inlet = open("test: in order", 48_000).unwrap();
        assert!(Arc::ptr_eq(&inlet, &find("test: in order").unwrap()));
        assert!(Arc::ptr_eq(&inlet, &open("test: in order", 48_000).unwrap()), "opened twice, it is the same one");
        inlet.push(&[0.1, 0.2, 0.3, 0.4]);
        inlet.push(&[0.5, 0.6, 0.7]);
        let mut block = vec![9.0];
        inlet.take(&mut block);
        assert_eq!(block, [9.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        assert!(inlet.arrived().wait(0), "the reader was not woken");
        block.clear();
        inlet.take(&mut block);
        assert!(block.is_empty());
    }

    #[test]
    fn with_nobody_reading_the_new_is_dropped_and_the_old_can_be_forgotten() {
        let inlet = open("test: full", 1000).unwrap();
        let room = (1000.0 * ROOM_SECONDS) as usize * CHANNELS;
        inlet.push(&vec![1.0; room - 2]);
        // Six more samples, room for two: one frame goes in, none is split.
        inlet.push(&[2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
        let mut block = Vec::new();
        inlet.take(&mut block);
        assert_eq!(block.len(), room);
        assert_eq!(block[room - 2..], [2.0, 3.0]);
        inlet.push(&[1.0; 8]);
        inlet.discard();
        block.clear();
        inlet.take(&mut block);
        assert!(block.is_empty());
        // Another rate under the same name: a new one, the old is let go.
        assert_eq!(open("test: full", 2000).unwrap().rate(), 2000);
    }

    #[test]
    fn a_stop_wakes_the_reader_and_lasts_until_sound_comes_again() {
        let inlet = open("test: stops", 48_000).unwrap();
        assert!(!inlet.is_stopped());
        inlet.stopped();
        assert!(inlet.is_stopped());
        assert!(inlet.arrived().wait(0));
        inlet.push(&[0.0, 0.0]);
        assert!(!inlet.is_stopped());
    }
}
