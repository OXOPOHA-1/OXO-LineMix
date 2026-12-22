//! Draws each window no more often than its screen shows a new picture, and
//! one that nobody can see only now and again.
//!
//! The toolkit draws a window again for every movement of the mouse it is
//! told of, and waiting for the screen after each frame is off (see
//! `main`): nothing else keeps it from drawing as fast as the processor
//! can. A mouse tells of up to a thousand movements a second, so a window
//! with the mouse moving over it took a whole core, for frames nobody saw.
//!
//! A window asked for sooner than its screen needs it is drawn when the time
//! comes, with everything that has happened by then. Nothing waits meanwhile:
//! each window has a time of its own, and one drawn late does not hold up
//! the others. A window at rest is drawn at once.
//!
//! The movements of the mouse wait for the frame that will show them, only
//! the last of them kept: the toolkit has work to do for each one it is told
//! of, whether or not a frame comes of it.
//!
//! Windows keeps the picture of a window that lies under another and does not
//! tell that it cannot be seen: its meters would go on moving under a game
//! that fills the screen, taking from the processor what the game could use.
//! But only while none of the program's windows can be seen: one is opened
//! from another in frames of the main window. Nor does news from outside (a
//! hotkey, a headset plugged in) wait: the main window takes it up in its
//! frame.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::{EframeWinitApplication, UserEvent};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWINDOWATTRIBUTE, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, GetWindowRgnBox, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
    MonitorFromWindow, RGN_ERROR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, IsIconic, IsWindowVisible, WINDOW_EX_STYLE, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TRANSPARENT,
};
use windows::core::PCWSTR;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::WindowId;

use crate::platform::Signals;

/// What a screen is taken to show in a second when Windows does not say.
const USUAL_HZ: u32 = 60;
/// As many frames a second as anything here needs to move smoothly: a screen
/// that shows more has one for every second picture, or every third.
const ENOUGH_HZ: u32 = 120;
/// How often a window's screen is asked again: it may be moved to another.
const ASK_SCREEN_EVERY: Duration = Duration::from_secs(5);
/// Between two frames of a window nobody can see, which is also how soon it
/// is noticed that it can be seen again. Less than the quarter of a second
/// after which the toolkit takes a frame it asked for to be lost.
const UNSEEN: Duration = Duration::from_millis(200);

/// Between two frames of a window on a screen that shows `hz` pictures a
/// second: a little less than between two pictures, so that there is a new
/// frame for each of them, though the two clocks are not one.
fn between_frames(hz: u32) -> Duration {
    // Windows says 0 or 1 for a screen left at its own rate.
    let hz = if hz <= 1 { USUAL_HZ } else { hz.clamp(24, 1000) };
    Duration::from_secs(1) * 15 * hz.div_ceil(ENOUGH_HZ) / 16 / hz
}

/// When each of the windows was drawn, when those that had to wait are to
/// be, and where the mouse has got to over them meanwhile.
struct Pace<W, M> {
    drawn: HashMap<W, Instant>,
    due: HashMap<W, Instant>,
    /// The last movement over a window that waits: the toolkit does not know
    /// of it yet.
    moved: HashMap<W, M>,
}

impl<W: Copy + Eq + Hash, M> Pace<W, M> {
    fn new() -> Self {
        Self { drawn: HashMap::new(), due: HashMap::new(), moved: HashMap::new() }
    }

    /// Window `id` is asked for at `now`, `between` being the least time
    /// between two frames of it: whether it is drawn at once. If not, it is
    /// among [`Pace::ready`] once its time has come.
    fn asked(&mut self, id: W, between: Duration, now: Instant) -> bool {
        let at_once = !self.waits(id, between, now);
        if at_once {
            self.due.remove(&id);
            self.drawn.insert(id, now);
        }
        at_once
    }

    /// The mouse moved over window `id`: the movement, if the toolkit is to
    /// be told of it now. If not, it is kept, in place of the one before it,
    /// until the window's time has come.
    fn moves(&mut self, id: W, movement: M, between: Duration, now: Instant) -> Option<M> {
        if self.waits(id, between, now) {
            self.moved.insert(id, movement);
            return None;
        }
        // Told of it, the toolkit asks for a frame itself.
        self.due.remove(&id);
        self.moved.remove(&id);
        Some(movement)
    }

    /// Whether it is too soon for a frame of window `id`, which has its time
    /// then.
    fn waits(&mut self, id: W, between: Duration, now: Instant) -> bool {
        match self.drawn.get(&id).map(|drawn| *drawn + between) {
            Some(from) if now < from => {
                self.due.insert(id, from);
                true
            }
            _ => false,
        }
    }

    /// The movement kept for window `id`: to be told before anything else
    /// that happens to the window.
    fn kept(&mut self, id: W) -> Option<M> {
        self.moved.remove(&id)
    }

    /// The windows whose time has come by `now`, those longest due first.
    /// Each is to be drawn now, unless a movement of the mouse was kept for
    /// it: told of that, the toolkit asks for a frame itself.
    fn ready(&mut self, now: Instant) -> Vec<(W, Option<M>)> {
        let mut ready: Vec<_> = self.due.iter().filter(|(_, due)| **due <= now).map(|(id, due)| (*due, *id)).collect();
        ready.sort_by_key(|(due, _)| *due);
        ready
            .into_iter()
            .map(|(_, id)| {
                self.due.remove(&id);
                let movement = self.kept(id);
                if movement.is_none() {
                    self.drawn.insert(id, now);
                }
                (id, movement)
            })
            .collect()
    }

    /// When the next of the windows that wait is due.
    fn next(&self) -> Option<Instant> {
        self.due.values().min().copied()
    }

    fn forget(&mut self, id: W) {
        self.drawn.remove(&id);
        self.due.remove(&id);
        self.moved.remove(&id);
    }
}

/// What is known of each window, and since when.
struct Sight<W> {
    /// The least time between two frames on the screen it is on.
    screens: HashMap<W, (Duration, Instant)>,
    /// Whether nothing of it can be seen.
    unseen: HashMap<W, (bool, Instant)>,
}

impl<W: Copy + Eq + Hash> Sight<W> {
    fn new() -> Self {
        Self { screens: HashMap::new(), unseen: HashMap::new() }
    }

    /// The least time between two frames of window `id`, asking Windows for
    /// what is not known or was asked too long ago.
    fn between(&mut self, id: W, now: Instant, hz: impl FnOnce(W) -> u32, unseen: impl Fn(W) -> bool) -> Duration {
        if lately(&mut self.unseen, id, now, UNSEEN, &unseen) {
            let all: Vec<W> = self.unseen.keys().copied().collect();
            if all.into_iter().all(|id| lately(&mut self.unseen, id, now, UNSEEN, &unseen)) {
                return UNSEEN;
            }
        }
        lately(&mut self.screens, id, now, ASK_SCREEN_EVERY, |id| between_frames(hz(id)))
    }

    /// Something is done with window `id`: it may have come forward, and
    /// counts as seen until it is looked at again.
    fn may_be_seen(&mut self, id: W, now: Instant) {
        self.unseen.insert(id, (false, now));
    }

    /// The same for all of them.
    fn all_may_be_seen(&mut self, now: Instant) {
        self.unseen.values_mut().for_each(|known| *known = (false, now));
    }

    fn forget(&mut self, id: W) {
        self.screens.remove(&id);
        self.unseen.remove(&id);
    }
}

/// What is `known` of window `id`; if nothing, or nothing newer than `time`,
/// what `ask` says of it now.
fn lately<W: Copy + Eq + Hash, T: Copy>(known: &mut HashMap<W, (T, Instant)>, id: W, now: Instant, time: Duration, ask: impl FnOnce(W) -> T) -> T {
    match known.get(&id) {
        Some((value, at)) if now.saturating_duration_since(*at) < time => *value,
        _ => known.entry(id).insert_entry((ask(id), now)).get().0,
    }
}

/// The toolkit's application, its windows drawn at their screens' pace.
pub struct Paced<'a> {
    toolkit: EframeWinitApplication<'a>,
    pace: Pace<WindowId, WindowEvent>,
    sight: Sight<WindowId>,
    signals: Arc<Signals>,
    /// The changes made outside the windows that have been heard of.
    changes: u64,
}

impl<'a> Paced<'a> {
    pub fn new(toolkit: EframeWinitApplication<'a>, signals: Arc<Signals>) -> Self {
        Self { toolkit, pace: Pace::new(), sight: Sight::new(), signals, changes: 0 }
    }

    fn between_frames_of(&mut self, id: WindowId, now: Instant) -> Duration {
        self.sight.between(id, now, |id| screen_hz(handle(id)), |id| is_unseen(handle(id)))
    }

    /// Draw the windows whose time has come. Also after every event: while
    /// Windows moves or resizes a window with the mouse it keeps the loop to
    /// itself, and nothing but events is heard of.
    fn draw_due(&mut self, event_loop: &ActiveEventLoop) {
        for (id, movement) in self.pace.ready(Instant::now()) {
            self.toolkit.window_event(event_loop, id, movement.unwrap_or(WindowEvent::RedrawRequested));
        }
    }
}

fn handle(id: WindowId) -> HWND {
    HWND(u64::from(id) as usize as *mut _)
}

/// How many pictures a second the screen `hwnd` is on shows; 0 if Windows
/// does not say.
fn screen_hz(hwnd: HWND) -> u32 {
    let mut screen = MONITORINFOEXW::default();
    screen.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let said = unsafe {
        GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), (&raw mut screen).cast::<MONITORINFO>()).as_bool()
            && EnumDisplaySettingsW(PCWSTR(screen.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool()
    };
    if said { mode.dmDisplayFrequency } else { 0 }
}

/// Whether nothing of `hwnd` can be seen: it is put away or on another
/// desktop, or lies whole under one window that does not let it show through.
fn is_unseen(hwnd: HWND) -> bool {
    if !is_shown(hwnd) || is_cloaked(hwnd) {
        return true;
    }
    let Some(own) = bounds(hwnd) else { return false };
    let mut above = hwnd;
    // From the window up to the topmost one. The pile may change meanwhile:
    // never more steps than there could be windows.
    for _ in 0..2000 {
        match unsafe { GetWindow(above, GW_HWNDPREV) } {
            Ok(next) if !next.is_invalid() => above = next,
            _ => return false,
        }
        if covers(above, &own) {
            return true;
        }
    }
    false
}

/// Whether `window` hides everything within `own`. One that may be seen
/// through does not. (Some see-through windows, a few terminals', cannot be
/// told from the others: under one of those the meters move slowly.)
fn covers(window: HWND, own: &RECT) -> bool {
    if !is_shown(window) || may_be_seen_through(WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32)) {
        return false;
    }
    bounds(window).is_some_and(|bounds| holds(&bounds, own)) && !is_cloaked(window) && !has_a_shape(window)
}

/// Where a window is on the screen, without the edges it can be resized by,
/// which cannot be seen.
fn bounds(window: HWND) -> Option<RECT> {
    attribute::<RECT>(window, DWMWA_EXTENDED_FRAME_BOUNDS)
}

/// Whether `window` was given a shape other than a rectangle.
fn has_a_shape(window: HWND) -> bool {
    unsafe { GetWindowRgnBox(window, &mut RECT::default()) != RGN_ERROR }
}

fn is_shown(window: HWND) -> bool {
    unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() }
}

fn may_be_seen_through(style: WINDOW_EX_STYLE) -> bool {
    (style & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP)).0 != 0
}

fn holds(outer: &RECT, inner: &RECT) -> bool {
    outer.left <= inner.left && outer.top <= inner.top && outer.right >= inner.right && outer.bottom >= inner.bottom
}

/// Whether Windows keeps `window` out of sight, on another desktop say,
/// though it counts as shown.
fn is_cloaked(window: HWND) -> bool {
    attribute::<u32>(window, DWMWA_CLOAKED).is_some_and(|cloaked| cloaked != 0)
}

fn attribute<T: Default>(window: HWND, which: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    unsafe { DwmGetWindowAttribute(window, which, (&raw mut value).cast(), size_of::<T>() as u32) }.ok()?;
    Some(value)
}

impl ApplicationHandler<UserEvent> for Paced<'_> {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.toolkit.new_events(event_loop, cause);
        self.draw_due(event_loop);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.toolkit.resumed(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.toolkit.user_event(event_loop, event);
        self.draw_due(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let now = Instant::now();
        let changes = self.signals.changes.load(Ordering::Acquire);
        if std::mem::replace(&mut self.changes, changes) != changes {
            self.sight.all_may_be_seen(now);
        }
        let told = match event {
            WindowEvent::RedrawRequested => {
                let between = self.between_frames_of(id, now);
                self.pace.asked(id, between, now).then_some(event)
            }
            WindowEvent::CursorMoved { .. } => {
                self.sight.may_be_seen(id, now);
                let between = self.between_frames_of(id, now);
                self.pace.moves(id, event, between, now)
            }
            WindowEvent::Destroyed => {
                self.pace.forget(id);
                self.sight.forget(id);
                Some(event)
            }
            _ => {
                self.sight.may_be_seen(id, now);
                Some(event)
            }
        };
        if let Some(event) = told {
            // A button goes down where the mouse has got to: that first.
            if let Some(movement) = self.pace.kept(id) {
                self.toolkit.window_event(event_loop, id, movement);
            }
            self.toolkit.window_event(event_loop, id, event);
        }
        self.draw_due(event_loop);
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, device: DeviceId, event: DeviceEvent) {
        self.toolkit.device_event(event_loop, device, event);
    }

    /// The loop is about to wait for as long as the toolkit has told it to:
    /// not past the time of a window that waits here.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.toolkit.about_to_wait(event_loop);
        if let Some(due) = self.pace.next() {
            match event_loop.control_flow() {
                ControlFlow::Poll => {}
                ControlFlow::Wait => event_loop.set_control_flow(ControlFlow::WaitUntil(due)),
                ControlFlow::WaitUntil(until) => event_loop.set_control_flow(ControlFlow::WaitUntil(until.min(due))),
            }
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.toolkit.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.toolkit.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.toolkit.memory_warning(event_loop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Duration = Duration::from_micros(15_625);

    #[test]
    fn a_window_is_drawn_once_for_each_picture_of_its_screen() {
        assert_eq!(between_frames(60), SCREEN);
        // Never less than a frame a picture, at any rate a screen has.
        for hz in [24, 50, 59, 60, 75, 120] {
            assert!(between_frames(hz) < Duration::from_secs(1) / hz);
            assert!(between_frames(hz) * 11 / 10 > Duration::from_secs(1) / hz, "{hz}");
        }
        // Faster ones: for every second picture, or every third.
        for (hz, frames) in [(144, 72), (165, 82), (240, 120), (360, 120)] {
            assert!(between_frames(hz) < Duration::from_secs(1) / frames);
            assert!(between_frames(hz) * 11 / 10 > Duration::from_secs(1) / frames, "{hz}");
        }
        // Not said: sixty.
        assert_eq!((between_frames(0), between_frames(1)), (SCREEN, SCREEN));
    }

    /// A window and what the toolkit is told of it: it asks for a frame upon
    /// each movement it hears of, as the real one does.
    struct Desk {
        start: Instant,
        pace: Pace<u8, u64>,
        frames: Vec<u64>,
        movements: Vec<u64>,
    }

    impl Desk {
        fn new() -> Self {
            Self { start: Instant::now(), pace: Pace::new(), frames: Vec::new(), movements: Vec::new() }
        }

        fn at(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }

        fn asks(&mut self, ms: u64) {
            if self.pace.asked(1, SCREEN, self.at(ms)) {
                self.frames.push(ms);
            }
        }

        fn told(&mut self, movement: u64, ms: u64) {
            self.movements.push(movement);
            self.asks(ms);
        }

        fn wakes(&mut self, ms: u64) {
            for (_, movement) in self.pace.ready(self.at(ms)) {
                match movement {
                    Some(movement) => self.told(movement, ms),
                    None => self.frames.push(ms),
                }
            }
        }

        fn moves(&mut self, ms: u64) {
            if let Some(movement) = self.pace.moves(1, ms, SCREEN, self.at(ms)) {
                self.told(movement, ms);
            }
        }
    }

    #[test]
    fn a_mouse_moving_a_thousand_times_a_second_draws_sixty_frames() {
        let mut desk = Desk::new();
        for ms in 0..1000 {
            desk.wakes(ms);
            desk.moves(ms);
        }
        assert!((60..=65).contains(&desk.frames.len()), "{} frames", desk.frames.len());
        assert!(desk.frames.windows(2).all(|two| (15..=17).contains(&(two[1] - two[0]))), "{:?}", desk.frames);
        // The toolkit was told of as many movements, each just before a
        // frame: where the mouse was a millisecond earlier at the most.
        assert_eq!(desk.movements.len(), desk.frames.len());
        assert!(desk.movements.iter().zip(&desk.frames).all(|(moved, drawn)| drawn - moved <= 1), "{:?}", desk.movements);
    }

    #[test]
    fn the_last_movement_is_drawn_too_and_nothing_after_it() {
        let mut desk = Desk::new();
        for ms in 0..=5 {
            desk.moves(ms);
        }
        assert_eq!((&desk.frames[..], &desk.movements[..]), (&[0][..], &[0][..]));
        assert_eq!(desk.pace.next(), Some(desk.at(0) + SCREEN));
        for ms in 6..500 {
            desk.wakes(ms);
        }
        assert_eq!((&desk.frames[..], &desk.movements[..]), (&[0, 16][..], &[0, 5][..]));
        // Nothing to wake up for until the mouse moves again: then at once.
        assert_eq!(desk.pace.next(), None);
        desk.moves(500);
        assert_eq!((&desk.frames[..], &desk.movements[..]), (&[0, 16, 500][..], &[0, 5, 500][..]));
    }

    #[test]
    fn a_button_goes_down_where_the_mouse_has_got_to() {
        let mut desk = Desk::new();
        desk.moves(0);
        desk.moves(3);
        desk.moves(6);
        // Pressed at 7: the movement kept is told first, and only once.
        assert_eq!((desk.pace.kept(1), desk.pace.kept(1)), (Some(6), None));
        // What the toolkit asks for upon the press comes at its time.
        desk.asks(7);
        desk.wakes(15);
        assert_eq!(desk.frames, [0]);
        desk.wakes(16);
        assert_eq!((&desk.frames[..], &desk.movements[..]), (&[0, 16][..], &[0][..]));
    }

    #[test]
    fn what_was_asked_for_too_soon_is_drawn_when_its_time_comes() {
        let mut desk = Desk::new();
        desk.asks(0);
        desk.asks(2);
        assert_eq!(desk.pace.next(), Some(desk.at(0) + SCREEN));
        desk.wakes(15);
        assert_eq!(desk.frames, [0]);
        desk.wakes(16);
        desk.wakes(100);
        assert_eq!((&desk.frames[..], desk.pace.next()), (&[0, 16][..], None));
        // After a rest, at once.
        desk.asks(500);
        assert_eq!(desk.frames, [0, 16, 500]);
    }

    #[test]
    fn a_window_nobody_sees_is_drawn_five_times_a_second() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut sight = Sight::new();
        assert_eq!(sight.between(1, at(0), |_| 60, |_| true), UNSEEN);
        // Asked again only a fifth of a second later.
        assert_eq!(sight.between(1, at(199), |_| 60, |_| unreachable!()), UNSEEN);
        assert_eq!(sight.between(1, at(200), |_| 60, |_| false), SCREEN);
        assert_eq!(sight.between(1, at(399), |_| unreachable!(), |_| unreachable!()), SCREEN);
        // Its screen is asked every few seconds: it may be another one.
        assert_eq!(sight.between(1, at(5200), |_| 120, |_| false), between_frames(120));
    }

    #[test]
    fn no_window_is_held_back_while_another_can_be_seen_or_there_is_news() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let covered = |_| true;
        let but_two = |id| id != 2;
        let mut sight = Sight::new();
        assert_eq!(sight.between(1, at(0), |_| 60, covered), UNSEEN);
        // Another comes up on the other screen.
        sight.may_be_seen(2, at(10));
        assert_eq!(sight.between(1, at(11), |_| 60, but_two), SCREEN);
        assert_eq!(sight.between(1, at(300), |_| 60, but_two), SCREEN);
        // It is covered too: noticed when it is looked at again. Or closed.
        assert_eq!(sight.between(1, at(499), |_| 60, covered), SCREEN);
        assert_eq!(sight.between(1, at(500), |_| 60, covered), UNSEEN);
        sight.may_be_seen(2, at(510));
        assert_eq!(sight.between(1, at(520), |_| 60, but_two), SCREEN);
        sight.forget(2);
        assert_eq!(sight.between(1, at(530), |_| 60, but_two), UNSEEN);
        // A hotkey, say: for a moment all of them count as seen.
        sight.all_may_be_seen(at(540));
        assert_eq!(sight.between(1, at(541), |_| 60, covered), SCREEN);
        assert_eq!(sight.between(1, at(740), |_| 60, covered), UNSEEN);
    }

    #[test]
    fn only_a_window_over_all_of_another_that_cannot_be_seen_through_hides_it() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let own = rect(100, 100, 900, 700);
        assert!(holds(&rect(0, 0, 1920, 1080), &own) && holds(&own, &own));
        for part in [rect(101, 0, 1920, 1080), rect(0, 101, 1920, 1080), rect(0, 0, 899, 1080), rect(0, 0, 1920, 699)] {
            assert!(!holds(&part, &own));
        }
        assert!(!may_be_seen_through(WINDOW_EX_STYLE(0)));
        assert!([WS_EX_LAYERED, WS_EX_TRANSPARENT, WS_EX_NOREDIRECTIONBITMAP].into_iter().all(may_be_seen_through));
    }

    #[test]
    fn windows_do_not_wait_for_each_other() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut pace: Pace<u8, ()> = Pace::new();
        assert!(pace.asked(1, SCREEN, at(0)));
        assert!(pace.asked(2, SCREEN, at(1)));
        assert!(!pace.asked(2, SCREEN, at(3)) && !pace.asked(1, SCREEN, at(4)));
        assert_eq!(pace.next(), Some(at(0) + SCREEN));
        assert_eq!(pace.ready(at(16)), [(1, None)]);
        assert_eq!(pace.next(), Some(at(1) + SCREEN));
        assert_eq!(pace.ready(at(20)), [(2, None)]);
        // One closed is asked for no more.
        assert!(!pace.asked(1, SCREEN, at(21)));
        assert_eq!(pace.moves(1, (), SCREEN, at(22)), None);
        pace.forget(1);
        assert_eq!((pace.next(), pace.kept(1)), (None, None));
    }
}
