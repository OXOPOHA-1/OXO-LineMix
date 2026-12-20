//! A program's own output device: Windows' per-program device setting.
//!
//! Windows lets each program be given another playback device than the
//! default one ("Volume mixer", the list beside each program). LineMix uses
//! it to give a program a cable of its own, so that everything the program
//! plays reaches LineMix: the sound of a program taken by "application
//! loopback" leaves out whatever the program plays as a communications
//! stream (the voices of a call), and nothing asks Windows for those.
//! Measured on the author's machine: a call-type tone of a program came out
//! of its capture as silence, and out of a cable the program was moved to
//! at exactly the level it was played at.
//!
//! The setting is not in the documented API. The interface is the one the
//! EarTrumpet project uses (its `IAudioPolicyConfigFactoryVariantFor21H2`
//! and `...ForDownlevel`, checked against its source): an activation
//! factory of the class below, IInspectable's six methods, nineteen others
//! not used here, then set, get and clear. A device is named by its device
//! interface path. The setting belongs to the program (all its processes,
//! and its next starts), but is asked for through one of its processes, and
//! not any one will do. Measured with Microsoft Edge: through the browser's
//! main process, which holds no audio session, "get" fails (E_INVALIDARG)
//! and "set" says yes but moves nothing (the program moved 52 s later, when
//! that process happened to open a session); through the helper process
//! that holds its sessions, both work at once. So a process Windows will
//! not answer for is never set through, and the caller is told so.

use std::ffi::c_void;

use windows::Win32::Media::Audio::{DEVINTERFACE_AUDIO_RENDER, EDataFlow, ERole, eCommunications, eConsole, eMultimedia, eRender};
use windows_core::{GUID, HRESULT, HSTRING};

#[link(name = "combase", kind = "raw-dylib")]
unsafe extern "system" {
    fn RoGetActivationFactory(class: *mut c_void, iid: *const GUID, factory: *mut *mut c_void) -> HRESULT;
}

const CLASS: &str = "Windows.Media.Internal.AudioPolicyConfig";
/// Windows 10 21H2 and later, then the builds before it.
const INTERFACES: [GUID; 2] = [GUID::from_u128(0xab3d4648_e242_459f_b02f_541c70306324), GUID::from_u128(0x2a59116d_6c4f_45e0_a74f_707e3fef9258)];
/// Where "set" sits in the interface's table: after IUnknown's three,
/// IInspectable's three and nineteen others. "Get" follows it.
const SET_SLOT: usize = 3 + 3 + 19;
type SetFn = unsafe extern "system" fn(*mut c_void, u32, EDataFlow, ERole, *mut c_void) -> HRESULT;
type GetFn = unsafe extern "system" fn(*mut c_void, u32, EDataFlow, ERole, *mut *mut c_void) -> HRESULT;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;

/// The purposes a program plays sound for; all three go to its own output.
const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

/// Windows' per-program device setting, held while it is used.
struct Setting(*mut c_void);

impl Setting {
    fn open() -> Option<Self> {
        // Asked from whatever thread looks around: one that has not said
        // how it uses COM is given the usual way (once, for its life).
        thread_local! {
            static COM: bool = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) }.is_ok();
        }
        COM.with(|_| ());
        let class = HSTRING::from(CLASS);
        INTERFACES.iter().find_map(|interface| {
            let mut factory: *mut c_void = std::ptr::null_mut();
            // An HSTRING is one pointer: passed as it is.
            let got = unsafe { RoGetActivationFactory(std::mem::transmute_copy(&class), interface, &mut factory) };
            (got.is_ok() && !factory.is_null()).then_some(Self(factory))
        })
    }

    unsafe fn method(&self, slot: usize) -> *const c_void {
        unsafe { *(*(self.0 as *const *const *const c_void)).add(slot) }
    }

    fn set(&self, pid: u32, role: ERole, path: &HSTRING) -> bool {
        unsafe {
            let set: SetFn = std::mem::transmute(self.method(SET_SLOT));
            set(self.0, pid, eRender, role, std::mem::transmute_copy(path)).is_ok()
        }
    }

    fn get(&self, pid: u32, role: ERole) -> Option<String> {
        unsafe {
            let get: GetFn = std::mem::transmute(self.method(SET_SLOT + 1));
            let mut path: *mut c_void = std::ptr::null_mut();
            if get(self.0, pid, eRender, role, &mut path).is_err() {
                return None;
            }
            // Ours to free: taken into an HSTRING, which does.
            let path: HSTRING = std::mem::transmute(path);
            Some(path.to_string_lossy())
        }
    }
}

impl Drop for Setting {
    fn drop(&mut self) {
        unsafe {
            let release: ReleaseFn = std::mem::transmute(self.method(2));
            release(self.0);
        }
    }
}

/// The device interface path of playback endpoint `endpoint` (its id as
/// Windows gives it), which is how the setting names a device.
fn path_of(endpoint: &str) -> String {
    format!("\\\\?\\SWD#MMDEVAPI#{endpoint}#{{{:?}}}", DEVINTERFACE_AUDIO_RENDER).to_lowercase().replace("swd#mmdevapi", "SWD#MMDEVAPI")
}

/// The endpoint id inside a device interface path, lower-cased; `None` for
/// an empty path (no device of its own) or anything else.
fn endpoint_in(path: &str) -> Option<String> {
    let rest = path.to_lowercase();
    let rest = rest.strip_prefix("\\\\?\\swd#mmdevapi#")?;
    Some(rest.rsplit_once('#')?.0.to_owned())
}

/// Give the program that process `pid` belongs to playback endpoint
/// `endpoint` as its own output for everything it plays, or with `None`
/// take its own output away again (it plays where Windows plays by
/// default). Returns whether Windows took it. Nothing is asked when it is
/// so already: asking moves the program's running streams. Through a
/// process Windows will not answer for, nothing is set, and it was not done.
pub fn set_output(pid: u32, endpoint: Option<&str>) -> bool {
    let Some(setting) = Setting::open() else { return false };
    let wanted = endpoint.map(str::to_lowercase);
    let Some(now) = ROLES.into_iter().map(|role| setting.get(pid, role).map(|path| endpoint_in(&path))).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let path = HSTRING::from(endpoint.map(path_of).unwrap_or_default());
    ROLES.into_iter().zip(now).fold(true, |all, (role, now)| (now == wanted || setting.set(pid, role, &path)) && all)
}

/// Windows will not say, through the process asked about, what its program
/// plays into: the process holds no audio session (see the module), or the
/// setting is not there at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

/// The playback endpoint the program of process `pid` has as its own
/// output (for ordinary sound), lower-cased; `Ok(None)` when it has none
/// and plays where Windows plays by default.
pub fn output_of(pid: u32) -> Result<Option<String>, Refused> {
    let setting = Setting::open().ok_or(Refused)?;
    setting.get(pid, eConsole).map(|path| endpoint_in(&path)).ok_or(Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_named_by_its_interface_path_and_read_back_from_it() {
        let endpoint = "{0.0.0.00000000}.{DC6AC276-a3c9-4b9e-a1e7-da9fe9928f4c}";
        let path = path_of(endpoint);
        // As measured: Windows took exactly this for that endpoint.
        assert_eq!(path, "\\\\?\\SWD#MMDEVAPI#{0.0.0.00000000}.{dc6ac276-a3c9-4b9e-a1e7-da9fe9928f4c}#{e6327cad-dcec-4949-ae8a-991e976a79d2}");
        assert_eq!(endpoint_in(&path).as_deref(), Some(endpoint.to_lowercase().as_str()));
        assert_eq!(endpoint_in(""), None);
        assert_eq!(endpoint_in("something else"), None);
    }

    #[test]
    fn this_program_has_no_output_of_its_own_and_asking_changes_nothing() {
        // Whatever Windows this runs on: reading is harmless, and a program
        // that was never given a device has none, or, holding no audio
        // session, is not answered for.
        let pid = std::process::id();
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let answer = output_of(pid);
        assert!(matches!(answer, Ok(None) | Err(Refused)), "{answer:?}");
        // Taking away what is not there asks Windows nothing: done where
        // Windows answers, and never set through where it does not.
        if Setting::open().is_some() {
            assert_eq!(set_output(pid, None), answer.is_ok());
        }
    }
}
