//! The objects a VST3 plugin is given by its host.
//!
//! A plugin talks back through objects the host hands it: the host itself
//! (for its name and to make messages), a component handler (to report a
//! knob turned in the plugin's window), a frame (to ask for a different
//! window size), streams (to read and write its settings), messages (for
//! its two halves to talk through), and the parameter changes that travel
//! with each block of audio.
//!
//! Each is a reference-counted [`Object`] whose first field is its table,
//! which is all the plugin sees. The plugin may keep a reference beyond our
//! own; an object goes away when the last one is released, whoever holds it.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use parking_lot::Mutex;

use super::abi::*;
use crate::plugin::Notes;

#[repr(C)]
struct Object<T> {
    table: *const c_void,
    count: AtomicU32,
    iid: Tuid,
    data: T,
}

/// A new object with one reference, which the caller owns.
fn new_object<T, V>(table: &'static V, iid: Tuid, data: T) -> Com<V> {
    let object = Box::new(Object { table: table as *const V as *const c_void, count: AtomicU32::new(1), iid, data });
    // Freshly made, so never null and already counted once.
    unsafe { Com::from_raw(Box::into_raw(object) as *mut c_void) }.expect("a box is never null")
}

/// The data of one of our own objects.
///
/// # Safety
/// `this` must be an [`Object<T>`] made by [`new_object`] that is still
/// alive.
unsafe fn data<'a, T>(this: This) -> &'a T {
    unsafe { &(*(this as *const Object<T>)).data }
}

unsafe extern "system" fn query<T>(this: This, iid: *const Tuid, out: *mut *mut c_void) -> TResult {
    if out.is_null() {
        return INVALID_ARGUMENT;
    }
    unsafe {
        let object = this as *const Object<T>;
        if !iid.is_null() && (*iid == IID_FUNKNOWN || *iid == (*object).iid) {
            add_ref::<T>(this);
            *out = this;
            RESULT_OK
        } else {
            *out = std::ptr::null_mut();
            NO_INTERFACE
        }
    }
}

unsafe extern "system" fn add_ref<T>(this: This) -> u32 {
    unsafe { (*(this as *const Object<T>)).count.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release<T>(this: This) -> u32 {
    unsafe {
        let left = (*(this as *const Object<T>)).count.fetch_sub(1, Ordering::AcqRel).wrapping_sub(1);
        if left == 0 {
            drop(Box::from_raw(this as *mut Object<T>));
        }
        left
    }
}

const fn unknown<T>() -> UnknownVtbl {
    UnknownVtbl { query_interface: query::<T>, add_ref: add_ref::<T>, release: release::<T> }
}

/// Text the plugin passed as a C string; `None` for a null pointer.
fn text<'a>(pointer: *const c_char) -> Option<&'a [u8]> {
    (!pointer.is_null()).then(|| unsafe { CStr::from_ptr(pointer) }.to_bytes())
}

// ------------------------------------------------------- the host itself ----

static HOST_APPLICATION: HostApplicationVtbl =
    HostApplicationVtbl { unknown: unknown::<()>(), get_name: host_name, create_instance: host_create_instance };

unsafe extern "system" fn host_name(_: This, name: *mut String128) -> TResult {
    if name.is_null() {
        return INVALID_ARGUMENT;
    }
    let name = unsafe { &mut *name };
    name.fill(0);
    for (slot, unit) in name.iter_mut().zip("OXO LineMix".encode_utf16()) {
        *slot = unit;
    }
    RESULT_OK
}

/// The only things a plugin may ask its host to make are messages and
/// attribute lists, for its two halves to talk through.
unsafe extern "system" fn host_create_instance(_: This, cid: *const Tuid, iid: *const Tuid, out: *mut *mut c_void) -> TResult {
    if cid.is_null() || out.is_null() {
        return INVALID_ARGUMENT;
    }
    let (cid, iid) = unsafe { (*cid, iid.as_ref().copied().unwrap_or(*cid)) };
    // The plugin takes over the reference a new object comes with.
    let made = if cid == IID_MESSAGE && (iid == IID_MESSAGE || iid == IID_FUNKNOWN) {
        Some(new_message().into_raw())
    } else if cid == IID_ATTRIBUTE_LIST && (iid == IID_ATTRIBUTE_LIST || iid == IID_FUNKNOWN) {
        Some(new_attribute_list().into_raw())
    } else {
        None
    };
    unsafe {
        match made {
            Some(object) => {
                *out = object;
                RESULT_OK
            }
            None => {
                *out = std::ptr::null_mut();
                RESULT_FALSE
            }
        }
    }
}

pub(super) fn new_host_application() -> Com<HostApplicationVtbl> {
    new_object(&HOST_APPLICATION, IID_HOST_APPLICATION, ())
}

// ------------------------------------------------------ talking back ----

/// A parameter the plugin's window moved, on its way to the audio thread.
#[derive(Clone, Copy, Debug)]
pub(super) struct Edit {
    pub id: u32,
    pub value: f64,
}

/// What the plugin's calls back to us leave for the rest of the host.
pub(super) struct Shared {
    pub notes: Notes,
    /// `restartComponent` flags not yet acted on.
    pub restart: AtomicI32,
    /// Edits from the plugin's window, for the audio thread to pass on.
    pub edits: Mutex<rtrb::Producer<Edit>>,
}

static COMPONENT_HANDLER: ComponentHandlerVtbl = ComponentHandlerVtbl {
    unknown: unknown::<Arc<Shared>>(),
    begin_edit,
    perform_edit,
    end_edit,
    restart_component,
};

unsafe extern "system" fn begin_edit(_: This, _: u32) -> TResult {
    RESULT_OK
}

unsafe extern "system" fn perform_edit(this: This, id: u32, value: f64) -> TResult {
    let shared = unsafe { data::<Arc<Shared>>(this) };
    if value.is_finite() {
        // A full queue means the audio thread is not running; the setting
        // still reaches the plugin's audio half through its saved state.
        let _ = shared.edits.lock().push(Edit { id, value: value.clamp(0.0, 1.0) });
    }
    shared.notes.changed.store(true, Ordering::Release);
    RESULT_OK
}

unsafe extern "system" fn end_edit(this: This, _: u32) -> TResult {
    unsafe { data::<Arc<Shared>>(this) }.notes.changed.store(true, Ordering::Release);
    RESULT_OK
}

unsafe extern "system" fn restart_component(this: This, flags: i32) -> TResult {
    let shared = unsafe { data::<Arc<Shared>>(this) };
    shared.restart.fetch_or(flags, Ordering::AcqRel);
    if flags & RESTART_PARAM_VALUES_CHANGED != 0 {
        shared.notes.changed.store(true, Ordering::Release);
    }
    RESULT_OK
}

pub(super) fn new_component_handler(shared: Arc<Shared>) -> Com<ComponentHandlerVtbl> {
    new_object(&COMPONENT_HANDLER, IID_COMPONENT_HANDLER, shared)
}

static PLUG_FRAME: PlugFrameVtbl = PlugFrameVtbl { unknown: unknown::<Arc<Shared>>(), resize_view };

/// The window is resized by the plugin thread's loop, which then tells the
/// view its new size, the same way as for a VST2 plugin.
unsafe extern "system" fn resize_view(this: This, _: *mut c_void, rect: *mut ViewRect) -> TResult {
    let Some(rect) = (unsafe { rect.as_ref() }) else { return INVALID_ARGUMENT };
    let shared = unsafe { data::<Arc<Shared>>(this) };
    let (width, height) = ((rect.right - rect.left).clamp(1, 0xFFFF) as u32, (rect.bottom - rect.top).clamp(1, 0xFFFF) as u32);
    shared.notes.wanted_size.store(width << 16 | height, Ordering::Release);
    RESULT_OK
}

pub(super) fn new_plug_frame(shared: Arc<Shared>) -> Com<PlugFrameVtbl> {
    new_object(&PLUG_FRAME, IID_PLUG_FRAME, shared)
}

// ------------------------------------------------------------ streams ----

/// The most a stream takes in. A plugin's settings are kilobytes, a few
/// megabytes at most with samples in them; this only stops a plugin that
/// seeks or writes to absurd places from making us allocate gigabytes.
const MAX_STREAM_BYTES: usize = 64 << 20;

#[derive(Default)]
struct Stream {
    bytes: Vec<u8>,
    position: usize,
}

static STREAM: StreamVtbl =
    StreamVtbl { unknown: unknown::<Mutex<Stream>>(), read: stream_read, write: stream_write, seek: stream_seek, tell: stream_tell };

unsafe extern "system" fn stream_read(this: This, buffer: *mut c_void, wanted: i32, done: *mut i32) -> TResult {
    let mut stream = unsafe { data::<Mutex<Stream>>(this) }.lock();
    let count = (wanted.max(0) as usize).min(stream.bytes.len().saturating_sub(stream.position));
    if count > 0 {
        if buffer.is_null() {
            return INVALID_ARGUMENT;
        }
        unsafe { std::ptr::copy_nonoverlapping(stream.bytes.as_ptr().add(stream.position), buffer as *mut u8, count) };
        stream.position += count;
    }
    if let Some(done) = unsafe { done.as_mut() } {
        *done = count as i32;
    }
    RESULT_OK
}

unsafe extern "system" fn stream_write(this: This, buffer: *const c_void, count: i32, done: *mut i32) -> TResult {
    let count = count.max(0) as usize;
    if count > 0 && buffer.is_null() {
        return INVALID_ARGUMENT;
    }
    let mut stream = unsafe { data::<Mutex<Stream>>(this) }.lock();
    let start = stream.position;
    let Some(end) = start.checked_add(count).filter(|end| *end <= MAX_STREAM_BYTES) else { return INVALID_ARGUMENT };
    if stream.bytes.len() < end {
        stream.bytes.resize(end, 0);
    }
    if count > 0 {
        unsafe { std::ptr::copy_nonoverlapping(buffer as *const u8, stream.bytes.as_mut_ptr().add(start), count) };
    }
    stream.position = end;
    if let Some(done) = unsafe { done.as_mut() } {
        *done = count as i32;
    }
    RESULT_OK
}

unsafe extern "system" fn stream_seek(this: This, offset: i64, mode: i32, result: *mut i64) -> TResult {
    let mut stream = unsafe { data::<Mutex<Stream>>(this) }.lock();
    let base = match mode {
        SEEK_SET => 0,
        SEEK_CUR => stream.position as i64,
        SEEK_END => stream.bytes.len() as i64,
        _ => return INVALID_ARGUMENT,
    };
    let Some(position) = base.checked_add(offset).filter(|position| (0..=MAX_STREAM_BYTES as i64).contains(position)) else {
        return INVALID_ARGUMENT;
    };
    stream.position = position as usize;
    if let Some(result) = unsafe { result.as_mut() } {
        *result = position;
    }
    RESULT_OK
}

unsafe extern "system" fn stream_tell(this: This, result: *mut i64) -> TResult {
    let Some(result) = (unsafe { result.as_mut() }) else { return INVALID_ARGUMENT };
    *result = unsafe { data::<Mutex<Stream>>(this) }.lock().position as i64;
    RESULT_OK
}

/// A stream to read `bytes` from, or to write into when empty.
pub(super) fn new_stream(bytes: &[u8]) -> Com<StreamVtbl> {
    new_object(&STREAM, IID_BSTREAM, Mutex::new(Stream { bytes: bytes.to_vec(), position: 0 }))
}

/// Everything written into a stream made by [`new_stream`].
pub(super) fn stream_bytes(stream: &Com<StreamVtbl>) -> Vec<u8> {
    unsafe { data::<Mutex<Stream>>(stream.as_raw()) }.lock().bytes.clone()
}

// ---------------------------------------------------------- messages ----

struct Message {
    id: Mutex<Option<CString>>,
    /// Ours for as long as the message lives.
    attributes: Com<AttributeListVtbl>,
}

static MESSAGE: MessageVtbl = MessageVtbl {
    unknown: unknown::<Message>(),
    get_message_id: message_id,
    set_message_id,
    get_attributes: message_attributes,
};

unsafe extern "system" fn message_id(this: This) -> *const c_char {
    // The text stays where it is until the id is set again, which is what
    // the plugin is entitled to expect.
    unsafe { data::<Message>(this) }.id.lock().as_ref().map_or(std::ptr::null(), |id| id.as_ptr())
}

unsafe extern "system" fn set_message_id(this: This, id: *const c_char) {
    *unsafe { data::<Message>(this) }.id.lock() = text(id).map(|id| CString::new(id).unwrap_or_default());
}

/// Not counted: the list belongs to the message.
unsafe extern "system" fn message_attributes(this: This) -> *mut c_void {
    unsafe { data::<Message>(this) }.attributes.as_raw()
}

fn new_message() -> Com<MessageVtbl> {
    new_object(&MESSAGE, IID_MESSAGE, Message { id: Mutex::new(None), attributes: new_attribute_list() })
}

enum Value {
    Int(i64),
    Float(f64),
    /// UTF-16 without the terminator.
    Text(Vec<u16>),
    Binary(Vec<u8>),
}

type Attributes = Mutex<HashMap<Vec<u8>, Value>>;

static ATTRIBUTE_LIST: AttributeListVtbl = AttributeListVtbl {
    unknown: unknown::<Attributes>(),
    set_int,
    get_int,
    set_float,
    get_float,
    set_string,
    get_string,
    set_binary,
    get_binary,
};

unsafe extern "system" fn set_int(this: This, id: *const c_char, value: i64) -> TResult {
    set_attribute(this, id, Value::Int(value))
}

unsafe extern "system" fn set_float(this: This, id: *const c_char, value: f64) -> TResult {
    set_attribute(this, id, Value::Float(value))
}

fn set_attribute(this: This, id: *const c_char, value: Value) -> TResult {
    let Some(id) = text(id) else { return INVALID_ARGUMENT };
    unsafe { data::<Attributes>(this) }.lock().insert(id.to_vec(), value);
    RESULT_OK
}

unsafe extern "system" fn get_int(this: This, id: *const c_char, out: *mut i64) -> TResult {
    let (Some(id), Some(out)) = (text(id), unsafe { out.as_mut() }) else { return INVALID_ARGUMENT };
    match unsafe { data::<Attributes>(this) }.lock().get(id) {
        Some(Value::Int(value)) => {
            *out = *value;
            RESULT_OK
        }
        _ => RESULT_FALSE,
    }
}

unsafe extern "system" fn get_float(this: This, id: *const c_char, out: *mut f64) -> TResult {
    let (Some(id), Some(out)) = (text(id), unsafe { out.as_mut() }) else { return INVALID_ARGUMENT };
    match unsafe { data::<Attributes>(this) }.lock().get(id) {
        Some(Value::Float(value)) => {
            *out = *value;
            RESULT_OK
        }
        _ => RESULT_FALSE,
    }
}

unsafe extern "system" fn set_string(this: This, id: *const c_char, string: *const u16) -> TResult {
    if string.is_null() {
        return INVALID_ARGUMENT;
    }
    let mut units = Vec::new();
    // Up to the terminator the plugin put there.
    unsafe {
        while *string.add(units.len()) != 0 {
            units.push(*string.add(units.len()));
        }
    }
    set_attribute(this, id, Value::Text(units))
}

unsafe extern "system" fn get_string(this: This, id: *const c_char, out: *mut u16, size_in_bytes: u32) -> TResult {
    let Some(id) = text(id) else { return INVALID_ARGUMENT };
    let room = size_in_bytes as usize / 2;
    if out.is_null() || room == 0 {
        return INVALID_ARGUMENT;
    }
    match unsafe { data::<Attributes>(this) }.lock().get(id) {
        Some(Value::Text(units)) => {
            let count = units.len().min(room - 1);
            unsafe {
                std::ptr::copy_nonoverlapping(units.as_ptr(), out, count);
                *out.add(count) = 0;
            }
            RESULT_OK
        }
        _ => RESULT_FALSE,
    }
}

unsafe extern "system" fn set_binary(this: This, id: *const c_char, bytes: *const c_void, size: u32) -> TResult {
    if bytes.is_null() && size > 0 {
        return INVALID_ARGUMENT;
    }
    let bytes = if size == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(bytes as *const u8, size as usize) }.to_vec() };
    set_attribute(this, id, Value::Binary(bytes))
}

unsafe extern "system" fn get_binary(this: This, id: *const c_char, out: *mut *const c_void, size: *mut u32) -> TResult {
    let (Some(id), Some(out), Some(size)) = (text(id), unsafe { out.as_mut() }, unsafe { size.as_mut() }) else {
        return INVALID_ARGUMENT;
    };
    match unsafe { data::<Attributes>(this) }.lock().get(id) {
        // The bytes stay put until the attribute is set again or the list
        // goes, which is as long as the plugin may use them.
        Some(Value::Binary(bytes)) => {
            *out = bytes.as_ptr() as *const c_void;
            *size = bytes.len() as u32;
            RESULT_OK
        }
        _ => RESULT_FALSE,
    }
}

fn new_attribute_list() -> Com<AttributeListVtbl> {
    new_object(&ATTRIBUTE_LIST, IID_ATTRIBUTE_LIST, Attributes::default())
}

// ------------------------------------------------- parameter changes ----
//
// These two travel with every block on the audio thread, so they are made
// once with room for everything and only ever overwritten afterwards.

/// Most parameters that can change within one block.
const MAX_CHANGED: usize = 64;
/// Most points one parameter can have within one block; further changes
/// overwrite the last, which keeps the value the parameter ends on.
const MAX_POINTS: usize = 16;

struct Queue {
    id: Cell<u32>,
    count: Cell<usize>,
    points: [Cell<(i32, f64)>; MAX_POINTS],
}

struct Changes {
    queues: Vec<Com<ParamValueQueueVtbl>>,
    used: Cell<usize>,
}

static PARAM_VALUE_QUEUE: ParamValueQueueVtbl = ParamValueQueueVtbl {
    unknown: unknown::<Queue>(),
    get_parameter_id,
    get_point_count,
    get_point,
    add_point,
};

unsafe extern "system" fn get_parameter_id(this: This) -> u32 {
    unsafe { data::<Queue>(this) }.id.get()
}

unsafe extern "system" fn get_point_count(this: This) -> i32 {
    unsafe { data::<Queue>(this) }.count.get() as i32
}

unsafe extern "system" fn get_point(this: This, index: i32, offset: *mut i32, value: *mut f64) -> TResult {
    let queue = unsafe { data::<Queue>(this) };
    if index < 0 || index as usize >= queue.count.get() {
        return INVALID_ARGUMENT;
    }
    let (at, to) = queue.points[index as usize].get();
    unsafe {
        if let Some(offset) = offset.as_mut() {
            *offset = at;
        }
        if let Some(value) = value.as_mut() {
            *value = to;
        }
    }
    RESULT_OK
}

unsafe extern "system" fn add_point(this: This, offset: i32, value: f64, index: *mut i32) -> TResult {
    let queue = unsafe { data::<Queue>(this) };
    let count = queue.count.get();
    let at = count.min(MAX_POINTS - 1);
    queue.points[at].set((offset, value));
    queue.count.set((count + 1).min(MAX_POINTS));
    if let Some(index) = unsafe { index.as_mut() } {
        *index = at as i32;
    }
    RESULT_OK
}

static PARAMETER_CHANGES: ParameterChangesVtbl = ParameterChangesVtbl {
    unknown: unknown::<Changes>(),
    get_parameter_count,
    get_parameter_data,
    add_parameter_data,
};

unsafe extern "system" fn get_parameter_count(this: This) -> i32 {
    unsafe { data::<Changes>(this) }.used.get() as i32
}

unsafe extern "system" fn get_parameter_data(this: This, index: i32) -> *mut c_void {
    let changes = unsafe { data::<Changes>(this) };
    if index < 0 || index as usize >= changes.used.get() {
        return std::ptr::null_mut();
    }
    changes.queues[index as usize].as_raw()
}

unsafe extern "system" fn add_parameter_data(this: This, id: *const u32, index: *mut i32) -> *mut c_void {
    let Some(id) = (unsafe { id.as_ref() }) else { return std::ptr::null_mut() };
    let changes = unsafe { data::<Changes>(this) };
    let used = changes.used.get();
    let found = (0..used).find(|slot| unsafe { data::<Queue>(changes.queues[*slot].as_raw()) }.id.get() == *id);
    let slot = match found {
        Some(slot) => slot,
        None if used < MAX_CHANGED => {
            let queue = unsafe { data::<Queue>(changes.queues[used].as_raw()) };
            queue.id.set(*id);
            queue.count.set(0);
            changes.used.set(used + 1);
            used
        }
        None => return std::ptr::null_mut(),
    };
    if let Some(index) = unsafe { index.as_mut() } {
        *index = slot as i32;
    }
    changes.queues[slot].as_raw()
}

pub(super) fn new_parameter_changes() -> Com<ParameterChangesVtbl> {
    let queues = (0..MAX_CHANGED)
        .map(|_| {
            let queue = Queue { id: Cell::new(0), count: Cell::new(0), points: std::array::from_fn(|_| Cell::new((0, 0.0))) };
            new_object(&PARAM_VALUE_QUEUE, IID_PARAM_VALUE_QUEUE, queue)
        })
        .collect();
    new_object(&PARAMETER_CHANGES, IID_PARAMETER_CHANGES, Changes { queues, used: Cell::new(0) })
}

/// Forget the changes of the previous block. Audio thread.
pub(super) fn clear_changes(changes: &Com<ParameterChangesVtbl>) {
    unsafe { data::<Changes>(changes.as_raw()) }.used.set(0);
}

/// Add a change at the start of the block. Audio thread.
pub(super) fn add_change(changes: &Com<ParameterChangesVtbl>, edit: Edit) {
    unsafe {
        let queue = add_parameter_data(changes.as_raw(), &edit.id, std::ptr::null_mut());
        if !queue.is_null() {
            add_point(queue, 0, edit.value, std::ptr::null_mut());
        }
    }
}
