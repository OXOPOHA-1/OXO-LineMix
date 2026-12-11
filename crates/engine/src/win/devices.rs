//! Audio endpoint discovery and change notifications.

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, PKEY_AudioEndpoint_FormFactor, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{PCWSTR, implement};

use super::{ComGuard, pwstr_to_string, wide};

/// Direction of an endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    /// Plays audio: speakers, headphones, the input side of a virtual cable.
    Render,
    /// Records audio: microphones, the output side of a virtual cable.
    Capture,
}

/// Physical shape of an endpoint, for choosing an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormFactor {
    Speakers,
    Headphones,
    Headset,
    Microphone,
    LineLevel,
    Digital,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Endpoint id; stable across reboots and replugging.
    pub id: String,
    pub flow: Flow,
    /// Full name, e.g. "Speakers (Realtek(R) Audio)".
    pub name: String,
    /// Endpoint part, e.g. "Speakers".
    pub description: String,
    /// Adapter part, e.g. "Realtek(R) Audio".
    pub adapter: String,
    pub form: FormFactor,
    /// The piece of hardware it is part of, as Windows knows it (for a USB
    /// device "USB\VID_3142&PID_0031&MI_00\7&2D4F1EB&1&0000": its model,
    /// then its serial number or, without one, the port it is in). Kept
    /// when the drivers are put in again, which gives the endpoint a new
    /// id: this tells two devices of the same model apart. Empty if
    /// Windows does not say.
    pub hardware: String,
    /// The Windows default device for its direction.
    pub is_default: bool,
}

pub(crate) fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Open an endpoint by id.
pub(crate) fn open_device(id: &str) -> windows::core::Result<IMMDevice> {
    let id = wide(id);
    unsafe { enumerator()?.GetDevice(PCWSTR(id.as_ptr())) }
}

pub(crate) unsafe fn device_id(device: &IMMDevice) -> windows::core::Result<String> {
    unsafe {
        let raw = device.GetId()?;
        let id = pwstr_to_string(raw);
        CoTaskMemFree(Some(raw.as_ptr() as *const _));
        Ok(id)
    }
}

/// Id of the endpoint Windows currently plays sound on, if there is one.
pub(crate) fn default_render_id() -> Option<String> {
    unsafe {
        let device = enumerator().ok()?.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        device_id(&device).ok()
    }
}

fn read_string(store: &IPropertyStore, key: &PROPERTYKEY) -> String {
    unsafe { store.GetValue(key).map(|value| value.to_string()).unwrap_or_default() }
}

/// Where an endpoint's property store keeps the hardware it is part of, as
/// "{1}.USB\VID_3142&PID_0031&MI_00\7&2D4F1EB&1&0000".
const HARDWARE: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc), pid: 2 };

/// The hardware path from that property, without its "{1}." in front.
fn hardware_of(value: &str) -> String {
    match value.strip_prefix('{').and_then(|rest| rest.split_once("}.")) {
        Some((_, path)) => path.to_owned(),
        None => value.to_owned(),
    }
}

/// All endpoints that are currently plugged in and enabled.
pub fn list_devices() -> Result<Vec<DeviceInfo>, String> {
    let _com = ComGuard::new();
    list_devices_inner().map_err(|e| e.message())
}

fn list_devices_inner() -> windows::core::Result<Vec<DeviceInfo>> {
    let enumerator = enumerator()?;
    let mut devices = Vec::new();
    for (flow, data_flow) in [(Flow::Capture, eCapture), (Flow::Render, eRender)] {
        let default_id = unsafe {
            enumerator.GetDefaultAudioEndpoint(data_flow, eConsole).ok().and_then(|device| device_id(&device).ok())
        };
        let collection = unsafe { enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE)? };
        let count = unsafe { collection.GetCount()? };
        for index in 0..count {
            // A device can vanish between enumeration and inspection; skip it.
            let Ok(device) = (unsafe { collection.Item(index) }) else { continue };
            let Ok(id) = (unsafe { device_id(&device) }) else { continue };
            let Ok(store) = (unsafe { device.OpenPropertyStore(STGM_READ) }) else { continue };
            let name = read_string(&store, &PKEY_Device_FriendlyName);
            let description = read_string(&store, &PKEY_Device_DeviceDesc);
            let adapter = read_string(&store, &PKEY_DeviceInterface_FriendlyName);
            let hardware = hardware_of(&read_string(&store, &HARDWARE));
            let form = match read_string(&store, &PKEY_AudioEndpoint_FormFactor).trim().parse::<u32>() {
                Ok(1) => FormFactor::Speakers,
                Ok(2) => FormFactor::LineLevel,
                Ok(3) => FormFactor::Headphones,
                Ok(4) => FormFactor::Microphone,
                Ok(5) | Ok(6) => FormFactor::Headset,
                Ok(7..=9) => FormFactor::Digital,
                _ => FormFactor::Other,
            };
            devices.push(DeviceInfo {
                is_default: default_id.as_deref() == Some(id.as_str()),
                id,
                flow,
                name,
                description,
                adapter,
                form,
                hardware,
            });
        }
    }
    Ok(devices)
}

#[implement(IMMNotificationClient)]
struct Notifier {
    changed: Box<dyn Fn() + Send + Sync>,
}

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        // Only renames matter to us; other properties change constantly.
        if key.fmtid == PKEY_Device_FriendlyName.fmtid {
            (self.changed)();
        }
        Ok(())
    }
}

/// Calls back whenever endpoints appear, disappear, are renamed or the
/// default device changes. The callback runs on a system thread and must
/// return quickly.
pub(crate) struct DeviceWatcher {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl DeviceWatcher {
    pub(crate) fn new(changed: impl Fn() + Send + Sync + 'static) -> windows::core::Result<Self> {
        let enumerator = enumerator()?;
        let client: IMMNotificationClient = Notifier { changed: Box::new(changed) }.into();
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client)? };
        Ok(Self { enumerator, client })
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}
