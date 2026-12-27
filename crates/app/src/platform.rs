//! The background side of the application: a hidden window on its own thread
//! that owns the tray icon and listens for global hotkeys.
//!
//! Hotkeys are read with Raw Input rather than `RegisterHotKey` or a
//! low-level hook. That way keys are *observed*, not swallowed (the game or
//! app in front still receives them), key releases are seen (needed for
//! push-to-talk), and no code of ours sits in the system's input path. Only
//! keys the user gives to LineMix alone are swallowed, by hooks that exist
//! just while such a key does (see `intercept`). While the keyboard hook is
//! in, keys come from it instead of Raw Input: swallowed ones as
//! `MSG_INTERCEPTED`, the others as `MSG_OBSERVED`, and they go the same way
//! as keys from Raw Input.
//!
//! Raw Input reports keys that other programs inject (mouse and keyboard
//! software sending F13–F24 or media keys) like any other, from no device:
//! they are hotkeys like the rest. Only what LineMix injects is ignored.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use linemix_engine::Id;
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE,
    RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DispatchMessageW, FindWindowW, GetCursorPos, GetMessageTime, GetMessageW, GetSystemMetrics, HICON, ICON_BIG, ICON_SMALL, ICONINFO,
    IsIconic, IsWindowVisible, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SM_CXICON, SM_CXSMICON, SMTO_ABORTIFHUNG,
    SW_RESTORE, SW_SHOW, SendMessageTimeoutW, SetForegroundWindow, SetTimer, ShowWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROY, WM_INPUT,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETICON, WM_TIMER, WM_WTSSESSION_CHANGE,
    WNDCLASSEXW, WTS_SESSION_UNLOCK,
};
use windows::core::{PCWSTR, w};

use crate::core::Core;
use crate::hotkeys::{self, OURS};
use crate::i18n;
use crate::intercept::{self, Hook, MSG_INTERCEPTED, MSG_OBSERVED};
use crate::keys::{Combo, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2, is_modifier, physical};
use crate::logo;

/// Wake-up flags set from engine threads and read by the window.
#[derive(Default)]
pub struct Signals {
    /// The list of audio devices needs to be read again.
    pub devices_dirty: AtomicBool,
    /// The window's context, once the window exists.
    pub ctx: OnceLock<egui::Context>,
    /// Counts changes made outside the windows (engine, tray, hotkeys). The
    /// main window compares it with what it last saw and then repaints the
    /// other windows too: they may show what changed.
    pub changes: AtomicU64,
}

impl Signals {
    /// Something changed outside the windows: have the main window draw a
    /// frame, and through it every window that may show the change. Always
    /// the main window: a plain repaint request from another thread would
    /// go to whichever window happened to be drawing.
    pub fn repaint(&self) {
        self.changes.fetch_add(1, Ordering::AcqRel);
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

/// Writes down a key kept to LineMix that acted so long after it was pressed
/// or let go of that it was heard: the start of a word is lost by then.
struct LateKey {
    down: bool,
    /// How long the key waited to be looked at, and since when it is.
    waited: std::time::Duration,
    since: std::time::Instant,
}

impl LateKey {
    const HEARD: std::time::Duration = std::time::Duration::from_millis(50);

    /// For the message being handled, which was sent as the key moved.
    fn watch(down: bool) -> Self {
        let waited = unsafe { GetTickCount().wrapping_sub(GetMessageTime() as u32) };
        Self { down, waited: std::time::Duration::from_millis(waited.into()), since: std::time::Instant::now() }
    }
}

impl Drop for LateKey {
    fn drop(&mut self) {
        let acting = self.since.elapsed();
        if self.waited + acting > Self::HEARD {
            let what = if self.down { "pressed" } else { "let go of" };
            log::warn!("a key {what} acted late: {} ms on its way, {} ms acting", self.waited.as_millis(), acting.as_millis());
        }
    }
}

/// State reachable from every thread.
pub struct Shared {
    pub core: Mutex<Core>,
    /// Set when the user really wants to exit (as opposed to closing the
    /// window to the tray).
    pub quit: AtomicBool,
    /// Quit with the cables kept in Windows: no window, no tray icon, no
    /// keys, until the program is started again (see `Core::rest`).
    pub resting: AtomicBool,
    /// Quitting for good, the cables too, whatever the settings say: for the
    /// installer, which cannot replace a program that runs.
    pub leaving: AtomicBool,
    pub signals: Arc<Signals>,
    /// The hidden helper window, once it exists.
    helper: AtomicIsize,
    /// The main application window.
    pub main_window: AtomicIsize,
    /// The accent colour the icons are drawn with, as 0xRRGGBB.
    accent: std::sync::atomic::AtomicU32,
    /// Settings files the program was asked to open while it was running
    /// (one double-clicked in Explorer, say), for the window to take.
    opened: Mutex<Vec<std::path::PathBuf>>,
}

impl Shared {
    pub fn new(core: Core, signals: Arc<Signals>) -> Self {
        Self {
            core: Mutex::new(core),
            quit: AtomicBool::new(false),
            resting: AtomicBool::new(false),
            leaving: AtomicBool::new(false),
            signals,
            helper: AtomicIsize::new(0),
            main_window: AtomicIsize::new(0),
            accent: std::sync::atomic::AtomicU32::new(0x76767E),
            opened: Mutex::new(Vec::new()),
        }
    }

    /// The next file the program was asked to open, if any.
    pub fn take_opened(&self) -> Option<std::path::PathBuf> {
        let mut opened = self.opened.lock();
        (!opened.is_empty()).then(|| opened.remove(0))
    }

    fn post(&self, message: u32) {
        let hwnd = self.helper.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), message, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// The accent colour the icons are drawn with.
    pub fn accent(&self) -> [u8; 3] {
        let packed = self.accent.load(Ordering::Acquire);
        [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8]
    }

    /// Change the accent colour; the tray icon is redrawn in it.
    pub fn set_accent(&self, accent: [u8; 3]) {
        let packed = (accent[0] as u32) << 16 | (accent[1] as u32) << 8 | accent[2] as u32;
        if self.accent.swap(packed, Ordering::AcqRel) != packed {
            self.post(MSG_ICON);
        }
    }

    /// Tell the listener that hotkeys were added, removed or are being recorded.
    pub fn hotkeys_changed(&self) {
        self.post(MSG_REBIND);
    }

    /// Quit with the cables kept: the core has stopped its lines (`rest`);
    /// the tray icon and the keys go too.
    pub fn rest(&self) {
        self.quit.store(false, Ordering::Release);
        self.resting.store(true, Ordering::Release);
        crate::register_restart(true);
        self.post(MSG_REST);
    }

    /// Stop the background thread.
    pub fn shutdown(&self) {
        self.post(MSG_SHUTDOWN);
    }

    fn repaint(&self) {
        self.signals.repaint();
    }

    /// Bring the main window back from the tray, or the whole program back
    /// after it was quit with its cables kept.
    pub fn show_main_window(&self) {
        if self.resting.swap(false, Ordering::AcqRel) {
            self.core.lock().wake();
            crate::register_restart(false);
            self.post(MSG_WAKE);
        }
        if let Some(ctx) = self.signals.ctx.get() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        // Also do it directly: a hidden window may not be processing commands.
        let hwnd = self.main_window.load(Ordering::Acquire);
        if hwnd != 0 {
            let hwnd = HWND(hwnd as *mut _);
            unsafe {
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    /// Quit for good, the cables too (an update is about to be put in).
    pub fn leave(&self) {
        self.leaving.store(true, Ordering::Release);
        self.resting.store(false, Ordering::Release);
        self.request_quit();
    }

    fn request_quit(&self) {
        self.quit.store(true, Ordering::Release);
        if let Some(ctx) = self.signals.ctx.get() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        // A hidden window may not be processing commands; closing it through
        // the system reaches it regardless.
        let hwnd = self.main_window.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), 0x0010 /* WM_CLOSE */, WPARAM(0), LPARAM(0));
            }
        }
    }
}

const HELPER_CLASS: PCWSTR = w!("OXO.LineMix.Helper");

/// The message the installer sends a running LineMix to have it quit for
/// good, the cables too, so that its files can be replaced. Registered by
/// name: the installer knows only the name.
fn leave_message() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("OXO.LineMix.Leave")) })
}
/// What is answered to it (`LEAVING` in the installer's `install.rs`). A
/// LineMix from before the message existed answers nothing, and by that
/// the installer knows not to wait for it to go.
const LEAVING: isize = 1;
const MSG_TRAY: u32 = WM_APP + 1;
const MSG_SHOW: u32 = WM_APP + 2;
const MSG_REBIND: u32 = WM_APP + 3;
const MSG_SHUTDOWN: u32 = WM_APP + 4;
const MSG_ICON: u32 = WM_APP + 5;
/// Quit with the cables kept, and started again: the tray icon and the keys
/// go and come back (`intercept` uses `WM_APP + 6` and `+ 7`).
const MSG_REST: u32 = WM_APP + 9;
const MSG_WAKE: u32 = WM_APP + 10;
/// Another copy, just started, asks whether this one is on its way out:
/// answered with `GOING`. (One from before the message answers 0, as one
/// that stays does.)
const MSG_GOING: u32 = WM_APP + 11;
const GOING: isize = 1;
const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;
/// Tray menu items from here up choose a profile, by its place in the list.
const MENU_PROFILE: usize = 100;
const TRAY_ID: u32 = 1;
/// The helper window's timer for what has to be looked at now and again
/// (`Core::look_around`), and how often it goes off, in milliseconds.
const LOOK_TIMER: usize = 1;
const LOOK_EVERY: u32 = 2000;

/// What Windows hands over with `WM_COPYDATA`.
#[repr(C)]
struct CopyData {
    kind: usize,
    size: u32,
    data: *const std::ffi::c_void,
}

const WM_COPYDATA: u32 = 0x004A;
/// Marks a `WM_COPYDATA` that carries the path of a settings file to open.
const COPY_OPEN_FILE: usize = 0x4C4D_5846;
/// Longest path taken that way, in UTF-16 units.
const LONGEST_PATH: usize = 32_768;

/// Ask an already running instance to show its window and, with `file`, to
/// open that settings file. Returns false if there is none, or if it is on
/// its way out: what it is asked for then would be lost with it. Also if it
/// does not say whether it is, being too busy for an answer: ask it again.
pub fn activate_running_instance(file: Option<&std::path::Path>) -> bool {
    unsafe {
        match FindWindowW(HELPER_CLASS, PCWSTR::null()) {
            Ok(hwnd) if !hwnd.is_invalid() => {
                let mut answer = 0usize;
                let answered = SendMessageTimeoutW(hwnd, MSG_GOING, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, Some(&mut answer)).0 != 0;
                if !answered || answer as isize == GOING {
                    return false;
                }
                if let Some(file) = file {
                    use std::os::windows::ffi::OsStrExt;
                    let path: Vec<u16> = file.as_os_str().encode_wide().collect();
                    let message = CopyData { kind: COPY_OPEN_FILE, size: (path.len() * 2) as u32, data: path.as_ptr() as *const _ };
                    // Sent, not posted: the path has to be read before this
                    // process is gone.
                    SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&message as *const CopyData as isize), SMTO_ABORTIFHUNG, 3000, None);
                }
                PostMessageW(Some(hwnd), MSG_SHOW, WPARAM(0), LPARAM(0)).is_ok()
            }
            _ => false,
        }
    }
}

/// The path a `WM_COPYDATA` carries, if it is one of ours and makes sense.
unsafe fn copied_path(lparam: LPARAM) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let message = unsafe { (lparam.0 as *const CopyData).as_ref() }?;
    let units = message.size as usize / 2;
    if message.kind != COPY_OPEN_FILE || message.data.is_null() || units == 0 || units > LONGEST_PATH || !message.size.is_multiple_of(2) {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(message.data as *const u16, units) };
    Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(text)))
}

struct Listener {
    shared: Arc<Shared>,
    hwnd: HWND,
    icon: HICON,
    /// The icons this listener has given the main window (large, small),
    /// so that they can be freed when replaced.
    window_icons: [HICON; 2],
    /// Main keys currently down, to ignore keyboard auto-repeat, and so that
    /// a key reported twice (by the hook and by Raw Input, for the moment
    /// both are on when one takes over from the other) counts once.
    down: HashSet<u16>,
    keyboard_registered: bool,
    mouse_registered: bool,
    /// The hooks that keep keys to LineMix, while any key asks for that.
    hook: Option<Hook>,
    /// Whether the hooks cover the keyboard and the mouse buttons: those are
    /// then not read through Raw Input.
    hooked: (bool, bool),
    /// Broadcast by Explorer when the taskbar is (re)created.
    taskbar_created: u32,
    /// The microphones that hang and were told of (see `tell_of_silent`).
    told_silent: HashSet<Id>,
}

thread_local! {
    static LISTENER: RefCell<Option<Listener>> = const { RefCell::new(None) };
}

/// Start the background thread.
pub fn spawn(shared: Arc<Shared>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("linemix-platform".into())
        .spawn(move || unsafe { run(shared) })
        .expect("spawn platform thread")
}

unsafe fn run(shared: Arc<Shared>) {
    unsafe {
        let instance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: HELPER_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        // A real (never shown) top-level window: message-only windows do not
        // receive the "taskbar created" broadcast.
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HELPER_CLASS,
            w!("OXO LineMix"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            log::error!("could not create the helper window; tray and hotkeys are unavailable");
            return;
        };

        let mut listener = Listener {
            shared: shared.clone(),
            hwnd,
            icon: make_icon(32, shared.accent()),
            window_icons: [HICON::default(); 2],
            down: HashSet::new(),
            keyboard_registered: false,
            mouse_registered: false,
            hook: None,
            hooked: (false, false),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            told_silent: HashSet::new(),
        };
        // Not when started as quit with the cables kept (see `main`).
        if !listener.shared.resting.load(Ordering::Acquire) {
            listener.add_tray_icon();
        }
        listener.update_interception();
        // To put the hooks back after the session was locked.
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        // What is looked at now and again is looked at from here: this
        // thread runs whether the main window draws or not. Looked at as
        // the window drew, it was not looked at in the tray, and the last
        // minutes of an output at 192 kHz stayed in a ring made for 48 kHz,
        // a quarter of them.
        if SetTimer(Some(hwnd), LOOK_TIMER, LOOK_EVERY, None) == 0 {
            log::warn!("no timer for the helper window: MIDI keyboards plugged in later are not found");
        }
        LISTENER.with(|slot| *slot.borrow_mut() = Some(listener));
        shared.helper.store(hwnd.0 as isize, Ordering::Release);
        let helper = hwnd.0 as isize;
        shared.core.lock().tell_keys_to(move || {
            let _ = PostMessageW(Some(HWND(helper as *mut _)), MSG_REBIND, WPARAM(0), LPARAM(0));
        });

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        shared.helper.store(0, Ordering::Release);
        let _ = WTSUnRegisterSessionNotification(hwnd);
        // Dropping the listener also takes the hooks out.
        if let Some(listener) = LISTENER.with(|slot| slot.borrow_mut().take()) {
            listener.remove_tray_icon();
            let _ = DestroyIcon(listener.icon);
            for icon in listener.window_icons {
                if !icon.is_invalid() {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Before the listener, which may be in the middle of something else.
    if message == MSG_GOING {
        return LRESULT(if crate::ending() { GOING } else { 0 });
    }
    let handled = LISTENER.with(|slot| {
        // `try_borrow_mut`: showing the tray menu runs a nested message loop
        // that re-enters this procedure.
        let Ok(mut guard) = slot.try_borrow_mut() else { return false };
        let Some(listener) = guard.as_mut() else { return false };
        match message {
            WM_INPUT => {
                unsafe { listener.raw_input(HRAWINPUT(lparam.0 as *mut _)) };
                // Must still reach DefWindowProc so the system can clean up.
                false
            }
            MSG_ICON => {
                listener.refresh_icon();
                true
            }
            other if other == leave_message() && other != 0 => {
                // The installer asks: it cannot replace a program that runs.
                listener.shared.leave();
                true
            }
            MSG_REST => {
                listener.remove_tray_icon();
                listener.down.clear();
                listener.update_interception();
                true
            }
            MSG_WAKE => {
                listener.add_tray_icon();
                listener.update_interception();
                true
            }
            MSG_TRAY => {
                match lparam.0 as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => listener.shared.show_main_window(),
                    WM_RBUTTONUP => {
                        let shared = listener.shared.clone();
                        let owner = listener.hwnd;
                        // Release the borrow: the menu pumps messages.
                        drop(guard);
                        unsafe { tray_menu(&shared, owner) };
                    }
                    _ => {}
                }
                true
            }
            MSG_SHOW => {
                listener.shared.show_main_window();
                true
            }
            WM_COPYDATA => {
                // Another copy of the program was started with a file: it
                // is opened here. Nothing is taken from it until the user
                // says so in the window that shows what it holds.
                // A few at a time, and only files on this computer's drives:
                // any program can send this message.
                if let Some(path) = unsafe { copied_path(lparam) }
                    && crate::share::is_local_path(&path.to_string_lossy())
                    && listener.shared.opened.lock().len() < 8
                {
                    listener.shared.opened.lock().push(path);
                    listener.shared.show_main_window();
                    listener.shared.repaint();
                }
                true
            }
            MSG_REBIND => {
                listener.update_interception();
                true
            }
            WM_TIMER if wparam.0 == LOOK_TIMER => {
                // Not while quit with the cables kept: nothing runs then.
                if !listener.shared.resting.load(Ordering::Acquire) {
                    listener.shared.core.lock().look_around();
                    listener.tell_of_silent();
                }
                true
            }
            MSG_INTERCEPTED => {
                let combo = Combo::unpack(wparam.0);
                let _late = LateKey::watch(lparam.0 == 1);
                if lparam.0 == 1 {
                    if combo.alt || combo.win {
                        intercept::mask_modifier();
                    }
                    listener.press(combo);
                } else {
                    listener.release(combo.key);
                }
                true
            }
            MSG_OBSERVED => {
                let combo = Combo::unpack(wparam.0);
                listener.key_event(combo.key, combo.numpad, lparam.0 == 1);
                true
            }
            WM_POWERBROADCAST if matches!(wparam.0 as u32, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => {
                listener.reinstall_hooks();
                // DefWindowProc gives the answer Windows expects.
                false
            }
            WM_WTSSESSION_CHANGE if wparam.0 as u32 == WTS_SESSION_UNLOCK => {
                listener.reinstall_hooks();
                false
            }
            MSG_SHUTDOWN | WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                true
            }
            other if other == listener.taskbar_created && other != 0 => {
                // Explorer restarted; our icon is gone and has to be re-added
                // (unless the program was quit with its cables kept).
                if !listener.shared.resting.load(Ordering::Acquire) {
                    listener.add_tray_icon();
                }
                true
            }
            _ => false,
        }
    });
    if handled {
        LRESULT(if message == leave_message() { LEAVING } else { 0 })
    } else {
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

unsafe fn tray_menu(shared: &Arc<Shared>, owner: HWND) {
    let (strings, profiles, active) = {
        let core = shared.core.lock();
        let profiles: Vec<(Id, String)> = core.config.profiles.iter().map(|p| (p.id, p.name.clone())).collect();
        (i18n::strings(core.config.settings.language), profiles, core.config.active_profile)
    };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let open = crate::wide(strings.tray_open);
        let quit = crate::wide(strings.tray_quit);
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, PCWSTR(open.as_ptr()));
        // The profiles, the live one checked, once there is more than one
        // to choose from. Destroying the menu destroys this one with it.
        let title = profiles.iter().find(|(id, _)| *id == active).map(|(_, name)| format!("{}: {name}", strings.profile));
        if profiles.len() > 1
            && let Some(title) = title
            && let Ok(submenu) = CreatePopupMenu()
        {
            for (index, (id, name)) in profiles.iter().enumerate() {
                let flags = if *id == active { MF_STRING | MF_CHECKED } else { MF_STRING };
                let name = crate::wide(name);
                let _ = AppendMenuW(submenu, flags, MENU_PROFILE + index, PCWSTR(name.as_ptr()));
            }
            let title = crate::wide(&title);
            let _ = AppendMenuW(menu, MF_POPUP, submenu.0 as usize, PCWSTR(title.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, PCWSTR(quit.as_ptr()));

        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(owner);
        let choice = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            cursor.x,
            cursor.y,
            None,
            owner,
            None,
        );
        // Also required: without it the menu may not open on the next click.
        let _ = PostMessageW(Some(owner), 0 /* WM_NULL */, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match choice.0 as usize {
            MENU_OPEN => shared.show_main_window(),
            MENU_QUIT => shared.request_quit(),
            item if item >= MENU_PROFILE => {
                if let Some((id, _)) = profiles.get(item - MENU_PROFILE)
                    && shared.core.lock().switch_profile(*id)
                {
                    shared.hotkeys_changed();
                    shared.repaint();
                }
            }
            _ => {}
        }
    }
}

/// Write `text` into a field of fixed length that ends with a zero; what
/// does not fit is left out, never half a letter.
fn put(field: &mut [u16], text: &str) {
    field.fill(0);
    let room = field.len().saturating_sub(1);
    let mut at = 0;
    for letter in text.chars() {
        let mut units = [0; 2];
        let units = letter.encode_utf16(&mut units);
        if at + units.len() > room {
            break;
        }
        field[at..at + units.len()].copy_from_slice(units);
        at += units.len();
    }
}

impl Listener {
    fn tray_data(&self) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: MSG_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        put(&mut data.szTip, "OXO LineMix");
        data
    }

    /// Redraw the tray icon and the main window's icons (title bar, taskbar,
    /// Alt+Tab) in the current accent colour.
    fn refresh_icon(&mut self) {
        let accent = self.shared.accent();
        let fresh = make_icon(32, accent);
        if fresh.is_invalid() {
            // Could not be drawn: the tray keeps the icon it has.
            return;
        }
        let old = std::mem::replace(&mut self.icon, fresh);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &self.tray_data());
            let _ = DestroyIcon(old);
        }
        let main = self.shared.main_window.load(Ordering::Acquire);
        if main == 0 {
            return;
        }
        let main = HWND(main as *mut _);
        let sizes = unsafe { [GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CXSMICON)] };
        for (slot, (kind, size)) in [ICON_BIG, ICON_SMALL].into_iter().zip(sizes).enumerate() {
            // Twice the nominal size: the taskbar and Alt+Tab draw the large
            // icon bigger than the system metric says, and scale down well.
            let icon = make_icon((size.clamp(16, 128) * 2) as usize, accent);
            let sent = unsafe {
                SendMessageTimeoutW(
                    main,
                    WM_SETICON,
                    WPARAM(kind as usize),
                    LPARAM(icon.0 as isize),
                    SMTO_ABORTIFHUNG,
                    500,
                    None,
                )
            };
            if sent.0 == 0 {
                // The window did not take it; it is still showing the old one.
                unsafe {
                    let _ = DestroyIcon(icon);
                }
                continue;
            }
            let old = std::mem::replace(&mut self.window_icons[slot], icon);
            if !old.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(old);
                }
            }
        }
    }

    fn add_tray_icon(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &self.tray_data());
        }
    }

    /// A microphone hangs: said in a Windows notification, once for each
    /// time it does. The window is mostly in the tray, and nobody hears the
    /// one who speaks.
    fn tell_of_silent(&mut self) {
        let (silent, text) = {
            let core = self.shared.core.lock();
            (core.silent_microphones(), i18n::strings(core.config.settings.language).silent_notice)
        };
        self.told_silent.retain(|told| silent.iter().any(|(id, _)| id == told));
        // One at a time: Windows shows one notification of a tray icon, and
        // the next look, two seconds later, tells of the next.
        if let Some((id, name)) = silent.iter().find(|(id, _)| !self.told_silent.contains(id)) {
            self.told_silent.insert(*id);
            let mut data = self.tray_data();
            data.uFlags = NIF_INFO;
            data.dwInfoFlags = NIIF_WARNING;
            put(&mut data.szInfoTitle, name);
            put(&mut data.szInfo, text);
            if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
                log::info!("a notification of a microphone that hangs was not taken by Windows");
            }
        }
    }

    fn remove_tray_icon(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.tray_data());
        }
    }

    /// Subscribe to Raw Input from the keyboard and the mouse as needed. The
    /// keyboard is read this way unless the keyboard hook is in (see
    /// `intercept`). Mouse input arrives for every movement, so it is only
    /// subscribed to while a hotkey actually uses a mouse button (or one is
    /// being recorded), and the mouse hook is not in.
    fn update_raw_input(&mut self) {
        let mouse = {
            let core = self.shared.core.lock();
            let uses_mouse = |key: u16| matches!(key, VK_MBUTTON | VK_XBUTTON1 | VK_XBUTTON2);
            core.recording.is_some() || core.config.bindings().any(|(_, h)| uses_mouse(h.combo.key))
        };
        let keyboard = !self.hooked.0;
        let mouse = mouse && !self.hooked.1;
        if keyboard != self.keyboard_registered {
            match self.register_raw(6, keyboard) {
                Ok(()) => self.keyboard_registered = keyboard,
                Err(error) => log::error!("global hotkeys are unavailable: {error}"),
            }
        }
        if mouse != self.mouse_registered && self.register_raw(2, mouse).is_ok() {
            self.mouse_registered = mouse;
        }
    }

    /// Subscribe to (or drop) Raw Input of the generic desktop `usage`.
    fn register_raw(&self, usage: u16, on: bool) -> windows::core::Result<()> {
        let device = if on {
            RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_INPUTSINK, hwndTarget: self.hwnd }
        } else {
            RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() }
        };
        unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }
    }

    unsafe fn raw_input(&mut self, handle: HRAWINPUT) {
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let read = unsafe {
            GetRawInputData(
                handle,
                RID_INPUT,
                Some(&mut input as *mut _ as *mut _),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if read == u32::MAX || read == 0 {
            return;
        }
        if input.header.dwType == RIM_TYPEKEYBOARD.0 {
            let keyboard = unsafe { input.data.keyboard };
            let injected = input.header.hDevice.0.is_null();
            if let Some((key, numpad, pressed)) =
                raw_key(keyboard.VKey, keyboard.Flags, keyboard.ExtraInformation, injected)
            {
                self.key_event(key, numpad, pressed);
            }
        } else if input.header.dwType == RIM_TYPEMOUSE.0 {
            let mouse = unsafe { input.data.mouse };
            let flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
            if flags == 0 || mouse.ulExtraInformation == OURS as u32 {
                return;
            }
            for (down, up, key) in
                [(0x0010, 0x0020, VK_MBUTTON), (0x0040, 0x0080, VK_XBUTTON1), (0x0100, 0x0200, VK_XBUTTON2)]
            {
                if flags & down != 0 {
                    self.key_event(key, false, true);
                }
                if flags & up != 0 {
                    self.key_event(key, false, false);
                }
            }
        }
    }

    /// A key seen through Raw Input, or let through by the hook.
    fn key_event(&mut self, key: u16, numpad: bool, pressed: bool) {
        if is_modifier(key) || self.shared.resting.load(Ordering::Acquire) {
            return;
        }
        if !pressed {
            self.release(key);
            return;
        }
        if self.down.contains(&key) {
            return; // auto-repeat
        }
        let held = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
        let combo = Combo {
            key,
            ctrl: held(0x11),
            shift: held(0x10),
            alt: held(0x12),
            win: held(0x5B) || held(0x5C),
            numpad,
        };
        self.press(combo);
    }

    /// A key went down, seen through Raw Input or by the hook. Whichever
    /// reports it first acts; the other finds it already down.
    fn press(&mut self, combo: Combo) {
        if !self.down.insert(combo.key) {
            return;
        }
        let mut core = self.shared.core.lock();
        let was_recording = core.recording.is_some();
        let profile = core.config.active_profile;
        let changed = core.key_down(combo);
        let switched = core.config.active_profile != profile;
        drop(core);
        if was_recording || switched {
            // The key just recorded may be one to keep, or a mouse button;
            // another profile brings keys of its own.
            self.update_interception();
        }
        if changed {
            self.shared.repaint();
        }
    }

    /// A key went up. Only a key that was seen going down is let go of, so
    /// that a release reported twice (by the hook and Raw Input) acts once.
    fn release(&mut self, key: u16) {
        if self.down.remove(&key) && self.shared.core.lock().key_up(key) {
            self.shared.repaint();
        }
    }

    /// Start, change or stop the hooks to match the keys that ask to be
    /// LineMix's alone, and read through Raw Input what no hook covers. Any
    /// change puts the hooks in again. Raw Input for a device comes back
    /// before its hook goes, and goes only after its hook is in, so that no
    /// key is missed in between (one seen by both counts once, see `press`).
    fn update_interception(&mut self) {
        // Quit with the cables kept: no key is held back from anything.
        let wanted = if self.shared.resting.load(Ordering::Acquire) { Default::default() } else { hotkeys::intercepted(&self.shared.core.lock().config) };
        let covers = intercept::hooked(&wanted);
        self.hooked = (self.hooked.0 && covers.0, self.hooked.1 && covers.1);
        self.update_raw_input();
        if wanted.is_empty() {
            self.hook = None;
        } else if let Some(hook) = &self.hook {
            hook.update(&wanted);
        } else {
            self.hook = Hook::start(self.hwnd, &wanted);
            if self.hook.is_none() {
                log::error!("could not put in the hooks that keep keys to LineMix");
            }
        }
        if self.hook.is_some() {
            self.hooked = covers;
        }
        self.update_raw_input();
    }

    /// After sleep or a locked session: hooks back in place, and every key
    /// forgotten as held, since its release may have happened unseen (the
    /// next real press would otherwise pass for a repeat).
    fn reinstall_hooks(&mut self) {
        self.down.clear();
        if let Some(hook) = &self.hook {
            hook.reinstall();
        }
    }
}

/// What a Raw Input keyboard event means for the hotkeys: the physical key
/// and whether it is the keypad's Enter (see `keys::physical`), and whether
/// it went down. `None` for the fake keys of escape sequences (0xFF) and for
/// what LineMix injects itself. Keys injected by other programs (`injected`:
/// they come from no device) count like any other: mouse software sends its
/// F13–F24 that way.
fn raw_key(vkey: u16, flags: u16, extra: u32, injected: bool) -> Option<(u16, bool, bool)> {
    const RI_KEY_BREAK: u16 = 1;
    const RI_KEY_E0: u16 = 2;
    if vkey == 0 || vkey >= 0xFF || extra == OURS as u32 {
        return None;
    }
    let (key, numpad) = physical(vkey, flags & RI_KEY_E0 != 0, injected);
    Some((key, numpad, flags & RI_KEY_BREAK == 0))
}

/// Build an icon handle from the procedural logo.
fn make_icon(size: usize, accent: [u8; 3]) -> HICON {
    let rgba = logo::render_tinted(size, accent);
    // Windows wants premultiplied BGRA.
    let mut bgra = Vec::with_capacity(rgba.len());
    for pixel in rgba.chunks_exact(4) {
        let alpha = pixel[3] as u32;
        let premultiply = |c: u8| ((c as u32 * alpha + 127) / 255) as u8;
        bgra.extend_from_slice(&[premultiply(pixel[2]), premultiply(pixel[1]), premultiply(pixel[0]), pixel[3]]);
    }
    let mask = vec![0u8; size.div_ceil(16) * 2 * size];
    unsafe {
        let color = CreateBitmap(size as i32, size as i32, 1, 32, Some(bgra.as_ptr() as *const _));
        let mono = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mono, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mono.into());
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, HotkeyMode, Language};
    use crate::hotkeys::Hotkeys;

    #[test]
    fn keys_injected_by_other_programs_count_and_ours_do_not() {
        // F13 sent by mouse software: no device, no flags, its own extra
        // information (or none). Down, then up.
        assert_eq!(raw_key(0x7C, 0, 0, true), Some((0x7C, false, true)));
        assert_eq!(raw_key(0x7C, 1, 0x1234, true), Some((0x7C, false, false)));
        // Media keys too.
        assert_eq!(raw_key(0xB3, 2, 0, true), Some((0xB3, false, true)));
        // What LineMix injects itself, and the fake keys of escape sequences, do not.
        assert_eq!(raw_key(0x7C, 0, OURS as u32, true), None);
        assert_eq!(raw_key(0xFF, 0, 0, false), None);
        assert_eq!(raw_key(0, 0, 0, false), None);
        // Home: the dedicated key is E0; the keypad's is not and is keypad 7.
        assert_eq!(raw_key(0x24, 2, 0, false), Some((0x24, false, true)));
        assert_eq!(raw_key(0x24, 0, 0, false), Some((0x67, false, true)));
        // Pause (E1) and Print Screen (E0) are themselves.
        assert_eq!(raw_key(0x13, 4, 0, false), Some((0x13, false, true)));
        assert_eq!(raw_key(0x2C, 3, 0, false), Some((0x2C, false, false)));
    }

    /// Text for Windows ends with a zero whatever its length, and is cut
    /// between letters.
    #[test]
    fn text_too_long_for_a_field_is_cut_between_letters() {
        let mut field = [7u16; 6];
        put(&mut field, "мик");
        assert_eq!(String::from_utf16(&field).unwrap(), "мик\0\0\0");
        put(&mut field, "abcd\u{1F3A4}");
        assert_eq!(String::from_utf16(&field).unwrap(), "abcd\0\0");
        // Every language's words fit where Windows has 255 letters for them.
        for language in [Language::Ru, Language::En, Language::Uk] {
            assert!(i18n::strings(Some(language)).silent_notice.encode_utf16().count() <= 255);
        }
        put(&mut [], "a");
    }

    #[test]
    fn an_injected_f13_is_recorded_and_then_works() {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "out"}, "name": "Out"}],
            "links": [{"id": 3, "source": 1, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        let (key, numpad, down) = raw_key(0x7C, 0, 0, true).unwrap();
        assert!(down);
        let combo = Combo { key, numpad, ..Default::default() };
        // Recorded as it came.
        assert!(config.record(3, combo));
        let hotkey = config.links[0].hotkey.unwrap();
        assert_eq!((hotkey.combo, hotkey.mode), (Combo::plain(0x7C), HotkeyMode::Toggle));
        // And the next injected F13 works the cable.
        let mut keys = Hotkeys::default();
        assert_eq!(keys.press(&mut config, combo), Some(true));
        assert!(config.links[0].muted);
    }
}
