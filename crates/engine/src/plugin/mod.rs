//! Third-party plugins in effect chains.
//!
//! A plugin is somebody else's code with its own window, and it has rules
//! about threads: everything except the processing of audio must happen on
//! the thread that loaded it. So one thread here, the plugin thread, loads
//! and unloads plugins, owns their windows and reads and writes their
//! settings; the audio threads only ever ask a loaded plugin to process.
//!
//! The audio side is a [`PluginUnit`] in an effect chain. It asks the plugin
//! thread for its plugin and passes audio through untouched until the plugin
//! arrives, so a chain never waits for a plugin to load.
//!
//! Two formats are spoken: VST2 ([`vst2`]) and VST3 ([`vst3`]). Which one a
//! plugin is follows from its file: `.vst3` files and bundle folders are
//! VST3, everything else is taken for VST2. Past loading, the rest of this
//! module does not care which it is.

mod rate;
mod vst2;
mod vst3;

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, IDC_ARROW,
    LoadCursorW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostThreadMessageW,
    QS_ALLINPUT, RegisterClassW, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindow,
    TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_NULL, WNDCLASSW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU,
};
use windows::core::PCWSTR;

use crate::dsp::CHANNELS;
use crate::fx::{Effect, Processor};

/// A plugin's place in a chain, as saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginSpec {
    /// Unique among all plugins in the configuration. It ties the saved
    /// settings, the window and every running copy of this plugin together.
    pub instance: u64,
    /// The plugin's file.
    pub path: String,
    /// What to call it until it has loaded and said its own name.
    #[serde(default)]
    pub name: String,
    /// The plugin's settings as it reported them, in Base64; empty for the
    /// plugin's own defaults.
    #[serde(default)]
    pub state: String,
    /// Never loaded until the user allows it. A plugin is a program: one
    /// that came in a settings file from somebody else is not run just
    /// because the file was opened (see the application's `share`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    /// Run it at 48 kHz whatever the line's rate (see `rate`): for plugins
    /// made for that rate alone. The user's choice, never made for them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_48k: bool,
}

/// Whether the plugin at `path`, called `name`, is known to work at 48 kHz
/// only: a voice suppressor trained at that rate hears another one wrongly.
pub fn made_for_48k(path: &str, name: &str) -> bool {
    let known = |text: &str| {
        let text = text.to_ascii_lowercase();
        text.contains("rnnoise") || text.contains("noise suppression for voice")
    };
    known(path) || known(name)
}

/// The rate of the line plugin `instance` runs on, once it is running.
pub fn line_rate(instance: u64) -> Option<u32> {
    hub().line_rates.lock().get(&instance).copied()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginStatus {
    /// Being loaded right now.
    Loading,
    /// Loaded and processing.
    Ready { name: String, has_editor: bool },
    /// Could not be loaded; audio passes through untouched.
    Failed(String),
    /// Not loaded until the user allows it (`PluginSpec::blocked`); audio
    /// passes through untouched.
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginEvent {
    /// The plugin's settings were changed from its own window; save them.
    State { instance: u64, state: String },
    /// A plugin finished loading, failed to, or was unloaded.
    StatusChanged,
}

/// Most frames handed to a plugin in one call.
const BLOCK: usize = 2048;

/// The buffers a plugin processes in: one per channel it has.
struct Work {
    inputs: Vec<Vec<f32>>,
    outputs: Vec<Vec<f32>>,
    input_pointers: Vec<*const f32>,
    output_pointers: Vec<*mut f32>,
}

// The pointers point into the vectors next to them and travel with them.
unsafe impl Send for Work {}

/// What a plugin's calls back to its host leave for the plugin thread.
pub(crate) struct Notes {
    pub sample_rate: AtomicU32,
    pub block_size: AtomicU32,
    /// A setting was changed from the plugin's own window.
    pub changed: AtomicBool,
    /// The plugin asked for its window to be this size (width, height).
    pub wanted_size: AtomicU32,
}

/// Load a plugin's DLL.
fn load_library(path: &str) -> Result<HMODULE, String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // The altered search path lets a plugin find DLLs that sit next to it.
    unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH) }.map_err(|error| match error.code().0 as u32 {
        // ERROR_BAD_EXE_FORMAT: a 32-bit plugin.
        0x8007_00C1 => "this is a 32-bit plugin; only 64-bit ones can be loaded".to_owned(),
        _ => error.message(),
    })
}

/// Whether a plugin file is VST3: by its extension, which a bundle folder
/// has too.
fn is_vst3(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vst3"))
}

/// The name of a plugin format this host does not speak, if `path` is one.
fn foreign_format(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_string_lossy().to_ascii_lowercase();
    match extension.as_str() {
        "lv2" => Some("LV2"),
        "clap" => Some("CLAP"),
        "aaxplugin" => Some("AAX"),
        "component" => Some("Audio Unit"),
        "vst" => Some("macOS VST"),
        _ => None,
    }
}

/// A loaded plugin of either format. The methods follow the threading rules
/// of the formats: [`Plugin::process`] belongs to the audio thread, all the
/// others to the thread that loaded the plugin.
enum Plugin {
    Vst2(vst2::Plugin),
    // Boxed: it carries the per-block data for the audio thread with it.
    Vst3(Box<vst3::Plugin>),
}

impl Plugin {
    fn load(path: &str, sample_rate: u32, block_size: u32) -> Result<Self, String> {
        // Formats of other hosts, said as such rather than as a broken VST2.
        if let Some(format) = foreign_format(path) {
            return Err(format!("{format} plugins are not supported; use the VST2 (.dll) or VST3 (.vst3) version of it"));
        }
        if is_vst3(path) {
            vst3::Plugin::load(path, sample_rate, block_size).map(|plugin| Plugin::Vst3(Box::new(plugin)))
        } else {
            vst2::Plugin::load(path, sample_rate, block_size).map(Plugin::Vst2)
        }
    }

    fn notes(&self) -> &Notes {
        match self {
            Plugin::Vst2(plugin) => plugin.notes(),
            Plugin::Vst3(plugin) => plugin.notes(),
        }
    }

    fn inputs(&self) -> usize {
        match self {
            Plugin::Vst2(plugin) => plugin.inputs(),
            Plugin::Vst3(plugin) => plugin.inputs(),
        }
    }

    fn outputs(&self) -> usize {
        match self {
            Plugin::Vst2(plugin) => plugin.outputs(),
            Plugin::Vst3(plugin) => plugin.outputs(),
        }
    }

    fn latency(&self) -> usize {
        match self {
            Plugin::Vst2(plugin) => plugin.latency(),
            Plugin::Vst3(plugin) => plugin.latency(),
        }
    }

    fn has_editor(&self) -> bool {
        match self {
            Plugin::Vst2(plugin) => plugin.has_editor(),
            Plugin::Vst3(plugin) => plugin.has_editor(),
        }
    }

    fn name(&self) -> Option<String> {
        match self {
            Plugin::Vst2(plugin) => plugin.name(),
            Plugin::Vst3(plugin) => plugin.name(),
        }
    }

    fn state(&self) -> Vec<u8> {
        match self {
            Plugin::Vst2(plugin) => plugin.state(),
            Plugin::Vst3(plugin) => plugin.state(),
        }
    }

    fn set_state(&self, state: &[u8]) {
        match self {
            Plugin::Vst2(plugin) => plugin.set_state(state),
            Plugin::Vst3(plugin) => plugin.set_state(state),
        }
    }

    /// False when no output was made for this block.
    fn process(&self, inputs: &[*const f32], outputs: &[*mut f32], frames: usize) -> bool {
        match self {
            Plugin::Vst2(plugin) => {
                plugin.process(inputs, outputs, frames);
                true
            }
            Plugin::Vst3(plugin) => plugin.process(inputs, outputs, frames),
        }
    }

    /// Why the plugin was stopped on its own, once.
    fn take_failure(&self) -> Option<String> {
        match self {
            Plugin::Vst2(_) => None,
            Plugin::Vst3(plugin) => plugin.take_failure(),
        }
    }

    /// Whether the plugin's window is in ours after opening it. A VST2
    /// plugin does not say; it counts as there.
    fn editor_attached(&self) -> bool {
        match self {
            Plugin::Vst2(_) => true,
            Plugin::Vst3(plugin) => plugin.editor_attached(),
        }
    }

    fn open_editor(&self, parent: HWND) -> Option<(i32, i32)> {
        match self {
            Plugin::Vst2(plugin) => plugin.open_editor(parent),
            Plugin::Vst3(plugin) => plugin.open_editor(parent),
        }
    }

    fn editor_size(&self) -> Option<(i32, i32)> {
        match self {
            Plugin::Vst2(plugin) => plugin.editor_size(),
            Plugin::Vst3(plugin) => plugin.editor_size(),
        }
    }

    fn close_editor(&self) {
        match self {
            Plugin::Vst2(plugin) => plugin.close_editor(),
            Plugin::Vst3(plugin) => plugin.close_editor(),
        }
    }

    /// Give the plugin's window time to redraw. A VST3 window keeps itself
    /// going on the thread's messages.
    fn idle_editor(&self) {
        if let Plugin::Vst2(plugin) = self {
            plugin.idle_editor();
        }
    }

    /// Our window took the size the plugin asked for. A VST2 plugin needs
    /// no telling.
    fn editor_resized(&self, width: i32, height: i32) {
        if let Plugin::Vst3(plugin) = self {
            plugin.editor_resized(width, height);
        }
    }

    /// Act on a plugin's request to be restarted, keeping the audio thread
    /// out of it meanwhile.
    fn restart_if_asked(&self, work: &Mutex<Work>) {
        if let Plugin::Vst3(plugin) = self
            && plugin.wants_restart()
        {
            let _out_of_process = work.lock();
            plugin.restart();
        }
    }
}

/// A loaded plugin, shared by the plugin thread and one audio thread.
struct Live {
    plugin: Plugin,
    /// Held by the audio thread while it processes, and by the plugin
    /// thread while it unloads or restarts the plugin.
    work: Mutex<Work>,
}

impl Live {
    fn new(plugin: Plugin) -> Self {
        let mut work = Work {
            inputs: vec![vec![0.0; BLOCK]; plugin.inputs()],
            outputs: vec![vec![0.0; BLOCK]; plugin.outputs()],
            input_pointers: Vec::new(),
            output_pointers: Vec::new(),
        };
        work.input_pointers = work.inputs.iter().map(|buffer| buffer.as_ptr()).collect();
        work.output_pointers = work.outputs.iter_mut().map(|buffer| buffer.as_mut_ptr()).collect();
        Self { plugin, work: Mutex::new(work) }
    }

    /// Run interleaved stereo through the plugin in place, in blocks no
    /// longer than it was prepared for. Returns how many samples the plugin
    /// got wrong (not a number, or infinite) and were silenced.
    fn run(&self, stereo: &mut [f32]) -> usize {
        // Being unloaded or restarted right now: pass through.
        let Some(mut work) = self.work.try_lock() else { return 0 };
        let work = &mut *work;
        let (inputs, outputs) = (work.inputs.len(), work.outputs.len());
        let mut wrong = 0;
        if outputs == 0 {
            return 0;
        }
        for chunk in stereo.chunks_mut(BLOCK * CHANNELS) {
            let frames = chunk.len() / CHANNELS;
            for (index, frame) in chunk.chunks_exact(CHANNELS).enumerate() {
                match inputs {
                    0 => {}
                    // A mono plugin hears both sides mixed.
                    1 => work.inputs[0][index] = (frame[0] + frame[1]) * 0.5,
                    _ => {
                        work.inputs[0][index] = frame[0];
                        work.inputs[1][index] = frame[1];
                    }
                }
            }
            // No output for this block: the sound goes on as it came.
            if !self.plugin.process(&work.input_pointers, &work.output_pointers, frames) {
                continue;
            }
            for (index, frame) in chunk.chunks_exact_mut(CHANNELS).enumerate() {
                let left = work.outputs[0][index];
                let right = if outputs > 1 { work.outputs[1][index] } else { left };
                // Whatever a plugin does, it must not put a NaN on the line.
                for (sample, value) in frame.iter_mut().zip([left, right]) {
                    *sample = if value.is_finite() { value } else { 0.0 };
                    wrong += !value.is_finite() as usize;
                }
            }
        }
        wrong
    }
}

/// Where the plugin thread leaves a loaded plugin for an audio thread.
pub(crate) struct Cell {
    live: Mutex<Option<Arc<Live>>>,
    /// Changes whenever `live` does.
    generation: AtomicU64,
}

enum Request {
    Create { cell: Arc<Cell>, spec: PluginSpec, sample_rate: u32 },
    /// The saved settings changed from outside the plugin (a preset).
    State { instance: u64, state: String },
    Release { cell: Arc<Cell> },
    ShowEditor { instance: u64 },
}

type Listener = Box<dyn Fn(PluginEvent) + Send + Sync>;

struct Hub {
    requests: Sender<Request>,
    thread: AtomicU32,
    status: Mutex<HashMap<u64, PluginStatus>>,
    /// The rate of the line each plugin is on, for the window.
    line_rates: Mutex<HashMap<u64, u32>>,
    listener: Mutex<Option<Listener>>,
}

static HUB: OnceLock<Hub> = OnceLock::new();

fn hub() -> &'static Hub {
    HUB.get_or_init(|| {
        let (requests, inbox) = unbounded();
        let _ = std::thread::Builder::new().name("linemix-plugins".into()).spawn(move || PluginThread::default().run(inbox));
        Hub {
            requests,
            thread: AtomicU32::new(0),
            status: Mutex::new(HashMap::new()),
            line_rates: Mutex::new(HashMap::new()),
            listener: Mutex::new(None),
        }
    })
}

impl Hub {
    fn send(&self, request: Request) {
        let _ = self.requests.send(request);
        let thread = self.thread.load(Ordering::Acquire);
        if thread != 0 {
            // Wake the plugin thread out of its message wait.
            unsafe {
                let _ = PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn emit(&self, event: PluginEvent) {
        if let Some(listener) = &*self.listener.lock() {
            listener(event);
        }
    }
}

/// Be told when a plugin's settings change or a plugin loads or fails.
/// Called on the plugin thread; return quickly.
pub fn set_listener(listener: impl Fn(PluginEvent) + Send + Sync + 'static) {
    *hub().listener.lock() = Some(Box::new(listener));
}

/// How a plugin is doing; `None` while no running line uses it.
pub fn status(instance: u64) -> Option<PluginStatus> {
    hub().status.lock().get(&instance).cloned()
}

/// Open the plugin's own window, or bring it to the front.
pub fn show_editor(instance: u64) {
    hub().send(Request::ShowEditor { instance });
}

// ----------------------------------------------------------- Base64 ----

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn to_base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for position in 0..4 {
            if position <= chunk.len() {
                text.push(ALPHABET[(group >> (18 - 6 * position) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

fn from_base64(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut group, mut bits) = (0u32, 0u32);
    for symbol in text.bytes() {
        let Some(value) = ALPHABET.iter().position(|letter| *letter == symbol) else { continue };
        group = group << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((group >> bits) as u8);
        }
    }
    bytes
}

/// The saved state ([`PluginSpec::state`]) of a VST2 plugin whose settings
/// are the chunk it hands out itself, given that chunk in Base64 (the form
/// Equalizer APO keeps it in). `None` when the text holds no chunk.
pub fn state_from_vst2_chunk(base64: &str) -> Option<String> {
    let chunk = from_base64(base64.trim());
    if chunk.is_empty() {
        return None;
    }
    let mut state = b"chunk:".to_vec();
    state.extend_from_slice(&chunk);
    Some(to_base64(&state))
}

// ---------------------------------------------------- the plugin thread ----

struct Entry {
    cell: Arc<Cell>,
    instance: u64,
    live: Arc<Live>,
    name: String,
    editor: Option<HWND>,
}

#[derive(Default)]
struct PluginThread {
    entries: Vec<Entry>,
    /// The settings each plugin was last known to have, by instance.
    states: HashMap<u64, String>,
    /// Places whose plugin failed to load, with its instance, until they are
    /// released: their failure stays reported until then.
    failed: Vec<(Arc<Cell>, u64)>,
}

thread_local! {
    /// Plugin windows whose close button was pressed.
    static CLOSED: std::cell::RefCell<Vec<isize>> = const { std::cell::RefCell::new(Vec::new()) };
}

unsafe extern "system" fn window_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_CLOSE {
        // The plugin has to be told before its window goes; leave that to
        // the loop.
        CLOSED.with(|closed| closed.borrow_mut().push(window.0 as isize));
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

const WINDOW_CLASS: PCWSTR = windows::core::w!("OXO.LineMix.Plugin");
const WINDOW_STYLE: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE =
    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

impl PluginThread {
    fn run(mut self, inbox: Receiver<Request>) {
        hub().thread.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: GetModuleHandleW(None).map(Into::into).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: WINDOW_CLASS,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                log::warn!("plugin windows are unavailable: {}", windows::core::Error::from_thread());
            }
        }

        let mut last_sync = Instant::now();
        loop {
            // Sleep until a window message or a request arrives; with a
            // plugin window open, wake often enough to keep it animated.
            let editing = self.entries.iter().any(|entry| entry.editor.is_some());
            let timeout = if editing { 25 } else { 400 };
            unsafe {
                MsgWaitForMultipleObjectsEx(None, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            loop {
                match inbox.try_recv() {
                    Ok(request) => self.handle(request),
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    // The process is going away.
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                }
            }

            for window in CLOSED.with(|closed| std::mem::take(&mut *closed.borrow_mut())) {
                if let Some(entry) = self.entries.iter_mut().find(|entry| entry.editor.is_some_and(|w| w.0 as isize == window)) {
                    close_editor(entry);
                }
            }
            for entry in &self.entries {
                entry.live.plugin.restart_if_asked(&entry.live.work);
                if let Some(reason) = entry.live.plugin.take_failure() {
                    hub().status.lock().insert(entry.instance, PluginStatus::Failed(reason));
                    hub().emit(PluginEvent::StatusChanged);
                }
                let Some(window) = entry.editor else { continue };
                entry.live.plugin.idle_editor();
                // The plugin asked for a different window size.
                let wanted = entry.live.plugin.notes().wanted_size.swap(0, Ordering::AcqRel);
                if wanted != 0 {
                    let (width, height) = ((wanted >> 16) as i32, (wanted & 0xFFFF) as i32);
                    size_window(window, width, height);
                    entry.live.plugin.editor_resized(width, height);
                }
            }
            if last_sync.elapsed() >= Duration::from_millis(400) {
                last_sync = Instant::now();
                self.sync_states();
            }
        }
    }

    fn handle(&mut self, request: Request) {
        match request {
            Request::Create { cell, spec, sample_rate } => self.create(cell, spec, sample_rate),
            Request::State { instance, state } => {
                if self.states.get(&instance) == Some(&state) {
                    // Our own report coming back round.
                    return;
                }
                let bytes = from_base64(&state);
                for entry in self.entries.iter().filter(|entry| entry.instance == instance) {
                    entry.live.plugin.set_state(&bytes);
                }
                self.states.insert(instance, state);
            }
            Request::Release { cell } => {
                let instance = match self.entries.iter().position(|entry| Arc::ptr_eq(&entry.cell, &cell)) {
                    Some(index) => {
                        let mut entry = self.entries.swap_remove(index);
                        close_editor(&mut entry);
                        *entry.cell.live.lock() = None;
                        entry.cell.generation.fetch_add(1, Ordering::Release);
                        // Wait for the audio thread to be out of the plugin,
                        // then let go of it here, on its own thread.
                        drop(entry.live.work.lock());
                        let instance = entry.instance;
                        drop(entry);
                        instance
                    }
                    // It never loaded; its failure is still on show.
                    None => {
                        let Some(index) = self.failed.iter().position(|(failed, _)| Arc::ptr_eq(failed, &cell)) else { return };
                        self.failed.swap_remove(index).1
                    }
                };
                if !self.entries.iter().any(|entry| entry.instance == instance) && !self.failed.iter().any(|(_, failed)| *failed == instance) {
                    self.states.remove(&instance);
                    hub().status.lock().remove(&instance);
                    hub().emit(PluginEvent::StatusChanged);
                }
            }
            Request::ShowEditor { instance } => {
                // The first copy is the one with the window; the others
                // follow its settings.
                let Some(entry) = self.entries.iter_mut().find(|entry| entry.instance == instance) else {
                    log::warn!("no plugin {instance} to show a window for");
                    return;
                };
                match entry.editor {
                    Some(window) => unsafe {
                        let _ = ShowWindow(window, SW_SHOWNORMAL);
                        let _ = SetForegroundWindow(window);
                    },
                    None if entry.live.plugin.has_editor() => open_editor(entry),
                    None => {}
                }
            }
        }
    }

    fn create(&mut self, cell: Arc<Cell>, spec: PluginSpec, sample_rate: u32) {
        let instance = spec.instance;
        if spec.blocked {
            // Asked for all the same (it should not be): not loaded.
            hub().status.lock().insert(instance, PluginStatus::Blocked);
            hub().emit(PluginEvent::StatusChanged);
            return;
        }
        log::info!("loading plugin {}", spec.path);
        {
            let mut status = hub().status.lock();
            match status.get(&instance) {
                // Just allowed: it is loading now.
                Some(PluginStatus::Blocked) => {
                    status.insert(instance, PluginStatus::Loading);
                }
                Some(_) => {}
                None => {
                    status.insert(instance, PluginStatus::Loading);
                }
            }
        }
        hub().emit(PluginEvent::StatusChanged);
        let plugin = match Plugin::load(&spec.path, sample_rate, BLOCK as u32) {
            Ok(plugin) => plugin,
            Err(reason) => {
                log::warn!("plugin {}: {reason}", spec.path);
                hub().status.lock().insert(instance, PluginStatus::Failed(reason));
                hub().emit(PluginEvent::StatusChanged);
                self.failed.push((cell, instance));
                return;
            }
        };
        // A further copy of a plugin that is already running takes the
        // settings that one has right now; the first takes the saved ones.
        match self.entries.iter().find(|entry| entry.instance == instance) {
            Some(first) => plugin.set_state(&first.live.plugin.state()),
            None => {
                if !spec.state.is_empty() {
                    plugin.set_state(&from_base64(&spec.state));
                }
                self.states.insert(instance, spec.state.clone());
            }
        }

        let name = plugin.name().unwrap_or(spec.name);
        let has_editor = plugin.has_editor();
        let live = Arc::new(Live::new(plugin));
        *cell.live.lock() = Some(live.clone());
        cell.generation.fetch_add(1, Ordering::Release);
        hub().status.lock().insert(instance, PluginStatus::Ready { name: name.clone(), has_editor });
        log::info!("plugin {name} is running at {sample_rate} Hz");
        self.entries.push(Entry { cell, instance, live, name, editor: None });
        hub().emit(PluginEvent::StatusChanged);
    }

    /// Notice settings changed from a plugin's window: pass them to the
    /// other copies of the same plugin and report them for saving.
    fn sync_states(&mut self) {
        for index in 0..self.entries.len() {
            let entry = &self.entries[index];
            if !entry.live.plugin.notes().changed.swap(false, Ordering::AcqRel) {
                continue;
            }
            let bytes = entry.live.plugin.state();
            let state = to_base64(&bytes);
            let instance = entry.instance;
            if self.states.get(&instance) == Some(&state) {
                continue;
            }
            for (other_index, other) in self.entries.iter().enumerate() {
                if other_index != index && other.instance == instance {
                    other.live.plugin.set_state(&bytes);
                }
            }
            self.states.insert(instance, state.clone());
            hub().emit(PluginEvent::State { instance, state });
        }
    }
}

fn size_window(window: HWND, width: i32, height: i32) {
    let mut rect = RECT { left: 0, top: 0, right: width, bottom: height };
    unsafe {
        let _ = AdjustWindowRectEx(&mut rect, WINDOW_STYLE, false, WINDOW_EX_STYLE(0));
        let _ = SetWindowPos(window, None, 0, 0, rect.right - rect.left, rect.bottom - rect.top, SWP_NOMOVE | SWP_NOZORDER);
    }
}

fn open_editor(entry: &mut Entry) {
    let title: Vec<u16> = entry.name.encode_utf16().chain(std::iter::once(0)).collect();
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS,
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            480,
            320,
            None,
            None,
            GetModuleHandleW(None).ok().map(Into::into),
            None,
        )
    };
    let window = match window {
        Ok(window) => window,
        Err(error) => {
            log::warn!("could not open a window for {}: {error}", entry.name);
            return;
        }
    };
    let size = entry.live.plugin.open_editor(window).or_else(|| entry.live.plugin.editor_size());
    if !entry.live.plugin.editor_attached() {
        // Nothing to show: no empty window is left behind, and the next
        // request tries again.
        unsafe {
            let _ = DestroyWindow(window);
        }
        return;
    }
    if let Some((width, height)) = size {
        size_window(window, width, height);
    }
    unsafe {
        let _ = ShowWindow(window, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(window);
    }
    entry.editor = Some(window);
}

fn close_editor(entry: &mut Entry) {
    if let Some(window) = entry.editor.take() {
        entry.live.plugin.close_editor();
        unsafe {
            let _ = DestroyWindow(window);
        }
    }
}

// ------------------------------------------------------- the audio side ----

/// A plugin's place in a running chain.
pub(crate) struct PluginUnit {
    sample_rate: u32,
    /// Between the line and a plugin run at 48 kHz (`PluginSpec::at_48k`).
    bridge: Option<rate::RateBridge>,
    at_48k: bool,
    cell: Arc<Cell>,
    seen: u64,
    live: Option<Arc<Live>>,
    /// What has been asked of the plugin thread so far.
    instance: u64,
    path: String,
    state: String,
    blocked: bool,
}

impl PluginUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            bridge: None,
            at_48k: false,
            cell: Arc::new(Cell { live: Mutex::new(None), generation: AtomicU64::new(0) }),
            seen: 0,
            live: None,
            instance: 0,
            path: String::new(),
            state: String::new(),
            blocked: false,
        }
    }

    fn release(&mut self) {
        // Let go of the plugin before asking for it to be unloaded, so that
        // it is the plugin thread that holds it last.
        self.live = None;
        if !self.path.is_empty() {
            hub().send(Request::Release { cell: self.cell.clone() });
        }
    }
}

impl Processor for PluginUnit {
    fn apply(&mut self, effect: &Effect) {
        let Effect::Plugin(spec) = effect else { return };
        hub().line_rates.lock().insert(spec.instance, self.sample_rate);
        if spec.instance != self.instance || spec.path != self.path || spec.blocked != self.blocked || spec.at_48k != self.at_48k {
            self.release();
            // At 48 kHz only if the line is not there already.
            self.at_48k = spec.at_48k;
            self.bridge = (spec.at_48k && self.sample_rate != rate::PLUGIN_RATE).then(|| rate::RateBridge::new(self.sample_rate));
            let plugin_rate = if self.bridge.is_some() { rate::PLUGIN_RATE } else { self.sample_rate };
            self.cell = Arc::new(Cell { live: Mutex::new(None), generation: AtomicU64::new(0) });
            self.seen = 0;
            self.instance = spec.instance;
            self.path.clone_from(&spec.path);
            self.state.clone_from(&spec.state);
            self.blocked = spec.blocked;
            if spec.blocked {
                // Not even asked for: its file is never opened.
                hub().status.lock().insert(spec.instance, PluginStatus::Blocked);
                hub().emit(PluginEvent::StatusChanged);
            } else if !spec.path.is_empty() {
                log::info!("asking for plugin {}", spec.path);
                hub().send(Request::Create { cell: self.cell.clone(), spec: spec.clone(), sample_rate: plugin_rate });
            }
        } else if spec.state != self.state {
            self.state.clone_from(&spec.state);
            hub().send(Request::State { instance: spec.instance, state: spec.state.clone() });
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let generation = self.cell.generation.load(Ordering::Acquire);
        if generation != self.seen
            && let Some(live) = self.cell.live.try_lock()
        {
            self.live = live.clone();
            self.seen = generation;
        }
        let Some(live) = &self.live else { return };
        match &mut self.bridge {
            Some(bridge) => bridge.run(stereo, |middle| {
                live.run(middle);
            }),
            None => {
                live.run(stereo);
            }
        }
    }

    fn clear(&mut self) {}

    fn latency(&self) -> usize {
        let plugin = self.live.as_ref().map_or(0, |live| live.plugin.latency());
        match &self.bridge {
            // The plugin's own, counted at the line's rate, and the bridge's.
            Some(bridge) => plugin * self.sample_rate as usize / rate::PLUGIN_RATE as usize + bridge.latency(),
            None => plugin,
        }
    }
}

impl Drop for PluginUnit {
    fn drop(&mut self) {
        self.release();
    }
}

// ----------------------------------------------------- outside a chain ----

/// A plugin loaded outside any chain, for tools that check plugins offline.
///
/// It is loaded and run by the same code as a plugin in a chain, but the
/// calling thread plays both the plugin thread and the audio thread, so it
/// stays on the thread that made it.
pub struct Standalone {
    live: Live,
    _one_thread: std::marker::PhantomData<*const ()>,
}

impl Standalone {
    /// Load a plugin file, VST2 or VST3, to run at `sample_rate`.
    pub fn load(path: &str, sample_rate: u32) -> Result<Self, String> {
        let plugin = Plugin::load(path, sample_rate, BLOCK as u32)?;
        Ok(Self { live: Live::new(plugin), _one_thread: std::marker::PhantomData })
    }

    pub fn name(&self) -> Option<String> {
        self.live.plugin.name()
    }

    pub fn format(&self) -> &'static str {
        match self.live.plugin {
            Plugin::Vst2(_) => "VST2",
            Plugin::Vst3(_) => "VST3",
        }
    }

    /// Channels of the plugin's main input and output.
    pub fn channels(&self) -> (usize, usize) {
        (self.live.plugin.inputs(), self.live.plugin.outputs())
    }

    /// What the plugin's VST3 edit controller is; `None` for VST2.
    pub fn controller(&self) -> Option<&'static str> {
        match &self.live.plugin {
            Plugin::Vst2(_) => None,
            Plugin::Vst3(plugin) => Some(plugin.controller_kind()),
        }
    }

    /// Parameters the plugin shows a host; `None` for VST2, where we do not
    /// ask.
    pub fn parameter_count(&self) -> Option<usize> {
        match &self.live.plugin {
            Plugin::Vst2(_) => None,
            Plugin::Vst3(plugin) => Some(plugin.parameter_count()),
        }
    }

    /// Delay the plugin adds, in frames.
    pub fn latency(&self) -> usize {
        self.live.plugin.latency()
    }

    pub fn has_editor(&self) -> bool {
        self.live.plugin.has_editor()
    }

    /// Process interleaved stereo in place, as a chain would. Returns how
    /// many samples the plugin got wrong (not finite) and were silenced.
    pub fn process(&self, stereo: &mut [f32]) -> usize {
        self.live.plugin.restart_if_asked(&self.live.work);
        self.live.run(stereo)
    }

    /// The plugin's settings, as they are saved.
    pub fn state(&self) -> String {
        to_base64(&self.live.plugin.state())
    }

    pub fn set_state(&self, state: &str) {
        self.live.plugin.set_state(&from_base64(state));
    }

    /// Whether the plugin reported a change of its settings since the last
    /// time this was asked.
    pub fn take_changed(&self) -> bool {
        self.live.plugin.notes().changed.swap(false, Ordering::AcqRel)
    }

    /// Parameter number `index`: its name and where it stands (0 to 1).
    /// VST3 only.
    pub fn parameter(&self, index: usize) -> Option<(String, f64)> {
        match &self.live.plugin {
            Plugin::Vst2(_) => None,
            Plugin::Vst3(plugin) => plugin.parameter(index),
        }
    }

    /// Move parameter number `index` to `value` (0 to 1) the way the
    /// plugin's own window would. VST3 only; false if there is no such
    /// parameter or the value is not a number (others are held to 0 to 1).
    pub fn edit_parameter(&self, index: usize, value: f64) -> bool {
        match &self.live.plugin {
            Plugin::Vst2(_) => false,
            Plugin::Vst3(plugin) => plugin.edit_parameter(index, value),
        }
    }

    /// Put the plugin's window inside `parent` (an HWND). Returns the size
    /// it takes.
    pub fn open_editor(&self, parent: isize) -> Option<(i32, i32)> {
        let plugin = &self.live.plugin;
        plugin.open_editor(HWND(parent as *mut _)).or_else(|| plugin.editor_size())
    }

    pub fn close_editor(&self) {
        self.live.plugin.close_editor();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_goes_there_and_back() {
        for length in 0..40usize {
            let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(from_base64(&to_base64(&bytes)), bytes);
        }
        assert_eq!(to_base64(b"Man"), "TWFu");
        assert_eq!(to_base64(b"Ma"), "TWE=");
        assert_eq!(to_base64(b"M"), "TQ==");
        assert_eq!(from_base64("TWE=\r\n"), b"Ma");
    }

    #[test]
    fn the_format_follows_the_file() {
        assert!(is_vst3("C:\\Plugins\\Reverb.vst3"));
        assert!(is_vst3("C:\\Plugins\\Reverb.VST3"));
        assert!(!is_vst3("C:\\Plugins\\Reverb.dll"));
        assert!(!is_vst3("C:\\Plugins.vst3\\Reverb"));
    }

    #[test]
    fn a_plugin_of_another_format_is_named_for_what_it_is() {
        assert_eq!(foreign_format("C:\\Program Files\\Common Files\\rnnoise_stereo.lv2"), Some("LV2"));
        assert_eq!(foreign_format("C:\\Plugins\\Reverb.CLAP"), Some("CLAP"));
        assert_eq!(foreign_format("C:\\Plugins\\Reverb.dll"), None);
        assert_eq!(foreign_format("C:\\Plugins\\Reverb.vst3"), None);
    }

    #[test]
    fn a_failed_plugin_that_no_line_uses_any_more_stops_being_reported() {
        use crate::fx::{ChainShared, ChainSpec, ChainState, Slot};
        let shared = ChainShared::new();
        let spec = PluginSpec { instance: 8, path: "Z:\no such plugin either.dll".into(), name: "Missing".into(), state: String::new(), blocked: false, at_48k: false };
        shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Plugin(spec), key_id: 0, key: None, key_mode: Default::default() }]));
        let state = {
            let mut state = ChainState::new(48000);
            state.prepare(&shared);
            state
        };
        // Up to ten seconds: the host is a process of its own, slow to
        // start while the computer is busy (building, say).
        let wait_for = |done: &dyn Fn() -> bool| {
            for _ in 0..500 {
                if done() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(&|| matches!(status(8), Some(PluginStatus::Failed(_))));
        assert!(matches!(status(8), Some(PluginStatus::Failed(_))), "{:?}", status(8));
        // The line goes away; so does the report.
        drop(state);
        wait_for(&|| status(8).is_none());
        assert_eq!(status(8), None);
    }

    #[test]
    fn a_chain_with_a_missing_plugin_passes_audio_through() {
        use crate::fx::{ChainShared, ChainSpec, ChainState, Slot};
        let shared = ChainShared::new();
        let spec = PluginSpec { instance: 7, path: "Z:\\no such plugin.dll".into(), name: "Missing".into(), state: String::new(), blocked: false, at_48k: false };
        shared.set(&ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Plugin(spec), key_id: 0, key: None, key_mode: Default::default() }]));
        let mut state = ChainState::new(48000);
        state.prepare(&shared);
        let original: Vec<f32> = (0..960).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        // Give the plugin thread time to try and fail.
        for _ in 0..100 {
            if status(7).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for _ in 0..100 {
            if status(7) != Some(PluginStatus::Loading) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(status(7), Some(PluginStatus::Failed(_))), "{:?}", status(7));
        let mut audio = original.clone();
        state.process(&shared, &mut audio);
        assert_eq!(audio, original);
    }
}
