//! Profiles in the window: the chip at the left of the title bar naming the
//! live profile, and the small menu under it that switches profiles, makes
//! new ones and copies, renames, deletes, and gives a profile its key.

use egui::{Align2, Color32, CornerRadius, CursorIcon, Rect, Sense, Stroke, Ui, pos2, vec2};
use linemix_engine::Id;

use super::{App, Popup};
use crate::core::Core;
use crate::i18n::Strings;
use crate::theme::{self, icon};
use crate::widgets::{self, ButtonKind};

/// Width of the profile menu.
const MENU_WIDTH: f32 = 280.0;

/// What the profile menu shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Menu {
    /// The profiles and what can be done with them.
    #[default]
    List,
    /// The live profile's name being edited where it stands in the list;
    /// `focused` once the field has been given the keyboard.
    Rename { focused: bool },
    /// The key of the live profile.
    Key,
    /// Asking whether to delete the live profile.
    Delete,
}

impl Menu {
    /// The page asked for in the environment (`LINEMIX_SHOW=profiles:key`
    /// or `profiles:delete`), for checking the interface without a hand on
    /// the mouse; the list otherwise.
    pub(super) fn at_start() -> Self {
        let parts = super::show_parts();
        if parts.iter().any(|part| part == "profiles:key") {
            Menu::Key
        } else if parts.iter().any(|part| part == "profiles:delete") {
            Menu::Delete
        } else {
            Menu::List
        }
    }
}

impl App {
    /// The chip naming the live profile, from `left` in the title bar `bar`,
    /// at most `room` wide. With one profile it is only the name, dim and
    /// without a backing, so that someone who never uses profiles need not
    /// notice it; with several it looks like the button it is. Returns where
    /// it is, or `None` if there is no live profile or no room for it.
    pub(super) fn profile_chip(&mut self, ui: &Ui, bar: Rect, left: f32, room: f32, core: &Core, strings: &Strings) -> Option<Rect> {
        const PAD: f32 = 10.0;
        let name = core.config.active()?.name.clone();
        let several = core.config.profiles.len() > 1;
        let c = theme::col();
        let chevron = if several { 14.0 } else { 0.0 };
        let text_room = room.min(240.0) - 2.0 * PAD - chevron;
        if text_room < 24.0 {
            return None;
        }
        let galley = widgets::elided(ui, &name, theme::text(12.5), c.text, text_room);
        let chip = Rect::from_min_size(pos2(left, bar.center().y - 13.0), vec2(galley.size().x + 2.0 * PAD + chevron, 26.0));
        let response = ui
            .interact(chip, ui.scope_id().with("profile-chip"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(strings.profile_chip_tip);
        let lit = response.hovered() || self.popup == Some(Popup::Profiles);
        let fill = match (lit, several) {
            (true, _) => c.raised_hover,
            (false, true) => c.raised,
            (false, false) => Color32::TRANSPARENT,
        };
        let ink = if lit || several { c.text } else { c.text_dim };
        ui.painter().rect_filled(chip, CornerRadius::same(8), fill);
        ui.painter().galley_with_override_text_color(pos2(chip.left() + PAD, chip.center().y - galley.size().y / 2.0), galley, ink);
        if several {
            ui.painter().text(pos2(chip.right() - PAD - 3.0, chip.center().y + 1.0), Align2::CENTER_CENTER, icon::DOWN, theme::icons(8.5), c.text_dim);
        }
        if response.clicked() {
            self.profile_menu = Menu::List;
            self.open_popup(Popup::Profiles, chip.left_bottom());
        }
        self.profile_chip = chip;
        Some(chip)
    }

    /// Another profile became live: whatever was open about the old one
    /// closes, and cards and cables start afresh in their places.
    pub(super) fn profile_switched(&mut self, core: &mut Core) {
        if self.popup.is_some_and(|popup| popup.of_profile()) {
            self.popup = None;
        }
        self.close_profile_windows(core);
        self.motion.clear();
        self.pill_spots.clear();
        self.pill_shown.clear();
        self.grab = None;
        self.drag = None;
        self.hold = None;
        self.targets.clear();
        self.rename.clear();
    }

    /// The profile menu, hanging from the chip.
    pub(super) fn profiles_popup(&mut self, ctx: &egui::Context, core: &mut Core, strings: &Strings) {
        if self.profile_chip != Rect::NOTHING {
            self.popup_anchor = self.profile_chip.left_bottom() + vec2(0.0, 8.0);
        }
        let mut keys_changed = false;
        let mut close = false;
        self.panel(ctx, MENU_WIDTH, Align2::LEFT_TOP, |app, ui| match app.profile_menu {
            Menu::Key => keys_changed |= app.profile_key_page(ui, core, strings),
            Menu::Delete => app.profile_delete_page(ui, core, strings),
            Menu::List | Menu::Rename { .. } => {
                (keys_changed, close) = app.profile_list(ui, core, strings);
            }
        });
        if keys_changed {
            self.shared.hotkeys_changed();
        }
        if close {
            self.popup = None;
        }
    }

    /// The list of profiles and the things to do. Returns whether keys
    /// changed (another profile is live) and whether the menu is done.
    fn profile_list(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) -> (bool, bool) {
        let mut switched = false;
        let mut close = false;
        widgets::section(ui, strings.profiles);
        if core.config.settings.hints && core.config.profiles.len() < 2 {
            faint_text(ui, strings.profile_about);
        }
        let live = core.config.active_profile;
        let rows: Vec<(Id, String, Option<String>)> = core
            .config
            .profiles
            .iter()
            .map(|p| (p.id, p.name.clone(), p.hotkey.map(|h| h.combo.label(strings.lang))))
            .collect();
        for (id, name, key) in rows {
            if id == live
                && let Menu::Rename { focused } = self.profile_menu
            {
                self.profile_name_field(ui, core, id, focused);
                continue;
            }
            if profile_row(ui, &name, key.as_deref(), id == live).clicked() && id != live {
                switched |= core.switch_profile(id);
                close = true;
            }
        }

        ui.add_space(4.0);
        let dim = theme::col().text_dim;
        if widgets::menu_row(ui, "", strings.profile_new, "", dim).clicked() {
            let name = numbered_name(core, strings.profile);
            core.new_profile(name.clone());
            self.start_renaming(name);
            switched = true;
        }
        if widgets::menu_row(ui, "", strings.profile_copy, "", dim).clicked() {
            let live_name = core.config.active().map(|p| p.name.clone()).unwrap_or_default();
            let name = copy_name(core, &live_name, strings.profile_copy_suffix);
            if core.copy_profile(name.clone()).is_some() {
                self.start_renaming(name);
                switched = true;
            }
        }
        if widgets::menu_row(ui, "", strings.rename, "", dim).clicked() {
            let live_name = core.config.active().map(|p| p.name.clone()).unwrap_or_default();
            self.start_renaming(live_name);
        }
        let key = core.config.active().and_then(|p| p.hotkey).map(|h| h.combo.label(strings.lang)).unwrap_or_default();
        if widgets::menu_row(ui, "", strings.profile_key, &key, dim).clicked() {
            self.profile_menu = Menu::Key;
        }
        if core.config.profiles.len() > 1 && widgets::menu_row(ui, "", strings.remove, "", theme::col().danger).clicked() {
            self.profile_menu = Menu::Delete;
        }
        (switched, close)
    }

    fn start_renaming(&mut self, name: String) {
        self.profile_name = name;
        self.profile_menu = Menu::Rename { focused: false };
    }

    /// The live profile's name, edited where it stands in the list; every
    /// change applies at once, as names do elsewhere. Enter, or leaving the
    /// field, ends the editing; Escape, or an emptied field, gives it back
    /// the name it had.
    fn profile_name_field(&mut self, ui: &mut Ui, core: &mut Core, id: Id, focused: bool) {
        let response = ui
            .horizontal(|ui| {
                ui.add_space(4.0);
                let edit = egui::TextEdit::singleline(&mut self.profile_name)
                    .desired_width(ui.available_width() - 4.0)
                    .margin(egui::Margin::symmetric(8, 6));
                ui.add(edit)
            })
            .inner;
        if !focused {
            response.request_focus();
            self.rename_was = Some((id, self.profile_name.clone()));
            self.profile_menu = Menu::Rename { focused: true };
        }
        let escaped = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
        let before = self.rename_was.as_ref().filter(|(profile, _)| *profile == id).map(|(_, name)| name.as_str());
        if (response.changed() || escaped)
            && let Some(name) = super::name_typed(if escaped { "" } else { &self.profile_name }, before)
        {
            core.rename_profile(id, name);
        }
        if focused && response.lost_focus() {
            self.profile_menu = Menu::List;
        }
    }

    /// The live profile's key: the usual key editor, and a way back.
    /// Returns whether the keys changed.
    fn profile_key_page(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) -> bool {
        let mut changed = false;
        let Some((id, name)) = core.config.active().map(|p| (p.id, p.name.clone())) else { return false };
        if widgets::menu_row(ui, icon::BACK, strings.profiles, "", theme::col().text_dim).clicked() {
            self.profile_menu = Menu::List;
            if core.recording.take().is_some() {
                changed = true;
            }
        }
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let galley = widgets::elided(ui, &name, theme::strong(13.0), theme::col().text, rect.width() - 16.0);
        ui.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, theme::col().text);
        self.hotkey_editor(ui, core, id, strings);
        changed
    }

    /// "Delete this profile?", answered in the menu itself.
    fn profile_delete_page(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        let Some((id, name)) = core.config.active().map(|p| (p.id, p.name.clone())) else { return };
        widgets::section(ui, strings.profile_delete_ask);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let galley = widgets::elided(ui, &format!("«{name}»?"), theme::strong(13.0), theme::col().text, rect.width() - 16.0);
        ui.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, theme::col().text);
        faint_text(ui, strings.profile_delete_note);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            if widgets::button(ui, strings.remove, ButtonKind::Danger).clicked() {
                if core.delete_profile(id) {
                    self.shared.hotkeys_changed();
                }
                self.profile_menu = Menu::List;
            }
            if widgets::button(ui, strings.cancel, ButtonKind::Normal).clicked() {
                self.profile_menu = Menu::List;
            }
        });
    }
}

/// One profile in the menu: a dot, filled for the live one, its name, and
/// its key, if it has one, at the right.
fn profile_row(ui: &mut Ui, name: &str, key: Option<&str>, live: bool) -> egui::Response {
    let c = theme::col();
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let response = if live { response } else { response.on_hover_cursor(CursorIcon::PointingHand) };
    if response.hovered() && !live {
        ui.painter().rect_filled(row, CornerRadius::same(7), c.raised_hover);
    }
    let centre = pos2(row.left() + 16.0, row.center().y);
    if live {
        ui.painter().circle_filled(centre, 4.5, c.control);
    } else {
        ui.painter().circle_stroke(centre, 4.0, Stroke::new(1.3, if response.hovered() { c.text } else { c.text_faint }));
    }
    let mut right = row.right() - 10.0;
    if let Some(key) = key {
        let galley = ui.painter().layout_no_wrap(key.to_owned(), theme::text(11.5), c.text_faint);
        right -= galley.size().x;
        ui.painter().galley(pos2(right, row.center().y - galley.size().y / 2.0), galley, c.text_faint);
        right -= 10.0;
    }
    let ink = if live { c.text } else { c.text_dim };
    let galley = widgets::elided(ui, name, theme::text(13.0), ink, right - (row.left() + 30.0));
    ui.painter().galley(pos2(row.left() + 30.0, row.center().y - galley.size().y / 2.0), galley, ink);
    response
}

/// A dim paragraph, wrapped to the menu.
fn faint_text(ui: &mut Ui, text: &str) {
    let galley = ui.painter().layout(text.to_owned(), theme::text(11.5), theme::col().text_dim, ui.available_width() - 20.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 6.0), Sense::hover());
    ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 2.0), galley, theme::col().text_dim);
}

/// "Profile N" with the lowest N no profile is called yet.
fn numbered_name(core: &Core, word: &str) -> String {
    (1..).map(|n| format!("{word} {n}")).find(|name| !taken(core, name)).unwrap_or_default()
}

/// "Name (copy)", or "Name (copy 2)" and so on if that is taken.
fn copy_name(core: &Core, name: &str, suffix: &str) -> String {
    std::iter::once(format!("{name} ({suffix})"))
        .chain((2..).map(|n| format!("{name} ({suffix} {n})")))
        .find(|candidate| !taken(core, candidate))
        .unwrap_or_default()
}

fn taken(core: &Core, name: &str) -> bool {
    core.config.profiles.iter().any(|p| p.name == name)
}
