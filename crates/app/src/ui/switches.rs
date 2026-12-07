//! Switches between blocks: the tag on a member's card, and the small
//! window that sets a switch up — which blocks are in it, which one is
//! heard, and every key that works it, all in one place.

use std::time::Duration;

use egui::{Align2, Color32, CornerRadius, CursorIcon, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use linemix_engine::Id;

use super::{App, Window};
use crate::config::{Hotkey, HotkeyMode, SWITCH_BACK};
use crate::core::Core;
use crate::hotkeys;
use crate::i18n::Strings;
use crate::theme::{self, icon};
use crate::widgets;

/// The colour of "this one is heard": the lime of the cables into blocks.
const SELECTED: Color32 = Color32::from_rgb(163, 230, 53);

impl App {
    /// The tag on the card of a block in a switch, at the right end of the
    /// meter's line: a dot, filled for the block that is heard, and the
    /// switch's name. The dot selects the block; the rest opens the switch
    /// window. Returns the tag's left edge.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn switch_tag(&mut self, ui: &Ui, card: Rect, core: &mut Core, id: Id, name: &str, selected: bool, strings: &Strings) -> f32 {
        let c = theme::col();
        let ink = if selected { c.text } else { c.text_dim };
        let galley = widgets::elided(ui, name, theme::text(10.5), ink, 84.0);
        let height = 16.0;
        let width = 20.0 + galley.size().x + 8.0;
        let rect = Rect::from_min_size(pos2(card.right() - 12.0 - width, card.bottom() - 5.0 - height), vec2(width, height));
        let dot_area = Rect::from_min_max(rect.min, pos2(rect.left() + 18.0, rect.bottom()));
        let name_area = Rect::from_min_max(pos2(dot_area.right(), rect.top()), rect.max);

        let dot = ui
            .interact(dot_area.expand(3.0), ui.scope_id().with(("switch-dot", id)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(strings.switch_select_tip);
        let open = ui
            .interact(name_area, ui.scope_id().with(("switch-tag", id)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(strings.switch_tag_tip);
        let hovered = dot.hovered() || open.hovered();
        let fill = if hovered { c.raised_hover } else { c.raised };
        let edge = if selected { widgets::lerp_color(c.raised, SELECTED, 0.45) } else { c.border };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(8), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
        let centre = pos2(rect.left() + 9.0, rect.center().y);
        if selected {
            painter.circle_filled(centre, 4.0, SELECTED);
        } else {
            let ring = if dot.hovered() { c.text } else { c.text_faint };
            painter.circle_stroke(centre, 3.6, Stroke::new(1.3, ring));
        }
        painter.galley(pos2(rect.left() + 20.0, rect.center().y - galley.size().y / 2.0), galley, ink);

        if dot.clicked() && !selected {
            core.select(id);
        }
        if open.clicked() {
            self.open_window(Window::Switch(id), core);
        }
        rect.left()
    }

    /// The switch window of `block`.
    pub(super) fn switch_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, block: Id) {
        if !core.is_block(block) {
            self.pane.close = true;
            return;
        }
        let group = core.config.switch_of(block).cloned();
        if let Some(group) = &group
            && self.pane.switch_name.0 != group.id
        {
            self.pane.switch_name = (group.id, group.name.clone());
        }
        let others: Vec<(Id, String)> = core
            .config
            .switches
            .iter()
            .filter(|g| group.as_ref().is_none_or(|own| own.id != g.id))
            .map(|g| (g.id, g.name.clone()))
            .collect();
        let hints = core.config.settings.hints;
        let mut keys_changed = false;
        self.body(ui, |app, ui| {
            if hints || group.is_none() {
                let about = ui.painter().layout(strings.switch_about.to_owned(), theme::text(11.5), theme::col().text_dim, ui.available_width() - 20.0);
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), about.size().y + 6.0), Sense::hover());
                ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 2.0), about, theme::col().text_dim);
            }

            let Some(group) = &group else {
                // Not in a switch yet: start one, or join one.
                ui.add_space(2.0);
                if widgets::add_row(ui, icon::ADD, strings.switch_new, "").clicked() {
                    let name = next_name(core, strings);
                    core.new_switch(block, name);
                }
                if !others.is_empty() {
                    widgets::section(ui, strings.switch_add_to);
                    for (id, name) in &others {
                        if widgets::menu_row(ui, "", name, "", theme::col().text).clicked() {
                            core.join_switch(block, *id);
                        }
                    }
                }
                return;
            };

            // Its name, edited where it is shown.
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let edit = egui::TextEdit::singleline(&mut app.pane.switch_name.1)
                    .desired_width(ui.available_width() - 8.0)
                    .margin(egui::Margin::symmetric(8, 6));
                if ui.add(edit).changed() {
                    core.rename_switch(group.id, &app.pane.switch_name.1);
                }
            });

            // Every member, in column order: select it, and give it a key.
            ui.add_space(4.0);
            widgets::section(ui, strings.switch_members);
            for member in &group.members {
                keys_changed |= app.member_row(ui, core, *member, group.active == Some(*member), strings);
            }

            // Other blocks, to bring into it from here: one click each. A
            // block in another switch moves over.
            let candidates: Vec<(Id, String, Option<String>)> = core
                .config
                .blocks
                .iter()
                .filter(|b| !group.members.contains(&b.id))
                .map(|b| (b.id, b.name.clone(), core.config.switch_of(b.id).map(|g| g.name.clone())))
                .collect();
            ui.add_space(4.0);
            widgets::section(ui, strings.switch_add_blocks);
            if candidates.is_empty() {
                let hint = ui.painter().layout(strings.switch_no_blocks.to_owned(), theme::text(11.5), theme::col().text_faint, ui.available_width() - 20.0);
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), hint.size().y + 6.0), Sense::hover());
                ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 2.0), hint, theme::col().text_faint);
            }
            for (id, name, from) in candidates {
                let note = from.map(|other| format!("{} «{other}»", strings.switch_now_in)).unwrap_or_default();
                if widgets::menu_row(ui, icon::ADD, &name, &note, theme::col().text).clicked() {
                    core.join_switch(id, group.id);
                    keys_changed = true;
                }
            }

            // The keys that step through them.
            ui.add_space(4.0);
            widgets::section(ui, strings.switch_keys);
            keys_changed |= app.stepping_row(ui, core, group.id, strings.switch_next, strings.switch_next_hint, strings);
            keys_changed |= app.stepping_row(ui, core, SWITCH_BACK + group.id, strings.switch_prev, strings.switch_prev_hint, strings);

            // This block: elsewhere, or out.
            ui.add_space(6.0);
            for (id, name) in &others {
                if widgets::menu_row(ui, "", &format!("{} «{name}»", strings.switch_move_to), "", theme::col().text_dim).clicked() {
                    core.join_switch(block, *id);
                }
            }
            if widgets::menu_row(ui, icon::ADD, strings.switch_new, "", theme::col().text_dim).clicked() {
                let name = next_name(core, strings);
                core.new_switch(block, name);
            }
            if widgets::menu_row(ui, "", strings.switch_leave, "", theme::col().danger).clicked() {
                core.leave_switch(block);
            }
        });
        if keys_changed {
            self.shared.hotkeys_changed();
        }
    }

    /// One member in the switch window: its dot and name (a click anywhere
    /// on the row selects it), what its key does, and the key. Returns true
    /// if the keys changed.
    fn member_row(&self, ui: &mut Ui, core: &mut Core, member: Id, selected: bool, strings: &Strings) -> bool {
        let c = theme::col();
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        if response.hovered() {
            ui.painter().rect_filled(row, CornerRadius::same(7), c.raised_hover.gamma_multiply(0.6));
        }
        let mut changed = false;
        // Out of the switch, from here.
        let out = Rect::from_center_size(pos2(row.right() - 18.0, row.center().y), vec2(24.0, 24.0));
        if widgets::icon_button(ui, out, ui.scope_id().with(("member-out", member)), icon::MINUS, 11.0, c.text_faint)
            .on_hover_text(strings.switch_take_out)
            .clicked()
        {
            core.leave_switch(member);
            changed = true;
        }
        // The controls at the right first, so that the name gets what is left.
        let mut right = self.key_slot(ui, core, member, out.left() - 4.0, row.center().y, strings, &mut changed);
        if let Some(mut hotkey) = core.hotkey_of(member)
            && core.recording != Some(member)
        {
            // What the key does: select, or only while held. A click flips it.
            let hold = hotkey.mode == HotkeyMode::HoldOn;
            let label = if hold { strings.member_hold } else { strings.member_select };
            let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::text(11.5), c.text_dim);
            let chip = Rect::from_min_size(pos2(right - 6.0 - galley.size().x - 14.0, row.center().y - 10.0), vec2(galley.size().x + 14.0, 20.0));
            let chip_response = ui
                .interact(chip, ui.scope_id().with(("member-mode", member)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(if hold { strings.member_hold_hint } else { strings.member_select_hint });
            let fill = if chip_response.hovered() { c.raised_hover } else { c.raised };
            ui.painter().rect(chip, CornerRadius::same(6), fill, Stroke::NONE, StrokeKind::Inside);
            let ink = if chip_response.hovered() { c.text } else { c.text_dim };
            ui.painter().galley_with_override_text_color(chip.center() - galley.size() / 2.0, galley, ink);
            if chip_response.clicked() {
                hotkey.mode = if hold { HotkeyMode::Toggle } else { HotkeyMode::HoldOn };
                core.set_hotkey(member, Some(hotkey));
                changed = true;
            }
            right = chip.left();
        }

        let centre = pos2(row.left() + 18.0, row.center().y);
        if selected {
            ui.painter().circle_filled(centre, 5.0, SELECTED);
        } else {
            ui.painter().circle_stroke(centre, 4.6, Stroke::new(1.4, if response.hovered() { c.text } else { c.text_faint }));
        }
        let name = core.config.blocks.iter().find(|b| b.id == member).map(|b| b.name.clone()).unwrap_or_default();
        let ink = if selected { c.text } else { c.text_dim };
        let galley = widgets::elided(ui, &name, theme::text(13.0), ink, right - 8.0 - (row.left() + 32.0));
        ui.painter().galley(pos2(row.left() + 32.0, row.center().y - galley.size().y / 2.0), galley, ink);

        if response.on_hover_text(strings.switch_select_tip).clicked() && !selected {
            core.select(member);
        }
        changed
    }

    /// The "next" or "previous" key of a switch. Returns true if it changed.
    fn stepping_row(&self, ui: &mut Ui, core: &mut Core, target: Id, label: &str, hint: &str, strings: &Strings) -> bool {
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        let mut changed = false;
        let right = self.key_slot(ui, core, target, row.right() - 6.0, row.center().y, strings, &mut changed);
        let galley = widgets::elided(ui, label, theme::text(13.0), theme::col().text, right - 8.0 - (row.left() + 32.0));
        ui.painter().galley(pos2(row.left() + 32.0, row.center().y - galley.size().y / 2.0), galley, theme::col().text);
        let arrow = if target >= SWITCH_BACK { icon::UP } else { icon::DOWN };
        ui.painter().text(pos2(row.left() + 18.0, row.center().y), Align2::CENTER_CENTER, arrow, theme::icons(11.0), theme::col().text_faint);
        response.on_hover_text(hint);
        changed
    }

    /// A compact key control, laid out leftwards from `right` on the line
    /// at `y`: the key on a cap (a click records another one; Esc cancels),
    /// or a faint "key" where there is none yet, a cross that takes the key
    /// away, and a lock that keeps the key to LineMix alone. Recording is the
    /// same as in the hotkey editor. Returns the leftmost point used.
    #[allow(clippy::too_many_arguments)]
    fn key_slot(&self, ui: &Ui, core: &mut Core, target: Id, right: f32, y: f32, strings: &Strings, changed: &mut bool) -> f32 {
        let c = theme::col();
        let recording = core.recording == Some(target);
        let current = core.hotkey_of(target);
        let mut x = right;
        if current.is_some() && !recording {
            let cross = Rect::from_center_size(pos2(x - 11.0, y), vec2(22.0, 22.0));
            if widgets::icon_button(ui, cross, ui.scope_id().with(("key-clear", target)), icon::CLOSE, 9.0, c.text_faint)
                .on_hover_text(strings.hotkey_clear)
                .clicked()
            {
                core.set_hotkey(target, None);
                *changed = true;
            }
            x -= 24.0;
        }
        let (label, font, ink, edge) = if recording {
            let pulse = (ui.input(|i| i.time) * 4.0).sin() as f32 * 0.5 + 0.5;
            ui.ctx().request_repaint_after(Duration::from_millis(50));
            let ink = widgets::lerp_color(c.control, c.text, pulse * 0.6);
            (strings.switch_key_press.to_owned(), theme::text(11.5), ink, c.control)
        } else if let Some(Hotkey { combo, .. }) = current {
            (combo.label(strings.lang), theme::strong(11.5), c.text, c.text.gamma_multiply(0.6))
        } else {
            (strings.switch_key_assign.to_owned(), theme::text(11.5), c.text_faint, c.border)
        };
        let galley = ui.painter().layout_no_wrap(label, font, ink);
        let cap = Rect::from_min_size(pos2(x - galley.size().x - 12.0, y - 10.0), vec2(galley.size().x + 12.0, 20.0));
        // The tip also says what else is on the key.
        let tip = match super::also_on(core, target, strings) {
            Some(others) => format!("{}\n{others}", strings.switch_key_tip),
            None => strings.switch_key_tip.to_owned(),
        };
        let response = ui
            .interact(cap.expand(2.0), ui.scope_id().with(("key-cap", target)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tip);
        let fill = if response.hovered() { c.raised } else { c.background };
        ui.painter().rect(cap, CornerRadius::same(5), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
        ui.painter().galley_with_override_text_color(cap.center() - galley.size() / 2.0, galley, ink);
        if response.clicked() {
            core.recording = if recording { None } else { Some(target) };
            *changed = true;
        }
        let mut left = cap.left();

        // A lock before the cap: whether LineMix keeps the key to itself.
        if let Some(hotkey) = current
            && !recording
        {
            let refused = hotkeys::refusal(&hotkey.combo);
            let on = hotkey.block && refused.is_none();
            let lock = Rect::from_center_size(pos2(left - 13.0, y), vec2(22.0, 22.0));
            let tint = if on { c.text } else { c.text_faint.gamma_multiply(if refused.is_some() { 0.5 } else { 1.0 }) };
            let id = ui.scope_id().with(("key-lock", target));
            let response = widgets::icon_button(ui, lock, id, icon::LOCK, 11.0, tint);
            let hint = match refused {
                Some(refusal) => super::refusal_text(refusal, strings).to_owned(),
                None if on => format!("{} — {}\n{}\n{}", strings.intercept, strings.intercept_is_on, strings.intercept_hint, strings.intercept_caveat),
                None => format!("{}\n{}", strings.intercept, strings.intercept_hint),
            };
            if response.on_hover_text(hint).clicked() && refused.is_none() {
                core.set_intercept(target, !on);
                *changed = true;
            }
            left = lock.left();
        }
        left
    }
}

/// "Switch N" with the lowest N no switch is called yet.
fn next_name(core: &Core, strings: &Strings) -> String {
    (1..)
        .map(|n| format!("{} {n}", strings.switch))
        .find(|name| !core.config.switches.iter().any(|g| &g.name == name))
        .unwrap_or_default()
}
