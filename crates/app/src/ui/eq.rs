//! The equaliser editor: a frequency response you shape by dragging bands,
//! or the same bands as a row of sliders.

use egui::{Align2, Color32, CornerRadius, CursorIcon, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, UiBuilder, pos2, vec2};
use linemix_engine::fx::{
    Channels, MAX_BANDS, MAX_FREQ, MAX_GAIN_DB, MAX_Q, MAX_SHELF_SLOPE, MIN_FREQ, MIN_Q, MIN_SHELF_SLOPE, PASS_SLOPES, PassCharacter, Readings,
    part, shelf_slope, shelf_width,
};
use linemix_engine::{Band, BandKind, Effect, EqSpec, Id};

use super::fx::{Scale, Spectrum, choice_param, draw_spectrum, hertz, live_spectrum, param, row_columns};
use super::App;
use crate::core::Core;
use crate::i18n::Strings;
use crate::theme::{self, icon};
use crate::widgets::{self, ButtonKind};

/// Decibels from the middle of the plot to its top edge: the first that
/// holds every band and the whole curve. An ordinary equaliser is drawn on
/// the closest scale; one that lifts or cuts a lot (brought in from another
/// program, or dragged to the edge) gets more room, and a band dragged up
/// to the edge makes room to go on.
const PLOT_RANGES_DB: [f32; 3] = [20.0, 30.0, 40.0];
/// Lines drawn across the plot on each of those scales.
const PLOT_LINES_DB: [&[f32]; 3] = [&[-12.0, -6.0, 6.0, 12.0], &[-24.0, -12.0, 12.0, 24.0], &[-30.0, -20.0, -10.0, 10.0, 20.0, 30.0]];
/// How close to the edge a band may come before the scale grows.
const PLOT_EDGE_DB: f32 = 2.0;
/// Largest boost or cut that can be set by dragging.
const DRAG_LIMIT_DB: f32 = MAX_GAIN_DB;
/// Sample rate the curve is drawn for. The shape differs only minutely at
/// other rates, and only near the very top of the spectrum.
const DRAW_RATE: f32 = 48_000.0;
const HANDLE_RADIUS: f32 = 9.0;
const PLOT_HEIGHT: f32 = 220.0;
/// Width of one band's column in the sliders view.
const SLIDER_COLUMN: f32 = 46.0;

/// The kinds of band, in the order they are offered.
const KINDS: [BandKind; 8] = [
    BandKind::Peak,
    BandKind::LowShelf,
    BandKind::HighShelf,
    BandKind::HighPass,
    BandKind::LowPass,
    BandKind::Notch,
    BandKind::BandPass,
    BandKind::AllPass,
];

/// Maps between plot pixels and frequency / gain.
struct Plot {
    rect: Rect,
    /// Decibels from the middle to the top edge.
    range: f32,
}

impl Plot {
    fn x(&self, freq: f32) -> f32 {
        let t = (freq / MIN_FREQ).ln() / (MAX_FREQ / MIN_FREQ).ln();
        self.rect.left() + t.clamp(0.0, 1.0) * self.rect.width()
    }

    fn freq(&self, x: f32) -> f32 {
        let t = ((x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0);
        MIN_FREQ * (MAX_FREQ / MIN_FREQ).powf(t)
    }

    fn y(&self, db: f32) -> f32 {
        self.rect.center().y - (db / self.range).clamp(-1.0, 1.0) * self.rect.height() / 2.0
    }

    fn db(&self, y: f32) -> f32 {
        (self.rect.center().y - y) / (self.rect.height() / 2.0) * self.range
    }

    fn handle(&self, band: &Band) -> Pos2 {
        pos2(self.x(band.freq), self.y(if band.kind.has_gain() { band.gain_db } else { 0.0 }))
    }
}

fn frequency_label(freq: f32) -> String {
    if freq >= 1000.0 { format!("{:.1}k", freq / 1000.0).replace(".0k", "k") } else { format!("{freq:.0}") }
}

/// The letter that marks a band working on one side only, if it does.
fn side_letter(channels: Channels, strings: &Strings) -> Option<&'static str> {
    match channels {
        Channels::Both => None,
        Channels::Left => Some(strings.channel_left_short),
        Channels::Right => Some(strings.channel_right_short),
        Channels::Mid => Some(strings.channel_mid_short),
        Channels::Side => Some(strings.channel_side_short),
    }
}

/// A small drawing of a band's shape.
fn kind_icon(painter: &Painter, rect: Rect, kind: BandKind, color: Color32) {
    // Points across (0..1) and down (0 top, 1 bottom) of the box.
    let shape: &[(f32, f32)] = match kind {
        BandKind::Peak => &[(0.0, 0.75), (0.3, 0.72), (0.42, 0.35), (0.5, 0.1), (0.58, 0.35), (0.7, 0.72), (1.0, 0.75)],
        BandKind::LowShelf => &[(0.0, 0.2), (0.3, 0.22), (0.5, 0.48), (0.7, 0.73), (1.0, 0.75)],
        BandKind::HighShelf => &[(0.0, 0.75), (0.3, 0.73), (0.5, 0.48), (0.7, 0.22), (1.0, 0.2)],
        BandKind::HighPass => &[(0.05, 1.0), (0.25, 0.55), (0.42, 0.25), (0.6, 0.2), (1.0, 0.2)],
        BandKind::LowPass => &[(0.0, 0.2), (0.4, 0.2), (0.58, 0.25), (0.75, 0.55), (0.95, 1.0)],
        BandKind::Notch => &[(0.0, 0.2), (0.4, 0.22), (0.5, 1.0), (0.6, 0.22), (1.0, 0.2)],
        BandKind::BandPass => &[(0.05, 1.0), (0.3, 0.55), (0.5, 0.15), (0.7, 0.55), (0.95, 1.0)],
        BandKind::AllPass => &[(0.0, 0.5), (1.0, 0.5)],
    };
    let at = |(x, y): (f32, f32)| pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height());
    painter.add(Shape::line(shape.iter().copied().map(at).collect(), Stroke::new(1.5, color)));
    if kind == BandKind::AllPass {
        // Only the phase turns: a small circle on the flat line.
        painter.circle_stroke(rect.center(), rect.height() * 0.3, Stroke::new(1.3, color));
    }
}

/// Points of a curve split where it jumps by more than half its height, so
/// that a phase that wraps from -180° to 180° is not drawn as a wall.
fn unwrapped_runs(points: &[Pos2], jump: f32) -> Vec<Vec<Pos2>> {
    let mut runs: Vec<Vec<Pos2>> = vec![Vec::new()];
    for (index, point) in points.iter().enumerate() {
        if index > 0 && (point.y - points[index - 1].y).abs() > jump {
            runs.push(Vec::new());
        }
        runs.last_mut().expect("there is always a run").push(*point);
    }
    runs.retain(|run| run.len() > 1);
    runs
}

impl App {
    /// The editor of the equaliser in slot `slot_id` of the chain of `id`.
    pub(super) fn eq_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, id: Id, slot_id: u64) {
        let found = core.fx(id).and_then(|chain| {
            let index = chain.slots.iter().position(|slot| slot.id == slot_id)?;
            match &chain.slots[index].effect {
                Effect::Eq(eq) => Some((eq.clone(), chain.slots[index].enabled, index)),
                _ => None,
            }
        });
        let Some((mut eq, enabled, slot_index)) = found else {
            // The equaliser is gone (removed, or its line was).
            self.pane.close = true;
            return;
        };
        let original = eq.clone();
        let accent = core.color_index_of(id).map_or(theme::col().control, theme::palette);

        self.body(ui, |app, ui| {
            let levels = if enabled { app.read_readings(ui, core, id, slot_index) } else { Readings::default() };
            // What comes out, drawn behind the curve.
            let spectrum = if enabled && !app.eq_sliders { live_spectrum(ui, core, id, slot_id, slot_index) } else { None };
            egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                app.eq_toolbar(ui, &mut eq, strings);
                if app.eq_sliders {
                    app.eq_slider_view(ui, &mut eq, accent, enabled, strings);
                } else {
                    app.eq_plot(ui, &mut eq, accent, enabled, spectrum.as_ref(), strings);
                }
                output_meter(ui, &levels, enabled, strings);
                if !eq.bands.is_empty() {
                    ui.add_space(4.0);
                    let mut picked = app.pane.eq_selected.filter(|index| *index < eq.bands.len());
                    band_table(ui, &mut eq, &mut picked, accent, strings);
                    app.pane.eq_selected = picked;
                }

                if !app.eq_sliders {
                    let hint_color = theme::col().text_faint;
                    ui.label(egui::RichText::new(strings.eq_hint).font(theme::text(11.5)).color(hint_color));
                }

                if let Some(index) = app.pane.eq_selected.filter(|index| *index < eq.bands.len())
                    && band_panel(ui, &mut eq.bands[index], index, accent, strings)
                {
                    eq.bands.remove(index);
                    app.pane.eq_selected = None;
                }

                // Preamp, and what "prevent clipping" makes of it.
                let text = format!("{:+.1} {}", eq.preamp_db, strings.db);
                param(ui, accent, strings.eq_preamp, &mut eq.preamp_db, 0.0, (-DRAG_LIMIT_DB, DRAG_LIMIT_DB), Scale::Linear(0.5), &text);
                if eq.prevent_clipping {
                    let used = EqSpec { enabled: true, ..eq.clone() }.effective_preamp_db(DRAW_RATE);
                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
                    let (_, _, value_box) = row_columns(row);
                    let text = format!("{} {:+.1} {}", strings.eq_in_use, used, strings.db).replace('-', "−");
                    ui.painter().text(pos2(value_box.right() - 8.0, row.center().y), Align2::RIGHT_CENTER, text, theme::text(11.5), theme::col().text_dim);
                }

                ui.horizontal(|ui| {
                    if widgets::button(ui, strings.eq_reset, ButtonKind::Normal).clicked() {
                        // Back to the bands a new equaliser has, all flat.
                        eq.bands = EqSpec::starter().bands;
                        eq.preamp_db = 0.0;
                        app.pane.eq_selected = None;
                    }
                });
                // Put in before the last row, whose A and B swap what is in.
                // The slot's switch is in the title bar, which applies it
                // itself.
                if eq != original
                    && let Some(slot) = core.fx_mut(id).and_then(|chain| chain.slots.iter_mut().find(|slot| slot.id == slot_id))
                {
                    // Inside a chain the slot's switch is the only switch.
                    eq.enabled = true;
                    slot.effect = Effect::Eq(eq);
                    core.commit();
                }
                app.effect_footer(ui, core, id, slot_id, strings);
            });
        });
    }

    /// The row above the graph: curve or sliders, the phase, prevent clipping.
    fn eq_toolbar(&mut self, ui: &mut Ui, eq: &mut EqSpec, strings: &Strings) {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        let views = Rect::from_min_size(row.min, vec2(220.0, row.height()));
        let chosen = ui.scope_builder(UiBuilder::new().max_rect(views), |ui| widgets::segmented(ui, &[strings.eq_view_curve, strings.eq_view_sliders], self.eq_sliders as usize)).inner;
        if let Some(choice) = chosen {
            self.eq_sliders = choice == 1;
        }
        let switches = Rect::from_min_max(pos2(views.right() + 12.0, row.top()), row.max);
        let layout = egui::Layout::right_to_left(egui::Align::Center);
        ui.scope_builder(UiBuilder::new().max_rect(switches).layout(layout), |ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            widgets::toggle_chip(ui, strings.eq_prevent_clipping, &mut eq.prevent_clipping).on_hover_text(strings.eq_prevent_clipping_hint);
            if !self.eq_sliders {
                widgets::toggle_chip(ui, strings.eq_show_phase, &mut self.eq_phase).on_hover_text(strings.eq_show_phase_hint);
            }
        });
    }

    /// The response plot with its draggable bands.
    fn eq_plot(&mut self, ui: &mut Ui, eq: &mut EqSpec, accent: Color32, live: bool, spectrum: Option<&Spectrum>, strings: &Strings) {
        let (rect, background) = ui.allocate_exact_size(vec2(ui.available_width(), PLOT_HEIGHT), Sense::click());
        let mut plot = Plot { rect: rect.shrink2(vec2(HANDLE_RADIUS + 2.0, 0.0)), range: PLOT_RANGES_DB[0] };
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);

        // Draw what the bands would do even while the equaliser is off.
        let shown = EqSpec { enabled: true, ..eq.clone() };
        let steps = 180;
        let xs: Vec<f32> = (0..=steps).map(|step| rect.left() + rect.width() * step as f32 / steps as f32).collect();
        let freqs: Vec<f32> = xs.iter().map(|x| plot.freq(*x)).collect();
        let one_sided = shown.is_one_sided();
        let mid_side = shown.uses_mid_side();

        // The scale: the first that holds every band and how far the curve
        // rises. How deep it falls does not count: a high-pass or a notch
        // falls without end, and leaves the plot at the bottom as it should.
        let curve_most = (0..if one_sided { 2 } else { 1 })
            .flat_map(|channel| shown.curve_db(&freqs, DRAW_RATE, if channel == 0 { 0 } else { part::RIGHT }))
            .fold(0.0f32, |most, db| if db.is_finite() { most.max(db) } else { most });
        let band_most = eq.bands.iter().filter(|band| band.kind.has_gain()).fold(0.0f32, |most, band| most.max(band.gain_db.abs()));
        let scale = PLOT_RANGES_DB.iter().position(|range| curve_most <= *range && band_most <= range - PLOT_EDGE_DB).unwrap_or(PLOT_RANGES_DB.len() - 1);
        plot.range = PLOT_RANGES_DB[scale];
        let plot = plot;

        // Grid.
        let faint = Stroke::new(1.0, theme::col().border.gamma_multiply(0.55));
        for freq in [20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
            let x = plot.x(freq);
            painter.vline(x, rect.y_range(), faint);
            painter.text(pos2(x + 3.0, rect.bottom() - 4.0), Align2::LEFT_BOTTOM, frequency_label(freq), theme::text(10.0), theme::col().text_faint);
        }
        for &db in PLOT_LINES_DB[scale] {
            let y = plot.y(db);
            painter.hline(rect.x_range(), y, faint);
            painter.text(pos2(rect.left() + 4.0, y - 1.0), Align2::LEFT_BOTTOM, format!("{db:+.0}"), theme::text(10.0), theme::col().text_faint);
        }
        painter.hline(rect.x_range(), plot.y(0.0), Stroke::new(1.0, theme::col().border));

        // What comes out right now, faint, on a scale of its own: the full
        // height for 100 dB below full scale.
        if let Some(spectrum) = spectrum {
            draw_spectrum(&painter, spectrum, rect.bottom(), |freq| plot.x(freq), |db| rect.bottom() - (db + 100.0) / 100.0 * rect.height());
        }

        // The phase, faint, on a scale of its own: ±180° over the plot's height.
        if self.eq_phase {
            let half = rect.height() / 2.0 - 10.0;
            let phase_y = |degrees: f32| rect.center().y - degrees / 180.0 * half;
            let ink = theme::col().text_dim.gamma_multiply(0.7);
            for channel in 0..if one_sided { 2 } else { 1 } {
                let degrees = shown.phase_deg(&freqs, DRAW_RATE, channel);
                let points: Vec<Pos2> = xs.iter().zip(&degrees).map(|(x, degrees)| pos2(*x, phase_y(*degrees))).collect();
                let ink = if channel == 0 { ink } else { ink.gamma_multiply(0.5) };
                for run in unwrapped_runs(&points, half) {
                    painter.add(Shape::line(run, Stroke::new(1.2, ink)));
                }
            }
            for (degrees, label) in [(180.0, "+180°"), (90.0, "+90°"), (0.0, "0°"), (-90.0, "−90°"), (-180.0, "−180°")] {
                let align = if degrees > 0.0 { Align2::RIGHT_TOP } else if degrees < 0.0 { Align2::RIGHT_BOTTOM } else { Align2::RIGHT_CENTER };
                painter.text(pos2(rect.right() - 4.0, phase_y(degrees)), align, label, theme::text(9.5), ink);
            }
        }

        // The response: filled towards the 0 dB line, then the curve on top.
        // With a band on one side only, the right side is drawn too, dimmer.
        let curve_color = if live { accent } else { theme::col().text_faint };
        let points = |channel: usize| -> Vec<Pos2> {
            let levels = shown.curve_db(&freqs, DRAW_RATE, channel);
            xs.iter().zip(levels).map(|(x, db)| pos2(*x, plot.y(db))).collect()
        };
        let left = points(0);
        let zero = plot.y(0.0);
        for pair in left.windows(2) {
            let quad = vec![pair[0], pair[1], pos2(pair[1].x, zero), pos2(pair[0].x, zero)];
            painter.add(Shape::convex_polygon(quad, curve_color.gamma_multiply(0.12), Stroke::NONE));
        }
        if one_sided {
            let right = points(part::RIGHT);
            let end = |points: &[Pos2]| *points.last().expect("the curve has points");
            let (left_end, right_end) = (end(&left), end(&right));
            painter.add(Shape::line(right, Stroke::new(1.6, curve_color.gamma_multiply(0.45))));
            // Which line is which, where they end; apart even when they meet.
            let apart = if (left_end.y - right_end.y).abs() < 12.0 { 6.0 } else { 0.0 };
            let (left_up, right_up) = if left_end.y <= right_end.y { (-apart, apart) } else { (apart, -apart) };
            // Clear of the phase scale at the right edge when it is shown.
            let inward = if self.eq_phase { -44.0 } else { -14.0 };
            painter.text(left_end + vec2(inward, left_up - 8.0), Align2::CENTER_CENTER, strings.channel_left_short, theme::strong(10.0), curve_color);
            painter.text(right_end + vec2(inward, right_up - 8.0), Align2::CENTER_CENTER, strings.channel_right_short, theme::strong(10.0), curve_color.gamma_multiply(0.6));
        }
        if mid_side {
            // The middle and the sides, dashed apart from left and right,
            // each named where it ends.
            let inward = if self.eq_phase { -64.0 } else { -34.0 };
            let ends: Vec<(Pos2, &str, f32)> = [(part::MID, strings.channel_mid_short, 0.8), (part::SIDE, strings.channel_side_short, 0.5)]
                .into_iter()
                .map(|(channel, letter, strength)| {
                    let line = points(channel);
                    let end = *line.last().expect("the curve has points");
                    painter.extend(Shape::dashed_line(&line, Stroke::new(1.6, curve_color.gamma_multiply(strength)), 6.0, 4.0));
                    (end, letter, strength)
                })
                .collect();
            let apart = if (ends[0].0.y - ends[1].0.y).abs() < 12.0 { 6.0 } else { 0.0 };
            for (index, (end, letter, strength)) in ends.into_iter().enumerate() {
                let up = if index == 0 { -apart } else { apart };
                painter.text(end + vec2(inward, up - 8.0), Align2::CENTER_CENTER, letter, theme::strong(10.0), curve_color.gamma_multiply(strength));
            }
        }
        painter.add(Shape::line(left, Stroke::new(2.0, curve_color)));

        // Handles. The last one drawn is on top, so interact in the same order.
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let mut hovered_any = false;
        for index in 0..eq.bands.len() {
            let center = plot.handle(&eq.bands[index]);
            let hit = Rect::from_center_size(center, vec2(2.0 * HANDLE_RADIUS + 6.0, 2.0 * HANDLE_RADIUS + 6.0));
            let response = ui
                .interact(hit, ui.scope_id().with(("band", index)), Sense::click_and_drag())
                .on_hover_cursor(CursorIcon::Grab);
            hovered_any |= response.hovered();
            if response.drag_started() || response.clicked() {
                self.pane.eq_selected = Some(index);
            }
            if response.dragged()
                && let Some(pointer) = pointer
            {
                let band = &mut eq.bands[index];
                band.freq = plot.freq(pointer.x).clamp(MIN_FREQ, MAX_FREQ);
                if band.kind.has_gain() {
                    // Half-decibel steps make exactly 0 easy to hit.
                    band.gain_db = (plot.db(pointer.y).clamp(-DRAG_LIMIT_DB, DRAG_LIMIT_DB) * 2.0).round() / 2.0;
                }
                self.pane.eq_selected = Some(index);
            }
            if response.hovered() {
                // The wheel narrows or widens the band under the pointer.
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 && eq.bands[index].uses_q() {
                    let band = &mut eq.bands[index];
                    band.q = (band.q * (1.0 + scroll.signum() * 0.08)).clamp(MIN_Q, MAX_Q);
                    self.pane.eq_selected = Some(index);
                }
            }
            if response.secondary_clicked() {
                eq.bands[index].enabled = !eq.bands[index].enabled;
            }

            let band = &eq.bands[index];
            let selected = self.pane.eq_selected == Some(index);
            let fill = if !band.enabled {
                theme::col().raised
            } else if selected {
                accent
            } else {
                widgets::lerp_color(theme::col().raised, accent, 0.45)
            };
            let radius = if response.hovered() || selected { HANDLE_RADIUS + 1.0 } else { HANDLE_RADIUS };
            painter.circle(center, radius, fill, Stroke::new(1.5, if selected { theme::col().text } else { theme::col().background }));
            let ink = if band.enabled { theme::col().background } else { theme::col().text_dim };
            painter.text(center, Align2::CENTER_CENTER, (index + 1).to_string(), theme::strong(10.5), ink);
            if let Some(letter) = side_letter(band.channels, strings) {
                painter.text(center + vec2(radius + 2.0, -radius), Align2::LEFT_CENTER, letter, theme::strong(9.5), theme::col().text_dim);
            }
        }

        // Double-click on empty space adds a band there.
        if background.double_clicked()
            && !hovered_any
            && eq.bands.len() < MAX_BANDS
            && let Some(pointer) = pointer
        {
            let gain = (plot.db(pointer.y).clamp(-DRAG_LIMIT_DB, DRAG_LIMIT_DB) * 2.0).round() / 2.0;
            eq.bands.push(Band::peak(plot.freq(pointer.x), gain));
            self.pane.eq_selected = Some(eq.bands.len() - 1);
        }

        // Empty: a set of bands to start from is a click away.
        if eq.bands.is_empty() {
            ui.painter().text(rect.center() - vec2(0.0, 26.0), Align2::CENTER_CENTER, strings.eq_no_bands, theme::text(12.0), theme::col().text_dim);
            add_starter_bands(ui, rect.center() + vec2(0.0, 8.0), eq, strings);
        }
    }

    /// The same bands as a row of upright sliders of their gain, lowest
    /// frequency first. More bands than fit scroll
    /// sideways.
    fn eq_slider_view(&mut self, ui: &mut Ui, eq: &mut EqSpec, accent: Color32, live: bool, strings: &Strings) {
        let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), PLOT_HEIGHT), Sense::hover());
        ui.painter().rect_filled(outer, CornerRadius::same(10), theme::col().background);
        if eq.bands.is_empty() {
            ui.painter().text(outer.center() - vec2(0.0, 26.0), Align2::CENTER_CENTER, strings.eq_no_bands, theme::text(12.0), theme::col().text_dim);
            add_starter_bands(ui, outer.center() + vec2(0.0, 8.0), eq, strings);
            return;
        }
        let mut order: Vec<usize> = (0..eq.bands.len()).collect();
        order.sort_by(|a, b| eq.bands[*a].freq.total_cmp(&eq.bands[*b].freq));
        let inner = outer.shrink2(vec2(6.0, 4.0));
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            // A thin bar that stays in sight, so that bands past the edge
            // are known to be there.
            ui.spacing_mut().scroll = egui::style::ScrollStyle::thin();
            egui::ScrollArea::horizontal().id_salt("eq-sliders").auto_shrink([false, false]).show(ui, |ui| {
                let width = (order.len() as f32 * SLIDER_COLUMN).max(ui.available_width());
                let (area, _) = ui.allocate_exact_size(vec2(width, inner.height() - 14.0), Sense::hover());
                let painter = ui.painter().with_clip_rect(ui.clip_rect());
                // The gain scale, shared by every slider.
                let track_top = area.top() + 30.0;
                let track_bottom = area.bottom() - 40.0;
                let y = |db: f32| track_top + (1.0 - (db / MAX_GAIN_DB + 1.0) / 2.0).clamp(0.0, 1.0) * (track_bottom - track_top);
                let db_at = |y: f32| (1.0 - (y - track_top) / (track_bottom - track_top)) * 2.0 * MAX_GAIN_DB - MAX_GAIN_DB;
                let faint = Stroke::new(1.0, theme::col().border.gamma_multiply(0.55));
                for db in [-12.0, 12.0] {
                    painter.hline(area.x_range(), y(db), faint);
                }
                painter.hline(area.x_range(), y(0.0), Stroke::new(1.0, theme::col().border));

                let pointer = ui.input(|i| i.pointer.interact_pos());
                for (place, &index) in order.iter().enumerate() {
                    let column = Rect::from_min_size(pos2(area.left() + place as f32 * SLIDER_COLUMN, area.top()), vec2(SLIDER_COLUMN, area.height()));
                    let selected = self.pane.eq_selected == Some(index);
                    let band = &mut eq.bands[index];
                    let gained = band.kind.has_gain();
                    let response = ui
                        .interact(column, ui.scope_id().with(("slider", index)), Sense::click_and_drag())
                        .on_hover_cursor(if gained { CursorIcon::ResizeVertical } else { CursorIcon::PointingHand });
                    if response.clicked() || response.drag_started() {
                        self.pane.eq_selected = Some(index);
                    }
                    if gained && response.dragged() && let Some(pointer) = pointer {
                        band.gain_db = (db_at(pointer.y).clamp(-MAX_GAIN_DB, MAX_GAIN_DB) * 2.0).round() / 2.0;
                    }
                    if gained && response.double_clicked() {
                        band.gain_db = 0.0;
                    }
                    if response.secondary_clicked() {
                        band.enabled = !band.enabled;
                    }

                    if selected {
                        painter.rect_filled(column.shrink2(vec2(2.0, 0.0)), CornerRadius::same(8), theme::col().raised);
                    } else if response.hovered() {
                        painter.rect_filled(column.shrink2(vec2(2.0, 0.0)), CornerRadius::same(8), theme::col().raised.gamma_multiply(0.5));
                    }
                    let lit = live && band.enabled;
                    let ink = if lit { theme::col().text } else { theme::col().text_faint };
                    let x = column.center().x;
                    kind_icon(&painter, Rect::from_center_size(pos2(x, column.top() + 13.0), vec2(26.0, 14.0)), band.kind, if lit { accent } else { ink });
                    if let Some(letter) = side_letter(band.channels, strings) {
                        painter.text(pos2(column.right() - 4.0, column.top() + 2.0), Align2::RIGHT_TOP, letter, theme::strong(9.5), theme::col().text_dim);
                    }

                    // The track, filled from 0 dB to the gain, and its knob.
                    let track = Rect::from_min_max(pos2(x - 2.0, track_top), pos2(x + 2.0, track_bottom));
                    painter.rect_filled(track, CornerRadius::same(2), theme::col().track);
                    if gained {
                        let (from, to) = (y(0.0), y(band.gain_db));
                        let fill = Rect::from_min_max(pos2(x - 2.0, from.min(to)), pos2(x + 2.0, from.max(to)));
                        painter.rect_filled(fill, CornerRadius::same(2), if lit { accent } else { theme::col().text_faint });
                        let knob = pos2(x, to);
                        let pressed = response.dragged();
                        if pressed || response.hovered() {
                            painter.circle_filled(knob, 11.0, accent.gamma_multiply(if pressed { 0.4 } else { 0.24 }));
                        }
                        painter.circle(knob, 7.0, if lit { theme::col().text } else { theme::col().text_dim }, Stroke::new(1.5, theme::col().background));
                    }

                    let value = if gained { format!("{:+.1}", band.gain_db).replace('-', "−") } else { "—".to_owned() };
                    painter.text(pos2(x, column.bottom() - 24.0), Align2::CENTER_BOTTOM, value, theme::text(11.0), ink);
                    let freq = frequency_label(band.freq);
                    painter.text(pos2(x, column.bottom() - 6.0), Align2::CENTER_BOTTOM, freq, theme::strong(11.0), if selected { theme::col().text } else { theme::col().text_dim });
                }
            });
        });
    }
}

/// The output level of the equaliser, as a thin bar laid out like a row of
/// sliders.
fn output_meter(ui: &mut Ui, levels: &Readings, live: bool, strings: &Strings) {
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let (_, columns, value_box) = row_columns(bar);
    ui.painter().text(bar.left_center(), Align2::LEFT_CENTER, strings.eq_output, theme::text(12.0), theme::col().text_dim);
    let track = Rect::from_min_max(pos2(columns.left(), bar.center().y - 3.0), pos2(columns.right(), bar.center().y + 3.0));
    widgets::meter(ui, track, levels.output, !live);
    let text = widgets::level_text(levels.output, strings.db);
    ui.painter().text(pos2(value_box.right() - 8.0, bar.center().y), Align2::RIGHT_CENTER, text, theme::text(12.0), theme::col().text_dim);
}

/// The selected band: its kind, its side, how steep it is, its numbers.
/// Returns true when the band is to be removed.
fn band_panel(ui: &mut Ui, band: &mut Band, index: usize, accent: Color32, strings: &Strings) -> bool {
    // Which band this is, the side it works on, and a way to remove it.
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let badge = pos2(row.left() + 12.0, row.center().y);
    ui.painter().circle(badge, HANDLE_RADIUS + 1.0, accent, Stroke::new(1.5, theme::col().text));
    ui.painter().text(badge, Align2::CENTER_CENTER, (index + 1).to_string(), theme::strong(10.5), theme::col().background);
    let label = ui.painter().layout_no_wrap(strings.band_channels.to_owned(), theme::text(12.0), theme::col().text_dim);
    let label_at = pos2(badge.x + 22.0, row.center().y - label.size().y / 2.0);
    let label_width = label.size().x;
    ui.painter().galley(label_at, label, theme::col().text_dim);
    let sides = Rect::from_min_max(pos2(label_at.x + label_width + 10.0, row.top()), pos2(row.right() - 38.0, row.bottom()));
    let all = [Channels::Both, Channels::Left, Channels::Right, Channels::Mid, Channels::Side];
    let chosen = all.iter().position(|channels| *channels == band.channels).unwrap_or(0);
    let labels = [strings.take_both, strings.channel_left, strings.channel_right, strings.channel_mid, strings.channel_side];
    let picked = ui.scope_builder(UiBuilder::new().max_rect(sides), |ui| widgets::segmented(ui, &labels, chosen)).inner;
    if let Some(choice) = picked {
        band.channels = all[choice];
    }
    ui.interact(Rect::from_min_max(pos2(badge.x + 16.0, row.top()), pos2(sides.left(), row.bottom())), ui.scope_id().with("sides-hint"), Sense::hover())
        .on_hover_text(strings.band_channels_hint);
    let remove = Rect::from_min_size(pos2(row.right() - 30.0, row.top() + 2.0), vec2(28.0, 28.0));
    if widgets::icon_button(ui, remove, ui.scope_id().with("band-remove"), icon::DELETE, 14.0, theme::col().text_dim)
        .on_hover_text(strings.band_remove)
        .clicked()
    {
        return true;
    }

    // How steep: a cut by its slope and shape, a shelf by its slope or width.
    if band.kind.is_pass() {
        let slopes: Vec<String> = PASS_SLOPES.iter().map(|slope| format!("{slope} {}", strings.db_per_octave)).collect();
        let slopes: Vec<&str> = slopes.iter().map(String::as_str).collect();
        let chosen = PASS_SLOPES.iter().position(|slope| *slope == band.slope_db).unwrap_or(0);
        if let Some(choice) = choice_param(ui, strings.band_slope, strings.band_slope_hint, &slopes, chosen) {
            band.slope_db = PASS_SLOPES[choice];
        }
        let shapes = [PassCharacter::Butterworth, PassCharacter::LinkwitzRiley];
        let chosen = shapes.iter().position(|shape| *shape == band.character).unwrap_or(0);
        if let Some(choice) = choice_param(ui, strings.band_character, strings.band_character_hint, &[strings.band_butterworth, strings.band_linkwitz_riley], chosen) {
            band.character = shapes[choice];
        }
    } else if band.kind.is_shelf() {
        let mut by_slope = band.shelf_slope_db > 0.0;
        ui.horizontal(|ui| {
            if widgets::toggle_chip(ui, strings.band_shelf_by_slope, &mut by_slope).on_hover_text(strings.band_shelf_by_slope_hint).clicked() {
                // The shelf sounds the same either way the moment it is switched.
                if by_slope {
                    band.shelf_slope_db = (shelf_slope(band.q, band.gain_db) * 2.0).round() / 2.0;
                } else {
                    band.q = shelf_width(band.shelf_slope_db, band.gain_db).clamp(MIN_Q, MAX_Q);
                    band.shelf_slope_db = 0.0;
                }
            }
        });
    }

    // Frequency, gain and width are in the table above; a shelf set by its
    // slope has that here.
    if band.kind.is_shelf() && band.shelf_slope_db > 0.0 {
        let text = format!("{:.1} {}", band.shelf_slope_db, strings.db_per_octave);
        param(ui, accent, strings.band_slope, &mut band.shelf_slope_db, 12.0, (MIN_SHELF_SLOPE, MAX_SHELF_SLOPE), Scale::Linear(0.5), &text);
    }
    false
}

/// A width as typed: a Q ("1.4"), or a bandwidth in octaves as ReaEQ and
/// others give it ("0.94 oct", "0,94 окт"), turned into the Q it is.
fn typed_width(text: &str) -> Option<f32> {
    let value = widgets::parse_number(text)?;
    let lower = text.to_lowercase();
    if lower.contains("oct") || lower.contains("окт") {
        if value <= 0.0 {
            return None;
        }
        let ratio = 2f32.powf(value);
        Some(ratio.sqrt() / (ratio - 1.0))
    } else {
        Some(value)
    }
}

/// Every band in a row of its own, as Peace lists them: its number (a click
/// picks it), its type, and its frequency, gain and width as numbers to
/// type, then on/off and remove. Lowest frequency first. Returns nothing:
/// it changes `eq` and the band `picked`.
fn band_table(ui: &mut Ui, eq: &mut EqSpec, picked: &mut Option<usize>, accent: Color32, strings: &Strings) {
    const ROW: f32 = 30.0;
    let kinds = [
        strings.band_peak,
        strings.band_low_shelf,
        strings.band_high_shelf,
        strings.band_high_pass,
        strings.band_low_pass,
        strings.band_notch,
        strings.band_band_pass,
        strings.band_all_pass,
    ];
    let c = theme::col();
    let width = ui.available_width();
    // Where each column starts, and how wide it is.
    let columns = |row: Rect| {
        let badge = Rect::from_min_size(row.min, vec2(30.0, row.height()));
        let kind = Rect::from_min_size(pos2(badge.right() + 4.0, row.top()), vec2((width * 0.26).clamp(110.0, 160.0), row.height()));
        let rest = row.right() - 72.0 - kind.right() - 8.0;
        let field = ((rest - 16.0) / 3.0).max(60.0);
        let freq = Rect::from_min_size(pos2(kind.right() + 8.0, row.top() + 3.0), vec2(field, row.height() - 6.0));
        let gain = freq.translate(vec2(field + 8.0, 0.0));
        let q = gain.translate(vec2(field + 8.0, 0.0));
        let switch = Rect::from_min_size(pos2(row.right() - 70.0, row.center().y - 10.0), vec2(36.0, 20.0));
        let remove = Rect::from_min_size(pos2(row.right() - 28.0, row.center().y - 13.0), vec2(26.0, 26.0));
        (badge, kind, freq, gain, q, switch, remove)
    };
    // The heading.
    let (head, _) = ui.allocate_exact_size(vec2(width, 16.0), Sense::hover());
    let (_, kind, freq, gain, q, _, _) = columns(head);
    for (rect, name) in [(kind, strings.band_type), (freq, strings.band_freq), (gain, strings.band_gain), (q, strings.band_width)] {
        ui.painter().text(pos2(rect.left() + 2.0, head.center().y), Align2::LEFT_CENTER, name, theme::text(11.0), c.text_faint);
    }

    let mut order: Vec<usize> = (0..eq.bands.len()).collect();
    order.sort_by(|a, b| eq.bands[*a].freq.total_cmp(&eq.bands[*b].freq));
    let mut removed = None;
    for index in order {
        let (row, row_response) = ui.allocate_exact_size(vec2(width, ROW), Sense::click());
        let is_picked = *picked == Some(index);
        if is_picked {
            ui.painter().rect_filled(row, CornerRadius::same(6), widgets::lerp_color(c.card, accent, 0.10));
        } else if row_response.hovered() {
            ui.painter().rect_filled(row, CornerRadius::same(6), c.raised.gamma_multiply(0.5));
        }
        if row_response.clicked() {
            *picked = Some(index);
        }
        let (badge, kind_rect, freq_rect, gain_rect, q_rect, switch_rect, remove_rect) = columns(row);
        let id = ui.scope_id().with(("band-row", index));
        let band = &mut eq.bands[index];

        // Its number, as on the graph.
        let dot = badge.center();
        let ink = if band.enabled { accent } else { c.text_faint };
        ui.painter().circle(dot, HANDLE_RADIUS + 1.0, ink, Stroke::new(1.2, if is_picked { c.text } else { c.background }));
        ui.painter().text(dot, Align2::CENTER_CENTER, (index + 1).to_string(), theme::strong(10.5), c.background);

        // Its type.
        let chosen = KINDS.iter().position(|kind| *kind == band.kind).unwrap_or(0);
        let mut kind_ui = ui.new_child(UiBuilder::new().max_rect(kind_rect.shrink2(vec2(0.0, 3.0))));
        egui::ComboBox::from_id_salt(id.with("kind"))
            .width(kind_rect.width() - 4.0)
            .selected_text(egui::RichText::new(kinds[chosen]).font(theme::text(12.0)))
            .show_ui(&mut kind_ui, |ui| {
                for (place, name) in kinds.iter().enumerate() {
                    if ui.selectable_label(place == chosen, *name).clicked() {
                        band.kind = KINDS[place];
                    }
                }
            });

        // Frequency, gain and width: shown, and typed into on a click.
        if let Some(typed) = widgets::value_field(ui, freq_rect, id.with("freq"), &hertz(band.freq, strings), &format!("{:.0}", band.freq), accent)
            && let Some(value) = widgets::parse_number(&typed)
        {
            band.freq = value.clamp(MIN_FREQ, MAX_FREQ);
            *picked = Some(index);
        }
        if band.kind.has_gain() {
            let shown = format!("{:+.1} {}", band.gain_db, strings.db);
            if let Some(typed) = widgets::value_field(ui, gain_rect, id.with("gain"), &shown, &format!("{:.1}", band.gain_db), accent)
                && let Some(value) = widgets::parse_number(&typed)
            {
                band.gain_db = value.clamp(-MAX_GAIN_DB, MAX_GAIN_DB);
                *picked = Some(index);
            }
        } else {
            ui.painter().text(gain_rect.center(), Align2::CENTER_CENTER, "—", theme::text(12.0), c.text_faint);
        }
        if band.uses_q() && !(band.kind.is_shelf() && band.shelf_slope_db > 0.0) {
            if let Some(typed) = widgets::value_field(ui, q_rect, id.with("q"), &format!("{:.2}", band.q), &format!("{:.2}", band.q), accent)
                && let Some(value) = typed_width(&typed)
            {
                band.q = value.clamp(MIN_Q, MAX_Q);
                *picked = Some(index);
            }
        } else {
            ui.painter().text(q_rect.center(), Align2::CENTER_CENTER, "—", theme::text(12.0), c.text_faint);
        }

        // On or off, and away.
        let switch = ui.interact(switch_rect, id.with("on"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if switch.clicked() {
            band.enabled = !band.enabled;
        }
        let progress = ui.ctx().animate_bool_with_time(id.with("on"), band.enabled, 0.12);
        widgets::paint_switch(ui.painter(), switch_rect, progress);
        if widgets::icon_button(ui, remove_rect, id.with("remove"), icon::DELETE, 13.0, c.text_dim).on_hover_text(strings.band_remove).clicked() {
            removed = Some(index);
        }
    }
    if let Some(index) = removed {
        eq.bands.remove(index);
        *picked = match *picked {
            Some(at) if at == index => None,
            Some(at) if at > index => Some(at - 1),
            other => other,
        };
    }
    // One more: a flat peak in the middle, picked, to be set in the row.
    if eq.bands.len() < MAX_BANDS && widgets::icon_text_button(ui, icon::ADD, strings.eq_add_band, ButtonKind::Normal).clicked() {
        eq.bands.push(Band::peak(1000.0, 0.0));
        *picked = Some(eq.bands.len() - 1);
    }
}

/// A button, centred on `centre`, that gives an empty equaliser the bands a
/// new one starts with (see `EqSpec::starter`), all at 0 dB.
fn add_starter_bands(ui: &mut Ui, centre: Pos2, eq: &mut EqSpec, strings: &Strings) {
    let area = egui::Rect::from_center_size(centre, vec2(220.0, 32.0));
    // A child of its own, over the graph: it takes no room in the column, so
    // what comes below the graph stays where it is.
    let mut over = ui.new_child(UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Center)));
    let clicked = widgets::icon_text_button(&mut over, icon::ADD, strings.eq_add_bands, ButtonKind::Primary).clicked();
    if clicked {
        eq.bands = EqSpec::starter().bands;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_width_in_octaves_becomes_its_q() {
        let q = |text: &str| super::typed_width(text).map(|q| (q * 100.0).round() / 100.0);
        assert_eq!(q("1.4"), Some(1.4));
        assert_eq!(q("0.94 oct"), Some(1.51));
        assert_eq!(q("0,45 окт"), Some(3.19));
        assert_eq!(q("2.5 octaves"), Some(0.51));
        assert_eq!(q("1 октава"), Some(1.41));
        assert_eq!(q("0 oct"), None);
    }

    use super::unwrapped_runs;
    use egui::pos2;

    #[test]
    fn a_wrapping_phase_is_drawn_in_pieces() {
        let points = [pos2(0.0, 10.0), pos2(1.0, 20.0), pos2(2.0, 190.0), pos2(3.0, 180.0), pos2(4.0, 175.0), pos2(5.0, 5.0)];
        let runs = unwrapped_runs(&points, 100.0);
        // The lone point at the end is no line.
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len(), 2);
        assert_eq!(runs[1].len(), 3);
    }
}
