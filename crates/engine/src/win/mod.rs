//! Windows (WASAPI) backend.

pub mod apps;
pub mod capture;
pub mod devices;
pub mod format;
pub mod cue;
pub mod measure;
pub mod pads;
pub mod render;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_EVENT};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{
    AVRT_PRIORITY_HIGH, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, CreateEventW, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR, w};

/// Why a stream could not be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// The device or process does not exist right now.
    Missing,
    /// It exists but refused to open.
    Failed(String),
}

impl OpenError {
    pub(crate) fn from_win(context: &str, error: &windows::core::Error) -> Self {
        // E_NOTFOUND / ERROR_NOT_FOUND, AUDCLNT_E_DEVICE_INVALIDATED, ERROR_INVALID_PARAMETER for a dead pid.
        const MISSING: [u32; 3] = [0x8007_0490, 0x8889_0004, 0x8007_0057];
        if MISSING.contains(&(error.code().0 as u32)) {
            OpenError::Missing
        } else {
            OpenError::Failed(format!("{context}: {} (0x{:08X})", error.message(), error.code().0 as u32))
        }
    }
}

/// Keeps COM initialised on the current thread.
pub(crate) struct ComGuard {
    owned: bool,
}

impl ComGuard {
    pub(crate) fn new() -> Self {
        // Fails with RPC_E_CHANGED_MODE on a thread that already is an STA
        // (a UI thread). COM is usable there anyway; we just must not
        // balance an initialisation that was not ours.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { owned: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            unsafe { CoUninitialize() };
        }
    }
}

/// An owned Win32 event object.
pub(crate) struct Event(HANDLE);

// A kernel handle may be used from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    /// Auto-reset, initially unsignalled.
    pub(crate) fn new() -> windows::core::Result<Self> {
        unsafe { CreateEventW(None, false, false, PCWSTR::null()).map(Event) }
    }

    /// Stays signalled once set.
    pub(crate) fn new_manual() -> windows::core::Result<Self> {
        unsafe { CreateEventW(None, true, false, PCWSTR::null()).map(Event) }
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0
    }

    pub(crate) fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }

    /// True if the event became signalled within `ms`.
    pub(crate) fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_EVENT(0) }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// What woke a stream thread up.
pub(crate) enum Wake {
    Audio,
    Stop,
    Timeout,
}

pub(crate) fn wait_audio_or_stop(audio: &Event, stop: &Event, ms: u32) -> Wake {
    let handles = [stop.handle(), audio.handle()];
    match unsafe { WaitForMultipleObjects(&handles, false, ms) } {
        WAIT_EVENT(0) => Wake::Stop,
        WAIT_EVENT(1) => Wake::Audio,
        _ => Wake::Timeout,
    }
}

/// Have this thread's processor treat numbers too small to matter as zero.
/// A sound dying away (into the silence a noise suppressor leaves between
/// words, or the tail of an echo or a filter) passes through numbers so
/// small that the processor works on each of them tens of times slower than
/// on an ordinary one: a chain of effects that keeps up easily with speech
/// can then fall behind in a pause, and the line crackles. Every program
/// that processes sound in real time does this on its audio threads; it
/// changes nothing that can be heard (those numbers are far below -300 dB).
pub fn flush_denormals() {
    #[cfg(target_arch = "x86_64")]
    #[allow(deprecated)]
    unsafe {
        use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
        // Flush to zero (bit 15) and denormals are zero (bit 6).
        _mm_setcsr(_mm_getcsr() | 0x8040);
    }
}

/// Registers the current thread with the multimedia scheduler for the
/// lifetime of the guard, so audio keeps flowing while the system is busy.
pub(crate) struct ProAudioPriority(HANDLE);

impl ProAudioPriority {
    pub(crate) fn enter() -> Option<Self> {
        flush_denormals();
        let mut task_index = 0u32;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index).ok()? };
        // High within the task: other programs' threads, however busy, come
        // after the sound.
        unsafe {
            let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH);
        }
        Some(ProAudioPriority(handle))
    }
}

impl Drop for ProAudioPriority {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// UTF-16, NUL-terminated.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) unsafe fn pwstr_to_string(text: PWSTR) -> String {
    if text.is_null() { String::new() } else { unsafe { String::from_utf16_lossy(text.as_wide()) } }
}

pub(crate) fn utf16_until_nul(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}
