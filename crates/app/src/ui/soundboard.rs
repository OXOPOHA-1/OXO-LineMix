//! The window of a soundboard: its sounds as coloured tiles, each played by
//! a click or its key, and the settings of the one being set up.
//!
//! A click on a tile plays its sound into the line (one that plays while
//! held plays while the button is held). "Hear it yourself" sends the line
//! to the user's own headphones as well, to try sounds out. The pencil in a
//! tile's corner, or the right button, picks the sound to be set up below
//! the tiles; a tile dragged elsewhere moves there. Sounds come in through a
//! file dialog that takes many files at once, or by dropping files on the
//! window. With many sounds a search keeps the tiles to the ones wanted.

use std::path::PathBuf;
use std::time::Duration;

use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Align2, Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use linemix_engine::fx::{MAX_PADS, Pad, PadAction, PadMode, SoundboardSpec, SoundStatus, sound_status};
use linemix_engine::{Effect, Id, ListenStatus};

use super::App;
use super::fx::{Scale, param};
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

const TILE_HEIGHT: f32 = 84.0;
const TILE_GAP: f32 = 10.0;
const COLUMNS: usize = 4;
/// From how many sounds on a search is offered.
const SEARCH_FROM: usize = 9;

/// The ways a sound answers its key, in the order offered.
const MODES: [PadMode; 5] = [PadMode::Restart, PadMode::Overlap, PadMode::Toggle, PadMode::Pause, PadMode::Hold];

mod glyph {
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const STOP: &str = "\u{E71A}";
    pub const RESTART: &str = "\u{E72C}";
    pub const LAYERS: &str = "\u{E81E}";
    pub const POWER: &str = "\u{E7E8}";
    pub const HOLD: &str = "\u{E7C9}";
    pub const LOOP: &str = "\u{E8EE}";
    pub const PENCIL: &str = "\u{E70F}";
    pub const MUSIC: &str = "\u{EC4F}";
    pub const FILE: &str = "\u{E8A5}";
    pub const HEADPHONES: &str = "\u{E7F6}";
    pub const SEARCH: &str = "\u{E721}";
    pub const DELETE: &str = "\u{E74D}";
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

/// A sign of a sound's way, on its tile and its choice.
fn mode_glyph(mode: PadMode) -> &'static str {
    match mode {
        PadMode::Restart => glyph::RESTART,
        PadMode::Overlap => glyph::LAYERS,
        PadMode::Toggle => glyph::POWER,
        PadMode::Pause => glyph::PAUSE,
        PadMode::Hold => glyph::HOLD,
    }
}

/// "0:07", "3:25".
fn duration(seconds: f32) -> String {
    let whole = seconds.round() as u32;
    format!("{}:{:02}", whole / 60, whole % 60)
}

/// The colour of a sound's tile: its own, or else the line's.
fn tile_color(pad: &Pad, line: Color32) -> Color32 {
    match pad.color {
        0 => line,
        n => theme::palette(n as usize - 1),
    }
}

/// A sound for each file, each named after its file, with an id of its own,
/// in the colours of the palette one after another.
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
            color: ((have + index) % theme::PALETTE.len()) as u8 + 1,
            ..Pad::default()
        })
        .collect()
}

/// What a soundboard's window did this frame, done once it is drawn.
#[derive(Default)]
struct Asked {
    add: bool,
    other_file: Option<u64>,
    remove: Option<u64>,
    actions: Vec<(u64, PadAction)>,
    listen: Option<bool>,
    /// A tile let go of somewhere else: its sound, and where it goes.
    moved: Option<(u64, usize)>,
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
        let c = theme::col();

        self.take_sound_files(&ctx, core, owner, slot_id, &mut spec);

        // What is playing, and how far: drawn as it moves.
        let playing = core.pad_playing(owner, slot_id);
        if !playing.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if spec.pads.iter().any(|pad| matches!(sound_status(&pad.path), Some(SoundStatus::Loading))) {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let listenable = core.listen_target(owner).is_some();
        let listening = core.listening_to() == Some(owner);
        let listen_problem = match (listening, core.engine.listen_status()) {
            (true, ListenStatus::Feedback) => Some(strings.listen_feedback),
            (true, ListenStatus::Waiting) => Some(strings.listen_waiting),
            (true, ListenStatus::NoDevice) => Some(strings.listen_no_device),
            _ => None,
        };

        let mut asked = Asked::default();
        self.body(ui, |app, ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                if !enabled {
                    notice(ui, strings.soundboard_off, c.warning);
                }

                // ---- Hearing it, stopping it. ----
                ui.horizontal(|ui| {
                    if listenable {
                        let response = pill(ui, glyph::HEADPHONES, strings.soundboard_hear, listening).on_hover_text(strings.soundboard_hear_hint);
                        if response.clicked() {
                            asked.listen = Some(!listening);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let any = !playing.is_empty();
                        let response = ui.add_enabled_ui(any, |ui| widgets::icon_text_button(ui, glyph::STOP, strings.soundboard_stop_all, ButtonKind::Normal)).inner;
                        if response.clicked() {
                            asked.actions.push((0, PadAction::StopAll));
                        }
                    });
                });
                if let Some(problem) = listen_problem {
                    notice(ui, problem, c.warning);
                }

                // ---- Where the sounds join the line, and how loud. ----
                ui.add_space(2.0);
                let selected = usize::from(spec.through_effects);
                if let Some(choice) = widgets::segmented(ui, &[strings.soundboard_around, strings.soundboard_through], selected) {
                    spec.through_effects = choice == 1;
                }
                let about = if spec.through_effects { strings.soundboard_through_hint } else { strings.soundboard_around_hint };
                notice(ui, about, c.text_faint);
                let text = format!("{:+.1} {}", spec.volume_db, strings.db);
                param(ui, line, strings.soundboard_volume, &mut spec.volume_db, 0.0, (SoundboardSpec::MIN_VOLUME_DB, SoundboardSpec::MAX_VOLUME_DB), Scale::Linear(0.5), &text);

                // ---- The sounds. ----
                ui.add_space(6.0);
                if spec.pads.len() >= SEARCH_FROM {
                    let width = ui.available_width();
                    widgets::text_field(ui, ui.scope_id().with("pad-search"), &mut app.pane.pad_search, strings.soundboard_search, Some(glyph::SEARCH), width, strings.fx_search_clear);
                    ui.add_space(2.0);
                } else {
                    app.pane.pad_search.clear();
                }
                if spec.pads.is_empty() {
                    if drop_zone(ui, strings) {
                        asked.add = true;
                    }
                } else {
                    app.tiles(ui, &spec, &playing, line, strings, &mut asked);
                    if core.config.settings.hints {
                        notice(ui, strings.soundboard_click_hint, c.text_faint);
                    }
                }
                if spec.pads.len() >= MAX_PADS {
                    notice(ui, &strings.soundboard_limit.replace("{n}", &MAX_PADS.to_string()), c.text_faint);
                }

                // ---- The sound being set up. ----
                let Some(index) = app.pane.pad_selected.and_then(|id| spec.pads.iter().position(|pad| pad.id == id)) else { return };
                ui.add_space(8.0);
                app.pad_editor(ui, core, &mut spec.pads[index], line, enabled, strings, &mut asked);
            });
        });

        // ---- What was asked, in order. ----
        if let Some((pad, to)) = asked.moved
            && let Some(from) = spec.pads.iter().position(|p| p.id == pad)
        {
            let moving = spec.pads.remove(from);
            spec.pads.insert(to.min(spec.pads.len()), moving);
        }
        if let Some(id) = asked.remove {
            spec.pads.retain(|pad| pad.id != id);
            self.pane.pad_selected = None;
            if core.recording == Some(id) {
                core.recording = None;
            }
            self.shared.hotkeys_changed();
        }
        if spec != original {
            write(core, owner, slot_id, spec);
        }
        if let Some(on) = asked.listen {
            core.set_listen(on.then_some(owner), "the soundboard window");
        }
        for (pad, action) in asked.actions {
            core.pad_action(owner, slot_id, pad, action);
        }
        if (asked.add || asked.other_file.is_some()) && self.pad_dialog.is_none() {
            let window = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
            let many = asked.other_file.is_none();
            self.pad_dialog = Some(PadDialog { owner, slot: slot_id, replace: asked.other_file, answer: import::pick_files(window, FileKind::Sound, many) });
        }
    }

    /// Files chosen in the dialog, or dropped on the window: new sounds, or
    /// another file for one.
    fn take_sound_files(&mut self, ctx: &egui::Context, core: &mut Core, owner: Id, slot: u64, spec: &mut SoundboardSpec) {
        let mut incoming: Vec<PathBuf> = Vec::new();
        let mut replacing: Option<u64> = None;
        if let Some(dialog) = &self.pad_dialog
            && dialog.owner == owner
            && dialog.slot == slot
        {
            match dialog.answer.try_recv() {
                Ok(paths) => {
                    incoming = paths;
                    replacing = dialog.replace;
                    self.pad_dialog = None;
                }
                Err(TryRecvError::Disconnected) => self.pad_dialog = None,
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(150)),
            }
        }
        incoming.extend(ctx.input(|i| i.raw.dropped_files.iter().map(|file| file.path().to_path_buf()).collect::<Vec<_>>()));
        match replacing {
            Some(pad) => {
                if let Some(path) = incoming.into_iter().find(|path| path.is_file())
                    && let Some(target) = spec.pads.iter_mut().find(|p| p.id == pad)
                {
                    target.path = path.to_string_lossy().into_owned();
                }
            }
            None => {
                let room = MAX_PADS.saturating_sub(spec.pads.len());
                let added = sounds_from(incoming, core, spec.pads.len(), room);
                if let Some(first) = added.first() {
                    self.pane.pad_selected = Some(first.id);
                    self.pane.pad_search.clear();
                }
                spec.pads.extend(added);
            }
        }
    }

    /// The tiles, the one that adds sounds last. A tile being dragged
    /// follows the pointer and the others make room for it.
    fn tiles(&mut self, ui: &mut Ui, spec: &SoundboardSpec, playing: &[(u64, f32, bool)], line: Color32, strings: &Strings, asked: &mut Asked) {
        let wanted = self.pane.pad_search.trim().to_lowercase();
        let searching = !wanted.is_empty();
        let shown: Vec<usize> = (0..spec.pads.len()).filter(|index| !searching || spec.pads[*index].name.to_lowercase().contains(&wanted)).collect();
        if shown.is_empty() {
            notice(ui, strings.soundboard_found_none, theme::col().text_dim);
            return;
        }
        let with_add = spec.pads.len() < MAX_PADS && !searching;
        let count = shown.len() + usize::from(with_add);
        let width = ui.available_width();
        let tile_width = (width - TILE_GAP * (COLUMNS - 1) as f32) / COLUMNS as f32;
        let rows = count.div_ceil(COLUMNS);
        let (grid, _) = ui.allocate_exact_size(vec2(width, rows as f32 * (TILE_HEIGHT + TILE_GAP) - TILE_GAP), Sense::hover());
        let place = |n: usize| {
            let (row, column) = (n / COLUMNS, n % COLUMNS);
            Rect::from_min_size(
                pos2(grid.left() + column as f32 * (tile_width + TILE_GAP), grid.top() + row as f32 * (TILE_HEIGHT + TILE_GAP)),
                vec2(tile_width, TILE_HEIGHT),
            )
        };
        // The place under the pointer, for a tile being dragged.
        let slot_at = |at: Pos2| {
            let column = ((at.x - grid.left()) / (tile_width + TILE_GAP)).floor().clamp(0.0, COLUMNS as f32 - 1.0) as usize;
            let row = ((at.y - grid.top()) / (TILE_HEIGHT + TILE_GAP)).floor().max(0.0) as usize;
            (row * COLUMNS + column).min(shown.len() - 1)
        };

        // While a tile is dragged, the order shown is the order it would make.
        let dragging = self.pane.pad_drag.filter(|_| !searching).and_then(|(id, grab)| shown.iter().position(|&i| spec.pads[i].id == id).map(|from| (id, from, grab)));
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let mut order = shown.clone();
        let mut target = None;
        if let (Some((_, from, grab)), Some(at)) = (dragging, pointer) {
            let to = slot_at(at - grab + vec2(tile_width, TILE_HEIGHT) / 2.0);
            let moving = order.remove(from);
            order.insert(to, moving);
            target = Some(to);
        }

        let mut drawn_last = None;
        for (n, &index) in order.iter().enumerate() {
            let pad = &spec.pads[index];
            let heard: Vec<(f32, bool)> = playing.iter().filter(|(id, _, _)| *id == pad.id).map(|(_, progress, paused)| (*progress, *paused)).collect();
            let selected = self.pane.pad_selected == Some(pad.id);
            if dragging.is_some_and(|(id, ..)| id == pad.id) {
                // Its place is shown empty; the tile itself is drawn last, on top.
                placeholder(ui, place(n), tile_color(pad, line));
                drawn_last = Some((index, n, heard, selected));
                continue;
            }
            let answer = pad_tile(ui, place(n), pad, &heard, selected, tile_color(pad, line), !searching, strings);
            self.answer(answer, pad.id, place(n), asked);
        }
        if let Some((index, n, heard, selected)) = drawn_last {
            let pad = &spec.pads[index];
            let grab = dragging.map_or(Vec2::ZERO, |(_, _, grab)| grab);
            let rect = pointer.map_or(place(n), |at| Rect::from_min_size(at - grab, vec2(tile_width, TILE_HEIGHT)));
            ui.painter().rect_filled(rect.translate(vec2(0.0, 6.0)).expand(2.0), CornerRadius::same(14), Color32::from_black_alpha(70));
            let answer = pad_tile(ui, rect, pad, &heard, selected, tile_color(pad, line), true, strings);
            self.answer(answer, pad.id, rect, asked);
            if self.pane.pad_drag.is_none()
                && let Some(to) = target
            {
                // Let go: the sounds take the order shown. Their places
                // among all sounds follow the tiles they now stand beside.
                let before = order.get(to + 1).map(|&i| spec.pads[i].id);
                let place = match before {
                    Some(next) => spec.pads.iter().filter(|p| p.id != pad.id).position(|p| p.id == next).unwrap_or(0),
                    None => spec.pads.len() - 1,
                };
                asked.moved = Some((pad.id, place));
            }
        }
        if with_add && add_tile(ui, place(order.len()), strings) {
            asked.add = true;
        }
    }

    /// Do what the pointer asked of a tile.
    fn answer(&mut self, answer: TileAnswer, pad: u64, rect: Rect, asked: &mut Asked) {
        match answer {
            TileAnswer::Nothing => {}
            TileAnswer::Press => asked.actions.push((pad, PadAction::Press)),
            TileAnswer::Release => asked.actions.push((pad, PadAction::Release)),
            TileAnswer::Select => self.pane.pad_selected = if self.pane.pad_selected == Some(pad) { None } else { Some(pad) },
            TileAnswer::DragStart(at) => {
                self.pane.pad_drag = Some((pad, at - rect.min));
                asked.actions.push((pad, PadAction::Release));
            }
            TileAnswer::DragEnd => self.pane.pad_drag = None,
        }
    }

    /// The settings of one sound: name, file, how it plays, colour, key.
    #[allow(clippy::too_many_arguments)]
    fn pad_editor(&mut self, ui: &mut Ui, core: &mut Core, pad: &mut Pad, line: Color32, enabled: bool, strings: &Strings, asked: &mut Asked) {
        let c = theme::col();
        let color = tile_color(pad, line);
        egui::Frame::new()
            .fill(c.raised)
            .stroke(Stroke::new(1.0, widgets::lerp_color(c.border, color, 0.35)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);

                // Its name, and taking it away.
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(14.0, 32.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 6.0, color);
                    let width = ui.available_width() - 40.0;
                    widgets::text_field(ui, ui.scope_id().with(("pad-name", pad.id)), &mut pad.name, strings.soundboard_name, None, width, strings.fx_search_clear);
                    let (bin, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                    if widgets::icon_button(ui, bin, ui.scope_id().with(("pad-remove", pad.id)), glyph::DELETE, 14.0, c.text_dim).on_hover_text(strings.soundboard_remove).clicked() {
                        asked.remove = Some(pad.id);
                    }
                });

                // Its file, and what became of it.
                let file = std::path::Path::new(&pad.path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let (state, ink) = match sound_status(&pad.path) {
                    _ if !file_present(ui, &pad.path) => (strings.soundboard_missing.to_owned(), c.danger),
                    Some(SoundStatus::Ready { seconds }) => (duration(seconds), c.text_faint),
                    Some(SoundStatus::Loading) => (strings.soundboard_loading.to_owned(), c.text_faint),
                    Some(SoundStatus::Failed(reason)) => (format!("{}: {reason}", strings.soundboard_failed), c.danger),
                    None => (String::new(), c.text_faint),
                };
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(glyph::FILE).font(theme::icons(13.0)).color(c.text_dim));
                    let room = (ui.available_width() - 190.0).max(60.0);
                    let name = widgets::elided(ui, &file, theme::text(12.5), c.text, room);
                    ui.label(name).on_hover_text(&pad.path);
                    ui.label(egui::RichText::new(&state).font(theme::text(11.5)).color(ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, strings.soundboard_other_file, ButtonKind::Normal).clicked() {
                            asked.other_file = Some(pad.id);
                        }
                    });
                });

                // How it answers its key.
                ui.add_space(4.0);
                ui.label(egui::RichText::new(strings.soundboard_mode).font(theme::strong(13.0)));
                if let Some(mode) = mode_cards(ui, pad.mode, color, strings) {
                    pad.mode = mode;
                }
                notice(ui, mode_texts(pad.mode, strings).1, c.text_dim);

                // Round and round; how loud.
                ui.add_space(2.0);
                widgets::toggle(ui, &mut pad.looped, strings.soundboard_loop, strings.soundboard_loop_hint);
                let text = format!("{:+.1} {}", pad.volume_db, strings.db);
                param(ui, color, strings.soundboard_sound_volume, &mut pad.volume_db, 0.0, (Pad::MIN_VOLUME_DB, Pad::MAX_VOLUME_DB), Scale::Linear(0.5), &text);

                // The tile's colour.
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(strings.soundboard_color).font(theme::text(13.0)));
                    ui.add_space(8.0);
                    if let Some(choice) = swatches(ui, pad.color, line) {
                        pad.color = choice;
                    }
                });

                // Its key.
                ui.add_space(4.0);
                if enabled {
                    self.hotkey_editor(ui, core, pad.id, strings);
                } else {
                    notice(ui, strings.soundboard_off_keys, c.text_faint);
                }
            });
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

/// A line of small text that wraps.
fn notice(ui: &mut Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(color)).wrap());
}

/// A rounded button with an icon that stays lit while on.
fn pill(ui: &mut Ui, glyph: &str, label: &str, on: bool) -> egui::Response {
    let c = theme::col();
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::text(13.0), c.text);
    let size = vec2(text.size().x + 46.0, 32.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let (fill, ink, edge) = if on {
        (c.control, theme::on_control(), c.control)
    } else if response.hovered() {
        (c.raised_hover, c.text, c.border)
    } else {
        (c.raised, c.text, c.border)
    };
    ui.painter().rect(rect, CornerRadius::same(16), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::icons(14.0), ink);
    ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, label, theme::text(13.0), ink);
    response
}

/// Where sounds go while there are none: a big place to drop files on, or
/// to click for the file dialog. Returns true when clicked.
fn drop_zone(ui: &mut Ui, strings: &Strings) -> bool {
    let c = theme::col();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let hovering_files = ui.input(|i| !i.raw.hovered_files.is_empty());
    let lit = response.hovered() || hovering_files;
    let fill = if lit { widgets::lerp_color(c.card, c.control, 0.08) } else { c.card };
    ui.painter().rect_filled(rect, CornerRadius::same(14), fill);
    let edge = if lit { c.control } else { c.border };
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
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
    Press,
    Release,
    Select,
    /// Picked up, at this point of the screen.
    DragStart(Pos2),
    DragEnd,
}

/// One sound's tile: a band of its colour, its name, its key and its way,
/// how far it has played. `movable` lets it be dragged elsewhere.
#[allow(clippy::too_many_arguments)]
fn pad_tile(ui: &mut Ui, rect: Rect, pad: &Pad, heard: &[(f32, bool)], selected: bool, color: Color32, movable: bool, strings: &Strings) -> TileAnswer {
    let c = theme::col();
    let id = ui.scope_id().with(("pad", pad.id));
    let sense = if movable { Sense::click_and_drag() } else { Sense::click() };
    let response = ui.interact(rect, id, sense).on_hover_cursor(if response_dragging(ui, id) { CursorIcon::Grabbing } else { CursorIcon::PointingHand });
    let pencil_rect = Rect::from_min_size(pos2(rect.right() - 30.0, rect.top() + 6.0), vec2(24.0, 24.0));

    let playing = heard.iter().any(|(_, paused)| !paused);
    let paused = !heard.is_empty() && !playing;
    let missing = !file_present(ui, &pad.path);
    let failed = missing || matches!(sound_status(&pad.path), Some(SoundStatus::Failed(_)));
    let pressed = response.is_pointer_button_down_on();
    let tint = if pressed {
        0.34
    } else if playing {
        0.24
    } else if response.hovered() {
        0.15
    } else {
        0.08
    };
    let fill = widgets::lerp_color(c.raised, color, tint);
    let edge = if selected {
        color
    } else if failed {
        c.danger
    } else if playing {
        widgets::lerp_color(c.border, color, 0.7)
    } else {
        widgets::lerp_color(c.border, color, 0.25)
    };
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(12), fill, Stroke::new(if selected || playing { 2.0 } else { 1.0 }, edge), StrokeKind::Inside);
    // The band of its colour down the left.
    let band = Rect::from_min_size(rect.left_top() + vec2(0.0, 12.0), vec2(4.0, rect.height() - 24.0));
    painter.rect_filled(band.translate(vec2(1.0, 0.0)), CornerRadius::same(2), color);

    // Name, up to two lines.
    let name_ink = if failed { c.danger } else { c.text };
    let room = rect.width() - 46.0;
    let galley = painter.layout(pad.name.clone(), theme::strong(13.0), name_ink, room);
    let galley = if galley.rows.len() > 2 { widgets::elided(ui, &pad.name, theme::strong(13.0), name_ink, room) } else { galley };
    ui.painter().galley(pos2(rect.left() + 14.0, rect.top() + 10.0), galley, name_ink);

    // The key, and the way it answers it.
    let bottom = rect.bottom() - 20.0;
    match pad.key {
        Some(key) => {
            let label = crate::config::pad_hotkey(key).combo.label(strings.lang);
            widgets::key_cap(ui, pos2(rect.left() + 14.0, bottom), &label, c.text);
        }
        None => {
            let note = if missing { strings.soundboard_missing } else { strings.soundboard_no_key };
            ui.painter().text(pos2(rect.left() + 14.0, bottom), Align2::LEFT_CENTER, note, theme::text(11.0), if missing { c.danger } else { c.text_faint });
        }
    }
    let state = if playing {
        glyph::PLAY
    } else if paused {
        glyph::PAUSE
    } else {
        mode_glyph(pad.mode)
    };
    let state_ink = if playing || paused { color } else { c.text_faint };
    ui.painter().text(pos2(rect.right() - 16.0, bottom), Align2::CENTER_CENTER, state, theme::icons(12.0), state_ink);
    if pad.looped {
        ui.painter().text(pos2(rect.right() - 34.0, bottom), Align2::CENTER_CENTER, glyph::LOOP, theme::icons(11.0), state_ink);
    }

    // How far it has played.
    if let Some(progress) = heard.iter().map(|(progress, _)| *progress).reduce(f32::max) {
        let track = Rect::from_min_max(pos2(rect.left() + 12.0, rect.bottom() - 6.0), pos2(rect.right() - 12.0, rect.bottom() - 3.0));
        ui.painter().rect_filled(track, CornerRadius::same(2), widgets::lerp_color(c.track, color, 0.15));
        let done = Rect::from_min_max(track.min, pos2(track.left() + track.width() * progress.clamp(0.0, 1.0), track.bottom()));
        ui.painter().rect_filled(done, CornerRadius::same(2), color);
    }

    // The pencil picks it to be set up; so does the right button. Faint
    // until the pointer is on the tile.
    let on_pencil = ui.input(|i| i.pointer.interact_pos()).is_some_and(|at| pencil_rect.contains(at));
    let pencil_ink = if selected { color } else if response.hovered() || on_pencil { c.text_dim } else { widgets::lerp_color(fill, c.text_faint, 0.5) };
    let pencil = widgets::icon_button(ui, pencil_rect, id.with("edit"), glyph::PENCIL, 12.0, pencil_ink).on_hover_text(strings.soundboard_edit);
    if pencil.clicked() || response.secondary_clicked() {
        return TileAnswer::Select;
    }
    if on_pencil {
        return TileAnswer::Nothing;
    }

    // Moved elsewhere.
    if response.drag_started_by(egui::PointerButton::Primary) {
        let at = ui.input(|i| i.pointer.press_origin()).unwrap_or(rect.center());
        return TileAnswer::DragStart(at);
    }
    if response.drag_stopped() {
        return TileAnswer::DragEnd;
    }

    // Played. A sound that plays while held: down and up as the button is;
    // any other: a click.
    if pad.mode == PadMode::Hold {
        let down_id = id.with("down");
        let was_down = ui.ctx().data(|data| data.get_temp::<bool>(down_id)).unwrap_or(false);
        let down = pressed && ui.input(|i| i.pointer.primary_down()) && !response.dragged();
        ui.ctx().data_mut(|data| data.insert_temp(down_id, down));
        if down && !was_down {
            return TileAnswer::Press;
        }
        if !down && was_down {
            return TileAnswer::Release;
        }
        return TileAnswer::Nothing;
    }
    if response.clicked() {
        return TileAnswer::Press;
    }
    TileAnswer::Nothing
}

/// Whether the tile `id` is being dragged.
fn response_dragging(ui: &Ui, id: egui::Id) -> bool {
    ui.ctx().dragged_id() == Some(id)
}

/// The empty place a tile being dragged would go.
fn placeholder(ui: &Ui, rect: Rect, color: Color32) {
    let c = theme::col();
    ui.painter().rect_filled(rect, CornerRadius::same(12), widgets::lerp_color(c.card, color, 0.06));
    let r = rect.shrink(1.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, Stroke::new(1.5, widgets::lerp_color(c.border, color, 0.6)), 6.0, 5.0));
}

/// The tile that adds sounds. Returns true when clicked.
fn add_tile(ui: &mut Ui, rect: Rect, strings: &Strings) -> bool {
    let c = theme::col();
    let response = ui
        .interact(rect, ui.scope_id().with("pad-add"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(strings.soundboard_add_hint);
    let hovering_files = ui.input(|i| !i.raw.hovered_files.is_empty());
    let lit = response.hovered() || hovering_files;
    let fill = if lit { widgets::lerp_color(c.card, c.control, 0.08) } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    let r = rect.shrink(1.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    let edge = if lit { c.control } else { c.border };
    ui.painter().extend(egui::Shape::dashed_line(&corners, Stroke::new(1.2, edge), 6.0, 5.0));
    ui.painter().text(rect.center() - vec2(0.0, 11.0), Align2::CENTER_CENTER, icon::ADD, theme::icons(16.0), c.control);
    ui.painter().text(rect.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, strings.soundboard_add, theme::text(12.0), c.text_dim);
    response.clicked()
}

/// The five ways a sound can answer its key, as cards with a sign and a
/// name. Returns the one clicked.
fn mode_cards(ui: &mut Ui, current: PadMode, color: Color32, strings: &Strings) -> Option<PadMode> {
    let c = theme::col();
    let width = ui.available_width();
    let gap = 6.0;
    let card = (width - gap * (MODES.len() - 1) as f32) / MODES.len() as f32;
    let (row, _) = ui.allocate_exact_size(vec2(width, 58.0), Sense::hover());
    let mut picked = None;
    for (index, mode) in MODES.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(row.left() + index as f32 * (card + gap), row.top()), vec2(card, row.height()));
        let response = ui
            .interact(rect, ui.scope_id().with(("pad-mode", index)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(mode_texts(*mode, strings).1);
        let chosen = *mode == current;
        let fill = if chosen {
            widgets::lerp_color(c.card, color, 0.22)
        } else if response.hovered() {
            c.raised_hover
        } else {
            c.card
        };
        let edge = if chosen { color } else { c.border };
        ui.painter().rect(rect, CornerRadius::same(10), fill, Stroke::new(if chosen { 1.5 } else { 1.0 }, edge), StrokeKind::Inside);
        let ink = if chosen { c.text } else { c.text_dim };
        ui.painter().text(rect.center() - vec2(0.0, 10.0), Align2::CENTER_CENTER, mode_glyph(*mode), theme::icons(15.0), if chosen { color } else { c.text_dim });
        let label = widgets::elided(ui, mode_texts(*mode, strings).0, theme::text(12.0), ink, card - 8.0);
        ui.painter().galley(pos2(rect.center().x - label.size().x / 2.0, rect.center().y + 6.0), label, ink);
        if response.clicked() && !chosen {
            picked = Some(*mode);
        }
    }
    picked
}

/// The colours a tile can take: the line's own (0), then the palette.
/// Returns the one clicked.
fn swatches(ui: &mut Ui, current: u8, line: Color32) -> Option<u8> {
    let c = theme::col();
    let mut picked = None;
    let colors = std::iter::once(line).chain(theme::PALETTE.iter().copied());
    for (index, color) in colors.enumerate() {
        let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        let chosen = current as usize == index;
        ui.painter().circle_filled(rect.center(), if response.hovered() { 9.5 } else { 8.5 }, color);
        if index == 0 {
            // The line's colour: a ring, to tell it from the rest.
            ui.painter().circle_stroke(rect.center(), 5.0, Stroke::new(1.5, c.card));
        }
        if chosen {
            ui.painter().circle_stroke(rect.center(), 11.5, Stroke::new(1.5, c.text));
        }
        if response.clicked() && !chosen {
            picked = Some(index as u8);
        }
    }
    picked
}
