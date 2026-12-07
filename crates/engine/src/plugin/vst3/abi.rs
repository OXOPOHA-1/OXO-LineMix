//! The binary interface of VST3.
//!
//! VST3 is COM-shaped: every object is a pointer to a pointer to a table of
//! functions, the first three of which are `queryInterface`, `addRef` and
//! `release`; interfaces are named by 16-byte identifiers. On Windows the
//! functions use the system calling convention and the identifiers are laid
//! out as COM GUIDs. Only the interfaces this host uses are here, but each
//! of those tables is complete and in order, because the position of a
//! function in its table is what identifies it.

use std::ffi::{c_char, c_void};

pub type TResult = i32;
pub const RESULT_OK: TResult = 0;
pub const RESULT_FALSE: TResult = 1;
pub const NO_INTERFACE: TResult = 0x8000_4002_u32 as i32;
pub const NOT_IMPLEMENTED: TResult = 0x8000_4001_u32 as i32;
pub const INVALID_ARGUMENT: TResult = 0x8007_0057_u32 as i32;

pub type Tuid = [u8; 16];

/// An interface identifier from the four 32-bit words it is published as,
/// in the byte order COM uses for GUIDs.
pub const fn uid(l1: u32, l2: u32, l3: u32, l4: u32) -> Tuid {
    let a = l1.to_le_bytes();
    let b = ((l2 >> 16) as u16).to_le_bytes();
    let c = (l2 as u16).to_le_bytes();
    let d = l3.to_be_bytes();
    let e = l4.to_be_bytes();
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], e[0], e[1], e[2], e[3]]
}

pub const IID_FUNKNOWN: Tuid = uid(0x0000_0000, 0x0000_0000, 0xC000_0000, 0x0000_0046);
pub const IID_PLUGIN_FACTORY: Tuid = uid(0x7A4D_811C, 0x5211_4A1F, 0xAED9_D2EE, 0x0B43_BF9F);
pub const IID_COMPONENT: Tuid = uid(0xE831_FF31, 0xF2D5_4301, 0x928E_BBEE, 0x2569_7802);
pub const IID_AUDIO_PROCESSOR: Tuid = uid(0x4204_3F99, 0xB7DA_453C, 0xA569_E79D, 0x9AAE_C33D);
pub const IID_EDIT_CONTROLLER: Tuid = uid(0xDCD7_BBE3, 0x7742_448D, 0xA874_AACC, 0x979C_759E);
pub const IID_CONNECTION_POINT: Tuid = uid(0x70A4_156F, 0x6E6E_4026, 0x9891_48BF, 0xAA60_D8D1);
pub const IID_COMPONENT_HANDLER: Tuid = uid(0x93A0_BEA3, 0x0BD0_45DB, 0x8E89_0B0C, 0xC1E4_6AC6);
pub const IID_HOST_APPLICATION: Tuid = uid(0x58E5_95CC, 0xDB2D_4969, 0x8B6A_AF8C, 0x36A6_64E5);
pub const IID_BSTREAM: Tuid = uid(0xC3BF_6EA2, 0x3099_4752, 0x9B6B_F990, 0x1EE3_3E9B);
pub const IID_PLUG_VIEW: Tuid = uid(0x5BC3_2507, 0xD060_49EA, 0xA615_1B52, 0x2B75_5B29);
pub const IID_PLUG_FRAME: Tuid = uid(0x367F_AF01, 0xAFA9_4693, 0x8D4D_A2A0, 0xED08_82A3);
pub const IID_PARAM_VALUE_QUEUE: Tuid = uid(0x0126_3A18, 0xED07_4F6F, 0x98C9_D356, 0x4686_F9BA);
pub const IID_PARAMETER_CHANGES: Tuid = uid(0xA477_9663, 0x0BB6_4A56, 0xB443_84A8, 0x466F_EB9D);
pub const IID_MESSAGE: Tuid = uid(0x936F_033B, 0xC6C0_47DB, 0xBB08_82F8, 0x13C1_E613);
pub const IID_ATTRIBUTE_LIST: Tuid = uid(0x1E5F_0AEB, 0xCC7F_4533, 0xA254_4011, 0x38AD_5EE4);

/// The class category of the audio part of a plugin.
pub const AUDIO_MODULE_CLASS: &[u8] = b"Audio Module Class";
pub const PLATFORM_HWND: &std::ffi::CStr = c"HWND";
pub const VIEW_EDITOR: &std::ffi::CStr = c"editor";

pub const MEDIA_AUDIO: i32 = 0;
pub const DIRECTION_INPUT: i32 = 0;
pub const DIRECTION_OUTPUT: i32 = 1;

pub const SPEAKER_STEREO: u64 = 0b11;

pub const MODE_REALTIME: i32 = 0;
pub const SAMPLE_32: i32 = 0;

pub const RESTART_IO_CHANGED: i32 = 1 << 1;
pub const RESTART_PARAM_VALUES_CHANGED: i32 = 1 << 2;
pub const RESTART_LATENCY_CHANGED: i32 = 1 << 3;

pub const CONTEXT_TEMPO_VALID: u32 = 1 << 10;
pub const CONTEXT_TIME_SIG_VALID: u32 = 1 << 13;
pub const CONTEXT_CONT_TIME_VALID: u32 = 1 << 17;

pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;

pub type String128 = [u16; 128];
pub type This = *mut c_void;

#[repr(C)]
pub struct UnknownVtbl {
    pub query_interface: unsafe extern "system" fn(This, *const Tuid, *mut *mut c_void) -> TResult,
    pub add_ref: unsafe extern "system" fn(This) -> u32,
    pub release: unsafe extern "system" fn(This) -> u32,
}

#[repr(C)]
pub struct PluginBaseVtbl {
    pub unknown: UnknownVtbl,
    pub initialize: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub terminate: unsafe extern "system" fn(This) -> TResult,
}

#[repr(C)]
pub struct ClassInfo {
    pub cid: Tuid,
    pub cardinality: i32,
    pub category: [c_char; 32],
    pub name: [c_char; 64],
}

#[repr(C)]
pub struct PluginFactoryVtbl {
    pub unknown: UnknownVtbl,
    pub get_factory_info: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub count_classes: unsafe extern "system" fn(This) -> i32,
    pub get_class_info: unsafe extern "system" fn(This, i32, *mut ClassInfo) -> TResult,
    pub create_instance: unsafe extern "system" fn(This, *const Tuid, *const Tuid, *mut *mut c_void) -> TResult,
}

#[repr(C)]
pub struct BusInfo {
    pub media_type: i32,
    pub direction: i32,
    pub channel_count: i32,
    pub name: String128,
    pub bus_type: i32,
    pub flags: u32,
}

#[repr(C)]
pub struct ComponentVtbl {
    pub base: PluginBaseVtbl,
    pub get_controller_class_id: unsafe extern "system" fn(This, *mut Tuid) -> TResult,
    pub set_io_mode: unsafe extern "system" fn(This, i32) -> TResult,
    pub get_bus_count: unsafe extern "system" fn(This, i32, i32) -> i32,
    pub get_bus_info: unsafe extern "system" fn(This, i32, i32, i32, *mut BusInfo) -> TResult,
    pub get_routing_info: unsafe extern "system" fn(This, *mut c_void, *mut c_void) -> TResult,
    pub activate_bus: unsafe extern "system" fn(This, i32, i32, i32, u8) -> TResult,
    pub set_active: unsafe extern "system" fn(This, u8) -> TResult,
    pub set_state: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub get_state: unsafe extern "system" fn(This, *mut c_void) -> TResult,
}

#[repr(C)]
pub struct ProcessSetup {
    pub process_mode: i32,
    pub symbolic_sample_size: i32,
    pub max_samples_per_block: i32,
    pub sample_rate: f64,
}

#[repr(C)]
pub struct AudioBusBuffers {
    pub num_channels: i32,
    pub silence_flags: u64,
    pub channel_buffers: *mut *mut f32,
}

#[repr(C)]
#[derive(Default)]
pub struct Chord {
    pub key_note: u8,
    pub root_note: u8,
    pub chord_mask: i16,
}

#[repr(C)]
#[derive(Default)]
pub struct FrameRate {
    pub frames_per_second: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct ProcessContext {
    pub state: u32,
    pub sample_rate: f64,
    pub project_time_samples: i64,
    pub system_time: i64,
    pub continuous_time_samples: i64,
    pub project_time_music: f64,
    pub bar_position_music: f64,
    pub cycle_start_music: f64,
    pub cycle_end_music: f64,
    pub tempo: f64,
    pub time_sig_numerator: i32,
    pub time_sig_denominator: i32,
    pub chord: Chord,
    pub smpte_offset_subframes: i32,
    pub frame_rate: FrameRate,
    pub samples_to_next_clock: i32,
}

#[repr(C)]
pub struct ProcessData {
    pub process_mode: i32,
    pub symbolic_sample_size: i32,
    pub num_samples: i32,
    pub num_inputs: i32,
    pub num_outputs: i32,
    pub inputs: *mut AudioBusBuffers,
    pub outputs: *mut AudioBusBuffers,
    pub input_parameter_changes: *mut c_void,
    pub output_parameter_changes: *mut c_void,
    pub input_events: *mut c_void,
    pub output_events: *mut c_void,
    pub process_context: *mut ProcessContext,
}

#[repr(C)]
pub struct AudioProcessorVtbl {
    pub unknown: UnknownVtbl,
    pub set_bus_arrangements: unsafe extern "system" fn(This, *mut u64, i32, *mut u64, i32) -> TResult,
    pub get_bus_arrangement: unsafe extern "system" fn(This, i32, i32, *mut u64) -> TResult,
    pub can_process_sample_size: unsafe extern "system" fn(This, i32) -> TResult,
    pub get_latency_samples: unsafe extern "system" fn(This) -> u32,
    pub setup_processing: unsafe extern "system" fn(This, *mut ProcessSetup) -> TResult,
    pub set_processing: unsafe extern "system" fn(This, u8) -> TResult,
    pub process: unsafe extern "system" fn(This, *mut ProcessData) -> TResult,
    pub get_tail_samples: unsafe extern "system" fn(This) -> u32,
}

#[repr(C)]
pub struct ParameterInfo {
    pub id: u32,
    pub title: String128,
    pub short_title: String128,
    pub units: String128,
    pub step_count: i32,
    pub default_normalized_value: f64,
    pub unit_id: i32,
    pub flags: i32,
}

#[repr(C)]
pub struct EditControllerVtbl {
    pub base: PluginBaseVtbl,
    pub set_component_state: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub set_state: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub get_state: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub get_parameter_count: unsafe extern "system" fn(This) -> i32,
    pub get_parameter_info: unsafe extern "system" fn(This, i32, *mut ParameterInfo) -> TResult,
    pub get_param_string_by_value: unsafe extern "system" fn(This, u32, f64, *mut String128) -> TResult,
    pub get_param_value_by_string: unsafe extern "system" fn(This, u32, *const u16, *mut f64) -> TResult,
    pub normalized_param_to_plain: unsafe extern "system" fn(This, u32, f64) -> f64,
    pub plain_param_to_normalized: unsafe extern "system" fn(This, u32, f64) -> f64,
    pub get_param_normalized: unsafe extern "system" fn(This, u32) -> f64,
    pub set_param_normalized: unsafe extern "system" fn(This, u32, f64) -> TResult,
    pub set_component_handler: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub create_view: unsafe extern "system" fn(This, *const c_char) -> *mut c_void,
}

#[repr(C)]
pub struct ConnectionPointVtbl {
    pub unknown: UnknownVtbl,
    pub connect: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub disconnect: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub notify: unsafe extern "system" fn(This, *mut c_void) -> TResult,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ViewRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct PlugViewVtbl {
    pub unknown: UnknownVtbl,
    pub is_platform_type_supported: unsafe extern "system" fn(This, *const c_char) -> TResult,
    pub attached: unsafe extern "system" fn(This, *mut c_void, *const c_char) -> TResult,
    pub removed: unsafe extern "system" fn(This) -> TResult,
    pub on_wheel: unsafe extern "system" fn(This, f32) -> TResult,
    pub on_key_down: unsafe extern "system" fn(This, u16, i16, i16) -> TResult,
    pub on_key_up: unsafe extern "system" fn(This, u16, i16, i16) -> TResult,
    pub get_size: unsafe extern "system" fn(This, *mut ViewRect) -> TResult,
    pub on_size: unsafe extern "system" fn(This, *mut ViewRect) -> TResult,
    pub on_focus: unsafe extern "system" fn(This, u8) -> TResult,
    pub set_frame: unsafe extern "system" fn(This, *mut c_void) -> TResult,
    pub can_resize: unsafe extern "system" fn(This) -> TResult,
    pub check_size_constraint: unsafe extern "system" fn(This, *mut ViewRect) -> TResult,
}

// The interfaces below are the host's: plugins call them, we implement them.

#[repr(C)]
pub struct HostApplicationVtbl {
    pub unknown: UnknownVtbl,
    pub get_name: unsafe extern "system" fn(This, *mut String128) -> TResult,
    pub create_instance: unsafe extern "system" fn(This, *const Tuid, *const Tuid, *mut *mut c_void) -> TResult,
}

#[repr(C)]
pub struct ComponentHandlerVtbl {
    pub unknown: UnknownVtbl,
    pub begin_edit: unsafe extern "system" fn(This, u32) -> TResult,
    pub perform_edit: unsafe extern "system" fn(This, u32, f64) -> TResult,
    pub end_edit: unsafe extern "system" fn(This, u32) -> TResult,
    pub restart_component: unsafe extern "system" fn(This, i32) -> TResult,
}

#[repr(C)]
pub struct PlugFrameVtbl {
    pub unknown: UnknownVtbl,
    pub resize_view: unsafe extern "system" fn(This, *mut c_void, *mut ViewRect) -> TResult,
}

#[repr(C)]
pub struct StreamVtbl {
    pub unknown: UnknownVtbl,
    pub read: unsafe extern "system" fn(This, *mut c_void, i32, *mut i32) -> TResult,
    pub write: unsafe extern "system" fn(This, *const c_void, i32, *mut i32) -> TResult,
    pub seek: unsafe extern "system" fn(This, i64, i32, *mut i64) -> TResult,
    pub tell: unsafe extern "system" fn(This, *mut i64) -> TResult,
}

#[repr(C)]
pub struct MessageVtbl {
    pub unknown: UnknownVtbl,
    pub get_message_id: unsafe extern "system" fn(This) -> *const c_char,
    pub set_message_id: unsafe extern "system" fn(This, *const c_char),
    pub get_attributes: unsafe extern "system" fn(This) -> *mut c_void,
}

#[repr(C)]
pub struct AttributeListVtbl {
    pub unknown: UnknownVtbl,
    pub set_int: unsafe extern "system" fn(This, *const c_char, i64) -> TResult,
    pub get_int: unsafe extern "system" fn(This, *const c_char, *mut i64) -> TResult,
    pub set_float: unsafe extern "system" fn(This, *const c_char, f64) -> TResult,
    pub get_float: unsafe extern "system" fn(This, *const c_char, *mut f64) -> TResult,
    pub set_string: unsafe extern "system" fn(This, *const c_char, *const u16) -> TResult,
    pub get_string: unsafe extern "system" fn(This, *const c_char, *mut u16, u32) -> TResult,
    pub set_binary: unsafe extern "system" fn(This, *const c_char, *const c_void, u32) -> TResult,
    pub get_binary: unsafe extern "system" fn(This, *const c_char, *mut *const c_void, *mut u32) -> TResult,
}

#[repr(C)]
pub struct ParameterChangesVtbl {
    pub unknown: UnknownVtbl,
    pub get_parameter_count: unsafe extern "system" fn(This) -> i32,
    pub get_parameter_data: unsafe extern "system" fn(This, i32) -> *mut c_void,
    pub add_parameter_data: unsafe extern "system" fn(This, *const u32, *mut i32) -> *mut c_void,
}

#[repr(C)]
pub struct ParamValueQueueVtbl {
    pub unknown: UnknownVtbl,
    pub get_parameter_id: unsafe extern "system" fn(This) -> u32,
    pub get_point_count: unsafe extern "system" fn(This) -> i32,
    pub get_point: unsafe extern "system" fn(This, i32, *mut i32, *mut f64) -> TResult,
    pub add_point: unsafe extern "system" fn(This, i32, f64, *mut i32) -> TResult,
}

/// A table type that can be asked for by identifier.
pub trait Interface {
    const IID: Tuid;
}

impl Interface for PluginFactoryVtbl {
    const IID: Tuid = IID_PLUGIN_FACTORY;
}
impl Interface for ComponentVtbl {
    const IID: Tuid = IID_COMPONENT;
}
impl Interface for AudioProcessorVtbl {
    const IID: Tuid = IID_AUDIO_PROCESSOR;
}
impl Interface for EditControllerVtbl {
    const IID: Tuid = IID_EDIT_CONTROLLER;
}
impl Interface for ConnectionPointVtbl {
    const IID: Tuid = IID_CONNECTION_POINT;
}
impl Interface for PlugViewVtbl {
    const IID: Tuid = IID_PLUG_VIEW;
}

/// A reference to an object of the plugin's, released when dropped.
pub struct Com<V> {
    raw: std::ptr::NonNull<c_void>,
    _table: std::marker::PhantomData<*const V>,
}

impl<V> Com<V> {
    /// Take over a reference the plugin handed us.
    ///
    /// # Safety
    /// `raw` must be null or an object implementing `V` whose reference
    /// count already includes this one.
    pub unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        std::ptr::NonNull::new(raw).map(|raw| Self { raw, _table: std::marker::PhantomData })
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.raw.as_ptr()
    }

    /// Hand our reference over to someone else, who will release it.
    pub fn into_raw(self) -> *mut c_void {
        std::mem::ManuallyDrop::new(self).as_raw()
    }

    pub fn table(&self) -> &V {
        // Every object starts with a pointer to its table; that is what
        // makes it an object.
        unsafe { &**(self.raw.as_ptr() as *const *const V) }
    }

    fn unknown(&self) -> &UnknownVtbl {
        // Every table starts with the three functions of FUnknown.
        unsafe { &**(self.raw.as_ptr() as *const *const UnknownVtbl) }
    }

    /// Ask the object for another of its interfaces.
    pub fn query<W: Interface>(&self) -> Option<Com<W>> {
        let mut out: *mut c_void = std::ptr::null_mut();
        let result = unsafe { (self.unknown().query_interface)(self.as_raw(), &W::IID, &mut out) };
        if result != RESULT_OK {
            return None;
        }
        unsafe { Com::from_raw(out) }
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        unsafe {
            (self.unknown().release)(self.as_raw());
        }
    }
}
