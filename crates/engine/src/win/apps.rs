//! Applications as audio sources: which programs are making sound, and which
//! processes belong to a program.

use std::collections::HashMap;

use windows::Win32::Foundation::{CloseHandle, S_OK};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2,
    IAudioSessionManager2, eRender,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{PCWSTR, PWSTR};

use super::{ComGuard, devices, utf16_until_nul, wide};

/// One running process.
#[derive(Clone, Debug)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent: u32,
    /// Executable file name, lower-cased ("chrome.exe").
    pub exe: String,
}

/// All running processes.
pub fn snapshot_processes() -> Vec<ProcessEntry> {
    let mut processes = Vec::with_capacity(256);
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return processes };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                processes.push(ProcessEntry {
                    pid: entry.th32ProcessID,
                    parent: entry.th32ParentProcessID,
                    exe: utf16_until_nul(&entry.szExeFile).to_lowercase(),
                });
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    processes
}

/// Full path of a process image, if we are allowed to ask.
pub fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length);
        let _ = CloseHandle(handle);
        result.ok()?;
        Some(String::from_utf16_lossy(&buffer[..length as usize]))
    }
}

/// File name of a path, lower-cased.
pub fn exe_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase()
}

/// Walk up from `pid` while the parent runs the same executable. Browsers
/// and Electron apps play audio from a helper process; the top-most process
/// of the program is the one whose tree contains all of its audio.
fn top_of_program(processes: &HashMap<u32, &ProcessEntry>, pid: u32) -> u32 {
    let mut current = pid;
    // Parent ids can be stale and form cycles; bound the walk.
    for _ in 0..64 {
        let Some(entry) = processes.get(&current) else { break };
        match processes.get(&entry.parent) {
            Some(parent) if parent.exe == entry.exe && parent.pid != current => current = parent.pid,
            _ => break,
        }
    }
    current
}

/// The top-most processes of every running instance of `exe_path`.
///
/// Capturing each returned process *with its tree* captures the whole program.
pub fn program_roots(processes: &[ProcessEntry], exe_path: &str) -> Vec<u32> {
    let name = exe_name(exe_path);
    let by_pid: HashMap<u32, &ProcessEntry> = processes.iter().map(|p| (p.pid, p)).collect();
    let mut roots: Vec<u32> = processes
        .iter()
        .filter(|p| p.exe == name)
        .filter(|p| !matches!(by_pid.get(&p.parent), Some(parent) if parent.exe == name && parent.pid != p.pid))
        .map(|p| p.pid)
        .collect();

    // Several programs can share a file name. Keep the instances that match
    // the full path; if none can be verified (no access), keep them all.
    let wanted = exe_path.to_lowercase();
    let verified: Vec<u32> =
        roots.iter().copied().filter(|&pid| process_path(pid).is_some_and(|p| p.to_lowercase() == wanted)).collect();
    if !verified.is_empty() {
        roots = verified;
    }
    roots.sort_unstable();
    roots
}

/// A program that has an audio session open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppInfo {
    /// Full path of the executable; this identifies the program.
    pub exe_path: String,
    /// Human-readable name from the executable's version information.
    pub name: String,
    /// Making sound right now (as opposed to merely holding a session).
    pub playing: bool,
}

/// Programs that currently have an audio session on any output device.
pub fn list_audio_apps() -> Vec<AppInfo> {
    let _com = ComGuard::new();
    let processes = snapshot_processes();
    let by_pid: HashMap<u32, &ProcessEntry> = processes.iter().map(|p| (p.pid, p)).collect();
    let own_pid = std::process::id();

    let mut apps: Vec<AppInfo> = Vec::new();
    for (pid, playing) in session_processes().unwrap_or_default() {
        let root = top_of_program(&by_pid, pid);
        if root == own_pid {
            continue;
        }
        let Some(exe_path) = process_path(root).or_else(|| process_path(pid)) else { continue };
        match apps.iter_mut().find(|app| app.exe_path.eq_ignore_ascii_case(&exe_path)) {
            Some(app) => app.playing |= playing,
            None => apps.push(AppInfo { name: display_name(&exe_path), exe_path, playing }),
        }
    }
    apps.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    apps
}

/// `(pid, is_playing)` for every live audio session on every render device.
fn session_processes() -> windows::core::Result<Vec<(u32, bool)>> {
    let mut found: Vec<(u32, bool)> = Vec::new();
    unsafe {
        let collection = devices::enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for index in 0..collection.GetCount()? {
            let Ok(device) = collection.Item(index) else { continue };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            for session_index in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(session_index) else { continue };
                let Ok(control) = windows::core::Interface::cast::<IAudioSessionControl2>(&session) else { continue };
                if control.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                let Ok(state) = control.GetState() else { continue };
                if state == AudioSessionStateExpired {
                    continue;
                }
                let Ok(pid) = control.GetProcessId() else { continue };
                if pid == 0 {
                    continue;
                }
                let playing = state == AudioSessionStateActive;
                match found.iter_mut().find(|(p, _)| *p == pid) {
                    Some(entry) => entry.1 |= playing,
                    None => found.push((pid, playing)),
                }
            }
        }
    }
    Ok(found)
}

/// The product description embedded in an executable ("Google Chrome"),
/// falling back to the file name without extension.
pub fn display_name(exe_path: &str) -> String {
    file_description(exe_path).filter(|name| !name.trim().is_empty()).unwrap_or_else(|| {
        let file = exe_path.rsplit(['\\', '/']).next().unwrap_or(exe_path);
        file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string()
    })
}

fn file_description(exe_path: &str) -> Option<String> {
    let path = wide(exe_path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, block.as_mut_ptr() as *mut _).ok()?;

        // The list of (language, code page) pairs the strings exist in.
        let mut data = std::ptr::null_mut();
        let mut length = 0u32;
        let query = wide("\\VarFileInfo\\Translation");
        let mut tables: Vec<(u16, u16)> = Vec::new();
        if VerQueryValueW(block.as_ptr() as *const _, PCWSTR(query.as_ptr()), &mut data, &mut length).as_bool()
            && !data.is_null()
        {
            let pairs = units_at(&block, data, length as usize / 2);
            tables.extend(pairs.chunks_exact(2).map(|pair| (pair[0], pair[1])));
        }
        // Common fallbacks: US English with Unicode or Latin-1 code page.
        tables.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);

        for (language, code_page) in tables {
            for field in ["FileDescription", "ProductName"] {
                let query = wide(&format!("\\StringFileInfo\\{language:04x}{code_page:04x}\\{field}"));
                let mut data = std::ptr::null_mut();
                let mut length = 0u32;
                if VerQueryValueW(block.as_ptr() as *const _, PCWSTR(query.as_ptr()), &mut data, &mut length)
                    .as_bool()
                    && !data.is_null()
                    && length > 0
                {
                    let text = units_at(&block, data, length as usize);
                    let value = utf16_until_nul(&text).trim().to_string();
                    if !value.is_empty() {
                        return Some(value);
                    }
                }
            }
        }
    }
    None
}

/// `count` UTF-16 units at `data`, a place `VerQueryValueW` pointed to inside
/// `block`, copied out. The block is bytes, so the place need not be aligned
/// for `u16` and is read byte by byte; and whatever the file claims, nothing
/// outside the block is read.
fn units_at(block: &[u8], data: *const std::ffi::c_void, count: usize) -> Vec<u16> {
    // A place before the block wraps round to an offset past its end.
    let start = (data as usize).wrapping_sub(block.as_ptr() as usize);
    let Some(bytes) = block.get(start..) else { return Vec::new() };
    bytes.chunks_exact(2).take(count).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_read_from_any_place_in_the_block_and_never_past_it() {
        let block = [0u8, b'A', 0, b'B', 0, 0, 0];
        // At an odd place, which a `u16` could not be read from directly.
        let at = unsafe { block.as_ptr().add(1) } as *const std::ffi::c_void;
        assert_eq!(units_at(&block, at, 3), [u16::from(b'A'), u16::from(b'B'), 0]);
        // A length past the end gives what is there.
        assert_eq!(units_at(&block, at, 100).len(), 3);
        // A place outside the block gives nothing.
        let before = block.as_ptr().wrapping_sub(4) as *const std::ffi::c_void;
        assert!(units_at(&block, before, 2).is_empty());
    }
}
