//! "Start with Windows", through the per-user Run key. No administrator
//! rights, no services, nothing left behind when turned off.

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::core::w;

pub fn set(enabled: bool) -> Result<(), String> {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("OXO LineMix");
    unsafe {
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let command = crate::wide(&format!("\"{}\" --hidden", exe.display()));
            let bytes = (command.len() * 2) as u32;
            RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0, Some(command.as_ptr() as *const _), bytes)
                .ok()
                .map_err(|e| e.message())
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) {
                error if error == ERROR_FILE_NOT_FOUND => Ok(()),
                error => error.ok().map_err(|e| e.message()),
            }
        }
    }
}
