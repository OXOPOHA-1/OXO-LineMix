//! Keys and mouse buttons that belong to LineMix alone: low-level keyboard
//! and mouse hooks that swallow them before Windows and other programs see
//! them, and hand them to the hotkeys instead.
//!
//! Hotkeys are normally only observed through Raw Input (see `platform`).
//! A key is swallowed only if a hotkey on it asks for that, and the hooks
//! exist only while one does. While the keyboard hook is in, it is also the
//! listener's only source of keys, and Raw Input for the keyboard is
//! switched off (the same for the mouse buttons): every key goes through
//! the hook first anyway, so this way no press can be seen twice or slip
//! between the two. It is also needed: in a process that takes keyboard Raw
//! Input, the low-level hook was found not to be called at all for keys
//! injected by other programs (mouse software sending F13 and the like).
//!
//! The hooks live on a thread of their own that does nothing else. Windows
//! calls a low-level hook on the thread that installed it, and every key
//! press in the system waits for the answer; a hook that is slow to answer
//! is skipped, and after a few times quietly removed. The listener thread
//! waits on locks and on the main window, so it is no place for one. Here
//! the procedure only asks `Interceptor`, which neither allocates nor
//! waits, and posts the key to the listener window, where it takes the
//! same path as a key seen through Raw Input.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, KBDLLHOOKSTRUCT_FLAGS, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_QUIT, WM_XBUTTONDOWN,
    WM_XBUTTONUP,
};
use windows::core::PCWSTR;

use crate::hotkeys::{Interceptor, Moment, OURS, Verdict};
use crate::keys::{Combo, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2, is_modifier, is_mouse, physical};

/// Posted to the listener window for a swallowed press (`lparam` 1) or
/// release (0); `wparam` is the packed combination (`Combo::pack`).
pub const MSG_INTERCEPTED: u32 = WM_APP + 6;

/// Posted to the listener window for a key or mouse button the hook let
/// through, down (`lparam` 1) or up (0); `wparam` is the packed physical key
/// without modifiers. The listener reads the modifiers itself, as for Raw
/// Input.
pub const MSG_OBSERVED: u32 = WM_APP + 7;

/// Thread messages of the hook thread.
const MSG_UPDATE: u32 = WM_APP + 1;
const MSG_REINSTALL: u32 = WM_APP + 2;

/// A virtual key Windows leaves unassigned. When a key pressed with Alt or
/// Win is swallowed, the program in front would see Alt (or Win) go down
/// and up with nothing in between and open its menu (or the Start menu);
/// a tap of this key in between keeps it from thinking so.
const MASK_KEY: u16 = 0xE8;

/// Whether swallowing `combos` takes the keyboard hook and the mouse hook.
pub fn hooked(combos: &[Combo]) -> (bool, bool) {
    (combos.iter().any(|c| !is_mouse(c.key)), combos.iter().any(|c| is_mouse(c.key)))
}

/// The running hook thread. Dropping it removes the hooks.
pub struct Hook {
    thread: u32,
    handle: Option<JoinHandle<()>>,
    /// The combinations to swallow, handed over to the hook thread.
    wanted: Arc<Mutex<Vec<Combo>>>,
}

impl Hook {
    /// Start swallowing `combos`, reporting to `listener`. `None` if the
    /// hooks could not be put in.
    pub fn start(listener: HWND, combos: &[Combo]) -> Option<Self> {
        let wanted = Arc::new(Mutex::new(combos.to_vec()));
        let (ready, started) = mpsc::channel();
        let shared = wanted.clone();
        let listener = listener.0 as isize;
        let handle = std::thread::Builder::new()
            .name("linemix-intercept".into())
            .spawn(move || unsafe { run(listener, shared, ready) })
            .ok()?;
        match started.recv() {
            Ok(Some(thread)) => Some(Self { thread, handle: Some(handle), wanted }),
            Ok(None) | Err(_) => {
                let _ = handle.join();
                None
            }
        }
    }

    /// Swallow `combos` from now on. The hooks are put in again too, which
    /// also puts them first in line again before hooks of other programs.
    pub fn update(&self, combos: &[Combo]) {
        *self.wanted.lock() = combos.to_vec();
        self.post(MSG_UPDATE);
    }

    /// Put the hooks in again: Windows may have taken them out (after a
    /// time they were too slow to answer, or across sleep or a locked
    /// session) without saying so.
    pub fn reinstall(&self) {
        self.post(MSG_REINSTALL);
    }

    fn post(&self, message: u32) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        self.post(WM_QUIT);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// What the hook procedures work with, on the hook thread only.
struct State {
    interceptor: Interceptor,
    listener: HWND,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The keyboard and the mouse hook, while they are in.
    static HOOKS: RefCell<[Option<HHOOK>; 2]> = const { RefCell::new([None, None]) };
    /// Whether the keyboard and the mouse hook are needed.
    static WANTS: RefCell<(bool, bool)> = const { RefCell::new((false, false)) };
}

unsafe fn run(listener: isize, wanted: Arc<Mutex<Vec<Combo>>>, ready: mpsc::Sender<Option<u32>>) {
    unsafe {
        // Every key press waits for this thread: let nothing ordinary delay it.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        // Make the message queue exist before anyone posts to it.
        let mut message = MSG::default();
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        STATE.with(|state| *state.borrow_mut() = Some(State { interceptor: Interceptor::default(), listener: HWND(listener as *mut _) }));
        if !apply(&wanted.lock()) {
            let _ = ready.send(None);
            uninstall();
            return;
        }
        let _ = ready.send(Some(GetCurrentThreadId()));

        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            match message.message {
                MSG_UPDATE => {
                    let combos = wanted.lock().clone();
                    apply(&combos);
                }
                MSG_REINSTALL => {
                    install();
                }
                _ => {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
        uninstall();
    }
}

/// Take `combos` and put the hooks in again, each only if it is needed.
/// Returns false if one could not be put in.
fn apply(combos: &[Combo]) -> bool {
    STATE.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            state.interceptor.set_blocked(combos);
        }
    });
    WANTS.with(|slot| *slot.borrow_mut() = hooked(combos));
    install()
}

/// Put the needed hooks in (again). Returns false if one could not be.
fn install() -> bool {
    uninstall();
    let (keyboard, mouse) = WANTS.with(|slot| *slot.borrow());
    let instance = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok().map(Into::into);
    HOOKS.with(|hooks| {
        let mut hooks = hooks.borrow_mut();
        if keyboard {
            hooks[0] = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), instance, 0) }
                .inspect_err(|error| log::error!("cannot keep keys to LineMix: {error}"))
                .ok();
        }
        if mouse {
            hooks[1] = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), instance, 0) }
                .inspect_err(|error| log::error!("cannot keep mouse buttons to LineMix: {error}"))
                .ok();
        }
        (!keyboard || hooks[0].is_some()) && (!mouse || hooks[1].is_some())
    })
}

fn uninstall() {
    HOOKS.with(|hooks| {
        for hook in hooks.borrow_mut().iter_mut() {
            if let Some(hook) = hook.take() {
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
            }
        }
    });
}

/// Ask the interceptor about one event, and pass on what it swallowed.
/// `sent` is the virtual key as Windows knows it, `key` the physical key it
/// stands for (see `keys::physical`). Returns true to swallow.
fn judge(sent: u16, key: u16, numpad: bool, down: bool, ours: bool) -> bool {
    STATE.with(|state| {
        // Never wait, never fail: if the state is busy, the key passes.
        let Ok(mut state) = state.try_borrow_mut() else { return false };
        let Some(state) = state.as_mut() else { return false };
        let verdict = state.interceptor.event(key, numpad, down, ours, || moment(sent));
        let plain = Combo { key, numpad, ..Default::default() };
        let report = match verdict {
            Verdict::Press(combo) => Some((MSG_INTERCEPTED, combo, true)),
            Verdict::Release(_) => Some((MSG_INTERCEPTED, plain, false)),
            // What is let through is still a key the hotkeys watch for,
            // unless LineMix sent it or it is a modifier on its own.
            Verdict::Pass if !ours && !is_modifier(key) => Some((MSG_OBSERVED, plain, down)),
            Verdict::Pass | Verdict::Swallow => None,
        };
        if let Some((message, combo, pressed)) = report {
            unsafe {
                let _ = PostMessageW(Some(state.listener), message, WPARAM(combo.pack()), LPARAM(pressed as isize));
            }
        }
        verdict.swallows()
    })
}

/// The modifiers held, and whether Windows already counts `sent` as down.
/// In a low-level hook this is the state from before the event.
fn moment(sent: u16) -> Moment {
    let held = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } < 0;
    Moment {
        ctrl: held(0x11),
        shift: held(0x10),
        alt: held(0x12),
        win: held(0x5B) || held(0x5C),
        down_already: held(sent),
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let sent = info.vkCode as u16;
        let flag = |bit: KBDLLHOOKSTRUCT_FLAGS| info.flags.0 & bit.0 != 0;
        let (key, numpad) = physical(sent, flag(LLKHF_EXTENDED), flag(LLKHF_INJECTED));
        if judge(sent, key, numpad, !flag(LLKHF_UP), info.dwExtraInfo == OURS) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Movement comes here too, many times a second: out at once. The middle
    // button is never swallowed, but while this hook is in it is also the
    // only way the listener hears of it.
    let message = wparam.0 as u32;
    if code == HC_ACTION as i32
        && matches!(message, WM_XBUTTONDOWN | WM_XBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP)
    {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let key = match (message, info.mouseData >> 16) {
            (WM_MBUTTONDOWN | WM_MBUTTONUP, _) => Some(VK_MBUTTON),
            (_, 1) => Some(VK_XBUTTON1),
            (_, 2) => Some(VK_XBUTTON2),
            _ => None,
        };
        let down = matches!(message, WM_XBUTTONDOWN | WM_MBUTTONDOWN);
        if let Some(key) = key
            && judge(key, key, false, down, info.dwExtraInfo == OURS)
        {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Tap the unassigned mask key, marked as LineMix's own, so that the Alt or
/// Win held with a swallowed key does not open a menu when it comes up.
pub fn mask_modifier() {
    let tap = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(MASK_KEY), wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: OURS },
        },
    };
    unsafe {
        SendInput(&[tap(KEYBD_EVENT_FLAGS(0)), tap(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
    }
}


