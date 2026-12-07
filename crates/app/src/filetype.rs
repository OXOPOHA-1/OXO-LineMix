//! Makes `*.linemix` files (see `share`) open in the program on a double
//! click, for this user only: a few values under `HKEY_CURRENT_USER`, no
//! administrator rights. Done at each start, so that the files follow the
//! program when it is moved; nothing is written when it is all there already.

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::PCWSTR;

/// The name the file type goes by in the registry.
const CLASS: &str = "OXO.LineMix.File";

pub fn register() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let extension = format!("Software\\Classes\\.{}", crate::share::EXTENSION);
    let class = format!("Software\\Classes\\{CLASS}");
    let values = [
        (extension, CLASS.to_owned()),
        (class.clone(), "OXO LineMix".to_owned()),
        (format!("{class}\\DefaultIcon"), format!("\"{exe}\",0")),
        (format!("{class}\\shell\\open\\command"), format!("\"{exe}\" \"%1\"")),
    ];
    let mut changed = false;
    for (key, value) in &values {
        if read(key).as_deref() != Some(value.as_str()) {
            changed |= write(key, value);
        }
    }
    if changed {
        // Explorer shows the files with their icon at once.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

/// The default value of `key`.
fn read(key: &str) -> Option<String> {
    let key = crate::wide(key);
    let mut buffer = vec![0u16; 4096];
    let mut bytes = (buffer.len() * 2) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
    };
    result.ok().ok()?;
    let units = (bytes as usize / 2).min(buffer.len());
    let text = &buffer[..units];
    let end = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
    Some(String::from_utf16_lossy(&text[..end]))
}

/// Set the default value of `key`, making the key if need be.
fn write(key: &str, value: &str) -> bool {
    let key = crate::wide(key);
    let value = crate::wide(value);
    let bytes = (value.len() * 2) as u32;
    let result =
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR::null(), REG_SZ.0, Some(value.as_ptr() as *const _), bytes) };
    if let Err(error) = result.ok() {
        log::warn!("could not register the settings file type: {}", error.message());
        return false;
    }
    true
}
