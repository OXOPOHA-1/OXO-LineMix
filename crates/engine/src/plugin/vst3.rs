//! Loading and driving one VST3 plugin.
//!
//! A VST3 plugin is a DLL with a factory of classes. The class that matters
//! here is the audio module: a component that owns the buses and the state
//! and an audio processor that runs the audio. Its edit controller (the
//! parameters and the window) is either the same object or a second class
//! the component names; when it is a second one, the two are connected to
//! each other and talk through messages the host makes for them.
//!
//! Nothing of the VST3 SDK is used: [`abi`] writes out the tables from the
//! published interface description, and [`host`] makes the objects a host
//! hands to its plugins.

mod abi;
mod host;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use parking_lot::Mutex;
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::PCSTR;

use self::abi::*;
use self::host::{Edit, Shared};
use super::Notes;

/// Room for parameter moves between two blocks of audio.
const EDIT_QUEUE: usize = 1024;

/// The file inside a bundle folder (`X.vst3/Contents/x86_64-win/X.vst3`)
/// or the file itself.
fn module_path(path: &str) -> Result<PathBuf, String> {
    let path = Path::new(path);
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let inner = path.join("Contents").join("x86_64-win").join(path.file_name().unwrap_or_default());
    if inner.is_file() { Ok(inner) } else { Err("this VST3 bundle has no 64-bit Windows plugin in it".into()) }
}

/// Text from a fixed-size field of a plugin's, up to its terminator.
fn fixed_text(field: &[c_char]) -> String {
    let bytes: Vec<u8> = field.iter().map(|&unit| unit as u8).take_while(|&byte| byte != 0).collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// Whether the plugin went along with a request. Not implementing an
/// optional request counts as going along with it.
fn accepted(result: TResult) -> bool {
    result == RESULT_OK || result == NOT_IMPLEMENTED
}

/// What only the audio thread touches: the block being processed and what
/// travels with it.
struct Audio {
    edits: rtrb::Consumer<Edit>,
    input_changes: Com<ParameterChangesVtbl>,
    output_changes: Com<ParameterChangesVtbl>,
    context: ProcessContext,
    input_buses: Vec<AudioBusBuffers>,
    output_buses: Vec<AudioBusBuffers>,
    /// One pointer per channel, per bus. The main buses' are the caller's
    /// buffers; the others point into `spare`.
    input_pointers: Vec<Vec<*mut f32>>,
    output_pointers: Vec<Vec<*mut f32>>,
    /// Buffers for buses besides the main ones, which we do not use but
    /// must still provide.
    spare_inputs: Vec<Vec<f32>>,
    _spare_outputs: Vec<Vec<f32>>,
}

// The pointers point into vectors that live as long as the structure, or
// into the caller's buffers for the length of one call.
unsafe impl Send for Audio {}

/// A loaded plugin. Everything except [`Plugin::process`] belongs to the
/// thread that loaded it; `process` belongs to the audio thread and is never
/// run at the same time as the plugin is started or stopped (the caller's
/// lock on its buffers sees to that).
pub(crate) struct Plugin {
    library: HMODULE,
    /// `InitDll` was called (or there is none), so `ExitDll` is due.
    entered: bool,
    factory: Option<Com<PluginFactoryVtbl>>,
    component: Option<Com<ComponentVtbl>>,
    component_initialized: bool,
    processor: Option<Com<AudioProcessorVtbl>>,
    controller: Option<Com<EditControllerVtbl>>,
    /// The controller is an object of its own that we initialised.
    separate_controller: bool,
    controller_initialized: bool,
    /// The component's and the controller's connection points, connected.
    connection: Option<(Com<ConnectionPointVtbl>, Com<ConnectionPointVtbl>)>,
    active: bool,
    processing: bool,
    host: Com<HostApplicationVtbl>,
    handler: Com<ComponentHandlerVtbl>,
    frame: Com<PlugFrameVtbl>,
    shared: Arc<Shared>,
    view: Mutex<Option<Com<PlugViewVtbl>>>,
    audio: Option<Mutex<Audio>>,
    name: String,
    inputs: usize,
    outputs: usize,
    latency: AtomicU32,
    has_editor: bool,
    /// The plugin was stopped for good, and why. Its channels changed while
    /// it ran, which the buffers made for it cannot follow.
    failure: Mutex<Option<String>>,
    stopped: AtomicBool,
}

// The plugin's objects are only used under the rules above.
unsafe impl Send for Plugin {}
unsafe impl Sync for Plugin {}

impl Plugin {
    pub(crate) fn load(path: &str, sample_rate: u32, block_size: u32) -> Result<Self, String> {
        let file = module_path(path)?;
        let library = super::load_library(&file.to_string_lossy())?;
        let (producer, consumer) = rtrb::RingBuffer::new(EDIT_QUEUE);
        let shared = Arc::new(Shared {
            notes: Notes {
                sample_rate: AtomicU32::new(sample_rate),
                block_size: AtomicU32::new(block_size),
                changed: AtomicBool::new(false),
                wanted_size: AtomicU32::new(0),
            },
            restart: AtomicI32::new(0),
            edits: Mutex::new(producer),
        });
        // From here on, dropping the half-made plugin undoes whatever was
        // done so far, in the right order.
        let mut plugin = Self {
            library,
            entered: false,
            factory: None,
            component: None,
            component_initialized: false,
            processor: None,
            controller: None,
            separate_controller: false,
            controller_initialized: false,
            connection: None,
            active: false,
            processing: false,
            host: host::new_host_application(),
            handler: host::new_component_handler(shared.clone()),
            frame: host::new_plug_frame(shared.clone()),
            shared,
            view: Mutex::new(None),
            audio: None,
            name: String::new(),
            inputs: 0,
            outputs: 0,
            latency: AtomicU32::new(0),
            has_editor: false,
            failure: Mutex::new(None),
            stopped: AtomicBool::new(false),
        };
        plugin.start(sample_rate, block_size, consumer)?;
        if plugin.name.is_empty() {
            plugin.name = file.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        }
        Ok(plugin)
    }

    fn export(&self, name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
        unsafe { GetProcAddress(self.library, PCSTR(name.as_ptr() as *const u8)) }
    }

    fn start(&mut self, sample_rate: u32, block_size: u32, edits: rtrb::Consumer<Edit>) -> Result<(), String> {
        // The module's own start-up, if it has one.
        match self.export(c"InitDll") {
            Some(init) => {
                let init: unsafe extern "system" fn() -> bool = unsafe { std::mem::transmute(init) };
                if !unsafe { init() } {
                    return Err("the plugin refused to start".into());
                }
                self.entered = true;
            }
            None => self.entered = true,
        }
        let Some(get_factory) = self.export(c"GetPluginFactory") else {
            return Err("this file is not a VST3 plugin".into());
        };
        let get_factory: unsafe extern "system" fn() -> *mut c_void = unsafe { std::mem::transmute(get_factory) };
        // The factory comes with a reference for us.
        let factory: Com<PluginFactoryVtbl> =
            unsafe { Com::from_raw(get_factory()) }.ok_or("the plugin has nothing to offer (no factory)")?;

        let mut chosen = None;
        for index in 0..unsafe { (factory.table().count_classes)(factory.as_raw()) } {
            let mut info: ClassInfo = unsafe { std::mem::zeroed() };
            if unsafe { (factory.table().get_class_info)(factory.as_raw(), index, &mut info) } != RESULT_OK {
                continue;
            }
            if fixed_text(&info.category).as_bytes() == AUDIO_MODULE_CLASS {
                chosen = Some(info);
                break;
            }
        }
        let class = chosen.ok_or("the plugin has no audio effect in it")?;
        self.name = fixed_text(&class.name);

        let component: Com<ComponentVtbl> = create(&factory, &class.cid).ok_or("the plugin could not make its audio effect")?;
        self.factory = Some(factory);
        let initialized = unsafe { (component.table().base.initialize)(component.as_raw(), self.host.as_raw()) };
        self.component = Some(component);
        if initialized != RESULT_OK {
            return Err("the plugin failed to start its audio effect".into());
        }
        self.component_initialized = true;
        let component = self.component.as_ref().expect("just stored");
        self.processor = Some(component.query::<AudioProcessorVtbl>().ok_or("the plugin does not process audio")?);

        self.start_controller();
        self.set_up_buses()?;

        let processor = self.processor.as_ref().expect("just stored");
        if !accepted(unsafe { (processor.table().can_process_sample_size)(processor.as_raw(), SAMPLE_32) }) {
            return Err("the plugin cannot process 32-bit audio".into());
        }
        let mut setup = ProcessSetup {
            process_mode: MODE_REALTIME,
            symbolic_sample_size: SAMPLE_32,
            max_samples_per_block: block_size as i32,
            sample_rate: sample_rate as f64,
        };
        if !accepted(unsafe { (processor.table().setup_processing)(processor.as_raw(), &mut setup) }) {
            return Err(format!("the plugin cannot run at {sample_rate} Hz"));
        }
        self.audio = Some(Mutex::new(self.make_audio(sample_rate, block_size, edits)));

        let component = self.component.as_ref().expect("just stored");
        if !accepted(unsafe { (component.table().set_active)(component.as_raw(), 1) }) {
            return Err("the plugin refused to start processing".into());
        }
        self.active = true;
        // Plugins may answer that they need no telling; either way they run.
        unsafe { (processor.table().set_processing)(processor.as_raw(), 1) };
        self.processing = true;
        self.latency.store(unsafe { (processor.table().get_latency_samples)(processor.as_raw()) }, Ordering::Release);

        if let Some(controller) = &self.controller {
            let view = unsafe { Com::<PlugViewVtbl>::from_raw((controller.table().create_view)(controller.as_raw(), VIEW_EDITOR.as_ptr())) };
            self.has_editor = view.is_some_and(|view| unsafe {
                (view.table().is_platform_type_supported)(view.as_raw(), PLATFORM_HWND.as_ptr()) == RESULT_OK
            });
        }
        // Anything the plugin reported while starting is not a change made
        // by the user.
        self.shared.notes.changed.store(false, Ordering::Release);
        self.shared.restart.store(0, Ordering::Release);
        Ok(())
    }

    /// Find the edit controller, start it if it is an object of its own and
    /// introduce it to the component. A plugin without one still runs; it
    /// just has no parameters or window.
    fn start_controller(&mut self) {
        let component = self.component.as_ref().expect("started before");
        if let Some(controller) = component.query::<EditControllerVtbl>() {
            self.controller = Some(controller);
        } else {
            let mut cid: Tuid = [0; 16];
            let named = unsafe { (component.table().get_controller_class_id)(component.as_raw(), &mut cid) } == RESULT_OK;
            if !named || cid == [0; 16] {
                log::info!("plugin {} has no edit controller", self.name);
                return;
            }
            let factory = self.factory.as_ref().expect("started before");
            let Some(controller) = create::<EditControllerVtbl>(factory, &cid) else {
                log::warn!("plugin {} could not make its edit controller", self.name);
                return;
            };
            self.separate_controller = true;
            if unsafe { (controller.table().base.initialize)(controller.as_raw(), self.host.as_raw()) } != RESULT_OK {
                log::warn!("plugin {}: its edit controller failed to start", self.name);
                // Not initialised, so not to be terminated either.
                return;
            }
            self.controller_initialized = true;
            self.controller = Some(controller);
            // The two halves talk to each other directly, both ways.
            let other = self.controller.as_ref().and_then(|controller| controller.query::<ConnectionPointVtbl>());
            if let (Some(one), Some(other)) = (component.query::<ConnectionPointVtbl>(), other) {
                unsafe {
                    (one.table().connect)(one.as_raw(), other.as_raw());
                    (other.table().connect)(other.as_raw(), one.as_raw());
                }
                self.connection = Some((one, other));
            }
        }
        let controller = self.controller.as_ref().expect("just stored");
        unsafe { (controller.table().set_component_handler)(controller.as_raw(), self.handler.as_raw()) };
        // The controller learns the component's settings from the component.
        let stream = host::new_stream(&[]);
        if unsafe { (component.table().get_state)(component.as_raw(), stream.as_raw()) } == RESULT_OK {
            let stream = host::new_stream(&host::stream_bytes(&stream));
            unsafe { (controller.table().set_component_state)(controller.as_raw(), stream.as_raw()) };
        }
    }

    /// Ask for stereo in and out on the main buses and take what the plugin
    /// settles on.
    fn set_up_buses(&mut self) -> Result<(), String> {
        let component = self.component.as_ref().expect("started before");
        let processor = self.processor.as_ref().expect("started before");
        let count = |direction| unsafe { (component.table().get_bus_count)(component.as_raw(), MEDIA_AUDIO, direction) }.max(0);
        let (input_buses, output_buses) = (count(DIRECTION_INPUT), count(DIRECTION_OUTPUT));
        if output_buses == 0 {
            return Err("the plugin has no audio output".into());
        }
        let current = |direction, index| {
            let mut arrangement = 0u64;
            let result = unsafe { (processor.table().get_bus_arrangement)(processor.as_raw(), direction, index, &mut arrangement) };
            (result == RESULT_OK && arrangement != 0).then_some(arrangement)
        };
        let wanted = |direction, buses| -> Vec<u64> {
            (0..buses).map(|index| if index == 0 { SPEAKER_STEREO } else { current(direction, index).unwrap_or(SPEAKER_STEREO) }).collect()
        };
        let (mut ins, mut outs) = (wanted(DIRECTION_INPUT, input_buses), wanted(DIRECTION_OUTPUT, output_buses));
        let result =
            unsafe { (processor.table().set_bus_arrangements)(processor.as_raw(), ins.as_mut_ptr(), input_buses, outs.as_mut_ptr(), output_buses) };
        if result != RESULT_OK {
            log::info!("plugin {} keeps its own channel layout", self.name);
        }
        let channels = |direction, index| -> usize {
            if let Some(arrangement) = current(direction, index) {
                return arrangement.count_ones() as usize;
            }
            let mut info: BusInfo = unsafe { std::mem::zeroed() };
            match unsafe { (component.table().get_bus_info)(component.as_raw(), MEDIA_AUDIO, direction, index, &mut info) } {
                RESULT_OK => info.channel_count.max(0) as usize,
                _ => 0,
            }
        };
        self.inputs = if input_buses > 0 { channels(DIRECTION_INPUT, 0) } else { 0 };
        self.outputs = channels(DIRECTION_OUTPUT, 0);
        if self.outputs == 0 {
            return Err("the plugin has no audio output".into());
        }
        for (direction, buses) in [(DIRECTION_INPUT, input_buses), (DIRECTION_OUTPUT, output_buses)] {
            for index in 0..buses {
                let state = (index == 0) as u8;
                unsafe { (component.table().activate_bus)(component.as_raw(), MEDIA_AUDIO, direction, index, state) };
            }
        }
        Ok(())
    }

    fn make_audio(&self, sample_rate: u32, block_size: u32, edits: rtrb::Consumer<Edit>) -> Audio {
        let component = self.component.as_ref().expect("started before");
        let processor = self.processor.as_ref().expect("started before");
        let count = |direction| unsafe { (component.table().get_bus_count)(component.as_raw(), MEDIA_AUDIO, direction) }.max(0);
        let channels = |direction, index| {
            let mut arrangement = 0u64;
            let result = unsafe { (processor.table().get_bus_arrangement)(processor.as_raw(), direction, index, &mut arrangement) };
            if result == RESULT_OK { arrangement.count_ones() as usize } else { 0 }
        };
        let mut spare_inputs = Vec::new();
        let mut spare_outputs = Vec::new();
        let pointers = |direction, main: usize, spare: &mut Vec<Vec<f32>>| -> Vec<Vec<*mut f32>> {
            (0..count(direction))
                .map(|index| {
                    if index == 0 {
                        return vec![std::ptr::null_mut(); main];
                    }
                    (0..channels(direction, index))
                        .map(|_| {
                            spare.push(vec![0.0; block_size as usize]);
                            spare.last_mut().expect("just pushed").as_mut_ptr()
                        })
                        .collect()
                })
                .collect()
        };
        let input_pointers = pointers(DIRECTION_INPUT, self.inputs, &mut spare_inputs);
        let output_pointers = pointers(DIRECTION_OUTPUT, self.outputs, &mut spare_outputs);
        let bus = |channels: &Vec<*mut f32>| AudioBusBuffers {
            num_channels: channels.len() as i32,
            silence_flags: 0,
            channel_buffers: std::ptr::null_mut(),
        };
        // Steady time and a common tempo for plugins that sync to one; the
        // transport never "plays", since a live line has no song position.
        let context = ProcessContext {
            state: CONTEXT_TEMPO_VALID | CONTEXT_TIME_SIG_VALID | CONTEXT_CONT_TIME_VALID,
            sample_rate: sample_rate as f64,
            tempo: 120.0,
            time_sig_numerator: 4,
            time_sig_denominator: 4,
            ..Default::default()
        };
        Audio {
            edits,
            input_changes: host::new_parameter_changes(),
            output_changes: host::new_parameter_changes(),
            context,
            input_buses: input_pointers.iter().map(bus).collect(),
            output_buses: output_pointers.iter().map(bus).collect(),
            input_pointers,
            output_pointers,
            spare_inputs,
            _spare_outputs: spare_outputs,
        }
    }

    pub(crate) fn notes(&self) -> &Notes {
        &self.shared.notes
    }

    /// Channels of the main input bus.
    pub(crate) fn inputs(&self) -> usize {
        self.inputs
    }

    /// Channels of the main output bus.
    pub(crate) fn outputs(&self) -> usize {
        self.outputs
    }

    pub(crate) fn latency(&self) -> usize {
        self.latency.load(Ordering::Acquire) as usize
    }

    pub(crate) fn has_editor(&self) -> bool {
        self.has_editor
    }

    pub(crate) fn name(&self) -> Option<String> {
        (!self.name.is_empty()).then(|| self.name.clone())
    }

    /// How the plugin's edit controller came about.
    pub(crate) fn controller_kind(&self) -> &'static str {
        match (&self.controller, self.separate_controller, &self.connection) {
            (None, ..) => "none",
            (Some(_), false, _) => "the component itself",
            (Some(_), true, Some(_)) => "a class of its own, connected both ways",
            (Some(_), true, None) => "a class of its own, not connected",
        }
    }

    pub(crate) fn parameter_count(&self) -> usize {
        self.controller.as_ref().map_or(0, |controller| unsafe { (controller.table().get_parameter_count)(controller.as_raw()) }.max(0) as usize)
    }

    fn parameter_info(&self, index: usize) -> Option<ParameterInfo> {
        let controller = self.controller.as_ref()?;
        let mut info: ParameterInfo = unsafe { std::mem::zeroed() };
        let result = unsafe { (controller.table().get_parameter_info)(controller.as_raw(), index as i32, &mut info) };
        (result == RESULT_OK).then_some(info)
    }

    /// Parameter number `index`: its name and where it stands (0 to 1).
    pub(crate) fn parameter(&self, index: usize) -> Option<(String, f64)> {
        let controller = self.controller.as_ref()?;
        let info = self.parameter_info(index)?;
        let end = info.title.iter().position(|unit| *unit == 0).unwrap_or(info.title.len());
        let value = unsafe { (controller.table().get_param_normalized)(controller.as_raw(), info.id) };
        Some((String::from_utf16_lossy(&info.title[..end]), value))
    }

    /// Move a parameter the way the plugin's own window does: tell the
    /// controller, then report the move through the component handler,
    /// which takes it to the audio thread. A value that is not a number is
    /// ignored (false); others are held to 0 to 1.
    pub(crate) fn edit_parameter(&self, index: usize, value: f64) -> bool {
        let Some(value) = normalised(value) else { return false };
        let (Some(controller), Some(info)) = (&self.controller, self.parameter_info(index)) else { return false };
        let handler = self.handler.table();
        unsafe {
            (controller.table().set_param_normalized)(controller.as_raw(), info.id, value);
            (handler.begin_edit)(self.handler.as_raw(), info.id);
            (handler.perform_edit)(self.handler.as_raw(), info.id, value);
            (handler.end_edit)(self.handler.as_raw(), info.id);
        }
        true
    }

    /// The component's settings followed by the controller's.
    pub(crate) fn state(&self) -> Vec<u8> {
        let read = |get: Option<(unsafe extern "system" fn(This, *mut c_void) -> TResult, This)>| {
            let Some((get, object)) = get else { return Vec::new() };
            let stream = host::new_stream(&[]);
            if unsafe { get(object, stream.as_raw()) } == RESULT_OK { host::stream_bytes(&stream) } else { Vec::new() }
        };
        let component = read(self.component.as_ref().map(|c| (c.table().get_state, c.as_raw())));
        let controller = read(self.controller.as_ref().map(|c| (c.table().get_state, c.as_raw())));
        let mut state = b"vst3:".to_vec();
        state.extend_from_slice(&(component.len() as u32).to_le_bytes());
        state.extend_from_slice(&component);
        state.extend_from_slice(&controller);
        state
    }

    /// Put the plugin back into a state taken with [`Plugin::state`].
    pub(crate) fn set_state(&self, state: &[u8]) {
        let Some(rest) = state.strip_prefix(b"vst3:") else { return };
        let Some((length, rest)) = rest.split_first_chunk::<4>() else { return };
        let length = u32::from_le_bytes(*length) as usize;
        if length > rest.len() {
            return;
        }
        let (component_state, controller_state) = rest.split_at(length);
        if !component_state.is_empty()
            && let Some(component) = &self.component
        {
            let stream = host::new_stream(component_state);
            unsafe { (component.table().set_state)(component.as_raw(), stream.as_raw()) };
            if let Some(controller) = &self.controller {
                let stream = host::new_stream(component_state);
                unsafe { (controller.table().set_component_state)(controller.as_raw(), stream.as_raw()) };
            }
        }
        if !controller_state.is_empty()
            && let Some(controller) = &self.controller
        {
            let stream = host::new_stream(controller_state);
            unsafe { (controller.table().set_state)(controller.as_raw(), stream.as_raw()) };
        }
        self.shared.notes.changed.store(false, Ordering::Release);
    }

    /// Run `frames` frames through the plugin. `inputs` and `outputs` hold
    /// one pointer per channel of the main buses. Audio thread only. False
    /// when the output was not made (the plugin is stopped or failed on this
    /// block): what is in `outputs` is then stale and the caller passes its
    /// input on instead.
    pub(crate) fn process(&self, inputs: &[*const f32], outputs: &[*mut f32], frames: usize) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        let (Some(processor), Some(audio)) = (&self.processor, &self.audio) else { return false };
        // Never contended: only this thread processes.
        let Some(mut audio) = audio.try_lock() else { return false };
        let audio = &mut *audio;
        host::clear_changes(&audio.input_changes);
        host::clear_changes(&audio.output_changes);
        while let Ok(edit) = audio.edits.pop() {
            host::add_change(&audio.input_changes, edit);
        }
        if let Some(main) = audio.input_pointers.first_mut() {
            for (slot, input) in main.iter_mut().zip(inputs) {
                *slot = *input as *mut f32;
            }
        }
        if let Some(main) = audio.output_pointers.first_mut() {
            for (slot, output) in main.iter_mut().zip(outputs) {
                *slot = *output;
            }
        }
        // A plugin may write where it should only read.
        for spare in &mut audio.spare_inputs {
            let end = frames.min(spare.len());
            spare[..end].fill(0.0);
        }
        for (bus, pointers) in audio.input_buses.iter_mut().zip(&mut audio.input_pointers) {
            bus.channel_buffers = pointers.as_mut_ptr();
            bus.silence_flags = 0;
        }
        for (bus, pointers) in audio.output_buses.iter_mut().zip(&mut audio.output_pointers) {
            bus.channel_buffers = pointers.as_mut_ptr();
            bus.silence_flags = 0;
        }
        let mut data = ProcessData {
            process_mode: MODE_REALTIME,
            symbolic_sample_size: SAMPLE_32,
            num_samples: frames as i32,
            num_inputs: audio.input_buses.len() as i32,
            num_outputs: audio.output_buses.len() as i32,
            inputs: audio.input_buses.as_mut_ptr(),
            outputs: audio.output_buses.as_mut_ptr(),
            input_parameter_changes: audio.input_changes.as_raw(),
            output_parameter_changes: audio.output_changes.as_raw(),
            input_events: std::ptr::null_mut(),
            output_events: std::ptr::null_mut(),
            process_context: &mut audio.context,
        };
        let result = unsafe { (processor.table().process)(processor.as_raw(), &mut data) };
        audio.context.continuous_time_samples += frames as i64;
        if failed(result) {
            return false;
        }
        // A channel the plugin says is silent may hold anything.
        let flags = audio.output_buses.first().map_or(0, |bus| bus.silence_flags);
        unsafe { silence_flagged(flags, outputs, frames) };
        true
    }

    /// The plugin asked to be restarted (its latency or its buses changed).
    pub(crate) fn wants_restart(&self) -> bool {
        self.shared.restart.load(Ordering::Acquire) != 0
    }

    /// Restart the plugin as it asked. The caller keeps the audio thread out
    /// of [`Plugin::process`] meanwhile, since a plugin must not be stopped
    /// and started while it processes.
    pub(crate) fn restart(&self) {
        let flags = self.shared.restart.swap(0, Ordering::AcqRel);
        if flags & (RESTART_LATENCY_CHANGED | RESTART_IO_CHANGED) == 0 || !self.active || self.stopped.load(Ordering::Acquire) {
            return;
        }
        let (Some(component), Some(processor)) = (&self.component, &self.processor) else { return };
        if flags & RESTART_IO_CHANGED != 0 {
            // The buffers were made for the channels it started with. Going
            // on with them would hand it the wrong number of channels, so it
            // is stopped, once, and reported.
            self.stopped.store(true, Ordering::Release);
            unsafe {
                (processor.table().set_processing)(processor.as_raw(), 0);
                (component.table().set_active)(component.as_raw(), 0);
            }
            log::warn!("plugin {} changed its channels and was stopped", self.name);
            *self.failure.lock() = Some("the plugin changed its channel layout while running; load it again".into());
            return;
        }
        unsafe {
            (processor.table().set_processing)(processor.as_raw(), 0);
            (component.table().set_active)(component.as_raw(), 0);
            (component.table().set_active)(component.as_raw(), 1);
            (processor.table().set_processing)(processor.as_raw(), 1);
            self.latency.store((processor.table().get_latency_samples)(processor.as_raw()), Ordering::Release);
        }
    }

    /// Why the plugin was stopped, if it was and nobody has been told yet.
    pub(crate) fn take_failure(&self) -> Option<String> {
        self.failure.lock().take()
    }

    /// Show the plugin's own window inside `parent`. Returns the size it
    /// wants, if it says.
    pub(crate) fn open_editor(&self, parent: HWND) -> Option<(i32, i32)> {
        let controller = self.controller.as_ref()?;
        let view = unsafe { Com::<PlugViewVtbl>::from_raw((controller.table().create_view)(controller.as_raw(), VIEW_EDITOR.as_ptr())) }?;
        let table = view.table();
        unsafe {
            if (table.is_platform_type_supported)(view.as_raw(), PLATFORM_HWND.as_ptr()) != RESULT_OK {
                log::warn!("plugin {} cannot show its window on Windows", self.name);
                return None;
            }
            (table.set_frame)(view.as_raw(), self.frame.as_raw());
            if (table.attached)(view.as_raw(), parent.0, PLATFORM_HWND.as_ptr()) != RESULT_OK {
                log::warn!("plugin {} could not open its window", self.name);
                (table.set_frame)(view.as_raw(), std::ptr::null_mut());
                return None;
            }
        }
        let size = view_size(&view);
        *self.view.lock() = Some(view);
        size
    }

    pub(crate) fn editor_size(&self) -> Option<(i32, i32)> {
        self.view.lock().as_ref().and_then(view_size)
    }

    /// Whether the plugin's window is inside the one given to
    /// [`Plugin::open_editor`] (it is not if that failed).
    pub(crate) fn editor_attached(&self) -> bool {
        self.view.lock().is_some()
    }

    /// Tell the window inside ours that ours now has this size.
    pub(crate) fn editor_resized(&self, width: i32, height: i32) {
        // Not held during the call: the plugin may ask for another size
        // from inside it.
        let view = self.view.lock().as_ref().map(|view| (view.table().on_size, view.as_raw()));
        if let Some((on_size, view)) = view {
            let mut rect = ViewRect { left: 0, top: 0, right: width, bottom: height };
            unsafe { on_size(view, &mut rect) };
        }
    }

    pub(crate) fn close_editor(&self) {
        let view = self.view.lock().take();
        if let Some(view) = view {
            unsafe {
                (view.table().removed)(view.as_raw());
                (view.table().set_frame)(view.as_raw(), std::ptr::null_mut());
            }
        }
    }
}

/// A parameter value held to 0 to 1; none for one that is not a number.
fn normalised(value: f64) -> Option<f64> {
    value.is_finite().then(|| value.clamp(0.0, 1.0))
}

/// Whether `process` gave an error. Every failure code of the interface has
/// the top bit set; the others, `kResultFalse` among them, are answers.
fn failed(result: TResult) -> bool {
    result < 0
}

/// Zero every channel of `outputs` the plugin flagged as silent: bit `n` of
/// `flags` is channel `n`.
///
/// # Safety
/// Each pointer in `outputs` must be valid for `frames` samples.
unsafe fn silence_flagged(flags: u64, outputs: &[*mut f32], frames: usize) {
    if flags == 0 {
        return;
    }
    for (channel, output) in outputs.iter().enumerate().take(64) {
        if flags >> channel & 1 != 0 && !output.is_null() {
            unsafe { std::slice::from_raw_parts_mut(*output, frames) }.fill(0.0);
        }
    }
}

fn view_size(view: &Com<PlugViewVtbl>) -> Option<(i32, i32)> {
    let mut rect = ViewRect::default();
    if unsafe { (view.table().get_size)(view.as_raw(), &mut rect) } != RESULT_OK {
        return None;
    }
    // Worked out wide: a rectangle a plugin made up could span more than an
    // i32 holds, and a size that does not fit one is no size at all.
    let width = i32::try_from(i64::from(rect.right) - i64::from(rect.left)).ok()?;
    let height = i32::try_from(i64::from(rect.bottom) - i64::from(rect.top)).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// A new instance of the factory's class `cid`, as interface `V`.
fn create<V: Interface>(factory: &Com<PluginFactoryVtbl>, cid: &Tuid) -> Option<Com<V>> {
    let mut out: *mut c_void = std::ptr::null_mut();
    let result = unsafe { (factory.table().create_instance)(factory.as_raw(), cid, &V::IID, &mut out) };
    if result != RESULT_OK {
        return None;
    }
    unsafe { Com::from_raw(out) }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.close_editor();
        unsafe {
            if let Some(processor) = &self.processor
                && self.processing
                && !self.stopped.load(Ordering::Acquire)
            {
                (processor.table().set_processing)(processor.as_raw(), 0);
            }
            if let Some(component) = &self.component
                && self.active
                && !self.stopped.load(Ordering::Acquire)
            {
                (component.table().set_active)(component.as_raw(), 0);
            }
            if let Some((one, other)) = self.connection.take() {
                (one.table().disconnect)(one.as_raw(), other.as_raw());
                (other.table().disconnect)(other.as_raw(), one.as_raw());
            }
            if let Some(controller) = &self.controller
                && self.controller_initialized
            {
                (controller.table().base.terminate)(controller.as_raw());
            }
            if let Some(component) = &self.component
                && self.component_initialized
            {
                (component.table().base.terminate)(component.as_raw());
            }
        }
        // Every reference into the library goes before the library does.
        self.processor = None;
        self.controller = None;
        self.component = None;
        self.factory = None;
        if self.entered
            && let Some(exit) = self.export(c"ExitDll")
        {
            let exit: unsafe extern "system" fn() -> bool = unsafe { std::mem::transmute(exit) };
            unsafe { exit() };
        }
        unsafe {
            let _ = FreeLibrary(self.library);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_laid_out_as_com_guids() {
        // FUnknown is IUnknown: 00000000-0000-0000-C000-000000000046.
        assert_eq!(IID_FUNKNOWN, [0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
        assert_eq!(&IID_COMPONENT[..4], &[0x31, 0xFF, 0x31, 0xE8]);
        assert_eq!(&IID_COMPONENT[4..8], &[0xD5, 0xF2, 0x01, 0x43]);
        assert_eq!(&IID_COMPONENT[8..], &[0x92, 0x8E, 0xBB, 0xEE, 0x25, 0x69, 0x78, 0x02]);
    }

    #[test]
    fn a_stream_reads_back_what_was_written() {
        let stream = host::new_stream(&[]);
        let table = stream.table();
        let mut done = 0;
        unsafe {
            assert_eq!((table.write)(stream.as_raw(), b"hello world".as_ptr() as *const c_void, 11, &mut done), RESULT_OK);
            assert_eq!(done, 11);
            let mut position = -1;
            assert_eq!((table.seek)(stream.as_raw(), 6, SEEK_SET, &mut position), RESULT_OK);
            assert_eq!(position, 6);
            let mut buffer = [0u8; 16];
            assert_eq!((table.read)(stream.as_raw(), buffer.as_mut_ptr() as *mut c_void, 16, &mut done), RESULT_OK);
            assert_eq!(&buffer[..done as usize], b"world");
            assert_eq!((table.seek)(stream.as_raw(), -20, SEEK_CUR, std::ptr::null_mut()), INVALID_ARGUMENT);
        }
        assert_eq!(host::stream_bytes(&stream), b"hello world");
    }

    #[test]
    fn a_stream_has_a_limit() {
        let stream = host::new_stream(&[]);
        let table = stream.table();
        let mut done = 0;
        unsafe {
            let mut position = -1;
            // Seeking far out is refused, and so is arithmetic that overflows.
            assert_eq!((table.seek)(stream.as_raw(), i64::MAX, SEEK_SET, &mut position), INVALID_ARGUMENT);
            assert_eq!((table.seek)(stream.as_raw(), 1 << 40, SEEK_SET, &mut position), INVALID_ARGUMENT);
            assert_eq!((table.seek)(stream.as_raw(), 8, SEEK_SET, &mut position), RESULT_OK);
            assert_eq!((table.seek)(stream.as_raw(), i64::MAX, SEEK_CUR, &mut position), INVALID_ARGUMENT);
            // Writing past the limit is refused and leaves the stream alone.
            assert_eq!((table.seek)(stream.as_raw(), 64 << 20, SEEK_SET, &mut position), RESULT_OK);
            assert_eq!((table.write)(stream.as_raw(), b"x".as_ptr() as *const c_void, 1, &mut done), INVALID_ARGUMENT);
        }
        assert!(host::stream_bytes(&stream).is_empty());
    }

    #[test]
    fn what_a_plugin_flags_as_silent_is_silent() {
        let (mut left, mut right) = ([0.5f32; 8], [0.25f32; 8]);
        let outputs = [left.as_mut_ptr(), right.as_mut_ptr()];
        unsafe { silence_flagged(0b10, &outputs, 8) };
        assert_eq!((left, right), ([0.5; 8], [0.0; 8]));
        unsafe { silence_flagged(0b01, &outputs, 4) };
        assert_eq!(left[..4], [0.0; 4]);
        assert_eq!(left[4..], [0.5; 4]);
        // An error of the plugin is a negative answer; "false" is an answer.
        assert!(failed(INVALID_ARGUMENT) && failed(NOT_IMPLEMENTED));
        assert!(!failed(RESULT_OK) && !failed(RESULT_FALSE));
    }

    #[test]
    fn parameter_values_are_held_to_the_range_or_ignored() {
        assert_eq!(normalised(0.4), Some(0.4));
        assert_eq!(normalised(7.0), Some(1.0));
        assert_eq!(normalised(-3.0), Some(0.0));
        assert_eq!(normalised(f64::NAN), None);
        assert_eq!(normalised(f64::INFINITY), None);
    }

    #[test]
    fn edits_reach_the_parameter_changes_of_a_block() {
        let changes = host::new_parameter_changes();
        let table = changes.table();
        for value in 0..40 {
            host::add_change(&changes, Edit { id: 7, value: value as f64 / 40.0 });
        }
        host::add_change(&changes, Edit { id: 9, value: 0.5 });
        unsafe {
            assert_eq!((table.get_parameter_count)(changes.as_raw()), 2);
            let queue = (table.get_parameter_data)(changes.as_raw(), 0);
            let queue_table = &**(queue as *const *const ParamValueQueueVtbl);
            assert_eq!((queue_table.get_parameter_id)(queue), 7);
            let points = (queue_table.get_point_count)(queue);
            let (mut offset, mut value) = (-1, -1.0);
            (queue_table.get_point)(queue, points - 1, &mut offset, &mut value);
            // Too many moves in one block: the last one wins.
            assert_eq!((offset, value), (0, 39.0 / 40.0));
            assert!((table.get_parameter_data)(changes.as_raw(), 2).is_null());
        }
        host::clear_changes(&changes);
        assert_eq!(unsafe { (table.get_parameter_count)(changes.as_raw()) }, 0);
    }

    #[test]
    fn plugins_can_make_messages_through_the_host() {
        let host = host::new_host_application();
        let mut out: *mut c_void = std::ptr::null_mut();
        let result = unsafe { (host.table().create_instance)(host.as_raw(), &IID_MESSAGE, &IID_MESSAGE, &mut out) };
        assert_eq!(result, RESULT_OK);
        let message: Com<MessageVtbl> = unsafe { Com::from_raw(out) }.expect("a message");
        unsafe {
            // Handed over with exactly one reference, the plugin's.
            assert_eq!((message.table().unknown.add_ref)(message.as_raw()), 2);
            (message.table().unknown.release)(message.as_raw());
            (message.table().set_message_id)(message.as_raw(), c"init".as_ptr());
            assert_eq!(CStr::from_ptr((message.table().get_message_id)(message.as_raw())), c"init");
            let list = (message.table().get_attributes)(message.as_raw());
            let table = &**(list as *const *const AttributeListVtbl);
            assert_eq!((table.set_int)(list, c"rate".as_ptr(), 96_000), RESULT_OK);
            let mut rate = 0;
            assert_eq!((table.get_int)(list, c"rate".as_ptr(), &mut rate), RESULT_OK);
            assert_eq!(rate, 96_000);
            let text: Vec<u16> = "Größe".encode_utf16().chain([0]).collect();
            (table.set_string)(list, c"name".as_ptr(), text.as_ptr());
            let mut back = [0u16; 4];
            assert_eq!((table.get_string)(list, c"name".as_ptr(), back.as_mut_ptr(), 8), RESULT_OK);
            assert_eq!(String::from_utf16_lossy(&back[..3]), "Grö");
            assert_eq!(back[3], 0);
            let mut float = 0.0;
            assert_eq!((table.get_float)(list, c"rate".as_ptr(), &mut float), RESULT_FALSE);
        }
        let result = unsafe { (host.table().create_instance)(host.as_raw(), &IID_COMPONENT, &IID_COMPONENT, &mut out) };
        assert_ne!(result, RESULT_OK);
        assert!(out.is_null());
    }

    #[test]
    fn missing_plugins_fail_with_a_reason() {
        assert!(Plugin::load("Z:\\no such plugin.vst3", 48_000, 512).is_err());
        let folder = std::env::temp_dir().join("linemix-test-empty.vst3");
        std::fs::create_dir_all(&folder).unwrap();
        let reason = Plugin::load(&folder.to_string_lossy(), 48_000, 512).err().unwrap_or_default();
        assert!(reason.contains("bundle"), "{reason}");
        let _ = std::fs::remove_dir(&folder);
    }
}
