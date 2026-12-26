//! The window of a soundboard: its sounds as tiles, each played and stopped
//! by a click or its key.
//!
//! From the top: finding a sound and adding more; who hears the sounds, and
//! how loud they are; the sounds; and what is playing now. The settings of a
//! sound (its pencil, or the right button) and of the board (the gear) open
//! in a drawer at the side, so that the sounds stay where they are. The
//! sounds scroll by themselves: everything else is always there.
//!
//! A click plays a sound and the next stops it, whatever its key does. Sounds
//! come in through a file dialog that takes many files at once, or by
//! dropping files on the window; a tile dragged elsewhere moves there.

use std::path::PathBuf;
use std::time::Duration;

use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Align2, Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, pos2, vec2};
use linemix_engine::fx::{MAX_PADS, Pad, PadAction, PadHearers, PadMode, SOUND_SHAPE, SoundShape, SoundboardSpec, SoundStatus, look_at_sound, sound_shape, sound_status};
use linemix_engine::{Effect, Id};

use super::App;
use super::fx::{ParamPlace, Scale, param_at, param_tall};
use crate::boards::{Now, Reach};
use crate::config::HotkeyMode;
use crate::core::Core;
use crate::i18n::Strings;
use crate::import::{self, FileKind};
use crate::theme::{self, icon};
use crate::widgets::{self, ButtonKind};

/// A file dialog for sounds that is open: for which pad, and whether it
/// gives one sound another file (rather than adding sounds).
pub(super) struct PadDialog {
    owner: Id,
    slot: u64,
    replace: Option<u64>,
    answer: Receiver<Vec<PathBuf>>,
}

/// What the drawer at the side of the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Drawer {
    /// The settings of this sound.
    Sound(u64),
    /// The settings of the board.
    Board,
}

const TILE_HEIGHT: f32 = 88.0;
const TILE_GAP: f32 = 8.0;
/// The narrowest a tile gets before there are fewer in a row.
const TILE_NARROWEST: f32 = 126.0;
/// Room for the grid's scroll bar.
const BAR_ROOM: f32 = 10.0;
/// The least the sounds take, so that a board of a few does not look like a
/// crack between two strips.
const GRID_SHORTEST: f32 = 3.0 * (TILE_HEIGHT + TILE_GAP);
/// Height of the strip that says what is playing.
const NOW_HEIGHT: f32 = 48.0;
/// The drawer, and the gap before it.
const DRAWER_WIDTH: f32 = 320.0;
const DRAWER_GAP: f32 = 12.0;
/// From how many sounds on a search is offered.
const SEARCH_FROM: usize = 9;
/// How near the edge of the sounds a tile is dragged for them to scroll, and
/// how fast they do at the edge itself, in points a second.
const EDGE: f32 = 44.0;
const EDGE_SPEED: f32 = 700.0;

/// The ways a sound answers its key, in the order offered.
const MODES: [PadMode; 5] = [PadMode::Toggle, PadMode::Pause, PadMode::Restart, PadMode::Overlap, PadMode::Hold];
/// The icons a sound can be given, from Windows' emoji font: laughs and
/// moods, hands, noises and music, animals, games, and the rest of the world.
#[rustfmt::skip]
const ICONS: [&str; 96] = [
    "😂", "🤣", "😎", "😍", "😭", "😱", "😡", "🤡",
    "😈", "🥳", "🤔", "😴", "🤮", "🤯", "🥶", "😏",
    "💀", "👻", "👽", "🤖", "💩", "👀", "💋", "💪",
    "👏", "👍", "👎", "👋", "🙏", "👌", "👊", "🤝",
    "🔥", "💥", "💯", "⚡", "🎉", "💣", "🔫", "🔨",
    "🎺", "🎸", "🎹", "🥁", "🎷", "🎻", "🎤", "🎧",
    "🎵", "🔔", "📢", "📣", "🚨", "⏰", "📞", "🎬",
    "🐱", "🐶", "🐸", "🐷", "🐔", "🐵", "🦆", "🐺",
    "🦁", "🐍", "🐴", "🐮", "🐝", "🦄", "🐻", "🐟",
    "🏆", "🎮", "🎲", "⚽", "🏀", "💰", "💎", "👑",
    "🚀", "🚗", "🚂", "🚁", "🚪", "💡", "🎁", "🍺",
    "🍕", "🍌", "🌧", "🌊", "⭐", "🌙", "❤", "💔",
];
const HEARERS: [PadHearers; 3] = [PadHearers::Everyone, PadHearers::Others, PadHearers::Me];

mod glyph {
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const STOP: &str = "\u{E71A}";
    pub const LOOP: &str = "\u{E8EE}";
    pub const PENCIL: &str = "\u{E70F}";
    pub const MUSIC: &str = "\u{EC4F}";
    pub const SEARCH: &str = "\u{E721}";
    pub const WARNING: &str = "\u{E7BA}";
}

fn mode_texts(mode: PadMode, strings: &Strings) -> (&'static str, &'static str) {
    match mode {
        PadMode::Restart => (strings.pad_restart, strings.pad_restart_hint),
        PadMode::Overlap => (strings.pad_overlap, strings.pad_overlap_hint),
        PadMode::Toggle => (strings.pad_toggle, strings.pad_toggle_hint),
        PadMode::Pause => (strings.pad_pause, strings.pad_pause_hint),
        PadMode::Hold => (strings.pad_hold, strings.pad_hold_hint),
    }
}

fn hearers_texts(hearers: PadHearers, strings: &Strings) -> (&'static str, &'static str) {
    match hearers {
        PadHearers::Everyone => (strings.hearers_everyone, strings.hearers_everyone_hint),
        PadHearers::Others => (strings.hearers_others, strings.hearers_others_hint),
        PadHearers::Me => (strings.hearers_me, strings.hearers_me_hint),
    }
}

/// "0:07", "3:25"; a sound shorter than a second is "0:01", not nothing.
fn duration(seconds: f32) -> String {
    let whole = (seconds.round() as u32).max(1);
    clock(whole)
}

fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The colour of a sound's tile: its own, or else the line's.
fn tile_color(pad: &Pad, line: Color32) -> Color32 {
    match pad.color {
        0 => line,
        n => theme::palette(n as usize - 1),
    }
}

/// What is written on `color`: dark on a light one, white on a dark one.
fn ink_on(color: Color32) -> Color32 {
    let brightness = 0.299 * f32::from(color.r()) + 0.587 * f32::from(color.g()) + 0.114 * f32::from(color.b());
    if brightness > 148.0 { Color32::from_rgb(14, 14, 16) } else { Color32::WHITE }
}

/// A sound for each file, each named after its file, with an id of its own,
/// in the colours of the palette one after another. Its key, once it has
/// one, plays and stops it, as a click does.
fn sounds_from(paths: Vec<PathBuf>, core: &mut Core, have: usize, room: usize) -> Vec<Pad> {
    paths
        .into_iter()
        .filter(|path| path.is_file())
        .take(room)
        .enumerate()
        .map(|(index, path)| Pad {
            id: core.config.allocate_id(),
            name: path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default(),
            path: path.to_string_lossy().into_owned(),
            mode: PadMode::Toggle,
            color: ((have + index) % theme::PALETTE.len()) as u8 + 1,
            ..Pad::default()
        })
        .collect()
}

/// What can be said of a sound's file.
#[derive(Clone, Debug, PartialEq)]
enum FileState {
    Ready(f32),
    Loading,
    Missing,
    Unreadable(String),
}

fn file_state(ui: &Ui, path: &str) -> FileState {
    if !file_present(ui, path) {
        return FileState::Missing;
    }
    match sound_status(path) {
        Some(SoundStatus::Ready { seconds }) => FileState::Ready(seconds),
        Some(SoundStatus::Failed(reason)) => FileState::Unreadable(reason),
        Some(SoundStatus::Loading) => FileState::Loading,
        // Nobody has asked for it: its line goes nowhere. Shown all the same.
        None => {
            look_at_sound(path);
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            FileState::Loading
        }
    }
}

/// What a soundboard's window did this frame, done once it is drawn.
#[derive(Default)]
struct Asked {
    add: bool,
    other_file: Option<u64>,
    remove: Option<u64>,
    put_back: bool,
    switch_on: bool,
    clicks: Vec<u64>,
    actions: Vec<(u64, PadAction)>,
    /// A tile let go of somewhere else: its sound, and where it goes.
    moved: Option<(u64, usize)>,
}

/// What the tiles are drawn from.
struct Board<'a> {
    spec: &'a SoundboardSpec,
    /// Sound, how far through, paused.
    playing: &'a [(u64, f32, bool)],
    line: Color32,
    on: bool,
    strings: &'a Strings,
}

impl App {
    pub(super) fn soundboard_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, owner: Id, slot_id: u64) {
        let ctx = ui.ctx().clone();
        let found = core.fx(owner).and_then(|chain| chain.slots.iter().find(|slot| slot.id == slot_id)).and_then(|slot| match &slot.effect {
            Effect::Soundboard(spec) => Some((spec.clone(), slot.enabled)),
            _ => None,
        });
        let Some((mut spec, enabled)) = found else {
            self.pane.close = true;
            return;
        };
        let original = spec.clone();
        let line = core.color_index_of(owner).map_or(theme::col().control, theme::palette);
        let standing = core.board_standing(owner, slot_id);
        let on = standing.map_or(enabled, |standing| standing.on);

        // Another board in the place of this one, from a preset or an undo:
        // a sound taken away from that one is not to be put back into this.
        let ids = |spec: &SoundboardSpec| spec.pads.iter().map(|pad| pad.id).collect::<Vec<_>>();
        if self.pane.pad_ids != ids(&spec) {
            self.pane.pad_removed = None;
            self.pane.pad_drag = None;
        }
        self.take_sound_files(&ctx, core, owner, slot_id, &mut spec);

        // What is playing, and how far: drawn as it moves.
        let playing = core.pad_playing(owner, slot_id);
        if playing.iter().any(|(_, _, paused)| !paused) || core.pads_settling() {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if spec.pads.iter().any(|pad| matches!(sound_status(&pad.path), Some(SoundStatus::Loading))) {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        // Shown no more: a sound gone, by the hand of an undo elsewhere.
        if let Some(Drawer::Sound(id)) = self.pane.pad_drawer
            && !spec.pads.iter().any(|pad| pad.id == id)
        {
            self.pane.pad_drawer = None;
        }

        let mut asked = Asked::default();
        let whole = ui.max_rect();
        let top = ui.cursor().top();
        // The drawer has its room at the right once the window has grown.
        let drawer_shown = self.pane.pad_drawer.is_some() && self.pane.drawer > 0.0;
        let left_width = if drawer_shown { whole.width() - DRAWER_WIDTH - DRAWER_GAP } else { whole.width() };
        let left = Rect::from_min_size(pos2(whole.left(), top), vec2(left_width, self.pane.room));
        let used = ui
            .scope_builder(UiBuilder::new().max_rect(left), |ui| {
                ui.set_width(left_width);
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                self.top_row(ui, &spec, strings, &mut asked);
                ui.add_space(10.0);
                hearers_row(ui, &mut spec, strings);
                if core.config.settings.hints {
                    ui.add_space(5.0);
                    notice(ui, hearers_texts(spec.hearers, strings).1, theme::col().text_faint);
                }
                if !on {
                    ui.add_space(8.0);
                    asked.switch_on = switched_off(ui, off_by_key(core, owner, slot_id), strings);
                } else {
                    // Why a sound would not be heard where it is said to be.
                    let reach = standing.map_or(Reach::Out, |standing| standing.reach);
                    let problem = match reach {
                        Reach::Nowhere if spec.hearers.others() => Some(strings.soundboard_nowhere),
                        Reach::Muted if spec.hearers.others() => Some(strings.soundboard_muted),
                        Reach::Still if spec.hearers.others() => Some(strings.soundboard_still),
                        // Heard by the user, they play all the same.
                        Reach::Asleep if spec.hearers.others() && !spec.hearers.me() => Some(strings.soundboard_asleep),
                        _ => None,
                    };
                    let deaf = match spec.hearers.me() {
                        true if core.nowhere_to_hear() => Some(strings.soundboard_no_device),
                        true if core.sounds_feed_back() => Some(strings.soundboard_feeds_back),
                        _ => None,
                    };
                    for text in problem.into_iter().chain(deaf) {
                        ui.add_space(6.0);
                        warning(ui, text);
                    }
                }
                ui.add_space(10.0);

                // The sounds take what is left between here and the strip.
                let above = ui.cursor().top() - top;
                let most = (self.pane.room - above - 10.0 - NOW_HEIGHT).max(TILE_HEIGHT);
                let board = Board { spec: &spec, playing: &playing, line, on, strings };
                self.sounds(ui, &board, most, above, &mut asked);
                // Nothing to say under an empty board but what was taken away.
                if !spec.pads.is_empty() || self.pane.pad_removed.is_some() {
                    ui.add_space(10.0);
                    self.now_playing(ui, core, &board, &mut asked);
                }
            })
            .response
            .rect
            .height();
        if drawer_shown {
            let rect = Rect::from_min_size(pos2(left.right() + DRAWER_GAP, top), vec2(DRAWER_WIDTH, used));
            self.drawer(ui, core, rect, &mut spec, line, enabled, strings, &mut asked);
        }
        self.drop_overlay(ui, Rect::from_min_size(left.min, vec2(left_width, used)), strings);

        // The window makes room for the drawer, or takes it back.
        let wide = if self.pane.pad_drawer.is_some() { DRAWER_WIDTH + DRAWER_GAP } else { 0.0 };
        if self.pane.drawer != wide {
            self.pane.drawer = wide;
            ctx.request_repaint();
        }

        // ---- What was asked, in order. ----
        if let Some((pad, to)) = asked.moved
            && let Some(from) = spec.pads.iter().position(|p| p.id == pad)
        {
            let moving = spec.pads.remove(from);
            spec.pads.insert(to.min(spec.pads.len()), moving);
        }
        if let Some(index) = asked.remove.and_then(|id| spec.pads.iter().position(|pad| pad.id == id)) {
            let removed = spec.pads.remove(index);
            core.pad_action(owner, slot_id, removed.id, PadAction::Stop);
            if core.recording == Some(removed.id) {
                core.recording = None;
            }
            self.pane.pad_drawer = None;
            self.pane.pad_removed = Some((index, removed));
            ctx.request_repaint();
        }
        if asked.put_back
            && spec.pads.len() < MAX_PADS
            && let Some((index, pad)) = self.pane.pad_removed.take()
        {
            self.pane.pad_reveal = Some(pad.id);
            spec.pads.insert(index.min(spec.pads.len()), pad);
        }
        self.pane.pad_ids = ids(&spec);
        if spec != original {
            write(core, owner, slot_id, spec.clone());
            if asked.remove.is_some() || asked.put_back {
                self.shared.hotkeys_changed();
            }
        }
        // A key waited for in settings no longer shown: the next one pressed,
        // in whatever program, would have become the sound's.
        if let Some(id) = core.recording
            && (!enabled || self.pane.pad_drawer != Some(Drawer::Sound(id)))
            && spec.pads.iter().any(|pad| pad.id == id)
        {
            core.recording = None;
            self.shared.hotkeys_changed();
        }
        if asked.switch_on {
            switch_on(core, owner, slot_id);
            // Its keys work again.
            self.shared.hotkeys_changed();
        }
        for pad in asked.clicks {
            core.pad_click(owner, slot_id, pad);
            ctx.request_repaint();
        }
        for (pad, action) in asked.actions {
            core.pad_action(owner, slot_id, pad, action);
            ctx.request_repaint();
        }
        if (asked.add || asked.other_file.is_some()) && !self.pad_dialogs.iter().any(|dialog| dialog.owner == owner && dialog.slot == slot_id) {
            let window = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
            let many = asked.other_file.is_none();
            self.pad_dialogs.push(PadDialog { owner, slot: slot_id, replace: asked.other_file, answer: import::pick_files(window, FileKind::Sound, many) });
        }
    }

    /// Files chosen in the dialog, or dropped on the window: new sounds, or
    /// another file for one.
    fn take_sound_files(&mut self, ctx: &egui::Context, core: &mut Core, owner: Id, slot: u64, spec: &mut SoundboardSpec) {
        let mut incoming: Vec<PathBuf> = Vec::new();
        let mut replacing: Option<u64> = None;
        if let Some(index) = self.pad_dialogs.iter().position(|dialog| dialog.owner == owner && dialog.slot == slot) {
            let dialog = &self.pad_dialogs[index];
            match dialog.answer.try_recv() {
                Ok(paths) => {
                    incoming = paths;
                    replacing = dialog.replace;
                    self.pad_dialogs.remove(index);
                }
                Err(TryRecvError::Disconnected) => drop(self.pad_dialogs.remove(index)),
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(150)),
            }
        }
        // Dropped files are always new sounds, whatever the dialog was for.
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().map(|file| file.path().to_path_buf()).collect::<Vec<_>>());
        if let Some(pad) = replacing
            && let Some(path) = incoming.drain(..).find(|path| path.is_file())
            && let Some(target) = spec.pads.iter_mut().find(|p| p.id == pad)
        {
            target.path = path.to_string_lossy().into_owned();
        }
        incoming.extend(dropped);
        let room = MAX_PADS.saturating_sub(spec.pads.len());
        let added = sounds_from(incoming, core, spec.pads.len(), room);
        if let Some(last) = added.last() {
            self.pane.pad_reveal = Some(last.id);
            self.pane.pad_search.clear();
        }
        spec.pads.extend(added);
    }

    /// Finding a sound, adding sounds, and the settings of the board.
    fn top_row(&mut self, ui: &mut Ui, spec: &SoundboardSpec, strings: &Strings, asked: &mut Asked) {
        let c = theme::col();
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        let open = self.pane.pad_drawer == Some(Drawer::Board);
        let gear = Rect::from_min_max(pos2(row.right() - 32.0, row.top()), row.max);
        if open {
            ui.painter().rect_filled(gear, CornerRadius::same(8), c.raised_hover);
        }
        if widgets::icon_button(ui, gear, ui.scope_id().with("board-settings"), icon::SETTINGS, 15.0, if open { c.text } else { c.text_dim })
            .on_hover_text(strings.soundboard_settings)
            .clicked()
        {
            self.pane.pad_drawer = if open { None } else { Some(Drawer::Board) };
        }
        let mut right = gear.left() - 8.0;
        let full = spec.pads.len() >= MAX_PADS;
        ui.scope_builder(UiBuilder::new().max_rect(Rect::from_min_max(row.min, pos2(right, row.bottom()))).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
            let response = ui.add_enabled_ui(!full, |ui| widgets::icon_text_button(ui, icon::ADD, strings.soundboard_add, ButtonKind::Primary)).inner;
            right = response.rect.left() - 8.0;
            let response = if full { response.on_disabled_hover_text(strings.soundboard_limit.replace("{n}", &MAX_PADS.to_string())) } else { response.on_hover_text(strings.soundboard_add_hint) };
            asked.add |= response.clicked();
        });
        let rest = Rect::from_min_max(row.min, pos2(right, row.bottom()));
        if spec.pads.len() < SEARCH_FROM {
            self.pane.pad_search.clear();
            ui.painter().text(rest.left_center(), Align2::LEFT_CENTER, count_text(spec.pads.len(), strings), theme::text(12.5), c.text_dim);
            return;
        }
        ui.scope_builder(UiBuilder::new().max_rect(rest), |ui| {
            let id = ui.scope_id().with("pad-search");
            let hint = format!("{}  ·  {}", strings.soundboard_search, spec.pads.len());
            let response = widgets::text_field(ui, id, &mut self.pane.pad_search, &hint, Some(glyph::SEARCH), rest.width(), strings.fx_search_clear);
            // Enter plays the first one found.
            if response.has_focus()
                && ui.input(|i| i.events.iter().any(|event| matches!(event, egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: false, .. })))
                && let Some(first) = found(spec, &self.pane.pad_search).first().filter(|_| !self.pane.pad_search.trim().is_empty())
            {
                asked.clicks.push(spec.pads[*first].id);
            }
        });
    }

    /// The sounds, scrolling by themselves in at most `most` points.
    /// `above` is how much of the window stands above them.
    fn sounds(&mut self, ui: &mut Ui, board: &Board, most: f32, above: f32, asked: &mut Asked) {
        let c = theme::col();
        let width = ui.available_width();
        // As tall as the drawer beside it at least, so that the strip below
        // stays at the bottom of the window.
        let beside = if self.pane.pad_drawer.is_some() { self.pane.drawer_tall - above - 10.0 - NOW_HEIGHT } else { 0.0 };
        let least = GRID_SHORTEST.max(beside).min(most);
        if board.spec.pads.is_empty() {
            asked.add |= drop_zone(ui, least.max(200.0).min(most), board.strings);
            return;
        }
        let shown = found(board.spec, &self.pane.pad_search);
        if shown.is_empty() {
            let (rect, _) = ui.allocate_exact_size(vec2(width, least), Sense::hover());
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, board.strings.soundboard_found_none, theme::text(13.0), c.text_dim);
            return;
        }
        let columns = |width: f32| (((width + TILE_GAP) / (TILE_NARROWEST + TILE_GAP)).floor() as usize).max(1);
        let tall = |columns: usize| shown.len().div_ceil(columns) as f32 * (TILE_HEIGHT + TILE_GAP) - TILE_GAP;
        // The scroll bar has room of its own, only when there is one.
        let scrolls = tall(columns(width)) > most;
        let inside = if scrolls { width - BAR_ROOM } else { width };
        let columns = columns(inside);
        let height = tall(columns).max(least).min(most);
        let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            egui::ScrollArea::vertical().id_salt("pad-grid").max_height(height).min_scrolled_height(height).auto_shrink([false, false]).show(ui, |ui| {
                let (grid, _) = ui.allocate_exact_size(vec2(inside, tall(columns)), Sense::hover());
                self.tiles(ui, board, &shown, Grid { rect: grid, columns, count: shown.len() }, area, asked);
            });
        });
    }

    /// The tiles. One being dragged follows the pointer and the others make
    /// room for it; near the edge of `area` they scroll past it.
    fn tiles(&mut self, ui: &mut Ui, board: &Board, shown: &[usize], grid: Grid, area: Rect, asked: &mut Asked) {
        let Board { spec, line, .. } = *board;
        let searching = shown.len() < spec.pads.len();
        let size = grid.place(0).size();

        // While a tile is dragged, the order shown is the order it would make.
        let dragging = self.pane.pad_drag.filter(|_| !searching).and_then(|(id, grab)| shown.iter().position(|&i| spec.pads[i].id == id).map(|from| (id, from, grab)));
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let mut order = shown.to_vec();
        let mut target = None;
        if let (Some((_, from, grab)), Some(at)) = (dragging, pointer) {
            let to = grid.at(at - grab + size / 2.0);
            let moving = order.remove(from);
            order.insert(to, moving);
            target = Some(to);
            let pull = edge_pull(at.y, area);
            if pull != 0.0 {
                let dt = ui.input(|i| i.stable_dt).min(0.05);
                ui.scroll_with_delta(vec2(0.0, -pull * EDGE_SPEED * dt));
                ui.ctx().request_repaint();
            }
        }

        let selected = |pane: &super::floating::Pane, id: u64| pane.pad_drawer == Some(Drawer::Sound(id));
        let mut lifted = None;
        for (n, &index) in order.iter().enumerate() {
            let pad = &spec.pads[index];
            let place = grid.place(n);
            if self.pane.pad_reveal == Some(pad.id) {
                self.pane.pad_reveal = None;
                ui.scroll_to_rect(place.expand(TILE_GAP), None);
            }
            if dragging.is_some_and(|(id, ..)| id == pad.id) {
                // Its place is shown empty; the tile itself is drawn last, on top.
                placeholder(ui, place, tile_color(pad, line));
                lifted = Some((index, n));
                continue;
            }
            // Out of sight: nothing to draw, nothing to click.
            if !ui.is_rect_visible(place) {
                continue;
            }
            let answer = pad_tile(ui, place, pad, board, selected(&self.pane, pad.id), !searching);
            self.answer(answer, pad.id, place, asked);
        }
        let Some((index, n)) = lifted else { return };
        let pad = &spec.pads[index];
        let grab = dragging.map_or(Vec2::ZERO, |(_, _, grab)| grab);
        let rect = pointer.map_or(grid.place(n), |at| Rect::from_min_size(at - grab, size));
        ui.painter().rect_filled(rect.translate(vec2(0.0, 5.0)).expand(2.0), CornerRadius::same(12), Color32::from_black_alpha(70));
        let answer = pad_tile(ui, rect, pad, board, selected(&self.pane, pad.id), true);
        self.answer(answer, pad.id, rect, asked);
        if self.pane.pad_drag.is_none()
            && let Some(to) = target
        {
            // Let go: the sounds take the order shown.
            asked.moved = Some((pad.id, to));
        }
    }

    /// Do what the pointer asked of a tile.
    fn answer(&mut self, answer: TileAnswer, pad: u64, rect: Rect, asked: &mut Asked) {
        match answer {
            TileAnswer::Nothing => {}
            TileAnswer::Click => asked.clicks.push(pad),
            TileAnswer::Settings => {
                let this = Some(Drawer::Sound(pad));
                self.pane.pad_drawer = if self.pane.pad_drawer == this { None } else { this };
                self.pane.pad_reveal = Some(pad);
            }
            TileAnswer::DragStart(at) => self.pane.pad_drag = Some((pad, at - rect.min)),
            TileAnswer::DragEnd => self.pane.pad_drag = None,
        }
    }

    /// The strip at the bottom: what is playing and stopping it, or else a
    /// word on how the board works, and putting back a sound taken away.
    fn now_playing(&mut self, ui: &mut Ui, core: &Core, board: &Board, asked: &mut Asked) {
        let c = theme::col();
        let Board { spec, playing, strings, .. } = *board;
        let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), NOW_HEIGHT), Sense::hover());
        ui.painter().rect_filled(strip, CornerRadius::same(10), c.header);
        let inner = strip.shrink2(vec2(12.0, 0.0));
        // The newest that is heard, or else the newest that rests.
        let latest = playing.iter().rev().find(|(_, _, paused)| !paused).or(playing.last());
        let Some((pad, progress, paused)) = latest.and_then(|(id, progress, paused)| spec.pads.iter().find(|pad| pad.id == *id).map(|pad| (pad, *progress, *paused))) else {
            let mut right = inner.right();
            let text = match &self.pane.pad_removed {
                Some((_, pad)) => {
                    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                        let response = widgets::button(ui, strings.soundboard_undo, ButtonKind::Normal);
                        right = response.rect.left() - 10.0;
                        asked.put_back |= response.clicked();
                    });
                    strings.soundboard_removed.replace("{name}", &pad.name)
                }
                None if spec.pads.is_empty() => String::new(),
                None if core.config.settings.hints => strings.soundboard_click_hint.to_owned(),
                None => count_text(spec.pads.len(), strings),
            };
            let galley = widgets::elided(ui, &text, theme::text(12.0), c.text_faint, right - inner.left());
            ui.painter().galley(pos2(inner.left(), inner.center().y - galley.size().y / 2.0), galley, c.text_faint);
            return;
        };

        // Resting and going on.
        let color = tile_color(pad, board.line);
        let button = Rect::from_center_size(pos2(inner.left() + 15.0, inner.center().y), vec2(30.0, 30.0));
        let (sign, tip, action) = if paused { (glyph::PLAY, strings.soundboard_resume, PadAction::Resume) } else { (glyph::PAUSE, strings.soundboard_pause, PadAction::Pause) };
        let response = ui.interact(button, ui.scope_id().with("now-pause"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip);
        ui.painter().circle_filled(button.center(), if response.hovered() { 15.5 } else { 14.5 }, color);
        ui.painter().text(button.center(), Align2::CENTER_CENTER, sign, theme::icons(12.0), ink_on(color));
        if response.clicked() {
            asked.actions.push((pad.id, action));
        }

        // Stopping, and putting back a sound taken away meanwhile.
        let sounds = {
            let mut ids: Vec<u64> = playing.iter().map(|(id, _, _)| *id).collect();
            ids.sort_unstable();
            ids.dedup();
            ids.len()
        };
        let mut right = inner.right();
        ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
            let label = if sounds > 1 { format!("{}: {sounds}", strings.soundboard_stop_all) } else { strings.soundboard_stop.to_owned() };
            let response = widgets::icon_text_button(ui, glyph::STOP, &label, ButtonKind::Normal);
            right = response.rect.left() - 14.0;
            if response.clicked() {
                asked.actions.push((0, PadAction::StopAll));
            }
            if let Some((_, pad)) = &self.pane.pad_removed {
                let response = widgets::button(ui, strings.soundboard_undo, ButtonKind::Normal).on_hover_text(strings.soundboard_removed.replace("{name}", &pad.name));
                right = response.rect.left() - 14.0;
                asked.put_back |= response.clicked();
            }
        });

        // Its name, how far, and out of how long.
        let left = button.right() + 12.0;
        let time = match sound_status(&pad.path) {
            Some(SoundStatus::Ready { seconds }) => format!("{} / {}", clock((progress.clamp(0.0, 1.0) * seconds) as u32), duration(seconds)),
            _ => String::new(),
        };
        let time = ui.painter().layout_no_wrap(time, theme::text(11.5), c.text_dim);
        let y = strip.center().y - 7.0;
        ui.painter().galley(pos2(right - time.size().x, y - time.size().y / 2.0), time.clone(), c.text_dim);
        let name = widgets::elided(ui, &pad.name, theme::strong(12.5), c.text, (right - time.size().x - 12.0 - left).max(20.0));
        ui.painter().galley(pos2(left, y - name.size().y / 2.0), name, c.text);
        let track = Rect::from_min_max(pos2(left, strip.center().y + 8.0), pos2(right, strip.center().y + 11.0));
        ui.painter().rect_filled(track, CornerRadius::same(2), c.track);
        let done = Rect::from_min_max(track.min, pos2(track.left() + track.width() * progress.clamp(0.0, 1.0), track.bottom()));
        ui.painter().rect_filled(done, CornerRadius::same(2), color);
    }

    /// The drawer at the side, `rect` at least as tall as the rest.
    #[allow(clippy::too_many_arguments)]
    fn drawer(&mut self, ui: &mut Ui, core: &mut Core, rect: Rect, spec: &mut SoundboardSpec, line: Color32, enabled: bool, strings: &Strings, asked: &mut Asked) {
        const PAD: f32 = 14.0;
        let c = theme::col();
        let Some(shown) = self.pane.pad_drawer else { return };
        ui.painter().rect(rect, CornerRadius::same(12), c.header, Stroke::new(1.0, c.border), StrokeKind::Inside);
        let inner = rect.shrink(PAD);
        let title = match shown {
            Drawer::Sound(_) => strings.soundboard_edit,
            Drawer::Board => strings.soundboard_settings,
        };
        ui.painter().text(pos2(inner.left(), inner.top() + 12.0), Align2::LEFT_CENTER, title, theme::strong(13.5), c.text);
        let cross = Rect::from_min_size(pos2(inner.right() - 22.0, inner.top()), vec2(26.0, 26.0));
        if widgets::icon_button(ui, cross, ui.scope_id().with("drawer-close"), icon::CLOSE, 11.0, c.text_dim).clicked() {
            self.pane.pad_drawer = None;
        }
        let body = Rect::from_min_max(pos2(inner.left(), inner.top() + 36.0), inner.max);
        let salt = match shown {
            Drawer::Sound(id) => id,
            Drawer::Board => 0,
        };
        let content = ui
            .scope_builder(UiBuilder::new().max_rect(body).id_salt(("drawer", salt)), |ui| {
                egui::ScrollArea::vertical().id_salt("drawer-body").max_height(body.height()).auto_shrink([false, true]).show(ui, |ui| {
                    ui.set_width(body.width());
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    match shown {
                        Drawer::Sound(id) => {
                            if let Some(pad) = spec.pads.iter_mut().find(|pad| pad.id == id) {
                                self.pad_editor(ui, core, pad, line, enabled, strings, asked);
                            }
                        }
                        Drawer::Board => {
                            switch_row(ui, &mut spec.through_effects, strings.soundboard_effects, "");
                            notice(ui, strings.soundboard_effects_hint, c.text_faint);
                        }
                    }
                })
            })
            .inner
            .content_size
            .y;
        // Next time the window is as tall as this needs.
        let tall = (content + 36.0 + 2.0 * PAD).ceil();
        if tall != self.pane.drawer_tall {
            self.pane.drawer_tall = tall;
            ui.ctx().request_repaint();
        }
    }

    /// The settings of one sound: name, file, how loud, its key.
    #[allow(clippy::too_many_arguments)]
    fn pad_editor(&mut self, ui: &mut Ui, core: &mut Core, pad: &mut Pad, line: Color32, enabled: bool, strings: &Strings, asked: &mut Asked) {
        let c = theme::col();
        let width = ui.available_width();
        widgets::text_field(ui, ui.scope_id().with("pad-name"), &mut pad.name, strings.soundboard_name, None, width, strings.fx_search_clear);

        // Its file, and what became of it.
        let file = std::path::Path::new(&pad.path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let state = file_state(ui, &pad.path);
        let bad = matches!(state, FileState::Missing | FileState::Unreadable(_));
        let note = match &state {
            FileState::Ready(seconds) => duration(*seconds),
            FileState::Loading => strings.soundboard_loading.to_owned(),
            FileState::Missing => strings.soundboard_missing.to_owned(),
            FileState::Unreadable(_) => strings.soundboard_failed.to_owned(),
        };
        let (row, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
        response.on_hover_text(&pad.path);
        ui.scope_builder(UiBuilder::new().max_rect(row).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
            let kind = if bad { ButtonKind::Primary } else { ButtonKind::Normal };
            if widgets::button(ui, strings.soundboard_other_file, kind).clicked() {
                asked.other_file = Some(pad.id);
            }
            let room = ui.available_width();
            let ink = if bad { c.danger } else { c.text_faint };
            let left = row.left();
            let name = widgets::elided(ui, &file, theme::text(12.0), c.text_dim, room - 4.0);
            ui.painter().galley(pos2(left, row.center().y - 14.0), name, c.text_dim);
            ui.painter().text(pos2(left, row.center().y + 8.0), Align2::LEFT_CENTER, &note, theme::text(11.0), ink);
        });
        match &state {
            FileState::Missing => notice(ui, strings.soundboard_missing_hint, c.danger),
            FileState::Unreadable(reason) => {
                notice(ui, strings.soundboard_failed_hint, c.danger);
                notice(ui, reason, c.text_faint);
            }
            _ => {}
        }

        ui.add_space(4.0);
        let text = format!("{:+.1} {}", pad.volume_db, strings.db);
        param_tall(ui, c.control, strings.soundboard_sound_volume, &mut pad.volume_db, 0.0, (Pad::MIN_VOLUME_DB, Pad::MAX_VOLUME_DB), Scale::Linear(0.5), &text);
        switch_row(ui, &mut pad.looped, strings.soundboard_loop, strings.soundboard_loop_hint);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (label, _) = ui.allocate_exact_size(vec2(56.0, 26.0), Sense::hover());
            ui.painter().text(label.left_center(), Align2::LEFT_CENTER, strings.soundboard_color, theme::text(13.0), c.text);
            if let Some(choice) = swatches(ui, pad.color, line) {
                pad.color = choice;
            }
        });

        self.icon_row(ui, pad, line, strings);

        // Its key, and what the key does once there is one.
        separator(ui);
        if enabled {
            self.hotkey_editor(ui, core, pad.id, strings);
        } else {
            ui.label(egui::RichText::new(strings.hotkey).font(theme::strong(13.0)));
            notice(ui, strings.soundboard_off_keys, c.text_faint);
        }
        if pad.key.is_some() {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(strings.soundboard_mode).font(theme::strong(13.0)));
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for mode in MODES {
                    let (name, hint) = mode_texts(mode, strings);
                    if widgets::radio_row(ui, name, pad.mode == mode).on_hover_text(hint).clicked() {
                        pad.mode = mode;
                    }
                }
            });
            notice(ui, mode_texts(pad.mode, strings).1, c.text_faint);
        }

        separator(ui);
        if widgets::icon_text_button(ui, icon::DELETE, strings.soundboard_remove, ButtonKind::Danger).clicked() {
            asked.remove = Some(pad.id);
        }
    }

    /// The icon of a sound, and the others behind a button.
    fn icon_row(&mut self, ui: &mut Ui, pad: &mut Pad, line: Color32, strings: &Strings) {
        let c = theme::col();
        let color = tile_color(pad, line);
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        if response.clicked() {
            self.pane.pad_icons = !self.pane.pad_icons;
        }
        let open = self.pane.pad_icons;
        ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.soundboard_icon, theme::text(13.0), c.text);
        let right = row.right() - 8.0;
        ui.painter().text(pos2(right, row.center().y), Align2::CENTER_CENTER, if open { icon::UP } else { icon::DOWN }, theme::icons(11.0), c.text_dim);
        let ink = if response.hovered() { c.text } else { c.text_dim };
        match icon_of(pad) {
            Some(icon) => ui.painter().text(pos2(right - 16.0, row.center().y), Align2::RIGHT_CENTER, icon, theme::emoji(ui.ctx(), 21.0), color),
            None => ui.painter().text(pos2(right - 16.0, row.center().y), Align2::RIGHT_CENTER, strings.soundboard_icon_choose, theme::text(12.5), ink),
        };
        if open && let Some(chosen) = icon_grid(ui, icon_of(pad).unwrap_or_default(), color, strings) {
            pad.icon = chosen.to_owned();
        }
    }

    /// Files held over the window: where they will go when let go of.
    fn drop_overlay(&self, ui: &Ui, rect: Rect, strings: &Strings) {
        if ui.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        let c = theme::col();
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("drop")));
        painter.rect_filled(rect, CornerRadius::same(12), widgets::lerp_color(c.card, c.control, 0.1).gamma_multiply(0.94));
        painter.rect_stroke(rect, CornerRadius::same(12), Stroke::new(2.0, c.control), StrokeKind::Inside);
        painter.text(rect.center() - vec2(0.0, 18.0), Align2::CENTER_CENTER, glyph::MUSIC, theme::icons(26.0), c.control);
        painter.text(rect.center() + vec2(0.0, 18.0), Align2::CENTER_CENTER, strings.soundboard_release, theme::strong(15.0), c.text);
    }
}

/// The sounds whose names hold what is searched for, by their places; all of
/// them when nothing is.
fn found(spec: &SoundboardSpec, search: &str) -> Vec<usize> {
    let wanted = search.trim().to_lowercase();
    (0..spec.pads.len()).filter(|index| wanted.is_empty() || spec.pads[*index].name.to_lowercase().contains(&wanted)).collect()
}

/// "Звуков: 41".
fn count_text(count: usize, strings: &Strings) -> String {
    let mut word = strings.soundboard_sounds.chars();
    match word.next() {
        Some(first) if count > 0 => format!("{}{}: {count}", first.to_uppercase(), word.as_str()),
        _ => String::new(),
    }
}

/// Which way and how hard a tile held at height `y` pulls the sounds in
/// `area`: from -1 (up, at its top edge) to 1; 0 away from both.
fn edge_pull(y: f32, area: Rect) -> f32 {
    let edge = EDGE.min(area.height() / 3.0);
    if y < area.top() + edge {
        ((y - area.top() - edge) / edge).max(-1.0)
    } else if y > area.bottom() - edge {
        ((y - area.bottom() + edge) / edge).min(1.0)
    } else {
        0.0
    }
}

/// Where the tiles stand.
struct Grid {
    rect: Rect,
    columns: usize,
    count: usize,
}

impl Grid {
    fn step(&self) -> Vec2 {
        vec2((self.rect.width() + TILE_GAP) / self.columns as f32, TILE_HEIGHT + TILE_GAP)
    }

    /// The place of tile `n`.
    fn place(&self, n: usize) -> Rect {
        let step = self.step();
        let at = vec2((n % self.columns) as f32 * step.x, (n / self.columns) as f32 * step.y);
        Rect::from_min_size(self.rect.min + at, step - Vec2::splat(TILE_GAP))
    }

    /// The tile whose place is nearest to `at`.
    fn at(&self, at: Pos2) -> usize {
        let step = self.step();
        let column = ((at.x - self.rect.left()) / step.x).floor().clamp(0.0, self.columns as f32 - 1.0) as usize;
        let row = ((at.y - self.rect.top()) / step.y).floor().max(0.0) as usize;
        (row * self.columns + column).min(self.count.saturating_sub(1))
    }
}

/// Whether the file at `path` is there: looked at once every two seconds
/// and remembered meanwhile, not at every frame. Only a file on a local
/// drive is ever looked at.
fn file_present(ui: &Ui, path: &str) -> bool {
    let id = egui::Id::unique(("pad-file", path));
    let now = ui.input(|i| i.time);
    if let Some((seen, present)) = ui.ctx().data(|data| data.get_temp::<(f64, bool)>(id))
        && now - seen < 2.0
    {
        return present;
    }
    let present = linemix_engine::fx::is_local_file(path) && std::path::Path::new(path).is_file();
    ui.ctx().data_mut(|data| data.insert_temp(id, (now, present)));
    present
}

/// Put `spec` in place of the soundboard in slot `slot` of the chain of
/// `owner`. The keys stay as the hotkeys have them: a key may have been
/// recorded or taken away since the window last read the settings.
fn write(core: &mut Core, owner: Id, slot: u64, mut spec: SoundboardSpec) {
    let Some(target) = core.fx_mut(owner).and_then(|chain| chain.slots.iter_mut().find(|s| s.id == slot)) else { return };
    if let Effect::Soundboard(current) = &target.effect {
        for pad in &mut spec.pads {
            if let Some(now) = current.pads.iter().find(|p| p.id == pad.id) {
                pad.key = now.key;
            }
        }
    }
    target.effect = Effect::Soundboard(spec);
    core.commit();
}

/// Whether a board that is off now is off only because of a key that works
/// while it is held, its own or its block's: no switch is to be thrown then.
fn off_by_key(core: &Core, owner: Id, slot: u64) -> bool {
    let Some(slot) = core.fx(owner).and_then(|chain| chain.slots.iter().find(|s| s.id == slot)) else { return false };
    let own = slot.key_id != 0 && slot.key.is_some() && slot.key_mode != linemix_engine::SlotKeyMode::Toggle;
    let block = core.config.blocks.iter().find(|block| block.id == owner);
    let blocks = block.is_some_and(|block| core.config.switch_of(owner).is_none() && block.hotkey.is_some_and(|key| key.mode != HotkeyMode::Toggle));
    (own || slot.enabled) && (blocks || block.is_none_or(|block| block.enabled))
}

/// Switch the soundboard on, and the effects of its block with it.
fn switch_on(core: &mut Core, owner: Id, slot: u64) {
    if let Some(target) = core.fx_mut(owner).and_then(|chain| chain.slots.iter_mut().find(|s| s.id == slot)) {
        target.enabled = true;
    }
    if let Some(block) = core.config.blocks.iter_mut().find(|block| block.id == owner) {
        block.enabled = true;
    }
    core.commit();
}

/// A line of small text that wraps.
fn notice(ui: &mut Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(color)).wrap());
}

/// Something that keeps the sounds from being heard, with a sign before it.
fn warning(ui: &mut Ui, text: &str) {
    let c = theme::col();
    let galley = ui.painter().layout(text.to_owned(), theme::text(12.0), c.warning, ui.available_width() - 22.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y.max(16.0)), Sense::hover());
    ui.painter().text(pos2(row.left() + 7.0, row.top() + 8.0), Align2::CENTER_CENTER, glyph::WARNING, theme::icons(12.0), c.warning);
    ui.painter().galley(pos2(row.left() + 22.0, row.top()), galley, c.warning);
}

/// The board does not play: said, with the way to switch it on. Returns true
/// when that was clicked.
fn switched_off(ui: &mut Ui, by_key: bool, strings: &Strings) -> bool {
    let c = theme::col();
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::hover());
    ui.painter().rect_filled(row, CornerRadius::same(10), widgets::lerp_color(c.card, c.warning, 0.12));
    ui.painter().text(row.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, if by_key { strings.soundboard_off_by_key } else { strings.soundboard_off }, theme::text(13.0), c.text);
    if by_key {
        return false;
    }
    let inner = row.shrink2(vec2(6.0, 0.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
        widgets::button(ui, strings.soundboard_switch_on, ButtonKind::Primary).clicked()
    })
    .inner
}

/// Who hears the sounds, and how loud they all are.
fn hearers_row(ui: &mut Ui, spec: &mut SoundboardSpec, strings: &Strings) {
    const VOLUME: f32 = 290.0;
    let c = theme::col();
    // On a narrow screen the volume has a row of its own.
    let narrow = ui.available_width() < 620.0;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let label = ui.painter().layout_no_wrap(strings.soundboard_hearers.to_owned(), theme::text(13.0), c.text_dim);
    let from = row.left() + label.size().x + 10.0;
    ui.painter().galley(pos2(row.left(), row.center().y - label.size().y / 2.0), label, c.text_dim);
    let choice = Rect::from_min_max(pos2(from, row.top()), pos2(row.right() - if narrow { 0.0 } else { VOLUME + 20.0 }, row.bottom()));
    let names = HEARERS.map(|hearers| hearers_texts(hearers, strings).0);
    let selected = HEARERS.iter().position(|hearers| *hearers == spec.hearers).unwrap_or(0);
    if let Some(chosen) = ui.scope_builder(UiBuilder::new().max_rect(choice), |ui| widgets::segmented(ui, &names, selected)).inner {
        spec.hearers = HEARERS[chosen];
    }

    let row = if narrow { ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover()).0 } else { row };
    let part = Rect::from_min_max(pos2(if narrow { row.left() } else { row.right() - VOLUME }, row.top()), row.max);
    let name = Rect::from_min_size(part.min, vec2(70.0, part.height()));
    let field = Rect::from_center_size(pos2(part.right() - 36.0, part.center().y), vec2(72.0, 22.0));
    let slider = Rect::from_min_max(pos2(name.right() + 6.0, part.top() + 6.0), pos2(field.left() - 10.0, part.bottom() - 6.0));
    let text = format!("{:+.1} {}", spec.volume_db, strings.db);
    let range = (SoundboardSpec::MIN_VOLUME_DB, SoundboardSpec::MAX_VOLUME_DB);
    param_at(ui, ParamPlace { row: part, name, slider, field }, c.control, strings.soundboard_volume, &mut spec.volume_db, 0.0, range, Scale::Linear(0.5), &text);
}

/// A name with a switch at its right.
fn switch_row(ui: &mut Ui, value: &mut bool, label: &str, hint: &str) {
    let c = theme::col();
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    let mut response = response.on_hover_cursor(CursorIcon::PointingHand);
    if !hint.is_empty() {
        response = response.on_hover_text(hint);
    }
    if response.clicked() {
        *value = !*value;
    }
    let switch = Rect::from_min_size(pos2(row.right() - 40.0, row.center().y - 11.0), vec2(40.0, 22.0));
    let label = widgets::elided(ui, label, theme::text(13.0), c.text, switch.left() - row.left() - 10.0);
    ui.painter().galley(pos2(row.left(), row.center().y - label.size().y / 2.0), label, c.text);
    let progress = ui.ctx().animate_bool_with_time(response.id, *value, 0.12);
    widgets::paint_switch(ui.painter(), switch, progress);
}

fn separator(ui: &mut Ui) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 13.0), Sense::hover());
    ui.painter().hline(row.x_range(), row.center().y, Stroke::new(1.0, theme::col().border));
}

/// Where sounds go while there are none: a big place to drop files on, or
/// to click for the file dialog. Returns true when clicked.
fn drop_zone(ui: &mut Ui, height: f32, strings: &Strings) -> bool {
    let c = theme::col();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let lit = response.hovered();
    let fill = if lit { widgets::lerp_color(c.card, c.control, 0.08) } else { c.card };
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    let edge = if lit { c.control } else { c.border };
    let r = rect.shrink(1.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, Stroke::new(1.5, edge), 8.0, 6.0));
    ui.painter().circle_filled(rect.center() - vec2(0.0, 30.0), 24.0, widgets::lerp_color(c.raised, c.control, 0.2));
    ui.painter().text(rect.center() - vec2(0.0, 30.0), Align2::CENTER_CENTER, glyph::MUSIC, theme::icons(20.0), c.control);
    ui.painter().text(rect.center() + vec2(0.0, 16.0), Align2::CENTER_CENTER, strings.soundboard_drop, theme::strong(14.0), c.text);
    ui.painter().text(rect.center() + vec2(0.0, 40.0), Align2::CENTER_CENTER, strings.soundboard_drop_hint, theme::text(12.0), c.text_dim);
    response.clicked()
}

/// What the pointer did to a tile.
enum TileAnswer {
    Nothing,
    Click,
    /// Its settings were asked for.
    Settings,
    /// Picked up, at this point of the screen.
    DragStart(Pos2),
    DragEnd,
}

/// One sound: a pad in its colour with the shape of its sound, its name, its
/// icon if it has been given one, its key and its length. While it plays it is
/// lit, and the shape fills as far as it has got.
/// `movable` lets it be dragged elsewhere.
fn pad_tile(ui: &mut Ui, rect: Rect, pad: &Pad, board: &Board, selected: bool, movable: bool) -> TileAnswer {
    const INSET: f32 = 10.0;
    let c = theme::col();
    let strings = board.strings;
    let color = tile_color(pad, board.line);
    let id = ui.scope_id().with(("pad", pad.id));
    let dragged = ui.ctx().dragged_id() == Some(id);
    let sense = if movable { Sense::click_and_drag() } else { Sense::click() };
    let mut response = ui.interact(rect, id, sense).on_hover_cursor(if dragged { CursorIcon::Grabbing } else { CursorIcon::PointingHand });
    let over = ui.rect_contains_pointer(rect) && (dragged || ui.ctx().dragged_id().is_none());

    let now = Now::of(board.playing, pad.id);
    let state = file_state(ui, &pad.path);
    let bad = matches!(state, FileState::Missing | FileState::Unreadable(_));
    let faded = |color: Color32| if board.on { color } else { widgets::lerp_color(color, c.card, 0.6) };

    // The pad: dark in its colour, lit while it plays.
    let tint = |part: f32| widgets::lerp_color(c.card, color, part);
    let lit = now == Now::Playing;
    let (fill, edge) = if bad {
        (widgets::lerp_color(c.card, c.danger, 0.10), widgets::lerp_color(c.card, c.danger, 0.45))
    } else {
        match now {
            Now::Playing => (color, color),
            Now::Paused => (tint(0.55), color),
            Now::Silent if over && board.on => (tint(0.44), tint(0.8)),
            Now::Silent => (faded(tint(0.32)), faded(tint(0.52))),
        }
    };
    let pressed = response.is_pointer_button_down_on() && !dragged;
    // Under the finger it gives a little.
    let rect = if pressed { rect.shrink(1.5) } else { rect };
    let radius = CornerRadius::same(10);
    ui.painter().rect(rect, radius, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    if selected {
        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0, c.text), StrokeKind::Inside);
    }
    // What is written on it, and the paler of the two.
    let (ink, pale) = if lit {
        (ink_on(color), ink_on(color))
    } else if bad {
        (c.danger, c.danger)
    } else {
        (faded(c.text), faded(widgets::lerp_color(color, c.text, 0.35)))
    };

    let inner = rect.shrink2(vec2(INSET, 0.0));
    let mut left = inner.left();
    // Its icon, beside the shape.
    let icon = icon_of(pad);
    if let Some(icon) = icon.filter(|_| !bad) {
        let at = pos2(left + 13.0, rect.top() + 30.0);
        ui.painter().text(at, Align2::CENTER_CENTER, icon, theme::emoji(ui.ctx(), 25.0), if lit { ink } else { faded(widgets::lerp_color(color, c.text, 0.12)) });
        left += 33.0;
    }

    // The top line: how long it is (or is still to play) and its key, or the
    // pencil in its place while the pointer is there.
    let line = rect.top() + 14.0;
    let progress = board.playing.iter().filter(|(id, _, _)| *id == pad.id).map(|(_, progress, _)| *progress).fold(0.0, f32::max).clamp(0.0, 1.0);
    let time = match &state {
        _ if bad => String::new(),
        FileState::Ready(seconds) if now != Now::Silent => clock((seconds * (1.0 - progress)).ceil() as u32),
        FileState::Ready(seconds) => duration(*seconds),
        FileState::Loading => "…".to_owned(),
        FileState::Missing | FileState::Unreadable(_) => String::new(),
    };
    let mut x = left;
    let sign = match now {
        _ if bad => Some(glyph::WARNING),
        Now::Playing => Some(glyph::STOP),
        Now::Paused => Some(glyph::PAUSE),
        Now::Silent if over && board.on => Some(glyph::PLAY),
        Now::Silent => None,
    };
    if let Some(sign) = sign {
        ui.painter().text(pos2(x + 5.0, line), Align2::CENTER_CENTER, sign, theme::icons(10.0), if bad { c.danger } else { ink });
        x += 15.0;
    }
    x = ui.painter().text(pos2(x, line), Align2::LEFT_CENTER, time, theme::text(11.0), pale).right() + 5.0;
    if pad.looped && !bad {
        ui.painter().text(pos2(x + 5.0, line), Align2::CENTER_CENTER, glyph::LOOP, theme::icons(10.0), pale);
        x += 15.0;
    }
    let pencil_rect = Rect::from_center_size(pos2(rect.right() - 15.0, line), vec2(24.0, 22.0));
    let with_pencil = (over && !dragged) || selected;
    if !with_pencil && let Some(key) = pad.key {
        let label = crate::config::pad_hotkey(key).combo.label(strings.lang);
        let label = widgets::elided(ui, &label, theme::strong(10.5), ink, (inner.right() - x - 10.0).max(12.0));
        let size = label.size() + vec2(10.0, 4.0);
        let cap = Rect::from_min_size(pos2(inner.right() - size.x + 3.0, line - size.y / 2.0), size);
        let back = if lit { Color32::from_black_alpha(38) } else { faded(widgets::lerp_color(fill, c.background, 0.6)) };
        ui.painter().rect_filled(cap, CornerRadius::same(5), back);
        ui.painter().galley(cap.min + vec2(5.0, 2.0), label, ink);
    }

    // The shape of the sound, or what is wrong with its file.
    let band = Rect::from_min_max(pos2(left, rect.top() + 25.0), pos2(inner.right(), rect.top() + 51.0));
    match &state {
        FileState::Missing | FileState::Unreadable(_) => {
            let text = if state == FileState::Missing { strings.soundboard_missing } else { strings.soundboard_failed };
            let text = widgets::elided(ui, text, theme::text(11.5), c.danger, band.width());
            ui.painter().galley(pos2(band.left(), band.center().y - text.size().y / 2.0), text, c.danger);
        }
        _ => {
            let played = if now == Now::Silent { 0.0 } else { progress };
            let (rest, done) = match now {
                Now::Playing => (widgets::lerp_color(color, ink, 0.32), ink),
                Now::Paused => (widgets::lerp_color(fill, color, 0.5), c.text),
                Now::Silent => (faded(color), faded(color)),
            };
            wave(ui, band, sound_shape(&pad.path).as_ref(), played, rest, done);
        }
    }

    // The name, in two lines if it needs them.
    let mut job = egui::text::LayoutJob::simple(pad.name.clone(), theme::text(12.0), ink, inner.width());
    job.wrap.max_rows = 2;
    let name = ui.painter().layout_job(job);
    let cut = name.elided;
    let middle = rect.bottom() - 21.0;
    ui.painter().galley(pos2(inner.left(), middle - name.size().y / 2.0), name, ink);
    if cut && !dragged {
        response = response.on_hover_text(&pad.name);
    }

    if with_pencil {
        let pencil = widgets::icon_button(ui, pencil_rect, id.with("edit"), glyph::PENCIL, 11.5, if lit && !ui.rect_contains_pointer(pencil_rect) { ink } else { c.text }).on_hover_text(strings.soundboard_edit);
        if pencil.clicked() {
            return TileAnswer::Settings;
        }
    }
    if response.secondary_clicked() {
        return TileAnswer::Settings;
    }
    if response.drag_stopped() {
        return TileAnswer::DragEnd;
    }
    if with_pencil && ui.rect_contains_pointer(pencil_rect) {
        return TileAnswer::Nothing;
    }
    if response.drag_started_by(egui::PointerButton::Primary) {
        let at = ui.input(|i| i.pointer.press_origin()).unwrap_or(rect.center());
        return TileAnswer::DragStart(at);
    }
    if response.clicked() {
        // A sound that cannot play leads to where its file is given.
        return if bad { TileAnswer::Settings } else { TileAnswer::Click };
    }
    TileAnswer::Nothing
}

/// The shape of a sound as bars around the middle of `rect`: those already
/// `played` (0 to 1) in the colour `done`, the others in `rest`. While the
/// shape is not known, a row of dots.
fn wave(ui: &Ui, rect: Rect, shape: Option<&SoundShape>, played: f32, rest: Color32, done: Color32) {
    const STEP: f32 = 4.0;
    let bars = bars_of(shape, (rect.width() / STEP) as usize);
    let step = rect.width() / bars.len().max(1) as f32;
    for (n, level) in bars.iter().enumerate() {
        let tall = (level * rect.height()).max(2.0);
        let middle = pos2(rect.left() + (n as f32 + 0.5) * step, rect.center().y);
        let bar = Rect::from_center_size(middle, vec2(2.4, tall));
        let color = if (n as f32 + 0.5) < played * bars.len() as f32 { done } else { rest };
        ui.painter().rect_filled(bar, CornerRadius::same(1), color);
    }
}

/// A sound's shape in `count` bars, 0 to 1 each. Quiet parts are drawn taller
/// than they are, as the ear has them.
fn bars_of(shape: Option<&SoundShape>, count: usize) -> Vec<f32> {
    let part = |n: usize| -> f32 {
        let Some(shape) = shape else { return 0.0 };
        let from = (n * SOUND_SHAPE / count).min(SOUND_SHAPE - 1);
        let to = ((n + 1) * SOUND_SHAPE / count).clamp(from + 1, SOUND_SHAPE);
        shape[from..to].iter().copied().fold(0.0, f32::max).powf(0.7)
    };
    (0..count).map(part).collect()
}

/// The icon of a sound, if it is one of those offered: the settings may come
/// from a file somebody else made, and hold anything.
fn icon_of(pad: &Pad) -> Option<&'static str> {
    ICONS.iter().copied().find(|icon| *icon == pad.icon)
}

/// The icons a sound can take. Returns the one clicked, "" for none.
fn icon_grid(ui: &mut Ui, current: &str, color: Color32, strings: &Strings) -> Option<&'static str> {
    const CELL: f32 = 36.0;
    let c = theme::col();
    let width = ui.available_width();
    let columns = ((width / CELL).floor() as usize).max(1);
    let step = width / columns as f32;
    let count = ICONS.len() + 1;
    let (area, _) = ui.allocate_exact_size(vec2(width, count.div_ceil(columns) as f32 * CELL), Sense::hover());
    let mut picked = None;
    for n in 0..count {
        let icon = if n == 0 { "" } else { ICONS[n - 1] };
        let at = area.min + vec2((n % columns) as f32 * step, (n / columns) as f32 * CELL);
        let cell = Rect::from_min_size(at, vec2(step, CELL)).shrink(2.0);
        if !ui.is_rect_visible(cell) {
            continue;
        }
        let response = ui.interact(cell, ui.scope_id().with(("pad-icon", n)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let chosen = current == icon;
        if chosen || response.hovered() {
            ui.painter().rect_filled(cell, CornerRadius::same(7), if chosen { color } else { c.raised_hover });
        }
        let ink = if chosen { ink_on(color) } else { c.text };
        if icon.is_empty() {
            ui.painter().text(cell.center(), Align2::CENTER_CENTER, icon::CLOSE, theme::icons(12.0), if chosen { ink } else { c.text_dim });
        } else {
            ui.painter().text(cell.center(), Align2::CENTER_CENTER, icon, theme::emoji(ui.ctx(), 20.0), ink);
        }
        let response = if n == 0 { response.on_hover_text(strings.soundboard_icon_none) } else { response };
        if response.clicked() {
            picked = Some(icon);
        }
    }
    picked
}

/// The empty place a tile being dragged would go.
fn placeholder(ui: &Ui, rect: Rect, color: Color32) {
    let c = theme::col();
    ui.painter().rect_filled(rect, CornerRadius::same(10), widgets::lerp_color(c.card, color, 0.08));
    let r = rect.shrink(1.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, Stroke::new(1.5, widgets::lerp_color(c.border, color, 0.6)), 6.0, 5.0));
}

/// The colours a sound can take: the line's own (0), then the palette.
/// Returns the one clicked.
fn swatches(ui: &mut Ui, current: u8, line: Color32) -> Option<u8> {
    let c = theme::col();
    let mut picked = None;
    let colors = std::iter::once(line).chain(theme::PALETTE.iter().copied());
    for (index, color) in colors.enumerate() {
        let (rect, response) = ui.allocate_exact_size(vec2(25.0, 26.0), Sense::click());
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        let chosen = current as usize == index;
        ui.painter().circle_filled(rect.center(), if response.hovered() { 8.5 } else { 7.5 }, color);
        if index == 0 {
            // The line's colour: a ring, to tell it from the rest.
            ui.painter().circle_stroke(rect.center(), 4.5, Stroke::new(1.5, c.header));
        }
        if chosen {
            ui.painter().circle_stroke(rect.center(), 11.0, Stroke::new(1.5, c.text));
        }
        if response.clicked() && !chosen {
            picked = Some(index as u8);
        }
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_dropped_on_a_place_is_that_place() {
        let grid = Grid { rect: Rect::from_min_size(pos2(10.0, -300.0), vec2(804.0, 11.0 * (TILE_HEIGHT + TILE_GAP) - TILE_GAP)), columns: 4, count: 41 };
        for n in 0..41 {
            assert_eq!(grid.at(grid.place(n).center()), n);
        }
        // Four fill the row to its end; past the last sound is the last.
        assert!((grid.place(3).right() - 814.0).abs() < 0.01);
        assert_eq!(grid.at(pos2(800.0, 10_000.0)), 40);
        assert_eq!(grid.at(pos2(-50.0, -1_000.0)), 0);
    }

    #[test]
    fn the_sounds_scroll_only_when_a_tile_is_held_at_their_edge() {
        let area = Rect::from_min_size(pos2(0.0, 100.0), vec2(800.0, 400.0));
        assert_eq!(edge_pull(300.0, area), 0.0);
        assert_eq!(edge_pull(100.0 + EDGE, area), 0.0);
        assert_eq!(edge_pull(100.0, area), -1.0);
        assert_eq!(edge_pull(0.0, area), -1.0);
        assert_eq!(edge_pull(500.0, area), 1.0);
        assert!(edge_pull(480.0, area) > 0.0 && edge_pull(480.0, area) < 1.0);
    }

    #[test]
    fn a_search_finds_by_any_part_in_any_case() {
        let pad = |name: &str| Pad { name: name.into(), ..Pad::default() };
        let spec = SoundboardSpec { pads: vec![pad("Дудка"), pad("Смех за кадром"), pad("Airhorn")], ..SoundboardSpec::default() };
        assert_eq!(found(&spec, "  "), [0, 1, 2]);
        assert_eq!(found(&spec, "КАДР"), [1]);
        assert_eq!(found(&spec, "air "), [2]);
        assert!(found(&spec, "нет").is_empty());
    }

    #[test]
    fn a_wave_has_as_many_bars_as_there_is_room_for() {
        let mut shape = [0.0; SOUND_SHAPE];
        shape[SOUND_SHAPE - 1] = 1.0;
        for count in [1, 7, 20, 27, SOUND_SHAPE, 90] {
            let bars = bars_of(Some(&shape), count);
            assert_eq!((bars.len(), bars[count - 1]), (count, 1.0));
            assert!(count == 1 || bars[0] == 0.0);
        }
        assert!(bars_of(Some(&shape), 0).is_empty());
        assert_eq!(bars_of(None, 3), [0.0; 3]);
    }

    #[test]
    fn only_icons_that_are_offered_are_drawn() {
        let with = |icon: &str| Pad { icon: icon.into(), ..Pad::default() };
        assert_eq!(icon_of(&with("🐱")), Some("🐱"));
        assert_eq!((icon_of(&with("")), icon_of(&with(&"x".repeat(9000)))), (None, None));
        let mut each = ICONS.to_vec();
        each.sort_unstable();
        each.dedup();
        assert_eq!(each.len(), ICONS.len());
    }

    /// Off because a key is up is told from off by a switch, which alone can
    /// be thrown in the window.
    #[test]
    fn a_board_its_key_keeps_off_is_told_from_one_switched_off() {
        use linemix_engine::SlotKeyMode;
        let config = r#"{"blocks": [{"id": 30, "name": "B", "hotkey": {"combo": {"key": 124}}, "fx": {"slots": [{"id": 7, "enabled": true, "key_id": 9, "key": {"key": 125}, "effect": {"type": "soundboard"}}]}}]}"#;
        let engine = linemix_engine::Engine::new(|_| {});
        let watch = engine.cable_watch();
        let cables = crate::cables::Cables::new(std::sync::Arc::new(crate::platform::Signals::default()), watch);
        let mut core = Core::new(serde_json::from_str(config).unwrap(), engine, cables);
        let mut by_key = |own: SlotKeyMode, slot: bool, blocks: HotkeyMode, block: bool| {
            let it = &mut core.config.blocks[0];
            (it.enabled, it.hotkey.as_mut().unwrap().mode) = (block, blocks);
            (it.fx.slots[0].enabled, it.fx.slots[0].key_mode) = (slot, own);
            off_by_key(&core, 30, 7)
        };
        // Its block's key, whatever the block's switch says; its own key.
        assert!(by_key(SlotKeyMode::Toggle, true, HotkeyMode::HoldOn, false));
        assert!(by_key(SlotKeyMode::Toggle, true, HotkeyMode::HoldOff, true));
        assert!(by_key(SlotKeyMode::HoldOn, false, HotkeyMode::Toggle, true));
        // A switch is off, of the board or of the block.
        assert!(!by_key(SlotKeyMode::Toggle, false, HotkeyMode::HoldOn, true));
        assert!(!by_key(SlotKeyMode::Toggle, true, HotkeyMode::Toggle, false));
        assert!(!by_key(SlotKeyMode::HoldOn, true, HotkeyMode::Toggle, false));
    }

    /// Whatever the mouse did in a frame of its own, or all in one frame: a
    /// tap on a touchpad, or a click while the program is slow to draw.
    #[test]
    fn a_click_on_a_pad_is_taken_however_short_it_is() {
        use egui::{Event, PointerButton, RawInput};
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        // A file that is there: a sound without one leads to its settings.
        let path = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let spec = SoundboardSpec { pads: vec![Pad { id: 7, name: "Horn".into(), path, ..Pad::default() }], ..SoundboardSpec::default() };
        let board = Board { spec: &spec, playing: &[], line: Color32::GREEN, on: true, strings: crate::i18n::all()[0] };
        let window = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let tile = Rect::from_min_size(pos2(100.0, 100.0), vec2(128.0, TILE_HEIGHT));
        let frame = |events: Vec<Event>| {
            let mut answer = TileAnswer::Nothing;
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(window), events, ..Default::default() }, |ui| {
                answer = pad_tile(ui, tile, &spec.pads[0], &board, false, true);
            });
            // Nothing is painted here, so nobody takes the textures.
            output.textures_delta.clear();
            match answer {
                TileAnswer::Nothing => "nothing",
                TileAnswer::Click => "click",
                TileAnswer::Settings => "settings",
                TileAnswer::DragStart(_) => "drag",
                TileAnswer::DragEnd => "dropped",
            }
        };
        let at = tile.center();
        let button = |button, pressed| Event::PointerButton { pos: at, button, pressed, modifiers: Default::default() };
        let (left, right) = (PointerButton::Primary, PointerButton::Secondary);
        frame(vec![]);
        frame(vec![Event::PointerMoved(at)]);
        // Down in one frame and up in the next.
        assert_eq!([frame(vec![button(left, true)]), frame(vec![button(left, false)])], ["nothing", "click"]);
        // All in one, with the pointer there already, just come, gone again.
        assert_eq!(frame(vec![button(left, true), button(left, false)]), "click");
        assert_eq!(frame(vec![button(right, true), button(right, false)]), "settings");
        assert_eq!(frame(vec![Event::PointerGone]), "nothing");
        assert_eq!(frame(vec![Event::PointerMoved(at), button(left, true), button(left, false)]), "click");
        assert_eq!(frame(vec![button(left, true), button(left, false), Event::PointerGone]), "click");
    }

    #[test]
    fn a_time_is_written_as_a_clock() {
        assert_eq!([0.2, 7.4, 61.0, 205.0].map(duration), ["0:01", "0:07", "1:01", "3:25"]);
        assert_eq!(clock(0), "0:00");
    }
}
