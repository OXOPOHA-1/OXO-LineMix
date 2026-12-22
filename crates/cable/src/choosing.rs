//! Whether the user is choosing default devices in Windows at this moment.
//!
//! Windows does not say who made a device the default: the user in its sound
//! settings, or Windows itself for a device it has just met. The window in
//! front tells the two apart: nobody chooses without one of a few windows.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{BOOL, PWSTR};

/// The programs of Windows in whose windows a default device is chosen: its
/// settings, its old sound control panel, and the volume flyout of the
/// taskbar (its program's name changed with Windows 11 24H2).
const CHOOSERS: [&str; 4] = ["SystemSettings.exe", "rundll32.exe", "ShellExperienceHost.exe", "ShellHost.exe"];

/// Whether the window in front is one of those.
pub fn now() -> bool {
    programs_in_front().iter().any(|program| is_chooser(program))
}

fn is_chooser(program: &str) -> bool {
    CHOOSERS.iter().any(|chooser| chooser.eq_ignore_ascii_case(program))
}

/// The programs the window in front is of, by file name. More than one: a
/// Store app's window belongs to the frame Windows puts around it, and the
/// app itself has a window inside that.
pub fn programs_in_front() -> Vec<String> {
    unsafe extern "system" fn note(window: HWND, list: LPARAM) -> BOOL {
        // The list outlives the enumeration below, which calls this on its
        // own thread.
        let list = unsafe { &mut *(list.0 as *mut Vec<u32>) };
        let mut process = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        if process != 0 && !list.contains(&process) {
            list.push(process);
        }
        BOOL(1)
    }
    let mut processes: Vec<u32> = Vec::new();
    unsafe {
        let front = GetForegroundWindow();
        if front.is_invalid() {
            return Vec::new();
        }
        let list = LPARAM(&raw mut processes as isize);
        let _ = note(front, list);
        let _ = EnumChildWindows(Some(front), Some(note), list);
    }
    processes.into_iter().filter_map(program_of).collect()
}

/// The file name of the program running as `process`.
fn program_of(process: u32) -> Option<String> {
    let mut path = [0u16; 1024];
    let mut length = path.len() as u32;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let asked = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length);
        let _ = CloseHandle(handle);
        asked.ok()?;
    }
    let path = String::from_utf16_lossy(&path[..(length as usize).min(path.len())]);
    Path::new(&path).file_name().map(|name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_own_places_to_choose_a_device_are_known_and_others_are_not() {
        for program in ["SystemSettings.exe", "systemsettings.exe", "rundll32.exe", "ShellExperienceHost.exe", "ShellHost.exe"] {
            assert!(is_chooser(program), "{program}");
        }
        // The frame around every Store app, the desktop, ourselves.
        for program in ["ApplicationFrameHost.exe", "explorer.exe", "linemix.exe", "chrome.exe", ""] {
            assert!(!is_chooser(program), "{program}");
        }
    }

    #[test]
    fn a_running_program_is_known_by_its_file_name() {
        let own = std::env::current_exe().unwrap();
        assert_eq!(program_of(std::process::id()), Some(own.file_name().unwrap().to_string_lossy().into_owned()));
        assert_eq!(program_of(0), None);
        // Whatever is in front, or nothing: asked without harm.
        let _ = programs_in_front();
    }
}
