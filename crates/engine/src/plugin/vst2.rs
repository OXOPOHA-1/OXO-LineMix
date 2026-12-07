//! Loading and driving one VST2 plugin.
//!
//! A VST2 plugin is a DLL that hands the host a table of function pointers
//! and counters (`AEffect`), through which everything else happens. The
//! layout of that table and the request numbers below are the binary
//! interface plugins are built against.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::PCSTR;

use super::Notes;

type Dispatcher = extern "C" fn(*mut AEffect, i32, i32, isize, *mut c_void, f32) -> isize;
type Process = extern "C" fn(*mut AEffect, *const *const f32, *mut *mut f32, i32);
type HostCallback = extern "C" fn(*mut AEffect, i32, i32, isize, *mut c_void, f32) -> isize;
type Entry = extern "C" fn(HostCallback) -> *mut AEffect;

/// The table a plugin hands to its host.
#[repr(C)]
pub(crate) struct AEffect {
    magic: i32,
    dispatcher: Option<Dispatcher>,
    process: Option<Process>,
    set_parameter: Option<extern "C" fn(*mut AEffect, i32, f32)>,
    get_parameter: Option<extern "C" fn(*mut AEffect, i32) -> f32>,
    num_programs: i32,
    num_params: i32,
    num_inputs: i32,
    num_outputs: i32,
    flags: i32,
    reserved: [isize; 2],
    initial_delay: i32,
    unused: [i32; 2],
    io_ratio: f32,
    object: *mut c_void,
    /// Free for the host; we keep a pointer to the plugin's [`Notes`] here.
    user: *mut c_void,
    unique_id: i32,
    version: i32,
    process_replacing: Option<Process>,
    process_double_replacing: Option<Process>,
    future: [u8; 56],
}

/// "VstP": every plugin's table starts with it.
const MAGIC: i32 = 0x5673_7450;

const FLAG_HAS_EDITOR: i32 = 1;
const FLAG_CAN_REPLACING: i32 = 1 << 4;
const FLAG_PROGRAM_CHUNKS: i32 = 1 << 5;

// Requests from the host to the plugin.
const OPEN: i32 = 0;
const CLOSE: i32 = 1;
const SET_SAMPLE_RATE: i32 = 10;
const SET_BLOCK_SIZE: i32 = 11;
const MAINS_CHANGED: i32 = 12;
const EDIT_GET_RECT: i32 = 13;
const EDIT_OPEN: i32 = 14;
const EDIT_CLOSE: i32 = 15;
const EDIT_IDLE: i32 = 19;
const GET_CHUNK: i32 = 23;
const SET_CHUNK: i32 = 24;
const GET_EFFECT_NAME: i32 = 45;
const GET_PRODUCT_STRING: i32 = 48;

// Requests from the plugin to the host.
const HOST_AUTOMATE: i32 = 0;
const HOST_VERSION: i32 = 1;
const HOST_SIZE_WINDOW: i32 = 15;
const HOST_GET_SAMPLE_RATE: i32 = 16;
const HOST_GET_BLOCK_SIZE: i32 = 17;
const HOST_GET_VENDOR_STRING: i32 = 32;
const HOST_GET_PRODUCT_STRING: i32 = 33;
const HOST_GET_VENDOR_VERSION: i32 = 34;
const HOST_CAN_DO: i32 = 37;
const HOST_GET_LANGUAGE: i32 = 38;
const HOST_BEGIN_EDIT: i32 = 43;
const HOST_END_EDIT: i32 = 44;

/// The editor rectangle a plugin reports.
#[repr(C)]
struct EditorRect {
    top: i16,
    left: i16,
    bottom: i16,
    right: i16,
}

fn write_text(target: *mut c_void, text: &str) {
    if target.is_null() {
        return;
    }
    // The format allows 64 bytes for these strings, terminator included.
    let bytes = &text.as_bytes()[..text.len().min(63)];
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target as *mut u8, bytes.len());
        *(target as *mut u8).add(bytes.len()) = 0;
    }
}

extern "C" fn host_callback(effect: *mut AEffect, opcode: i32, index: i32, value: isize, pointer: *mut c_void, _: f32) -> isize {
    // Plugins may call during their own start-up, before we have told them
    // who they are.
    let notes = unsafe { effect.as_ref().map(|effect| effect.user as *const Notes).filter(|notes| !notes.is_null()) };
    let notes = notes.map(|notes| unsafe { &*notes });
    match opcode {
        HOST_VERSION => 2400,
        HOST_AUTOMATE | HOST_BEGIN_EDIT | HOST_END_EDIT => {
            if let Some(notes) = notes {
                notes.changed.store(true, Ordering::Release);
            }
            0
        }
        HOST_GET_SAMPLE_RATE => notes.map_or(48_000, |notes| notes.sample_rate.load(Ordering::Acquire) as isize),
        HOST_GET_BLOCK_SIZE => notes.map_or(1024, |notes| notes.block_size.load(Ordering::Acquire) as isize),
        HOST_SIZE_WINDOW => {
            if let Some(notes) = notes {
                let (width, height) = (index.clamp(1, 0xFFFF) as u32, value.clamp(1, 0xFFFF) as u32);
                notes.wanted_size.store(width << 16 | height, Ordering::Release);
            }
            1
        }
        HOST_GET_VENDOR_STRING => {
            write_text(pointer, "OXO");
            1
        }
        HOST_GET_PRODUCT_STRING => {
            write_text(pointer, "OXO LineMix");
            1
        }
        HOST_GET_VENDOR_VERSION => 1,
        HOST_CAN_DO => {
            let asked = if pointer.is_null() { "" } else { unsafe { std::ffi::CStr::from_ptr(pointer as *const i8) }.to_str().unwrap_or("") };
            matches!(asked, "sizeWindow" | "startStopProcess" | "supplyIdle") as isize
        }
        // English.
        HOST_GET_LANGUAGE => 1,
        _ => 0,
    }
}

/// A loaded plugin. All of its methods except [`Plugin::process`] belong to
/// the one thread that loaded it; `process` belongs to the audio thread.
pub(crate) struct Plugin {
    library: HMODULE,
    effect: *mut AEffect,
    notes: Box<Notes>,
    opened: bool,
}

// The raw pointers are only used under the rules above.
unsafe impl Send for Plugin {}
unsafe impl Sync for Plugin {}

impl Plugin {
    pub(crate) fn load(path: &str, sample_rate: u32, block_size: u32) -> Result<Self, String> {
        let library = super::load_library(path)?;
        let entry = unsafe {
            GetProcAddress(library, PCSTR(c"VSTPluginMain".as_ptr() as *const u8))
                .or_else(|| GetProcAddress(library, PCSTR(c"main".as_ptr() as *const u8)))
        };
        let Some(entry) = entry else {
            unsafe {
                let _ = FreeLibrary(library);
            }
            return Err("this file is not a VST2 plugin".into());
        };
        let entry: Entry = unsafe { std::mem::transmute(entry) };
        let effect = entry(host_callback);
        if effect.is_null() || unsafe { (*effect).magic } != MAGIC {
            unsafe {
                let _ = FreeLibrary(library);
            }
            return Err("the plugin refused to start".into());
        }

        let notes = Box::new(Notes {
            sample_rate: AtomicU32::new(sample_rate),
            block_size: AtomicU32::new(block_size),
            changed: AtomicBool::new(false),
            wanted_size: AtomicU32::new(0),
        });
        unsafe {
            (*effect).user = &*notes as *const Notes as *mut c_void;
        }
        let mut plugin = Self { library, effect, notes, opened: false };
        plugin.dispatch(OPEN, 0, 0, std::ptr::null_mut(), 0.0);
        plugin.opened = true;
        plugin.dispatch(SET_SAMPLE_RATE, 0, 0, std::ptr::null_mut(), sample_rate as f32);
        plugin.dispatch(SET_BLOCK_SIZE, 0, block_size as isize, std::ptr::null_mut(), 0.0);
        plugin.dispatch(MAINS_CHANGED, 0, 1, std::ptr::null_mut(), 0.0);
        // Loading a state counts as a change in some plugins; start clean.
        plugin.notes.changed.store(false, Ordering::Release);
        Ok(plugin)
    }

    fn dispatch(&self, opcode: i32, index: i32, value: isize, pointer: *mut c_void, option: f32) -> isize {
        match unsafe { (*self.effect).dispatcher } {
            Some(dispatcher) => dispatcher(self.effect, opcode, index, value, pointer, option),
            None => 0,
        }
    }

    fn table(&self) -> &AEffect {
        unsafe { &*self.effect }
    }

    pub(crate) fn notes(&self) -> &Notes {
        &self.notes
    }

    pub(crate) fn inputs(&self) -> usize {
        self.table().num_inputs.max(0) as usize
    }

    pub(crate) fn outputs(&self) -> usize {
        self.table().num_outputs.max(0) as usize
    }

    /// Delay the plugin says it adds, in frames.
    pub(crate) fn latency(&self) -> usize {
        self.table().initial_delay.max(0) as usize
    }

    pub(crate) fn has_editor(&self) -> bool {
        self.table().flags & FLAG_HAS_EDITOR != 0
    }

    /// The name the plugin gives itself, if it gives one.
    pub(crate) fn name(&self) -> Option<String> {
        for opcode in [GET_EFFECT_NAME, GET_PRODUCT_STRING] {
            let mut buffer = [0u8; 256];
            self.dispatch(opcode, 0, 0, buffer.as_mut_ptr() as *mut c_void, 0.0);
            let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(0);
            let name = String::from_utf8_lossy(&buffer[..end]).trim().to_owned();
            if !name.is_empty() {
                return Some(name);
            }
        }
        None
    }

    /// Everything the plugin is set to, in whatever form it chooses.
    pub(crate) fn state(&self) -> Vec<u8> {
        if self.table().flags & FLAG_PROGRAM_CHUNKS != 0 {
            let mut data: *mut u8 = std::ptr::null_mut();
            let size = self.dispatch(GET_CHUNK, 0, 0, &mut data as *mut *mut u8 as *mut c_void, 0.0);
            if size > 0 && !data.is_null() {
                let mut state = b"chunk:".to_vec();
                state.extend_from_slice(unsafe { std::slice::from_raw_parts(data, size as usize) });
                return state;
            }
        }
        // No chunk: the parameter values themselves.
        let mut state = b"param:".to_vec();
        if let Some(get) = self.table().get_parameter {
            for index in 0..self.table().num_params {
                state.extend_from_slice(&get(self.effect, index).to_le_bytes());
            }
        }
        state
    }

    /// Put the plugin back into a state taken with [`Plugin::state`].
    pub(crate) fn set_state(&self, state: &[u8]) {
        if let Some(chunk) = state.strip_prefix(b"chunk:") {
            if self.table().flags & FLAG_PROGRAM_CHUNKS != 0 && !chunk.is_empty() {
                self.dispatch(SET_CHUNK, 0, chunk.len() as isize, chunk.as_ptr() as *mut c_void, 0.0);
            }
        } else if let Some(values) = state.strip_prefix(b"param:")
            && let Some(set) = self.table().set_parameter
        {
            for (index, bytes) in values.chunks_exact(4).enumerate().take(self.table().num_params.max(0) as usize) {
                let value = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if value.is_finite() {
                    set(self.effect, index as i32, value);
                }
            }
        }
        self.notes.changed.store(false, Ordering::Release);
    }

    /// Run `frames` frames through the plugin. `inputs` and `outputs` hold
    /// one pointer per channel the plugin has. Audio thread only.
    pub(crate) fn process(&self, inputs: &[*const f32], outputs: &[*mut f32], frames: usize) {
        let table = self.table();
        if table.flags & FLAG_CAN_REPLACING != 0
            && let Some(process) = table.process_replacing
        {
            process(self.effect, inputs.as_ptr(), outputs.as_ptr() as *mut *mut f32, frames as i32);
        } else if let Some(process) = table.process {
            // The old form adds to the output instead of replacing it.
            for output in outputs {
                unsafe { std::slice::from_raw_parts_mut(*output, frames).fill(0.0) };
            }
            process(self.effect, inputs.as_ptr(), outputs.as_ptr() as *mut *mut f32, frames as i32);
        }
    }

    /// Show the plugin's own window inside `parent`. Returns the size it
    /// wants, if it says.
    pub(crate) fn open_editor(&self, parent: HWND) -> Option<(i32, i32)> {
        self.dispatch(EDIT_OPEN, 0, 0, parent.0, 0.0);
        self.editor_size()
    }

    pub(crate) fn editor_size(&self) -> Option<(i32, i32)> {
        let mut rect: *const EditorRect = std::ptr::null();
        self.dispatch(EDIT_GET_RECT, 0, 0, &mut rect as *mut *const EditorRect as *mut c_void, 0.0);
        let rect = unsafe { rect.as_ref() }?;
        // Widened before subtracting: a rectangle a plugin made up could
        // span more than an i16 holds.
        let (width, height) = (rect.right as i32 - rect.left as i32, rect.bottom as i32 - rect.top as i32);
        (width > 0 && height > 0).then_some((width, height))
    }

    pub(crate) fn close_editor(&self) {
        self.dispatch(EDIT_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
    }

    /// Give the plugin's window time to redraw.
    pub(crate) fn idle_editor(&self) {
        self.dispatch(EDIT_IDLE, 0, 0, std::ptr::null_mut(), 0.0);
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        if self.opened {
            self.dispatch(MAINS_CHANGED, 0, 0, std::ptr::null_mut(), 0.0);
            self.dispatch(CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
        }
        unsafe {
            let _ = FreeLibrary(self.library);
        }
    }
}
