//! The main window: sources on the left, outputs on the right, cables between.

mod blocks;
mod eq;
mod fx;
mod profiles;
mod floating;
mod soundboard;
mod switches;
mod transfer;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use egui::epaint::CubicBezierShape;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2, pos2,
    vec2,
};
use linemix_engine::{
    AppInfo, ChannelMode, DeviceInfo, Flow, FormFactor, Id, Levels, ListenStatus, MAX_LATENCY_MS, MIN_LATENCY_MS,
    NodeStatus,
    SinkKind, SourceKind, apps, list_devices,
};

use crate::cables::{CableState, Cables, DRIVER_URL};
use crate::config::{
    Attached, Attachment, CableQuality, Dropped, HotkeyMode, Language, MAX_CABLES, grabbed_cable, newest_first,
};
use crate::core::Core;
use crate::hotkeys::{self, Refusal};
use crate::i18n::{self, Strings};
use crate::platform::{Shared, Signals};
use crate::theme::{self, icon};
use crate::widgets::{self, ButtonKind};
use crate::autostart;
use floating::{Floating, Pane, Window};

const HEADER_HEIGHT: f32 = 56.0;
const CARD_HEIGHT: f32 = 88.0;
const CARD_GAP: f32 = 10.0;
const PORT_RADIUS: f32 = 7.0;
/// Height of the row with a column's title and its "+" button.
const COLUMN_TITLE: f32 = 30.0;
/// Room left under the last card, so that it can be scrolled clear of the edge.
const SHEET_MARGIN: f32 = 24.0;
/// Height of a block card; see `blocks.rs`.
const BLOCK_CARD: f32 = blocks::BLOCK_HEIGHT;
/// How close to the top or bottom edge of the view a drag starts scrolling it.
const EDGE_ZONE: f32 = 56.0;
/// Fastest scroll while dragging, in points per second.
const EDGE_SPEED: f32 = 900.0;

/// The small menus that open inside the main window, one at a time, and
/// close at a click elsewhere. What has a title and stays open while the
/// user works has a window of its own instead (see `floating.rs`).
#[derive(Clone, Copy, PartialEq)]
enum Popup {
    AddSource,
    AddSink,
    /// Options of a source or sink.
    Node(Id),
    /// Options of a cable.
    Link(Id),
    /// Which of the cables at a connection dot to take away: the dot's
    /// owner, and whether it is the input side of a block.
    Ports(Id, bool),
    /// The profiles, under the chip in the title bar.
    Profiles,
    /// What to put in place of a source or output: another device.
    Replace(Id),
}

impl Popup {
    /// Whether the popup is about something of the live profile only, and
    /// so has to close when another profile becomes live. The profiles are
    /// shared by all.
    fn of_profile(self) -> bool {
        self != Popup::Profiles
    }
}

/// Something `LINEMIX_SHOW` asks to have open at start-up; a window comes
/// with the part of the variable that asked for it, which may say more.
enum AtStart {
    Menu(Popup),
    Window(Window, String),
}

/// The parts of `LINEMIX_SHOW`, which names what to open at start-up for a
/// look at the interface without a hand on the mouse. Several windows can
/// be asked for at once, separated by `;` (`fx:3;effect:3:1;effect:3:2`).
fn show_parts() -> Vec<String> {
    let wanted = std::env::var("LINEMIX_SHOW").unwrap_or_default();
    wanted.split(';').filter(|part| !part.is_empty()).map(str::to_owned).collect()
}

/// Whether `button` was clicked this frame with the pointer over `rect`, and
/// over nothing floating above it (a popup, say) or clipped away.
fn clicked_on(ui: &Ui, rect: Rect, button: PointerButton) -> bool {
    ui.input(|i| i.pointer.button_clicked(button)) && ui.rect_contains_pointer(rect)
}

/// Where a cable's control pill is: `t` along the cable (0 at its start),
/// `aside` points above (negative) or below it, and whether it is shrunk to
/// its icon for want of room.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PillSpot {
    t: f32,
    aside: f32,
    compact: bool,
}

/// Whether `chain` holds a plugin from a file that is not allowed to run
/// yet: its line is not as it was meant to sound until somebody says yes.
pub(crate) fn waiting_plugin(chain: &linemix_engine::ChainSpec) -> bool {
    chain.slots.iter().any(|slot| slot.enabled && matches!(&slot.effect, linemix_engine::Effect::Plugin(spec) if spec.blocked))
}

/// The folded rows of a source's menu.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeFold {
    Pair,
    Channels,
    Fallback,
    ProgramSound,
}

/// The width of a pill shrunk to its icon (as tall as a full one).
const COMPACT_PILL: f32 = 28.0;

/// How far a popup's scroll area reaches past what it scrolls, into the
/// frame's right margin, where its bar runs.
const POPUP_BAR_ROOM: f32 = 9.0;

/// Whether `button` went down this frame with the pointer over `rect`.
fn pressed_on(ui: &Ui, rect: Rect, button: PointerButton) -> bool {
    ui.input(|i| i.pointer.button_pressed(button)) && ui.rect_contains_pointer(rect)
}

/// The right button held down on a connection dot that has cables on it.
struct Hold {
    dot: Id,
    input_side: bool,
    /// Where the pointer was when the button went down.
    origin: Pos2,
    /// What is attached at the dot, newest first.
    list: Vec<Attachment>,
    /// With several cables, a small card for each (same order), next to the
    /// pointer: resting on one takes that cable.
    cards: Vec<Rect>,
    dwell: Dwell,
    /// The cable that has been taken off the dot and is being carried.
    grabbed: Option<Attachment>,
}

/// How far the pointer must go with the button held for it to be a drag
/// rather than a click.
const DRAG_START: f32 = 5.0;

/// Time resting on a card, in seconds, that takes its cable.
const DWELL: f64 = 0.5;

/// Which card the pointer has been resting on, and since when.
#[derive(Clone, Copy, Default)]
struct Dwell {
    on: Option<usize>,
    since: f64,
}

impl Dwell {
    /// Tell it where the pointer is (`over`: the card under it) at time
    /// `now`. Returns the card once the pointer has stayed on it long enough;
    /// moving to another card, or off them, starts the wait again.
    fn update(&mut self, now: f64, over: Option<usize>) -> Option<usize> {
        if over != self.on {
            self.on = over;
            self.since = now;
        }
        self.on.filter(|_| now - self.since >= DWELL)
    }

    /// The card being rested on and how far along (0 to 1) it is.
    fn progress(&self, now: f64) -> Option<(usize, f32)> {
        self.on.map(|card| (card, ((now - self.since) / DWELL).clamp(0.0, 1.0) as f32))
    }
}

/// Where the small cards of `count` cables go: in a column beside the
/// pointer at `origin` (more columns outward if a column cannot hold them
/// all), on the side that has room, all inside `window`.
fn dwell_cards(origin: Pos2, count: usize, window: Rect) -> Vec<Rect> {
    const WIDTH: f32 = 156.0;
    const HEIGHT: f32 = 28.0;
    const GAP: f32 = 6.0;
    const REACH: f32 = 14.0;
    const MARGIN: f32 = 6.0;
    let fitting = ((window.height() - 2.0 * MARGIN + GAP) / (HEIGHT + GAP)).floor().max(1.0) as usize;
    let per_column = fitting.min(8).min(count.max(1));
    let columns = count.div_ceil(per_column);
    let span = columns as f32 * (WIDTH + GAP);
    let to_right = origin.x + REACH + span <= window.right() - MARGIN || origin.x - REACH - span < window.left() + MARGIN;
    (0..count)
        .map(|index| {
            let (column, row) = (index / per_column, index % per_column);
            let in_column = per_column.min(count - column * per_column);
            let total = in_column as f32 * HEIGHT + (in_column - 1) as f32 * GAP;
            let top = (origin.y - total / 2.0).clamp(window.top() + MARGIN, (window.bottom() - MARGIN - total).max(window.top() + MARGIN));
            let step = column as f32 * (WIDTH + GAP);
            let left = if to_right { origin.x + REACH + step } else { origin.x - REACH - WIDTH - step };
            Rect::from_min_size(pos2(left, top + row as f32 * (HEIGHT + GAP)), vec2(WIDTH, HEIGHT))
        })
        .collect()
}

/// Where the pointer may wander while choosing among cards without that
/// counting as dragging away: the cards, the spot the button went down on,
/// and a little around them.
fn choosing_zone(origin: Pos2, cards: &[Rect]) -> Rect {
    cards.iter().fold(Rect::from_center_size(origin, Vec2::ZERO), |zone, card| zone.union(*card)).expand(16.0)
}

/// Height of the scrolling sheet: its tallest column plus a margin. A column
/// is its cards with the gaps between them; an empty column of sources or
/// outputs shows a box instead, an empty column of blocks nothing.
fn sheet_height(sources: usize, sinks: usize, blocks: usize) -> f32 {
    let column = |count: usize, card: f32, empty: f32| {
        if count == 0 { empty } else { count as f32 * (card + CARD_GAP) - CARD_GAP }
    };
    let tallest = column(sources, CARD_HEIGHT, EMPTY_BOX).max(column(sinks, CARD_HEIGHT, EMPTY_BOX)).max(column(blocks, BLOCK_CARD, 0.0));
    tallest + SHEET_MARGIN
}

/// Height of the box shown in place of an empty column.
const EMPTY_BOX: f32 = 120.0;

/// How far to scroll this frame (positive: the sheet moves down, showing
/// what is above) while something is being dragged with the pointer at
/// height `y` in a view spanning `top` to `bottom`. Nothing in the middle;
/// within `EDGE_ZONE` of an edge, faster the closer, up to `EDGE_SPEED`;
/// at or beyond the edge, as fast as it goes.
fn edge_scroll(y: f32, top: f32, bottom: f32, dt: f32) -> f32 {
    let toward = |distance: f32| ((EDGE_ZONE - distance) / EDGE_ZONE).clamp(0.0, 1.0);
    let up = toward(y - top);
    let down = toward(bottom - y);
    (up - down) * EDGE_SPEED * dt
}

/// Where the drag hint of `size` goes in `window`, and whether it found free
/// room there: the middle of the window's width and of the space between the
/// lowest card and the bottom. Without enough room it is put at the very
/// bottom, which is not free, so the caller gives it a backing.
fn hint_spot(window: Rect, lowest_card: f32, size: Vec2) -> (Pos2, bool) {
    const MARGIN: f32 = 14.0;
    let free_top = lowest_card + MARGIN;
    let free_bottom = window.bottom() - MARGIN;
    let fits = free_bottom - free_top >= size.y + 2.0 * MARGIN;
    let y = if fits { (free_top + free_bottom) / 2.0 } else { free_bottom - size.y / 2.0 - 8.0 };
    (pos2(window.center().x, y), fits)
}

/// A hover hint of two lines: what a control is, and a dimmer line about the
/// extra buttons that work on it.
fn hover_hint(response: &egui::Response, text: &str, extra: &str) {
    // Not while a button is held: the hint would cover what the press shows
    // (the cables to choose from, the cable being carried).
    if response.ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    response.clone().on_hover_ui(|ui| {
        ui.label(text);
        ui.label(egui::RichText::new(extra).font(theme::text(11.5)).color(theme::col().text_dim));
    });
}

/// Ask Windows 11 to round the corners of our frameless window, as it does
/// for framed ones. Older systems ignore the request.
fn round_window_corners(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    let preference = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const _ as *const _,
            size_of_val(&preference) as u32,
        );
    }
}

/// A card on its way to where it belongs: cards never jump, they are
/// pulled into place by a spring that overshoots a little.
#[derive(Clone, Copy, Default)]
struct Motion {
    /// The card's place in its column when it was last drawn.
    index: usize,
    /// How far it is drawn from that place.
    offset: Vec2,
    velocity: Vec2,
}

/// A card picked up with the mouse, to be put somewhere else in its column.
struct Grab {
    id: Id,
    /// Where the pointer and the card were when it was picked up.
    pointer: Pos2,
    card: Pos2,
}

/// A cable being drawn with the mouse.
struct Drag {
    node: Id,
    from_source: bool,
}

pub struct App {
    shared: Arc<Shared>,
    signals: Arc<Signals>,
    /// The two layers of the wordmark: white, and the one painted in the
    /// accent colour.
    wordmark: [egui::TextureHandle; 2],
    devices: Vec<DeviceInfo>,
    apps: Vec<AppInfo>,
    levels: Levels,
    /// Meter values as displayed (with fall-back smoothing).
    shown: HashMap<Id, f32>,
    /// When the meters last moved on, in egui's seconds.
    meters_at: f64,
    status: HashMap<Id, NodeStatus>,
    /// Where each node's connector is on screen this frame. For a block
    /// this is its outgoing side; `ports_in` has the side a source plugs into.
    ports: HashMap<Id, Pos2>,
    /// Every connection dot as it was drawn in the last frame.
    dots_before: Vec<Pos2>,
    ports_in: HashMap<Id, Pos2>,
    cards: HashMap<Id, Rect>,
    motion: HashMap<Id, Motion>,
    grab: Option<Grab>,
    /// Where along its cable each control pill belongs, and where it is
    /// drawn while sliding there (0 = at the source, 1 = at the output).
    /// Where each cable's control pill stands: how far along the cable, and
    /// how far above or below it when the cable has no room of its own; and
    /// where it is drawn, gliding there.
    pill_spots: HashMap<Id, PillSpot>,
    pill_shown: HashMap<Id, (f32, f32)>,
    drag: Option<Drag>,
    /// A connection dot the right button went down on this frame, and
    /// whether it is the input side of a block.
    press: Option<(Id, bool)>,
    /// The right button held down on a dot with cables on it.
    hold: Option<Hold>,
    /// Cards that can take the cable end being carried, lit while it is
    /// over them.
    targets: std::collections::HashSet<Id>,
    popup: Option<Popup>,
    /// Where the open popup is anchored and the area it covered last frame.
    popup_anchor: Pos2,
    popup_rect: Rect,
    /// A popup that was closed by the current mouse press, so the release
    /// of that same press does not immediately reopen it.
    just_closed: Option<Popup>,
    /// What to open as soon as there is a frame to open it in, named in the
    /// environment (`LINEMIX_SHOW`, see `show_parts`): `fx:<id>`,
    /// `effect:<id>:<slot>`, `settings`, `cables`, `switch:<block id>` (each
    /// in its own window), `menu:<id>` (the menu of a card),
    /// `profiles[:key|:delete]` (the profile menu, on one of its pages);
    /// `fx:<id>:pick[:<words>]` also opens the effect picker, with those
    /// words already searched for.
    show_at_start: Vec<AtStart>,
    /// What the profile menu shows, and the name being typed in it.
    profile_menu: profiles::Menu,
    profile_name: String,
    /// The profile that was live last frame: when another one is, what
    /// belonged to the old one closes.
    profile_seen: Id,
    /// Where the profile chip is this frame, for the profile menu to hang from.
    profile_chip: Rect,
    /// A text field had the keyboard when the last frame ended.
    was_typing: bool,
    rename: String,
    /// The source or output of one of the cables whose name is being typed
    /// in its menu: the cable takes the name when the typing is over (it is
    /// plugged in again under it, which is not to happen at every letter).
    cable_named: Option<Id>,
    /// The line or profile whose name is being typed in its menu, and the
    /// name it had before: what an emptied box or Escape puts back.
    rename_was: Option<(Id, String)>,
    /// Cable names being edited, by cable id.
    cable_names: HashMap<u32, String>,
    /// Whether the cable driver was found, and when that was last checked.
    driver: (bool, f64),
    /// The equaliser editors show their bands as sliders rather than on the
    /// curve, and draw the phase on the curve.
    eq_sliders: bool,
    /// The channel strip's fine tuning is unfolded.
    strip_fine: bool,
    /// The guitar amp's finer knobs are unfolded.
    amp_fine: bool,
    /// The voice synth's finer knobs are unfolded.
    synth_fine: bool,
    /// The impulse response's finer settings are unfolded.
    impulse_fine: bool,
    eq_phase: bool,
    /// A file dialog that is open, and what the last import did.
    import: Option<fx::PendingImport>,
    import_report: Option<fx::ImportReport>,
    /// A file read whose plugins LineMix can do itself, waiting for the
    /// user's choice.
    import_choice: Option<fx::ImportChoice>,
    /// For A/B in effect windows: the version not in use, by line and slot.
    ab: HashMap<(Id, u64), fx::AbState>,
    /// How sound gets through each source, cable and output (glitches so
    /// far, delay now), read twice a second; and when it was last read.
    health: HashMap<Id, (u32, f32)>,
    health_at: f64,
    /// Sources and outputs on Windows' default device for now (see
    /// `Core::on_fallback`), with that device.
    fallback: HashMap<Id, String>,
    /// The latency measurement in the settings: the output and input picked,
    /// the measurement under way, and what the last one came to.
    measure_pair: (Option<String>, Option<String>),
    measuring: Option<crossbeam_channel::Receiver<linemix_engine::Measured>>,
    measured: Option<linemix_engine::Measured>,
    /// The popup drawn last frame, to tell when another one opens.
    popup_seen: Option<Popup>,
    /// Which of a source's folded rows (inputs, channels, backup
    /// microphone) has its choices open in the source's menu.
    node_fold: Option<NodeFold>,
    /// A file being picked for a hotkey sound of one's own: for "on" (true)
    /// or "off", and where the answer comes.
    cue_dialog: Option<(bool, crossbeam_channel::Receiver<Option<std::path::PathBuf>>)>,
    /// Whether the part of the sound settings for developers is unfolded.
    developer_open: bool,
    /// The page of the settings on show.
    settings_page: usize,
    /// What is chosen in the window that saves settings to a file.
    export: transfer::ExportForm,
    /// The file that was opened, while its window is open.
    review: Option<transfer::Review>,
    /// The file dialog of either, while it is open.
    transfer: Option<transfer::Pending>,
    /// Why the last file could not be opened.
    transfer_problem: Option<String>,
    /// The devices have changed: something waiting for its device may find it.
    adopt_due: bool,
    /// Whether a newer LineMix is out, and getting it.
    updates: crate::update::Updates,
    /// File dialogs for sounds of soundboards that are open, one for a board.
    pad_dialogs: Vec<soundboard::PadDialog>,
    /// A file named when the program was started, to be opened once it is up.
    open_at_start: Option<std::path::PathBuf>,
    /// The windows of their own that are open, oldest first.
    windows: Vec<Floating>,
    /// What belongs to the window being drawn, swapped in from its entry in
    /// `windows` for the time it is drawn.
    pane: Pane,
    /// The viewport of the window being drawn, if one is.
    drawing: Option<egui::ViewportId>,
    /// Counts the windows ever opened, to give each a viewport of its own.
    serial: u64,
    /// The windows' icon, and the accent colour it is painted in.
    icon: Option<([u8; 3], Arc<egui::IconData>)>,
    /// The main window is going to the tray this frame: its windows go too.
    hiding: bool,
    /// Started for the tray (`--hidden`): 2 until the first frame is drawn,
    /// then 1 until the window is put away. The toolkit shows the window
    /// after its first frame whatever it was told, so it is hidden again
    /// straight after, or it would sit on the screen and keep drawing.
    start_hidden: u8,
    /// Sound is moving somewhere, so meters move.
    any_active: bool,
    /// The count of outside changes (`Signals::changes`) last seen.
    changes_seen: u64,
    /// The window's area this frame.
    window: Rect,
    /// The part of the window the sheet of cards scrolls in.
    view: Rect,
    was_recording: bool,
}

/// What eframe runs. The state lives behind a lock because each window of
/// its own is drawn by a callback of its own, at its own time (see
/// `floating.rs`); all of them run on this one thread, one after another.
pub struct Shell {
    app: Arc<parking_lot::Mutex<App>>,
}

impl Shell {
    pub fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>, signals: Arc<Signals>) -> Self {
        Self { app: Arc::new(parking_lot::Mutex::new(App::new(cc, shared, signals))) }
    }
}

impl eframe::App for Shell {
    /// Runs even while the window is hidden in the tray.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.lock().logic(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let started = std::time::Instant::now();
        let windows = {
            let mut app = self.app.lock();
            app.main_ui(ui);
            app.window_viewports(ui.ctx())
        };
        frame_cost(started.elapsed().as_secs_f32(), frame.info().cpu_usage);
        // Outside the lock: were the windows ever drawn inside this call
        // (a toolkit without native windows), they would need it.
        for (viewport, builder) in windows {
            let app = self.app.clone();
            ui.ctx().show_viewport_deferred(viewport, builder, move |ui, _| app.lock().window_ui(ui, viewport));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.app.lock().on_exit();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::col().background.to_normalized_gamma_f32()
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>, signals: Arc<Signals>) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, theme::Theme::default(), theme::DEFAULT_ACCENT);
        let _ = signals.ctx.set(cc.egui_ctx.clone());

        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = cc.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            shared.main_window.store(win32.hwnd.get(), Ordering::Release);
            round_window_corners(win32.hwnd.get());
        }

        // Hand-drawn pixels: keep them crisp, never smoothed.
        let layer = |name: &str, bits: &[u8]| {
            let size = [crate::wordmark::WIDTH, crate::wordmark::HEIGHT];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &crate::wordmark::rgba(bits));
            cc.egui_ctx.load_texture(name, image, egui::TextureOptions::NEAREST)
        };
        let wordmark = [layer("wordmark-white", &crate::wordmark::WHITE), layer("wordmark-colour", &crate::wordmark::COLOUR)];

        let updates = crate::update::Updates::new(signals.clone(), shared.core.lock().config.update_asked);
        let mut app = Self {
            shared,
            signals,
            wordmark,
            devices: Vec::new(),
            apps: Vec::new(),
            levels: Levels::default(),
            shown: HashMap::new(),
            meters_at: 0.0,
            status: HashMap::new(),
            ports: HashMap::new(),
            dots_before: Vec::new(),
            ports_in: HashMap::new(),
            cards: HashMap::new(),
            motion: HashMap::new(),
            grab: None,
            pill_spots: HashMap::new(),
            pill_shown: HashMap::new(),
            drag: None,
            press: None,
            hold: None,
            targets: Default::default(),
            popup: None,
            popup_anchor: Pos2::ZERO,
            popup_rect: Rect::NOTHING,
            just_closed: None,
            was_typing: false,
            show_at_start: show_parts()
                .into_iter()
                .filter_map(|wanted| {
                    let mut parts = wanted.split(':');
                    let number = |part: Option<&str>| part.and_then(|part| part.parse::<u64>().ok());
                    let window = |window| Some(AtStart::Window(window, wanted.clone()));
                    match parts.next()? {
                        "fx" => window(Window::Fx(number(parts.next())?)),
                        "effect" => window(Window::Effect(number(parts.next())?, number(parts.next())?)),
                        "settings" => window(Window::Settings),
                        "cables" => window(Window::Cables),
                        "export" => window(Window::Export),
                        "switch" => window(Window::Switch(number(parts.next())?)),
                        "menu" => Some(AtStart::Menu(Popup::Node(number(parts.next())?))),
                        "profiles" => Some(AtStart::Menu(Popup::Profiles)),
                        _ => None,
                    }
                })
                .collect(),
            profile_menu: profiles::Menu::at_start(),
            profile_name: String::new(),
            profile_seen: 0,
            profile_chip: Rect::NOTHING,
            rename: String::new(),
            cable_named: None,
            rename_was: None,
            cable_names: HashMap::new(),
            driver: (false, f64::MIN),
            eq_sliders: false,
            strip_fine: false,
            amp_fine: false,
            synth_fine: false,
            impulse_fine: false,
            eq_phase: false,
            import: None,
            import_report: None,
            import_choice: None,
            ab: HashMap::new(),
            health: HashMap::new(),
            health_at: 0.0,
            fallback: HashMap::new(),
            measure_pair: (None, None),
            measuring: None,
            measured: None,
            popup_seen: None,
            node_fold: None,
            cue_dialog: None,
            developer_open: false,
            // `settings:2` opens the settings at their third page.
            settings_page: show_parts()
                .iter()
                .find_map(|part| part.strip_prefix("settings:").and_then(|page| page.parse().ok()))
                .unwrap_or(0),
            export: transfer::ExportForm::default(),
            review: None,
            transfer: None,
            transfer_problem: None,
            adopt_due: true,
            updates,
            pad_dialogs: Vec::new(),
            // `linemix.exe Something.linemix`, or the file dropped on the program.
            open_at_start: std::env::args_os().skip(1).map(std::path::PathBuf::from).find(|path| path.is_file()),
            windows: Vec::new(),
            pane: Pane::default(),
            drawing: None,
            serial: 0,
            icon: None,
            hiding: false,
            start_hidden: if std::env::args().any(|arg| arg == "--hidden") { 2 } else { 0 },
            any_active: false,
            changes_seen: 0,
            window: Rect::NOTHING,
            view: Rect::NOTHING,
            was_recording: false,
        };
        app.refresh_devices();
        app
    }

    fn refresh_devices(&mut self) {
        match list_devices() {
            // The programs' own outputs are LineMix's own business: not
            // offered as devices to take or to play into.
            Ok(devices) => self.devices = devices.into_iter().filter(|device| !device.adapter.starts_with(crate::own_output::NAME)).collect(),
            Err(error) => log::warn!("could not list devices: {error}"),
        }
    }

    fn device(&self, endpoint: &str) -> Option<&DeviceInfo> {
        self.devices.iter().find(|d| d.id == endpoint)
    }

    /// Closing the window either hides it to the tray or really exits.
    /// Returns true when the application is exiting.
    fn handle_close(&mut self, ctx: &egui::Context) -> bool {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return false;
        }
        let shared = self.shared.clone();
        let mut core = shared.core.lock();
        self.note_places(&mut core);
        let leaving = self.shared.leaving.load(Ordering::Acquire);
        let to_tray = core.config.settings.close_to_tray && !self.shared.quit.load(Ordering::Acquire) && !leaving;
        if to_tray {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.popup = None;
            // The windows of their own go with it, and come back with it.
            self.hiding = true;
            core.recording = None;
            core.save_if_due(true);
            false
        } else if core.quits_to_cables() && !leaving {
            // Quit, the cables kept in Windows: the program goes, all but
            // its cables, and comes back whole when it is started again.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.popup = None;
            self.hiding = true;
            core.rest();
            core.save_if_due(true);
            self.shared.rest();
            false
        } else {
            core.save_if_due(true);
            crate::end_for_certain();
            true
        }
    }

    fn open_popup(&mut self, popup: Popup, anchor: Pos2) {
        if self.just_closed == Some(popup) {
            return;
        }
        self.popup = Some(popup);
        self.popup_anchor = anchor;
        self.popup_rect = Rect::NOTHING;
    }

    fn close_popup(&mut self, core: &mut Core) {
        self.popup = None;
        if core.recording.take().is_some() {
            self.shared.hotkeys_changed();
        }
    }
}

impl App {
    /// Runs even while the window is hidden in the tray.
    fn logic(&mut self, ctx: &egui::Context) {
        if self.start_hidden == 1 {
            self.start_hidden = 0;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hiding = true;
        }
        self.handle_close(ctx);
        // Devices come and go while the window is in the tray too: a cable
        // plugged in, a headset connected. The sound follows them at once.
        let devices_changed = self.signals.devices_dirty.swap(false, Ordering::AcqRel);
        if devices_changed {
            self.refresh_devices();
        }
        let shared = self.shared.clone();
        let mut core = shared.core.lock();
        // The window may have gone to the tray with a cable's name typed.
        self.cable_name_typed(&mut core);
        if devices_changed {
            core.cables.refresh();
            self.adopt_due = true;
        }
        // A cable plugged in, a headset connected: what came in a file and
        // waited for it takes it, and a device Windows gave a new id is
        // followed to it. Also whenever the settings change (a device just
        // chosen has its name noted before it is saved: an update that
        // renames every device may come before anything else does).
        if std::mem::take(&mut self.adopt_due) || core.has_unsaved() {
            core.adopt_awaited(&self.devices);
        }
        core.note_cable_roles();
        core.note_listen_status();
        core.adopt_fits();
        // What is looked at now and again (MIDI keyboards, the rate of the
        // output whose last minutes are kept) is not looked at here: in the
        // tray no frame is drawn and the window's clock stands still. The
        // listener does it, see `Core::look_around`.
        self.updates.check_if_due(core.config.settings.check_updates);
        // When GitHub last answered goes into the settings file: the day
        // until the next question is counted from it at the next start.
        if let Some(answered) = self.updates.answered()
            && core.config.update_asked != Some(answered)
        {
            core.config.update_asked = Some(answered);
            core.touch();
        }
        // The devices there are, for lines that fall back to the default.
        if devices_changed || core.devices_unknown() {
            core.set_devices(&self.devices);
        }
        // A cable just plugged in that Windows cannot name yet: looked at
        // again soon (in the tray the listener does it, less often).
        core.check_cables_if_due();
        if let Some(wait) = core.cable_check_in() {
            ctx.request_repaint_after(wait.max(Duration::from_millis(50)));
        }
        core.save_if_due(false);
        if core.has_unsaved() {
            ctx.request_repaint_after(Duration::from_millis(700));
        }
    }

    fn on_exit(&mut self) {
        let shared = self.shared.clone();
        let mut core = shared.core.lock();
        self.note_places(&mut core);
        core.save_if_due(true);
    }

    /// One frame of the main window.
    fn main_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        frame_census(&ctx, "main");
        if self.start_hidden == 2 {
            self.start_hidden = 1;
            ctx.request_repaint();
        }
        // Something changed outside the window (the engine, the tray, a
        // hotkey): every window may show it.
        let changes = self.signals.changes.load(Ordering::Acquire);
        if changes != self.changes_seen {
            self.changes_seen = changes;
            self.repaint_windows(&ctx, Some(egui::ViewportId::ROOT));
        }

        let shared = self.shared.clone();
        let mut core = shared.core.lock();
        if self.fallback != core.on_fallback {
            self.fallback = core.on_fallback.clone();
        }
        if self.import_pending() {
            self.poll_import(&mut core);
            if !self.import_pending() {
                // What the file brought shows in the window that asked for it.
                self.repaint_windows(&ctx, Some(egui::ViewportId::ROOT));
            }
        }
        let settings = &core.config.settings;
        let accent = settings.accent.unwrap_or(theme::DEFAULT_ACCENT);
        theme::apply(&ctx, settings.theme, accent);
        theme::hints(&ctx, settings.hints);
        // The size chosen in the settings, for every window at once.
        let scale = settings.ui_scale.unwrap_or_else(|| {
            // The screen's height as Windows scales it: what egui reports,
            // undone of the size chosen here, so that it never feeds itself.
            let (monitor, native) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().native_pixels_per_point));
            match (monitor, native) {
                (Some(size), Some(native)) if native > 0.0 => crate::config::auto_scale(size.y * ctx.pixels_per_point() / native),
                _ => 1.0,
            }
        });
        if (ctx.zoom_factor() - scale).abs() > 0.001 {
            ctx.set_zoom_factor(scale);
        }
        if self.shared.accent() != accent {
            // The icons wear the accent colour too: the tray icon, and the
            // window's icon on the taskbar.
            self.shared.set_accent(accent);
        }
        let strings = i18n::strings(core.config.settings.language);

        // ---- Settings to and from a file. ----
        if self.transfer_pending() {
            self.poll_transfer(&mut core, strings);
            if self.transfer_pending() {
                // The dialog answers on its own thread: look again shortly.
                ctx.request_repaint_after(Duration::from_millis(200));
            } else {
                self.repaint_windows(&ctx, Some(egui::ViewportId::ROOT));
            }
        }
        // A file dropped on the window, named when the program started, or
        // handed over by a second copy of the program (a double click on
        // the file while this one runs).
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|file| file.path().to_path_buf()));
        if let Some(path) = dropped.or_else(|| self.open_at_start.take()).or_else(|| self.shared.take_opened()) {
            self.open_package(path, &mut core, strings);
        }

        // ---- Another profile became live (here, by its key, or from the tray). ----
        if core.config.active_profile != self.profile_seen {
            self.profile_seen = core.config.active_profile;
            self.profile_switched(&mut core);
        }

        // ---- Meters. ----
        self.status = core.engine.status();
        core.engine.read_levels(&mut self.levels);
        // The time since the last frame as it really was (not egui's steadied
        // guess), so the fall keeps its speed whatever the frame rate.
        let now = ctx.input(|i| i.time);
        let dt = (now - self.meters_at).clamp(0.0, 0.1) as f32;
        self.meters_at = now;
        if now - self.health_at >= 0.5 {
            self.health = core.engine.read_health();
            self.health_at = now;
        }
        let levels = &self.levels;
        for (id, level) in levels.sources.iter().chain(&levels.links).chain(&levels.sinks).chain(&levels.branches) {
            let shown = self.shown.entry(*id).or_insert(0.0);
            *shown = widgets::meter_follow(*shown, *level, dt);
        }
        // One taken away while it sounded would never fall silent, and the
        // windows would never rest.
        self.shown.retain(|id, _| [&levels.sources, &levels.links, &levels.sinks, &levels.branches].iter().any(|list| list.contains_key(id)));
        let any_active = self.status.values().any(|s| *s == NodeStatus::Active);
        self.any_active = any_active;

        // ---- Popup dismissal. ----
        let (pressed, released, pointer, escape) = ctx.input(|i| {
            (i.pointer.any_pressed(), i.pointer.any_released(), i.pointer.interact_pos(), i.key_pressed(egui::Key::Escape))
        });
        let recording = core.recording.is_some();
        if self.popup.is_some() {
            let outside = pointer.is_some_and(|p| !self.popup_rect.contains(p));
            // While a number is being typed into a field, Escape belongs to
            // the field (it cancels the typing), not to the window. The
            // toolkit takes the keyboard away from the field the moment
            // Escape arrives, before this line runs, so what counts is
            // whether a field had it at the end of the previous frame.
            let typing = self.was_typing;
            if (pressed && outside) || (escape && !typing && !recording && !self.was_recording) {
                self.just_closed = self.popup;
                self.close_popup(&mut core);
            }
        }
        self.was_recording = recording;

        // ---- Layout. ----
        let full = ui.max_rect();
        self.window = full;
        for wanted in std::mem::take(&mut self.show_at_start) {
            match wanted {
                AtStart::Menu(popup) => {
                    if let Popup::Node(id) = popup {
                        self.rename = core.name_of(id);
                    }
                    self.open_popup(popup, pos2(full.center().x, full.top() + 76.0));
                }
                AtStart::Window(window, part) => {
                    self.open_window(window, &core);
                    self.show_options(&part);
                }
            }
        }
        ui.painter().rect_filled(full, CornerRadius::ZERO, theme::col().background);
        Self::resize_by_edges(&ctx, full);
        let header = Rect::from_min_max(full.min, pos2(full.right(), full.top() + HEADER_HEIGHT));
        self.header(ui, header, &mut core, strings);

        let body = Rect::from_min_max(pos2(full.left() + 18.0, header.bottom() + 14.0), full.max - vec2(18.0, 14.0));
        // Blocks, when there are any, need room in the middle.
        let share = if core.config.blocks.is_empty() { 0.32 } else { 0.28 };
        let column = (body.width() * share).clamp(250.0, 340.0);

        // The column titles stay where they are; everything under them is
        // one sheet that scrolls as a whole, so that a cable never stretches
        // between two things that move separately.
        let titles = Rect::from_min_size(body.min, vec2(body.width(), COLUMN_TITLE));
        let title_of = |x: f32| Rect::from_min_size(pos2(x, titles.top()), vec2(column, COLUMN_TITLE));
        self.column_header(ui, title_of(body.left()), strings.sources, strings.add_source, Popup::AddSource, false);
        self.column_header(ui, title_of(body.right() - column), strings.outputs, strings.add_output, Popup::AddSink, true);
        let middle_title = Rect::from_min_max(pos2(body.left() + column, titles.top()), pos2(body.right() - column, titles.bottom()));
        self.blocks_header(ui, middle_title, &mut core, strings);

        // The scroll bar floats in the margin to the right of the columns.
        let view = Rect::from_min_max(pos2(body.left(), body.top() + COLUMN_TITLE + 10.0), pos2(body.right() + 14.0, body.bottom()));
        self.view = view;
        let height = sheet_height(core.config.sources.len(), core.config.sinks.len(), core.config.blocks.len());
        // Where the dots were drawn last time, for telling a right click on a
        // dot from one on its card (see `menu_on_right_click`).
        self.dots_before.clear();
        self.dots_before.extend(self.ports.values().chain(self.ports_in.values()).copied());
        self.ports.clear();
        self.ports_in.clear();
        self.cards.clear();
        ui.scope_builder(UiBuilder::new().max_rect(view), |ui| {
            egui::ScrollArea::vertical().id_salt("sheet").auto_shrink([false, false]).show(ui, |ui| {
                let sheet = ui.allocate_space(vec2(body.width(), height)).1;
                self.scroll_while_dragging(ui, view);
                let left = Rect::from_min_size(sheet.min, vec2(column, height));
                let right = Rect::from_min_max(pos2(sheet.right() - column, sheet.top()), sheet.max);
                let middle = Rect::from_min_max(pos2(left.right(), sheet.top()), pos2(right.left(), sheet.bottom()));
                self.sources_column(ui, left, &mut core, strings);
                self.sinks_column(ui, right, &mut core, strings);
                let blocks = self.place_blocks(ui, middle, &mut core);
                self.dot_hold(ui, &mut core);
                self.cables(ui, sheet, &mut core, strings);
                // Blocks are painted over the cables that pass behind them.
                self.blocks_column(ui, &blocks, &mut core, strings);
            });
        });

        match self.popup {
            Some(Popup::AddSource) => self.add_source_popup(&ctx, &mut core, strings, None),
            Some(Popup::AddSink) => self.add_sink_popup(&ctx, &mut core, strings, None),
            Some(Popup::Replace(id)) if core.config.sinks.iter().any(|s| s.id == id) => self.add_sink_popup(&ctx, &mut core, strings, Some(id)),
            Some(Popup::Replace(id)) => self.add_source_popup(&ctx, &mut core, strings, Some(id)),
            Some(Popup::Node(id)) => self.node_popup(&ctx, &mut core, strings, id),
            Some(Popup::Link(id)) => self.link_popup(&ctx, &mut core, strings, id),
            Some(Popup::Ports(id, input_side)) => self.ports_popup(&ctx, &mut core, strings, id, input_side),
            Some(Popup::Profiles) => self.profiles_popup(&ctx, &mut core, strings),
            None => {}
        }
        self.cable_name_typed(&mut core);
        if released {
            self.just_closed = None;
            self.grab = None;
        }
        let cards = &self.cards;
        self.motion.retain(|id, _| cards.contains_key(id));

        // What a hand changed here (a name, a switch, an effect) may show in
        // the windows of their own too.
        self.others_follow(&ctx, egui::ViewportId::ROOT, ctx.input(floating::Hand::of));

        core.save_if_due(false);
        self.was_typing = ctx.egui_wants_keyboard_input();
        // Nothing to look at while the window is minimised or in the tray:
        // meters wait until it is back (the engine runs on regardless).
        let seen = self.main_window_seen();
        if any_active && seen {
            ctx.request_repaint_after(self.meters_again(false, ctx.input(|i| i.focused)));
        } else if core.has_unsaved() || recording || self.import_pending() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
    }
    fn header(&mut self, ui: &mut Ui, rect: Rect, core: &mut Core, strings: &Strings) {
        let ctx = ui.ctx().clone();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::ZERO, theme::col().header);
        painter.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, theme::col().border));

        // The wordmark, in the middle: one layer in the accent colour, the
        // other, on top, in the colour of the text. One drawn pixel is one
        // point, placed on whole points so that it stays sharp.
        // Centred on where the weight of the drawing is: "Line" is longer
        // than "mix", so the middle of its outline would look off.
        let size = vec2(crate::wordmark::WIDTH as f32, crate::wordmark::HEIGHT as f32);
        let corner = pos2((rect.center().x - crate::wordmark::INK_CENTRE.0).round(), (rect.center().y - size.y / 2.0).round());
        let mark = Rect::from_min_size(corner, size);
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(self.wordmark[1].id(), mark, whole, theme::col().accent);
        painter.image(self.wordmark[0].id(), mark, whole, theme::col().text);

        // The live profile, first thing at the left; never over the logo.
        let chip = self.profile_chip(ui, rect, rect.left() + 12.0, mark.left() - 14.0 - (rect.left() + 12.0), core, strings);
        let left_start = chip.map_or(rect.left() + 12.0, |chip| chip.right() + 10.0);

        // Window buttons, where Windows puts them.
        let window_button = |n: f32| Rect::from_min_size(pos2(rect.right() - 8.0 - 42.0 * n, rect.center().y - 16.0), vec2(40.0, 32.0));
        let buttons = [
            (3.0, icon::WINDOW_MINIMIZE, egui::ViewportCommand::Minimized(true), false),
            (
                2.0,
                if maximized { icon::WINDOW_RESTORE } else { icon::WINDOW_MAXIMIZE },
                egui::ViewportCommand::Maximized(!maximized),
                false,
            ),
            (1.0, icon::WINDOW_CLOSE, egui::ViewportCommand::Close, true),
        ];
        for (place, glyph, command, closes) in buttons {
            let area = window_button(place);
            let response = ui.interact(area, ui.scope_id().with(("window-button", place as i32)), Sense::click());
            let (fill, ink) = match (response.hovered(), closes) {
                (true, true) => (theme::col().danger, Color32::WHITE),
                (true, false) => (theme::col().raised_hover, theme::col().text),
                (false, _) => (Color32::TRANSPARENT, theme::col().text_dim),
            };
            ui.painter().rect_filled(area, CornerRadius::same(8), fill);
            ui.painter().text(area.center(), Align2::CENTER_CENTER, glyph, theme::icons(10.5), ink);
            if response.clicked() {
                ctx.send_viewport_cmd(command);
            }
        }
        let controls_right = window_button(3.0).left() - 14.0;

        let settings = Rect::from_center_size(pos2(controls_right - 17.0, rect.center().y), vec2(34.0, 34.0));
        let response = widgets::icon_button(ui, settings, ui.scope_id().with("settings"), icon::SETTINGS, 17.0, theme::col().text_dim)
            .on_hover_text(strings.settings);
        if self.updates.newer() {
            // A newer version is out: said on the about page.
            ui.painter().circle_filled(settings.center() + vec2(8.0, -8.0), 3.5, theme::col().control);
        }
        if response.clicked() {
            self.open_window(Window::Settings, core);
        }

        let label = ui.painter().layout_no_wrap(strings.cables.to_owned(), theme::text(13.0), theme::col().text);
        let cables = Rect::from_min_size(
            pos2(settings.left() - 12.0 - label.size().x - 24.0, rect.center().y - 15.0),
            vec2(label.size().x + 24.0, 30.0),
        );
        let response = ui.interact(cables, ui.scope_id().with("cables"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let fill = if response.hovered() { theme::col().raised_hover } else { theme::col().raised };
        ui.painter().rect_filled(cables, CornerRadius::same(8), fill);
        ui.painter().galley(cables.center() - label.size() / 2.0, label, theme::col().text);
        if response.clicked() {
            if !self.windows.iter().any(|w| w.key == Window::Cables) {
                self.cable_names.clear();
            }
            self.open_window(Window::Cables, core);
        }

        // What is being listened to, with a way to stop from anywhere. It
        // never covers the logo: it sits between the logo and the buttons
        // when it fits there, otherwise in the room left of the logo (after
        // the profile chip), and gives up as much of its text as it has to.
        let mut controls_left = cables.left();
        let mut bar_left = chip.map_or(rect.left(), |chip| chip.right() + 6.0);
        if let Some(id) = core.listening_to() {
            let status = core.engine.listen_status();
            let color = match status {
                ListenStatus::Active => theme::col().control,
                _ => theme::col().warning,
            };
            let note = match status {
                ListenStatus::Feedback => strings.listen_feedback.to_owned(),
                ListenStatus::Waiting => format!("{}: {}", core.name_of(id), strings.listen_waiting),
                ListenStatus::NoDevice => strings.listen_no_device.to_owned(),
                _ => core.name_of(id),
            };
            // Headphones on the left, a cross on the right, the text between.
            const FRAME: f32 = 64.0;
            const GAP: f32 = 14.0;
            let full = ui.painter().layout_no_wrap(note.clone(), theme::text(12.5), theme::col().text).size().x;
            let wanted = (full + FRAME).min(FRAME + 300.0);
            let right_room = cables.left() - 12.0 - (mark.right() + GAP);
            let left_room = mark.left() - GAP - left_start;
            let on_right = right_room >= wanted || right_room >= left_room;
            let room = if on_right { right_room } else { left_room };
            let width = wanted.min(room);
            // Too little room even for a few letters: just the icons.
            let text_width = if width - FRAME >= 36.0 { width - FRAME } else { 0.0 };
            let width = if text_width > 0.0 { width } else { FRAME - 6.0 };
            if room >= width {
                let left = if on_right { cables.left() - 12.0 - width } else { left_start };
                let pill = Rect::from_min_size(pos2(left, rect.center().y - 15.0), vec2(width, 30.0));
                let response = ui
                    .interact(pill, ui.scope_id().with("listening"), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(format!("{note}
{}", strings.listen_stop));
                let fill = if response.hovered() { color.gamma_multiply(0.32) } else { color.gamma_multiply(0.2) };
                ui.painter().rect_filled(pill, CornerRadius::same(15), fill);
                ui.painter().text(pos2(pill.left() + 18.0, pill.center().y), Align2::CENTER_CENTER, icon::HEADPHONES, theme::icons(14.0), color);
                if text_width > 0.0 {
                    let galley = widgets::elided(ui, &note, theme::text(12.5), theme::col().text, text_width);
                    ui.painter().galley(pos2(pill.left() + 34.0, pill.center().y - galley.size().y / 2.0), galley, theme::col().text);
                }
                ui.painter().text(pos2(pill.right() - 16.0, pill.center().y), Align2::CENTER_CENTER, icon::CLOSE, theme::icons(10.0), theme::col().text_dim);
                if response.clicked() {
                    core.set_listen(None, "the pill in the main window");
                }
                if on_right {
                    controls_left = pill.left();
                } else {
                    bar_left = pill.right() + 10.0;
                }
            }
        }

        // The rest of the header is the window's title bar: drag it to move
        // the window, double-click it to maximise. It stops short of the
        // controls, so that it can never take a click meant for one of them.
        let bar = Rect::from_min_max(pos2(bar_left, rect.top()), pos2(controls_left - 10.0, rect.bottom()));
        let bar = ui.interact(bar, ui.scope_id().with("title-bar"), Sense::click_and_drag());
        let window = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
        // Two quick moves of the window are no double click.
        if bar.double_clicked() && !floating::just_moved(window) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        } else if maximized {
            // A maximised window is Windows' to move: it comes out of the
            // maximised state as it goes.
            if bar.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        } else if Self::edge_under_pointer(&ctx, self.window).is_none() {
            // By its very top the window is resized, not moved.
            floating::follow(ui, &bar, Some(window));
        }
    }

    /// The virtual cables: on or off, names, quality, their effects.
    fn cables_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        // Looking for the driver touches the disk; do it now and then, not
        // on every frame.
        let now = ui.input(|i| i.time);
        if now - self.driver.1 > 2.0 {
            self.driver = (Cables::driver_installed(), now);
        }
        let installed = self.driver.0;
        if !installed {
            // Waiting for the driver to be installed: look again in a while.
            ui.ctx().request_repaint_after(Duration::from_secs(2));
        }
        self.body(ui, |app, ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                ui.label(egui::RichText::new(strings.cables_hint).font(theme::text(11.5)).color(theme::col().text_dim));

                if !installed {
                    egui::Frame::new()
                        .fill(theme::col().warning.gamma_multiply(0.12))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(strings.driver_missing).font(theme::text(12.5)).color(theme::col().warning));
                            if let Some(installer) = crate::bundled_driver() {
                                // Said plainly before it happens: what Windows will
                                // ask and what the USB devices will do.
                                ui.label(egui::RichText::new(strings.driver_install_note).font(theme::text(11.5)).color(theme::col().text_dim));
                                ui.horizontal(|ui| {
                                    if widgets::button(ui, strings.driver_install, ButtonKind::Primary).clicked() {
                                        crate::install_bundled_driver(&installer);
                                    }
                                    if widgets::button(ui, strings.driver_get, ButtonKind::Normal).clicked() {
                                        crate::open_url(DRIVER_URL);
                                    }
                                });
                            } else if widgets::button(ui, strings.driver_get, ButtonKind::Primary).clicked() {
                                crate::open_url(DRIVER_URL);
                            }
                        });
                }

                let mut changed = false;
                let mut removed = None;
                let mut open_fx = None;
                for index in 0..core.config.cables.len() {
                    let id = core.config.cables[index].id;
                    let enabled = core.config.cables[index].enabled;
                    let state = core.cables.state(id);
                    egui::Frame::new()
                        .fill(theme::col().background)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let mut on = enabled;
                                if widgets::switch(ui, &mut on) {
                                    core.config.cables[index].enabled = on;
                                    changed = true;
                                }
                                let name = app.cable_names.entry(id).or_insert_with(|| core.config.cables[index].name.clone());
                                let edit = egui::TextEdit::singleline(name)
                                    .desired_width(ui.available_width() - 80.0)
                                    .margin(egui::Margin::symmetric(8, 5));
                                let response = ui.add(edit);
                                // Renaming re-plugs the cable, so apply it
                                // once, when the field is left. Its sources
                                // and outputs take the name with it.
                                if response.lost_focus() {
                                    // Escape leaves the name as it was.
                                    if !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                        core.rename_cable(id, name);
                                    }
                                    *name = core.config.cables[index].name.clone();
                                }
                                // Effects inside the cable itself.
                                let active = core.config.cables[index].fx.is_active();
                                let tint = if active { theme::col().control } else { theme::col().text_dim };
                                let (rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                                if widgets::icon_button(ui, rect, ui.scope_id().with(("cable-fx", id)), icon::EQUALIZER, 14.0, tint)
                                    .on_hover_text(strings.cable_fx)
                                    .clicked()
                                {
                                    open_fx = Some(id);
                                }
                                let (rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                                if widgets::icon_button(ui, rect, ui.scope_id().with(("remove-cable", id)), icon::DELETE, 14.0, theme::col().text_dim)
                                    .on_hover_text(strings.cable_remove)
                                    .clicked()
                                {
                                    removed = Some(id);
                                }
                            });

                            let qualities = [CableQuality::Standard, CableQuality::High, CableQuality::Studio, CableQuality::Ultra];
                            let labels = [strings.cable_standard, strings.cable_high, strings.cable_studio, strings.cable_ultra];
                            let selected = qualities.iter().position(|q| *q == core.config.cables[index].quality).unwrap_or(0);
                            if let Some(choice) = widgets::segmented(ui, &labels, selected) {
                                core.config.cables[index].quality = qualities[choice];
                                changed = true;
                            }

                            let (text, color) = match (&state, enabled) {
                                (_, false) => (strings.cable_off.to_owned(), theme::col().text_faint),
                                (Some(CableState::On), true) => (strings.cable_on.to_owned(), theme::col().meter_low),
                                (Some(CableState::Failed(reason)), true) => (format!("{}: {reason}", strings.cable_failed), theme::col().danger),
                                _ => (strings.cable_starting.to_owned(), theme::col().text_dim),
                            };
                            ui.label(egui::RichText::new(text).font(theme::text(11.5)).color(color));
                        });
                }
                if let Some(id) = open_fx {
                    app.open_window(Window::Fx(crate::core::CABLE_FX + id as Id), core);
                }
                if let Some(id) = removed {
                    core.config.cables.retain(|c| c.id != id);
                    app.cable_names.remove(&id);
                    changed = true;
                }
                if changed {
                    core.commit_cables();
                }

                if core.config.cables.len() < MAX_CABLES && widgets::button(ui, strings.cable_add, ButtonKind::Normal).clicked() {
                    core.add_cable();
                }
            });
        });
    }

    /// The edge or corner of `window` the pointer is on, if any, with the
    /// pointer's look there. A maximised window has none to be resized by.
    fn edge_under_pointer(ctx: &egui::Context, window: Rect) -> Option<(egui::viewport::ResizeDirection, CursorIcon)> {
        use egui::viewport::ResizeDirection as Edge;
        if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
            return None;
        }
        let pointer = ctx.input(|i| i.pointer.latest_pos())?;
        const REACH: f32 = 5.0;
        let (west, east) = (pointer.x < window.left() + REACH, pointer.x > window.right() - REACH);
        let (north, south) = (pointer.y < window.top() + REACH, pointer.y > window.bottom() - REACH);
        Some(match (west, east, north, south) {
            (true, _, true, _) => (Edge::NorthWest, CursorIcon::ResizeNwSe),
            (_, true, _, true) => (Edge::SouthEast, CursorIcon::ResizeNwSe),
            (_, true, true, _) => (Edge::NorthEast, CursorIcon::ResizeNeSw),
            (true, _, _, true) => (Edge::SouthWest, CursorIcon::ResizeNeSw),
            (true, ..) => (Edge::West, CursorIcon::ResizeHorizontal),
            (_, true, ..) => (Edge::East, CursorIcon::ResizeHorizontal),
            (_, _, true, _) => (Edge::North, CursorIcon::ResizeVertical),
            (_, _, _, true) => (Edge::South, CursorIcon::ResizeVertical),
            _ => return None,
        })
    }

    /// A frameless window has no border to grab; let its edges resize it.
    fn resize_by_edges(ctx: &egui::Context, window: Rect) {
        let Some((edge, cursor)) = Self::edge_under_pointer(ctx, window) else { return };
        ctx.set_cursor_icon(cursor);
        if ctx.input(floating::pressed_and_held) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(edge));
        }
    }

    /// Where to draw, this frame, the card whose place is `slot`: wherever
    /// it was, moving towards its place on a spring. A card that is being
    /// held follows the pointer instead, lagging and wobbling behind it.
    /// `pitch` is the distance between two neighbouring places.
    fn settle(&mut self, ui: &Ui, id: Id, index: usize, slot: Rect, pitch: f32) -> Rect {
        let (dt, pointer) = ui.input(|i| (i.stable_dt.min(1.0 / 30.0), i.pointer.latest_pos()));
        let motion = self.motion.entry(id).or_insert(Motion { index, ..Motion::default() });
        if motion.index != index {
            // Its place moved (a neighbour was carried past); stay where it
            // is on screen and travel from there.
            motion.offset.y += (motion.index as f32 - index as f32) * pitch;
            motion.index = index;
        }
        let held = self.grab.as_ref().filter(|grab| grab.id == id);
        let (target, stiffness, damping) = match (held, pointer) {
            (Some(grab), Some(pointer)) => {
                let moved = pointer - grab.pointer;
                // Up and down freely; sideways only a little, on a leash.
                let wanted = grab.card + vec2((moved.x * 0.3).clamp(-48.0, 48.0), moved.y);
                (wanted - slot.min, 560.0, 36.0)
            }
            _ => (Vec2::ZERO, 380.0, 33.0),
        };
        let acceleration = (target - motion.offset) * stiffness - motion.velocity * damping;
        motion.velocity += acceleration * dt;
        motion.offset += motion.velocity * dt;
        if held.is_none() && motion.offset.length() < 0.3 && motion.velocity.length() < 4.0 {
            motion.offset = Vec2::ZERO;
            motion.velocity = Vec2::ZERO;
            return slot;
        }
        ui.ctx().request_repaint();
        // Whole pixels, so that text does not shimmer while it travels.
        slot.translate(motion.offset.round())
    }

    /// While a card is held: the place it has been carried past, if any.
    fn carried_past(&self, id: Id, index: usize, count: usize, slot: Rect, shown: Rect, pitch: f32) -> Option<usize> {
        if self.grab.as_ref().map(|grab| grab.id) != Some(id) {
            return None;
        }
        let shift = shown.center().y - slot.center().y;
        if shift < -pitch * 0.5 && index > 0 {
            Some(index - 1)
        } else if shift > pitch * 0.5 && index + 1 < count {
            Some(index + 1)
        } else {
            None
        }
    }

    fn is_held(&self, id: Id) -> bool {
        self.grab.as_ref().is_some_and(|grab| grab.id == id)
    }

    /// Let a card be picked up by any part of it that is not a control.
    /// Call before the card's own controls are added, so that they win.
    fn grabbable(&mut self, ui: &Ui, rect: Rect, id: Id) -> egui::Response {
        let response = ui.interact(rect, ui.scope_id().with(("grab", id)), Sense::click_and_drag());
        // Only the main button picks a card up; the others have their own uses.
        if response.drag_started_by(PointerButton::Primary)
            && let Some(pointer) = ui.input(|i| i.pointer.press_origin())
        {
            self.grab = Some(Grab { id, pointer, card: rect.min });
            self.popup = None;
        }
        if self.is_held(id) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            // A held card floats above the others.
            let shadow = rect.translate(vec2(0.0, 7.0)).expand(3.0);
            ui.painter().rect_filled(shadow, CornerRadius::same(15), Color32::from_black_alpha(90));
        }
        response
    }

    /// A click of the right button anywhere on a card opens the menu that its
    /// "..." button opens, at the pointer. Judged from the pointer, not from
    /// a widget, so that it works over the card's own controls too.
    /// Not for a click that went down on a connection dot: the right button
    /// there is about the dot's cables.
    fn menu_on_right_click(&mut self, ui: &Ui, rect: Rect, id: Id, name: &str) {
        let on_a_dot = ui.input(|i| i.pointer.press_origin()).is_some_and(|origin| self.dots_before.iter().any(|dot| dot.distance(origin) <= 13.0));
        if clicked_on(ui, rect, PointerButton::Secondary)
            && !on_a_dot
            && self.hold.is_none()
            && let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
        {
            self.rename = name.to_owned();
            self.open_popup(Popup::Node(id), pointer);
        }
    }

    /// While something is being dragged (a cable from a dot, a cable end, a
    /// card), scroll the sheet when the pointer nears the top or bottom of
    /// the view, and let the mouse wheel work: the toolkit ignores the wheel
    /// while any widget is dragged, so then it is applied here. Call inside
    /// the scroll area.
    fn scroll_while_dragging(&self, ui: &Ui, view: Rect) {
        let carrying = self.hold.as_ref().is_some_and(|hold| hold.grabbed.is_some());
        let dragging = self.drag.is_some() || self.grab.is_some() || carrying;
        let (pointer, dt, wheel) = ui.input(|i| (i.pointer.interact_pos(), i.stable_dt.min(0.1), i.smooth_scroll_delta.y));
        let mut delta = 0.0;
        if dragging && let Some(pointer) = pointer {
            delta += edge_scroll(pointer.y, view.top(), view.bottom(), dt);
        }
        // Where the toolkit would have used the wheel itself, it does.
        let wheel_ignored = ui.ctx().dragged_id().is_some() && pointer.is_some_and(|p| view.contains(p)) && self.popup.is_none();
        if wheel_ignored {
            delta += wheel;
        }
        if delta != 0.0 {
            ui.scroll_with_delta_animation(vec2(0.0, delta), egui::style::ScrollAnimation::none());
            ui.ctx().request_repaint();
        }
    }

    /// Whether a card should show that a cable dropped now would plug into
    /// it: while a cable is drawn from a dot, any card the pointer is on;
    /// while one is carried by its end, only the cards that can take it.
    fn is_drop_target(&self, id: Id, hovered: bool) -> bool {
        hovered && (self.drag.is_some() || self.targets.contains(&id))
    }

    /// The card under `pos`, allowing a little slack around it. Judged by
    /// where the cards are drawn this frame, and only within the visible
    /// area: a card scrolled out of sight is not there to drop on.
    fn card_at(&self, pos: Pos2) -> Option<Id> {
        if !self.view.contains(pos) {
            return None;
        }
        let exact = self.cards.iter().find(|(_, rect)| rect.contains(pos));
        exact.or_else(|| self.cards.iter().find(|(_, rect)| rect.expand(8.0).contains(pos))).map(|(id, _)| *id)
    }

    /// The right button on a dot. A short press and release removes the
    /// cable there, or with several opens the list to pick from. Held and
    /// moved, it takes a cable's end off the dot to carry it: the only
    /// cable, or with several the one whose card the pointer rests on, or
    /// failing that the newest, if the pointer just goes away. Let go over a
    /// card that can take it, it plugs in there; over empty space it is
    /// pulled out and gone; over a card that refuses, or on Escape, it goes
    /// back where it was.
    fn dot_hold(&mut self, ui: &Ui, core: &mut Core) {
        let (pos, down, escape, now) = ui.input(|i| {
            (i.pointer.interact_pos(), i.pointer.button_down(PointerButton::Secondary), i.key_pressed(egui::Key::Escape), i.time)
        });
        if let Some((dot, input_side)) = self.press.take()
            && self.hold.is_none()
            && self.drag.is_none()
            && self.grab.is_none()
            && let Some(origin) = pos
        {
            let list = newest_first(core.config.attachments(dot, input_side));
            if !list.is_empty() {
                self.popup = None;
                let cards = if list.len() > 1 { dwell_cards(origin, list.len(), self.window) } else { Vec::new() };
                self.hold = Some(Hold { dot, input_side, origin, list, cards, dwell: Dwell::default(), grabbed: None });
            }
        }
        let Some(mut hold) = self.hold.take() else {
            self.targets.clear();
            return;
        };
        self.targets.clear();
        if escape {
            return;
        }
        let pos = pos.unwrap_or(hold.origin);

        if !down {
            match hold.grabbed {
                Some(cable) => {
                    let moving = cable.moving();
                    match core.config.dropped_on(moving, self.card_at(pos)) {
                        Dropped::Plug(node) => {
                            core.move_link_end(moving, node);
                        }
                        Dropped::Unplug => {
                            core.cut_attachment(&cable);
                            self.shared.hotkeys_changed();
                        }
                        Dropped::Back => {}
                    }
                }
                None if hold.list.len() == 1 => {
                    core.cut_attachment(&hold.list[0]);
                    self.shared.hotkeys_changed();
                }
                None => self.open_popup(Popup::Ports(hold.dot, hold.input_side), hold.origin),
            }
            return;
        }

        if hold.grabbed.is_none() {
            let moved = pos.distance(hold.origin) > DRAG_START;
            if hold.list.len() == 1 {
                if moved {
                    hold.grabbed = Some(hold.list[0]);
                }
            } else if let Some(card) = hold.dwell.update(now, hold.cards.iter().position(|card| card.contains(pos))) {
                hold.grabbed = Some(hold.list[card]);
            } else if moved && !choosing_zone(hold.origin, &hold.cards).contains(pos) {
                hold.grabbed = grabbed_cable(&hold.list, None);
            }
        }
        match hold.grabbed {
            Some(cable) => {
                let moving = cable.moving();
                self.targets = self.cards.keys().filter(|id| core.config.can_take(moving, **id)).copied().collect();
            }
            None => self.paint_dwell_cards(ui, core, &hold, pos, now),
        }
        ui.ctx().request_repaint();
        self.hold = Some(hold);
    }

    /// The small cards offered while the button is held on a dot with
    /// several cables: each named by what is at the cable's other end, with
    /// an edge that fills while the pointer rests on it.
    fn paint_dwell_cards(&self, ui: &Ui, core: &Core, hold: &Hold, pos: Pos2, now: f64) {
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("hold-cards")));
        let progress = hold.dwell.progress(now);
        for (index, (card, cable)) in hold.cards.iter().zip(&hold.list).enumerate() {
            let resting = progress.filter(|(on, _)| *on == index);
            let lit = card.contains(pos);
            let edge = if resting.is_some() { theme::col().control } else { theme::col().border };
            painter.rect(
                *card,
                CornerRadius::same(8),
                if lit { theme::col().raised } else { theme::col().card },
                Stroke::new(1.2, edge),
                StrokeKind::Inside,
            );
            let arrow = if cable.outgoing { "→" } else { "←" };
            let label = format!("{arrow} {}", core.name_of(cable.other));
            let galley = widgets::elided(ui, &label, theme::text(12.0), theme::col().text, card.width() - 18.0);
            painter.galley(pos2(card.left() + 9.0, card.center().y - galley.size().y / 2.0), galley, theme::col().text);
            if let Some((_, fraction)) = resting {
                let bar = Rect::from_min_size(pos2(card.left() + 6.0, card.bottom() - 4.0), vec2((card.width() - 12.0) * fraction, 2.5));
                painter.rect_filled(bar, CornerRadius::same(2), theme::col().control);
            }
        }
    }

    /// Column title with its "add" button, fixed above the scrolling sheet.
    fn column_header(&mut self, ui: &mut Ui, rect: Rect, title: &str, add_tip: &str, popup: Popup, align_right: bool) {
        let row = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 30.0));
        ui.painter().text(
            pos2(row.left() + 4.0, row.center().y),
            Align2::LEFT_CENTER,
            title.to_uppercase(),
            theme::strong(11.5),
            theme::col().text_dim,
        );
        let add = Rect::from_center_size(pos2(row.right() - 15.0, row.center().y), vec2(30.0, 30.0));
        ui.painter().rect_filled(add, CornerRadius::same(8), theme::col().raised);
        let response = widgets::icon_button(ui, add, ui.scope_id().with(("add", align_right)), icon::ADD, 14.0, theme::col().text)
            .on_hover_text(add_tip);
        if response.clicked() {
            self.apps = apps::list_audio_apps();
            self.refresh_devices();
            let anchor = if align_right { add.right_bottom() } else { add.left_bottom() };
            self.open_popup(popup, anchor + vec2(0.0, 8.0));
        }
    }

    fn empty_state(ui: &Ui, rect: Rect, glyph: &str, text: &str, hint: &str) {
        let card = Rect::from_min_size(rect.min, vec2(rect.width(), 120.0));
        let outline = Shape::dashed_line(
            &[card.left_top(), card.right_top(), card.right_bottom(), card.left_bottom(), card.left_top()],
            Stroke::new(1.0, theme::col().border),
            6.0,
            5.0,
        );
        ui.painter().extend(outline);
        ui.painter().text(card.center() - vec2(0.0, 28.0), Align2::CENTER_CENTER, glyph, theme::icons(22.0), theme::col().text_faint);
        ui.painter().text(card.center() + vec2(0.0, 6.0), Align2::CENTER_CENTER, text, theme::text(13.0), theme::col().text_dim);
        ui.painter().text(card.center() + vec2(0.0, 28.0), Align2::CENTER_CENTER, hint, theme::text(11.5), theme::col().text_faint);
    }

    /// The source cards, down the left of the sheet.
    fn sources_column(&mut self, ui: &mut Ui, rect: Rect, core: &mut Core, strings: &Strings) {
        if core.config.sources.is_empty() {
            Self::empty_state(ui, rect, icon::MICROPHONE, strings.empty_sources, strings.empty_hint);
            return;
        }
        let mut changed = false;
        let count = core.config.sources.len();
        let pitch = CARD_HEIGHT + CARD_GAP;
        let mut held = None;
        for index in 0..count {
            let slot = Rect::from_min_size(pos2(rect.left(), rect.top() + index as f32 * pitch), vec2(rect.width() - 10.0, CARD_HEIGHT));
            let id = core.config.sources[index].id;
            let shown = self.settle(ui, id, index, slot, pitch);
            if self.is_held(id) {
                // Drawn last, on top of its neighbours.
                held = Some((index, slot, shown));
            } else {
                changed |= self.source_card(ui, shown, core, index, strings);
            }
        }
        if let Some((index, slot, shown)) = held {
            changed |= self.source_card(ui, shown, core, index, strings);
            let id = core.config.sources[index].id;
            if let Some(other) = self.carried_past(id, index, count, slot, shown, pitch) {
                core.config.sources.swap(index, other);
                changed = true;
            }
        }
        if changed {
            core.commit();
        }
    }

    /// The output cards, down the right of the sheet.
    fn sinks_column(&mut self, ui: &mut Ui, rect: Rect, core: &mut Core, strings: &Strings) {
        if core.config.sinks.is_empty() {
            Self::empty_state(ui, rect, icon::SPEAKERS, strings.empty_outputs, strings.empty_hint);
            return;
        }
        let mut changed = false;
        let count = core.config.sinks.len();
        let pitch = CARD_HEIGHT + CARD_GAP;
        let mut held = None;
        for index in 0..count {
            // Leave room on the left for the connector.
            let slot = Rect::from_min_size(
                pos2(rect.left() + 10.0, rect.top() + index as f32 * pitch),
                vec2(rect.width() - 10.0, CARD_HEIGHT),
            );
            let id = core.config.sinks[index].id;
            let shown = self.settle(ui, id, index, slot, pitch);
            if self.is_held(id) {
                held = Some((index, slot, shown));
            } else {
                changed |= self.sink_card(ui, shown, core, index, strings);
            }
        }
        if let Some((index, slot, shown)) = held {
            changed |= self.sink_card(ui, shown, core, index, strings);
            let id = core.config.sinks[index].id;
            if let Some(other) = self.carried_past(id, index, count, slot, shown, pitch) {
                core.config.sinks.swap(index, other);
                changed = true;
            }
        }
        if changed {
            core.commit();
        }
    }

    fn status_note(&self, id: Id, is_app: bool, strings: &Strings) -> Option<(String, Color32)> {
        if let Some(endpoint) = self.fallback.get(&id) {
            let name = self.device(endpoint).map_or(endpoint.as_str(), |device| device.name.as_str());
            return Some((format!("{} {name}", strings.fallback_now), theme::col().warning));
        }
        match self.status.get(&id) {
            Some(NodeStatus::Silent) => Some((strings.status_silent_device.to_owned(), theme::col().danger)),
            Some(NodeStatus::Missing) => Some((
                if is_app { strings.status_missing_app } else { strings.status_missing_device }.to_owned(),
                theme::col().warning,
            )),
            Some(NodeStatus::Error(reason)) => Some((format!("{}: {reason}", strings.status_error), theme::col().danger)),
            _ => None,
        }
    }

    /// What the card of something whose device is not here (`gone`) says
    /// under its name, and on the button that offers another device: for
    /// one that came in a file and found no device, what it was called
    /// there. Anything else keeps `note` and has no such button.
    fn absent_note(
        gone: bool,
        awaited: Option<&crate::config::Awaited>,
        note: (String, Color32),
        strings: &Strings,
    ) -> ((String, Color32), Option<&'static str>) {
        if !gone {
            return (note, None);
        }
        match awaited {
            Some(awaited) => ((format!("{} · {}", strings.status_awaiting, awaited.name), theme::col().danger), Some(strings.choose)),
            None => ((strings.status_missing_device.to_owned(), theme::col().danger), Some(strings.replace)),
        }
    }

    /// Paints the parts every card shares. Returns true if a value changed.
    #[allow(clippy::too_many_arguments)]
    fn card_body(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        id: Id,
        glyph: &str,
        name: &str,
        note: (String, Color32),
        // Its device is not here: what the button that offers another says.
        absent: Option<&str>,
        accent: Color32,
        gain: &mut f32,
        muted: &mut bool,
        effective_mute: bool,
        hotkey: Option<String>,
        strings: &Strings,
    ) -> bool {
        self.grabbable(ui, rect, id).on_hover_cursor(CursorIcon::Grab);
        let hovered = ui.rect_contains_pointer(rect);
        let drop_target = self.is_drop_target(id, hovered);
        let painter = ui.painter();
        let fill = if hovered || self.is_held(id) { theme::col().card_hover } else { theme::col().card };
        let border = if drop_target || self.is_held(id) {
            accent
        } else if absent.is_some() {
            theme::col().danger
        } else {
            theme::col().border
        };
        painter.rect(rect, CornerRadius::same(12), fill, Stroke::new(if drop_target || absent.is_some() { 1.5 } else { 1.0 }, border), StrokeKind::Inside);

        let live = self.status.get(&id) == Some(&NodeStatus::Active);
        let title_color = if effective_mute { theme::col().text_dim } else { theme::col().text };
        painter.text(pos2(rect.left() + 24.0, rect.top() + 24.0), Align2::CENTER_CENTER, glyph, theme::icons(17.0), if live { accent } else { theme::col().text_faint });

        let menu = Rect::from_min_size(pos2(rect.right() - 36.0, rect.top() + 9.0), vec2(28.0, 28.0));
        let mut text_right = menu.left() - 6.0;
        if let Some(label) = &hotkey {
            let width = painter.layout_no_wrap(label.clone(), theme::strong(11.5), theme::col().text).size().x + 12.0;
            widgets::key_cap(ui, pos2(text_right - width, rect.top() + 23.0), label, theme::col().text_dim);
            text_right -= width + 8.0;
        }
        if let Some(label) = absent {
            let c = theme::col();
            let width = painter.layout_no_wrap(label.to_owned(), theme::strong(11.5), c.danger).size().x + 20.0;
            let chip = Rect::from_min_size(pos2(text_right - width, rect.top() + 12.0), vec2(width, 22.0));
            let response = ui
                .interact(chip, ui.scope_id().with(("replace", id)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(strings.replace_hint);
            let (fill, ink) = if response.hovered() { (c.danger, Color32::WHITE) } else { (widgets::lerp_color(c.card, c.danger, 0.16), c.danger) };
            ui.painter().rect(chip, CornerRadius::same(11), fill, Stroke::new(1.0, c.danger), StrokeKind::Inside);
            ui.painter().text(chip.center(), Align2::CENTER_CENTER, label, theme::strong(11.5), ink);
            if response.clicked() {
                // Under the button, on the side the lists of its column open.
                let on_right = self.window.center().x < rect.center().x;
                self.open_popup(Popup::Replace(id), if on_right { chip.right_bottom() } else { chip.left_bottom() } + vec2(0.0, 6.0));
            }
            text_right -= width + 8.0;
        }
        let text_left = rect.left() + 44.0;
        let title = widgets::elided(ui, name, theme::strong(13.5), title_color, text_right - text_left);
        ui.painter().galley(pos2(text_left, rect.top() + 9.0), title, title_color);
        let subtitle = widgets::elided(ui, &note.0, theme::text(11.5), note.1, text_right - text_left);
        ui.painter().galley(pos2(text_left, rect.top() + 28.0), subtitle, note.1);

        if widgets::icon_button(ui, menu, ui.scope_id().with(("menu", id)), icon::MORE, 15.0, theme::col().text_dim).clicked() {
            self.rename = name.to_owned();
            self.open_popup(Popup::Node(id), menu.right_bottom() + vec2(0.0, 6.0));
        }
        self.menu_on_right_click(ui, rect, id, name);

        let mut changed = false;
        let mute_rect = Rect::from_min_size(pos2(rect.left() + 10.0, rect.top() + 50.0), vec2(28.0, 28.0));
        let (mute_glyph, mute_color) = if effective_mute { (icon::MUTE, theme::col().danger) } else { (icon::VOLUME, theme::col().text_dim) };
        let response = widgets::icon_button(ui, mute_rect, ui.scope_id().with(("mute", id)), mute_glyph, 15.0, mute_color)
            .on_hover_text(if effective_mute { strings.unmute } else { strings.mute });
        if response.clicked() {
            *muted = !*muted;
            changed = true;
        }

        let slider = Rect::from_min_max(pos2(rect.left() + 46.0, rect.top() + 53.0), pos2(rect.right() - 52.0, rect.top() + 71.0));
        changed |= widgets::volume_slider(ui, slider, ui.scope_id().with(("volume", id)), gain, accent, effective_mute);
        ui.painter().text(
            pos2(rect.right() - 14.0, slider.center().y),
            Align2::RIGHT_CENTER,
            format!("{:.0}%", widgets::gain_to_volume(*gain) * 100.0),
            theme::text(11.5),
            theme::col().text_dim,
        );
        let meter = Rect::from_min_max(pos2(slider.left(), rect.top() + 75.0), pos2(slider.right(), rect.top() + 78.0));
        widgets::meter(ui, meter, self.shown.get(&id).copied().unwrap_or(0.0), effective_mute);
        self.cards.insert(id, rect);
        changed
    }

    /// The connector on a card's edge; dragging from it draws a cable.
    /// The right button on it takes a cable away, or carries one elsewhere.
    #[allow(clippy::too_many_arguments)]
    fn port(&mut self, ui: &mut Ui, center: Pos2, id: Id, from_source: bool, color: Color32, tip: &str, strings: &Strings) {
        self.ports.insert(id, center);
        let hit = Rect::from_center_size(center, vec2(26.0, 26.0));
        let response = ui.interact(hit, ui.scope_id().with(("port", id)), Sense::drag()).on_hover_cursor(CursorIcon::Crosshair);
        hover_hint(&response, tip, strings.port_cut_hint);
        // Only the main button draws a cable.
        if response.drag_started_by(PointerButton::Primary) {
            self.drag = Some(Drag { node: id, from_source });
            self.popup = None;
        }
        if pressed_on(ui, hit, PointerButton::Secondary) {
            // A source's only dot and a block's output are on the output
            // side; an output's dot is where cables arrive.
            self.press = Some((id, !from_source));
        }
        let active = response.hovered() || self.drag.as_ref().is_some_and(|d| d.node == id);
        let radius = if active { PORT_RADIUS + 2.0 } else { PORT_RADIUS };
        ui.painter().circle(center, radius, color, Stroke::new(2.5, theme::col().background));
    }

    fn source_card(&mut self, ui: &mut Ui, rect: Rect, core: &mut Core, index: usize, strings: &Strings) -> bool {
        let source = &core.config.sources[index];
        let id = source.id;
        let (glyph, default_note) = match &source.kind {
            SourceKind::Device { endpoint } => match self.device(endpoint) {
                Some(device) => (
                    if device.form == FormFactor::Microphone || device.form == FormFactor::Headset { icon::MICROPHONE } else { icon::AUDIO },
                    device.description.clone(),
                ),
                None => (icon::MICROPHONE, String::new()),
            },
            SourceKind::Loopback { endpoint } => (
                icon::SPEAKERS,
                format!("{} {}", strings.system_sound_of, self.device(endpoint).map_or("…", |d| d.description.as_str())),
            ),
            SourceKind::App { exe_path } => (icon::APP, apps::exe_name(exe_path)),
            SourceKind::Silence | SourceKind::Inlet { .. } => (icon::AUDIO, String::new()),
        };
        let is_app = matches!(source.kind, SourceKind::App { .. });
        let note = self.status_note(id, is_app, strings)
            .or_else(|| waiting_plugin(&source.fx).then(|| (strings.fx_needs_allowing.to_owned(), theme::col().danger)))
            .unwrap_or((default_note, theme::col().text_dim));
        // A device that is not on this computer (it came in a file), or not
        // connected: said in red, with a button to put another in its place.
        let gone = match &source.kind {
            SourceKind::Device { endpoint } | SourceKind::Loopback { endpoint } => self.device(endpoint).is_none(),
            SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => false,
        };
        let (note, absent) = Self::absent_note(gone, source.awaiting.as_ref(), note, strings);
        let effective = core.source_muted(source);
        let hotkey = source.hotkey.map(|h| h.combo.label(strings.lang));
        let name = source.name.clone();
        let (mut gain, mut muted) = (source.gain, source.muted);

        let changed = self.card_body(ui, rect, id, glyph, &name, note, absent, theme::col().control, &mut gain, &mut muted, effective, hotkey, strings);
        if changed {
            let source = &mut core.config.sources[index];
            source.gain = gain;
            source.muted = muted;
        }
        self.port(ui, rect.right_center(), id, true, theme::col().text_dim, strings.drag_hint, strings);
        changed
    }

    fn sink_card(&mut self, ui: &mut Ui, rect: Rect, core: &mut Core, index: usize, strings: &Strings) -> bool {
        let sink = &core.config.sinks[index];
        let id = sink.id;
        let SinkKind::Device { endpoint } = &sink.kind;
        let (glyph, default_note) = match self.device(endpoint) {
            Some(device) => (
                match device.form {
                    FormFactor::Headphones | FormFactor::Headset => icon::HEADPHONES,
                    FormFactor::Speakers => icon::SPEAKERS,
                    _ => icon::AUDIO,
                },
                device.description.clone(),
            ),
            None => (icon::SPEAKERS, String::new()),
        };
        let note = self.status_note(id, false, strings)
            .or_else(|| waiting_plugin(&sink.fx).then(|| (strings.fx_needs_allowing.to_owned(), theme::col().danger)))
            .unwrap_or((default_note, theme::col().text_dim));
        let (note, absent) = Self::absent_note(self.device(endpoint).is_none(), sink.awaiting.as_ref(), note, strings);
        let effective = core.sink_muted(sink);
        let hotkey = sink.hotkey.map(|h| h.combo.label(strings.lang));
        let color = theme::palette(sink.color);
        let name = sink.name.clone();
        let (mut gain, mut muted) = (sink.gain, sink.muted);

        let changed = self.card_body(ui, rect, id, glyph, &name, note, absent, color, &mut gain, &mut muted, effective, hotkey, strings);
        if changed {
            let sink = &mut core.config.sinks[index];
            sink.gain = gain;
            sink.muted = muted;
        }
        self.port(ui, rect.left_center(), id, false, color, strings.drag_hint, strings);
        changed
    }

    fn cables(&mut self, ui: &mut Ui, sheet: Rect, core: &mut Core, strings: &Strings) {
        // The sheet scrolls as one, so cables run to where the cards really
        // are and are cut off by the edge of the visible area like them.
        let painter = ui.painter().clone();
        let pointer = ui.input(|i| i.pointer.interact_pos());

        struct Cable {
            id: Id,
            /// The dot it leaves from and the dot it goes into.
            from: Pos2,
            to: Pos2,
            color: Color32,
            muted: bool,
            level: f32,
            hotkey: Option<String>,
            volume: f32,
            /// Effects switched on on this cable.
            effects: usize,
        }
        // A cable being carried by one end is drawn on its own, below.
        let carried = self.hold.as_ref().and_then(|hold| hold.grabbed).map(|cable| cable.moving());
        let mut cables: Vec<Cable> = Vec::with_capacity(core.config.links.len());
        for link in &core.config.links {
            if carried.is_some_and(|moving| moving.what == Attached::Link(link.id)) {
                continue;
            }
            let (Some(&from), Some(&to)) = (self.ports.get(&link.source), self.ports.get(&link.sink)) else { continue };
            let Some(sink) = core.config.sinks.iter().find(|s| s.id == link.sink) else { continue };
            // A cable starts at a source, or at a block fed by one.
            let block = core.config.blocks.iter().find(|b| b.id == link.source);
            let feeder = match block {
                Some(block) => block.source,
                None => Some(link.source),
            };
            let source = feeder.and_then(|id| core.config.sources.iter().find(|s| s.id == id));
            if block.is_none() && source.is_none() {
                continue;
            }
            // A block with a soundboard and nothing plugged in still sounds.
            let own_sound = block.is_some_and(crate::core::runs_on_silence);
            let silenced = core.link_muted(link)
                || (!own_sound && source.is_none_or(|source| core.source_muted(source)))
                || core.sink_muted(sink);
            cables.push(Cable {
                id: link.id,
                from,
                to,
                color: theme::palette(sink.color),
                muted: silenced,
                level: self.shown.get(&link.id).copied().unwrap_or(0.0),
                hotkey: link.hotkey.map(|h| h.combo.label(strings.lang)),
                volume: widgets::gain_to_volume(link.gain),
                effects: link.fx.slots.iter().filter(|slot| slot.enabled).count(),
            });
        }

        // Each cable's control pill sits on its cable, spread out over the
        // free space: of the places along the cable that are clear of the
        // cards and of the other pills, it takes the one furthest from the
        // other pills, a little towards where the cable starts (cables into
        // one output draw together near it). Once placed it stays while its
        // place is free, and only then moves, gliding. Where the cable has
        // no room for it (a narrow window, a large interface), it shrinks to
        // its icon; only with no room even for that does it stand a little
        // beside its cable, tied to it by a short line. A pill shrunk or
        // beside its cable looks again every frame and comes back as soon as
        // there is room.
        let labels: Vec<(std::sync::Arc<egui::Galley>, f32, Vec2)> = cables
            .iter()
            .map(|cable| {
                let label = cable.hotkey.clone().unwrap_or_else(|| format!("{:.0}%", cable.volume * 100.0));
                let label_font = if cable.hotkey.is_some() { theme::strong(11.5) } else { theme::text(11.5) };
                let galley = ui.painter().layout_no_wrap(label, label_font, theme::col().text);
                let effects_width = if cable.effects > 0 { 24.0 } else { 0.0 };
                let size = vec2(30.0 + galley.size().x + 12.0 + effects_width, 26.0);
                (galley, effects_width, size)
            })
            .collect();
        let curves: Vec<CubicBezierShape> = cables
            .iter()
            .map(|cable| {
                let (from, to) = (cable.from, cable.to);
                let reach = ((to.x - from.x).abs() * 0.5).max(50.0);
                CubicBezierShape::from_points_stroke([from, from + vec2(reach, 0.0), to - vec2(reach, 0.0), to], false, Color32::TRANSPARENT, Stroke::NONE)
            })
            .collect();
        let at = |index: usize, spot: PillSpot| {
            let size = if spot.compact { vec2(COMPACT_PILL, labels[index].2.y) } else { labels[index].2 };
            Rect::from_center_size(curves[index].sample(spot.t) + vec2(0.0, spot.aside), size)
        };
        let free = |pill: &Rect, taken: &[Rect]| sheet.contains_rect(*pill) && !taken.iter().any(|other| other.expand(5.0).intersects(*pill));
        // While cards are on the move nothing is re-arranged at all.
        let moving = self.grab.is_some() || self.motion.values().any(|motion| motion.offset != Vec2::ZERO);
        let cards: Vec<Rect> = self.cards.values().copied().collect();
        let mut taken: Vec<Rect> = cards.clone();
        let mut spots: Vec<Option<PillSpot>> = vec![None; cables.len()];
        // Pills that have a place on their cable, at full size, keep it if
        // they can...
        for (index, cable) in cables.iter().enumerate() {
            if let Some(&spot) = self.pill_spots.get(&cable.id) {
                let pill = at(index, spot);
                let settled = !spot.compact && spot.aside == 0.0;
                if moving || (settled && free(&pill, &taken)) {
                    spots[index] = Some(spot);
                    taken.push(pill);
                }
            }
        }
        // ...the others choose, from the top of the sheet down.
        let mut order: Vec<usize> = (0..cables.len()).filter(|&index| spots[index].is_none()).collect();
        order.sort_by(|a, b| cables[*a].from.y.total_cmp(&cables[*b].from.y).then(cables[*a].to.y.total_cmp(&cables[*b].to.y)));
        let along: Vec<f32> = (4..=48).map(|step| step as f32 * 0.02).collect();
        // Beside the cable only as a last resort, and only just.
        const ASIDE: [f32; 4] = [-18.0, 18.0, -34.0, 34.0];
        for index in order {
            let pills_now: Vec<Pos2> = taken[cards.len()..].iter().map(Rect::center).collect();
            let score = |spot: PillSpot| {
                let centre = at(index, spot).center();
                let room = pills_now.iter().map(|other| other.distance(centre)).fold(140.0f32, f32::min);
                room - (spot.t - 0.4).abs() * 70.0
            };
            // On the cable: at full size, or else as its icon.
            let on_cable = |compact: bool| {
                along
                    .iter()
                    .map(|&t| PillSpot { t, aside: 0.0, compact })
                    .filter(|spot| free(&at(index, *spot), &taken))
                    .max_by(|a, b| score(*a).total_cmp(&score(*b)))
            };
            let spot = on_cable(false)
                .or_else(|| on_cable(true))
                .or_else(|| {
                    ASIDE.iter().find_map(|&aside| {
                        let mut by_t: Vec<f32> = along.clone();
                        by_t.sort_by(|a, b| (a - 0.4).abs().total_cmp(&(b - 0.4).abs()));
                        by_t.into_iter().map(|t| PillSpot { t, aside, compact: true }).find(|spot| free(&at(index, *spot), &taken))
                    })
                })
                // Only on a sheet crowded all over do two pills share a place.
                .unwrap_or(PillSpot { t: 0.4, aside: 0.0, compact: true });
            spots[index] = Some(spot);
            taken.push(at(index, spot));
        }
        self.pill_spots = cables.iter().zip(&spots).filter_map(|(cable, spot)| spot.map(|spot| (cable.id, spot))).collect();
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let ease = 1.0 - (-dt / 0.14).exp();
        let mut pills: Vec<(Rect, Option<Pos2>, bool)> = Vec::with_capacity(cables.len());
        for (index, cable) in cables.iter().enumerate() {
            let spot = spots[index].unwrap_or(PillSpot { t: 0.4, aside: 0.0, compact: true });
            let shown = self.pill_shown.entry(cable.id).or_insert((spot.t, spot.aside));
            if (spot.t - shown.0).abs() > 0.002 || (spot.aside - shown.1).abs() > 0.5 {
                shown.0 += (spot.t - shown.0) * ease;
                shown.1 += (spot.aside - shown.1) * ease;
                ui.ctx().request_repaint();
            } else {
                *shown = (spot.t, spot.aside);
            }
            let pill = at(index, PillSpot { t: shown.0, aside: shown.1, compact: spot.compact });
            let tie = (shown.1.abs() > 1.0).then(|| curves[index].sample(shown.0));
            pills.push((pill, tie, spot.compact));
        }
        self.pill_shown.retain(|id, _| cables.iter().any(|cable| cable.id == *id));

        let selected = match self.popup {
            Some(Popup::Link(id)) => Some(id),
            _ => None,
        };
        // Cables first, so every control pill sits on top of every cable.
        for (cable, curve) in cables.iter().zip(&curves) {
            let emphasised = selected == Some(cable.id);
            let width = if emphasised { 3.5 } else { 2.5 };
            {
                let mut curve = curve.clone();
                if cable.muted {
                    let stroke = Stroke::new(width - 0.5, cable.color.gamma_multiply(0.38));
                    painter.extend(Shape::dashed_line(&curve.flatten(Some(0.5)), stroke, 7.0, 6.0));
                } else {
                    let activity = widgets::meter_position(cable.level);
                    if activity > 0.0 {
                        curve.stroke = Stroke::new(width + 6.0, cable.color.gamma_multiply(0.10 + 0.14 * activity)).into();
                        painter.add(curve.clone());
                    }
                    curve.stroke = Stroke::new(width, cable.color.gamma_multiply(0.72 + 0.28 * activity)).into();
                    painter.add(curve);
                }
            }
        }

        // The cables that plug sources into blocks. They carry no settings
        // of their own, so they have no pill.
        for block in &core.config.blocks {
            if carried.is_some_and(|moving| moving.what == Attached::Feed(block.id)) {
                continue;
            }
            let Some(source) = block.source.and_then(|id| core.config.sources.iter().find(|s| s.id == id)) else { continue };
            let (Some(&from), Some(&to)) = (self.ports.get(&source.id), self.ports_in.get(&block.id)) else { continue };
            let reach = ((to.x - from.x).abs() * 0.5).max(30.0);
            let points = [from, from + vec2(reach, 0.0), to - vec2(reach, 0.0), to];
            let live = !core.source_muted(source);
            // Lime: the counterweight to the accent, so that the cable into
            // a block never reads as one of the cables out of it.
            let color = if live { Color32::from_rgb(163, 230, 53).gamma_multiply(0.9) } else { theme::col().text_faint };
            painter.add(CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, Stroke::new(2.5, color)));
        }

        // A cable carried by one end: the other end stays where it is, the
        // loose one follows the pointer, drawn like a cable drawn from a dot.
        if let (Some(moving), Some(pointer)) = (carried, pointer) {
            let fixed = match moving.what {
                Attached::Link(id) => core.config.links.iter().find(|l| l.id == id).and_then(|link| {
                    self.ports.get(&if moving.upstream { link.sink } else { link.source })
                }),
                Attached::Feed(id) => {
                    if moving.upstream {
                        self.ports_in.get(&id)
                    } else {
                        core.config.blocks.iter().find(|b| b.id == id).and_then(|b| b.source).and_then(|source| self.ports.get(&source))
                    }
                }
            };
            if let Some(&fixed) = fixed {
                let (from, to) = if moving.upstream { (pointer, fixed) } else { (fixed, pointer) };
                let reach = ((to.x - from.x).abs() * 0.5).max(50.0);
                let points = [from, from + vec2(reach, 0.0), to - vec2(reach, 0.0), to];
                ui.painter().add(CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, Stroke::new(2.5, theme::col().text)));
                ui.painter().circle_filled(pointer, 5.0, theme::col().text);
            }
        }

        // The cable being drawn right now.
        if let Some(drag) = &self.drag {
            let origin = if drag.from_source { None } else { self.ports_in.get(&drag.node) }.or(self.ports.get(&drag.node));
            if let (Some(&origin), Some(pointer)) = (origin, pointer) {
                let (from, to) = if drag.from_source { (origin, pointer) } else { (pointer, origin) };
                let reach = ((to.x - from.x).abs() * 0.5).max(50.0);
                let points = [from, from + vec2(reach, 0.0), to - vec2(reach, 0.0), to];
                let stroke = Stroke::new(2.5, theme::col().text);
                ui.painter().add(CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, stroke));
                ui.painter().circle_filled(pointer, 5.0, theme::col().text);
            }
            if ui.input(|i| i.pointer.any_released()) {
                let target = pointer.and_then(|p| self.card_at(p));
                if let Some(target) = target {
                    let (source, sink) = if drag.from_source { (drag.node, target) } else { (target, drag.node) };
                    core.connect(source, sink);
                }
                self.drag = None;
            }
        }

        // Control pills: mute on the left, hotkey or volume in the middle,
        // and a mark on the right when the cable has effects on it.
        let mut toggled = None;
        let mut open_effects = None;
        let mut cut_cable = None;
        for (index, cable) in cables.iter().enumerate() {
            let (galley, effects_width, _) = labels[index].clone();
            let (pill, tie, compact) = pills[index];
            if !sheet.contains_rect(pill) {
                continue;
            }
            // Beside its cable: a short line ties it to the cable.
            if let Some(on_cable) = tie {
                let edge = if on_cable.y > pill.center().y { pill.center_bottom() } else { pill.center_top() };
                let ink = if cable.muted { cable.color.gamma_multiply(0.45) } else { cable.color };
                ui.painter().line_segment([on_cable, edge], Stroke::new(1.2, ink));
                ui.painter().circle_filled(on_cable, 2.5, ink);
            }
            let emphasised = selected == Some(cable.id) || pointer.is_some_and(|p| pill.contains(p));
            let edge = if cable.muted { cable.color.gamma_multiply(0.45) } else { cable.color };
            ui.painter().rect(
                pill,
                CornerRadius::same(13),
                if emphasised { theme::col().raised } else { theme::col().card },
                Stroke::new(if emphasised { 1.8 } else { 1.2 }, edge),
                StrokeKind::Inside,
            );

            let (glyph, tint) = if cable.muted { (icon::MUTE, theme::col().danger) } else { (icon::VOLUME, cable.color) };
            if compact {
                // Just its icon: a click opens the cable's menu (mute is in
                // it), the volume or key shows under the pointer.
                let response = ui
                    .interact(pill, ui.scope_id().with(("pill-open", cable.id)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(format!("{}\n{}", galley.text(), strings.cable_cut_hint));
                ui.painter().text(pill.center() + vec2(1.0, 0.0), Align2::CENTER_CENTER, glyph, theme::icons(13.5), tint);
                if response.clicked() {
                    self.open_popup(Popup::Link(cable.id), pill.center_bottom() + vec2(0.0, 8.0));
                }
                if clicked_on(ui, pill, PointerButton::Secondary) {
                    cut_cable = Some(cable.id);
                }
                continue;
            }
            let mute_rect = Rect::from_min_max(pill.min, pos2(pill.left() + 30.0, pill.bottom()));
            let mute = ui
                .interact(mute_rect, ui.scope_id().with(("pill-mute", cable.id)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            hover_hint(&mute, if cable.muted { strings.unmute } else { strings.mute }, strings.cable_cut_hint);
            ui.painter().text(mute_rect.center() + vec2(1.0, 0.0), Align2::CENTER_CENTER, glyph, theme::icons(13.5), tint);
            if mute.clicked() {
                toggled = Some(cable.id);
            }

            if cable.effects > 0 {
                let mark = Rect::from_min_max(pos2(pill.right() - effects_width - 4.0, pill.top()), pill.max);
                let response = ui
                    .interact(mark, ui.scope_id().with(("pill-fx", cable.id)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                hover_hint(&response, &format!("{}: {}", strings.fx, cable.effects), strings.cable_cut_hint);
                let tint = if cable.muted { theme::col().text_dim } else { cable.color };
                ui.painter().text(mark.center() - vec2(2.0, 0.0), Align2::CENTER_CENTER, icon::EQUALIZER, theme::icons(12.5), tint);
                if response.clicked() {
                    open_effects = Some(cable.id);
                }
            }
            let rest = Rect::from_min_max(pos2(mute_rect.right(), pill.top()), pos2(pill.right() - effects_width, pill.bottom()));
            let open = ui
                .interact(rest, ui.scope_id().with(("pill-open", cable.id)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(strings.cable_cut_hint);
            let text_color = if cable.muted { theme::col().text_dim } else { theme::col().text };
            ui.painter().galley_with_override_text_color(
                pos2(rest.left(), rest.center().y - galley.size().y / 2.0),
                galley,
                text_color,
            );
            // A click opens the cable's menu; the right button anywhere on
            // the pill takes the cable away.
            if open.clicked() {
                self.open_popup(Popup::Link(cable.id), pill.center_bottom() + vec2(0.0, 8.0));
            }
            if clicked_on(ui, pill, PointerButton::Secondary) {
                cut_cable = Some(cable.id);
            }
        }
        if let Some(id) = cut_cable {
            core.remove(id);
            self.shared.hotkeys_changed();
            if self.popup == Some(Popup::Link(id)) {
                self.popup = None;
            }
        }
        if let Some(id) = open_effects {
            self.open_window(Window::Fx(id), core);
        }
        if let Some(id) = toggled
            && let Some(link) = core.config.links.iter_mut().find(|l| l.id == id)
        {
            link.muted = !link.muted;
            core.commit();
        }

        if core.config.settings.hints
            && cables.is_empty()
            && self.drag.is_none()
            && !core.config.sources.is_empty()
            && !core.config.sinks.is_empty()
        {
            self.drag_hint(ui, strings.drag_hint);
        }
    }

    /// The hint about dragging a source's dot onto an output: in the middle
    /// of the window's width, in the middle of the free area below whatever
    /// card stands in its way. The columns of sources and outputs are at the
    /// sides, so usually only the blocks in the middle count, and the hint
    /// stays in the middle of the window however many sources and outputs
    /// there are. Where there is no free area it sits at the bottom of the
    /// window instead, on a small backing of its own, over the cards: never
    /// hidden under one.
    fn drag_hint(&self, ui: &Ui, text: &str) {
        let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::text(12.5), theme::col().text_faint);
        let size = galley.size();
        let band = self.window.center().x - size.x / 2.0 - 20.0..=self.window.center().x + size.x / 2.0 + 20.0;
        let lowest_card = self
            .cards
            .values()
            .filter(|card| card.right() > *band.start() && card.left() < *band.end() && card.intersects(self.view))
            .map(|card| card.bottom())
            .fold(self.view.top(), f32::max);
        let (centre, fits) = hint_spot(self.window, lowest_card, size);
        // Its own layer, above the columns (which are on the window's
        // background layer) and below popups. It only paints, so it takes
        // no clicks.
        let layer = egui::LayerId::new(egui::Order::Middle, ui.scope_id().with("drag-hint"));
        let painter = ui.ctx().layer_painter(layer);
        if !fits {
            let backing = Rect::from_center_size(centre, size + vec2(28.0, 16.0));
            painter.rect(
                backing,
                CornerRadius::same(10),
                theme::col().card,
                Stroke::new(1.0, theme::col().border),
                StrokeKind::Inside,
            );
        }
        painter.galley(centre - size / 2.0, galley, theme::col().text_faint);
    }

    /// The content of a window of its own, drawn by `add` into `ui`, which
    /// the window's frame has given its width and a scroll bar (see
    /// `floating.rs`). Taking the content as a closure lets it stop early
    /// with `return` and still have its changes applied afterwards.
    fn body(&mut self, ui: &mut Ui, add: impl FnOnce(&mut Self, &mut Ui)) {
        add(self, ui);
    }

    /// Show a floating panel anchored at `popup_anchor`.
    fn panel(&mut self, ctx: &egui::Context, width: f32, pivot: Align2, add: impl FnOnce(&mut Self, &mut Ui)) {
        // Every popup hangs down from its anchor; what is left below the
        // anchor, less the frame, is all the room it has.
        let window = ctx.content_rect();
        let top = self.popup_anchor.y.clamp(window.top(), window.bottom());
        let tallest = (window.bottom() - top - 34.0).max(140.0);
        let response = egui::Area::new(egui::Id::unique("popup"))
            .order(egui::Order::Foreground)
            .pivot(pivot)
            .fixed_pos(self.popup_anchor)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::col().card)
                    .stroke(Stroke::new(1.0, theme::col().border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin { left: 10, right: 1, top: 10, bottom: 10 })
                    .shadow(egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(140) })
                    .show(ui, |ui| {
                        // The scroll area reaches into the frame's right
                        // margin, so that its bar runs along the edge there
                        // and never over what it scrolls.
                        ui.set_width(width + POPUP_BAR_ROOM);
                        // A popup just opened starts at its top, not where
                        // the one before it was scrolled to.
                        let fresh = self.popup_seen != self.popup;
                        self.popup_seen = self.popup;
                        // A tall window in a short main window scrolls
                        // rather than losing its lower buttons.
                        // (Left to itself a scroll area in a floating panel stops
                        // at the toolkit's default panel height, far too early.)
                        let mut area = egui::ScrollArea::vertical().id_salt("popup-body").max_height(tallest).min_scrolled_height(tallest).auto_shrink([false, true]);
                        if fresh {
                            area = area.vertical_scroll_offset(0.0);
                        }
                        area.show(ui, |ui| {
                            ui.set_width(width);
                            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                            add(self, ui);
                        });
                    });
            });
        self.popup_rect = response.response.rect;
    }

    /// The sources that can be added. With `replacing`, the one picked
    /// takes the place of that source instead: its cables, effects and keys
    /// stay as they are.
    fn add_source_popup(&mut self, ctx: &egui::Context, core: &mut Core, strings: &Strings, replacing: Option<Id>) {
        let devices = self.devices.clone();
        let apps = self.apps.clone();
        let mut added = false;
        // A name the user never changed follows the device.
        let own_name = replacing.is_some_and(|id| !self.named_by_hand(core, id));
        let add = |core: &mut Core, kind: SourceKind, name: String| match replacing {
            Some(id) => {
                core.replace_source(id, kind, own_name.then_some(name));
            }
            None => {
                core.add_source(kind, name);
            }
        };
        self.panel(ctx, 320.0, Align2::LEFT_TOP, |_, ui| {
            egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                if replacing.is_some() {
                    ui.label(egui::RichText::new(strings.replace_with).font(theme::text(13.5)));
                }
                let mut any = false;
                let has = |core: &Core, kind: &SourceKind| core.config.sources.iter().any(|s| &s.kind == kind);

                let inputs: Vec<&DeviceInfo> = devices
                    .iter()
                    .filter(|d| d.flow == Flow::Capture && !has(core, &SourceKind::Device { endpoint: d.id.clone() }))
                    .collect();
                if !inputs.is_empty() {
                    widgets::section(ui, strings.microphones);
                    for device in inputs {
                        any = true;
                        let glyph = if device.form == FormFactor::Microphone { icon::MICROPHONE } else { icon::AUDIO };
                        if widgets::menu_row(ui, glyph, &device.adapter, &device.description, theme::col().text).clicked() {
                            add(core, SourceKind::Device { endpoint: device.id.clone() }, device.adapter.clone());
                            added = true;
                        }
                    }
                }

                let programs: Vec<&AppInfo> =
                    apps.iter().filter(|a| !has(core, &SourceKind::App { exe_path: a.exe_path.clone() })).collect();
                if !programs.is_empty() {
                    widgets::section(ui, strings.applications);
                    for app in programs {
                        any = true;
                        let note = if app.playing { strings.playing_now } else { "" };
                        if widgets::menu_row(ui, icon::APP, &app.name, note, theme::col().text).clicked() {
                            add(core, SourceKind::App { exe_path: app.exe_path.clone() }, app.name.clone());
                            added = true;
                        }
                    }
                }

                let outputs: Vec<&DeviceInfo> = devices
                    .iter()
                    .filter(|d| d.flow == Flow::Render && !has(core, &SourceKind::Loopback { endpoint: d.id.clone() }))
                    .collect();
                if !outputs.is_empty() {
                    widgets::section(ui, strings.system_sound);
                    for device in outputs {
                        any = true;
                        if widgets::menu_row(ui, icon::SPEAKERS, &device.adapter, &device.description, theme::col().text).clicked() {
                            add(core, SourceKind::Loopback { endpoint: device.id.clone() }, device.adapter.clone());
                            added = true;
                        }
                    }
                }
                if !any {
                    widgets::menu_row(ui, "", strings.nothing_to_add, "", theme::col().text_dim);
                }
            });
        });
        if added {
            self.popup = None;
        }
    }

    /// The outputs that can be added, or, with `replacing`, put in the
    /// place of that output; see `add_source_popup`.
    fn add_sink_popup(&mut self, ctx: &egui::Context, core: &mut Core, strings: &Strings, replacing: Option<Id>) {
        let devices = self.devices.clone();
        let mut added = false;
        let own_name = replacing.is_some_and(|id| !self.named_by_hand(core, id));
        self.panel(ctx, 320.0, Align2::RIGHT_TOP, |_, ui| {
            egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                if replacing.is_some() {
                    ui.label(egui::RichText::new(strings.replace_with).font(theme::text(13.5)));
                }
                let outputs: Vec<&DeviceInfo> = devices
                    .iter()
                    .filter(|d| {
                        d.flow == Flow::Render
                            && !core.config.sinks.iter().any(|s| s.kind == SinkKind::Device { endpoint: d.id.clone() })
                    })
                    .collect();
                if outputs.is_empty() {
                    widgets::menu_row(ui, "", strings.nothing_to_add, "", theme::col().text_dim);
                    return;
                }
                widgets::section(ui, strings.devices);
                for device in outputs {
                    let glyph = match device.form {
                        FormFactor::Headphones | FormFactor::Headset => icon::HEADPHONES,
                        FormFactor::Speakers => icon::SPEAKERS,
                        _ => icon::AUDIO,
                    };
                    if widgets::menu_row(ui, glyph, &device.adapter, &device.description, theme::col().text).clicked() {
                        let kind = SinkKind::Device { endpoint: device.id.clone() };
                        match replacing {
                            Some(id) => {
                                core.replace_sink(id, kind, own_name.then(|| device.adapter.clone()));
                            }
                            None => {
                                core.add_sink(kind, device.adapter.clone());
                            }
                        }
                        added = true;
                    }
                }
            });
        });
        if added {
            self.popup = None;
        }
    }

    /// Hotkey assignment controls, shared by cables, sources, blocks and
    /// outputs: the key, what else is on it, whether LineMix keeps it to
    /// itself, and what it does.
    fn hotkey_editor(&self, ui: &mut Ui, core: &mut Core, id: Id, strings: &Strings) {
        // A card of its own, so that a key is seen to be there to give.
        ui.add_space(4.0);
        egui::Frame::new().fill(theme::col().background).corner_radius(CornerRadius::same(10)).inner_margin(egui::Margin::symmetric(4, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
            ui.painter().text(pos2(row.left() + 14.0, row.center().y), Align2::CENTER_CENTER, icon::KEYBOARD, theme::icons(14.0), theme::col().text_dim);
            ui.painter().text(pos2(row.left() + 30.0, row.center().y), Align2::LEFT_CENTER, strings.hotkey, theme::strong(13.0), theme::col().text);
            self.hotkey_editor_inner(ui, core, id, strings);
        });
    }

    fn hotkey_editor_inner(&self, ui: &mut Ui, core: &mut Core, id: Id, strings: &Strings) {
        let current = core.hotkey_of(id);
        let recording = core.recording == Some(id);

        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width() - 170.0, 30.0), Sense::hover());
            if recording {
                let pulse = (ui.input(|i| i.time) * 4.0).sin() as f32 * 0.5 + 0.5;
                let color = widgets::lerp_color(theme::col().control, theme::col().text, pulse * 0.6);
                let text = widgets::elided(ui, strings.hotkey_press, theme::text(12.0), color, rect.width());
                ui.painter().galley(pos2(rect.left(), rect.center().y - text.size().y / 2.0), text, color);
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            } else if let Some(hotkey) = current {
                widgets::key_cap(ui, rect.left_center(), &hotkey.combo.label(strings.lang), theme::col().text);
            } else {
                ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, strings.hotkey_none, theme::text(12.5), theme::col().text_faint);
            }
            if current.is_some() && !recording && widgets::button(ui, strings.hotkey_clear, ButtonKind::Normal).clicked() {
                core.set_hotkey(id, None);
                self.shared.hotkeys_changed();
            }
            if !recording && widgets::button(ui, strings.hotkey_assign, ButtonKind::Primary).clicked() {
                core.recording = Some(id);
                self.shared.hotkeys_changed();
            }
        });

        if let Some(hotkey) = current
            && !recording
        {
            let faint_line = |ui: &mut Ui, text: String| {
                let galley = ui.painter().layout(text, theme::text(11.5), theme::col().text_faint, ui.available_width() - 20.0);
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 4.0), Sense::hover());
                ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 2.0), galley, theme::col().text_faint);
            };
            // What else the same key works.
            if let Some(text) = also_on(core, id, strings) {
                faint_line(ui, text);
            }
            // Keeping the key to LineMix alone.
            let refused = hotkeys::refusal(&hotkey.combo);
            let mut on = hotkey.block && refused.is_none();
            ui.add_space(2.0);
            let response = ui
                .horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.add_enabled_ui(refused.is_none(), |ui| widgets::toggle_chip(ui, strings.intercept, &mut on)).inner
                })
                .inner;
            let response = match refused {
                Some(refusal) => response.on_disabled_hover_text(refusal_text(refusal, strings)),
                None => response.on_hover_text(strings.intercept_hint),
            };
            if response.changed() {
                core.set_intercept(id, on);
                self.shared.hotkeys_changed();
            }
            match refused {
                Some(refusal) => faint_line(ui, refusal_text(refusal, strings).to_owned()),
                None if on => faint_line(ui, format!("{} {}", strings.intercept_hint, strings.intercept_caveat)),
                None => {}
            }
        }

        // How a sound answers its key is set with the sound; an effect's key
        // only ever switches it on and off.
        if core.config.is_pad(id) {
            return;
        }
        // The key that saves the last minutes does that only.
        if id == crate::config::REWIND_KEY {
            return;
        }
        // A profile's key does one thing only: switch to it.
        if core.config.is_profile(id) {
            ui.add_space(4.0);
            let galley = ui.painter().layout(strings.profile_key_hint.to_owned(), theme::text(11.5), theme::col().text_faint, ui.available_width() - 20.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 6.0), Sense::hover());
            ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 3.0), galley, theme::col().text_faint);
            return;
        }
        if let Some(mut hotkey) = current {
            ui.add_space(4.0);
            let modes: &[HotkeyMode] = if core.config.switch_of(id).is_some() {
                // In a switch a block's key chooses the block: for good, or
                // while it is held.
                &[HotkeyMode::Toggle, HotkeyMode::HoldOn]
            } else {
                &[HotkeyMode::Toggle, HotkeyMode::HoldOn, HotkeyMode::HoldOff]
            };
            let (labels, hints): (&[&str], &[&str]) = if modes.len() == 2 {
                (&[strings.member_select, strings.member_hold], &[strings.member_select_hint, strings.member_hold_hint])
            } else if core.config.is_effect_key(id) {
                // An effect's key works the effect itself.
                (
                    &[strings.mode_toggle, strings.effect_mode_hold_on, strings.effect_mode_hold_off],
                    &[strings.effect_mode_toggle_hint, strings.effect_mode_hold_on_hint, strings.effect_mode_hold_off_hint],
                )
            } else if core.is_block(id) {
                // A block's hotkey works its effects switch, not a mute.
                (
                    &[strings.mode_toggle, strings.block_mode_hold_on, strings.block_mode_hold_off],
                    &[strings.block_mode_toggle_hint, strings.block_mode_hold_on_hint, strings.block_mode_hold_off_hint],
                )
            } else {
                (
                    &[strings.mode_toggle, strings.mode_hold_on, strings.mode_hold_off],
                    &[strings.mode_toggle_hint, strings.mode_hold_on_hint, strings.mode_hold_off_hint],
                )
            };
            let selected = modes.iter().position(|m| *m == hotkey.mode).unwrap_or(0);
            for (index, label) in labels.iter().enumerate() {
                let active = index == selected;
                if widgets::radio_row(ui, label, active).on_hover_text(hints[index]).clicked() && !active {
                    hotkey.mode = modes[index];
                    core.set_hotkey(id, Some(hotkey));
                    // What is kept from other programs goes by the mode.
                    self.shared.hotkeys_changed();
                }
            }
            // Wrapped: some of these say a little more than fits on a line.
            let galley = ui.painter().layout(hints[selected].to_owned(), theme::text(11.5), theme::col().text_faint, ui.available_width() - 20.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 6.0), Sense::hover());
            ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 3.0), galley, theme::col().text_faint);

            // A sound to answer the key, for those who want to hear it.
            let mut cue = hotkey.cue;
            let response = ui
                .horizontal(|ui| {
                    ui.add_space(8.0);
                    widgets::toggle_chip(ui, strings.key_cue, &mut cue)
                })
                .inner
                .on_hover_text(strings.key_cue_hint);
            if response.changed() {
                hotkey.cue = cue;
                core.set_hotkey(id, Some(hotkey));
                if cue {
                    core.play_cue(true);
                }
            }
            if cue {
                nowhere_to_hear(ui, core, strings, 10.0);
            }
        }
    }

    fn link_popup(&mut self, ctx: &egui::Context, core: &mut Core, strings: &Strings, id: Id) {
        let Some(link) = core.config.links.iter().find(|l| l.id == id).cloned() else {
            self.popup = None;
            return;
        };
        let title = format!("{}  →  {}", core.name_of(link.source), core.name_of(link.sink));
        let health = self.link_health(link.id, link.sink, strings);
        let color = core.config.sinks.iter().find(|s| s.id == link.sink).map_or(theme::col().control, |s| theme::palette(s.color));
        let muted = core.link_muted(&link);
        let mut remove = false;
        self.panel(ctx, 320.0, Align2::CENTER_TOP, |app, ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            let galley = widgets::elided(ui, &title, theme::strong(13.0), theme::col().text, rect.width() - 16.0);
            ui.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, theme::col().text);
            if let Some((text, troubled)) = &health {
                let ink = if *troubled { theme::col().warning } else { theme::col().text_dim };
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(text).font(theme::text(11.5)).color(ink)).on_hover_text(strings.health_hint);
                });
            }

            widgets::section(ui, strings.volume);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
            let mute_rect = Rect::from_min_size(pos2(row.left() + 6.0, row.top() + 1.0), vec2(28.0, 28.0));
            let (glyph, tint) = if muted { (icon::MUTE, theme::col().danger) } else { (icon::VOLUME, theme::col().text_dim) };
            let mut gain = link.gain;
            let mut changed = false;
            let mut toggle = false;
            if widgets::icon_button(ui, mute_rect, ui.scope_id().with("link-mute"), glyph, 15.0, tint)
                .on_hover_text(if muted { strings.unmute } else { strings.mute })
                .clicked()
            {
                toggle = true;
            }
            let slider = Rect::from_min_max(pos2(row.left() + 42.0, row.top() + 6.0), pos2(row.right() - 50.0, row.bottom() - 6.0));
            changed |= widgets::volume_slider(ui, slider, ui.scope_id().with("link-volume"), &mut gain, color, muted);
            ui.painter().text(
                pos2(row.right() - 10.0, row.center().y),
                Align2::RIGHT_CENTER,
                format!("{:.0}%", widgets::gain_to_volume(gain) * 100.0),
                theme::text(12.0),
                theme::col().text_dim,
            );
            if (changed || toggle)
                && let Some(link) = core.config.links.iter_mut().find(|l| l.id == id)
            {
                link.gain = gain;
                if toggle {
                    link.muted = !link.muted;
                }
                core.commit();
            }

            ui.add_space(4.0);
            app.fx_row(ui, core, id, strings);
            app.listen_row(ui, core, id, strings);
            app.hotkey_editor(ui, core, id, strings);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                if widgets::button(ui, strings.disconnect, ButtonKind::Danger).clicked() {
                    remove = true;
                }
            });
        });
        if remove {
            core.remove(id);
            self.shared.hotkeys_changed();
            self.popup = None;
        }
    }

    /// The list that a middle click on a dot with several cables opens: each
    /// cable by what is at its other end, and a last row to take them all.
    fn ports_popup(&mut self, ctx: &egui::Context, core: &mut Core, strings: &Strings, id: Id, input_side: bool) {
        let list = core.config.attachments(id, input_side);
        if list.len() < 2 {
            self.popup = None;
            return;
        }
        let mut chosen = None;
        let mut all = false;
        self.panel(ctx, 260.0, Align2::LEFT_TOP, |_, ui| {
            for attachment in &list {
                let arrow = if attachment.outgoing { "→" } else { "←" };
                let label = format!("{arrow} {}", core.name_of(attachment.other));
                if widgets::menu_row(ui, "", &label, "", theme::col().text).clicked() {
                    chosen = Some(*attachment);
                }
            }
            ui.add_space(4.0);
            if widgets::menu_row(ui, "", strings.disconnect_all, "", theme::col().danger).clicked() {
                all = true;
            }
        });
        if all {
            core.cut_port(id, input_side);
        } else if let Some(attachment) = chosen {
            core.cut_attachment(&attachment);
        }
        if all || chosen.is_some() {
            self.shared.hotkeys_changed();
            self.popup = None;
        }
    }

    fn node_popup(&mut self, ctx: &egui::Context, core: &mut Core, strings: &Strings, id: Id) {
        let is_source = core.config.sources.iter().any(|s| s.id == id);
        let is_sink = core.config.sinks.iter().any(|s| s.id == id);
        let is_block = core.is_block(id);
        if !is_source && !is_sink && !is_block {
            self.popup = None;
            return;
        }
        let mut remove = false;
        let mut replace = false;
        let mut open_switch = false;
        let pivot = Align2::RIGHT_TOP;
        self.panel(ctx, 300.0, pivot, |app, ui| {
            widgets::section(ui, strings.rename);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let edit = egui::TextEdit::singleline(&mut app.rename)
                    .desired_width(ui.available_width() - 8.0)
                    .margin(egui::Margin::symmetric(8, 6));
                let response = ui.add(edit);
                if !response.has_focus() && !response.lost_focus() {
                    app.rename_was = Some((id, core.name_of(id)));
                }
                let before = app.rename_was.as_ref().filter(|(line, _)| *line == id).map(|(_, name)| name.clone());
                let escaped = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
                if (response.changed() || escaped)
                    && let Some(name) = name_typed(if escaped { "" } else { &app.rename }, before.as_deref())
                {
                    // A cable's line shows the name as it is typed; the
                    // cable takes it when the typing is over, if there is a
                    // new one by then: for it the cable is plugged in again.
                    app.cable_named = (before.as_deref() != Some(name) && core.cable_of_line(id).is_some()).then_some(id);
                    core.name_line(id, name);
                }
                if response.lost_focus() {
                    if app.cable_named == Some(id) {
                        app.name_cable_of(core, id);
                    }
                    app.rename = core.name_of(id);
                }
            });

            if let Some(index) = core.config.sources.iter().position(|s| s.id == id) {
                // Each of these is one row saying what is chosen; a press
                // opens its choices under it, one row's at a time.
                let fold = |app: &mut App, ui: &mut Ui, which: NodeFold, title: &str, current: &str| {
                    let open = app.node_fold == Some(which);
                    let glyph = if open { icon::UP } else { icon::DOWN };
                    if widgets::menu_row(ui, glyph, title, current, theme::col().text_dim).clicked() {
                        app.node_fold = if open { None } else { Some(which) };
                    }
                    open
                };
                let choice_row = |ui: &mut Ui, label: &str, active: bool| widgets::radio_row(ui, label, active).clicked() && !active;
                ui.add_space(4.0);

                // A device with more inputs than two (an audio interface):
                // which pair the line takes. Shown while it is open, or while
                // a pair other than the first is chosen.
                let device_channels = core.engine.source_channels(id) as usize;
                let pair = core.config.sources[index].pair;
                if device_channels > 2 || pair > 0 {
                    let pair_label = |choice: usize| strings.input_pair_row.replace("{a}", &(choice * 2 + 1).to_string()).replace("{b}", &(choice * 2 + 2).to_string());
                    if fold(app, ui, NodeFold::Pair, strings.input_pair, &pair_label(pair as usize)) {
                        let pairs = (device_channels.div_ceil(2)).max(pair as usize + 1).min(16);
                        for choice in 0..pairs {
                            if choice_row(ui, &pair_label(choice), choice as u8 == pair) {
                                core.config.sources[index].pair = choice as u8;
                                app.node_fold = None;
                                core.commit();
                            }
                        }
                    }
                }

                // Stereo, mono, one side, sides swapped.
                let modes = [ChannelMode::Stereo, ChannelMode::Mono, ChannelMode::Left, ChannelMode::Right, ChannelMode::Swap];
                let labels = [strings.ch_stereo, strings.ch_mono, strings.ch_left, strings.ch_right, strings.ch_swap];
                let current = core.config.sources[index].channels;
                let current_label = modes.iter().position(|mode| *mode == current).map_or("", |at| labels[at]);
                if fold(app, ui, NodeFold::Channels, strings.channels, current_label) {
                    for (mode, label) in modes.iter().zip(labels) {
                        if choice_row(ui, label, *mode == current) {
                            core.config.sources[index].channels = *mode;
                            app.node_fold = None;
                            core.commit();
                        }
                    }
                }

                // A microphone can have another to stand in while it is away.
                if let SourceKind::Device { endpoint: own } = core.config.sources[index].kind.clone() {
                    let source = &core.config.sources[index];
                    let chosen = source.fallback.then(|| source.fallback_to.clone()).flatten();
                    let others: Vec<(String, String)> =
                        app.devices.iter().filter(|d| d.flow == Flow::Capture && d.id != own).map(|d| (d.id.clone(), d.name.clone())).collect();
                    let shown = match &chosen {
                        None => strings.fallback_none.to_owned(),
                        Some(endpoint) => others.iter().find(|(other, _)| other == endpoint).map_or_else(|| strings.status_missing_device.to_owned(), |(_, name)| name.clone()),
                    };
                    if fold(app, ui, NodeFold::Fallback, strings.fallback, &shown) {
                        let choices = std::iter::once((None, strings.fallback_none.to_owned())).chain(others.into_iter().map(|(endpoint, name)| (Some(endpoint), name)));
                        for (endpoint, name) in choices {
                            if choice_row(ui, &name, endpoint == chosen) {
                                let source = &mut core.config.sources[index];
                                source.fallback = endpoint.is_some();
                                source.fallback_to = endpoint;
                                app.node_fold = None;
                                core.commit();
                            }
                        }
                    }
                }
                // A program: taken the usual way, or all it plays, through
                // an output of its own (see `own_output`).
                if let SourceKind::App { .. } = core.config.sources[index].kind {
                    use crate::config::ProgramSound;
                    const WAYS: [ProgramSound; 3] = [ProgramSound::Usual, ProgramSound::Whole, ProgramSound::WholeUnheard];
                    let now = core.config.sources[index].sound;
                    let at = WAYS.iter().position(|way| *way == now).unwrap_or(0);
                    if fold(app, ui, NodeFold::ProgramSound, strings.program_sound, strings.program_sounds[at]) {
                        // What each way means is said when the mouse rests
                        // on it, not written under the choice.
                        for ((way, name), hint) in WAYS.into_iter().zip(strings.program_sound_rows).zip(strings.program_sound_hints) {
                            if widgets::radio_row(ui, name, way == now).on_hover_text(hint).clicked() && way != now {
                                core.config.sources[index].sound = way;
                                app.node_fold = None;
                                // Its own output plugged in or given back too.
                                core.commit();
                            }
                        }
                    }
                }
            }

            if let Some(index) = core.config.sinks.iter().position(|s| s.id == id) {
                ui.add_space(4.0);
                widgets::section(ui, strings.color);
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                for (color_index, color) in theme::PALETTE.iter().enumerate() {
                    let center = pos2(row.left() + 22.0 + color_index as f32 * 30.0, row.center().y);
                    let hit = Rect::from_center_size(center, vec2(26.0, 26.0));
                    let response = ui
                        .interact(hit, ui.scope_id().with(("swatch", color_index)), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand);
                    let active = core.config.sinks[index].color == color_index;
                    ui.painter().circle_filled(center, if response.hovered() { 10.0 } else { 9.0 }, *color);
                    if active {
                        ui.painter().circle_stroke(center, 12.5, Stroke::new(1.5, theme::col().text));
                    }
                    if response.clicked() && !active {
                        core.config.sinks[index].color = color_index;
                        core.commit();
                    }
                }
            }

            if let Some(index) = core.config.blocks.iter().position(|b| b.id == id) {
                ui.add_space(4.0);
                let enabled = core.config.blocks[index].enabled;
                let color = if enabled { theme::col().text } else { theme::col().text_dim };
                if widgets::menu_row(ui, "", strings.block_enabled, if enabled { "●" } else { "" }, color).clicked() {
                    core.config.blocks[index].enabled = !enabled;
                    core.commit();
                }
                if core.config.blocks[index].source.is_some()
                    && widgets::menu_row(ui, "", strings.block_disconnect, "", theme::col().text_dim).clicked()
                {
                    core.disconnect_block(id);
                }
                if widgets::menu_row(ui, icon::ADD, strings.block_duplicate, strings.block_duplicate_note, theme::col().text).clicked() {
                    core.duplicate_block(id, strings.block_copy_word);
                    app.popup = None;
                }
                // Which switch the block is in; its own little window sets it up.
                let group = core.config.switch_of(id).map(|g| g.name.clone());
                let color = if group.is_some() { theme::col().text } else { theme::col().text_dim };
                let note = group.unwrap_or_else(|| strings.switch_none.to_owned());
                if widgets::menu_row(ui, "", &format!("{}…", strings.switch), &note, color).on_hover_text(strings.switch_about).clicked() {
                    open_switch = true;
                }
            }

            if is_source || is_sink {
                ui.add_space(4.0);
                let label = if is_source { strings.replace_source } else { strings.replace_output };
                if widgets::menu_row(ui, "", label, "", theme::col().text_dim).on_hover_text(strings.replace_hint).clicked() {
                    replace = true;
                }
            }

            ui.add_space(4.0);
            app.fx_row(ui, core, id, strings);
            app.listen_row(ui, core, id, strings);
            app.hotkey_editor(ui, core, id, strings);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                if widgets::button(ui, strings.remove, ButtonKind::Danger).clicked() {
                    remove = true;
                }
            });
        });
        if remove {
            core.remove(id);
            self.shared.hotkeys_changed();
            self.popup = None;
        } else if open_switch {
            self.open_window(Window::Switch(id), core);
        } else if replace {
            // In the menu's place, on the side its column is on.
            let anchor = self.popup_anchor;
            self.popup = None;
            self.just_closed = None;
            self.open_popup(Popup::Replace(id), anchor);
        }
    }

    /// The name typed in the menu of a cable's line, once its menu is gone.
    fn cable_name_typed(&mut self, core: &mut Core) {
        if let Some(line) = self.cable_named
            && self.popup != Some(Popup::Node(line))
        {
            self.name_cable_of(core, line);
        }
    }

    /// Give the name typed for source or output `line` to the cable it is:
    /// one cable has one name, here and in Windows, whichever of its places
    /// it was typed in.
    fn name_cable_of(&mut self, core: &mut Core, line: Id) {
        self.cable_named = None;
        let Some(cable) = core.cable_of_line(line) else { return };
        let name = core.name_of(line);
        if !core.rename_cable(cable, &name)
            && let Some(own) = core.config.cables.iter().find(|c| c.id == cable).map(|c| c.name.clone())
        {
            // The cable keeps its name, so its line has it too.
            core.name_line(line, &own);
        }
        // The cables window shows the name the cable has now.
        self.cable_names.remove(&cable);
    }

    /// Whether the card of source or output `id` carries a name the user
    /// gave it, rather than the one its device gave it when it was added.
    fn named_by_hand(&self, core: &Core, id: Id) -> bool {
        let config = &core.config;
        let (name, endpoint, awaited) = if let Some(source) = config.sources.iter().find(|s| s.id == id) {
            let endpoint = match &source.kind {
                SourceKind::Device { endpoint } | SourceKind::Loopback { endpoint } => Some(endpoint.as_str()),
                SourceKind::App { exe_path } => return source.name != apps::display_name(exe_path) && source.name != apps::exe_name(exe_path),
                SourceKind::Silence | SourceKind::Inlet { .. } => return true,
            };
            (&source.name, endpoint, &source.awaiting)
        } else if let Some(sink) = config.sinks.iter().find(|s| s.id == id) {
            let SinkKind::Device { endpoint } = &sink.kind;
            (&sink.name, Some(endpoint.as_str()), &sink.awaiting)
        } else {
            return true;
        };
        let device = endpoint.and_then(|endpoint| self.device(endpoint));
        let from_device = device.is_some_and(|device| *name == device.adapter || *name == device.name || *name == device.description);
        let from_file = awaited.as_ref().is_some_and(|awaited| *name == awaited.adapter || *name == awaited.name);
        !(from_device || from_file)
    }

    /// Settings take effect as they are changed; the window's cross closes it.
    /// The pages are named in a column at the left, one shown at a time, so
    /// the window stays small.
    fn settings_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        self.body(ui, |app, ui| {
            let pages = [
                (icon::SETTINGS, strings.settings_general),
                (icon::VOLUME, strings.settings_sound),
                (icon::PALETTE, strings.appearance),
                (icon::SYNC, strings.transfer),
                (icon::INFO, strings.about_title),
            ];
            ui.horizontal_top(|ui| {
                // The pages.
                ui.vertical(|ui| {
                    ui.set_width(SETTINGS_MENU_WIDTH);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (index, (glyph, name)) in pages.iter().enumerate() {
                        if settings_menu_item(ui, glyph, name, app.settings_page == index).clicked() {
                            app.settings_page = index;
                        }
                    }
                });
                let (line, _) = ui.allocate_exact_size(vec2(1.0, SETTINGS_PAGE_HEIGHT), Sense::hover());
                ui.painter().vline(line.center().x, line.y_range(), Stroke::new(1.0, widgets::lerp_color(theme::col().border, theme::col().card, 0.4)));
                ui.add_space(10.0);
                // The page.
                ui.vertical(|ui| {
                    ui.set_min_height(SETTINGS_PAGE_HEIGHT);
                    ui.set_width(ui.available_width() - 4.0);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let (_, name) = pages[app.settings_page.min(pages.len() - 1)];
                    ui.label(egui::RichText::new(name).font(theme::strong(16.0)).color(theme::col().text));
                    ui.add_space(4.0);
                    match app.settings_page {
                        0 => settings_general(ui, core, strings),
                        1 => app.settings_sound(ui, core, strings),
                        2 => settings_looks(ui, core, strings),
                        3 => app.transfer_section(ui, core, strings),
                        _ => settings_about(ui, core, &app.updates, strings),
                    }
                    // The key that saves the last minutes is asked for only
                    // while its row is shown: with another page chosen, or
                    // the output set to "off", nothing said a key was still
                    // awaited, and the next one pressed anywhere became it.
                    let shown = app.settings_page == 1 && core.config.rewind_output().is_some();
                    if core.recording == Some(crate::config::REWIND_KEY) && !shown {
                        core.recording = None;
                        app.shared.hotkeys_changed();
                    }
                });
            });
        });
    }

    /// The sound page: the lines' delay, where and how loud they are
    /// listened to, the key sounds, whether things may sleep, and, folded
    /// away, what a developer looks at.
    fn settings_sound(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        // The delay the lines keep.
        let presets = [10u32, 20, 40, 80];
        let latency = core.config.settings.latency_ms;
        let control = setting_row(ui, strings.latency, strings.latency_hint);
        let labels: Vec<String> = presets.iter().map(|p| format!("{p} {}", strings.ms)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let selected = presets.iter().position(|p| *p == latency).unwrap_or(usize::MAX);
        let picked = ui.scope_builder(UiBuilder::new().max_rect(control), |ui| widgets::segmented(ui, &labels, selected)).inner;
        if let Some(choice) = picked {
            core.config.settings.latency_ms = presets[choice].clamp(MIN_LATENCY_MS, MAX_LATENCY_MS);
            core.commit();
        }

        // Where the lines are listened to, and how loud.
        settings_heading(ui, strings.listen_device, "");
        let outputs: Vec<(String, String)> =
            self.devices.iter().filter(|d| d.flow == Flow::Render).map(|d| (d.id.clone(), d.name.clone())).collect();
        let chosen = core.config.settings.listen_device.clone();
        let shown = match &chosen {
            None => strings.listen_default.to_owned(),
            Some(id) => outputs.iter().find(|(other, _)| other == id).map_or_else(|| strings.status_missing_device.to_owned(), |(_, name)| name.clone()),
        };
        let options: Vec<&str> = std::iter::once(strings.listen_default).chain(outputs.iter().map(|(_, name)| name.as_str())).collect();
        let selected = match &chosen {
            None => Some(0),
            Some(id) => outputs.iter().position(|(other, _)| other == id).map(|index| index + 1),
        };
        let control = setting_row(ui, strings.listen_output, "");
        let id = ui.scope_id().with("listen-device");
        let picked = ui.scope_builder(UiBuilder::new().max_rect(control), |ui| widgets::select(ui, id, control.width(), &shown, &options, &[], selected)).inner;
        if let Some(pick) = picked {
            core.config.settings.listen_device = pick.checked_sub(1).and_then(|index| outputs.get(index)).map(|(id, _)| id.clone());
            core.commit();
        }
        let control = setting_row(ui, strings.listen_volume, "");
        let mut gain = core.config.settings.listen_gain;
        if volume_control(ui, control, ui.scope_id().with("listen-volume"), &mut gain) {
            core.config.settings.listen_gain = gain;
            core.commit();
        }

        // The last minutes of an output, saved by a key.
        settings_heading(ui, strings.rewind, strings.rewind_hint);
        let sinks: Vec<(Id, String)> = core.config.sinks.iter().map(|sink| (sink.id, sink.name.clone())).collect();
        let chosen = core.config.settings.rewind_sink.filter(|id| sinks.iter().any(|(other, _)| other == id));
        let shown = chosen.and_then(|id| sinks.iter().find(|(other, _)| *other == id)).map_or_else(|| strings.off.to_owned(), |(_, name)| name.clone());
        let options: Vec<&str> = std::iter::once(strings.off).chain(sinks.iter().map(|(_, name)| name.as_str())).collect();
        let selected = match chosen {
            None => Some(0),
            Some(id) => sinks.iter().position(|(other, _)| *other == id).map(|index| index + 1),
        };
        let control = setting_row(ui, strings.rewind_output, "");
        let id = ui.scope_id().with("rewind-output");
        let picked = ui.scope_builder(UiBuilder::new().max_rect(control), |ui| widgets::select(ui, id, control.width(), &shown, &options, &[], selected)).inner;
        if let Some(pick) = picked {
            core.config.settings.rewind_sink = pick.checked_sub(1).and_then(|index| sinks.get(index)).map(|(id, _)| *id);
            core.commit();
            // The key is held back from other programs only while there is
            // something for it to save (see `hotkeys::intercepted`).
            self.shared.hotkeys_changed();
        }
        if chosen.is_some() {
            let minutes = core.config.settings.rewind_minutes.clamp(1, crate::config::MAX_REWIND_MINUTES);
            let choices = [1u32, 2, 5, 10];
            let labels: Vec<String> = choices.iter().map(|m| format!("{m} {}", strings.minutes_short)).collect();
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let control = setting_row(ui, strings.rewind_length, "");
            let selected = choices.iter().position(|m| *m == minutes).unwrap_or(usize::MAX);
            if let Some(choice) = ui.scope_builder(UiBuilder::new().max_rect(control), |ui| widgets::segmented(ui, &labels, selected)).inner {
                core.config.settings.rewind_minutes = choices[choice];
                core.commit();
            }
            self.hotkey_editor(ui, core, crate::config::REWIND_KEY, strings);
            ui.horizontal(|ui| {
                if widgets::button(ui, strings.rewind_save_now, ButtonKind::Normal).clicked() {
                    core.save_rewind();
                }
                if settings_link(ui, strings.rewind_folder).clicked() {
                    let folder = crate::core::rewind_folder();
                    let _ = std::fs::create_dir_all(&folder);
                    crate::open_url(&folder.to_string_lossy());
                }
            });
        }

        // What the keys sound like.
        settings_heading(ui, strings.cue_title, strings.cue_hint);
        nowhere_to_hear(ui, core, strings, 0.0);
        self.settings_cues(ui, core, strings);
        settings_divider(ui);

        // Whether microphones and cables may sleep while nothing records.
        let mut sources = core.config.settings.keep_sources_awake;
        if widgets::toggle(ui, &mut sources, strings.keep_sources_awake, strings.keep_sources_awake_hint) {
            core.config.settings.keep_sources_awake = sources;
            core.commit();
        }
        let mut cables = core.config.settings.keep_cables_awake;
        if widgets::toggle(ui, &mut cables, strings.keep_cables_awake, strings.keep_cables_awake_hint) {
            core.config.settings.keep_cables_awake = cables;
            core.commit();
        }
        // Microphones as the device gives them, past Windows' own effects.
        let mut raw = core.config.settings.raw_microphones;
        if widgets::toggle(ui, &mut raw, strings.raw_microphones, strings.raw_microphones_hint) {
            core.config.settings.raw_microphones = raw;
            core.commit();
        }
        settings_divider(ui);

        // For developers: how each line is doing, and a measured round trip.
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        if response.clicked() {
            self.developer_open = !self.developer_open;
        }
        let ink = if response.hovered() { theme::col().text } else { theme::col().text_dim };
        let glyph = if self.developer_open { icon::UP } else { icon::DOWN };
        ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.developer, theme::text(13.0), ink);
        ui.painter().text(pos2(row.right() - 8.0, row.center().y), Align2::RIGHT_CENTER, glyph, theme::icons(11.0), ink);
        if !self.developer_open {
            return;
        }
        ui.label(egui::RichText::new(strings.health_title).font(theme::text(13.0))).on_hover_text(strings.health_hint);
        let rows: Vec<(String, (String, bool))> = core
            .config
            .links
            .iter()
            .filter_map(|link| Some((format!("{} → {}", core.name_of(link.source), core.name_of(link.sink)), self.link_health(link.id, link.sink, strings)?)))
            .collect();
        if rows.is_empty() {
            ui.label(egui::RichText::new(strings.health_none).font(theme::text(11.5)).color(theme::col().text_faint));
        }
        for (name, (text, troubled)) in rows {
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            let ink = if troubled { theme::col().warning } else { theme::col().text_dim };
            let right = ui.painter().layout_no_wrap(text, theme::text(11.5), ink);
            let room = (row.width() - right.size().x - 12.0).max(40.0);
            let left = widgets::elided(ui, &name, theme::text(12.0), theme::col().text, room);
            ui.painter().galley(pos2(row.left(), row.center().y - left.size().y / 2.0), left, theme::col().text);
            ui.painter().galley(pos2(row.right() - right.size().x, row.center().y - right.size().y / 2.0), right, ink);
        }
        settings_divider(ui);
        self.settings_measure(ui, strings);
        // Read twice a second; looked at again as often.
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    /// The sound keys answer with: one of the sets, to be heard before it is
    /// chosen, or one's own files; and how loud.
    fn settings_cues(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        use linemix_engine::CueStyle;
        let name_of = |style: CueStyle| match style {
            CueStyle::Tick => strings.cue_tick,
            CueStyle::Soft => strings.cue_soft,
            CueStyle::Drop => strings.cue_drop,
            CueStyle::Bubble => strings.cue_bubble,
            CueStyle::Custom => strings.cue_custom,
        };
        let chosen = core.config.settings.cue_style;
        let control = setting_row(ui, strings.cue_sound, "");
        // The list, and beside it the "on" sound and the "off" one to hear.
        let field = Rect::from_min_max(control.min, pos2(control.right() - 64.0, control.bottom()));
        let options: Vec<&str> = CueStyle::ALL.iter().map(|style| name_of(*style)).collect();
        let notes: Vec<&str> = CueStyle::ALL
            .iter()
            .map(|style| match style {
                CueStyle::Tick => strings.cue_tick_note,
                CueStyle::Soft => strings.cue_soft_note,
                CueStyle::Drop => strings.cue_drop_note,
                CueStyle::Bubble => strings.cue_bubble_note,
                CueStyle::Custom => strings.cue_custom_note,
            })
            .collect();
        let selected = CueStyle::ALL.iter().position(|style| *style == chosen);
        let id = ui.scope_id().with("cue-style");
        let picked = ui.scope_builder(UiBuilder::new().max_rect(field), |ui| widgets::select(ui, id, field.width(), name_of(chosen), &options, &notes, selected)).inner;
        if let Some(index) = picked
            && CueStyle::ALL[index] != chosen
        {
            core.config.settings.cue_style = CueStyle::ALL[index];
            core.touch();
            core.preview_cue(CueStyle::ALL[index], true);
        }
        for (index, (glyph, on, hint)) in [(icon::UP, true, strings.cue_play_on), (icon::DOWN, false, strings.cue_play_off)].into_iter().enumerate() {
            let spot = Rect::from_center_size(pos2(control.right() - 46.0 + index as f32 * 30.0, control.center().y), vec2(26.0, 26.0));
            if widgets::icon_button(ui, spot, ui.scope_id().with(("cue-play", on)), glyph, 13.0, theme::col().text_dim).on_hover_text(hint).clicked() {
                core.preview_cue(core.config.settings.cue_style, on);
            }
        }

        // One's own files, when they are the choice.
        if chosen == CueStyle::Custom {
            if let Some((on, receiver)) = &self.cue_dialog {
                match receiver.try_recv() {
                    Ok(picked) => {
                        if let Some(path) = picked {
                            let path = Some(path.to_string_lossy().into_owned());
                            if *on {
                                core.config.settings.cue_on_file = path;
                            } else {
                                core.config.settings.cue_off_file = path;
                            }
                            core.touch();
                            core.preview_cue(CueStyle::Custom, *on);
                        }
                        self.cue_dialog = None;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => self.cue_dialog = None,
                    Err(crossbeam_channel::TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(200)),
                }
            }
            for (on, label) in [(true, strings.cue_file_on), (false, strings.cue_file_off)] {
                let file = if on { &core.config.settings.cue_on_file } else { &core.config.settings.cue_off_file };
                let shown = file
                    .as_deref()
                    .and_then(|path| std::path::Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| strings.cue_file_pick.to_owned());
                let control = setting_row(ui, label, strings.cue_file_note);
                let name = widgets::elided(ui, &shown, theme::text(12.5), theme::col().text_dim, control.width() - 40.0);
                ui.painter().galley(pos2(control.left() + 12.0, control.center().y - name.size().y / 2.0), name, theme::col().text_dim);
                let spot = Rect::from_center_size(pos2(control.right() - 16.0, control.center().y), vec2(26.0, 26.0));
                if widgets::icon_button(ui, spot, ui.scope_id().with(("cue-file", on)), icon::FOLDER, 13.0, theme::col().text_dim).on_hover_text(strings.cue_file_pick).clicked()
                    && self.cue_dialog.is_none()
                {
                    let window = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
                    self.cue_dialog = Some((on, crate::import::pick_file(window, crate::import::FileKind::Sound)));
                }
            }
        }

        // How loud: the slider's middle and a little past it is as made.
        let control = setting_row(ui, strings.cue_volume, "");
        let max = crate::config::CUE_GAIN_MAX;
        let mut gain = core.config.settings.cue_gain / max;
        let id = ui.scope_id().with("cue-volume");
        if volume_control(ui, control, id, &mut gain) {
            core.config.settings.cue_gain = (gain * max).clamp(0.0, max);
            core.touch();
        }
        // Heard once the slider is let go of, at the new loudness.
        if ui.ctx().read_response(id).is_some_and(|response| response.drag_stopped() || response.clicked()) {
            core.preview_cue(core.config.settings.cue_style, true);
        }
    }

    /// Measure the round trip from an output to an input (see
    /// `linemix_engine::round_trip`): two devices to pick, a button, and the
    /// answer in milliseconds.
    fn settings_measure(&mut self, ui: &mut Ui, strings: &Strings) {
        ui.label(egui::RichText::new(strings.measure_title).font(theme::text(13.5))).on_hover_text(strings.measure_hint);
        let outputs: Vec<(String, String)> = self.devices.iter().filter(|d| d.flow == Flow::Render).map(|d| (d.id.clone(), d.name.clone())).collect();
        let inputs: Vec<(String, String)> = self.devices.iter().filter(|d| d.flow == Flow::Capture).map(|d| (d.id.clone(), d.name.clone())).collect();
        // Windows' defaults to start with.
        let default = |flow: Flow| self.devices.iter().find(|d| d.flow == flow && d.is_default).map(|d| d.id.clone());
        if self.measure_pair.0.is_none() {
            self.measure_pair.0 = default(Flow::Render);
        }
        if self.measure_pair.1.is_none() {
            self.measure_pair.1 = default(Flow::Capture);
        }
        let pick = |ui: &mut Ui, label: &str, list: &[(String, String)], chosen: &mut Option<String>, salt: &str| {
            let control = setting_row(ui, label, "");
            let shown = chosen.as_ref().and_then(|id| list.iter().find(|(other, _)| other == id)).map_or("—", |(_, name)| name.as_str()).to_owned();
            let names: Vec<&str> = list.iter().map(|(_, name)| name.as_str()).collect();
            let selected = chosen.as_ref().and_then(|id| list.iter().position(|(other, _)| other == id));
            let id = ui.scope_id().with(salt);
            let picked = ui.scope_builder(UiBuilder::new().max_rect(control), |ui| widgets::select(ui, id, control.width(), &shown, &names, &[], selected)).inner;
            if let Some(index) = picked {
                *chosen = Some(list[index].0.clone());
            }
        };
        pick(ui, strings.measure_out, &outputs, &mut self.measure_pair.0, "measure-out");
        pick(ui, strings.measure_in, &inputs, &mut self.measure_pair.1, "measure-in");

        // The answer, once it comes.
        if let Some(receiver) = &self.measuring {
            match receiver.try_recv() {
                Ok(result) => {
                    self.measured = Some(result);
                    self.measuring = None;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => self.measuring = None,
                Err(crossbeam_channel::TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(100)),
            }
        }
        ui.horizontal(|ui| {
            let busy = self.measuring.is_some();
            let ready = self.measure_pair.0.is_some() && self.measure_pair.1.is_some() && !busy;
            let label = if busy { strings.measure_busy } else { strings.measure_go };
            if ui.add_enabled_ui(ready, |ui| widgets::button(ui, label, ButtonKind::Normal)).inner.clicked()
                && ready
                && let (Some(output), Some(input)) = self.measure_pair.clone()
            {
                let (sender, receiver) = crossbeam_channel::bounded(1);
                let ctx = ui.ctx().clone();
                let spawned = std::thread::Builder::new().name("linemix-measure".into()).spawn(move || {
                    let _ = sender.send(linemix_engine::round_trip(&output, &input));
                    ctx.request_repaint();
                });
                if spawned.is_ok() {
                    self.measuring = Some(receiver);
                    self.measured = None;
                }
            }
            let (text, ink) = match &self.measured {
                Some(linemix_engine::Measured::Series { middle, least, most, heard, sent }) => (
                    strings
                        .measure_result
                        .replace("{ms}", &format!("{middle:.1}"))
                        .replace("{least}", &format!("{least:.1}"))
                        .replace("{most}", &format!("{most:.1}"))
                        .replace("{heard}", &heard.to_string())
                        .replace("{sent}", &sent.to_string()),
                    if heard < sent { theme::col().warning } else { theme::col().text },
                ),
                Some(linemix_engine::Measured::NoReturn) => (strings.measure_none.to_owned(), theme::col().warning),
                Some(linemix_engine::Measured::Failed(reason)) => (format!("{} {reason}", strings.measure_failed), theme::col().danger),
                None => (String::new(), theme::col().text),
            };
            if !text.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(12.0)).color(ink)).wrap());
            }
        });
    }

    /// "≈ 31 ms · glitches: 2" for the cable `link` into `sink`: its own
    /// cushion plus the output's buffer, and the glitches it and the output
    /// counted. `None` while it carries nothing. The flag marks glitches.
    fn link_health(&self, link: Id, sink: Id, strings: &Strings) -> Option<(String, bool)> {
        let (glitches, cushion) = *self.health.get(&link)?;
        if cushion <= 0.0 {
            return None;
        }
        let (output_glitches, output) = self.health.get(&sink).copied().unwrap_or((0, 0.0));
        let glitches = glitches + output_glitches;
        let text = strings.health_row.replace("{ms}", &format!("{:.0}", cushion + output)).replace("{n}", &short_count(glitches, strings));
        Some((text, glitches > 0))
    }
}

/// A count kept short however large it grows: 950, 1.2 thousand, 3.4 million.
fn short_count(n: u32, strings: &Strings) -> String {
    let (value, unit) = match n {
        0..1000 => return n.to_string(),
        1000..1_000_000 => (n as f32 / 1000.0, strings.count_thousand),
        _ => (n as f32 / 1_000_000.0, strings.count_million),
    };
    let number = if value < 10.0 { format!("{value:.1}") } else { format!("{value:.0}") };
    // A comma where the language writes one.
    format!("{} {unit}", if strings.decimal_comma { number.replace('.', ",") } else { number })
}

/// The width of the column naming the settings pages, and the height every
/// page is given, so that the window keeps its size from page to page.
const SETTINGS_MENU_WIDTH: f32 = 168.0;
const SETTINGS_PAGE_HEIGHT: f32 = 320.0;

/// The general page: language and how the program behaves.
fn settings_general(ui: &mut Ui, core: &mut Core, strings: &Strings) {
    ui.label(egui::RichText::new(strings.language).font(theme::text(13.5)));
    let selected = match core.config.settings.language {
        None => 0,
        Some(Language::Uk) => 1,
        Some(Language::Ru) => 2,
        Some(Language::En) => 3,
    };
    if let Some(choice) = widgets::segmented(ui, &[strings.language_auto, "Українська", "Русский", "English"], selected) {
        core.config.settings.language = [None, Some(Language::Uk), Some(Language::Ru), Some(Language::En)][choice];
        core.commit();
    }
    settings_divider(ui);
    let mut to_tray = core.config.settings.close_to_tray;
    if widgets::toggle(ui, &mut to_tray, strings.close_to_tray, strings.close_to_tray_hint) {
        core.config.settings.close_to_tray = to_tray;
        core.commit();
    }
    let mut stay = core.config.settings.cables_stay;
    if widgets::toggle(ui, &mut stay, strings.cables_stay, strings.cables_stay_hint) {
        core.config.settings.cables_stay = stay;
        core.commit();
    }
    settings_divider(ui);
    let mut auto = core.config.settings.autostart;
    if widgets::toggle(ui, &mut auto, strings.autostart, strings.autostart_hint) {
        match autostart::set(auto) {
            Ok(()) => {
                core.config.settings.autostart = auto;
                core.commit();
            }
            Err(error) => log::error!("could not change autostart: {error}"),
        }
    }
    settings_divider(ui);
    let mut hints = core.config.settings.hints;
    if widgets::toggle(ui, &mut hints, strings.hints, strings.hints_hint) {
        core.config.settings.hints = hints;
        core.commit();
    }
}

/// The looks page: the theme and the accent colour.
fn settings_looks(ui: &mut Ui, core: &mut Core, strings: &Strings) {
    ui.label(egui::RichText::new(strings.theme_label).font(theme::text(13.5)));
    let themes = [theme::Theme::Graphite, theme::Theme::Midnight, theme::Theme::Light];
    let selected = themes.iter().position(|theme| *theme == core.config.settings.theme).unwrap_or(0);
    let labels = [strings.theme_graphite, strings.theme_midnight, strings.theme_light];
    if let Some(choice) = widgets::segmented(ui, &labels, selected) {
        core.config.settings.theme = themes[choice];
        core.commit();
    }
    settings_divider(ui);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(strings.ui_scale).font(theme::text(13.5)));
    });
    // "Auto" first, then the sizes.
    let scales = crate::config::UI_SCALES;
    let mut labels: Vec<String> = vec![strings.ui_scale_auto.to_owned()];
    labels.extend(scales.iter().map(|scale| format!("{:.0}%", scale * 100.0)));
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let selected = match core.config.settings.ui_scale {
        None => 0,
        Some(chosen) => scales.iter().position(|scale| (scale - chosen).abs() < 0.001).map_or(usize::MAX, |place| place + 1),
    };
    if let Some(choice) = widgets::segmented(ui, &labels, selected) {
        core.config.settings.ui_scale = choice.checked_sub(1).map(|place| scales[place]);
        core.commit();
    }
    ui.add(egui::Label::new(egui::RichText::new(strings.ui_scale_hint).font(theme::text(11.5)).color(theme::col().text_dim)).wrap());
    settings_divider(ui);
    let accent = core.config.settings.accent.unwrap_or(theme::DEFAULT_ACCENT);
    let mut picked = None;
    // A few ready colours, at the right of their row...
    let presets: [[u8; 3]; 6] = [theme::DEFAULT_ACCENT, [233, 22, 152], [163, 230, 53], [45, 212, 191], [251, 146, 60], [56, 189, 248]];
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.accent, theme::text(13.5), theme::col().text);
    for (index, preset) in presets.iter().enumerate() {
        let center = pos2(row.right() - 11.0 - (presets.len() - 1 - index) as f32 * 26.0, row.center().y);
        let hit = Rect::from_center_size(center, vec2(24.0, 24.0));
        let response = ui.interact(hit, ui.scope_id().with(("accent", index)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let color = Color32::from_rgb(preset[0], preset[1], preset[2]);
        ui.painter().circle_filled(center, if response.hovered() { 8.5 } else { 7.5 }, color);
        if *preset == accent {
            ui.painter().circle_stroke(center, 10.5, Stroke::new(1.5, theme::col().text));
        }
        if response.clicked() {
            picked = Some(*preset);
        }
    }
    // ...and any hue at all, on a line of its own that says so.
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.accent_custom, theme::text(12.5), theme::col().text_dim);
    let hue_bar = Rect::from_min_max(pos2(row.left() + 150.0, row.top() + 5.0), pos2(row.right(), row.bottom() - 5.0));
    let mut hue = egui::ecolor::Hsva::from(Color32::from_rgb(accent[0], accent[1], accent[2])).h;
    if widgets::slider(ui, hue_bar, ui.scope_id().with("accent-hue"), &mut hue, theme::col().accent, false) {
        let [r, g, b] = egui::ecolor::Hsva::new(hue.clamp(0.0, 0.999), 0.58, 0.96, 1.0).to_srgb();
        picked = Some([r, g, b]);
    }
    if let Some(accent) = picked {
        core.config.settings.accent = (accent != theme::DEFAULT_ACCENT).then_some(accent);
        core.commit();
    }
}

/// The about page: the program, its author, its source, its licence, and
/// whether a newer one is out.
fn settings_about(ui: &mut Ui, core: &mut Core, updates: &crate::update::Updates, strings: &Strings) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("OXO LineMix").font(theme::strong(15.0)).color(theme::col().text));
        ui.label(egui::RichText::new(env!("CARGO_PKG_VERSION")).font(theme::text(12.5)).color(theme::col().text_faint));
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(strings.about_author).font(theme::text(13.0)).color(theme::col().text_dim));
        if settings_link(ui, "OXOPOHA").clicked() {
            crate::open_url(AUTHOR_URL);
        }
    });
    if settings_link(ui, strings.about_source).clicked() {
        crate::open_url(REPOSITORY_URL);
    }
    ui.add_space(4.0);
    ui.label(egui::RichText::new(strings.about_licence).font(theme::text(11.5)).color(theme::col().text_faint));
    settings_divider(ui);
    settings_updates(ui, core, updates, strings);
}

/// Whether a newer LineMix is out: asked once a day, or now; fetched,
/// checked against the sum GitHub keeps for it, and started on request.
fn settings_updates(ui: &mut Ui, core: &mut Core, updates: &crate::update::Updates, strings: &Strings) {
    use crate::update::{Failure, UpdateState};
    let mut check = core.config.settings.check_updates;
    if widgets::toggle(ui, &mut check, strings.check_updates, strings.check_updates_hint) {
        core.config.settings.check_updates = check;
        core.touch();
    }
    let note = |ui: &mut Ui, text: &str| {
        ui.label(egui::RichText::new(text).font(theme::text(12.5)).color(theme::col().text_dim));
    };
    let state = updates.state();
    ui.horizontal(|ui| match &state {
        UpdateState::Unknown => {
            if widgets::button(ui, strings.update_check_now, ButtonKind::Normal).clicked() {
                updates.check();
            }
        }
        UpdateState::Checking => note(ui, strings.update_checking),
        UpdateState::UpToDate => {
            note(ui, strings.update_latest);
            if widgets::button(ui, strings.update_check_now, ButtonKind::Normal).clicked() {
                updates.check();
            }
        }
        UpdateState::Available(release) => {
            note(ui, &strings.update_available.replace("{}", &release.version));
            if release.installer.is_some() && crate::update::installed() {
                if widgets::button(ui, strings.update_get, ButtonKind::Primary).clicked() {
                    updates.download();
                }
            } else if widgets::button(ui, strings.update_page, ButtonKind::Normal).clicked() {
                crate::open_url(&release.page);
            }
        }
        UpdateState::Downloading(release) => note(ui, &strings.update_downloading.replace("{}", &release.version)),
        UpdateState::Ready(release, _) => {
            note(ui, &strings.update_ready.replace("{}", &release.version));
            if widgets::button(ui, strings.update_install, ButtonKind::Primary).clicked()
                && let Some(installer) = updates.installer()
            {
                // The installer asks this program to go itself, when it is
                // about to put the new one in: started and then cancelled
                // (or never started), LineMix and its cables stay.
                if !crate::open_url(&installer.to_string_lossy()) {
                    log::warn!("update: the installer at {} did not start", installer.display());
                }
            }
        }
        UpdateState::Failed(Failure::WrongSum) => {
            note(ui, strings.update_wrong_sum);
            if widgets::button(ui, strings.update_check_now, ButtonKind::Normal).clicked() {
                updates.check();
            }
        }
        UpdateState::Failed(Failure::Unreachable(_)) => {
            note(ui, strings.update_unreachable);
            if widgets::button(ui, strings.update_check_now, ButtonKind::Normal).clicked() {
                updates.check();
            }
        }
        UpdateState::Failed(Failure::NotKept(_)) => {
            note(ui, strings.update_not_kept);
            if widgets::button(ui, strings.update_check_now, ButtonKind::Normal).clicked() {
                updates.check();
            }
        }
    });
}

/// One page's name in the column at the left of the settings.
fn settings_menu_item(ui: &mut Ui, glyph: &str, name: &str, chosen: bool) -> egui::Response {
    let c = theme::col();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let fill = if chosen {
        widgets::lerp_color(c.card, c.control, 0.14)
    } else if response.hovered() {
        c.raised
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    if chosen {
        let bar = Rect::from_min_size(pos2(rect.left(), rect.center().y - 8.0), vec2(3.0, 16.0));
        ui.painter().rect_filled(bar, CornerRadius::same(2), c.control);
    }
    let ink = if chosen { c.text } else { c.text_dim };
    ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::icons(13.0), if chosen { c.control } else { c.text_faint });
    let label = widgets::elided(ui, name, if chosen { theme::strong(13.0) } else { theme::text(13.0) }, ink, rect.width() - 40.0);
    ui.painter().galley(pos2(rect.left() + 34.0, rect.center().y - label.size().y / 2.0), label, ink);
    response
}

/// Where the author is found: their Telegram.
const AUTHOR_URL: &str = "https://t.me/OXOPOHA_1";
/// Where the program's source is.
const REPOSITORY_URL: &str = "https://github.com/OXOPOHA-1/OXO-LineMix";

/// Where the controls of a settings row begin, from its left edge.
const SETTING_LABEL_WIDTH: f32 = 160.0;

/// A row of the settings: what it is on the left, and what it does when the
/// pointer rests on that, if `hint` says; returns the room for its control
/// on the right.
fn setting_row(ui: &mut Ui, label: &str, hint: &str) -> Rect {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let width = SETTING_LABEL_WIDTH - 12.0;
    let galley = widgets::elided(ui, label, theme::text(13.5), theme::col().text, width);
    let at = pos2(row.left(), row.center().y - galley.size().y / 2.0);
    let label_rect = Rect::from_min_size(at, galley.size());
    ui.painter().galley(at, galley, theme::col().text);
    if !hint.is_empty() {
        ui.interact(label_rect, ui.scope_id().with(("setting-hint", label)), Sense::hover()).on_hover_text(hint);
    }
    Rect::from_min_max(pos2(row.left() + SETTING_LABEL_WIDTH, row.top()), row.max)
}

/// A volume slider filling `rect`, with the percentage at its end.
fn volume_control(ui: &mut Ui, rect: Rect, id: egui::Id, gain: &mut f32) -> bool {
    let slider = Rect::from_min_max(pos2(rect.left() + 4.0, rect.top() + 7.0), pos2(rect.right() - 48.0, rect.bottom() - 7.0));
    let changed = widgets::volume_slider(ui, slider, id, gain, theme::col().control, false);
    let percent = format!("{:.0}%", widgets::gain_to_volume(*gain) * 100.0);
    ui.painter().text(rect.right_center(), Align2::RIGHT_CENTER, percent, theme::text(12.5), theme::col().text_dim);
    changed
}

/// The name a box holding `typed` gives: what is typed, or the name there was
/// `before` while there is nothing in it.
fn name_typed<'a>(typed: &'a str, before: Option<&'a str>) -> Option<&'a str> {
    let typed = typed.trim();
    if typed.is_empty() { before } else { Some(typed) }
}

/// Said where a sound for the listening device is set up, when no device is
/// there to play it: otherwise it would be silent without a word.
fn nowhere_to_hear(ui: &mut Ui, core: &Core, strings: &Strings, indent: f32) {
    if !core.nowhere_to_hear() {
        return;
    }
    let ink = theme::col().warning;
    let words = ui.painter().layout(strings.listen_no_device.to_owned(), theme::text(11.5), ink, ui.available_width() - 2.0 * indent);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), words.size().y + 6.0), Sense::hover());
    ui.painter().galley(pos2(rect.left() + indent, rect.top() + 3.0), words, ink);
}

/// The name of a group of settings rows, with what the group is for when the
/// pointer rests on it, if `hint` says.
fn settings_heading(ui: &mut Ui, title: &str, hint: &str) {
    ui.add_space(4.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let label = ui.painter().text(row.left_center(), Align2::LEFT_CENTER, title.to_uppercase(), theme::strong(10.5), theme::col().text_faint);
    if !hint.is_empty() {
        ui.interact(label, ui.scope_id().with(("heading-hint", title)), Sense::hover()).on_hover_text(hint);
    }
}

/// A thin line between two rows of a settings group.
fn settings_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, widgets::lerp_color(theme::col().border, theme::col().card, 0.5)));
}

/// Text that opens a page: the control colour, underlined under the pointer.
fn settings_link(ui: &mut Ui, text: &str) -> egui::Response {
    let c = theme::col();
    let response = ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(13.0)).color(c.control)).sense(Sense::click()));
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if response.hovered() {
        let rect = response.rect;
        ui.painter().hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(1.0, c.control));
    }
    response
}

/// "Also on: Microphone, Stream cable" for the other things on the key of
/// `id`, or `None` if the key is its alone.
fn also_on(core: &Core, id: Id, strings: &Strings) -> Option<String> {
    let others = core.config.sharing_key(id);
    if others.is_empty() {
        return None;
    }
    let names: Vec<String> = others
        .into_iter()
        .map(|other| {
            // The "next" and "previous" keys of a switch are named by it.
            match core.config.switch_of_key(other) {
                Some((switch, back)) => {
                    let which = if back { strings.switch_prev } else { strings.switch_next };
                    format!("{} ({})", switch.name, which.to_lowercase())
                }
                None if other == crate::config::REWIND_KEY => strings.rewind.to_lowercase(),
                None if core.config.is_profile(other) => format!("{} «{}»", strings.profile.to_lowercase(), core.name_of(other)),
                None => core.name_of(other),
            }
        })
        .collect();
    Some(format!("{} {}", strings.also_on, names.join(", ")))
}

/// Why a key cannot be kept to LineMix, in words.
fn refusal_text(refusal: Refusal, strings: &Strings) -> &'static str {
    match refusal {
        Refusal::System => strings.intercept_refused_system,
        Refusal::Lock => strings.intercept_refused_lock,
        Refusal::Mouse => strings.intercept_refused_mouse,
    }
}

/// With `LINEMIX_FPS` set, the main window's frames in time: what its own
/// code took, and what the whole frame took last time (eframe's count,
/// with painting), averaged, into the log with the frame census.
fn frame_cost(ours: f32, whole: Option<f32>) {
    static COST: parking_lot::Mutex<(f32, f32, u32)> = parking_lot::Mutex::new((0.0, 0.0, 0));
    if std::env::var_os("LINEMIX_FPS").is_none() {
        return;
    }
    let mut cost = COST.lock();
    cost.0 += ours;
    cost.1 += whole.unwrap_or(0.0);
    cost.2 += 1;
    if cost.2 >= 150 {
        log::info!("main frame: own code {:.2} ms, whole frame {:.2} ms (average of {})", cost.0 / cost.2 as f32 * 1000.0, cost.1 / cost.2 as f32 * 1000.0, cost.2);
        *cost = (0.0, 0.0, 0);
    }
}

/// With `LINEMIX_FPS` set, how many frames each kind of window drew over
/// the last five seconds, and what asked for them, written to the log: for
/// finding a window that draws when it has no need to.
pub(crate) fn frame_census(ctx: &egui::Context, what: &'static str) {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LINEMIX_FPS").is_some()) {
        return;
    }
    /// When counting began, frames by kind, and the causes seen.
    type Census = (Option<std::time::Instant>, Vec<(&'static str, u32)>, Vec<String>);
    static COUNTS: parking_lot::Mutex<Census> = parking_lot::Mutex::new((None, Vec::new(), Vec::new()));
    let mut counts = COUNTS.lock();
    let started = *counts.0.get_or_insert_with(std::time::Instant::now);
    match counts.1.iter_mut().find(|(name, _)| *name == what) {
        Some((_, count)) => *count += 1,
        None => counts.1.push((what, 1)),
    }
    for cause in ctx.repaint_causes() {
        let cause = format!("{what}: {cause}");
        if !counts.2.contains(&cause) && counts.2.len() < 40 {
            counts.2.push(cause);
        }
    }
    if started.elapsed().as_secs_f32() >= 5.0 {
        let seconds = started.elapsed().as_secs_f32();
        let rates: Vec<String> = counts.1.iter().map(|(name, count)| format!("{name} {:.1}/s", *count as f32 / seconds)).collect();
        log::info!("frames: {}; asked by: {}", rates.join(", "), counts.2.join(" | "));
        *counts = (Some(std::time::Instant::now()), Vec::new(), Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_taken_out_letter_by_letter_is_the_one_there_was() {
        let before = Some("Stream");
        // Not the last letter left, "S".
        let given: Vec<_> = ["Strea", "S", "", "  ", " Show "].map(|typed| name_typed(typed, before)).into();
        assert_eq!(given, [Some("Strea"), Some("S"), before, before, Some("Show")]);
        assert_eq!(name_typed("", None), None);
    }

    #[test]
    fn the_drag_hint_sits_in_the_free_space_below_the_cards_or_else_at_the_bottom() {
        let window = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
        let size = vec2(300.0, 16.0);
        // Cards end at 300: the hint is centred horizontally, and between 314 and 686.
        let (spot, fits) = hint_spot(window, 300.0, size);
        assert!(fits);
        assert_eq!(spot.x, 500.0);
        assert!(spot.y - size.y / 2.0 > 314.0 && spot.y + size.y / 2.0 < 686.0);
        // Cards reach the bottom: no free room, so the hint goes to the bottom edge.
        let (spot, fits) = hint_spot(window, 690.0, size);
        assert!(!fits);
        assert_eq!(spot.x, 500.0);
        assert!(spot.y + size.y / 2.0 <= window.bottom());
        assert!(spot.y > 600.0);
    }

    /// Which card a pointer path (time and place) takes by resting on it.
    fn dwell_choice(path: &[(f64, Pos2)], cards: &[Rect]) -> Option<usize> {
        let mut dwell = Dwell::default();
        path.iter().find_map(|&(time, at)| dwell.update(time, cards.iter().position(|card| card.contains(at))))
    }

    #[test]
    fn resting_on_a_card_for_half_a_second_takes_it_and_nothing_else_does() {
        let cards = [
            Rect::from_min_size(pos2(100.0, 100.0), vec2(150.0, 28.0)),
            Rect::from_min_size(pos2(100.0, 134.0), vec2(150.0, 28.0)),
        ];
        let on = |card: usize| cards[card].center();
        let away = pos2(0.0, 0.0);
        // Rests on the second card long enough.
        let path = [(0.0, away), (0.1, on(1)), (0.3, on(1)), (0.65, on(1))];
        assert_eq!(dwell_choice(&path, &cards), Some(1));
        // Passes over the first, rests on the second: the pass does not count.
        let path = [(0.0, on(0)), (0.2, on(0)), (0.3, on(1)), (0.9, on(1))];
        assert_eq!(dwell_choice(&path, &cards), Some(1));
        // Moving between cards, or off them, starts the wait again.
        let path = [(0.0, on(0)), (0.4, on(1)), (0.8, on(0)), (1.2, away), (1.6, on(1))];
        assert_eq!(dwell_choice(&path, &cards), None);
        // No card rested on: nothing is chosen (the caller then takes the newest).
        assert_eq!(dwell_choice(&[(0.0, away), (2.0, away)], &cards), None);
        assert_eq!(dwell_choice(&[], &cards), None);
        // Progress for the card's filling edge.
        let mut dwell = Dwell::default();
        dwell.update(1.0, Some(0));
        assert_eq!(dwell.progress(1.25), Some((0, 0.5)));
    }

    #[test]
    fn the_cards_of_several_cables_sit_beside_the_pointer_inside_the_window() {
        let window = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
        // Beside a dot in the middle: to the right, one card per cable, apart, in order.
        let cards = dwell_cards(pos2(400.0, 300.0), 3, window);
        assert_eq!(cards.len(), 3);
        assert!(cards.iter().all(|card| card.left() > 400.0 && window.contains_rect(*card)));
        assert!(cards[0].bottom() < cards[1].top() && cards[1].bottom() < cards[2].top());
        // The pointer is within a short move of each.
        assert!(cards.iter().all(|card| card.center().distance(pos2(400.0, 300.0)) < 120.0));
        // At the right edge they go to the left; near a corner they still fit.
        let cards = dwell_cards(pos2(990.0, 5.0), 4, window);
        assert!(cards.iter().all(|card| card.right() < 990.0 && window.contains_rect(*card)));
        // Too many for one column: more columns, still inside, none overlapping.
        let cards = dwell_cards(pos2(300.0, 400.0), 30, window);
        assert!(cards.iter().all(|card| window.contains_rect(*card)));
        assert!(cards.iter().enumerate().all(|(i, a)| cards[i + 1..].iter().all(|b| !a.intersects(*b))));
    }

    #[test]
    fn the_sheet_is_as_tall_as_its_tallest_column_plus_a_margin() {
        let pitch = CARD_HEIGHT + CARD_GAP;
        // Nothing yet: the box of an empty column.
        assert_eq!(sheet_height(0, 0, 0), EMPTY_BOX + SHEET_MARGIN);
        // 15 and 15: the cards and the gaps between them.
        assert_eq!(sheet_height(15, 15, 0), 15.0 * pitch - CARD_GAP + SHEET_MARGIN);
        // The tallest decides, whichever it is; blocks are shorter cards.
        assert_eq!(sheet_height(2, 15, 3), 15.0 * pitch - CARD_GAP + SHEET_MARGIN);
        let blocks = 40;
        assert_eq!(sheet_height(1, 1, blocks), blocks as f32 * (BLOCK_CARD + CARD_GAP) - CARD_GAP + SHEET_MARGIN);
        // One column empty does not shrink the sheet below the other's cards.
        assert_eq!(sheet_height(0, 5, 0), 5.0 * pitch - CARD_GAP + SHEET_MARGIN);
    }

    #[test]
    fn an_edge_held_resizes_the_window_and_one_tapped_does_not() {
        use egui::viewport::ResizeDirection as Edge;
        use egui::{Event, PointerButton, RawInput, ViewportCommand, ViewportId};
        let window = Rect::from_min_size(pos2(0.0, 0.0), vec2(1160.0, 680.0));
        let ctx = egui::Context::default();
        let header = Rect::from_min_max(window.min, pos2(window.right(), HEADER_HEIGHT));
        // Which edge Windows is told of in a frame with these events, and
        // whether the title bar takes the window, to move it.
        let told = |events: Vec<Event>| {
            let mut moved = false;
            let input = RawInput { screen_rect: Some(window), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                App::resize_by_edges(ui.ctx(), window);
                let bar = ui.interact(header, ui.scope_id().with("title-bar"), Sense::click_and_drag());
                moved = App::edge_under_pointer(ui.ctx(), window).is_none() && floating::taken(ui, &bar);
            });
            // Nothing is painted here, so nobody takes the textures.
            output.textures_delta.clear();
            let commands = output.viewport_output.remove(&ViewportId::ROOT).map_or(Vec::new(), |root| root.commands);
            let edge = commands.into_iter().find_map(|command| match command {
                ViewportCommand::BeginResize(edge) => Some(edge),
                _ => None,
            });
            (edge, moved)
        };
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        for (at, edge) in [
            (pos2(2.0, 400.0), Edge::West),
            (pos2(1158.0, 400.0), Edge::East),
            (pos2(500.0, 2.0), Edge::North),
            (pos2(500.0, 678.0), Edge::South),
            (pos2(1158.0, 678.0), Edge::SouthEast),
        ] {
            assert_eq!(told(vec![Event::PointerMoved(at), button(at, true)]), (Some(edge), false));
            assert_eq!(told(vec![button(at, false)]), (None, false));
            // Windows would go on resizing until the next click.
            assert_eq!(told(vec![button(at, true), button(at, false)]), (None, false));
        }
        // The title bar moves it, all but its very top: never both at once.
        for y in 0..HEADER_HEIGHT as usize {
            let at = pos2(500.0, y as f32 + 0.5);
            let expected = if y < 5 { (Some(Edge::North), false) } else { (None, true) };
            assert_eq!(told(vec![Event::PointerMoved(at), button(at, true)]), expected, "{y}");
            told(vec![button(at, false)]);
        }
        let inside = pos2(500.0, 400.0);
        assert_eq!(told(vec![Event::PointerMoved(inside), button(inside, true)]), (None, false));
    }

    #[test]
    fn dragging_near_an_edge_scrolls_towards_it_faster_the_closer_and_not_elsewhere() {
        let (top, bottom, dt) = (100.0, 600.0, 0.01);
        // Well inside: nothing.
        assert_eq!(edge_scroll(350.0, top, bottom, dt), 0.0);
        assert_eq!(edge_scroll(top + EDGE_ZONE, top, bottom, dt), 0.0);
        // Near the top the sheet moves down (positive), near the bottom up.
        let near_top = edge_scroll(top + EDGE_ZONE / 2.0, top, bottom, dt);
        let at_top = edge_scroll(top, top, bottom, dt);
        assert!(near_top > 0.0 && at_top > near_top);
        assert!(edge_scroll(bottom - EDGE_ZONE / 2.0, top, bottom, dt) < 0.0);
        // At the edge and beyond it, the top speed.
        assert!((at_top - EDGE_SPEED * dt).abs() < 1e-4);
        assert_eq!(edge_scroll(top - 300.0, top, bottom, dt), at_top);
        assert_eq!(edge_scroll(bottom + 300.0, top, bottom, dt), -at_top);
        // Proportional to the time of the frame.
        assert!((edge_scroll(top, top, bottom, 0.02) - 2.0 * at_top).abs() < 1e-4);
    }
}
