//! Processing blocks: the optional middle column between sources and
//! outputs. A source is plugged into a block, the block runs it through its
//! effects once, and cables lead on from the block to any outputs.

use egui::{Align2, Color32, CornerRadius, CursorIcon, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use linemix_engine::Id;

use super::{App, CARD_GAP, Drag, PORT_RADIUS, Popup, Window, fx};
use crate::core::Core;
use crate::i18n::Strings;
use crate::theme::{self, icon};
use crate::widgets;

pub(super) const BLOCK_WIDTH: f32 = 184.0;

/// Where the blocks stand across the space between sources and outputs:
/// nearer the sources. The cable from a source into a block has no pill and
/// needs little room; the cables from blocks to outputs carry pills, and
/// take the rest.
pub(super) fn block_left(middle: Rect) -> f32 {
    let room = (middle.width() - BLOCK_WIDTH).max(0.0);
    middle.left() + (room * 0.3).clamp((room / 2.0).min(60.0), room / 2.0)
}
pub(super) const BLOCK_HEIGHT: f32 = 62.0;

impl App {
    /// Decide where each block goes (all of them: the sheet scrolls to fit)
    /// and register its connectors, so that
    /// cables can be drawn to the blocks before the blocks themselves are
    /// painted on top of them.
    pub(super) fn place_blocks(&mut self, ui: &Ui, middle: Rect, core: &mut Core) -> Vec<(Id, Rect)> {
        let left = block_left(middle);
        let pitch = BLOCK_HEIGHT + CARD_GAP;
        let count = core.config.blocks.len();
        let mut top = middle.top();
        let mut placed = Vec::with_capacity(count);
        let mut carried = None;
        for (index, block) in core.config.blocks.iter().enumerate() {
            let slot = Rect::from_min_size(pos2(left, top), vec2(BLOCK_WIDTH, BLOCK_HEIGHT));
            let rect = self.settle(ui, block.id, index, slot, pitch);
            self.ports.insert(block.id, rect.right_center());
            self.ports_in.insert(block.id, rect.left_center());
            self.cards.insert(block.id, rect);
            placed.push((block.id, rect));
            if let Some(other) = self.carried_past(block.id, index, count, slot, rect, pitch) {
                carried = Some((index, other));
            }
            top += pitch;
        }
        if let Some((index, other)) = carried {
            core.config.blocks.swap(index, other);
            core.commit();
        }
        // The one being held is painted last, over its neighbours.
        placed.sort_by_key(|(id, _)| self.is_held(*id));
        placed
    }

    /// The title of the middle column and its "add" button: fixed at the top,
    /// above the sheet that scrolls.
    pub(super) fn blocks_header(&mut self, ui: &mut Ui, middle: Rect, core: &mut Core, strings: &Strings) {
        let left = block_left(middle);
        let row = Rect::from_min_size(pos2(left, middle.top()), vec2(BLOCK_WIDTH, 30.0));
        ui.painter().text(
            pos2(row.left() + 4.0, row.center().y),
            Align2::LEFT_CENTER,
            strings.blocks.to_uppercase(),
            theme::strong(11.5),
            theme::col().text_dim,
        );
        let add = Rect::from_center_size(pos2(row.right() - 15.0, row.center().y), vec2(30.0, 30.0));
        ui.painter().rect_filled(add, CornerRadius::same(8), theme::col().raised);
        if widgets::icon_button(ui, add, ui.scope_id().with("add-block"), icon::ADD, 14.0, theme::col().text)
            .on_hover_text(strings.block_add)
            .clicked()
        {
            let number = core.config.blocks.len() + 1;
            core.add_block(format!("{} {number}", strings.block));
        }
    }

    pub(super) fn blocks_column(&mut self, ui: &mut Ui, placed: &[(Id, Rect)], core: &mut Core, strings: &Strings) {
        for (id, rect) in placed {
            self.block_card(ui, *rect, core, *id, strings);
        }
    }

    fn block_card(&mut self, ui: &mut Ui, rect: Rect, core: &mut Core, id: Id, strings: &Strings) {
        let Some(block) = core.config.blocks.iter().find(|block| block.id == id).cloned() else { return };
        let accent = theme::col().control;
        // Picked up anywhere it has no control of its own; a plain click
        // opens its effects.
        let grabbed = self.grabbable(ui, rect, id).on_hover_cursor(CursorIcon::PointingHand);
        if grabbed.clicked() {
            self.open_window(Window::Fx(id), core);
        }
        let hovered = ui.rect_contains_pointer(rect);
        let drop_target = self.is_drop_target(id, hovered);
        let fill = if hovered || self.is_held(id) { theme::col().card_hover } else { theme::col().card };
        let border = if drop_target || self.is_held(id) { accent } else { theme::col().border };
        ui.painter().rect(rect, CornerRadius::same(12), fill, Stroke::new(if drop_target { 1.5 } else { 1.0 }, border), StrokeKind::Inside);

        let menu = Rect::from_min_size(pos2(rect.right() - 34.0, rect.top() + 7.0), vec2(28.0, 28.0));
        let switch = Rect::from_center_size(pos2(rect.left() + 22.0, rect.top() + 22.0), vec2(28.0, 28.0));

        // In a switch: which one, and whether this is the one heard.
        let member = core.config.switch_of(id).map(|group| (group.name.clone(), group.active == Some(id)));
        let silent = member.as_ref().is_some_and(|(_, selected)| !selected);

        // Its symbol switches the effects on and off: the sound itself goes
        // on either way. Held hotkeys count, so the card shows what is heard.
        let bypassed = core.block_bypassed(&block);
        let working = !bypassed && block.source.is_some() && !silent;
        let tint = if working { accent } else { theme::col().text_faint };
        if widgets::icon_button(ui, switch, ui.scope_id().with(("block-switch", id)), icon::EQUALIZER, 16.0, tint)
            .on_hover_text(strings.block_toggle)
            .clicked()
            && let Some(block) = core.config.blocks.iter_mut().find(|block| block.id == id)
        {
            block.enabled = !block.enabled;
            core.commit();
        }

        // ...and the dots open its menu.
        if widgets::icon_button(ui, menu, ui.scope_id().with(("block-menu", id)), icon::MORE, 15.0, theme::col().text_dim).clicked() {
            self.rename = block.name.clone();
            self.open_popup(Popup::Node(id), menu.right_bottom() + vec2(0.0, 6.0));
        }

        // Anywhere else on the card, the right button opens the same menu.
        self.menu_on_right_click(ui, rect, id, &block.name);

        // A block its switch has not selected is drawn dimmed: it is silent.
        let ink = if silent { theme::col().text_dim } else { theme::col().text };
        let text_left = rect.left() + 42.0;
        let mut text_right = menu.left() - 4.0;
        if let Some(hotkey) = block.hotkey {
            let label = hotkey.combo.label(strings.lang);
            let cap = ui.painter().layout_no_wrap(label.clone(), theme::strong(11.5), theme::col().text).size().x + 12.0;
            widgets::key_cap(ui, pos2(text_right - cap, rect.top() + 21.0), &label, theme::col().text_dim);
            text_right -= cap + 6.0;
        }
        let title = widgets::elided(ui, &block.name, theme::strong(13.0), ink, text_right - text_left);
        ui.painter().galley(pos2(text_left, rect.top() + 8.0), title, ink);
        let (note, note_color) = if super::waiting_plugin(&block.fx) && !bypassed {
            // A plugin that came in a file waits to be allowed: said first,
            // or nobody would know why it does not sound as it should.
            (strings.fx_needs_allowing.to_owned(), theme::col().danger)
        } else if crate::core::runs_on_silence(&block) && !silent && !bypassed {
            // Nothing plugged in, and nothing needed: its sounds are its own.
            (strings.block_own_sounds.to_owned(), theme::col().text_dim)
        } else if block.source.is_none() {
            (strings.block_unplugged.to_owned(), theme::col().text_faint)
        } else if silent {
            (strings.switch_not_selected.to_owned(), theme::col().text_faint)
        } else if bypassed {
            (strings.block_off.to_owned(), theme::col().text_dim)
        } else {
            let names: Vec<&str> =
                block.fx.slots.iter().filter(|slot| slot.enabled).map(|slot| fx::effect_name(&slot.effect, strings)).collect();
            if names.is_empty() { (strings.block_no_fx.to_owned(), theme::col().text_faint) } else { (names.join(" · "), theme::col().text_dim) }
        };
        let subtitle = widgets::elided(ui, &note, theme::text(11.5), note_color, rect.right() - 10.0 - text_left);
        ui.painter().galley(pos2(text_left, rect.top() + 27.0), subtitle, note_color);

        // The switch's tag sits at the right end of the meter's line.
        let meter_right = match &member {
            Some((name, selected)) => self.switch_tag(ui, rect, core, id, name, *selected, strings) - 8.0,
            None => rect.right() - 14.0,
        };
        let meter = Rect::from_min_max(pos2(text_left, rect.bottom() - 12.0), pos2(meter_right, rect.bottom() - 9.0));
        widgets::meter(ui, meter, self.shown.get(&id).copied().unwrap_or(0.0), block.source.is_none() || silent);

        self.port(ui, rect.right_center(), id, true, theme::col().text_dim, strings.block_out_hint, strings);
        self.port_in(ui, rect.left_center(), id, theme::col().text_dim, strings.block_in_hint, strings);
    }

    /// The connector on a block's left edge, where a source plugs in.
    fn port_in(&mut self, ui: &mut Ui, center: Pos2, id: Id, color: Color32, tip: &str, strings: &Strings) {
        self.ports_in.insert(id, center);
        let hit = Rect::from_center_size(center, vec2(26.0, 26.0));
        let response = ui
            .interact(hit, ui.scope_id().with(("port-in", id)), Sense::drag())
            .on_hover_cursor(CursorIcon::Crosshair);
        super::hover_hint(&response, tip, strings.port_cut_hint);
        if response.drag_started_by(PointerButton::Primary) {
            self.drag = Some(Drag { node: id, from_source: false });
            self.popup = None;
        }
        if super::pressed_on(ui, hit, PointerButton::Secondary) {
            self.press = Some((id, true));
        }
        let active = response.hovered() || self.drag.as_ref().is_some_and(|drag| drag.node == id && !drag.from_source);
        let radius = if active { PORT_RADIUS + 2.0 } else { PORT_RADIUS };
        ui.painter().circle(center, radius, color, Stroke::new(2.5, theme::col().background));
    }
}
