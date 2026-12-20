//! Keeps a newly plugged cable from becoming the Windows default device.
//!
//! The first time Windows meets an audio device it makes it the default for
//! playback and recording. For a real headset that is helpful; for a virtual
//! cable it silently sends all sound into a pipe nobody is listening to. So
//! the defaults are noted before a cable is plugged in and put back if the
//! cable took them.
//!
//! A cable the user has deliberately made their default keeps that role:
//! which roles a cable holds is recorded while it is plugged in (see
//! [`held_by`]) and passed back as `keep` the next time it is plugged in.
//!
//! Windows also remembers the sample format of every device it has seen. A
//! cable whose quality was changed would come back with a remembered format
//! it no longer offers and could not be opened, so the format is set to the
//! cable's own on every plug-in ([`set_format_of_cable`]).
//!
//! For putting defaults back, the newcomer is recognised by not having been
//! there before. A cable's own endpoints are recognised by the serial number
//! of the USB device they belong to ([`cable_serial_of`]), never by name:
//! Windows is free to decorate a name ("2- Cable"), and another device may
//! carry the same one. So a format is only ever set on the cable itself, and
//! nothing else plugged in meanwhile is touched.

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, MAX_DEVICE_ID_LEN,
};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, PCWSTR};

mod policy {
    // COM method names keep their Windows spelling.
    #![allow(non_snake_case)]

    use std::ffi::c_void;

    use windows::Win32::Media::Audio::ERole;
    use windows::core::{HRESULT, IUnknown, PCWSTR, interface};

    /// The shell's audio policy interface. It is not in the Windows SDK, but it
    /// is the only way to set a default endpoint and has kept this shape since
    /// Windows 7; the Sound control panel itself uses it.
    #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    pub unsafe trait IPolicyConfig: IUnknown {
        // Only `SetDefaultEndpoint` is called. The others are declared to keep
        // it in the right slot of the method table.
        unsafe fn GetMixFormat(&self, device: PCWSTR, format: *mut *mut c_void) -> HRESULT;
        unsafe fn GetDeviceFormat(&self, device: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
        unsafe fn ResetDeviceFormat(&self, device: PCWSTR) -> HRESULT;
        unsafe fn SetDeviceFormat(&self, device: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
        unsafe fn GetProcessingPeriod(&self, device: PCWSTR, default: i32, a: *mut i64, b: *mut i64) -> HRESULT;
        unsafe fn SetProcessingPeriod(&self, device: PCWSTR, period: *mut i64) -> HRESULT;
        unsafe fn GetShareMode(&self, device: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn SetShareMode(&self, device: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn GetPropertyValue(&self, device: PCWSTR, fx: i32, key: *const c_void, value: *mut c_void) -> HRESULT;
        unsafe fn SetPropertyValue(&self, device: PCWSTR, fx: i32, key: *const c_void, value: *mut c_void) -> HRESULT;
        unsafe fn SetDefaultEndpoint(&self, device: PCWSTR, role: ERole) -> HRESULT;
        unsafe fn SetEndpointVisibility(&self, device: PCWSTR, visible: i32) -> HRESULT;
    }

    /// Set the format `device` runs at (`endpoint`) and the format Windows
    /// mixes in for it (`mix`). Both are `WAVEFORMATEXTENSIBLE`.
    pub fn set_format(policy: &IPolicyConfig, device: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> bool {
        unsafe { policy.SetDeviceFormat(device, endpoint, mix).is_ok() }
    }

    /// Make `device` the default endpoint for `role`.
    pub fn set_default(policy: &IPolicyConfig, device: PCWSTR, role: ERole) -> bool {
        unsafe { policy.SetDefaultEndpoint(device, role).is_ok() }
    }
}
use policy::IPolicyConfig;

const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Every "default device" Windows keeps: playback and recording, each for
/// general use, media and calls.
const SLOTS: [(EDataFlow, ERole); 6] = [
    (eRender, eConsole),
    (eRender, eMultimedia),
    (eRender, eCommunications),
    (eCapture, eConsole),
    (eCapture, eMultimedia),
    (eCapture, eCommunications),
];

struct Com(bool);

impl Com {
    fn new() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

unsafe fn id_of(device: &IMMDevice) -> Option<String> {
    unsafe {
        let raw = device.GetId().ok()?;
        let id = String::from_utf16_lossy(raw.as_wide());
        CoTaskMemFree(Some(raw.as_ptr() as *const _));
        Some(id)
    }
}

/// The serial number of the LineMix cable that audio endpoint `endpoint` (an
/// id as Windows gives it) belongs to; `None` for an endpoint of anything
/// else. Each cable has its own (`CableSpec::serial`), so this tells cables
/// apart whatever Windows calls them.
pub fn cable_serial_of(endpoint: &str) -> Option<String> {
    let path: Vec<u16> = format!("SWD\\MMDEVAPI\\{endpoint}").encode_utf16().chain(std::iter::once(0)).collect();
    let mut node = 0u32;
    unsafe {
        if CM_Locate_DevNodeW(&mut node, PCWSTR(path.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        // Above the endpoint: the USB interface it is on, then the device.
        for _ in 0..4 {
            let mut parent = 0u32;
            if CM_Get_Parent(&mut parent, node, 0) != CR_SUCCESS {
                return None;
            }
            node = parent;
            let mut buffer = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
            if CM_Get_Device_IDW(node, &mut buffer, 0) != CR_SUCCESS {
                return None;
            }
            let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            if let Some(serial) = serial_in(&String::from_utf16_lossy(&buffer[..end])) {
                return Some(serial);
            }
        }
    }
    None
}

/// The serial number in the instance id of a LineMix cable's USB device
/// ("USB\VID_1209&PID_0001\LMX…"); `None` for anything else, the
/// cable's interfaces included.
fn serial_in(instance: &str) -> Option<String> {
    let mut parts = instance.split('\\');
    let (bus, hardware, serial) = (parts.next()?, parts.next()?, parts.next()?);
    let ours = [crate::uac1::PRODUCT_ID, crate::uac2::PRODUCT_ID]
        .into_iter()
        .any(|product| hardware.eq_ignore_ascii_case(&format!("VID_{:04X}&PID_{product:04X}", crate::uac1::VENDOR_ID)));
    (bus.eq_ignore_ascii_case("USB") && ours && parts.next().is_none() && !serial.is_empty()).then(|| serial.to_owned())
}

/// Whether `device` is an endpoint of the cable whose serial is `serial`.
unsafe fn is_of_cable(device: &IMMDevice, serial: &str) -> bool {
    unsafe { id_of(device) }.and_then(|id| cable_serial_of(&id)).is_some_and(|own| own.eq_ignore_ascii_case(serial))
}

/// The audio endpoints at one moment: who is default, and who exists.
pub struct Defaults {
    roles: [Option<String>; 6],
    /// Ids of every live endpoint.
    live: Vec<String>,
}

fn live_ids(enumerator: &IMMDeviceEnumerator) -> Vec<String> {
    let mut ids = Vec::new();
    unsafe {
        for flow in [eRender, eCapture] {
            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { continue };
            for index in 0..collection.GetCount().unwrap_or(0) {
                if let Some(id) = collection.Item(index).ok().and_then(|device| id_of(&device)) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Note the current endpoints and defaults.
pub fn snapshot() -> Defaults {
    let _com = Com::new();
    let mut roles: [Option<String>; 6] = Default::default();
    let mut live = Vec::new();
    if let Ok(enumerator) = enumerator() {
        for (slot, (flow, role)) in roles.iter_mut().zip(SLOTS) {
            *slot = unsafe { enumerator.GetDefaultAudioEndpoint(flow, role).ok().and_then(|d| id_of(&d)) };
        }
        live = live_ids(&enumerator);
    }
    Defaults { roles, live }
}

/// The playback and the recording endpoint of the cable whose serial is
/// `serial`, as far as Windows has them.
pub fn endpoints_of(serial: &str) -> (Option<String>, Option<String>) {
    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return (None, None) };
    let of = |flow: EDataFlow| unsafe {
        let collection = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).ok()?;
        (0..collection.GetCount().unwrap_or(0)).filter_map(|index| collection.Item(index).ok()).find(|device| is_of_cable(device, serial)).and_then(|device| id_of(&device))
    };
    (of(eRender), of(eCapture))
}

/// How many live endpoints belong to the cable whose serial is `serial`.
pub fn live_endpoints(serial: &str) -> usize {
    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return 0 };
    let mut count = 0;
    unsafe {
        for flow in [eRender, eCapture] {
            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { continue };
            for index in 0..collection.GetCount().unwrap_or(0) {
                if let Ok(device) = collection.Item(index)
                    && is_of_cable(&device, serial)
                {
                    count += 1;
                }
            }
        }
    }
    count
}

/// How many endpoints have appeared since `before`. A cable that has fully
/// arrived accounts for two.
pub fn arrived_since(before: &Defaults) -> usize {
    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return 0 };
    live_ids(&enumerator).iter().filter(|id| !before.live.contains(id)).count()
}

/// Which default roles endpoints of the cable whose serial is `serial` hold right
/// now, as a bit per role.
pub fn held_by(serial: &str) -> u8 {
    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return 0 };
    let mut held = 0;
    for (bit, (flow, role)) in SLOTS.into_iter().enumerate() {
        let holds = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(flow, role)
                .ok()
                .is_some_and(|device| is_of_cable(&device, serial))
        };
        if holds {
            held |= 1 << bit;
        }
    }
    held
}

/// Put back every default role that has moved from where it was in `before`
/// to an endpoint that did not exist then, i.e. to the cable that was just
/// plugged in. Roles in `keep` (the ones the user gave that cable) are left
/// alone. Returns how many were put back.
pub fn restore_taken(before: &Defaults, keep: u8) -> usize {
    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return 0 };
    let mut restored = 0;
    for (bit, ((flow, role), previous)) in SLOTS.into_iter().zip(&before.roles).enumerate() {
        if keep & (1 << bit) != 0 {
            continue;
        }
        // Nothing to go back to (there was no device of this kind at all).
        let Some(previous) = previous else { continue };
        unsafe {
            let Ok(current) = enumerator.GetDefaultAudioEndpoint(flow, role) else { continue };
            let Some(current) = id_of(&current) else { continue };
            if current == *previous || before.live.contains(&current) {
                // Unchanged, or moved to a device that was already there:
                // the user (or another program) did that, not our cable.
                continue;
            }
            let wide: Vec<u16> = previous.encode_utf16().chain(std::iter::once(0)).collect();
            let policy: windows::core::Result<IPolicyConfig> = CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL);
            match policy {
                Ok(policy) if policy::set_default(&policy, PCWSTR(wide.as_ptr()), role) => restored += 1,
                Ok(_) => log::warn!("could not restore a default audio device"),
                Err(error) => log::warn!("audio policy interface unavailable: {error}"),
            }
        }
    }
    restored
}

/// Tell Windows to run the endpoints of the cable whose serial is `serial` at `rate` Hz,
/// stereo, `sample_bytes` bytes per sample. Returns how many endpoints
/// accepted it.
///
/// Only the cable's own endpoints are touched, not everything
/// that appeared while it was being plugged in: a headset plugged in at the
/// same moment would otherwise have its own format overwritten.
pub fn set_format_of_cable(serial: &str, rate: u32, sample_bytes: usize) -> usize {
    const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    let extensible = |bytes: u16, subformat: GUID| WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: 0xFFFE,
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 2 * bytes as u32,
            nBlockAlign: 2 * bytes,
            wBitsPerSample: bytes * 8,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: bytes * 8 },
        dwChannelMask: 0x3, // front left + front right
        SubFormat: subformat,
    };
    // What the device itself runs at, and the float format Windows mixes in.
    let mut endpoint = extensible(sample_bytes as u16, PCM);
    let mut mix = extensible(4, FLOAT);

    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return 0 };
    let policy: windows::core::Result<IPolicyConfig> = unsafe { CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) };
    let Ok(policy) = policy else { return 0 };
    let mut accepted = 0;
    let mut targets: Vec<String> = Vec::new();
    unsafe {
        for flow in [eRender, eCapture] {
            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { continue };
            for index in 0..collection.GetCount().unwrap_or(0) {
                let Ok(device) = collection.Item(index) else { continue };
                if is_of_cable(&device, serial)
                    && let Some(id) = id_of(&device)
                    && !targets.contains(&id)
                {
                    targets.push(id);
                }
            }
        }
    }
    for id in targets {
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        if policy::set_format(
            &policy,
            PCWSTR(wide.as_ptr()),
            &mut endpoint as *mut _ as *mut _,
            &mut mix as *mut _ as *mut _,
        ) {
            accepted += 1;
        }
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_cables_own_usb_device_gives_its_serial() {
        let device = |text: &str| text.replace('/', "\\");
        assert_eq!(serial_in(&device("USB/VID_1209&PID_0001/LMX60C0C1819ECE")).as_deref(), Some("LMX60C0C1819ECE"));
        assert_eq!(serial_in(&device("USB/VID_1209&PID_0002/LMX0123456789AB")).as_deref(), Some("LMX0123456789AB"));
        // The interface under it, an endpoint, and other devices are not.
        assert_eq!(serial_in(&device("USB/VID_1209&PID_0001&MI_00/3&32f50b55&0&0000")), None);
        assert_eq!(serial_in(&device("SWD/MMDEVAPI/{0.0.0.00000000}.{c0b9d626-2a7f-4925-a5de-8819f3b18c10}")), None);
        assert_eq!(serial_in(&device("USB/VID_046D&PID_0A8F/LMX60C0C1819ECE")), None);
        assert_eq!(serial_in(&device("USB/ROOT_HUB30/1&2728ef4&0&0")), None);
    }
}
