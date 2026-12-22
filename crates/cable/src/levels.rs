//! Keeps the cables' levels in Windows where they belong: full and unmuted.
//!
//! A cable has no volume of its own (see [`crate::uac1`]), so Windows gives
//! each of its two ends a slider and a mute, and any program may move them.
//! Programs do: a browser's automatic gain, hearing a loud voice from a
//! cable it takes for a microphone, turns that "microphone" down in Windows
//! itself, for everybody who records from the cable and until somebody
//! turns it back up; volume keys turn a cable down when it is the default
//! device. The author's own cable was found at 94% after a call, and a
//! voice louder than the rest came out of it quieter each time it spoke. A
//! cable passes sound as it comes, so both its ends are held at full: a
//! change is undone as soon as Windows tells of it, and looked for once a
//! second besides.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows_core::BOOL;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl};
use windows::Win32::Media::Audio::{AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE_ACTIVE, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows_core::implement;

use crate::roles::Kind;

/// Whether an end of a cable is not as it should be.
fn is_off(level: f32, muted: bool) -> bool {
    muted || level < 0.999
}

/// Something changed at one of the cables' ends: the keeper is woken.
#[derive(Default)]
struct Bell {
    rung: Mutex<bool>,
    ring: Condvar,
    /// When cables were last heard to come or go.
    came: Mutex<Option<Instant>>,
}

static BELL: LazyLock<Arc<Bell>> = LazyLock::new(Arc::default);

/// Cables may have come or gone: the keeper looks at which there are.
pub fn look_again() {
    *BELL.came.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
    BELL.ring();
}

impl Bell {
    fn ring(&self) {
        *self.rung.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        self.ring.notify_one();
    }

    /// Wait for a ring, at most so long.
    fn wait(&self, at_most: Duration) {
        let rung = self.rung.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (mut rung, _) = self.ring.wait_timeout_while(rung, at_most, |rung| !*rung).unwrap_or_else(|poisoned| poisoned.into_inner());
        *rung = false;
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct Changed(Arc<Bell>);

impl IAudioEndpointVolumeCallback_Impl for Changed_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows_core::Result<()> {
        // Nothing is set from here (Windows forbids it in this call): the
        // keeper's own thread does it.
        self.0.ring();
        Ok(())
    }
}

/// How often the log is told of an end being put back. A browser's gain
/// can turn a cable down many times a second, and every time is put back;
/// a line for each filled the log.
const TELL_EVERY: Duration = Duration::from_secs(60);

/// One end of a cable being kept.
struct End {
    id: String,
    volume: IAudioEndpointVolume,
    told_by: IAudioEndpointVolumeCallback,
    /// When the log was last told of this end, and how many times it was
    /// put back since.
    told: Option<Instant>,
    untold: u32,
    /// Windows no longer answers for it: its cable was unplugged.
    gone: bool,
}

impl Drop for End {
    fn drop(&mut self) {
        unsafe {
            let _ = self.volume.UnregisterControlChangeNotify(&self.told_by);
        }
    }
}

/// Every live end of every LineMix cable, with word asked for of its changes.
fn ends(enumerator: &IMMDeviceEnumerator, bell: &Arc<Bell>, known: Vec<End>) -> Vec<End> {
    let mut known: Vec<Option<End>> = known.into_iter().map(Some).collect();
    let mut found = Vec::new();
    unsafe {
        for flow in [eRender, eCapture] {
            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { continue };
            for index in 0..collection.GetCount().unwrap_or(0) {
                let Ok(device) = collection.Item(index) else { continue };
                let Some(id) = crate::defaults::id_of(&device) else { continue };
                // One already kept stays as it is.
                if let Some(kept) = known.iter_mut().find(|end| end.as_ref().is_some_and(|end| end.id == id)) {
                    found.extend(kept.take());
                    continue;
                }
                if !matches!(crate::defaults::told(&device, id.clone()).kind, Kind::Cable(_)) {
                    continue;
                }
                let Ok(volume) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) else { continue };
                let told_by: IAudioEndpointVolumeCallback = Changed(bell.clone()).into();
                if volume.RegisterControlChangeNotify(&told_by).is_ok() {
                    found.push(End { id, volume, told_by, told: None, untold: 0, gone: false });
                }
            }
        }
    }
    found
}

/// Put every end back to full and unmuted; how many were not.
fn put_back(ends: &mut [End]) -> usize {
    let mut moved = 0;
    for end in ends {
        unsafe {
            let Ok(level) = end.volume.GetMasterVolumeLevelScalar() else {
                end.gone = true;
                continue;
            };
            let muted = end.volume.GetMute().map(BOOL::as_bool).unwrap_or(false);
            if is_off(level, muted) {
                let _ = end.volume.SetMasterVolumeLevelScalar(1.0, std::ptr::null());
                let _ = end.volume.SetMute(false, std::ptr::null());
                moved += 1;
                end.untold += 1;
                if is_time_to_tell(end.told, Instant::now()) {
                    let times = if end.untold > 1 { format!(" ({} times since last told)", end.untold) } else { String::new() };
                    log::info!("cable end {} was at {:.0}%{}: put back to full{times}", end.id, 100.0 * level, if muted { ", muted" } else { "" });
                    end.told = Some(Instant::now());
                    end.untold = 0;
                }
            }
        }
    }
    moved
}

/// Whether the log is told of an end put back now: the first time, then at
/// most once a minute.
fn is_time_to_tell(told: Option<Instant>, now: Instant) -> bool {
    told.is_none_or(|told| now.saturating_duration_since(told) >= TELL_EVERY)
}

/// How often the ends there are are listed when no cable was heard to come
/// or go. Listing them takes Windows several milliseconds where there are
/// many devices: done every second, it was most of what the program did
/// while it rested in the tray.
const LISTED_EVERY: Duration = Duration::from_secs(10);
/// For this long after one was, they are listed every time: an end may be
/// there only some seconds after its cable is.
const LISTED_ALWAYS_FOR: Duration = Duration::from_secs(20);

/// Whether the ends are listed again at `now`, last listed at `listed`, a
/// cable last heard to come or go at `came`.
fn is_time_to_list(listed: Option<Instant>, came: Option<Instant>, now: Instant) -> bool {
    let since = |then: Instant| now.saturating_duration_since(then);
    listed.is_none_or(|listed| since(listed) >= LISTED_EVERY) || came.is_some_and(|came| since(came) < LISTED_ALWAYS_FOR)
}

/// Start keeping the cables' levels, for as long as the program runs. Safe
/// to call more than once: there is one keeper.
pub fn keep() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = std::thread::Builder::new().name("linemix-cable-levels".into()).spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let Ok(enumerator) = (unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }) else {
            log::warn!("the cables' levels are not kept: no device list");
            return;
        };
        let bell = &*BELL;
        let mut kept: Vec<End> = Vec::new();
        let mut listed = None;
        loop {
            let now = Instant::now();
            let came = *bell.came.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if is_time_to_list(listed, came, now) {
                kept = ends(&enumerator, bell, kept);
                listed = Some(now);
            }
            put_back(&mut kept);
            if kept.iter().any(|end| end.gone) {
                kept.retain(|end| !end.gone);
                listed = None;
            }
            bell.wait(Duration::from_secs(1));
        }
    });
    if started.is_err() {
        STARTED.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cable_end_turned_down_or_muted_is_off() {
        assert!(!is_off(1.0, false));
        assert!(is_off(0.94, false), "the level the author's cable was found at");
        assert!(is_off(1.0, true));
        assert!(is_off(0.0, false));
    }

    #[test]
    fn an_end_put_back_is_told_of_the_first_time_and_then_once_a_minute() {
        let now = Instant::now();
        assert!(is_time_to_tell(None, now));
        assert!(!is_time_to_tell(Some(now), now + Duration::from_millis(100)));
        assert!(!is_time_to_tell(Some(now), now + Duration::from_secs(59)));
        assert!(is_time_to_tell(Some(now), now + TELL_EVERY));
    }

    #[test]
    fn the_ends_are_listed_every_second_only_while_cables_come_and_go() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert!(is_time_to_list(None, None, at(0)));
        // Nothing heard: every ten seconds.
        assert!((1..10).all(|s| !is_time_to_list(Some(at(0)), None, at(s))));
        assert!(is_time_to_list(Some(at(0)), None, at(10)));
        // A cable plugged in: each second while its ends may still come.
        assert!((100..120).all(|s| is_time_to_list(Some(at(s - 1)), Some(at(100)), at(s))));
        assert!(!is_time_to_list(Some(at(119)), Some(at(100)), at(120)));
    }

    #[test]
    fn the_bell_wakes_at_once_and_gives_up_in_time() {
        let bell = Arc::new(Bell::default());
        let began = std::time::Instant::now();
        bell.wait(Duration::from_millis(30));
        assert!(began.elapsed() >= Duration::from_millis(25));
        let ringer = bell.clone();
        std::thread::spawn(move || ringer.ring());
        let began = std::time::Instant::now();
        bell.wait(Duration::from_secs(5));
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}
