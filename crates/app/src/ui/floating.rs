//! The windows of their own: the effects of a line, the editor of one
//! effect, a switch, the virtual cables and the settings. Each is a native
//! window, so that it can be moved anywhere, beside the main window or onto
//! another screen, and several can be open at once: an equaliser and a
//! compressor side by side, say.
//!
//! They are deferred viewports: each one repaints by itself, when what it
//! shows changes or its meters move, and never makes the main window or the
//! others repaint along with it. Only what is changed by a hand (a click, a
//! key, a drag) or from outside (the engine, the tray, a hotkey) asks every
//! window to look again, since any of them may show it.
//!
//! In the Windows sense they belong to the main window ("owned windows"):
//! they stay above it but not above other programs, have no button of their
//! own on the taskbar, and hide and come back with it when it is minimised.
//! A `WindowLevel` could only put them above every program, which would
//! cover whatever else the user is working in; egui has no word for an
//! owner, so it is set here with the system's own call, while the window is
//! still hidden. To find which native window is which, each starts with a
//! title nobody sees and gets its real one once it has been found.
//!
//! Each remembers where it was, by what it shows (see `Window::place`), in
//! the shared part of the configuration, and opens there again.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2};
use linemix_engine::fx::{Effect, Loudness, Readings};
use linemix_engine::Id;

use super::App;
use crate::core::Core;
use crate::i18n::Strings;
use crate::theme::{self, icon};
use crate::widgets;

/// What a window shows. Opening what is open already brings that window
/// forward instead of opening a second one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Window {
    /// The effect chain of a cable, source, block or output.
    Fx(Id),
    /// The editor of one effect: the chain's owner and the effect's slot.
    Effect(Id, u64),
    /// The switch of a block: which one it is in, its members and keys.
    Switch(Id),
    Cables,
    Settings,
    /// Choosing what to save to a file (see `transfer.rs`).
    Export,
    /// Choosing what to take from a file that was opened.
    Import,
}

impl Window {
    /// Whether it is about something of the live profile only, and so has to
    /// close when another profile becomes live. Virtual cables (and their
    /// effects) and the settings are shared by all.
    pub(super) fn of_profile(self) -> bool {
        match self {
            Window::Fx(id) | Window::Effect(id, _) => id < crate::core::CABLE_FX,
            Window::Switch(_) => true,
            Window::Cables | Window::Settings | Window::Export | Window::Import => false,
        }
    }

    /// The name its place is remembered under (`Config::windows`).
    pub(super) fn place(self) -> String {
        match self {
            Window::Fx(id) => format!("fx:{id}"),
            Window::Effect(id, slot) => format!("effect:{id}:{slot}"),
            Window::Switch(id) => format!("switch:{id}"),
            Window::Cables => "cables".to_owned(),
            Window::Settings => "settings".to_owned(),
            Window::Export => "export".to_owned(),
            Window::Import => "import".to_owned(),
        }
    }

    /// How wide its content is, in points: what each needed as a popup.
    fn width(self, core: &Core) -> f32 {
        match self {
            Window::Fx(_) => 470.0,
            Window::Effect(id, slot) => match core.fx(id).and_then(|chain| chain.slots.iter().find(|s| s.id == slot)) {
                // Equaliser+ shows its four sections side by side over a curve.
                Some(slot) if matches!(slot.effect, Effect::Eq(_) | Effect::Spectral(_)) => 580.0,
                // Four sounds a row; its drawer is beside them.
                Some(slot) if matches!(slot.effect, Effect::Soundboard(_)) => 820.0,
                // A compressor has a curve to show and many knobs: two columns.
                Some(slot) if matches!(slot.effect, Effect::Compressor(_)) => 820.0,
                _ => 500.0,
            },
            Window::Switch(_) => 340.0,
            Window::Cables => 420.0,
            Window::Settings => 640.0,
            Window::Export | Window::Import => 430.0,
        }
    }

    /// Whether it first opens at the right of the main window, under the
    /// buttons that open it, rather than in the middle.
    fn at_right(self) -> bool {
        matches!(self, Window::Cables | Window::Settings)
    }

    /// Whether it shows meters, and so is redrawn while sound moves.
    fn has_meters(self) -> bool {
        matches!(self, Window::Fx(_) | Window::Effect(..))
    }
}

/// What one window keeps for itself between frames, apart from the
/// configuration: what is selected in it, its smoothed meters, half-typed
/// names. The window being drawn has its own swapped into `App::pane`.
#[derive(Default)]
pub(super) struct Pane {
    /// Band of the equaliser or multiband, or echo, on the table.
    pub(super) eq_selected: Option<usize>,
    /// What the effect on screen measured, smoothed for display.
    pub(super) readings: Readings,
    /// Gain reduction of the chain on screen: as read, and as displayed.
    pub(super) raw: Vec<f32>,
    pub(super) reduction: Vec<f32>,
    /// How hard each effect of the chain on screen works, as read twice a
    /// second, and when it was read.
    pub(super) load_raw: Vec<Option<f32>>,
    pub(super) load: Vec<Option<f32>>,
    pub(super) load_read: Option<Instant>,
    /// When a noise print was asked for, and whether the last request came to nothing.
    pub(super) learn_since: Option<Instant>,
    pub(super) learn_failed: bool,
    /// The name being typed for a new effects preset.
    pub(super) preset_name: String,
    /// The file of a plugin from a settings file that the user is being
    /// asked to allow to run.
    pub(super) allow_plugin: Option<String>,
    /// What the drawer of a soundboard shows, and what its search holds.
    pub(super) pad_drawer: Option<super::soundboard::Drawer>,
    pub(super) pad_search: String,
    /// The icons to choose from are unfolded in the settings of a sound.
    pub(super) pad_icons: bool,
    /// The sound to be brought into view: just added, or picked.
    pub(super) pad_reveal: Option<u64>,
    /// The sound last taken away, and where it was, to be put back.
    pub(super) pad_removed: Option<(usize, linemix_engine::fx::Pad)>,
    /// The sounds of the board on screen as the last frame left them: others
    /// there now were put there from elsewhere (a preset, an undo).
    pub(super) pad_ids: Vec<u64>,
    /// How tall what the drawer holds is, as last drawn.
    pub(super) drawer_tall: f32,
    /// How much wider than usual the window is, for a drawer at its side.
    pub(super) drawer: f32,
    /// How tall the content may be before the window has to scroll.
    pub(super) room: f32,
    /// The sound whose tile is being dragged, and where on the tile it was
    /// picked up.
    pub(super) pad_drag: Option<(u64, egui::Vec2)>,
    /// The effect whose row is being dragged in a chain's list, and how far
    /// below the row's top it was picked up.
    pub(super) slot_drag: Option<(u64, f32)>,
    /// The name of a switch being edited, and which switch it is.
    pub(super) switch_name: (Id, String),
    /// Not drawn yet: things that start afresh with a window do so now.
    pub(super) fresh: bool,
    /// It drew a meter this frame.
    pub(super) meters: bool,
    /// When one of its own meters last showed something new.
    meters_moved: Option<Instant>,
    /// It is done (its "Done", its cross, Escape) and closes after this frame.
    pub(super) close: bool,
    /// It is to show something else from the next frame on (the back arrow
    /// of an effect's editor turns it into the list of the chain).
    pub(super) turn_into: Option<Window>,
    /// A text field had the keyboard, or a key was being recorded, when the
    /// last frame ended: Escape then belonged to that, not to the window.
    was_typing: bool,
    was_recording: bool,
    /// The window is being moved by its title bar.
    pub(super) moving: bool,
}

impl Pane {
    fn new() -> Self {
        Self { fresh: true, ..Self::default() }
    }

    /// Take in what the effect on screen measured, `dt` seconds after the
    /// last time.
    pub(super) fn follow_readings(&mut self, raw: &Readings, dt: f32) {
        let before = self.readings;
        let shown = &mut self.readings;
        for (shown, raw) in [(&mut shown.input, raw.input), (&mut shown.output, raw.output), (&mut shown.detector, raw.detector)] {
            *shown = widgets::meter_follow(*shown, raw, dt);
        }
        for (shown, raw) in shown.bands.iter_mut().zip(raw.bands) {
            *shown = reduction_follow(*shown, raw, dt);
        }
        // Pitches are not levels: shown as they are (the note strip holds
        // them over a short gap itself).
        shown.heard_hz = raw.heard_hz;
        shown.played_hz = raw.played_hz;
        // A loudness reading is shown as it came, and stays until the next.
        if raw.loudness.is_some() {
            shown.loudness = raw.loudness;
        }
        // The time it measures goes on in silence too, and moves nothing.
        let timeless = |readings: Readings| Readings { loudness: readings.loudness.map(|loudness| Loudness { seconds: 0.0, ..loudness }), ..readings };
        if timeless(before) != timeless(self.readings) {
            self.meters_moved = Some(Instant::now());
        }
    }

    /// The same for how much each effect of the chain on screen turns the
    /// sound down, as read into `raw`.
    pub(super) fn follow_reduction(&mut self, dt: f32) {
        self.reduction.resize(self.raw.len(), 0.0);
        for (shown, raw) in self.reduction.iter_mut().zip(&self.raw) {
            let before = std::mem::replace(shown, reduction_follow(*shown, *raw, dt));
            if *shown != before {
                self.meters_moved = Some(Instant::now());
            }
        }
    }

    /// Whether its own meters move. They may while those of the main window
    /// rest: before a gate that is shut, on a cable nobody listens to.
    fn meters_move(&self) -> bool {
        self.meters_moved.is_some_and(|at| at.elapsed() < STILL)
    }
}

/// Meters that have shown the same for this long are at rest. Sooner than
/// that they may be: sound comes in blocks, and a frame between two of them
/// finds nothing new.
const STILL: Duration = Duration::from_millis(300);

/// Follow a reduction of `raw` dB from what is `shown`, `dt` seconds later:
/// a peak shows at once, and falls back over a quarter of a second.
fn reduction_follow(shown: f32, raw: f32, dt: f32) -> f32 {
    let next = raw.max(shown * (-dt / 0.25).exp());
    if next < 0.05 { 0.0 } else { next }
}

/// One open window.
pub(super) struct Floating {
    pub(super) key: Window,
    /// Its viewport. It stays the same when the window starts showing
    /// something else, so that the window stays where it is.
    viewport: ViewportId,
    pub(super) pane: Pane,
    /// The native window, once found and handed to the main window.
    hwnd: Option<isize>,
    /// How many frames of the main window have looked for it so far.
    searches: u32,
    /// To be brought forward and given the keyboard when next drawn.
    raise: bool,
    /// The window it was opened from, which it stands beside the first time.
    beside: Option<isize>,
    /// Where it was last seen, in screen pixels.
    seen_at: Option<[i32; 2]>,
    /// The size it is created with, before it has measured its content.
    initial: egui::Vec2,
}

/// Height of a window's own title bar.
const BAR: f32 = 40.0;
/// Room around a window's content.
const MARGIN: f32 = 10.0;
/// After this many frames of the main window without finding a new window,
/// it is shown as it is rather than kept hidden for ever.
const PATIENCE: u32 = 90;

/// The most of the screen's height a window takes; past it, it scrolls.
const TALLEST_SHARE: f32 = 0.8;

/// Meters move this often while sound plays: at the screen's pace in the
/// window being worked in, half that in the others, so that a meter watched
/// beside another program does not look like a slow computer. Steady, either
/// way: every window is drawn without waiting on the others (see `main.rs`).
const METERS: Duration = Duration::from_millis(16);
const METERS_AWAY: Duration = Duration::from_millis(33);
/// While every meter rests at zero (silence): often enough that the first
/// sound shows at once.
const METERS_AT_REST: Duration = Duration::from_millis(50);

/// While something is held with the mouse in one window (a knob turned, a
/// fader pulled), the others show what it changes this often.
const FOLLOW: Duration = Duration::from_millis(50);

/// What a hand did to a window in a frame, as far as the others may show it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Hand {
    Idle,
    /// The mouse is held down in it, or its wheel turns: something may be
    /// changing still.
    Holds,
    /// Let go, or anything else done with the mouse or the keyboard.
    Done,
}

impl Hand {
    pub(super) fn of(input: &egui::InputState) -> Self {
        Self::told(&input.events, input.pointer.any_down(), input.pointer.any_released())
    }

    fn told(events: &[egui::Event], down: bool, released: bool) -> Self {
        use egui::Event::{MouseMoved, MouseWheel, PointerGone, PointerMoved};
        let turns = |event: &egui::Event| matches!(event, MouseWheel { .. });
        let moves = |event: &egui::Event| matches!(event, PointerMoved(_) | MouseMoved(_) | PointerGone);
        if released || events.iter().any(|event| !moves(event) && !turns(event)) {
            Self::Done
        } else if down || events.iter().any(turns) {
            Self::Holds
        } else {
            Self::Idle
        }
    }
}

/// The title a window starts with, by which its native window is found.
fn marker(viewport: ViewportId) -> String {
    format!("OXO LineMix {viewport:?}")
}

impl App {
    /// Whether the main window can be seen: shown, not minimised, not in the tray.
    pub(super) fn main_window_seen(&self) -> bool {
        let main = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
        native::is_visible(main) && !native::is_minimized(main)
    }

    /// Open `key` in a window of its own, or bring it forward if it is open.
    pub(super) fn open_window(&mut self, key: Window, core: &Core) {
        // An in-app menu that led here has done its job.
        self.popup = None;
        if let Some(window) = self.windows.iter_mut().find(|w| w.key == key) {
            window.raise = true;
            let viewport = window.viewport;
            // Not up yet, it takes the keyboard when it comes up.
            if window.hwnd.is_some()
                && let Some(ctx) = self.signals.ctx.get()
            {
                ctx.request_repaint_of(viewport);
            }
            return;
        }
        self.serial += 1;
        let viewport = ViewportId::from_hash_of(("linemix-window", self.serial));
        // Opened from another window: the first time, it stands beside that one.
        let beside = self.drawing.and_then(|drawing| self.windows.iter().find(|w| w.viewport == drawing)).and_then(|w| w.hwnd);
        let width = key.width(core);
        self.windows.push(Floating {
            key,
            viewport,
            pane: Pane::new(),
            hwnd: None,
            searches: 0,
            // A window asked for at start-up, for a look at the interface,
            // must not take the keyboard away from whoever is working.
            raise: std::env::var_os("LINEMIX_SHOW").is_none(),
            beside,
            seen_at: None,
            initial: vec2(width + 2.0 * MARGIN, 240.0),
        });
        if let Some(ctx) = self.signals.ctx.get() {
            ctx.request_repaint_of(ViewportId::ROOT);
        }
    }

    /// Close every window that is about the profile that was live.
    pub(super) fn close_profile_windows(&mut self, core: &mut Core) {
        while let Some(index) = self.windows.iter().position(|w| w.key.of_profile()) {
            self.drop_window(index, core);
        }
    }

    /// Take a window away: remember where it was, hide it at once (the main
    /// window destroys it at its next frame) and stop any key being recorded
    /// in it.
    fn drop_window(&mut self, index: usize, core: &mut Core) {
        self.note_place(index, core);
        let window = self.windows.remove(index);
        if let Some(ctx) = self.signals.ctx.get() {
            // A window not up yet has nothing to hide, and a command to it
            // would make egui invent one (see `repaint_windows`).
            if window.hwnd.is_some() {
                ctx.send_viewport_cmd_to(window.viewport, ViewportCommand::Visible(false));
            }
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        // Whatever the window: this was done for a switch's alone, and a
        // key asked for in the settings or in an effect's window was still
        // awaited after it had closed. The next key pressed anywhere in
        // Windows, a letter typed in another program, became the hotkey.
        if core.recording.take().is_some() {
            self.shared.hotkeys_changed();
        }
    }

    /// Remember where every window is. A window moved by other means than
    /// its title bar (keys, another program) draws no frame for it, so this
    /// is also done whenever the main window closes, hides or exits.
    pub(super) fn note_places(&mut self, core: &mut Core) {
        for index in 0..self.windows.len() {
            self.note_place(index, core);
        }
    }

    /// Remember where window `index` is, if it has moved since last seen.
    /// Returns whether it had.
    fn note_place(&mut self, index: usize, core: &mut Core) -> bool {
        let window = &mut self.windows[index];
        let Some(hwnd) = window.hwnd else { return false };
        let Some([x, y, _, _]) = native::rect(hwnd) else { return false };
        // Not while hidden with the main window, minimised or in the tray;
        // nor while it is being moved: where it ends up is written once.
        if !native::is_visible(hwnd) || native::is_moving(hwnd) || window.seen_at == Some([x, y]) {
            return false;
        }
        window.seen_at = Some([x, y]);
        let place = window.key.place();
        let new = !core.config.windows.contains_key(&place);
        core.config.windows.insert(place, [x, y]);
        if new {
            core.config.forget_lost_places();
        }
        core.touch();
        true
    }

    /// Ask every window, and the main one, to draw again: something they may
    /// all show has changed. `except` is the one that already knows.
    ///
    /// Only windows that are up: asking egui to draw a viewport it has not
    /// been given yet makes it invent one, a bare titled window that flashes
    /// on screen with whatever the main window last drew.
    pub(super) fn repaint_windows(&self, ctx: &egui::Context, except: Option<ViewportId>) {
        let up = self.windows.iter().filter(|w| w.hwnd.is_some()).map(|w| w.viewport);
        for viewport in up.chain(std::iter::once(ViewportId::ROOT)) {
            if Some(viewport) != except {
                ctx.request_repaint_of(viewport);
            }
        }
    }

    /// How soon a window with meters in it is drawn again while they may
    /// move: whether one of its own does now, besides the meters of the
    /// main window, and whether it is worked in.
    pub(super) fn meters_again(&self, own_move: bool, focused: bool) -> Duration {
        let moving = own_move || self.shown.values().any(|level| *level > 0.0);
        match (moving, focused) {
            (true, true) => METERS,
            (true, false) => METERS_AWAY,
            (false, _) => METERS_AT_REST,
        }
    }

    /// The other windows after a frame of `drawn`, in which `hand` was at
    /// work: what it changed there may show in them. At once when it is done,
    /// and now and again while it still turns or pulls something: all of
    /// them with every movement of the mouse would be several times the work
    /// of the window that is looked at.
    pub(super) fn others_follow(&self, ctx: &egui::Context, drawn: ViewportId, hand: Hand) {
        match hand {
            Hand::Idle => {}
            Hand::Done => self.repaint_windows(ctx, Some(drawn)),
            Hand::Holds => {
                let up = self.windows.iter().filter(|w| w.hwnd.is_some()).map(|w| w.viewport);
                for viewport in up.chain(std::iter::once(ViewportId::ROOT)).filter(|viewport| *viewport != drawn) {
                    ctx.request_repaint_after_for(FOLLOW, viewport);
                }
            }
        }
    }

    /// Called in each frame of the main window, after it is drawn: hand new
    /// windows to the main one, place them, and say which windows there are
    /// and how they look. Nothing is shown while the main window is hidden
    /// in the tray: the windows are taken away then, and come back where
    /// they were when it does.
    pub(super) fn window_viewports(&mut self, ctx: &egui::Context) -> Vec<(ViewportId, ViewportBuilder)> {
        let main = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
        let shown = !self.hiding && main != 0 && native::is_visible(main);
        self.hiding = false;
        let shared = self.shared.clone();
        let mut core = shared.core.lock();
        if !shown {
            self.note_places(&mut core);
            for window in &mut self.windows {
                window.hwnd = None;
                window.searches = 0;
                window.raise = false;
            }
            return Vec::new();
        }

        let mut waiting = false;
        for index in 0..self.windows.len() {
            if self.windows[index].hwnd.is_some() {
                self.note_place(index, &mut core);
                continue;
            }
            match native::find_titled(&marker(self.windows[index].viewport)) {
                Some(hwnd) => self.adopt(index, hwnd, main, &core),
                None => {
                    self.windows[index].searches += 1;
                    waiting |= self.windows[index].searches <= PATIENCE;
                }
            }
        }
        if waiting {
            // The new window is made after this frame; look again in the next.
            ctx.request_repaint();
        }

        let strings = crate::i18n::strings(core.config.settings.language);
        let accent = core.config.settings.accent.unwrap_or(theme::DEFAULT_ACCENT);
        if self.icon.as_ref().is_none_or(|(colour, _)| *colour != accent) {
            let icon = egui::IconData { rgba: crate::logo::render_tinted(64, accent), width: 64, height: 64 };
            self.icon = Some((accent, Arc::new(icon)));
        }
        let icon = self.icon.as_ref().map(|(_, icon)| icon.clone());
        self.windows
            .iter()
            .map(|window| {
                let ready = window.hwnd.is_some() || window.searches > PATIENCE;
                let title = if ready { window_title(&core, window.key, strings) } else { marker(window.viewport) };
                let mut builder = ViewportBuilder::default()
                    .with_title(title)
                    .with_decorations(false)
                    .with_resizable(false)
                    .with_taskbar(false)
                    .with_inner_size(window.initial)
                    .with_visible(ready)
                    // Shown without taking the keyboard; a window the user
                    // opened asks for it itself once it is up.
                    .with_active(false);
                if let Some(icon) = &icon {
                    builder = builder.with_icon(icon.clone());
                }
                (window.viewport, builder)
            })
            .collect()
    }

    /// Make the native window of window `index` one of the main window's own,
    /// round its corners, and put it where it was last time, or else in a
    /// good first place. It is still hidden: it is shown afterwards.
    fn adopt(&mut self, index: usize, hwnd: isize, main: isize, core: &Core) {
        native::own(hwnd, main);
        super::round_window_corners(hwnd);
        let window = &self.windows[index];
        let Some([_, _, width, height]) = native::rect(hwnd) else { return };
        let remembered = core.config.windows.get(&window.key.place()).copied();
        let spot = match remembered {
            Some(spot) => spot,
            None => {
                let opener = window.beside.filter(|other| native::is_visible(*other)).and_then(native::rect);
                let others = self.windows.iter().filter(|w| w.hwnd.is_some()).count() as i32;
                let main_rect = native::rect(main).unwrap_or([0, 0, width, height]);
                first_spot(window.key.at_right(), [width, height], main_rect, opener, others, native::scale(main))
            }
        };
        let area = native::work_area([spot[0], spot[1], width, height]);
        let [x, y] = fit([spot[0], spot[1], width, height], area);
        native::move_to(hwnd, x, y);
        let window = &mut self.windows[index];
        window.hwnd = Some(hwnd);
        // Written down once it is up, so that it opens here next time too.
        window.seen_at = None;
        // Drawn again once shown, to take the keyboard if it is to have it.
        if let Some(ctx) = self.signals.ctx.get() {
            ctx.request_repaint_of(window.viewport);
        }
    }

    /// One frame of the window with viewport `viewport`.
    pub(super) fn window_ui(&mut self, ui: &mut Ui, viewport: ViewportId) {
        let ctx = ui.ctx().clone();
        super::frame_census(&ctx, "window");
        let Some(index) = self.windows.iter().position(|w| w.viewport == viewport) else {
            // Closed already; the main window has yet to take it away.
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            return;
        };
        let key = self.windows[index].key;
        let hwnd = self.windows[index].hwnd;
        std::mem::swap(&mut self.pane, &mut self.windows[index].pane);
        self.drawing = Some(viewport);
        let shared = self.shared.clone();
        let mut core = shared.core.lock();
        let strings = crate::i18n::strings(core.config.settings.language);
        let recording = core.recording.is_some();
        // The look may have just been changed in the settings window.
        let look = |core: &Core| {
            let settings = &core.config.settings;
            (settings.theme, settings.accent, settings.language, settings.hints)
        };
        let look_before = look(&core);
        theme::apply(&ctx, look_before.0, look_before.1.unwrap_or(theme::DEFAULT_ACCENT));

        // A click here ends a menu left open in the main window.
        let (pressed, escape) = ctx.input(|i| (i.pointer.any_pressed(), i.key_pressed(egui::Key::Escape)));
        if pressed && self.popup.is_some() {
            self.popup = None;
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        if self.windows[index].raise && hwnd.is_some_and(native::is_visible) {
            self.windows[index].raise = false;
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }

        self.pane.meters = false;
        // Everything in it named after the window, so that two windows
        // never share a scroll position or a field's cursor.
        ui.scope_builder(UiBuilder::new().id_salt(viewport), |ui| self.window_frame(ui, &mut core, strings, key, hwnd));

        // Escape closes the window, unless it was meant for a field being
        // typed in or a key being recorded (see the main window).
        let pane = &mut self.pane;
        if (escape && !pane.was_typing && !recording && !pane.was_recording) || ctx.input(|i| i.viewport().close_requested()) {
            pane.close = true;
        }
        pane.was_typing = ctx.egui_wants_keyboard_input();
        pane.was_recording = core.recording.is_some();
        pane.fresh = false;
        let meters = pane.meters;

        // What a hand changed here may show elsewhere too.
        if !pane.moving {
            self.others_follow(&ctx, viewport, ctx.input(Hand::of));
        }
        if look(&core) != look_before {
            // In the new colours and words at once, not at the next movement.
            ctx.request_repaint();
        }

        self.drawing = None;
        let Some(index) = self.windows.iter().position(|w| w.viewport == viewport) else { return };
        std::mem::swap(&mut self.pane, &mut self.windows[index].pane);
        if self.note_place(index, &mut core) {
            // Being moved, perhaps: look again shortly until it stays put.
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let window = &mut self.windows[index];
        if let Some(next) = window.pane.turn_into.take() {
            match self.windows.iter().position(|w| w.key == next) {
                // Already open somewhere: that one comes forward, this one goes.
                Some(other) => {
                    self.windows[other].raise = true;
                    if self.windows[other].hwnd.is_some() {
                        ctx.request_repaint_of(self.windows[other].viewport);
                    }
                    self.windows[index].pane.close = true;
                }
                // Otherwise this window becomes it, where it stands.
                None => {
                    let window = &mut self.windows[index];
                    window.key = next;
                    window.pane = Pane::new();
                    window.seen_at = None;
                    // The key editor it showed is gone with what it showed.
                    if core.recording.take().is_some() {
                        self.shared.hotkeys_changed();
                    }
                    ctx.request_repaint();
                    ctx.request_repaint_of(ViewportId::ROOT);
                }
            }
        }
        if self.windows[index].pane.close {
            self.drop_window(index, &mut core);
            return;
        }

        // Meters move by themselves while sound plays; nothing else here does.
        let main = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
        if meters && self.any_active && key.has_meters() && !native::is_minimized(main) {
            let own_move = self.windows[index].pane.meters_move();
            ctx.request_repaint_after(self.meters_again(own_move, ctx.input(|i| i.focused)));
        }
        // Saving is the main window's work; make sure it wakes up for it.
        if core.has_unsaved() {
            ctx.request_repaint_after_for(Duration::from_millis(700), ViewportId::ROOT);
        }
    }

    /// The window around the content: background, title bar with its title,
    /// a cross and room to drag it by, and the content below, scrolling when
    /// taller than the screen. The window is as tall as its content.
    fn window_frame(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, key: Window, hwnd: Option<isize>) {
        let ctx = ui.ctx().clone();
        let c = theme::col();
        let full = ctx.content_rect();
        ui.painter().rect_filled(full, CornerRadius::ZERO, c.card);
        let bar = Rect::from_min_max(full.min, pos2(full.right(), full.top() + BAR));
        ui.painter().rect_filled(bar, CornerRadius::ZERO, c.header);
        ui.painter().hline(bar.x_range(), bar.bottom(), Stroke::new(1.0, c.border));

        // The cross, where Windows puts it.
        let cross = Rect::from_min_size(pos2(bar.right() - 6.0 - 40.0, bar.center().y - 15.0), vec2(40.0, 30.0));
        let response = ui.interact(cross, ui.scope_id().with("window-close"), Sense::click());
        let (fill, ink) = if response.hovered() { (c.danger, Color32::WHITE) } else { (Color32::TRANSPARENT, c.text_dim) };
        ui.painter().rect_filled(cross, CornerRadius::same(8), fill);
        ui.painter().text(cross.center(), Align2::CENTER_CENTER, icon::WINDOW_CLOSE, theme::icons(10.5), ink);
        if response.clicked() {
            self.pane.close = true;
        }

        // What else the bar holds: the way back and the switch of an
        // effect's editor, the delay a chain adds.
        let mut left = bar.left() + 14.0;
        let mut right = cross.left() - 8.0;
        match key {
            Window::Effect(id, slot) => {
                let back = Rect::from_min_size(pos2(bar.left() + 8.0, bar.center().y - 14.0), vec2(28.0, 28.0));
                if widgets::icon_button(ui, back, ui.scope_id().with("fx-back"), icon::BACK, 14.0, c.text_dim)
                    .on_hover_text(strings.fx_back)
                    .clicked()
                {
                    self.pane.turn_into = Some(Window::Fx(id));
                }
                left = back.right() + 6.0;
                let enabled = core.fx(id).and_then(|chain| chain.slots.iter().find(|s| s.id == slot)).map(|s| s.enabled);
                if let Some(mut on) = enabled {
                    let switch = Rect::from_min_size(pos2(right - 40.0, bar.center().y - 11.0), vec2(40.0, 22.0));
                    if super::fx::switch_at(ui, switch, ui.scope_id().with("fx-on"), &mut on)
                        && let Some(target) = core.fx_mut(id).and_then(|chain| chain.slots.iter_mut().find(|s| s.id == slot))
                    {
                        target.enabled = on;
                        core.commit();
                        // The keys of a soundboard work while it is on.
                        self.shared.hotkeys_changed();
                    }
                    right = switch.left() - 10.0;
                }
            }
            Window::Fx(id) => {
                if let Some(chain) = core.fx(id) {
                    // As it runs, plugins included; worked out from the
                    // settings while it does not.
                    let latency = core.running_latency_ms(id).unwrap_or_else(|| chain.latency_ms());
                    let cost = if latency > 0.05 {
                        format!("{}  {latency:.1} {}", strings.fx_latency, strings.ms)
                    } else {
                        strings.fx_no_latency.to_owned()
                    };
                    let galley = ui.painter().layout_no_wrap(cost, theme::text(11.5), c.text_faint);
                    let at = pos2(right - galley.size().x, bar.center().y - galley.size().y / 2.0);
                    right = at.x - 12.0;
                    ui.painter().galley(at, galley, c.text_faint);
                }
            }
            _ => {}
        }
        let title = window_title(core, key, strings);
        let galley = widgets::elided(ui, &title, theme::strong(14.0), c.text, (right - left).max(0.0));
        ui.painter().galley(pos2(left, bar.center().y - galley.size().y / 2.0), galley, c.text);
        // The rest of the bar moves the window. It stops short of the
        // controls, so that it can never take a click meant for one of them;
        // words in the bar (the delay of a chain) are not controls.
        let grip_right = if matches!(key, Window::Fx(_)) { cross.left() - 8.0 } else { right + 6.0 };
        let grip = Rect::from_min_max(pos2(left - 6.0, bar.top()), pos2(grip_right, bar.bottom()));
        let grip = ui.interact(grip, ui.scope_id().with("window-grip"), Sense::click_and_drag());
        self.pane.moving = follow(ui, &grip, hwnd);
        if self.pane.moving {
            // To see where it ends up (see `window_ui`).
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // The content, as tall as it needs, but never more than most of the
        // screen: a long list scrolls inside a window that fits.
        let screen_wide = native::work_width(hwnd, ctx.pixels_per_point()).unwrap_or(f32::INFINITY);
        let width = (key.width(core) + self.pane.drawer).min((screen_wide - 2.0 * MARGIN - 8.0).max(320.0));
        let screen = native::work_height(hwnd, ctx.pixels_per_point())
            .unwrap_or_else(|| ctx.input(|i| i.viewport().monitor_size.map_or(900.0, |size| size.y - 60.0)));
        let tallest = (screen * TALLEST_SHARE).max(320.0).min(screen - 16.0);
        let body_max = (tallest - BAR - 2.0 * MARGIN).max(140.0);
        self.pane.room = body_max;
        let body = Rect::from_min_size(pos2(full.left() + MARGIN, bar.bottom() + MARGIN), vec2(width, body_max));
        let shown = ui
            .scope_builder(UiBuilder::new().max_rect(body), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("window-body")
                    .max_height(body_max)
                    .min_scrolled_height(body_max)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                        self.window_content(ui, core, strings, key);
                    })
            })
            .inner;
        let content = shown.content_size.y.min(body_max);
        ui.painter().rect_stroke(full, CornerRadius::ZERO, Stroke::new(1.0, c.border), StrokeKind::Inside);

        let wanted = vec2(width + 2.0 * MARGIN, BAR + 2.0 * MARGIN + content).round();
        let size = full.size();
        // Moved to a smaller screen it gets smaller, and has to stay so in
        // the hand that moves it.
        let moving = hwnd.is_some_and(native::is_moving);
        if let Some(hwnd) = hwnd.filter(|_| moving) {
            let pixels = wanted * ctx.pixels_per_point();
            native::hold_size(hwnd, [pixels.x.round() as i32, pixels.y.round() as i32]);
        }
        if (wanted - size).abs().max_elem() >= 1.0 {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(wanted));
            // Grown past the bottom of the screen, or its side: back it goes,
            // whole on screen. Not while it is moved: it is where the hand has it.
            if let Some(hwnd) = hwnd.filter(|_| !moving)
                && let Some([x, y, _, _]) = native::rect(hwnd)
            {
                let pixels_wide = (wanted.x * ctx.pixels_per_point()).round() as i32;
                let pixels_tall = (wanted.y * ctx.pixels_per_point()).round() as i32;
                let area = native::work_area([x, y, pixels_wide, pixels_tall]);
                let [fit_x, fit_y] = fit([x, y, pixels_wide, pixels_tall], area);
                if [fit_x, fit_y] != [x, y] {
                    native::move_to(hwnd, fit_x, fit_y);
                }
            }
        }
    }

    /// What window `key` shows.
    fn window_content(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, key: Window) {
        match key {
            Window::Fx(id) => self.fx_popup(ui, core, strings, id),
            Window::Effect(id, slot) => self.effect_popup(ui, core, strings, id, slot),
            Window::Switch(id) => self.switch_popup(ui, core, strings, id),
            Window::Cables => self.cables_popup(ui, core, strings),
            Window::Settings => self.settings_popup(ui, core, strings),
            Window::Export => self.export_window(ui, core, strings),
            Window::Import => self.import_window(ui, core, strings),
        }
    }
}

/// What window `key` is called, in its title bar and in Alt+Tab.
fn window_title(core: &Core, key: Window, strings: &Strings) -> String {
    match key {
        Window::Fx(id) => format!("{}  ·  {}", strings.fx, core.name_of(id)),
        Window::Effect(id, slot) => {
            let effect = core.fx(id).and_then(|chain| chain.slots.iter().find(|s| s.id == slot)).map(|s| &s.effect);
            let name = match effect {
                Some(effect) => super::fx::own_name(effect).unwrap_or_else(|| super::fx::effect_name(effect, strings).to_owned()),
                None => strings.fx.to_owned(),
            };
            format!("{name}  ·  {}", core.name_of(id))
        }
        Window::Switch(block) => match core.config.switch_of(block) {
            Some(group) => format!("{}  ·  {}", strings.switch, group.name),
            None => format!("{}  ·  {}", strings.switch, core.name_of(block)),
        },
        Window::Cables => strings.cables.to_owned(),
        Window::Settings => strings.settings.to_owned(),
        Window::Export => strings.export_window.to_owned(),
        Window::Import => strings.import_window.to_owned(),
    }
}

/// Where a window of `size` first opens, in screen pixels: beside the
/// window it was opened from (`opener`) when it fits on that side, or else
/// over the main window, just under its header, in the middle or at the
/// right (`at_right`), a little lower and further for each window already
/// open (`others`) so that none hides another exactly. Rectangles are
/// `[x, y, width, height]`; `scale` is pixels per point.
fn first_spot(at_right: bool, size: [i32; 2], main: [i32; 4], opener: Option<[i32; 4]>, others: i32, scale: f32) -> [i32; 2] {
    let points = |value: f32| (value * scale).round() as i32;
    if let Some([x, y, width, _]) = opener {
        let area = native::work_area([x, y, width, size[1]]);
        let gap = points(8.0);
        let right = x + width + gap;
        if right + size[0] <= area[0] + area[2] {
            return [right, y];
        }
        let left = x - gap - size[0];
        if left >= area[0] {
            return [left, y];
        }
    }
    let step = points(28.0) * (others % 6);
    let top = main[1] + points(76.0) + step;
    let x = if at_right { main[0] + main[2] - points(18.0) - size[0] - step } else { main[0] + (main[2] - size[0]) / 2 + step };
    [x, top]
}

/// Where a window `[x, y, width, height]` goes so that it lies inside the
/// work area `[x, y, width, height]` of a screen: moved in from any edge it
/// crosses; one taller or wider than the area keeps its top or left edge on
/// the area's.
fn fit(rect: [i32; 4], area: [i32; 4]) -> [i32; 2] {
    let along = |start: i32, length: i32, from: i32, room: i32| start.min(from + room - length).max(from);
    [along(rect[0], rect[2], area[0], area[2]), along(rect[1], rect[3], area[1], area[3])]
}

/// Move the window `hwnd` with the mouse once the button goes down on its
/// title bar `grip`. Windows moves it, at once and smoothly, whatever is
/// being drawn meanwhile (see `native::start_move`). Returns true while it
/// is being moved.
pub(super) fn follow(ui: &Ui, grip: &egui::Response, hwnd: Option<isize>) -> bool {
    let Some(hwnd) = hwnd.filter(|hwnd| *hwnd != 0) else {
        // The window is not known yet: egui asks Windows to move it.
        if grip.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        return false;
    };
    if taken(ui, grip) {
        native::start_move(hwnd);
    }
    native::is_moving(hwnd)
}

/// Whether the mouse takes a window by its title bar `grip` in this frame.
pub(super) fn taken(ui: &Ui, grip: &egui::Response) -> bool {
    grip.contains_pointer() && ui.input(pressed_and_held)
}

/// Whether the mouse button went down in this frame and is down still. A tap
/// on a touchpad can be over within one frame, and a window that Windows is
/// asked to move or resize after it would stick to the pointer until the
/// next click.
pub(super) fn pressed_and_held(input: &egui::InputState) -> bool {
    input.pointer.primary_pressed() && input.pointer.primary_down()
}

/// Whether window `hwnd` was moved by the mouse a moment ago, so that a
/// press that came with it is no part of a double click.
pub(super) fn just_moved(hwnd: isize) -> bool {
    native::just_moved(hwnd)
}

/// The few calls into Windows that the windows need and egui does not offer.
mod native {
    use std::sync::Mutex;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use std::time::{Duration, Instant};

    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GWLP_HWNDPARENT, GetCursorPos, GetWindowRect, GetWindowTextW, IsIconic, IsWindowVisible, SWP_NOACTIVATE,
        GetClientRect, HTCAPTION, PostMessageW, SWP_NOSIZE, WINDOWPOS, WM_DPICHANGED, WM_WINDOWPOSCHANGING, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WM_EXITSIZEMOVE, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_NCLBUTTONDOWN,
    };
    use windows::core::BOOL;

    fn handle(hwnd: isize) -> HWND {
        HWND(hwnd as *mut _)
    }

    /// The window of this thread titled `title`.
    pub(super) fn find_titled(title: &str) -> Option<isize> {
        struct Search {
            title: Vec<u16>,
            found: Option<isize>,
        }
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
            let search = unsafe { &mut *(data.0 as *mut Search) };
            let mut text = [0u16; 128];
            let length = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
            if text[..length] == search.title[..] {
                search.found = Some(hwnd.0 as isize);
                return false.into();
            }
            true.into()
        }
        let mut search = Search { title: title.encode_utf16().collect(), found: None };
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(visit), LPARAM(&mut search as *mut Search as isize));
        }
        search.found
    }

    /// Make `owner` the owner of `hwnd`.
    pub(super) fn own(hwnd: isize, owner: isize) {
        unsafe {
            SetWindowLongPtrW(handle(hwnd), GWLP_HWNDPARENT, owner);
        }
    }

    /// The window Windows is moving for us, and where it stood then.
    struct Moving {
        hwnd: isize,
        from: [i32; 2],
        /// The size it is to have meanwhile, if it was given one on the way.
        size: Option<[i32; 2]>,
    }

    static MOVING: Mutex<Option<Moving>> = Mutex::new(None);
    /// The window last moved by the mouse, and when the move ended.
    static MOVED: Mutex<Option<(isize, Instant)>> = Mutex::new(None);

    /// Our number for the watch on a window's messages.
    const MOVER: usize = 0x4C4D_4D56;

    fn cursor() -> Option<POINT> {
        let mut at = POINT::default();
        unsafe { GetCursorPos(&mut at) }.ok()?;
        Some(at)
    }

    /// Two numbers in one message parameter, as mouse messages carry them.
    fn packed(x: i32, y: i32) -> LPARAM {
        LPARAM(((y as u16 as isize) << 16) | x as u16 as isize)
    }

    /// Let Windows move `hwnd` with the mouse, as if the button had gone
    /// down on a title bar of its own: the window follows the cursor
    /// smoothly, however busy drawing is. While it does, Windows keeps the
    /// mouse to itself; the button coming up is then told to the window
    /// here (see `watch`), or the program would think it still held.
    pub(super) fn start_move(hwnd: isize) {
        let (Some(at), Some([x, y, _, _])) = (cursor(), rect(hwnd)) else { return };
        // Setting the same watch again on a window only renews it.
        if !unsafe { SetWindowSubclass(handle(hwnd), Some(watch), MOVER, 0) }.as_bool() {
            return;
        }
        *MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Moving { hwnd, from: [x, y], size: None });
        unsafe {
            let _ = ReleaseCapture();
            let _ = PostMessageW(Some(handle(hwnd)), WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), packed(at.x, at.y));
        }
    }

    /// Keep `hwnd` at an inner size of `inner` pixels while it is moved.
    ///
    /// Windows moves a window with the size it had when the move began: with
    /// every movement of the mouse it puts that size back. A window that
    /// becomes smaller on the way, on a smaller screen, was then given the
    /// one size and the other in turn, and shook for as long as it was held.
    pub(super) fn hold_size(hwnd: isize, inner: [i32; 2]) {
        let mut client = RECT::default();
        let (Some([_, _, width, height]), Ok(())) = (rect(hwnd), unsafe { GetClientRect(handle(hwnd), &mut client) }) else { return };
        let frame = [width - (client.right - client.left), height - (client.bottom - client.top)];
        let mut moving = MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(moving) = moving.as_mut().filter(|moving| moving.hwnd == hwnd) {
            moving.size = Some([inner[0] + frame[0], inner[1] + frame[1]]);
        }
    }

    /// Whether Windows is moving `hwnd` for us.
    pub(super) fn is_moving(hwnd: isize) -> bool {
        MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().is_some_and(|moving| moving.hwnd == hwnd)
    }

    /// Whether `hwnd` was moved by the mouse within the last second.
    pub(super) fn just_moved(hwnd: isize) -> bool {
        MOVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some_and(|(moved, when)| moved == hwnd && when.elapsed() < Duration::from_secs(1))
    }

    /// The watch on a window's messages: when Windows has finished moving
    /// it, the window hears where the pointer is and that the button is up,
    /// as it would have without Windows in between.
    unsafe extern "system" fn watch(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
        // Heard here, the button came up without Windows moving the window:
        // while it does, it keeps that to itself.
        if message == WM_LBUTTONUP {
            MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take_if(|moving| moving.hwnd == hwnd.0 as isize);
        }
        // The size it was given on the way, in place of the one Windows puts
        // back (see `hold_size`).
        if message == WM_WINDOWPOSCHANGING {
            let size = {
                let moving = MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                moving.as_ref().filter(|moving| moving.hwnd == hwnd.0 as isize).and_then(|moving| moving.size)
            };
            let asked = lparam.0 as *mut WINDOWPOS;
            if let Some([width, height]) = size
                && !asked.is_null()
                && !unsafe { (*asked).flags }.contains(SWP_NOSIZE)
            {
                unsafe { ((*asked).cx, (*asked).cy) = (width, height) };
            }
        }
        // On a screen of another scale it takes that scale's size first.
        if message == WM_DPICHANGED
            && let Some(moving) = MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_mut().filter(|moving| moving.hwnd == hwnd.0 as isize)
        {
            moving.size = None;
        }
        if message == WM_EXITSIZEMOVE {
            let ended = {
                let mut moving = MOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                moving.take_if(|moving| moving.hwnd == hwnd.0 as isize)
            };
            if let Some(ended) = ended {
                if rect(hwnd.0 as isize).is_some_and(|[x, y, _, _]| [x, y] != ended.from) {
                    *MOVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((ended.hwnd, Instant::now()));
                }
                if let Some(mut at) = cursor() {
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut at);
                        let _ = PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), packed(at.x, at.y));
                        let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), packed(at.x, at.y));
                    }
                }
            }
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    /// Where a window is: `[x, y, width, height]` in screen pixels.
    pub(super) fn rect(hwnd: isize) -> Option<[i32; 4]> {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(handle(hwnd), &mut rect) }.ok()?;
        Some([rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top])
    }

    /// Move a window, keeping its size, place in the pile and the keyboard where they are.
    pub(super) fn move_to(hwnd: isize, x: i32, y: i32) {
        unsafe {
            let _ = SetWindowPos(handle(hwnd), None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub(super) fn is_visible(hwnd: isize) -> bool {
        hwnd != 0 && unsafe { IsWindowVisible(handle(hwnd)) }.as_bool()
    }

    pub(super) fn is_minimized(hwnd: isize) -> bool {
        hwnd != 0 && unsafe { IsIconic(handle(hwnd)) }.as_bool()
    }

    /// Pixels per point of a window's screen.
    pub(super) fn scale(hwnd: isize) -> f32 {
        match unsafe { GetDpiForWindow(handle(hwnd)) } {
            0 => 1.0,
            dpi => dpi as f32 / 96.0,
        }
    }

    /// The work area (the screen less the taskbar) of the screen nearest to
    /// `[x, y, width, height]`, in the same form.
    pub(super) fn work_area(rect: [i32; 4]) -> [i32; 4] {
        let rect = RECT { left: rect[0], top: rect[1], right: rect[0] + rect[2], bottom: rect[1] + rect[3] };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let found = unsafe { GetMonitorInfoW(MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool();
        let work = if found { info.rcWork } else { rect };
        [work.left, work.top, work.right - work.left, work.bottom - work.top]
    }

    /// The work area of the screen a window is on, `[width, height]` in
    /// points. The beginning of its title bar says which: by the whole of it
    /// a window across two screens could belong to the larger one only as
    /// long as it is large, and be made smaller and larger again for ever.
    fn work_size(hwnd: isize, pixels_per_point: f32) -> Option<[f32; 2]> {
        /// Less than any window is wide, in points.
        const BEGINNING: f32 = 240.0;
        let [x, y, _, _] = rect(hwnd)?;
        let [_, _, across, down] = work_area([x, y, (BEGINNING * pixels_per_point) as i32, (super::BAR * pixels_per_point) as i32]);
        Some([across as f32 / pixels_per_point, down as f32 / pixels_per_point])
    }

    pub(super) fn work_height(hwnd: Option<isize>, pixels_per_point: f32) -> Option<f32> {
        work_size(hwnd?, pixels_per_point).map(|[_, height]| height)
    }

    pub(super) fn work_width(hwnd: Option<isize>, pixels_per_point: f32) -> Option<f32> {
        work_size(hwnd?, pixels_per_point).map(|[width, _]| width)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};
        use windows::core::w;

        #[test]
        fn a_window_given_a_size_while_it_is_moved_keeps_it() {
            let window = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("moved"), WS_POPUP, 10, 20, 640, 800, None, None, None, None) }.unwrap();
            let hwnd = window.0 as isize;
            assert!(unsafe { SetWindowSubclass(window, Some(watch), MOVER, 0) }.as_bool());
            // As Windows does it with every movement of the mouse: to the new
            // place, with the size the window had when the move began.
            let windows_moves = |x: i32, y: i32| unsafe { SetWindowPos(window, None, x, y, 640, 800, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
            let resized = |width: i32, height: i32| {
                let [x, y, _, _] = rect(hwnd).unwrap();
                unsafe { SetWindowPos(window, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
            };
            // Not being moved, any size asked for is taken.
            hold_size(hwnd, [640, 500]);
            windows_moves(30, 40);
            assert_eq!(rect(hwnd), Some([30, 40, 640, 800]));
            *MOVING.lock().unwrap() = Some(Moving { hwnd, from: [30, 40], size: None });
            windows_moves(50, 60);
            assert_eq!(rect(hwnd), Some([50, 60, 640, 800]));
            // On the smaller screen: made smaller, and moved on.
            hold_size(hwnd, [640, 500]);
            resized(640, 500);
            for step in 0..20 {
                windows_moves(60 + step, 70);
                assert_eq!(rect(hwnd), Some([60 + step, 70, 640, 500]));
            }
            // Back on the larger one.
            hold_size(hwnd, [640, 780]);
            windows_moves(50, 60);
            assert_eq!(rect(hwnd), Some([50, 60, 640, 780]));
            // Let go: it is free again.
            MOVING.lock().unwrap().take();
            windows_moves(70, 80);
            assert_eq!(rect(hwnd), Some([70, 80, 640, 800]));
            unsafe { DestroyWindow(window) }.unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Hand, Loudness, Pane, Readings, Window, fit, pressed_and_held};

    #[test]
    fn the_meters_of_a_window_rest_when_they_show_the_same() {
        // What it takes to notice that they moved within this frame.
        let moved = |pane: &mut Pane| pane.meters_moved.take().is_some();
        let mut pane = Pane::default();
        let silence = Readings { loudness: Some(Loudness::default()), ..Readings::default() };
        pane.follow_readings(&silence, 0.016);
        assert!(moved(&mut pane) && !pane.meters_move());
        // Speech before a gate that is shut: nothing comes out, and the
        // level it decides by moves.
        for level in [0.004, 0.006, 0.005] {
            pane.follow_readings(&Readings { detector: level, ..silence }, 0.016);
            assert!(pane.meters_move() && moved(&mut pane));
        }
        // Silence: down to nothing in a second and a half, and then still,
        // though the loudness meter counts the time and the gate stays shut.
        pane.raw = vec![60.0, 0.0];
        pane.follow_reduction(0.016);
        assert!(moved(&mut pane));
        for frame in 0..200 {
            let loudness = Some(Loudness { seconds: frame as f32 * 0.016, ..Loudness::default() });
            pane.follow_readings(&Readings { loudness, ..silence }, 0.016);
            pane.follow_reduction(0.016);
            assert!(!moved(&mut pane) || frame < 100, "frame {frame}");
        }
        assert_eq!((pane.readings.detector, &pane.reduction[..]), (0.0, &[60.0, 0.0][..]));
        // A reduction that is over falls back to nothing.
        pane.raw = vec![0.0, 0.0];
        pane.follow_reduction(0.016);
        assert!(moved(&mut pane) && pane.reduction[0] > 50.0);
        (0..200).for_each(|_| pane.follow_reduction(0.016));
        assert!(moved(&mut pane) && pane.reduction == [0.0, 0.0]);
        pane.follow_reduction(0.016);
        assert!(!moved(&mut pane));
    }

    #[test]
    fn a_knob_being_turned_is_told_from_one_let_go_of() {
        use egui::{Event, PointerButton, pos2, vec2};
        let moved = Event::PointerMoved(pos2(3.0, 4.0));
        let button = |pressed| Event::PointerButton { pos: pos2(3.0, 4.0), button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Default::default(),
        };
        // The mouse passing over changes nothing in the other windows.
        assert_eq!(Hand::told(&[], false, false), Hand::Idle);
        assert_eq!(Hand::told(&[moved.clone(), Event::PointerGone], false, false), Hand::Idle);
        // Pressed, held, let go.
        assert_eq!(Hand::told(&[button(true)], true, false), Hand::Done);
        assert_eq!(Hand::told(std::slice::from_ref(&moved), true, false), Hand::Holds);
        assert_eq!(Hand::told(&[], true, false), Hand::Holds);
        assert_eq!(Hand::told(&[moved.clone(), button(false)], false, true), Hand::Done);
        // The wheel over a knob, and something typed.
        assert_eq!(Hand::told(std::slice::from_ref(&wheel), false, false), Hand::Holds);
        assert_eq!(Hand::told(&[wheel, Event::Text("5".into())], false, false), Hand::Done);
    }

    #[test]
    fn a_tap_that_is_over_within_one_frame_moves_no_window() {
        use egui::{Event, PointerButton, RawInput, pos2};
        let at = pos2(3.0, 4.0);
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let ctx = egui::Context::default();
        // Whether a frame has a press in it, and whether that moves a window.
        let frame = |events: Vec<Event>| {
            let mut seen = (false, false);
            let mut output = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                seen = ui.input(|i| (i.pointer.primary_pressed(), pressed_and_held(i)));
            });
            // Nothing is painted here, so nobody takes the textures.
            output.textures_delta.clear();
            seen
        };
        assert_eq!(frame(vec![Event::PointerMoved(at), button(true), button(false)]), (true, false));
        // Pressed, held, let go: begun once, as it goes down.
        assert_eq!(frame(vec![button(true)]), (true, true));
        assert_eq!(frame(vec![Event::PointerMoved(pos2(5.0, 6.0))]), (false, false));
        assert_eq!(frame(vec![button(false)]), (false, false));
    }

    #[test]
    fn a_window_inside_the_screen_stays_where_it_is() {
        assert_eq!(fit([100, 120, 400, 300], [0, 0, 1920, 1040]), [100, 120]);
    }

    #[test]
    fn a_window_off_every_screen_comes_back_onto_the_nearest() {
        // Remembered on a second screen that is no longer there, to the right.
        assert_eq!(fit([2500, 300, 400, 300], [0, 0, 1920, 1040]), [1520, 300]);
        // Above and to the left of everything.
        assert_eq!(fit([-900, -500, 400, 300], [0, 0, 1920, 1040]), [0, 0]);
        // Half under the taskbar.
        assert_eq!(fit([600, 900, 400, 300], [0, 0, 1920, 1040]), [600, 740]);
    }

    #[test]
    fn a_window_on_a_screen_left_of_the_main_one_is_fitted_there() {
        assert_eq!(fit([-1700, 100, 400, 300], [-1600, 0, 1600, 860]), [-1600, 100]);
    }

    #[test]
    fn a_window_taller_than_the_screen_keeps_its_top_on_it() {
        assert_eq!(fit([50, -40, 400, 1200], [0, 0, 1920, 1040]), [50, 0]);
    }

    #[test]
    fn places_are_named_by_what_the_window_shows() {
        assert_eq!(Window::Fx(12).place(), "fx:12");
        assert_eq!(Window::Effect(12, 3).place(), "effect:12:3");
        assert_eq!(Window::Switch(7).place(), "switch:7");
        assert_eq!(Window::Cables.place(), "cables");
        assert_eq!(Window::Settings.place(), "settings");
    }

    #[test]
    fn only_windows_about_the_live_profile_close_with_it() {
        let cable_chain = crate::core::CABLE_FX + 2;
        assert!(Window::Fx(5).of_profile());
        assert!(Window::Effect(5, 1).of_profile());
        assert!(Window::Switch(9).of_profile());
        assert!(!Window::Fx(cable_chain).of_profile());
        assert!(!Window::Effect(cable_chain, 1).of_profile());
        assert!(!Window::Cables.of_profile());
        assert!(!Window::Settings.of_profile());
    }
}
