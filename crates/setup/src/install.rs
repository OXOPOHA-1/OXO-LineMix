//! What installing and removing do: files, shortcuts, the entry in Windows'
//! list of programs, and the cable driver. LineMix goes where programs go,
//! into Program Files, for everyone on the computer; the installer runs with
//! administrator rights for that (its manifest asks), and so the driver needs
//! no second question. Settings stay each user's own, in their APPDATA.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_PublicDesktop, IShellLinkW, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHGetKnownFolderPath, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, Interface, PCWSTR, w};

/// Where Windows keeps the entry of the program in its list of programs.
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\OXO LineMix";
/// The program's file.
pub const PROGRAM: &str = "linemix.exe";
/// The uninstaller's file, beside it.
pub const UNINSTALLER: &str = "uninstall.exe";
/// The driver's installer, as carried, and where it is kept for later.
pub const DRIVER: &str = "usbip-win2-setup.exe";
pub const DRIVER_LICENCE: &str = "usbip-win2-LICENSE.txt";
const SHORTCUT: &str = "OXO LineMix.lnk";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The usual place: Program Files (the 64-bit one).
pub fn default_folder() -> PathBuf {
    let base = ["ProgramW6432", "ProgramFiles"].iter().find_map(std::env::var_os).map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
    base.join("OXO LineMix")
}

/// Whether `folder` is one LineMix can be installed in: a full path on a
/// drive, below its root, with no character Windows refuses in a name.
pub fn usable_folder(folder: &str) -> bool {
    let folder = folder.trim();
    let bytes = folder.as_bytes();
    let on_a_drive = bytes.len() >= 4 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    on_a_drive
        && !folder[2..].contains(['<', '>', ':', '"', '|', '?', '*'])
        && folder[3..].split(['\\', '/']).all(|part| !part.is_empty() && !part.ends_with([' ', '.']))
}

/// Where LineMix is installed already, if it is.
pub fn installed_folder() -> Option<PathBuf> {
    read_string(UNINSTALL_KEY, "InstallLocation").map(PathBuf::from).filter(|folder| folder.join(PROGRAM).is_file())
}

/// Whether the cable driver is installed.
pub fn driver_installed() -> bool {
    ["ProgramW6432", "ProgramFiles"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|folder| Path::new(&folder).join("USBip").join("usbip.exe").is_file())
}

/// Whether LineMix is running: it holds its single-instance mutex.
pub fn linemix_running() -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("OXO.LineMix.Instance")) {
            Ok(handle) => {
                let _ = CloseHandle(handle);
                true
            }
            Err(_) => false,
        }
    }
}

/// What the user chose.
#[derive(Clone)]
pub struct Plan {
    pub folder: PathBuf,
    pub desktop: bool,
    pub start_menu: bool,
    pub driver: Driver,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    /// Installed already.
    Present,
    Now { restore_point: bool },
    Later,
}

/// One step of installing, for the progress list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Files,
    Shortcuts,
    Register,
    Driver,
}

/// How the driver step ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriverOutcome {
    Installed,
    /// Permission was not given.
    Declined,
    Failed,
    NotAsked,
}

/// Install, telling `progress` as each step starts. `program` and the
/// driver come from what the installer carries; `uninstaller` is the
/// installer itself without them.
pub fn install(
    plan: &Plan,
    program: &[u8],
    uninstaller: &[u8],
    driver: Option<(&[u8], &[u8])>,
    progress: &dyn Fn(Step),
) -> Result<DriverOutcome, String> {
    progress(Step::Files);
    let folder = &plan.folder;
    std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let exe = folder.join(PROGRAM);
    write_replacing(&exe, program)?;
    write_replacing(&folder.join(UNINSTALLER), uninstaller)?;
    write_replacing(&folder.join("LICENSE.txt"), include_bytes!("../../../LICENSE"))?;
    write_replacing(&folder.join("NOTICE.txt"), include_bytes!("../../../NOTICE"))?;
    if let Some((_, licence)) = driver {
        write_replacing(&folder.join(DRIVER_LICENCE), licence)?;
    }

    progress(Step::Shortcuts);
    let _com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    for (wanted, place) in [(plan.desktop, &FOLDERID_PublicDesktop), (plan.start_menu, &FOLDERID_CommonPrograms)] {
        let Some(at) = known_folder(place).map(|dir| dir.join(SHORTCUT)) else { continue };
        if wanted {
            make_shortcut(&at, &exe, folder)?;
        } else {
            let _ = std::fs::remove_file(&at);
        }
    }

    progress(Step::Register);
    register(folder, program.len() + uninstaller.len())?;

    let outcome = match (plan.driver, driver) {
        (Driver::Now { restore_point }, Some((installer, _))) => {
            progress(Step::Driver);
            let temp = std::env::temp_dir().join("OXO-LineMix-Setup");
            let _ = std::fs::create_dir_all(&temp);
            let path = temp.join(DRIVER);
            std::fs::write(&path, installer).map_err(|error| error.to_string())?;
            let outcome = run_driver_installer(&path, restore_point);
            let _ = std::fs::remove_file(&path);
            if outcome != DriverOutcome::Installed {
                // Kept for the Cables window to offer again.
                let _ = std::fs::write(folder.join(DRIVER), installer);
            }
            outcome
        }
        (Driver::Later, Some((installer, _))) => {
            // Kept beside the program, so that the Cables window can install
            // it whenever the user wants, without downloading anything.
            write_replacing(&folder.join(DRIVER), installer)?;
            DriverOutcome::NotAsked
        }
        _ => DriverOutcome::NotAsked,
    };
    Ok(outcome)
}

/// Write `bytes` to `path`, over whatever is there.
fn write_replacing(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Run the driver's own installer with administrator rights, quietly but
/// with its progress shown, and wait for it. With `restore_point`, a
/// restore point is made first, in the same elevated step, so that Windows
/// asks for permission once. Shared with the program's Cables window.
pub fn run_driver_installer(installer: &Path, restore_point: bool) -> DriverOutcome {
    let arguments = "/SILENT /SUPPRESSMSGBOXES /NORESTART /SP-";
    let (file, parameters) = if restore_point {
        let script = format!(
            "try {{ Checkpoint-Computer -Description 'OXO LineMix: before the cable driver' -RestorePointType MODIFY_SETTINGS -ErrorAction Stop }} catch {{ }}; \
             $p = Start-Process -FilePath '{}' -ArgumentList '{arguments}' -Wait -PassThru; exit $p.ExitCode",
            installer.display().to_string().replace('\'', "''")
        );
        ("powershell.exe".to_owned(), format!("-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command \"{script}\""))
    } else {
        (installer.display().to_string(), arguments.to_owned())
    };
    let file = wide(&file);
    let parameters = wide(&parameters);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND::default(),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        if let Err(error) = ShellExecuteExW(&mut info) {
            return if error.code() == ERROR_CANCELLED.to_hresult() { DriverOutcome::Declined } else { DriverOutcome::Failed };
        }
        if info.hProcess.is_invalid() {
            return DriverOutcome::Failed;
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if code == 0 && driver_installed() { DriverOutcome::Installed } else { DriverOutcome::Failed }
    }
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(String::from_utf16_lossy(raw.as_wide()));
        CoTaskMemFree(Some(raw.as_ptr() as *const _));
        Some(path)
    }
}

fn make_shortcut(at: &Path, target: &Path, folder: &Path) -> Result<(), String> {
    let fail = |error: windows::core::Error| format!("{}: {}", at.display(), error.message());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(fail)?;
        let target_wide = wide(&target.display().to_string());
        let folder_wide = wide(&folder.display().to_string());
        link.SetPath(PCWSTR(target_wide.as_ptr())).map_err(fail)?;
        link.SetWorkingDirectory(PCWSTR(folder_wide.as_ptr())).map_err(fail)?;
        link.SetDescription(w!("OXO LineMix: audio router")).map_err(fail)?;
        link.SetIconLocation(PCWSTR(target_wide.as_ptr()), 0).map_err(fail)?;
        let file: IPersistFile = link.cast().map_err(fail)?;
        let at_wide = wide(&at.display().to_string());
        file.Save(PCWSTR(at_wide.as_ptr()), true).map_err(fail)?;
    }
    Ok(())
}

fn set_string(key: &str, name: &str, value: &str) -> Result<(), String> {
    let (key_wide, name_wide, value_wide) = (wide(key), wide(name), wide(value));
    unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_wide.as_ptr()),
            PCWSTR(name_wide.as_ptr()),
            REG_SZ.0,
            Some(value_wide.as_ptr() as *const _),
            (value_wide.len() * 2) as u32,
        )
        .ok()
        .map_err(|error| error.message())
    }
}

fn set_number(key: &str, name: &str, value: u32) -> Result<(), String> {
    let (key_wide, name_wide) = (wide(key), wide(name));
    unsafe {
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, PCWSTR(key_wide.as_ptr()), PCWSTR(name_wide.as_ptr()), REG_DWORD.0, Some(&value as *const u32 as *const _), 4)
            .ok()
            .map_err(|error| error.message())
    }
}

fn read_string(key: &str, name: &str) -> Option<String> {
    read_string_in(HKEY_LOCAL_MACHINE, key, name)
}

/// A text value, `name` empty for the key's default one.
fn read_string_in(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (key_wide, name_wide) = (wide(key), wide(name));
    let name = if name.is_empty() { PCWSTR::null() } else { PCWSTR(name_wide.as_ptr()) };
    let mut buffer = vec![0u16; 2048];
    let mut bytes = (buffer.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            root,
            PCWSTR(key_wide.as_ptr()),
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let text = &buffer[..(bytes as usize / 2).min(buffer.len())];
    let end = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
    Some(String::from_utf16_lossy(&text[..end]))
}

/// The entry in Settings → Apps: name, version, icon, size, and how to remove.
fn register(folder: &Path, bytes: usize) -> Result<(), String> {
    let exe = folder.join(PROGRAM).display().to_string();
    let uninstaller = folder.join(UNINSTALLER).display().to_string();
    set_string(UNINSTALL_KEY, "DisplayName", "OXO LineMix")?;
    set_string(UNINSTALL_KEY, "DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    set_string(UNINSTALL_KEY, "Publisher", "OXOPOHA")?;
    set_string(UNINSTALL_KEY, "DisplayIcon", &format!("\"{exe}\",0"))?;
    set_string(UNINSTALL_KEY, "InstallLocation", &folder.display().to_string())?;
    set_string(UNINSTALL_KEY, "UninstallString", &format!("\"{uninstaller}\" --uninstall"))?;
    set_string(UNINSTALL_KEY, "URLInfoAbout", "https://github.com/OXOPOHA-1/OXO-LineMix")?;
    set_number(UNINSTALL_KEY, "EstimatedSize", (bytes / 1024) as u32)?;
    set_number(UNINSTALL_KEY, "NoModify", 1)?;
    set_number(UNINSTALL_KEY, "NoRepair", 1)?;
    Ok(())
}

/// Take LineMix off this computer: shortcuts, the entry in the list of
/// programs, the file type and autostart it registered, the files, and with
/// `settings` the user's settings too. The folder itself, which holds the
/// running uninstaller, goes after it exits (`remove_leftovers`).
pub fn uninstall(folder: &Path, settings: bool) {
    let _com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    for place in [&FOLDERID_PublicDesktop, &FOLDERID_CommonPrograms] {
        if let Some(dir) = known_folder(place) {
            let _ = std::fs::remove_file(dir.join(SHORTCUT));
        }
    }
    let delete_tree = |root: HKEY, key: &str| {
        let key = wide(key);
        unsafe {
            let _ = RegDeleteTreeW(root, PCWSTR(key.as_ptr()));
        }
    };
    delete_tree(HKEY_LOCAL_MACHINE, UNINSTALL_KEY);
    // What the program itself registered for the user removing it, but only
    // where it leads to this copy: another copy of LineMix elsewhere (a
    // portable one, say) keeps its file type and its autostart.
    let ours = |value: Option<String>| value.is_some_and(|value| leads_into(&value, folder));
    if ours(read_string_in(HKEY_CURRENT_USER, r"Software\Classes\OXO.LineMix.File\shell\open\command", "")) {
        delete_tree(HKEY_CURRENT_USER, r"Software\Classes\.linemix");
        delete_tree(HKEY_CURRENT_USER, r"Software\Classes\OXO.LineMix.File");
    }
    let run = r"Software\Microsoft\Windows\CurrentVersion\Run";
    if ours(read_string_in(HKEY_CURRENT_USER, run, "OXO LineMix")) {
        let run = wide(run);
        unsafe {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(run.as_ptr()), w!("OXO LineMix"));
        }
    }
    for name in [PROGRAM, DRIVER, DRIVER_LICENCE, "LICENSE.txt", "NOTICE.txt"] {
        let _ = std::fs::remove_file(folder.join(name));
    }
    if settings && let Some(appdata) = std::env::var_os("APPDATA") {
        let oxo = Path::new(&appdata).join("OXO");
        let _ = std::fs::remove_dir_all(oxo.join("LineMix"));
        // The OXO folder too, if nothing else of OXO lives there.
        let _ = std::fs::remove_dir(&oxo);
    }
}

/// Whether a registry value naming a program (`"C:\…\linemix.exe" "%1"`)
/// leads into `folder`.
fn leads_into(value: &str, folder: &Path) -> bool {
    let folder = folder.display().to_string().trim_end_matches('\\').to_lowercase();
    value.trim_start_matches('"').to_lowercase().starts_with(&format!("{folder}\\"))
}

/// Delete the uninstaller and its folder once it has exited: a small hidden
/// command that tries every second for half a minute.
pub fn remove_leftovers(folder: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let uninstaller = folder.join(UNINSTALLER);
    let script = format!(
        "for /l %i in (1,1,30) do @(ping -n 2 127.0.0.1 >nul & del /f /q \"{file}\" 2>nul & if not exist \"{file}\" (rmdir \"{dir}\" 2>nul & exit /b))",
        file = uninstaller.display(),
        dir = folder.display()
    );
    let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    // Given as it is: cmd reads its own quoting, not the one Rust would add.
    let _ = std::process::Command::new(comspec)
        .raw_arg(format!("/d /c \"{script}\""))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::usable_folder;

    #[test]
    fn a_folder_must_be_a_full_path_below_a_drive_with_proper_names() {
        for good in [r"C:\Program Files\OXO LineMix", r"D:\Apps\LineMix", "E:/Music tools/LineMix", r"C:\Програмы\LineMix"] {
            assert!(usable_folder(good), "{good}");
        }
        for bad in [
            "",
            r"C:\",
            "LineMix",
            r"\server\share\LineMix",
            r"C:\Users\x\AppData\Local\Programs\D:\Temp\LineMix",
            r"C:\Apps\Line|Mix",
            r"C:\Apps\LineMix.",
            "C:/Apps//LineMix",
        ] {
            assert!(!usable_folder(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod leads {
    use super::leads_into;
    use std::path::Path;

    #[test]
    fn only_values_leading_into_the_folder_count() {
        let folder = Path::new(r"C:\Program Files\OXO LineMix");
        assert!(leads_into(r#""C:\Program Files\OXO LineMix\linemix.exe" "%1""#, folder));
        assert!(leads_into(r#""c:\program files\oxo linemix\linemix.exe" --hidden"#, folder));
        assert!(!leads_into(r#""Q:\Projects\OXO linemix\target\release\linemix.exe" "%1""#, folder));
        assert!(!leads_into(r#""C:\Program Files\OXO LineMix Old\linemix.exe""#, folder));
    }
}
