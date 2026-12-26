//! Windows' default devices and the cables' endpoints, as Windows has them.
//!
//! The first time Windows meets an audio device it makes it the default for
//! playback and recording. For a real headset that is helpful; for a virtual
//! cable it silently sends all sound into a pipe (a call played into the
//! cable comes out of its microphone with the voice). [`look`] tells how
//! things stand, [`crate::roles`] decides which roles go back where, and
//! [`give_role`] gives one back.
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

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, MAX_DEVICE_ID_LEN,
};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::STGM_READ;
use windows::core::{GUID, PCWSTR};

use crate::roles::{Endpoint, Kind, Snapshot};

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

/// The states of an endpoint whose hardware is there: in use, or switched
/// off by the user in Windows. (Switched off and unplugged, it counts as not
/// present, like any other.)
const THERE: DEVICE_STATE = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0);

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

pub(crate) unsafe fn id_of(device: &IMMDevice) -> Option<String> {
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
    // Above the endpoint: the USB interface it is on, then the device.
    serial_above(&format!("SWD\\MMDEVAPI\\{endpoint}"), 4)
}

/// The serial number of the LineMix cable whose USB device or interface has
/// the instance id `instance` (what an endpoint names as its hardware, e.g.
/// "USB\VID_1209&PID_0001&MI_00\3&…"); `None` for anything else.
///
/// For a cable just plugged in, Windows lists its endpoints a moment before
/// it links them to the device tree: [`cable_serial_of`] knows nothing of
/// them yet, while their interface, the endpoints' parent, is there already.
pub fn cable_serial_of_hardware(instance: &str) -> Option<String> {
    if !is_cable_hardware(instance) {
        return None;
    }
    serial_in(instance).or_else(|| serial_above(instance, 2))
}

/// Whether `instance` is the instance id of a LineMix cable's USB device or
/// of one of its interfaces, by vendor and product only: what a device
/// whose serial is not known yet is recognised by.
pub fn is_cable_hardware(instance: &str) -> bool {
    let mut parts = instance.split('\\');
    let (Some(bus), Some(hardware)) = (parts.next(), parts.next()) else { return false };
    let hardware = hardware.to_ascii_uppercase();
    bus.eq_ignore_ascii_case("USB")
        && [crate::uac1::PRODUCT_ID, crate::uac2::PRODUCT_ID].into_iter().any(|product| {
            let ours = format!("VID_{:04X}&PID_{product:04X}", crate::uac1::VENDOR_ID);
            hardware == ours || hardware.strip_prefix(&ours).is_some_and(|rest| rest.starts_with("&MI_"))
        })
}

/// The serial in the instance id of a cable's USB device found among the
/// first `levels` parents of the device node with instance id `instance`.
fn serial_above(instance: &str, levels: usize) -> Option<String> {
    let path: Vec<u16> = instance.encode_utf16().chain(std::iter::once(0)).collect();
    let mut node = 0u32;
    unsafe {
        if CM_Locate_DevNodeW(&mut node, PCWSTR(path.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        for _ in 0..levels {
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

/// The audio endpoint property that names the hardware it is part of, as
/// "{1}.USB\\VID_1209&PID_0001&MI_00\\3&…".
const HARDWARE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc), pid: 2 };

/// What each endpoint was found to be, and when. Asking a device about itself
/// takes Windows several times as long as all the rest of a look, and while
/// a cable is arriving it is looked twenty times a second.
static KNOWN: Mutex<BTreeMap<String, (Endpoint, Instant)>> = Mutex::new(BTreeMap::new());
/// How long that is believed: a device may be given another name in Windows.
const BELIEVED: Duration = Duration::from_secs(60);

/// What `device` (whose id is `id`) is, asked now or within the last minute
/// (see [`KNOWN`]).
pub(crate) unsafe fn told(device: &IMMDevice, id: String) -> Endpoint {
    let now = Instant::now();
    let fresh = |at: &Instant| now.saturating_duration_since(*at) < BELIEVED;
    let known = || KNOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((endpoint, _)) = known().get(&id).filter(|(_, at)| fresh(at)) {
        return endpoint.clone();
    }
    let (endpoint, whole) = unsafe { describe(device, id) };
    // One just plugged in may not say yet what it is part of: it is asked
    // again each time until it does.
    if whole {
        let mut known = known();
        known.retain(|_, (_, at)| fresh(at));
        known.insert(endpoint.id.clone(), (endpoint.clone(), now));
    }
    endpoint
}

/// What `device` (whose id is `id`) is: its name, and whether it is a
/// LineMix cable's and whose. By the hardware it names first, as
/// `linemix::core::lookup_cable` does; a walk up the device tree only for
/// an endpoint on a cable, or one that names no hardware.
/// And whether that is all there is to know: which hardware it is part of,
/// and which cable that is if it is one.
unsafe fn describe(device: &IMMDevice, id: String) -> (Endpoint, bool) {
    let (name, hardware) = unsafe {
        match device.OpenPropertyStore(STGM_READ) {
            Ok(store) => {
                let read = |key: &PROPERTYKEY| store.GetValue(key).map(|value| value.to_string()).unwrap_or_default();
                let hardware = read(&HARDWARE);
                let hardware = match hardware.strip_prefix('{').and_then(|rest| rest.split_once("}.")) {
                    Some((_, path)) => path.to_owned(),
                    None => hardware,
                };
                (read(&PKEY_Device_FriendlyName), hardware)
            }
            Err(_) => (String::new(), String::new()),
        }
    };
    let ours = is_cable_hardware(&hardware);
    let serial = cable_serial_of_hardware(&hardware).or_else(|| (ours || hardware.is_empty()).then(|| cable_serial_of(&id)).flatten());
    let kind = match serial {
        Some(serial) => Kind::Cable(serial),
        None if ours => Kind::CableNotYet,
        None => Kind::Device,
    };
    let whole = !hardware.is_empty() && kind != Kind::CableNotYet;
    (Endpoint { id, name, kind, hardware }, whole)
}

/// How things stand now: who holds each default role, and every live
/// endpoint, each told apart as a cable's or not. `None` when Windows could
/// not be asked, which says nothing about who holds what.
pub fn look() -> Option<Snapshot> {
    let _com = Com::new();
    let mut snapshot = Snapshot { choosing: crate::choosing::now(), ..Snapshot::default() };
    let enumerator = enumerator().ok()?;
    unsafe {
        // Who holds the roles is asked before who is there. A device
        // unplugged in between is then seen gone with its roles still on it;
        // the other way about it would be there, its roles on a cable
        // already: just what the user choosing the cable looks like.
        let holders = SLOTS.map(|(flow, role)| {
            let device = enumerator.GetDefaultAudioEndpoint(flow, role).ok()?;
            Some((id_of(&device)?, device))
        });
        for flow in [eRender, eCapture] {
            let collection = enumerator.EnumAudioEndpoints(flow, THERE).ok()?;
            for index in 0..collection.GetCount().unwrap_or(0) {
                if let Ok(device) = collection.Item(index)
                    && let Some(id) = id_of(&device)
                {
                    let live = device.GetState().is_ok_and(|state| state == DEVICE_STATE_ACTIVE);
                    let endpoint = told(&device, id);
                    if live {
                        snapshot.live.push(endpoint);
                    } else if endpoint.kind != Kind::Device {
                        snapshot.off.push(endpoint);
                    }
                }
            }
        }
        for (slot, holder) in holders.into_iter().enumerate() {
            let Some((id, device)) = holder else { continue };
            snapshot.holders[slot] = Some(match snapshot.live.iter().find(|endpoint| endpoint.id == id) {
                Some(endpoint) => endpoint.clone(),
                None => told(&device, id),
            });
        }
    }
    Some(snapshot)
}

/// Make endpoint `to` the default for role `slot` (bit number, see
/// [`crate::roles::ROLE_NAMES`]). Returns whether Windows took it.
pub fn give_role(to: &str, slot: usize) -> Result<(), String> {
    let Some(&(_, role)) = SLOTS.get(slot) else { return Err(format!("no role {slot}")) };
    let _com = Com::new();
    let wide: Vec<u16> = to.encode_utf16().chain(std::iter::once(0)).collect();
    let policy: windows::core::Result<IPolicyConfig> = unsafe { CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) };
    match policy {
        Ok(policy) if policy::set_default(&policy, PCWSTR(wide.as_ptr()), role) => Ok(()),
        Ok(_) => Err("Windows refused".to_owned()),
        Err(error) => Err(format!("audio policy interface unavailable: {error}")),
    }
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

/// How many endpoints of the cable whose serial is `serial` are there, those
/// the user switched off in Windows too.
pub fn endpoints_there(serial: &str) -> usize {
    let _com = Com::new();
    let Ok(enumerator) = enumerator() else { return 0 };
    let mut count = 0;
    unsafe {
        for flow in [eRender, eCapture] {
            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, THERE) else { continue };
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
            // A side switched off too: switched on again, it must not come
            // back with a format it no longer offers.
            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, THERE) else { continue };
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

    #[test]
    fn a_cables_device_and_its_interfaces_are_known_by_vendor_and_product() {
        let device = |text: &str| text.replace('/', "\\");
        assert!(is_cable_hardware(&device("USB/VID_1209&PID_0001&MI_00/3&3BB3A32&0&0000")));
        assert!(is_cable_hardware(&device("usb/vid_1209&pid_0002&mi_01/3&3bb3a32&0&0001")));
        assert!(is_cable_hardware(&device("USB/VID_1209&PID_0001/LMXECFEC3A85AB6")));
        // Another product of the same vendor, another vendor, and what is not USB are not.
        assert!(!is_cable_hardware(&device("USB/VID_1209&PID_0003&MI_00/3&3BB3A32&0&0000")));
        assert!(!is_cable_hardware(&device("USB/VID_1209&PID_00010&MI_00/3&3BB3A32&0&0000")));
        assert!(!is_cable_hardware(&device("USB/VID_046D&PID_0A8F&MI_00/6&1a2b&0&0000")));
        assert!(!is_cable_hardware(&device("HDAUDIO/FUNC_01&VEN_10EC&DEV_0897/5&7CD6B1E&0&0001")));
        assert!(!is_cable_hardware(""));
        // The device's own instance id gives the serial without a walk.
        assert_eq!(cable_serial_of_hardware(&device("USB/VID_1209&PID_0001/LMXECFEC3A85AB6")).as_deref(), Some("LMXECFEC3A85AB6"));
        assert_eq!(cable_serial_of_hardware(&device("USB/VID_046D&PID_0A8F/LMXECFEC3A85AB6")), None);
    }
}
