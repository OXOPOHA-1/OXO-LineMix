//! MIDI keyboards: the notes held on any MIDI input of the computer, for the
//! synth to play. Windows' own MIDI service (winmm) calls back on a thread
//! of its own for every message; the note being played (the last one
//! pressed of those still held, as a mono synth plays) and how hard it was
//! struck are published in one atomic word that the audio thread only
//! reads.
//!
//! The inputs are open only while the application says a synth plays from
//! them (see [`keep_listening`] and [`stop_listening`]). Open for as long
//! as the program ran, they were taken from every other program: with most
//! drivers an input one program has cannot be opened by another. While they
//! are wanted a thread of this module's own looks at them every second,
//! away from the audio thread and from the window (hidden in the tray it
//! draws nothing, and looked for nothing): a keyboard plugged in later, or
//! unplugged and plugged in again, is found there.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::thread::Thread;
use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::Media::Audio::{
    CALLBACK_FUNCTION, HMIDIIN, MIDIINCAPSW, midiInClose, midiInGetDevCapsW, midiInGetID, midiInGetNumDevs, midiInOpen, midiInReset, midiInStart,
};

/// The note played and its velocity: the note plus one in the low byte,
/// the velocity in the next (0: none held).
static PLAYING: AtomicU32 = AtomicU32::new(0);

/// Windows sends a short message as MIM_DATA, and MIM_CLOSE when an input
/// is closed.
const MIM_CLOSE: u32 = 0x3C2;
const MIM_DATA: u32 = 0x3C3;
/// What Windows answers about a handle that leads nowhere any more: it is
/// no handle, or its device has gone from under it.
const MMSYSERR_INVALHANDLE: u32 = 5;
const MMSYSERR_NODRIVER: u32 = 6;

/// How often the inputs are looked at while they are wanted.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// An input open: its name, the id Windows knew it by at the last look (the
/// ids move up when a device before it goes), and its handle.
#[derive(Clone)]
struct Port {
    name: String,
    id: usize,
    handle: usize,
}

struct Inputs {
    /// The inputs open.
    open: Vec<Port>,
    /// The names of all the inputs there were at the last look, in the
    /// order of their ids: those of ours and those that would not open.
    seen: Vec<String>,
    /// The notes held, oldest first, with their velocities and the input
    /// they came from.
    held: Vec<(u8, u8, usize)>,
}

impl Inputs {
    fn new() -> Self {
        Self { open: Vec::new(), seen: Vec::new(), held: Vec::with_capacity(16) }
    }

    /// Publish the note played now: the last one pressed of those held.
    fn publish(&self, playing: &AtomicU32) {
        let word = self.held.last().map_or(0, |(note, velocity, _)| (u32::from(*note) + 1) | (u32::from(*velocity) << 8));
        playing.store(word, Ordering::Release);
    }
}

static INPUTS: LazyLock<Mutex<Inputs>> = LazyLock::new(|| Mutex::new(Inputs::new()));
/// Whether a synth plays from the inputs now, and the thread that looks at
/// them (none if it could not be started).
static WANTED: AtomicBool = AtomicBool::new(false);
static WATCHER: OnceLock<Option<Thread>> = OnceLock::new();

/// The note played now and how hard (1 to 127), if any is held.
pub fn playing() -> Option<(u8, u8)> {
    let word = PLAYING.load(Ordering::Acquire);
    let note = (word & 0xff) as u8;
    (note > 0).then(|| (note - 1, ((word >> 8) & 0x7f) as u8))
}

/// What is asked of Windows, so that the keeping of the inputs can be tried
/// with no MIDI device there.
trait Ports {
    /// The names of the MIDI inputs there are now, in the order of their ids.
    fn present(&mut self) -> Vec<String>;
    /// Open the input with this id and start it: its handle, or none while
    /// another program holds it.
    fn open(&mut self, id: usize) -> Option<usize>;
    /// Whether a handle still leads to its device.
    fn alive(&mut self, handle: usize) -> bool;
    fn close(&mut self, handle: usize);
}

struct Winmm;

impl Ports for Winmm {
    fn present(&mut self) -> Vec<String> {
        // SAFETY: plain winmm calls; `caps` is a valid buffer of the size given.
        let count = unsafe { midiInGetNumDevs() };
        (0..count)
            .map(|id| {
                let mut caps = MIDIINCAPSW::default();
                let found = unsafe { midiInGetDevCapsW(id as usize, &mut caps, std::mem::size_of::<MIDIINCAPSW>() as u32) } == 0;
                let raw = caps.szPname;
                if found { String::from_utf16_lossy(&raw).trim_end_matches('\0').to_owned() } else { String::new() }
            })
            .collect()
    }

    fn open(&mut self, id: usize) -> Option<usize> {
        let mut handle = HMIDIIN::default();
        // SAFETY: valid arguments; the callback is an `extern "system"`
        // function that lives as long as the program.
        let opened = unsafe { midiInOpen(&mut handle, id as u32, Some(on_message as *const () as usize), None, CALLBACK_FUNCTION) } == 0;
        if !opened {
            return None;
        }
        // SAFETY: the handle just opened.
        if unsafe { midiInStart(handle) } != 0 {
            unsafe { midiInClose(handle) };
            return None;
        }
        Some(handle.0 as usize)
    }

    fn alive(&mut self, handle: usize) -> bool {
        // Windows tells nobody that a device has gone, and its handle does
        // not come back to life when the device does; asked anything about
        // such a handle, it says there is no driver. Only these two answers
        // count: on any other the input is kept, not opened anew (with its
        // held note lost) every second.
        let mut id = 0u32;
        // SAFETY: a handle this module opened and has not closed.
        let answer = unsafe { midiInGetID(HMIDIIN(handle as *mut _), &mut id) };
        answer != MMSYSERR_INVALHANDLE && answer != MMSYSERR_NODRIVER
    }

    fn close(&mut self, handle: usize) {
        // SAFETY: a handle this module opened and has not closed.
        unsafe {
            midiInReset(HMIDIIN(handle as *mut _));
            midiInClose(HMIDIIN(handle as *mut _));
        }
    }
}

/// Which of its name the one at `index` is: the n-th of a name here stands
/// for the n-th of that name there (two keyboards of one model).
fn ordinal(names: &[String], index: usize) -> usize {
    names[..index].iter().filter(|name| **name == names[index]).count()
}

/// Where the n-th of a name is.
fn place(names: &[String], name: &str, nth: usize) -> Option<usize> {
    names.iter().enumerate().filter(|(_, other)| other.as_str() == name).nth(nth).map(|(index, _)| index)
}

/// One look at the inputs. While they are `wanted`: every input there is
/// gets opened (one another program holds is tried again each time), and
/// those that have gone are let go of, with any note they held. Otherwise
/// all are closed.
fn look(ports: &mut impl Ports, inputs: &Mutex<Inputs>, playing: &AtomicU32, wanted: bool) {
    let present = if wanted { ports.present() } else { Vec::new() };
    let (open, seen) = {
        let inputs = inputs.lock();
        (inputs.open.clone(), inputs.seen.clone())
    };
    let how_many = |names: &[String], name: &str| names.iter().filter(|other| other.as_str() == name).count();
    // Each of ours is kept, under the id it has now, or let go of.
    let mut kept: Vec<(usize, usize)> = Vec::new();
    let mut gone: Vec<usize> = Vec::new();
    for port in &open {
        // As many of its name as at the last look: the same devices in the
        // same order, whatever came or went around them. More or fewer:
        // nothing tells which of them it was (paired by their order, the
        // first of two keyboards of one model unplugged closed the second,
        // the one still there), so all of that name are opened afresh.
        let same = seen.get(port.id) == Some(&port.name) && how_many(&present, &port.name) == how_many(&seen, &port.name);
        let id = if same { place(&present, &port.name, ordinal(&seen, port.id)) } else { None };
        match id {
            // Unplugged and plugged in again between two looks, it is
            // there under its name as before, but not behind this handle.
            Some(id) if ports.alive(port.handle) => kept.push((port.handle, id)),
            _ => gone.push(port.handle),
        }
    }
    {
        let mut inputs = inputs.lock();
        inputs.open.retain(|port| !gone.contains(&port.handle));
        for port in &mut inputs.open {
            if let Some((_, id)) = kept.iter().find(|(handle, _)| *handle == port.handle) {
                port.id = *id;
            }
        }
        // A key held as its keyboard was pulled out never comes up: the
        // note goes with the input, or the synth would drone on.
        inputs.held.retain(|(_, _, handle)| !gone.contains(handle));
        inputs.seen.clone_from(&present);
        inputs.publish(playing);
    }
    // Windows is called with the lock let go: its callback takes it.
    for handle in &gone {
        ports.close(*handle);
    }
    if !gone.is_empty() {
        // A key pressed just as its input was being closed.
        let mut inputs = inputs.lock();
        inputs.held.retain(|(_, _, handle)| !gone.contains(handle));
        inputs.publish(playing);
    }
    for (id, name) in present.iter().enumerate() {
        if name.is_empty() || kept.iter().any(|(_, open_at)| *open_at == id) {
            continue;
        }
        if let Some(handle) = ports.open(id) {
            inputs.lock().open.push(Port { name: name.clone(), id, handle });
            log::info!("MIDI input {name} opened");
        }
    }
}

/// The thread that looks at the inputs, started the first time they are
/// wanted. Everything asked of Windows is asked there: the window's thread
/// never waits for a driver.
fn watcher() -> Option<&'static Thread> {
    WATCHER
        .get_or_init(|| {
            let started = std::thread::Builder::new().name("linemix-midi".into()).spawn(|| {
                loop {
                    let wanted = WANTED.load(Ordering::Acquire);
                    look(&mut Winmm, &INPUTS, &PLAYING, wanted);
                    // Woken at once when what is wanted changes.
                    if wanted { std::thread::park_timeout(LOOK_EVERY) } else { std::thread::park() }
                }
            });
            if let Err(error) = &started {
                log::warn!("MIDI inputs cannot be looked for: {error}");
            }
            started.ok().map(|thread| thread.thread().clone())
        })
        .as_ref()
}

/// A synth plays from the MIDI inputs: open them all, and keep looking for
/// those plugged in later until [`stop_listening`]. Cheap to call again.
pub fn keep_listening() {
    if !WANTED.swap(true, Ordering::AcqRel)
        && let Some(watcher) = watcher()
    {
        watcher.unpark();
    }
}

/// No synth plays from the MIDI inputs any more: close them, for other
/// programs to have, and drop any note still held. Cheap to call again.
pub fn stop_listening() {
    if WANTED.swap(false, Ordering::AcqRel)
        && let Some(Some(watcher)) = WATCHER.get()
    {
        watcher.unpark();
    }
}

/// The names of the MIDI inputs being listened to.
pub fn inputs() -> Vec<String> {
    INPUTS.lock().open.iter().map(|port| port.name.clone()).collect()
}

/// A MIDI message arrived: a key pressed or let go changes the note played.
extern "system" fn on_message(input: HMIDIIN, message: u32, _instance: usize, data: usize, _time: usize) {
    let from = input.0 as usize;
    if message == MIM_CLOSE {
        // Closed (by this module, as a rule): its notes go with it.
        let mut inputs = INPUTS.lock();
        inputs.open.retain(|port| port.handle != from);
        inputs.held.retain(|(_, _, handle)| *handle != from);
        inputs.publish(&PLAYING);
        return;
    }
    if message != MIM_DATA {
        return;
    }
    let status = (data & 0xf0) as u8;
    let note = ((data >> 8) & 0x7f) as u8;
    let velocity = ((data >> 16) & 0x7f) as u8;
    let mut inputs = INPUTS.lock();
    match status {
        0x90 if velocity > 0 => {
            inputs.held.retain(|(held, _, _)| *held != note);
            if inputs.held.len() < inputs.held.capacity() {
                inputs.held.push((note, velocity, from));
            }
        }
        0x80 | 0x90 => inputs.held.retain(|(held, _, _)| *held != note),
        // All notes off, all sound off.
        0xb0 if note == 123 || note == 120 => inputs.held.clear(),
        _ => return,
    }
    inputs.publish(&PLAYING);
}

#[cfg(test)]
pub(crate) fn play_for_test(note: Option<(u8, u8)>) {
    PLAYING.store(note.map_or(0, |(note, velocity)| (u32::from(note) + 1) | (u32::from(velocity) << 8)), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer's MIDI inputs, made up.
    struct Device {
        name: &'static str,
        /// The number a test knows it by.
        number: usize,
        /// Which plugging-in of all there have been this one is.
        life: usize,
        /// Another program holds it.
        taken: bool,
    }

    #[derive(Default)]
    struct Desk<'a> {
        /// The inputs there are, in Windows' order.
        there: Vec<Device>,
        lives: usize,
        /// Every handle given out (a handle is its place here plus one):
        /// the device's number, which plugging-in of it, whether still open.
        handles: Vec<(usize, usize, bool)>,
        /// A key that is pressed just as its input is being closed.
        late_key: Option<(&'a Mutex<Inputs>, &'a AtomicU32)>,
    }

    impl Desk<'_> {
        fn plug(&mut self, name: &'static str, number: usize) {
            self.lives += 1;
            self.there.push(Device { name, number, life: self.lives, taken: false });
        }
        fn unplug(&mut self, number: usize) {
            self.there.retain(|device| device.number != number);
        }
        fn leads_somewhere(&self, life: usize) -> bool {
            self.there.iter().any(|device| device.life == life)
        }
        /// The devices really listened to: open, and not through a handle
        /// from before they were plugged in again.
        fn listening(&self) -> Vec<usize> {
            let mut numbers: Vec<usize> = self.handles.iter().filter(|(_, life, open)| *open && self.leads_somewhere(*life)).map(|(number, ..)| *number).collect();
            numbers.sort_unstable();
            numbers
        }
        /// Handles kept open that lead nowhere.
        fn dead(&self) -> usize {
            self.handles.iter().filter(|(_, life, open)| *open && !self.leads_somewhere(*life)).count()
        }
        fn handle(&self, number: usize) -> usize {
            1 + self.handles.iter().position(|(other, _, open)| *open && *other == number).expect("it is open")
        }
        fn opens(&self) -> usize {
            self.handles.len()
        }
        fn closes(&self) -> usize {
            self.handles.iter().filter(|(.., open)| !open).count()
        }
    }

    impl Ports for Desk<'_> {
        fn present(&mut self) -> Vec<String> {
            self.there.iter().map(|device| device.name.to_owned()).collect()
        }
        fn open(&mut self, id: usize) -> Option<usize> {
            let device = &self.there[id];
            // One program at a time, this one included.
            if device.taken || self.handles.iter().any(|(_, life, open)| *open && *life == device.life) {
                return None;
            }
            self.handles.push((device.number, device.life, true));
            Some(self.handles.len())
        }
        fn alive(&mut self, handle: usize) -> bool {
            let (_, life, open) = self.handles[handle - 1];
            open && self.leads_somewhere(life)
        }
        fn close(&mut self, handle: usize) {
            if let Some((inputs, playing)) = self.late_key {
                let mut inputs = inputs.lock();
                inputs.held.push((60, 100, handle));
                inputs.publish(playing);
            }
            self.handles[handle - 1].2 = false;
        }
    }

    fn names(inputs: &Mutex<Inputs>) -> Vec<String> {
        inputs.lock().open.iter().map(|port| port.name.clone()).collect()
    }

    /// A key goes down on the device with this number.
    fn press(inputs: &Mutex<Inputs>, playing: &AtomicU32, desk: &Desk, number: usize, note: u8, velocity: u8) {
        let mut inputs = inputs.lock();
        inputs.held.push((note, velocity, desk.handle(number)));
        inputs.publish(playing);
    }

    fn word(note: u32, velocity: u32) -> u32 {
        (note + 1) | (velocity << 8)
    }

    #[test]
    fn the_second_of_a_name_is_told_from_the_first() {
        let names: Vec<String> = ["Keys", "Pad", "Keys"].map(String::from).to_vec();
        assert_eq!([ordinal(&names, 0), ordinal(&names, 1), ordinal(&names, 2)], [0, 0, 1]);
        assert_eq!([place(&names, "Keys", 1), place(&names, "Pad", 0), place(&names, "Keys", 2)], [Some(2), Some(1), None]);
    }

    #[test]
    fn the_inputs_are_open_only_while_a_synth_plays_from_them() {
        let (inputs, playing) = (Mutex::new(Inputs::new()), AtomicU32::new(0));
        let mut desk = Desk::default();
        desk.plug("Keys", 1);
        desk.plug("Pad", 2);
        // Nobody plays from them: none is touched.
        look(&mut desk, &inputs, &playing, false);
        assert_eq!(desk.opens(), 0);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!(names(&inputs), ["Keys", "Pad"]);
        // Looked at again with nothing changed, nothing is done.
        look(&mut desk, &inputs, &playing, true);
        assert_eq!((desk.opens(), desk.closes()), (2, 0));
        // A key is down as the synth is switched off: every input is given
        // back to other programs, and the note is not there waiting when
        // the synth is switched on again.
        press(&inputs, &playing, &desk, 1, 57, 90);
        assert_eq!(playing.load(Ordering::Acquire), word(57, 90));
        look(&mut desk, &inputs, &playing, false);
        assert!(desk.listening().is_empty() && names(&inputs).is_empty());
        assert_eq!((desk.closes(), playing.load(Ordering::Acquire)), (2, 0));
        look(&mut desk, &inputs, &playing, true);
        assert_eq!(desk.listening(), [1, 2]);
    }

    #[test]
    fn a_key_pressed_as_its_input_is_closed_does_not_stay_down() {
        let (inputs, playing) = (Mutex::new(Inputs::new()), AtomicU32::new(0));
        let mut desk = Desk::default();
        desk.plug("Keys", 1);
        look(&mut desk, &inputs, &playing, true);
        desk.late_key = Some((&inputs, &playing));
        look(&mut desk, &inputs, &playing, false);
        assert!(inputs.lock().held.is_empty());
        assert_eq!(playing.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_keyboard_plugged_in_again_is_opened_again_and_its_held_note_let_go() {
        let (inputs, playing) = (Mutex::new(Inputs::new()), AtomicU32::new(0));
        let mut desk = Desk::default();
        desk.plug("Keys", 1);
        desk.plug("Pad", 2);
        look(&mut desk, &inputs, &playing, true);
        // A key down on each, the keyboard's the later.
        press(&inputs, &playing, &desk, 2, 40, 80);
        press(&inputs, &playing, &desk, 1, 57, 90);
        // Pulled out and seen gone: its note goes and the pad's plays on.
        // The pad, now the first in Windows' list, is left as it is.
        desk.unplug(1);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!(names(&inputs), ["Pad"]);
        assert_eq!((desk.opens(), desk.closes(), desk.dead()), (2, 1, 0));
        assert_eq!(playing.load(Ordering::Acquire), word(40, 80));
        // Back: opened.
        desk.plug("Keys", 1);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!((desk.listening(), desk.opens()), (vec![1, 2], 3));
        // Out and in again between two looks: it is there under its name as
        // before, but the handle from before leads nowhere. Kept, it was
        // "listened to" and silent until the program was started again,
        // with the key that was down droning on.
        press(&inputs, &playing, &desk, 1, 57, 90);
        desk.unplug(1);
        desk.plug("Keys", 1);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!((desk.listening(), desk.dead()), (vec![1, 2], 0));
        assert_eq!((desk.opens(), desk.closes()), (4, 2));
        assert_eq!(playing.load(Ordering::Acquire), word(40, 80));
    }

    #[test]
    fn of_two_keyboards_of_one_name_the_one_still_there_stays_listened_to() {
        let (inputs, playing) = (Mutex::new(Inputs::new()), AtomicU32::new(0));
        let mut desk = Desk::default();
        desk.plug("USB MIDI", 1);
        desk.plug("USB MIDI", 2);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!(desk.listening(), [1, 2]);
        // The first of the two goes. Paired by their order in the list, it
        // was the second that got closed, and the handle of the one gone
        // was kept in its place.
        desk.unplug(1);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!((desk.listening(), desk.dead()), (vec![2], 0));
        assert_eq!(inputs.lock().open.iter().map(|port| (port.id, port.handle)).collect::<Vec<_>>(), [(0, desk.handle(2))]);
        // Back (Windows lists it after the other now): both, each once.
        desk.plug("USB MIDI", 1);
        look(&mut desk, &inputs, &playing, true);
        assert_eq!((desk.listening(), desk.dead()), (vec![1, 2], 0));
        let mut ids: Vec<usize> = inputs.lock().open.iter().map(|port| port.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, [0, 1]);
    }

    #[test]
    fn an_input_another_program_holds_is_tried_again_and_its_twin_left_alone() {
        let (inputs, playing) = (Mutex::new(Inputs::new()), AtomicU32::new(0));
        let mut desk = Desk::default();
        desk.plug("USB MIDI", 1);
        desk.plug("USB MIDI", 2);
        desk.there[0].taken = true;
        look(&mut desk, &inputs, &playing, true);
        look(&mut desk, &inputs, &playing, true);
        // The second is opened once, and not closed because the first of
        // its name is missing from ours.
        assert_eq!((desk.listening(), desk.opens(), desk.closes()), (vec![2], 1, 0));
        // The other program lets go: opened at the next look.
        desk.there[0].taken = false;
        look(&mut desk, &inputs, &playing, true);
        assert_eq!((desk.listening(), desk.closes()), (vec![1, 2], 0));
    }
}
