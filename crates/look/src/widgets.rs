//! Small custom-painted controls shared by the main view and the popups.

use std::sync::Arc;

use egui::{Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Pos2, Rect, Response, Sense, Stroke, Ui, vec2};

use crate::theme;

/// Lay out one line of text, shortening it with an ellipsis to fit `width`.
pub fn elided(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(text.to_owned(), font.clone(), color);
    if galley.size().x <= width {
        return galley;
    }
    let chars: Vec<char> = text.chars().collect();
    // Binary search for the longest prefix that fits together with "…".
    let (mut low, mut high) = (0usize, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if painter.layout_no_wrap(candidate, font.clone(), color).size().x <= width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let shortened: String = chars[..low].iter().collect::<String>().trim_end().to_owned() + "…";
    painter.layout_no_wrap(shortened, font, color)
}

/// A square button showing one icon glyph.
pub fn icon_button(ui: &Ui, rect: Rect, id: egui::Id, glyph: &str, size: f32, color: Color32) -> Response {
    let response = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, CornerRadius::same(7), theme::col().raised_hover);
    }
    let tint = if response.hovered() { brighten(color) } else { color };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, theme::icons(size), tint);
    response
}

fn brighten(color: Color32) -> Color32 {
    let lift = |c: u8| c.saturating_add(((255 - c) as f32 * 0.35) as u8);
    Color32::from_rgb(lift(color.r()), lift(color.g()), lift(color.b()))
}

/// Position on a meter (0..1) for a linear peak level, on a 60 dB scale.
pub fn meter_position(level: f32) -> f32 {
    if level <= 0.001 {
        return 0.0;
    }
    ((20.0 * level.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// How fast a meter falls back after a peak, in dB a second: the whole
/// 60 dB of the scale in a little over a second, quick enough to follow
/// speech word by word.
pub const METER_FALL_DB: f32 = 48.0;

/// Follow a meter's `level` from what is `shown`: a peak shows at once, and
/// falls back at [`METER_FALL_DB`] over `dt` seconds.
pub fn meter_follow(shown: f32, level: f32, dt: f32) -> f32 {
    let falling = shown * 10f32.powf(-METER_FALL_DB * dt / 20.0);
    let next = level.max(falling);
    if next < 0.0005 { 0.0 } else { next }
}

/// A thin level meter.
pub fn meter(ui: &Ui, rect: Rect, level: f32, dimmed: bool) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(2), theme::col().track.gamma_multiply(0.6));
    let position = meter_position(level);
    if position <= 0.0 {
        return;
    }
    let color = if position > 0.97 {
        theme::col().meter_clip
    } else if position > 0.85 {
        theme::col().meter_high
    } else {
        theme::col().meter_low
    };
    let color = if dimmed { color.gamma_multiply(0.35) } else { color };
    let filled = Rect::from_min_max(rect.min, Pos2::new(rect.left() + rect.width() * position, rect.bottom()));
    painter.rect_filled(filled, CornerRadius::same(2), color);
}

/// A thin level meter standing upright, filling from the bottom: the same
/// scale and colours as [`meter`], for beside a graph.
pub fn upright_meter(ui: &Ui, rect: Rect, level: f32) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(2), theme::col().track.gamma_multiply(0.6));
    let position = meter_position(level);
    if position <= 0.0 {
        return;
    }
    let color = if position > 0.97 {
        theme::col().meter_clip
    } else if position > 0.85 {
        theme::col().meter_high
    } else {
        theme::col().meter_low
    };
    let filled = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - rect.height() * position), rect.max);
    painter.rect_filled(filled, CornerRadius::same(2), color);
}

/// A linear peak level as decibels for a meter's caption: "−12.3 dB", or
/// "−∞" for silence.
pub fn level_text(level: f32, db: &str) -> String {
    if level <= 1e-6 { format!("−∞ {db}") } else { format!("{:.1} {db}", 20.0 * level.log10()).replace('-', "−") }
}

/// Volume as shown to the user (0..1) for a linear gain. The curve gives
/// finer control at the quiet end, like a hardware fader.
pub fn gain_to_volume(gain: f32) -> f32 {
    gain.max(0.0).sqrt().min(1.0)
}

pub fn volume_to_gain(volume: f32) -> f32 {
    let volume = volume.clamp(0.0, 1.0);
    volume * volume
}

/// A horizontal slider over `0..=1`. Returns true when the value changed.
pub fn slider(ui: &Ui, rect: Rect, id: egui::Id, value: &mut f32, accent: Color32, dimmed: bool) -> bool {
    let response = ui.interact(rect, id, Sense::click_and_drag()).on_hover_cursor(CursorIcon::PointingHand);
    let knob_radius = 6.5;
    let left = rect.left() + knob_radius;
    let right = rect.right() - knob_radius;
    let mut changed = false;

    if let Some(pointer) = response.interact_pointer_pos()
        && (response.dragged() || response.clicked())
    {
        let wanted = ((pointer.x - left) / (right - left)).clamp(0.0, 1.0);
        if (wanted - *value).abs() > f32::EPSILON {
            *value = wanted;
            changed = true;
        }
    }

    let painter = ui.painter();
    let y = rect.center().y;
    let track = Rect::from_min_max(Pos2::new(rect.left(), y - 2.0), Pos2::new(rect.right(), y + 2.0));
    painter.rect_filled(track, CornerRadius::same(2), theme::col().track);
    let knob_x = left + (right - left) * value.clamp(0.0, 1.0);
    let fill = if dimmed { theme::col().text_faint } else { accent };
    painter.rect_filled(
        Rect::from_min_max(track.min, Pos2::new(knob_x, track.bottom())),
        CornerRadius::same(2),
        fill,
    );
    let active = response.hovered() || response.dragged();
    painter.circle_filled(Pos2::new(knob_x, y), if active { knob_radius + 1.0 } else { knob_radius }, theme::col().text);
    changed
}

/// What a [`precise_slider`] was made to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SliderEdit {
    /// The position changed.
    Moved,
    /// Double-clicked: the caller puts the setting back to its default.
    Reset,
}

/// A slider over `0..=1` for settings that are set by number as much as by
/// eye. Dragging with Shift held moves a tenth as far as the pointer, from
/// wherever the drag was; a double-click asks for the default, which is
/// marked by a small notch on the track.
///
/// The position is returned as it is dragged; turning it into a value, and
/// the keyboard, are up to the caller, who knows the scale. A caller that
/// rounds the value to steps gives back a rounded position next time; during
/// a drag the slider goes on from the position it computed itself, or a slow
/// fine drag would never add up to a step.
pub fn precise_slider(
    ui: &Ui,
    rect: Rect,
    id: egui::Id,
    t: &mut f32,
    default_t: f32,
    accent: Color32,
    tip: &str,
) -> Option<SliderEdit> {
    const KNOB: f32 = 7.0;
    /// How far a Shift-drag moves, compared with an ordinary one.
    const FINE: f32 = 0.1;
    let mut response = ui.interact(rect, id, Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
    if !tip.is_empty() {
        response = response.on_hover_text(tip);
    }
    let (left, right) = (rect.left() + KNOB, rect.right() - KNOB);
    let span = (right - left).max(1.0);
    let shift = ui.input(|i| i.modifiers.shift);
    let last_x = id.with("last-x");
    let exact = id.with("exact-t");
    let mut outcome = None;

    if response.double_clicked() {
        *t = default_t;
        outcome = Some(SliderEdit::Reset);
    } else if let Some(pointer) = response.interact_pointer_pos()
        && (response.dragged() || response.clicked())
    {
        // Where the pointer was last time: for a drag that has just begun,
        // where it was pressed, so that nothing of the movement is lost.
        let before = if response.drag_started() {
            ui.input(|i| i.pointer.press_origin()).map(|origin| origin.x)
        } else {
            ui.data(|data| data.get_temp::<f32>(last_x))
        }
        .unwrap_or(pointer.x);
        let start = if response.dragged() && !response.drag_started() { ui.data(|data| data.get_temp::<f32>(exact)) } else { None }.unwrap_or(*t);
        let wanted = if !shift {
            (pointer.x - left) / span
        } else if response.dragged() {
            start + (pointer.x - before) * FINE / span
        } else {
            // A Shift-click would be a jump; fine adjustment never jumps.
            start
        }
        .clamp(0.0, 1.0);
        if (wanted - start).abs() > f32::EPSILON {
            *t = wanted;
            outcome = Some(SliderEdit::Moved);
        }
        ui.data_mut(|data| {
            data.insert_temp(last_x, pointer.x);
            data.insert_temp(exact, wanted);
        });
    }
    if !response.dragged() {
        ui.data_mut(|data| data.remove_temp::<f32>(exact));
    }

    let c = theme::col();
    let pressed = response.dragged() || response.is_pointer_button_down_on();
    let painter = ui.painter();
    let y = rect.center().y;
    let track = Rect::from_min_max(Pos2::new(rect.left(), y - 2.0), Pos2::new(rect.right(), y + 2.0));
    painter.rect_filled(track, CornerRadius::same(2), c.track);
    let knob_x = left + span * t.clamp(0.0, 1.0);
    painter.rect_filled(Rect::from_min_max(track.min, Pos2::new(knob_x, track.bottom())), CornerRadius::same(2), accent);

    let notch_x = (left + span * default_t.clamp(0.0, 1.0)).round();
    painter.line_segment(
        [Pos2::new(notch_x, y - 6.0), Pos2::new(notch_x, y + 6.0)],
        Stroke::new(1.5, c.text_dim.gamma_multiply(0.8)),
    );

    let centre = Pos2::new(knob_x, y);
    if pressed {
        painter.circle_filled(centre, KNOB + 5.0, accent.gamma_multiply(0.4));
    } else if response.hovered() {
        painter.circle_filled(centre, KNOB + 4.0, accent.gamma_multiply(0.24));
    }
    let knob = if pressed { lerp_color(c.text, c.track, 0.3) } else { c.text };
    painter.circle(centre, KNOB, knob, Stroke::new(1.5, c.background));
    outcome
}

/// What a decimal number is made of, read leniently, or `None` for anything
/// that is not one. Accepts a comma or a dot as the decimal mark, a leading
/// `+`, the typographic minus `−` and spaces around. What follows the number
/// may only be letters (a unit) or `%`, never more digits. A `k` straight
/// after the number (`1.5k`, `1,5 кГц`) means thousands.
pub fn parse_number(text: &str) -> Option<f32> {
    let text = text.trim();
    let mut chars = text.chars().peekable();
    let mut digits = String::new();
    match chars.peek() {
        Some('-' | '−' | '–') => {
            digits.push('-');
            chars.next();
        }
        Some('+') => {
            chars.next();
        }
        _ => {}
    }
    let mut seen_digit = false;
    let mut seen_mark = false;
    while let Some(&c) = chars.peek() {
        match c {
            '0'..='9' => {
                seen_digit = true;
                digits.push(c);
            }
            '.' | ',' if !seen_mark => {
                seen_mark = true;
                digits.push('.');
            }
            _ => break,
        }
        chars.next();
    }
    if !seen_digit {
        return None;
    }
    let rest: String = chars.collect();
    let rest = rest.trim();
    if !rest.chars().all(|c| c.is_alphabetic() || c == '%' || c.is_whitespace()) {
        return None;
    }
    let thousands = rest.chars().next().is_some_and(|c| matches!(c, 'k' | 'K' | 'к' | 'К'));
    let number: f32 = digits.parse().ok()?;
    let number = if thousands { number * 1000.0 } else { number };
    number.is_finite().then_some(number)
}

/// The state of a value field that is being typed into.
#[derive(Clone)]
struct FieldEdit {
    text: String,
    /// Not yet shown as a text field: it still has to be given the focus
    /// and have its text selected.
    fresh: bool,
    /// Frames it may still wait for the keyboard. The toolkit does not
    /// always hand the keyboard over on the first asking (it can still be
    /// settling the click that opened the field), so the field keeps asking
    /// for a few frames and only counts itself abandoned once it has really
    /// had the keyboard, or has waited in vain.
    waiting: u8,
}

/// A small box showing a value as text. A click turns it into a text field
/// holding `edit_text`, all selected. Returns the text when it is accepted
/// (Enter, or a click elsewhere); Escape drops it, and so does a field that
/// has been left behind unfinished when its window went away.
pub fn value_field(ui: &mut Ui, rect: Rect, id: egui::Id, shown: &str, edit_text: &str, accent: Color32) -> Option<String> {
    let c = theme::col();
    let edit_id = id.with("text");
    let editing: Option<FieldEdit> = ui.data(|data| data.get_temp(id));

    let Some(mut edit) = editing else {
        let response = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::Text);
        let border = if response.hovered() { c.text_faint } else { c.border };
        ui.painter().rect(rect, CornerRadius::same(6), c.background, Stroke::new(1.0, border), egui::StrokeKind::Inside);
        let ink = if response.hovered() { c.text } else { c.text_dim };
        // In the middle of the box, where it also stays while it is typed.
        let galley = elided(ui, shown, theme::text(12.0), ink, rect.width() - 14.0);
        let at = Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, ink);
        if response.clicked() {
            let edit = FieldEdit { text: edit_text.to_owned(), fresh: true, waiting: 6 };
            ui.data_mut(|data| data.insert_temp(id, edit));
            ui.ctx().request_repaint();
        }
        // Being typed into, the box takes one of the ids the toolkit gives
        // out by counting (`place`, below). It has to be counted closed too,
        // or everything after it has another id once it closes, and the
        // click that closes it is lost, or goes to a neighbour.
        ui.skip_ahead_auto_ids(1);
        return None;
    };

    let ctx = ui.ctx().clone();
    let first = std::mem::take(&mut edit.fresh);
    if first {
        let mut state = egui::text_edit::TextEditState::load(&ctx, edit_id).unwrap_or_default();
        let everything = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(edit.text.chars().count()));
        state.cursor.set_char_range(Some(everything));
        state.store(&ctx, edit_id);
        ui.memory_mut(|memory| memory.request_focus(edit_id));
    }
    ui.painter().rect(rect, CornerRadius::same(6), c.background, Stroke::new(1.0, accent_edge(accent)), egui::StrokeKind::Inside);
    let field = egui::TextEdit::singleline(&mut edit.text)
        .id(edit_id)
        .font(theme::text(12.0))
        // In the middle, as it is shown when not typed in: the number stays
        // where it was when the box is clicked.
        .align(egui::Align2::CENTER_CENTER)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::symmetric(8, 2))
        .char_limit(24)
        .desired_width(rect.width());
    // Not `put`: that would move what is below by a few points for as long
    // as the number is typed.
    let response = ui.place(rect, field).on_hover_cursor(CursorIcon::Text);

    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    if response.has_focus() {
        edit.waiting = 0;
    } else if edit.waiting > 0 && !escape {
        // Not handed the keyboard yet: ask again.
        edit.waiting -= 1;
        ui.memory_mut(|memory| memory.request_focus(edit_id));
        ctx.request_repaint();
        ui.data_mut(|data| data.insert_temp(id, edit));
        return None;
    } else if response.lost_focus() {
        ui.data_mut(|data| data.remove::<FieldEdit>(id));
        return (!escape).then_some(edit.text);
    } else {
        ui.data_mut(|data| data.remove::<FieldEdit>(id));
        return None;
    }
    ui.data_mut(|data| data.insert_temp(id, edit));
    None
}

/// The border of a field being typed into: the accent, lifted towards the
/// text colour so that a grey accent still stands out from the surface.
fn accent_edge(accent: Color32) -> Color32 {
    lerp_color(accent, theme::col().text, 0.35)
}

/// A horizontal volume slider. Returns true while the value is being
/// changed. Double-click returns to full volume.
pub fn volume_slider(ui: &Ui, rect: Rect, id: egui::Id, gain: &mut f32, accent: Color32, dimmed: bool) -> bool {
    let mut volume = gain_to_volume(*gain);
    let mut changed = slider(ui, rect, id, &mut volume, accent, dimmed);
    if changed {
        *gain = volume_to_gain(volume);
    }
    // The slider registered this id's interaction already; ask about it.
    if ui.ctx().read_response(id).is_some_and(|response| response.double_clicked()) {
        *gain = 1.0;
        changed = true;
    }
    changed
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Normal,
    Primary,
    Danger,
}

/// A text button sized to its label.
pub fn button(ui: &mut Ui, label: &str, kind: ButtonKind) -> Response {
    labelled_button(ui, None, label, kind)
}

/// A text button with an icon before its label: for the one thing a view
/// asks to be done first, which should be found without reading.
pub fn icon_text_button(ui: &mut Ui, glyph: &str, label: &str, kind: ButtonKind) -> Response {
    labelled_button(ui, Some(glyph), label, kind)
}

fn labelled_button(ui: &mut Ui, glyph: Option<&str>, label: &str, kind: ButtonKind) -> Response {
    /// Room taken by the icon, the gap after it included.
    const ICON_ROOM: f32 = 20.0;
    let font = theme::text(13.0);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, theme::col().text);
    let icon_room = if glyph.is_some() { ICON_ROOM } else { 0.0 };
    let size = vec2(galley.size().x + icon_room + 24.0, 30.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let pressed = response.is_pointer_button_down_on();
    let c = theme::col();
    // A pressed button sinks towards the background, so that a press is seen
    // even where the hover colour is close to the resting one.
    let (fill, text) = match (kind, pressed, response.hovered()) {
        (ButtonKind::Normal, true, _) => (lerp_color(c.raised, c.background, 0.55), c.text),
        (ButtonKind::Normal, false, false) => (c.raised, c.text),
        (ButtonKind::Normal, false, true) => (c.raised_hover, c.text),
        (ButtonKind::Primary, true, _) => (lerp_color(c.control, c.background, 0.3), theme::on_control()),
        (ButtonKind::Primary, false, false) => (c.control, theme::on_control()),
        (ButtonKind::Primary, false, true) => (brighten(c.control), theme::on_control()),
        (ButtonKind::Danger, true, _) => (c.danger.gamma_multiply(0.4), c.danger),
        (ButtonKind::Danger, false, false) => (c.raised, c.danger),
        (ButtonKind::Danger, false, true) => (c.danger.gamma_multiply(0.25), c.danger),
    };
    // The hairline is a faint echo of the label colour: it separates the
    // button from the surface in every theme, whatever the accent is.
    let edge = match kind {
        ButtonKind::Danger => c.danger.gamma_multiply(0.45),
        _ => lerp_color(fill, text, 0.18),
    };
    ui.painter().rect(rect, CornerRadius::same(8), fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    // Icon and label are centred together, as one.
    let left = rect.center().x - (icon_room + galley.size().x) / 2.0;
    if let Some(glyph) = glyph {
        ui.painter().text(Pos2::new(left + 6.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::icons(12.0), text);
    }
    ui.painter().galley_with_override_text_color(Pos2::new(left + icon_room, rect.center().y - galley.size().y / 2.0), galley, text);
    response
}

/// The look shared by the two kinds of chip: a small indicator, a tinted
/// fill and a thin border when set. The indicator and the border carry the
/// state, so that it reads even when the accent is a plain grey.
fn chip(ui: &mut Ui, label: &str, on: bool, round: bool) -> Response {
    const HEIGHT: f32 = 28.0;
    let c = theme::col();
    let galley = elided(ui, label, theme::text(12.5), c.text, 260.0);
    let size = vec2(10.0 + 12.0 + 7.0 + galley.size().x + 12.0, HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let pressed = response.is_pointer_button_down_on();

    let resting = if on { lerp_color(c.raised, c.control, 0.28) } else { c.raised };
    let fill = if pressed {
        lerp_color(resting, c.background, 0.5)
    } else if response.hovered() {
        lerp_color(resting, c.text, 0.07)
    } else {
        resting
    };
    let edge = if on { lerp_color(c.control, c.text, 0.25) } else { lerp_color(c.raised, c.text, 0.16) };
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(8), fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);

    let centre = Pos2::new(rect.left() + 10.0 + 6.0, rect.center().y);
    let ink = if on { c.text } else { c.text_faint };
    if round {
        // Pick-one: a ring, with a dot in it for the chosen one.
        painter.circle_stroke(centre, 5.5, Stroke::new(1.4, ink));
        if on {
            painter.circle_filled(centre, 2.8, c.text);
        }
    } else if on {
        // On/off: a disc with a tick, or an empty ring.
        painter.circle_filled(centre, 6.0, c.text);
        let tick = Stroke::new(1.6, c.background);
        painter.line_segment([centre + vec2(-3.0, 0.2), centre + vec2(-0.8, 2.4)], tick);
        painter.line_segment([centre + vec2(-0.8, 2.4), centre + vec2(3.2, -2.4)], tick);
    } else {
        painter.circle_stroke(centre, 5.5, Stroke::new(1.4, ink));
    }
    let text = if on { c.text } else { c.text_dim };
    painter.galley_with_override_text_color(Pos2::new(rect.left() + 29.0, rect.center().y - galley.size().y / 2.0), galley, text);
    response
}

/// A chip that flips a setting on and off.
pub fn toggle_chip(ui: &mut Ui, label: &str, value: &mut bool) -> Response {
    let mut response = chip(ui, label, *value, false);
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response
}

/// A chip that is one of several choices, of which one is selected.
pub fn choice_chip(ui: &mut Ui, label: &str, selected: bool) -> Response {
    chip(ui, label, selected, true)
}

/// A full-width row in a menu.
pub fn menu_row(ui: &mut Ui, glyph: &str, title: &str, note: &str, color: Color32) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(7), theme::col().raised_hover);
    }
    let mut x = rect.left() + 10.0;
    if !glyph.is_empty() {
        ui.painter().text(Pos2::new(x + 8.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::icons(15.0), color);
        x += 26.0;
    }
    // The note has at most half of what is left: a long one (a device's
    // name) is shortened rather than pushing the title out.
    let half = ((rect.right() - 10.0 - x) * 0.5).max(40.0);
    let note_galley = (!note.is_empty()).then(|| elided(ui, note, theme::text(11.5), theme::col().text_faint, half));
    let note_width = note_galley.as_ref().map_or(0.0, |g| g.size().x + 12.0);
    let galley = elided(ui, title, theme::text(13.0), color, rect.right() - 10.0 - note_width - x);
    ui.painter().galley(Pos2::new(x, rect.center().y - galley.size().y / 2.0), galley, color);
    if let Some(note) = note_galley {
        let pos = Pos2::new(rect.right() - 10.0 - note.size().x, rect.center().y - note.size().y / 2.0);
        ui.painter().galley(pos, note, theme::col().text_faint);
    }
    response
}

/// A full-width row with a tick box: something that goes in or stays out.
/// A note, if any, stands at the right. Returns true when ticked or cleared.
pub fn check_row(ui: &mut Ui, checked: &mut bool, title: &str, note: &str) -> bool {
    let c = theme::col();
    // The note goes beside the title while both fit, under it when not: it
    // must never squeeze the title out.
    let x_offset = 38.0;
    let width = ui.available_width();
    let note_galley = (!note.is_empty()).then(|| ui.painter().layout_no_wrap(note.to_owned(), theme::text(11.5), c.text_faint));
    let title_width = ui.painter().layout_no_wrap(title.to_owned(), theme::text(13.0), c.text).size().x;
    let note_width = note_galley.as_ref().map_or(0.0, |g| g.size().x + 12.0);
    let beside = x_offset + title_width + note_width + 10.0 <= width;
    let height = if beside || note_galley.is_none() { 32.0 } else { 46.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let changed = response.clicked();
    if changed {
        *checked = !*checked;
    }
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(7), c.raised_hover);
    }
    let line = if beside { rect.center().y } else { rect.top() + 16.0 };
    let tick = Rect::from_center_size(Pos2::new(rect.left() + 19.0, line), vec2(18.0, 18.0));
    let progress = ui.ctx().animate_bool_with_time(response.id, *checked, 0.1);
    let edge = lerp_color(c.text_faint, c.control, progress);
    painter.rect(tick, CornerRadius::same(5), lerp_color(c.background, c.control, progress), Stroke::new(1.5, edge), egui::StrokeKind::Inside);
    if *checked {
        painter.text(tick.center(), Align2::CENTER_CENTER, theme::icon::CHECK, theme::icons(11.0), theme::on_control());
    }
    let x = rect.left() + x_offset;
    let ink = if *checked { c.text } else { c.text_dim };
    let room = if beside { rect.right() - 10.0 - note_width - x } else { rect.right() - 10.0 - x };
    let galley = elided(ui, title, theme::text(13.0), ink, room);
    painter.galley(Pos2::new(x, line - galley.size().y / 2.0), galley, ink);
    if note_galley.is_some() {
        if beside {
            let note = note_galley.unwrap_or_else(|| unreachable!());
            painter.galley(Pos2::new(rect.right() - 10.0 - note.size().x, line - note.size().y / 2.0), note, c.text_faint);
        } else {
            let note = elided(ui, note, theme::text(11.5), c.text_faint, rect.right() - 10.0 - x);
            painter.galley(Pos2::new(x, rect.top() + 29.0 - note.size().y / 2.0), note, c.text_faint);
        }
    }
    changed
}

/// A full-width entry of a list to pick from: an icon on a small tile, a
/// name, and one line under it saying what the entry is, so that nothing has
/// to be pointed at to be understood. `lit` marks the entry the keyboard is
/// on; the pointer lights an entry by itself. A disabled entry is drawn faint
/// and takes no clicks, but still notices the pointer, so that it can say
/// why it is disabled.
pub fn choice_row(ui: &mut Ui, glyph: &str, title: &str, about: &str, lit: bool, enabled: bool) -> Response {
    const HEIGHT: f32 = 44.0;
    const TILE: f32 = 30.0;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), sense);
    let response = if enabled { response.on_hover_cursor(CursorIcon::PointingHand) } else { response };
    let c = theme::col();
    let lit = enabled && (lit || response.hovered());
    let painter = ui.painter();
    if enabled && response.is_pointer_button_down_on() {
        painter.rect_filled(rect, CornerRadius::same(8), lerp_color(c.raised, c.background, 0.45));
    } else if lit {
        painter.rect_filled(rect, CornerRadius::same(8), c.raised);
    }

    // The tile takes a tint of the control colour on the lit entry, so that
    // the keyboard's place reads at a glance even in a grey theme.
    let tile = Rect::from_center_size(Pos2::new(rect.left() + 8.0 + TILE / 2.0, rect.center().y), vec2(TILE, TILE));
    let (tile_fill, ink) = match (enabled, lit) {
        (false, _) => (lerp_color(c.card, c.raised, 0.5), c.text_faint),
        (true, false) => (c.raised, c.text_dim),
        (true, true) => (lerp_color(c.raised_hover, c.control, 0.25), c.text),
    };
    painter.rect_filled(tile, CornerRadius::same(8), tile_fill);
    painter.text(tile.center(), Align2::CENTER_CENTER, glyph, theme::icons(15.0), ink);

    let x = tile.right() + 12.0;
    let width = rect.right() - 10.0 - x;
    let (title_ink, about_ink) = if enabled { (c.text, c.text_dim) } else { (c.text_faint, c.text_faint) };
    let name = elided(ui, title, theme::strong(13.0), title_ink, width);
    let line = elided(ui, about, theme::text(11.5), about_ink, width);
    let top = rect.center().y - (name.size().y + line.size().y) / 2.0;
    let below = top + name.size().y;
    painter.galley(Pos2::new(x, top), name, title_ink);
    painter.galley(Pos2::new(x, below), line, about_ink);
    response
}

/// A full-width row under a list that adds to it: a plus where the rows
/// above have their switches, a label, and a note at the right (how many
/// there are, say). Outlined rather than filled, so that it reads as a place
/// for something new and not as one more entry.
pub fn add_row(ui: &mut Ui, glyph: &str, label: &str, note: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let c = theme::col();
    let hovered = response.hovered();
    let fill = if response.is_pointer_button_down_on() {
        lerp_color(c.raised, c.background, 0.45)
    } else if hovered {
        c.raised
    } else {
        Color32::TRANSPARENT
    };
    let edge = if hovered { lerp_color(c.border, c.text, 0.15) } else { c.border };
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(9), fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    painter.text(Pos2::new(rect.left() + 30.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::icons(13.0), c.control);
    painter.text(Pos2::new(rect.left() + 66.0, rect.center().y), Align2::LEFT_CENTER, label, theme::text(13.0), c.text);
    if !note.is_empty() {
        painter.text(Pos2::new(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, note, theme::text(11.5), c.text_faint);
    }
    response
}

/// A one-line text field drawn like the rest of the interface: `width` wide,
/// with an optional icon at its left (a magnifier for a search, say) and,
/// once something is typed, a small cross at its right that clears it. The
/// border takes the control colour while the field has the keyboard.
/// Returns the field's response; Enter does not take the keyboard away, so
/// that the caller can give Enter a meaning of its own.
pub fn text_field(ui: &mut Ui, id: egui::Id, text: &mut String, hint: &str, glyph: Option<&str>, width: f32, clear_tip: &str) -> Response {
    const HEIGHT: f32 = 32.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, HEIGHT), Sense::hover());
    let c = theme::col();
    let focused = ui.memory(|memory| memory.has_focus(id));
    let edge = if focused { accent_edge(c.control) } else { c.border };
    ui.painter().rect(rect, CornerRadius::same(8), c.background, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    let left = if let Some(glyph) = glyph {
        ui.painter().text(Pos2::new(rect.left() + 17.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::icons(13.0), c.text_faint);
        32
    } else {
        10
    };
    let field = egui::TextEdit::singleline(text)
        .id(id)
        .font(theme::text(13.0))
        .hint_text(egui::RichText::new(hint).color(c.text_faint))
        // A frame of its own replaces the toolkit's margins: the room for the
        // icon and the cross goes in the frame.
        .frame(egui::Frame::NONE.inner_margin(egui::Margin { left, right: 30, top: 0, bottom: 0 }))
        .align(Align2::LEFT_CENTER)
        .min_size(rect.size())
        .return_key(None)
        .char_limit(80)
        .desired_width(rect.width());
    let response = ui.put(rect, field).on_hover_cursor(CursorIcon::Text);
    if !text.is_empty() {
        let cross = Rect::from_center_size(Pos2::new(rect.right() - 16.0, rect.center().y), vec2(24.0, 24.0));
        if icon_button(ui, cross, id.with("clear"), theme::icon::CLOSE, 10.0, c.text_faint).on_hover_text(clear_tip).clicked() {
            text.clear();
            ui.memory_mut(|memory| memory.request_focus(id));
        }
    }
    response
}

/// A small heading inside a menu.
/// One of several choices, as a full-width row with a round mark at its
/// left: filled for the one chosen, which also stands on a lighter ground.
pub fn radio_row(ui: &mut Ui, label: &str, active: bool) -> Response {
    let c = theme::col();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if active || response.hovered() {
        let fill = if active { c.raised } else { c.raised_hover };
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
    }
    let center = Pos2::new(rect.left() + 18.0, rect.center().y);
    let ring = if active { c.control } else { c.text_faint };
    ui.painter().circle_stroke(center, 7.0, Stroke::new(1.5, ring));
    if active {
        ui.painter().circle_filled(center, 4.0, c.control);
    }
    let ink = if active { c.text } else { c.text_dim };
    let galley = elided(ui, label, theme::text(13.0), ink, rect.right() - 10.0 - (rect.left() + 34.0));
    ui.painter().galley(Pos2::new(rect.left() + 34.0, rect.center().y - galley.size().y / 2.0), galley, ink);
    response
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(
        Pos2::new(rect.left() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        title.to_uppercase(),
        theme::strong(10.5),
        theme::col().text_faint,
    );
}

/// An on/off switch with a label and an explanation.
pub fn toggle(ui: &mut Ui, value: &mut bool, title: &str, hint: &str) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 46.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let mut changed = false;
    if response.clicked() {
        *value = !*value;
        changed = true;
    }
    let painter = ui.painter();
    painter.text(Pos2::new(rect.left(), rect.top() + 13.0), Align2::LEFT_CENTER, title, theme::text(13.5), theme::col().text);
    painter.text(Pos2::new(rect.left(), rect.top() + 32.0), Align2::LEFT_CENTER, hint, theme::text(11.5), theme::col().text_dim);

    let switch = Rect::from_min_size(Pos2::new(rect.right() - 40.0, rect.center().y - 11.0), vec2(40.0, 22.0));
    let progress = ui.ctx().animate_bool_with_time(response.id, *value, 0.12);
    paint_switch(painter, switch, progress);
    changed
}

/// Draw a switch `progress` of the way from off (0) to on (1).
///
/// On, the track takes the control colour in full, and the knob the colour
/// written on it: dark on a light colour such as the default lime, white on
/// a dark one. A white knob on a bright track is two bright things side by
/// side, and the eye cannot settle on either. Off, a grey knob on a grey
/// track.
pub fn paint_switch(painter: &egui::Painter, rect: Rect, progress: f32) {
    let c = theme::col();
    painter.rect_filled(rect, CornerRadius::same((rect.height() / 2.0) as u8), lerp_color(c.track, c.control, progress));
    let knob = lerp_color(c.text_dim, theme::on_control(), progress);
    let radius = rect.height() / 2.0 - 3.0;
    let x = rect.left() + rect.height() / 2.0 + (rect.width() - rect.height()) * progress;
    painter.circle_filled(Pos2::new(x, rect.center().y), radius, knob);
}

/// A bare on/off switch. Returns true when flipped.
pub fn switch(ui: &mut Ui, value: &mut bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(40.0, 22.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let flipped = response.clicked();
    if flipped {
        *value = !*value;
    }
    let progress = ui.ctx().animate_bool_with_time(response.id, *value, 0.12);
    paint_switch(ui.painter(), rect, progress);
    flipped
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Mutually exclusive choices in one row. Returns the newly chosen index.
pub fn segmented(ui: &mut Ui, labels: &[&str], selected: usize) -> Option<usize> {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(8), theme::col().raised);
    let cell = rect.width() / labels.len() as f32;
    let mut chosen = None;
    for (index, label) in labels.iter().enumerate() {
        let cell_rect =
            Rect::from_min_size(Pos2::new(rect.left() + cell * index as f32, rect.top()), vec2(cell, rect.height()))
                .shrink(3.0);
        let response = ui
            .interact(cell_rect, ui.scope_id().with(("segment", rect.min.y as i32, index)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let active = index == selected;
        if active {
            ui.painter().rect_filled(cell_rect, CornerRadius::same(6), theme::col().control);
        } else if response.hovered() {
            ui.painter().rect_filled(cell_rect, CornerRadius::same(6), theme::col().raised_hover);
        }
        let color = if active { theme::on_control() } else { theme::col().text_dim };
        let galley = elided(ui, label, theme::text(12.5), color, cell_rect.width() - 8.0);
        ui.painter().galley(cell_rect.center() - galley.size() / 2.0, galley, color);
        if response.clicked() && !active {
            chosen = Some(index);
        }
    }
    chosen
}

/// A choice of one from a list, shown as a field with the choice in it that
/// opens the list when clicked. `shown` is what the field says (the choice,
/// or what stands in for none); `selected` marks one of `options` in the
/// list, and `notes`, if given, say a word about each in the list. Returns
/// the index picked, if one was.
pub fn select(ui: &mut Ui, id: egui::Id, width: f32, shown: &str, options: &[&str], notes: &[&str], selected: Option<usize>) -> Option<usize> {
    let c = theme::col();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
    let response = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    let fill = if response.hovered() || open { c.raised_hover } else { c.raised };
    ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    if open {
        ui.painter().rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, c.control), egui::StrokeKind::Inside);
    }
    let text = elided(ui, shown, theme::text(12.5), c.text, rect.width() - 40.0);
    ui.painter().galley(Pos2::new(rect.left() + 12.0, rect.center().y - text.size().y / 2.0), text, c.text);
    // A chevron, pointing up while the list is open.
    let tip = Pos2::new(rect.right() - 16.0, rect.center().y);
    let (rise, wing) = (if open { -2.5 } else { 2.5 }, 4.0);
    let stroke = Stroke::new(1.5, c.text_dim);
    ui.painter().line_segment([Pos2::new(tip.x - wing, tip.y - rise), Pos2::new(tip.x, tip.y + rise)], stroke);
    ui.painter().line_segment([Pos2::new(tip.x, tip.y + rise), Pos2::new(tip.x + wing, tip.y - rise)], stroke);

    let mut picked = None;
    // A list with a word about each choice is given room for it.
    let list_width = if notes.is_empty() { width } else { width.max(300.0) };
    egui::Popup::menu(&response)
        .width(list_width)
        .gap(4.0)
        .align(egui::RectAlign::BOTTOM_START)
        .frame(
            egui::Frame::new()
                .fill(c.card)
                .stroke(Stroke::new(1.0, c.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(4))
                .shadow(egui::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(110) }),
        )
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().max_height(250.0).show(ui, |ui| {
                for (index, option) in options.iter().enumerate() {
                    let (row, row_response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                    let row_response = row_response.on_hover_cursor(CursorIcon::PointingHand);
                    let chosen = selected == Some(index);
                    if row_response.hovered() {
                        ui.painter().rect_filled(row, CornerRadius::same(7), c.raised_hover);
                    }
                    let ink = if chosen || row_response.hovered() { c.text } else { c.text_dim };
                    let label = elided(ui, option, theme::text(12.5), ink, row.width() - 40.0);
                    let after = row.left() + 10.0 + label.size().x;
                    ui.painter().galley(Pos2::new(row.left() + 10.0, row.center().y - label.size().y / 2.0), label, ink);
                    if let Some(note) = notes.get(index).filter(|note| !note.is_empty()) {
                        let room = row.right() - 28.0 - after - 10.0;
                        if room > 30.0 {
                            let note = elided(ui, note, theme::text(11.5), c.text_faint, room);
                            ui.painter().galley(Pos2::new(after + 10.0, row.center().y - note.size().y / 2.0), note, c.text_faint);
                        }
                    }
                    if chosen {
                        ui.painter().circle_filled(Pos2::new(row.right() - 14.0, row.center().y), 3.5, c.control);
                    }
                    if row_response.clicked() {
                        picked = Some(index);
                    }
                }
            });
        });
    picked
}

/// A key cap showing a hotkey.
pub fn key_cap(ui: &Ui, center_left: Pos2, label: &str, color: Color32) -> Rect {
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::strong(11.5), color);
    let rect = Rect::from_min_size(
        Pos2::new(center_left.x, center_left.y - 10.0),
        vec2(galley.size().x + 12.0, 20.0),
    );
    ui.painter().rect(
        rect,
        CornerRadius::same(5),
        theme::col().background,
        Stroke::new(1.0, color.gamma_multiply(0.6)),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    rect
}

#[cfg(test)]
mod tests {
    use super::{SliderEdit, parse_number, precise_slider, value_field};
    use egui::{Event, Modifiers, PointerButton, RawInput, Rect, pos2, vec2};

    /// One frame of a slider over `0..=10` in whole steps, the way a row in
    /// the effect windows works: the position is rebuilt from the rounded
    /// value every time.
    fn frame(ctx: &egui::Context, time: f64, events: Vec<Event>, value: &mut f32) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 100.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(214.0, 28.0));
            let mut t = *value / 10.0;
            if let Some(SliderEdit::Moved) = precise_slider(ui, rect, egui::Id::unique("test slider"), &mut t, 0.5, egui::Color32::WHITE, "") {
                *value = (t * 10.0).round();
            }
        });
        // Nothing is painted here, so nobody takes the textures.
        output.textures_delta.clear();
    }

    /// The click that ends the typing of a number is also a click on what
    /// is under the mouse, and on nothing else.
    #[test]
    fn a_click_right_after_typing_is_not_lost() {
        const NAMES: [&str; 3] = ["first", "second", "third"];
        for (left_on, pressed_on) in [(egui::SurrenderFocusOn::Presses, 0), (egui::SurrenderFocusOn::Presses, 1), (egui::SurrenderFocusOn::Clicks, 1)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|options| options.input_options.surrender_focus_on = left_on);
            let (mut on, mut typed, mut places) = ([false; 3], Vec::new(), [pos2(0.0, 0.0); 3]);
            let frame = |events: Vec<Event>, on: &mut [bool; 3], typed: &mut Vec<String>, places: &mut [egui::Pos2; 3]| {
                let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))), events, ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    let (row, _) = ui.allocate_exact_size(vec2(200.0, 28.0), egui::Sense::hover());
                    // Lower than its row, as in the effect windows.
                    let field = row.shrink2(vec2(0.0, 3.0));
                    typed.extend(value_field(ui, field, egui::Id::unique("test number"), "1.0", "1.0", egui::Color32::WHITE));
                    // A row each, as in the effect windows: rows get their
                    // ids by counting, and what is in them from the row's.
                    for ((name, on), place) in NAMES.iter().zip(on.iter_mut()).zip(places.iter_mut()) {
                        ui.horizontal(|ui| *place = super::toggle_chip(ui, name, on).rect.center());
                    }
                });
                output.textures_delta.clear();
            };
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let number = pos2(100.0, 14.0);
            frame(vec![], &mut on, &mut typed, &mut places);
            let before = places;
            for events in [vec![Event::PointerMoved(number)], vec![button(number, true)], vec![button(number, false)], vec![], vec![Event::Text("7".into())]] {
                frame(events, &mut on, &mut typed, &mut places);
            }
            assert!(typed.is_empty() && on == [false; 3]);
            assert_eq!(places, before, "what is below the box moved while it was typed into");
            let at = places[pressed_on];
            for events in [vec![Event::PointerMoved(at)], vec![button(at, true)], vec![], vec![], vec![button(at, false)], vec![]] {
                frame(events, &mut on, &mut typed, &mut places);
            }
            assert_eq!(typed, ["7"], "{left_on:?}");
            assert_eq!(on, std::array::from_fn(|chip| chip == pressed_on), "{left_on:?}");
        }
    }

    #[test]
    fn a_slow_fine_drag_adds_up_to_a_step() {
        let ctx = egui::Context::default();
        let mut value = 5.0f32;
        let button = |pressed| Event::PointerButton { pos: pos2(100.0, 14.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::SHIFT };
        frame(&ctx, 0.0, vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::PointerMoved(pos2(100.0, 14.0))], &mut value);
        frame(&ctx, 0.1, vec![button(true)], &mut value);
        // A pixel a frame, a tenth of it counted, 120 pixels in all: more
        // than half a step in total though none of the frames comes near.
        for pixel in 1..=120 {
            let at = pos2(100.0 + pixel as f32, 14.0);
            frame(&ctx, 0.1 + pixel as f64 * 0.016, vec![Event::PointerMoved(at)], &mut value);
        }
        let released = Event::PointerButton { pos: pos2(220.0, 14.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::SHIFT };
        frame(&ctx, 3.0, vec![released], &mut value);
        assert_eq!(value, 6.0);
    }

    #[test]
    fn reads_plain_and_signed_numbers() {
        assert_eq!(parse_number("12"), Some(12.0));
        assert_eq!(parse_number("  -3.5  "), Some(-3.5));
        assert_eq!(parse_number("+4"), Some(4.0));
        assert_eq!(parse_number("−18"), Some(-18.0));
        assert_eq!(parse_number(".5"), Some(0.5));
    }

    #[test]
    fn accepts_a_comma_as_the_decimal_mark() {
        assert_eq!(parse_number("1,5"), Some(1.5));
        assert_eq!(parse_number("−0,25 дБ"), Some(-0.25));
    }

    #[test]
    fn ignores_trailing_units() {
        assert_eq!(parse_number("120 мс"), Some(120.0));
        assert_eq!(parse_number("-6.5dB"), Some(-6.5));
        assert_eq!(parse_number("35%"), Some(35.0));
        assert_eq!(parse_number("3 : 1"), None);
    }

    #[test]
    fn a_k_after_the_number_means_thousands() {
        assert_eq!(parse_number("1.5k"), Some(1500.0));
        assert_eq!(parse_number("2 кГц"), Some(2000.0));
        assert_eq!(parse_number("440 Hz"), Some(440.0));
    }

    #[test]
    fn rejects_what_is_not_a_number() {
        for text in ["", "   ", "abc", "-", ".", "1.2.3", "1 2", "1e3", "--5", "5-", "∞"] {
            assert_eq!(parse_number(text), None, "{text:?}");
        }
    }
}
