//! Effect chains: the list of effects on a line, the editor of each one,
//! listening in, and bringing an equaliser in from a file.

use std::path::PathBuf;

use crossbeam_channel::Receiver;
use egui::{Align2, Color32, CornerRadius, CursorIcon, Rect, Sense, Ui, pos2, vec2};
use linemix_engine::fx::{
    CROSSFEED_CUTOFF_RANGE_HZ, CROSSFEED_DELAY_RANGE_MS, CURVE_FROM_HZ, CURVE_TO_HZ, CurvePoint, MAX_CHANNEL_DELAY_MS, MAX_CURVE_POINTS,
    MAX_AIR_DB, MAX_BODY_DB, MAX_DELAY_MS, MAX_LOW_CUT_HZ, MAX_EFFECTS, MAX_FEEDBACK, MAX_STRIP_GAIN_DB, MAX_TONE_DB, MAX_SEMITONES, MAX_TUNE, MAX_TUNE_SPEED_MS, MAX_VOICE_FORMANT, MAX_VOICE_SHIFT, MAX_SPLIT_BANDS, MAX_TAPS, MAX_WINDOW_MS, MIN_SPLIT_BANDS, MIN_WINDOW_MS, MONO_BASS_HZ, MONO_BASS_RANGE_HZ, Oversampling,
    Loudness, MeterSpec, PRINT_STEP_HZ, Readings,
    SPECTRUM_BANDS, SpectralMode, SpectralSection, SpectralSize, Take, Tap, ImpulseStatus, WIDEN_RANGE_MS, impulse_outline, impulse_status, script_info, spectrum_band_hz,
};
use linemix_engine::{
    ChainSpec, CompressorSpec, ConvolveSpec, DeclickSpec, DelaySpec, DenoiseSpec, PitchSpec, VoiceCharacter, VoiceSpec, VoiceWay, EchoSpec, Effect, EqSpec, GateSpec, Id, LevellerSpec,
    ModulationMode, ModulationPreset, ModulationSpec, NoteSource,
    SynthWave, VocoderCarrier, VoiceSynthMode, VoiceSynthPreset, VoiceSynthSpec, WobbleFollow,
    AmpCabinet, AmpChannel, AmpCircuit, AmpPreset, AmpSpec, FitMode, LimiterSpec, ListenStatus, ReverbPreset, ReverbSpec, StripPreset, StripSpec, MultibandSpec, TapeSpec, PluginSpec, PluginStatus, ScriptSpec, Slot, SpectralSpec, SplitBand, StereoSpec, plugin,
};

use super::{App, Window};
use crate::core::Core;
use crate::i18n::Strings;
use crate::import::{self, FileKind, Note};
use crate::theme::{self, icon};
use crate::widgets::{self, ButtonKind};
mod voice;
mod voice_icons;
mod voice_synth;
use voice::voice_panel;
use voice_synth::voice_synth_panel;

/// A file dialog that has been opened for the chain of `owner`.
pub(super) struct PendingImport {
    owner: Id,
    kind: FileKind,
    /// The effect whose file is being replaced, if not a new one.
    replace: Option<u64>,
    answer: Receiver<Option<PathBuf>>,
}

/// What the last import did, shown in the chain it went into.
/// The version of an effect's settings not in use, for A/B (see `ab_row`).
pub(super) struct AbState {
    pub(super) other: Effect,
    pub(super) showing_b: bool,
}

/// A file read, waiting for the user to choose how its recognised plugins
/// come in (see `import_choice_card`).
pub(super) struct ImportChoice {
    owner: Id,
    name: String,
    imported: import::Imported,
}

pub(super) struct ImportReport {
    owner: Id,
    name: String,
    /// Bands, preamp and other effects added on success, the reason on
    /// failure.
    outcome: Result<(usize, f32, usize), String>,
    notes: Vec<Note>,
}

/// How a slider's travel maps to its value.
#[derive(Clone, Copy)]
pub(super) enum Scale {
    /// Evenly, in steps of this size.
    Linear(f32),
    /// Evenly, in steps of this size, for a fraction that is shown (and
    /// typed) as a percentage: 0.35 is "35".
    Percent(f32),
    /// By ratio: each centimetre multiplies the value.
    Log,
    /// Like `Log`, with "off" (zero) at the far left.
    LogOrOff,
    /// Bit depth of the echo's repeats: the far left is untouched (zero),
    /// then from 24 bits down to the 2 of the far right.
    Bits,
}

/// The stretch of travel that means "off" on a [`Scale::LogOrOff`] slider.
const OFF_ZONE: f32 = 0.04;

/// How many steps of coarseness a [`Scale::Bits`] slider has.
const BIT_STEPS: f32 = 22.0;

/// How far one arrow-key press moves a logarithmic setting, and one with
/// Shift held: a fraction of the value itself.
const LOG_NUDGE: f32 = 0.02;
const LOG_NUDGE_FINE: f32 = 0.002;

/// How many fine steps (Shift) make one ordinary step of a linear setting.
const FINE_STEPS: f32 = 5.0;

/// A value counted out in steps, without the float's crumbs (0.30000001).
fn tidy_float(value: f32) -> f32 {
    (value * 10_000.0).round() / 10_000.0
}

impl Scale {
    /// Where on the slider (0..1) a value lies.
    fn position(self, (min, max): (f32, f32), value: f32) -> f32 {
        let log_position = |value: f32| (value.max(min) / min).ln() / (max / min).ln();
        match self {
            Scale::Linear(_) | Scale::Percent(_) => (value - min) / (max - min),
            Scale::Log => log_position(value),
            Scale::LogOrOff if value <= 0.0 => 0.0,
            Scale::LogOrOff => OFF_ZONE + (1.0 - OFF_ZONE) * log_position(value),
            Scale::Bits if value < min => 0.0,
            Scale::Bits => (max - value) / BIT_STEPS,
        }
    }

    /// The value at a place on the slider, tidied to what a drag should land
    /// on: whole steps, or two significant digits.
    fn value_at(self, range: (f32, f32), t: f32) -> f32 {
        self.value_at_fine(range, t, false)
    }

    /// The value at position `t`; with `fine` (Shift held), a linear setting
    /// lands on steps five times smaller than its own (a tenth of a decibel
    /// where it moves by halves).
    fn value_at_fine(self, (min, max): (f32, f32), t: f32, fine: bool) -> f32 {
        let from_log = |t: f32| tidy(min * (max / min).powf(t.clamp(0.0, 1.0))).clamp(min, max);
        match self {
            // Steps are counted from the minimum: a range that does not start
            // on a multiple of its step still has its minimum at the far left.
            Scale::Linear(step) | Scale::Percent(step) => {
                let step = if fine { step / FINE_STEPS } else { step };
                tidy_float(min + (t * (max - min) / step).round() * step)
            }
            .clamp(min, max),
            Scale::Log => from_log(t),
            Scale::LogOrOff if t < OFF_ZONE => 0.0,
            Scale::LogOrOff => from_log((t - OFF_ZONE) / (1.0 - OFF_ZONE)),
            Scale::Bits => {
                let coarse = (t.clamp(0.0, 1.0) * BIT_STEPS).round();
                if coarse <= 0.0 { 0.0 } else { max - coarse }
            }
        }
    }

    /// One press of an arrow key: `direction` is -1 towards the left end of
    /// the slider and +1 towards the right. A press moves one step; a
    /// logarithmic setting moves by a couple of percent of itself; with
    /// `fine` a tenth of that.
    fn nudged(self, (min, max): (f32, f32), value: f32, direction: f32, fine: bool) -> f32 {
        match self {
            Scale::Linear(step) | Scale::Percent(step) => {
                let step = if fine { step / FINE_STEPS } else { step };
                tidy_float(value + direction * step)
            }
            .clamp(min, max),
            Scale::Log => (value * (1.0 + direction * if fine { LOG_NUDGE_FINE } else { LOG_NUDGE })).clamp(min, max),
            Scale::LogOrOff => {
                let factor = 1.0 + direction * if fine { LOG_NUDGE_FINE } else { LOG_NUDGE };
                match value {
                    // Off steps up to the smallest value, and the smallest
                    // steps down to off.
                    value if value <= 0.0 => if direction > 0.0 { min } else { 0.0 },
                    value if direction < 0.0 && value * factor < min => 0.0,
                    value => (value * factor).clamp(min, max),
                }
            }
            Scale::Bits => {
                let coarse = if value < min { 0.0 } else { max - value };
                self.value_at((min, max), ((coarse + direction) / BIT_STEPS).clamp(0.0, 1.0))
            }
        }
    }

    /// The number to put in a field for typing: the value in the unit it is
    /// typed in, with all the digits it has but no more.
    fn entry_text(self, value: f32) -> String {
        let typed = match self {
            Scale::Percent(_) => (value as f64 * 100.0) as f32,
            _ => value,
        };
        let exact = format!("{typed}");
        let text = if exact.len() <= 9 {
            exact
        } else {
            format!("{typed:.4}").trim_end_matches('0').trim_end_matches('.').to_owned()
        };
        if text == "-0" { "0".to_owned() } else { text }
    }

    /// What was typed into a field, as a value of this scale; `None` for
    /// something that is no number (the value then stays as it was).
    /// A number is held to the range but not to the slider's steps. Where
    /// the scale has an "off", zero, an empty field and the word for it
    /// all mean that.
    fn parse_entry(self, (min, max): (f32, f32), text: &str, off_words: &[&str]) -> Option<f32> {
        let has_off = matches!(self, Scale::LogOrOff | Scale::Bits);
        let word = text.trim().to_lowercase();
        if has_off && (word.is_empty() || off_words.iter().any(|off| off.to_lowercase() == word)) {
            return Some(0.0);
        }
        let typed = widgets::parse_number(text)?;
        let value = match self {
            Scale::Percent(_) => typed / 100.0,
            _ => typed,
        };
        match self {
            Scale::LogOrOff if value <= 0.0 => Some(0.0),
            Scale::Bits if value <= 0.0 => Some(0.0),
            // Full depth is the same as untouched.
            Scale::Bits if value >= max => Some(0.0),
            _ => Some(value.clamp(min, max)),
        }
    }
}

/// A time worked out from a tempo, to a tenth of a millisecond.
fn tidy_ms(value: f32) -> f32 {
    (value * 10.0).round() / 10.0
}

/// Round to two significant digits, for values set on a logarithmic slider.
fn tidy(value: f32) -> f32 {
    if value <= 0.0 {
        return 0.0;
    }
    let magnitude = 10f32.powf(value.log10().floor());
    (value / magnitude * 10.0).round() / 10.0 * magnitude
}

/// Room for a slider's name, to the left of the slider.
const LABEL_WIDTH: f32 = 172.0;

/// A compressor's curve: how loud it comes out (up) for how loud it goes in
/// (across), from -60 dB to full scale, and beside it the levels going in
/// and coming out, rising from the bottom. What it is taking away right now
/// has a bar of its own, with its number, above (see the effect's window).
fn compressor_plot(ui: &mut Ui, spec: &CompressorSpec, levels: &Readings, accent: Color32, strings: &Strings) {
    const FLOOR_DB: f32 = -60.0;
    /// Width of each level meter, and of the column each stands in with
    /// its caption.
    const LEVEL_WIDTH: f32 = 8.0;
    const LEVEL_COLUMN: f32 = 24.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 210.0), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);
    let plot = Rect::from_min_max(rect.min + vec2(10.0, 10.0), pos2(rect.right() - 14.0 - 2.0 * LEVEL_COLUMN, rect.bottom() - 10.0));
    let x = |db: f32| plot.left() + (db - FLOOR_DB) / -FLOOR_DB * plot.width();
    let y = |db: f32| plot.bottom() - ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0) * plot.height();

    let faint = egui::Stroke::new(1.0, theme::col().border.gamma_multiply(0.6));
    for db in [-48.0, -36.0, -24.0, -12.0] {
        painter.vline(x(db), plot.y_range(), faint);
        painter.hline(plot.x_range(), y(db), faint);
        painter.text(pos2(x(db) + 3.0, plot.bottom() - 2.0), Align2::LEFT_BOTTOM, format!("{db:.0}"), theme::text(9.5), theme::col().text_faint);
    }
    // What goes in comes out: the line the curve departs from.
    painter.line_segment([pos2(x(FLOOR_DB), y(FLOOR_DB)), pos2(x(0.0), y(0.0))], egui::Stroke::new(1.0, theme::col().border));
    // Where the compressor starts working.
    painter.vline(x(spec.threshold_db), plot.y_range(), egui::Stroke::new(1.0, accent.gamma_multiply(0.45)));

    let makeup = spec.total_makeup_db();
    let steps = 96;
    let points: Vec<egui::Pos2> = (0..=steps)
        .map(|step| {
            let input = FLOOR_DB + -FLOOR_DB * step as f32 / steps as f32;
            pos2(x(input), y(input + spec.curve_db(input - spec.threshold_db) + makeup))
        })
        .collect();
    fill_under(&painter, &points, plot.bottom(), accent.gamma_multiply(0.10));
    painter.add(egui::Shape::line(points, egui::Stroke::new(2.0, accent)));

    // Levels in and out, each with its caption under it; the numbers
    // when pointed at.
    for (column, (level, caption, name)) in
        [(levels.input, strings.level_in_short, strings.level_in), (levels.output, strings.level_out_short, strings.level_out)].into_iter().enumerate()
    {
        let centre = plot.right() + 10.0 + LEVEL_COLUMN * (column as f32 + 0.5);
        let bar = Rect::from_min_max(pos2(centre - LEVEL_WIDTH / 2.0, plot.top()), pos2(centre + LEVEL_WIDTH / 2.0, plot.bottom() - 14.0));
        widgets::upright_meter(ui, bar, level);
        painter.text(pos2(centre, plot.bottom()), Align2::CENTER_BOTTOM, caption, theme::text(9.5), theme::col().text_faint);
        let spot = Rect::from_min_max(pos2(centre - LEVEL_COLUMN / 2.0, plot.top()), pos2(centre + LEVEL_COLUMN / 2.0, plot.bottom()));
        ui.interact(spot, ui.scope_id().with(("level", column)), Sense::hover()).on_hover_text(format!("{name}: {}", widgets::level_text(level, strings.db)));
    }
}

/// A frequency without its unit, short: "200", "2k", "6.3k".
fn short_hertz(value: f32) -> String {
    if value >= 1000.0 { format!("{:.1}k", value / 1000.0).replace(".0k", "k") } else { format!("{value:.0}") }
}

/// The bands of a multiband compressor across the spectrum, as ReaXcomp
/// draws them: where they meet (vertical lines, dragged sideways), each
/// band's threshold (a level line across it, dragged up and down), the
/// band `selected` lit, and what each band is turning down right now as a
/// bar hanging from the top on the same decibel scale. A click picks a band.
fn multiband_plot(ui: &mut Ui, spec: &mut MultibandSpec, selected: &mut usize, reductions: &[f32], accent: Color32, strings: &Strings) {
    const FROM_HZ: f32 = 20.0;
    const TO_HZ: f32 = 20_000.0;
    /// The bottom of the scale; thresholds go down to -70 dB.
    const FLOOR_DB: f32 = -72.0;
    let (rect, background) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::click());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);
    let plot = rect.shrink2(vec2(8.0, 8.0));
    let span = (TO_HZ / FROM_HZ).ln();
    let x = |hz: f32| plot.left() + (hz.clamp(FROM_HZ, TO_HZ) / FROM_HZ).ln() / span * plot.width();
    let hz_at = |x: f32| FROM_HZ * (((x - plot.left()) / plot.width()).clamp(0.0, 1.0) * span).exp();
    let y = |db: f32| plot.top() + (db / FLOOR_DB).clamp(0.0, 1.0) * plot.height();
    let db_at = |y: f32| ((y - plot.top()) / plot.height()).clamp(0.0, 1.0) * FLOOR_DB;

    let faint = egui::Stroke::new(1.0, theme::col().border.gamma_multiply(0.55));
    for (hz, label) in [(50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10_000.0, "10k")] {
        painter.vline(x(hz), rect.y_range(), faint);
        painter.text(pos2(x(hz) + 3.0, rect.bottom() - 3.0), Align2::LEFT_BOTTOM, label, theme::text(9.5), theme::col().text_faint);
    }
    for db in [-12.0, -24.0, -36.0, -48.0, -60.0] {
        painter.hline(rect.x_range(), y(db), faint);
        painter.text(pos2(rect.left() + 4.0, y(db) - 1.0), Align2::LEFT_BOTTOM, format!("{db:.0}"), theme::text(9.5), theme::col().text_faint);
    }

    let count = spec.bands.len();
    let edges: Vec<f32> = (0..=count).map(|edge| if edge == 0 { FROM_HZ } else if edge == count { TO_HZ } else { spec.bands[edge - 1].top_hz }).collect();
    for band in 0..count {
        let area = Rect::from_x_y_ranges(x(edges[band])..=x(edges[band + 1]), plot.y_range());
        if band == *selected {
            painter.rect_filled(area, CornerRadius::ZERO, accent.gamma_multiply(0.10));
        }
        let reduction = reductions.get(band).copied().unwrap_or(0.0);
        if reduction > 0.05 {
            let bar = Rect::from_min_max(pos2(area.left() + 3.0, plot.top()), pos2(area.right() - 3.0, y(-reduction)));
            painter.rect_filled(bar, CornerRadius::same(3), theme::col().warning.gamma_multiply(0.45));
        }
        let ink = if band == *selected { theme::col().text } else { theme::col().text_faint };
        painter.text(pos2(area.center().x, plot.top() + 1.0), Align2::CENTER_TOP, (band + 1).to_string(), theme::strong(10.0), ink);
    }
    if background.clicked()
        && let Some(pointer) = background.interact_pointer_pos()
    {
        let hz = hz_at(pointer.x);
        *selected = edges.windows(2).position(|edge| hz < edge[1]).unwrap_or(count - 1);
    }

    let pointer = ui.input(|i| i.pointer.interact_pos());
    // Thresholds first: where one meets a split, the split is on top.
    for band in 0..count {
        let (left, right) = (x(edges[band]), x(edges[band + 1]));
        let level = y(spec.bands[band].threshold_db);
        let hit = Rect::from_min_max(pos2(left + 5.0, level - 5.0), pos2((right - 5.0).max(left + 6.0), level + 5.0));
        let response = ui.interact(hit, ui.scope_id().with(("threshold", band)), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeVertical);
        if response.clicked() || response.drag_started() {
            *selected = band;
        }
        if response.dragged()
            && let Some(pointer) = pointer
        {
            // Half-decibel steps, as on its slider.
            spec.bands[band].threshold_db = ((db_at(pointer.y) * 2.0).round() / 2.0).clamp(-70.0, 0.0);
        }
        let lively = response.hovered() || response.dragged();
        let color = match (spec.bands[band].enabled, band == *selected) {
            (false, _) => theme::col().text_faint.gamma_multiply(0.6),
            (true, true) => accent,
            (true, false) => theme::col().text_dim,
        };
        let level = y(spec.bands[band].threshold_db);
        painter.line_segment([pos2(left + 3.0, level), pos2(right - 3.0, level)], egui::Stroke::new(if lively { 3.0 } else { 2.0 }, color));
        if lively {
            let text = format!("{:.1} {}", spec.bands[band].threshold_db, strings.db);
            painter.text(pos2((left + right) / 2.0, level - 4.0), Align2::CENTER_BOTTOM, text, theme::text(10.5), theme::col().text);
        }
    }
    for split in 0..count - 1 {
        let at = x(spec.bands[split].top_hz);
        let hit = Rect::from_min_max(pos2(at - 4.0, plot.top()), pos2(at + 4.0, plot.bottom()));
        let response = ui.interact(hit, ui.scope_id().with(("split", split)), Sense::drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
        if response.dragged()
            && let Some(pointer) = pointer
        {
            // A split stays clear of its neighbours, as the engine keeps them.
            let low = if split == 0 { 40.0 } else { spec.bands[split - 1].top_hz * 1.25 };
            let high = if split + 2 < count { spec.bands[split + 1].top_hz / 1.25 } else { TO_HZ / 1.25 };
            if low <= high {
                spec.bands[split].top_hz = tidy(hz_at(pointer.x)).clamp(low, high);
            }
        }
        let lively = response.hovered() || response.dragged();
        let at = x(spec.bands[split].top_hz);
        painter.vline(at, plot.y_range(), egui::Stroke::new(if lively { 2.5 } else { 1.2 }, if lively { accent } else { accent.gamma_multiply(0.5) }));
        if lively {
            painter.text(pos2(at + 4.0, plot.top() + 14.0), Align2::LEFT_TOP, hertz(spec.bands[split].top_hz, strings), theme::text(10.5), theme::col().text);
        }
    }
}

/// A row with a name at the left, like a slider's, and a few choices in
/// the rest of it. Returns the newly chosen one.
pub(super) fn choice_param(ui: &mut Ui, label: &str, hint: &str, labels: &[&str], selected: usize) -> Option<usize> {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let (label_width, _, _) = row_columns(row);
    let name = Rect::from_min_size(row.left_top(), vec2(label_width - 10.0, row.height()));
    let galley = widgets::elided(ui, label, theme::text(13.0), theme::col().text, name.width());
    ui.painter().galley(pos2(row.left(), row.center().y - galley.size().y / 2.0), galley, theme::col().text);
    if !hint.is_empty() {
        ui.interact(name, ui.scope_id().with(("choice-name", label)), Sense::hover()).on_hover_text(hint);
    }
    let choices = Rect::from_min_max(pos2(row.left() + label_width, row.top()), row.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(choices), |ui| widgets::segmented(ui, labels, selected)).inner
}

/// The choice of whose level a gate or compressor follows: its own line's,
/// or another source's.
/// What a gate or compressor does when it follows another source, for the
/// line under the choice that says it in words.
#[derive(Clone, Copy)]
enum KeyUse {
    Compressor,
    Gate { inverted: bool },
}

/// The source whose sound a chain works on, if it is one source: a line
/// from a source (or from a block fed by one), a block, or a source itself.
/// An output mixes several and has none.
fn own_source(core: &Core, owner: Id) -> Option<Id> {
    let config = &core.config;
    let of_block = |id: Id| config.blocks.iter().find(|block| block.id == id).and_then(|block| block.source);
    if config.sources.iter().any(|source| source.id == owner) {
        return Some(owner);
    }
    if let Some(link) = config.links.iter().find(|link| link.id == owner) {
        return of_block(link.source).or(Some(link.source));
    }
    of_block(owner)
}

/// The choice of what a gate or compressor reacts to: the sound of its own
/// line, or how loud another source is (music stepping back while the
/// microphone speaks). The line's own source is not offered: following it
/// would be the same as following the line.
fn key_row(ui: &mut Ui, core: &Core, strings: &Strings, key: &mut Option<Id>, owner: Id, usage: KeyUse) {
    let own = own_source(core, owner);
    // A source that has been removed since, or the line's own, is no source to follow.
    if key.is_some_and(|id| Some(id) == own || !core.config.sources.iter().any(|source| source.id == id)) {
        *key = None;
    }
    let others: Vec<&crate::config::Source> = core.config.sources.iter().filter(|source| Some(source.id) != own).collect();
    if others.is_empty() {
        // Nothing else to react to: the choice would be empty talk.
        return;
    }
    ui.add_space(4.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.p_key, theme::text(12.0), theme::col().text_dim);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if widgets::choice_chip(ui, strings.key_own, key.is_none()).on_hover_text(strings.p_key_hint).clicked() {
            *key = None;
        }
        for source in &others {
            if widgets::choice_chip(ui, &source.name, *key == Some(source.id)).on_hover_text(strings.p_key_hint).clicked() {
                *key = Some(source.id);
            }
        }
    });
    // What will happen, in words.
    let line = core.name_of(owner);
    let said = match *key {
        None => strings.key_says_own.to_owned(),
        Some(source) => {
            let source = core.config.sources.iter().find(|s| s.id == source).map(|s| s.name.clone()).unwrap_or_default();
            let template = match usage {
                KeyUse::Compressor => strings.key_says_compressor,
                KeyUse::Gate { inverted: false } => strings.key_says_gate,
                KeyUse::Gate { inverted: true } => strings.key_says_duck,
            };
            template.replace("{line}", &line).replace("{source}", &source)
        }
    };
    ui.add(egui::Label::new(egui::RichText::new(said).font(theme::text(11.5)).color(theme::col().text_dim)).wrap());
}

/// A live spectrum as the window shows it: each band's level in dB, falling
/// back slowly after a peak so that the eye can follow it.
pub(super) type Spectrum = [f32; SPECTRUM_BANDS];

/// The bottom of a live spectrum, dB: quieter bands are drawn as this.
const SPECTRUM_FLOOR_DB: f32 = -120.0;
/// How fast a band of the live spectrum falls back after a peak, dB a second.
const SPECTRUM_FALL_DB: f32 = 30.0;

/// The live spectrum of the effect in slot `slot_id` (at position `index`)
/// of the chain of `id`, smoothed for drawing, or `None` before the first
/// one arrives. Asking for it is what keeps the effect measuring: a window
/// that stops asking (closed) costs nothing half a second later.
pub(super) fn live_spectrum(ui: &Ui, core: &Core, id: Id, slot_id: u64, index: usize) -> Option<Spectrum> {
    core.watch_spectrum(id, slot_id);
    let key = egui::Id::unique("linemix-live-spectrum").with((id, slot_id));
    let mut shown: Option<Spectrum> = ui.data(|data| data.get_temp(key));
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    if let Some(shown) = &mut shown {
        for value in shown.iter_mut() {
            *value = (*value - SPECTRUM_FALL_DB * dt).max(SPECTRUM_FLOOR_DB);
        }
    }
    let mut raw = [0.0f32; SPECTRUM_BANDS];
    let fresh = core.read_spectrum(id, index, &mut raw);
    if fresh {
        let fresh = raw.map(|amplitude| (20.0 * amplitude.max(1e-9).log10()).max(SPECTRUM_FLOOR_DB));
        shown = Some(match shown {
            Some(old) => std::array::from_fn(|band| fresh[band].max(old[band])),
            None => fresh,
        });
    }
    if let Some(shown) = shown {
        ui.data_mut(|data| data.insert_temp(key, shown));
    }
    // It moves by itself while sound passes: keep drawing then, and look
    // in now and again while nothing does.
    let focused = ui.input(|i| i.focused);
    let every = match (fresh, focused) {
        (true, true) => 16,
        (true, false) => 33,
        (false, _) => 100,
    };
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(every));
    shown
}

/// Draw a live spectrum faintly into `rect`: across by `x` of a frequency,
/// up by `y` of a level in dB.
pub(super) fn draw_spectrum(painter: &egui::Painter, spectrum: &Spectrum, bottom: f32, x: impl Fn(f32) -> f32, y: impl Fn(f32) -> f32) {
    let points: Vec<egui::Pos2> = spectrum.iter().enumerate().map(|(band, db)| pos2(x(spectrum_band_hz(band)), y(*db).min(bottom))).collect();
    let ink = theme::col().text_dim;
    fill_under(painter, &points, bottom, ink.gamma_multiply(0.10));
    painter.add(egui::Shape::line(points, egui::Stroke::new(1.0, ink.gamma_multiply(0.45))));
}

/// Where the handles that reshape a noise print sit: an octave apart.
const PRINT_HANDLES_HZ: [f32; 10] = [31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];

/// How much a handle of the print at `handle` (index into
/// [`PRINT_HANDLES_HZ`]) moves the print at `hz`: all of it at the handle,
/// nothing at the next ones, in between along the octave. Below the first
/// and above the last the end handles move everything, so that the shares
/// of all handles always add up to one.
fn print_handle_share(handle: usize, hz: f32) -> f32 {
    let at = PRINT_HANDLES_HZ[handle];
    let octaves = (hz.max(1.0) / at).log2();
    let last = PRINT_HANDLES_HZ.len() - 1;
    if (handle == 0 && octaves <= 0.0) || (handle == last && octaves >= 0.0) {
        return 1.0;
    }
    (1.0 - octaves.abs()).max(0.0)
}

/// Raise (or with a negative `db`, lower) a noise print around handle
/// `handle`, smoothly.
fn reshape_print(print: &mut [f32], handle: usize, db: f32) {
    for (point, value) in print.iter_mut().enumerate() {
        // The first point is 0 Hz; it goes with the lowest frequencies.
        let hz = (point as f32 * PRINT_STEP_HZ).max(PRINT_STEP_HZ / 2.0);
        *value += db * print_handle_share(handle, hz);
    }
}

/// A section of the Equaliser+ by name.
fn section_name(mode: SpectralMode, strings: &Strings) -> &'static str {
    match mode {
        SpectralMode::Eq => strings.mode_eq,
        SpectralMode::Gate => strings.mode_gate,
        SpectralMode::Compressor => strings.mode_compressor,
        SpectralMode::Subtract => strings.mode_subtract,
    }
}

/// The Equaliser+'s sections as a line of cards in the order they work,
/// joined by arrows: a click shows a section below, its switch turns it on
/// or off, and dragging a card along the line moves it in the order.
fn section_chain(ui: &mut Ui, spec: &mut SpectralSpec, accent: Color32, strings: &Strings) {
    const GAP: f32 = 18.0;
    const HEIGHT: f32 = 50.0;
    let width = ui.available_width();
    let (row, _) = ui.allocate_exact_size(vec2(width, HEIGHT), Sense::hover());
    let card_width = (row.width() - GAP * 3.0) / 4.0;
    let card = |place: usize| Rect::from_min_size(pos2(row.left() + place as f32 * (card_width + GAP), row.top()), vec2(card_width, HEIGHT));
    let colors = theme::col();
    let mut show = None;
    let mut flip = None;
    let mut move_to = None;
    for (place, mode) in spec.order.into_iter().enumerate() {
        let rect = card(place);
        let on = spec.section(mode).on;
        let shown = mode == spec.view;
        let id = ui.scope_id().with(("section-card", mode.index()));
        let response = ui.interact(rect, id, Sense::click_and_drag()).on_hover_cursor(CursorIcon::Grab).on_hover_text(strings.spectral_chain_tip);
        let switch_rect = Rect::from_min_size(rect.left_top() + vec2(8.0, 7.0), vec2(30.0, 17.0));
        let switch = ui.interact(switch_rect, id.with("switch"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let fill = if response.hovered() || response.dragged() { colors.raised_hover } else { colors.raised };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        if shown {
            ui.painter().rect_stroke(rect, CornerRadius::same(8), egui::Stroke::new(1.5, accent), egui::StrokeKind::Inside);
        }
        let progress = ui.ctx().animate_bool_with_time(id.with("on"), on, 0.12);
        widgets::paint_switch(ui.painter(), switch_rect, progress);
        let ink = if on { colors.text } else { colors.text_faint };
        let galley = widgets::elided(ui, section_name(mode, strings), theme::text(12.0), ink, rect.width() - 12.0);
        ui.painter().galley(pos2(rect.left() + 8.0, rect.bottom() - 8.0 - galley.size().y), galley, ink);
        if place > 0 {
            let x = rect.left() - GAP / 2.0;
            ui.painter().text(pos2(x, rect.center().y), Align2::CENTER_CENTER, "→", theme::text(13.0), colors.text_faint);
        }
        if switch.clicked() {
            flip = Some(mode);
        } else if response.clicked() || response.drag_started() {
            show = Some(mode);
        }
        if response.dragged()
            && let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
        {
            let wanted = (((pointer.x - row.left()) / (card_width + GAP)).floor().max(0.0) as usize).min(3);
            if wanted != place {
                move_to = Some((place, wanted));
            }
        }
    }
    if let Some(mode) = show {
        spec.view = mode;
    }
    if let Some(mode) = flip {
        let section = spec.section_mut(mode);
        section.on = !section.on;
        spec.view = mode;
    }
    if let Some((from, to)) = move_to {
        let mode = spec.order[from];
        let mut order: Vec<SpectralMode> = spec.order.iter().copied().filter(|other| *other != mode).collect();
        order.insert(to, mode);
        spec.order.copy_from_slice(&order);
    }
}

/// The drawn curve of a spectral effect, with its points to drag, the live
/// spectrum behind it and, when subtracting, the noise print to reshape.
/// Returns the point picked (clicked or dragged last), whose numbers are
/// shown under the curve to set exactly.
fn curve_plot(ui: &mut Ui, spec: &mut SpectralSpec, accent: Color32, spectrum: Option<&Spectrum>) -> Option<usize> {
    const HANDLE: f32 = 6.0;
    let mode = spec.view;
    let (low, high) = mode.range_db();
    let (rect, background) = ui.allocate_exact_size(vec2(ui.available_width(), 184.0), Sense::click());
    let plot = rect.shrink2(vec2(HANDLE + 4.0, HANDLE + 4.0));
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);
    let span = (CURVE_TO_HZ / CURVE_FROM_HZ).ln();
    let x = |hz: f32| plot.left() + (hz / CURVE_FROM_HZ).ln() / span * plot.width();
    let hz_at = |x: f32| (CURVE_FROM_HZ * (((x - plot.left()) / plot.width()).clamp(0.0, 1.0) * span).exp()).clamp(CURVE_FROM_HZ, CURVE_TO_HZ);
    let y = |db: f32| plot.bottom() - (db - low) / (high - low) * plot.height();
    let db_at = |y: f32| (low + (plot.bottom() - y) / plot.height() * (high - low)).clamp(low, high);

    let faint = egui::Stroke::new(1.0, theme::col().border.gamma_multiply(0.55));
    for (hz, label) in [(50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10_000.0, "10k"), (20_000.0, "20k")] {
        painter.vline(x(hz), rect.y_range(), faint);
        painter.text(pos2(x(hz) + 3.0, rect.bottom() - 3.0), Align2::LEFT_BOTTOM, label, theme::text(9.5), theme::col().text_faint);
    }
    let step = if matches!(mode, SpectralMode::Eq | SpectralMode::Subtract) { 12.0 } else { 20.0 };
    let mut line = (low / step).ceil() * step;
    while line < high {
        let strong = matches!(mode, SpectralMode::Eq | SpectralMode::Subtract) && line == 0.0;
        painter.hline(rect.x_range(), y(line), if strong { egui::Stroke::new(1.0, theme::col().border) } else { faint });
        painter.text(pos2(rect.left() + 4.0, y(line) - 1.0), Align2::LEFT_BOTTOM, format!("{line:+.0}"), theme::text(9.5), theme::col().text_faint);
        line += step;
    }

    // What is coming through right now. A threshold is a level like the
    // spectrum's, so they share the scale; a gain or an amount is not, and
    // the spectrum gets the whole height for 100 dB below full scale.
    if let Some(spectrum) = spectrum {
        if matches!(mode, SpectralMode::Gate | SpectralMode::Compressor) {
            draw_spectrum(&painter, spectrum, plot.bottom(), x, y);
        } else {
            draw_spectrum(&painter, spectrum, plot.bottom(), x, |db| plot.bottom() - (db + 100.0) / 100.0 * plot.height());
        }
    }

    // The noise print, on a scale of its own, with handles that raise or
    // lower it around them. The scale holds still while a handle is held,
    // so that the handle stays under the pointer.
    let mut over_print = false;
    if mode == SpectralMode::Subtract && spec.has_print() {
        let handle_id = |handle: usize| ui.scope_id().with(("print-handle", handle));
        let held = ui.ctx().dragged_id().is_some_and(|dragged| (0..PRINT_HANDLES_HZ.len()).any(|handle| handle_id(handle) == dragged));
        let scale_id = ui.scope_id().with("print-scale");
        let stored: Option<(f32, f32)> = ui.data(|data| data.get_temp(scale_id));
        let (top, bottom) = match stored.filter(|_| held) {
            Some(scale) => scale,
            None => {
                let shown = &spec.print[1..(20_000.0 / PRINT_STEP_HZ) as usize];
                let top = shown.iter().copied().fold(f32::MIN, f32::max) + 6.0;
                let bottom = (shown.iter().copied().fold(f32::MAX, f32::min) - 6.0).min(top - 40.0);
                ui.data_mut(|data| data.insert_temp(scale_id, (top, bottom)));
                (top, bottom)
            }
        };
        let print_y = |db: f32| plot.bottom() - ((db - bottom) / (top - bottom)).clamp(0.0, 1.0) * plot.height();
        let print_db_at = |y: f32| bottom + (plot.bottom() - y) / plot.height() * (top - bottom);
        let ink = theme::col().text_dim;
        let steps = 200;
        let line: Vec<egui::Pos2> = (0..=steps)
            .map(|step| {
                let at = plot.left() + plot.width() * step as f32 / steps as f32;
                pos2(at, print_y(spec.print_db(hz_at(at)).unwrap_or(bottom)))
            })
            .collect();
        painter.add(egui::Shape::line(line, egui::Stroke::new(1.5, ink)));
        let pointer = ui.input(|i| i.pointer.interact_pos());
        for (handle, hz) in PRINT_HANDLES_HZ.into_iter().enumerate() {
            let Some(level) = spec.print_db(hz) else { continue };
            let centre = pos2(x(hz), print_y(level));
            let hit = Rect::from_center_size(centre, vec2(14.0, 14.0));
            let response = ui.interact(hit, handle_id(handle), Sense::drag()).on_hover_cursor(CursorIcon::ResizeVertical);
            over_print |= response.hovered() || response.dragged();
            if response.dragged()
                && let Some(pointer) = pointer
            {
                let wanted = (print_db_at(pointer.y) * 2.0).round() / 2.0;
                reshape_print(&mut spec.print, handle, wanted - level);
            }
            let lively = response.hovered() || response.dragged();
            let size = if lively { 9.0 } else { 7.0 };
            painter.rect_filled(Rect::from_center_size(centre, vec2(size, size)), CornerRadius::same(2), if lively { theme::col().text } else { ink });
        }
    }

    // The curve as the effect will use it.
    let steps = 200;
    let curve: Vec<egui::Pos2> = (0..=steps)
        .map(|step| {
            let at = plot.left() + plot.width() * step as f32 / steps as f32;
            pos2(at, y(spec.curve_db(mode, hz_at(at))))
        })
        .collect();
    // A gain or an amount is shown against its 0 dB line; a threshold
    // shades what lies under it.
    let base = if matches!(mode, SpectralMode::Eq | SpectralMode::Subtract) { y(0.0) } else { plot.bottom() };
    fill_under(&painter, &curve, base, accent.gamma_multiply(0.12));
    painter.add(egui::Shape::line(curve, egui::Stroke::new(2.0, accent)));

    let points = &mut spec.section_mut(mode).points;
    let pointer = ui.input(|i| i.pointer.interact_pos());
    let mut hovered_any = over_print;
    let mut removed = None;
    let picked_id = ui.scope_id().with("curve-picked");
    let mut picked: Option<usize> = ui.data(|data| data.get_temp(picked_id)).filter(|index| *index < points.len());
    for index in 0..points.len() {
        let point = points[index];
        let center = pos2(x(point.hz), y(point.db));
        let hit = Rect::from_center_size(center, vec2(2.0 * HANDLE + 6.0, 2.0 * HANDLE + 6.0));
        let response = ui.interact(hit, ui.scope_id().with(("curve", index)), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Grab);
        hovered_any |= response.hovered();
        if response.clicked() || response.drag_started() {
            picked = Some(index);
        }
        if response.dragged()
            && let Some(pointer) = pointer
        {
            // A point never passes its neighbours, so each keeps its place in the line.
            let after = if index > 0 { points[index - 1].hz * 1.01 } else { CURVE_FROM_HZ };
            let before = if index + 1 < points.len() { points[index + 1].hz / 1.01 } else { CURVE_TO_HZ };
            if after <= before {
                points[index].hz = hz_at(pointer.x).clamp(after, before);
            }
            // Half-decibel steps make round values easy to hit.
            points[index].db = (db_at(pointer.y) * 2.0).round() / 2.0;
        }
        if response.secondary_clicked() && points.len() > 1 {
            removed = Some(index);
        }
        let lively = response.hovered() || response.dragged() || picked == Some(index);
        painter.circle(center, if lively { HANDLE + 1.0 } else { HANDLE }, accent, egui::Stroke::new(1.5, if lively { theme::col().text } else { theme::col().background }));
        if lively {
            let label = format!("{}  {:+.1}", if point.hz >= 1000.0 { format!("{:.1}k", point.hz / 1000.0) } else { format!("{:.0}", point.hz) }, point.db);
            let above = center.y - rect.top() > 26.0;
            let at = if above { center - vec2(0.0, HANDLE + 5.0) } else { center + vec2(0.0, HANDLE + 5.0) };
            painter.text(at, if above { Align2::CENTER_BOTTOM } else { Align2::CENTER_TOP }, label, theme::text(10.5), theme::col().text);
        }
    }
    if let Some(index) = removed {
        points.remove(index);
        picked = match picked {
            Some(at) if at == index => None,
            Some(at) if at > index => Some(at - 1),
            other => other,
        };
    }
    if background.double_clicked()
        && !hovered_any
        && points.len() < MAX_CURVE_POINTS
        && let Some(pointer) = pointer
    {
        let hz = hz_at(pointer.x);
        let at = points.iter().position(|point| point.hz > hz).unwrap_or(points.len());
        points.insert(at, CurvePoint { hz, db: (db_at(pointer.y) * 2.0).round() / 2.0 });
        picked = Some(at);
    }
    ui.data_mut(|data| match picked {
        Some(index) => {
            data.insert_temp(picked_id, index);
        }
        None => data.remove::<usize>(picked_id),
    });
    picked
}

/// The point `index` of a spectral curve, in numbers: where it is and how
/// high, each to drag or to type. A point stays between its neighbours.
fn curve_point_rows(ui: &mut Ui, spec: &mut SpectralSpec, index: usize, accent: Color32, strings: &Strings) {
    let mode = spec.view;
    let points = &mut spec.section_mut(mode).points;
    let Some(point) = points.get(index).copied() else { return };
    let lowest = if index > 0 { points[index - 1].hz * 1.01 } else { CURVE_FROM_HZ };
    let highest = if index + 1 < points.len() { points[index + 1].hz / 1.01 } else { CURVE_TO_HZ };
    let mut hz = point.hz;
    if lowest < highest {
        let text = hertz(hz, strings);
        if param(ui, accent, strings.band_freq, &mut hz, point.hz, (lowest, highest), Scale::Log, &text) {
            points[index].hz = hz.clamp(lowest, highest);
        }
    }
    let (low, high) = mode.range_db();
    let name = match mode {
        SpectralMode::Eq => strings.band_gain,
        SpectralMode::Gate | SpectralMode::Compressor => strings.p_threshold,
        SpectralMode::Subtract => strings.p_amount,
    };
    let mut level = point.db;
    let text = format!("{level:+.1} {}", strings.db);
    let default = 0.0f32.clamp(low, high);
    if param(ui, accent, name, &mut level, default, (low, high), Scale::Linear(0.5), &text) {
        points[index].db = level;
    }
}

/// A level bar laid out like a row of sliders: what a gate's detector
/// hears, from -90 dB to full scale, with the threshold that opens it and,
/// fainter, the one that closes it.
fn gate_level_row(ui: &mut Ui, level: f32, spec: &GateSpec, accent: Color32, strings: &Strings) {
    const FLOOR_DB: f32 = -90.0;
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let (_, columns, value_box) = row_columns(bar);
    ui.painter().text(bar.left_center(), Align2::LEFT_CENTER, strings.gate_level, theme::text(12.0), theme::col().text_dim);
    let track = Rect::from_min_max(pos2(columns.left(), bar.center().y - 4.0), pos2(columns.right(), bar.center().y + 4.0));
    ui.painter().rect_filled(track, CornerRadius::same(3), theme::col().track);
    let x = |db: f32| track.left() + ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0) * track.width();
    let db = 20.0 * level.max(1e-9).log10();
    if db > FLOOR_DB {
        let open = db >= spec.threshold_db;
        let fill = Rect::from_min_max(track.min, pos2(x(db), track.bottom()));
        ui.painter().rect_filled(fill, CornerRadius::same(3), if open { accent } else { theme::col().text_faint });
    }
    let closes = spec.threshold_db - spec.hysteresis_db;
    if spec.hysteresis_db > 0.0 {
        ui.painter().vline(x(closes), bar.y_range(), egui::Stroke::new(1.5, theme::col().text_faint));
    }
    ui.painter().vline(x(spec.threshold_db), bar.y_range(), egui::Stroke::new(2.0, theme::col().text));
    let text = widgets::level_text(level, strings.db);
    ui.painter().text(pos2(value_box.right() - 8.0, bar.center().y), Align2::RIGHT_CENTER, text, theme::text(12.0), theme::col().text_dim);
    ui.interact(bar, ui.scope_id().with("gate-level"), Sense::hover()).on_hover_text(strings.gate_level_hint);
}

/// A noise print as a curve: how loud the noise is at each frequency.
fn print_plot(ui: &mut Ui, print: &[f32], color: Color32) {
    use linemix_engine::fx::PRINT_STEP_HZ;
    const FROM_HZ: f32 = 50.0;
    const TO_HZ: f32 = 20_000.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(8), theme::col().background);
    let plot = rect.shrink2(vec2(8.0, 8.0));
    // Points from 50 Hz up; the scale is whatever this print spans.
    let shown = &print[1..];
    let top = shown.iter().copied().fold(f32::MIN, f32::max) + 3.0;
    let bottom = (shown.iter().copied().fold(f32::MAX, f32::min) - 3.0).min(top - 20.0);
    let x = |hz: f32| plot.left() + (hz / FROM_HZ).ln() / (TO_HZ / FROM_HZ).ln() * plot.width();
    let y = |db: f32| plot.bottom() - ((db - bottom) / (top - bottom)).clamp(0.0, 1.0) * plot.height();
    let faint = egui::Stroke::new(1.0, theme::col().border.gamma_multiply(0.6));
    for (hz, label) in [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
        painter.vline(x(hz), plot.y_range(), faint);
        painter.text(pos2(x(hz) + 3.0, plot.bottom()), Align2::LEFT_BOTTOM, label, theme::text(9.5), theme::col().text_faint);
    }
    let points: Vec<egui::Pos2> = shown
        .iter()
        .enumerate()
        .map(|(index, db)| ((index + 1) as f32 * PRINT_STEP_HZ, *db))
        .take_while(|(hz, _)| *hz <= TO_HZ)
        .map(|(hz, db)| pos2(x(hz), y(db)))
        .collect();
    // Towards the top the points crowd together; one per pixel is all that shows.
    let mut drawn: Vec<egui::Pos2> = Vec::with_capacity(points.len());
    for point in points {
        match drawn.last_mut() {
            Some(last) if point.x - last.x < 1.0 => last.y = last.y.min(point.y),
            _ => drawn.push(point),
        }
    }
    fill_under(&painter, &drawn, plot.bottom(), color.gamma_multiply(0.12));
    painter.add(egui::Shape::line(drawn, egui::Stroke::new(1.5, color)));
}

/// Tint the area between a curve and a level below it, as one seamless shape.
fn fill_under(painter: &egui::Painter, curve: &[egui::Pos2], bottom: f32, color: Color32) {
    let mut mesh = egui::Mesh::default();
    for (index, point) in curve.iter().enumerate() {
        mesh.colored_vertex(*point, color);
        mesh.colored_vertex(pos2(point.x, bottom), color);
        if index > 0 {
            let at = index as u32 * 2;
            mesh.add_triangle(at - 2, at - 1, at);
            mesh.add_triangle(at - 1, at, at + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Width of the box that shows a row's value, and takes typed numbers.
const FIELD_WIDTH: f32 = 84.0;
const FIELD_HEIGHT: f32 = 22.0;
/// Height of a row of a slider, whatever it is for.
const ROW_HEIGHT: f32 = 28.0;

/// The three columns of a row: the room for the name, the slider and the
/// box with the value. Shared by every kind of row so that they line up.
pub(super) fn row_columns(row: Rect) -> (f32, Rect, Rect) {
    let label_width = (row.width() * 0.4).clamp(116.0, LABEL_WIDTH);
    let field = Rect::from_min_size(pos2(row.right() - FIELD_WIDTH, row.center().y - FIELD_HEIGHT / 2.0), vec2(FIELD_WIDTH, FIELD_HEIGHT));
    let slider = Rect::from_min_max(pos2(row.left() + label_width, row.top() + 4.0), pos2(field.left() - 10.0, row.bottom() - 4.0));
    (label_width, slider, field)
}

/// What a double-click puts a setting back to: its default, kept within the
/// range. A default that is not a number (a script's slider can say anything)
/// is no target; the low end of the range stands in.
fn reset_target(default: f32, (min, max): (f32, f32)) -> f32 {
    if default.is_finite() { default.clamp(min, max) } else { min }
}

/// One labelled slider with the value in a box beside it, which can be
/// clicked and typed into. `default` is what a double-click on the slider
/// puts back, and where its notch is. Returns true when the value changed.
// Every row says all of this at its call site; a struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub(super) fn param(ui: &mut Ui, accent: Color32, label: &str, value: &mut f32, default: f32, range: (f32, f32), scale: Scale, text: &str) -> bool {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::hover());
    let (label_width, slider, field) = row_columns(row);
    let name = Rect::from_min_size(row.left_top(), vec2(label_width - 10.0, row.height()));
    param_at(ui, ParamPlace { row, name, slider, field }, accent, label, value, default, range, scale, text)
}

/// Where the parts of one labelled slider stand.
pub(super) struct ParamPlace {
    /// All of it: the arrow keys work while the pointer is here.
    pub(super) row: Rect,
    pub(super) name: Rect,
    pub(super) slider: Rect,
    pub(super) field: Rect,
}

/// The same, name above the slider, for a narrow column.
#[allow(clippy::too_many_arguments)]
pub(super) fn param_tall(ui: &mut Ui, accent: Color32, label: &str, value: &mut f32, default: f32, range: (f32, f32), scale: Scale, text: &str) -> bool {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD_HEIGHT + 24.0), Sense::hover());
    let top = Rect::from_min_size(row.min, vec2(row.width(), FIELD_HEIGHT));
    let field = Rect::from_min_max(pos2(top.right() - FIELD_WIDTH, top.top()), top.max);
    let name = Rect::from_min_max(top.min, pos2(field.left() - 10.0, top.bottom()));
    let slider = Rect::from_min_max(pos2(row.left(), top.bottom() + 2.0), row.max);
    param_at(ui, ParamPlace { row, name, slider, field }, accent, label, value, default, range, scale, text)
}

/// A labelled slider with its parts where `place` says.
#[allow(clippy::too_many_arguments)]
pub(super) fn param_at(ui: &mut Ui, place: ParamPlace, accent: Color32, label: &str, value: &mut f32, default: f32, range: (f32, f32), scale: Scale, text: &str) -> bool {
    let ParamPlace { row, name, slider, field } = place;
    let id = ui.scope_id().with(("param", label));
    let default = reset_target(default, range);
    let mut changed = false;

    // A name too long for its room gives way, and says so when pointed at.
    let galley = widgets::elided(ui, label, theme::text(13.0), theme::col().text, name.width());
    let shortened = galley.size().x < ui.painter().layout_no_wrap(label.to_owned(), theme::text(13.0), theme::col().text).size().x - 0.5;
    ui.painter().galley(pos2(name.left(), name.center().y - galley.size().y / 2.0), galley, theme::col().text);
    if shortened {
        ui.interact(name, id.with("name"), Sense::hover()).on_hover_text(label);
    }

    // Typed in: the number as it was written, held to the range.
    let typed = widgets::value_field(ui, field, id.with("field"), text, &scale.entry_text(*value), accent);
    if let Some(typed) = typed.filter(|typed| *typed != scale.entry_text(*value)) {
        let off_words = crate::i18n::off_words();
        if let Some(new) = scale.parse_entry(range, &typed, &off_words)
            && new != *value
        {
            *value = new;
            changed = true;
        }
    }

    // Dragged (with Shift, finely), or put back.
    let fine = ui.input(|i| i.modifiers.shift);
    let mut t = scale.position(range, *value);
    match widgets::precise_slider(ui, slider, id, &mut t, scale.position(range, default), accent, "") {
        Some(widgets::SliderEdit::Moved) => {
            let new = scale.value_at_fine(range, t, fine);
            if new != *value {
                *value = new;
                changed = true;
            }
        }
        Some(widgets::SliderEdit::Reset) if default != *value => {
            *value = default;
            changed = true;
        }
        Some(widgets::SliderEdit::Reset) => {}
        None => {}
    }

    // The arrow keys, for the row the pointer is over; not while a number is
    // being typed, and never the wheel, which scrolls the window.
    if ui.is_enabled() && ui.rect_contains_pointer(row) && !ui.ctx().egui_wants_keyboard_input() {
        for (key, direction) in [(egui::Key::ArrowLeft, -1.0), (egui::Key::ArrowRight, 1.0)] {
            let fine = if ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, key)) {
                Some(true)
            } else if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, key)) {
                Some(false)
            } else {
                None
            };
            if let Some(fine) = fine {
                let new = scale.nudged(range, *value, direction, fine);
                if new != *value {
                    *value = new;
                    changed = true;
                }
            }
        }
    }
    changed
}

/// An on/off switch drawn at a given place. Returns true when flipped.
pub(super) fn switch_at(ui: &Ui, rect: Rect, id: egui::Id, value: &mut bool) -> bool {
    let response = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let flipped = response.clicked();
    if flipped {
        *value = !*value;
    }
    let progress = ui.ctx().animate_bool_with_time(id, *value, 0.12);
    widgets::paint_switch(ui.painter(), rect, progress);
    flipped
}

fn milliseconds(value: f32, strings: &Strings) -> String {
    if value < 10.0 { format!("{value:.1} {}", strings.ms) } else { format!("{value:.0} {}", strings.ms) }
}

pub(super) fn hertz(value: f32, strings: &Strings) -> String {
    if value >= 1000.0 {
        format!("{} {}", format!("{:.1}k", value / 1000.0).replace(".0k", "k"), strings.hz)
    } else {
        format!("{value:.0} {}", strings.hz)
    }
}

/// A compressor that only listens to the sibilant range is a de-esser, and
/// is called one.
fn is_deesser(spec: &CompressorSpec) -> bool {
    spec.detector_hp_hz >= 2000.0
}

pub(super) fn effect_name(effect: &Effect, strings: &Strings) -> &'static str {
    match effect {
        Effect::Soundboard(_) => strings.fx_soundboard,
        Effect::Eq(_) => strings.eq,
        Effect::Gate(_) => strings.fx_gate,
        Effect::Compressor(spec) if is_deesser(spec) => strings.fx_deesser,
        Effect::Compressor(_) => strings.fx_compressor,
        Effect::Multiband(_) => strings.fx_multiband,
        Effect::Leveller(_) => strings.fx_leveller,
        Effect::Echo(_) => strings.fx_echo,
        Effect::Delay(_) => strings.fx_delay,
        Effect::Limiter(_) => strings.fx_limiter,
        Effect::Meter(_) => strings.fx_meter,
        Effect::Denoise(_) => strings.fx_denoise,
        Effect::Declick(_) => strings.fx_declick,
        Effect::Pitch(_) => strings.fx_pitch,
        Effect::Voice(_) => strings.fx_voice,
        Effect::VoiceSynth(_) => strings.fx_voice_synth,
        Effect::Strip(_) => strings.fx_strip,
        Effect::Tape(_) => strings.fx_tape,
        Effect::Amp(_) => strings.fx_amp,
        Effect::Modulation(_) => strings.fx_modulation,
        Effect::Reverb(_) => strings.fx_reverb,
        Effect::Stereo(_) => strings.fx_stereo,
        Effect::Spectral(_) => strings.fx_spectral,
        Effect::Convolve(_) => strings.fx_convolve,
        Effect::Script(_) => strings.fx_script,
        Effect::Plugin(_) => strings.fx_plugin,
    }
}

/// Why a JS effect cannot be run, in the user's language where the reason
/// is one of the usual ones.
fn script_reason(reason: &str, strings: &Strings) -> String {
    if reason.contains("midi") {
        strings.script_reason_midi.to_owned()
    } else if reason.contains("data files") {
        strings.script_reason_files.to_owned()
    } else if reason.contains("no code that works on sound") {
        strings.script_reason_silent.to_owned()
    } else {
        reason.to_owned()
    }
}

/// The name an effect brings along itself: a plugin's, a JS effect's.
pub(super) fn own_name(effect: &Effect) -> Option<String> {
    match effect {
        Effect::Plugin(spec) => Some(plugin_name(spec)),
        Effect::Script(spec) => Some(match script_info(&spec.path) {
            Ok(info) if !info.name.is_empty() => info.name.clone(),
            _ => std::path::Path::new(&spec.path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        }),
        _ => None,
    }
}

/// The question before a plugin from a file is run: the file it would run,
/// in full, and the two answers. A plugin on a network path cannot be
/// allowed at all. Returns the answer once given.
fn allow_plugin_card(ui: &mut Ui, path: &str, strings: &Strings) -> Option<bool> {
    let c = theme::col();
    let local = crate::share::is_local_path(path);
    let mut answer = None;
    egui::Frame::new()
        .fill(c.raised)
        .stroke(egui::Stroke::new(1.0, c.warning))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(strings.plugin_allow_title).font(theme::strong(13.5)));
            ui.add(egui::Label::new(egui::RichText::new(strings.plugin_allow_about).font(theme::text(12.0)).color(c.text_dim)).wrap());
            ui.add_space(4.0);
            ui.add(egui::Label::new(egui::RichText::new(path).font(theme::text(12.0)).color(c.text)).wrap());
            ui.add_space(6.0);
            if !local {
                ui.add(egui::Label::new(egui::RichText::new(strings.plugin_allow_network).font(theme::text(12.0)).color(c.danger)).wrap());
            }
            ui.horizontal(|ui| {
                if local && widgets::button(ui, strings.plugin_allow, ButtonKind::Primary).clicked() {
                    answer = Some(true);
                }
                if widgets::button(ui, strings.cancel, ButtonKind::Normal).clicked() {
                    answer = Some(false);
                }
            });
        });
    answer
}

/// What a plugin calls itself, once it has loaded and said so.
fn plugin_name(spec: &PluginSpec) -> String {
    match plugin::status(spec.instance) {
        Some(PluginStatus::Ready { name, .. }) => name,
        _ => spec.name.clone(),
    }
}

/// The few numbers that tell one setting of an effect from another.
fn effect_summary(effect: &Effect, strings: &Strings) -> String {
    let db = strings.db;
    match effect {
        Effect::Soundboard(spec) => {
            let keyed = spec.pads.iter().filter(|pad| pad.key.is_some()).count();
            format!("{}: {}  ·  {}: {keyed}", strings.soundboard_sounds, spec.pads.len(), strings.soundboard_keys)
        }
        Effect::Eq(spec) => {
            let bands = spec.bands.iter().filter(|band| band.enabled).count();
            if spec.preamp_db != 0.0 {
                format!("{bands} {}  ·  {:+.1} {db}", strings.fx_bands, spec.preamp_db)
            } else {
                format!("{bands} {}", strings.fx_bands)
            }
        }
        Effect::Gate(spec) => format!("{:.0} {db}", spec.threshold_db),
        Effect::Compressor(spec) if is_deesser(spec) => {
            format!("{:.0} {db}  ·  {}", spec.threshold_db, hertz(spec.detector_hp_hz, strings))
        }
        Effect::Compressor(spec) => format!("{:.0} {db}  ·  {:.1}:1", spec.threshold_db, spec.ratio),
        Effect::Multiband(spec) => format!("{} {}", spec.bands.len(), strings.fx_bands),
        // As its window says it: one that measures as the ear hears aims
        // at a loudness, not at a level.
        Effect::Leveller(spec) if spec.loudness => format!("{:.0} LUFS", spec.target_db),
        Effect::Leveller(spec) => format!("{:.0} {db}", spec.target_db),
        Effect::Echo(spec) => match spec.taps.as_slice() {
            [only] => milliseconds(only.time_ms, strings),
            taps => format!("× {}", taps.len()),
        },
        Effect::Delay(spec) => match spec.times_ms() {
            [left, right] if spec.linked || left == right => milliseconds(left, strings),
            [left, right] => format!("{} {}  ·  {} {}", strings.channel_left_short, milliseconds(left, strings), strings.channel_right_short, milliseconds(right, strings)),
        },
        Effect::Limiter(spec) => format!("{:.1} {db}", spec.ceiling_db),
        Effect::Meter(_) => strings.about_meter.to_owned(),
        // The network has nothing to set, and what the other way is set to
        // is not what is heard.
        Effect::Voice(spec) if spec.way == VoiceWay::Network => strings.voice_ways[1].to_owned(),
        Effect::Voice(spec) => {
            let spec = spec.sanitised();
            let pitch = format!("{:+.1} {}", spec.pitch, strings.semitones_short).replace('-', "\u{2212}");
            let tuned = spec.tune > 0.0;
            let mut parts: Vec<String> = Vec::new();
            if spec.character != VoiceCharacter::NoCharacter {
                parts.push(character_name(spec.character, strings).to_owned());
            }
            if spec.pitch != 0.0 || (spec.character == VoiceCharacter::NoCharacter && !tuned) {
                parts.push(pitch);
            }
            if tuned {
                parts.push(match usize::try_from(spec.tune_key) {
                    Ok(key) if key < 12 => format!("{} {} {}", strings.voice_tune, strings.tune_notes[key], if spec.tune_minor { strings.tune_minor } else { strings.tune_major }),
                    _ => strings.voice_tune.to_owned(),
                });
            }
            let name = parts.join("  ·  ");
            if spec.amount < 0.995 { format!("{name}  ·  {:.0}%", spec.amount * 100.0) } else { name }
        }
        Effect::Strip(spec) => match spec.sanitised().preset() {
            // The name of no colour alone ("None") read, under the strip's
            // own name, as a strip that does nothing.
            Some(StripPreset::Plain) => format!("{}: {}", strings.strip_presets, strings.strip_plain.to_lowercase()),
            Some(preset) => strip_preset_name(preset, strings).to_owned(),
            None => format!("{}  ·  {}", strings.fx_strip, strings.strip_own),
        },
        Effect::Tape(spec) => {
            let spec = spec.sanitised();
            let drive = format!("{} {:.0}%", strings.p_tape_drive, spec.drive * 100.0);
            if spec.mix < 0.995 { format!("{drive}  ·  {} {:.0}%", strings.p_tape_mix, spec.mix * 100.0) } else { drive }
        }
        Effect::Amp(spec) => spec.preset().map_or(strings.strip_own, |p| strings.amp_presets[p as usize]).to_owned(),
        Effect::Modulation(spec) => spec.preset().map_or(strings.modulation_modes[spec.mode as usize], |p| strings.modulation_presets[p as usize]).to_owned(),
        Effect::VoiceSynth(spec) => {
            // The names follow the order the window shows them in.
            let mode = if spec.mode == VoiceSynthMode::Follower { 0 } else { 1 };
            let preset = spec.preset().and_then(|preset| VoiceSynthPreset::ALL.iter().position(|other| *other == preset));
            preset.map_or(strings.voice_synth_modes[mode], |index| strings.voice_synth_presets[index]).to_owned()
        }
        Effect::Reverb(spec) => {
            let spec = spec.sanitised();
            match spec.preset() {
                Some(preset) => reverb_preset_name(preset, strings).to_owned(),
                None => format!("{}  ·  {:.2} {}", strings.p_reverb_decay, spec.decay_seconds, strings.impulse_seconds),
            }
        }
        Effect::Pitch(spec) => {
            let spec = spec.sanitised();
            let shift = format!("{:+.1} {}", spec.semitones, strings.semitones_short).replace('-', "\u{2212}");
            if spec.mix < 0.995 { format!("{shift}  ·  {} {:.0}%", strings.p_pitch_mix_short, spec.mix * 100.0) } else { shift }
        }
        Effect::Denoise(spec) if spec.use_print && spec.has_print() => format!("−{:.0} {db} · {}", spec.reduction_db, strings.print_short),
        Effect::Denoise(spec) => format!("−{:.0} {db}", spec.reduction_db),
        Effect::Declick(spec) => format!("{:.0}%  ·  −{:.0} {db}", spec.sensitivity * 100.0, spec.depth_db),
        Effect::Stereo(spec) if spec.is_neutral() => strings.stereo_neutral.to_owned(),
        Effect::Stereo(spec) => {
            let mut parts: Vec<String> = Vec::new();
            match spec.take {
                Take::Left => parts.push(strings.take_left.to_lowercase()),
                Take::Right => parts.push(strings.take_right.to_lowercase()),
                Take::Both => {}
            }
            if spec.swap {
                parts.push(strings.p_swap.to_lowercase());
            }
            if spec.width < 0.005 {
                parts.push(strings.width_mono.to_owned());
            } else if spec.width != 1.0 {
                parts.push(format!("{:.0}%", spec.width * 100.0));
            }
            if spec.mono_below_hz > 0.0 {
                parts.push(strings.p_mono_bass.to_lowercase());
            }
            if spec.gain_db != 0.0 {
                parts.push(format!("{:+.1} {db}", spec.gain_db));
            }
            if parts.is_empty() { "…".to_owned() } else { parts.join("  ·  ") }
        }
        Effect::Spectral(spec) => {
            // The sections that work, in their order.
            let working: Vec<String> = spec.working().map(|mode| section_name(mode, strings).to_lowercase()).collect();
            if working.is_empty() {
                return strings.spectral_nothing_on.to_owned();
            }
            let line = working.join(" → ");
            if spec.waits_for_print() { format!("{line}  ·  {}", strings.subtract_nothing) } else { line }
        }
        Effect::Script(spec) => match script_info(&spec.path) {
            Ok(_) => strings.fx_script.to_owned(),
            Err(reason) => format!("{}: {}", strings.script_failed, script_reason(&reason, strings)),
        },
        Effect::Convolve(spec) => {
            let file = std::path::Path::new(&spec.path).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
            format!("{file}  ·  {}", impulse_text(&spec.path, strings))
        }
        Effect::Plugin(spec) => match plugin::status(spec.instance) {
            Some(PluginStatus::Ready { has_editor: true, .. }) => strings.plugin_open.to_owned(),
            Some(PluginStatus::Ready { has_editor: false, .. }) => strings.plugin_no_window.to_owned(),
            Some(PluginStatus::Failed(reason)) => format!("{}: {reason}", strings.plugin_failed),
            Some(PluginStatus::Blocked) => strings.plugin_blocked.to_owned(),
            _ if spec.blocked => strings.plugin_blocked.to_owned(),
            Some(PluginStatus::Loading) => strings.plugin_loading.to_owned(),
            // Loads when its line starts running.
            None => strings.plugin_waiting.to_owned(),
        },
    }
}

/// What is known about an impulse response file, in words.
fn impulse_text(path: &str, strings: &Strings) -> String {
    match impulse_status(path) {
        Some(ImpulseStatus::Ready { seconds, channels, rate }) => {
            let width = match channels {
                4 => strings.impulse_true_stereo,
                2 => strings.impulse_stereo,
                _ => strings.impulse_mono,
            };
            format!("{seconds:.2} {}, {width}, {rate} {}", strings.impulse_seconds, strings.hz)
        }
        Some(ImpulseStatus::Failed(reason)) => format!("{}: {reason}", strings.impulse_failed),
        Some(ImpulseStatus::Loading) => strings.impulse_loading.to_owned(),
        // Read when its line starts running.
        None => strings.impulse_waiting.to_owned(),
    }
}

/// The settings a de-esser starts from: a compressor that only listens to
/// the sibilant range. Also what its sliders return to on a double-click.
fn deesser() -> CompressorSpec {
    CompressorSpec {
        threshold_db: -30.0,
        ratio: 6.0,
        knee_db: 4.0,
        attack_ms: 0.5,
        release_ms: 60.0,
        detector_hp_hz: 4000.0,
        detector_lp_hz: 10000.0,
        ..CompressorSpec::default()
    }
}

/// Glyphs of the icon font for the list of effects to add, beside the
/// shared ones in [`theme::icon`].
mod glyph {
    pub const FUNNEL: &str = "\u{E71C}";
    pub const AREA_CHART: &str = "\u{E9D2}";
    pub const LETTERS: &str = "\u{E8D2}";
    pub const OPEN_FILE: &str = "\u{E8E5}";
    pub const INWARDS: &str = "\u{E73F}";
    pub const LAYERS: &str = "\u{E81E}";
    pub const GAUGE: &str = "\u{EC49}";
    pub const CEILING: &str = "\u{E898}";
    pub const REPEAT: &str = "\u{E8EE}";
    pub const CLOCK: &str = "\u{E916}";
    pub const VOICE: &str = "\u{E720}";
    pub const ROOM: &str = "\u{E80F}";
    pub const SWAP: &str = "\u{E8AB}";
    pub const PUZZLE: &str = "\u{EA86}";
    pub const CODE: &str = "\u{E943}";
    pub const SEARCH: &str = "\u{E721}";
    pub const MUSIC: &str = "\u{EC4F}";
    pub const STUDIO: &str = "\u{E8D6}";
}

/// What an effect is for: the headings of the list of effects to add, in
/// the order a chain is usually built.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Group {
    Sounds,
    Cleanup,
    Tone,
    Dynamics,
    Space,
    Channels,
    External,
}

impl Group {
    fn title(self, strings: &Strings) -> &'static str {
        match self {
            Group::Sounds => strings.fx_group_sounds,
            Group::Cleanup => strings.fx_group_cleanup,
            Group::Tone => strings.fx_group_tone,
            Group::Dynamics => strings.fx_group_dynamics,
            Group::Space => strings.fx_group_space,
            Group::Channels => strings.fx_group_channels,
            Group::External => strings.fx_group_external,
        }
    }
}

/// How an entry of the list puts its effect into the chain.
#[derive(Clone, Copy)]
enum Make {
    /// Straight away, with these starting settings.
    Now(fn() -> Effect),
    /// Through a file dialog: the effect comes in once a file is chosen.
    File(FileKind),
}

/// One thing the list of effects to add offers. The list is drawn from
/// [`ADDABLE`] alone, so a new effect is one more entry there.
struct Addable {
    group: Group,
    glyph: &'static str,
    name: fn(&Strings) -> &'static str,
    /// One short line, always shown under the name.
    about: fn(&Strings) -> &'static str,
    /// The full explanation, for the pointer resting on the entry; empty
    /// where the line under the name says it all.
    hint: fn(&Strings) -> &'static str,
    /// More words it is found by, in any language: what it is called in
    /// other programs, and what people want it for.
    aliases: &'static str,
    make: Make,
}

/// Everything that can be added to a chain, grouped and in the order shown.
/// Entries of a group stay together, and groups follow the order of [`Group`].
const ADDABLE: [Addable; 25] = [
    Addable {
        group: Group::Sounds,
        glyph: glyph::MUSIC,
        name: |s| s.fx_soundboard,
        about: |s| s.about_soundboard,
        hint: |s| s.hint_soundboard,
        aliases: "soundboard sound board sounds samples horn meme jingle саундборд звуки звук мемы дудка джингл кнопки",
        make: Make::Now(|| Effect::Soundboard(Default::default())),
    },
    Addable {
        group: Group::Cleanup,
        glyph: glyph::FUNNEL,
        name: |s| s.fx_denoise,
        about: |s| s.about_denoise,
        hint: |s| s.hint_denoise,
        aliases: "noise denoise suppressor suppression шумоподавление шумоподавитель фон шипение гул вентилятор hiss hum fan background",
        make: Make::Now(|| Effect::Denoise(DenoiseSpec::default())),
    },
    Addable {
        group: Group::Cleanup,
        glyph: icon::MUTE,
        name: |s| s.fx_gate,
        about: |s| s.about_gate,
        hint: |s| s.hint_gate,
        aliases: "gate noise gate expander гейт шумовой порог тишина пауза threshold silence pause",
        make: Make::Now(|| Effect::Gate(GateSpec::default())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::MUSIC,
        name: |s| s.fx_amp,
        about: |s| s.about_amp,
        hint: |s| s.hint_amp,
        aliases: "guitar amp tube rig amplifier overdrive distortion cabinet гитара усилитель комбик лампа перегруз овердрайв дисторшн кабинет",
        make: Make::Now(|| Effect::Amp(AmpSpec::default())),
    },
    Addable {
        group: Group::Tone,
        glyph: icon::EQUALIZER,
        name: |s| s.eq,
        about: |s| s.about_eq,
        hint: |_| "",
        aliases: "eq equalizer equaliser parametric эквалайзер параметрический частоты бас низкие высокие frequency bass treble",
        make: Make::Now(|| Effect::Eq(EqSpec::starter())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::AREA_CHART,
        name: |s| s.fx_spectral,
        about: |s| s.about_spectral,
        hint: |s| s.hint_spectral,
        aliases: "spectral spectrum curve draw graphic noise gate спектр спектральная кривая линия рисовать шумоподавление вычитание гейт",
        make: Make::Now(|| Effect::Spectral(SpectralSpec::default())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::LETTERS,
        name: |s| s.fx_deesser,
        about: |s| s.about_deesser,
        hint: |s| s.hint_deesser,
        aliases: "deesser de-esser sibilance sibilants эссер дисер свистящие шипящие",
        make: Make::Now(|| Effect::Compressor(deesser())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::VOICE,
        name: |s| s.fx_voice,
        about: |s| s.about_voice,
        hint: |s| s.hint_voice,
        aliases: "voice changer pitch shift semitone higher lower deep emperor gnome chipmunk monster character woman man child giant ghost robot alien radio walkie anonymous prank изменение голоса высота питч тон ниже выше император монстр гном бурундук персонаж женщина мужчина ребёнок ребенок великан призрак робот инопланетянин пришелец рация аноним пранк neural network ai нейросеть нейромережа нейро ии",
        make: Make::Now(|| Effect::Voice(VoiceSpec::default())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::MUSIC,
        name: |s| s.fx_voice_synth,
        about: |s| s.about_voice_synth,
        hint: |s| s.hint_voice_synth,
        aliases: "vocoder synth synthesizer robot talkbox midi keyboard wobble dubstep bass lead pad вокодер синт синтезатор робот токбокс миди клавиатура вобл дабстеп бас лид подушка",
        make: Make::Now(|| Effect::VoiceSynth(VoiceSynthSpec::default())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::STUDIO,
        name: |s| s.fx_strip,
        about: |s| s.about_strip,
        hint: |s| s.hint_strip,
        aliases: "channel strip канальный стрип канальная линейка vocal chain вокал studio mic microphone condenser tube valve warm broadcast radio presenter vintage air body presence fifine студийный микрофон конденсатор лампа ламповый тёплый теплый радио эфир ефір ведущий винтаж воздух тело присутствие плотность дорогой",
        make: Make::Now(|| Effect::Strip(StripSpec::default())),
    },
    Addable {
        group: Group::Tone,
        glyph: glyph::MUSIC,
        name: |s| s.fx_tape,
        about: |s| s.about_tape,
        hint: |s| s.hint_tape,
        aliases: "tape magnetic reel cassette recorder saturation warm analog analogue hysteresis лента магнитная магнитофон кассета бобина насыщение тёплый аналог аналоговый стрічка магнітна касета теплий",
        make: Make::Now(|| Effect::Tape(TapeSpec::default())),
    },
    Addable {
        group: Group::Dynamics,
        glyph: glyph::INWARDS,
        name: |s| s.fx_compressor,
        about: |s| s.about_compressor,
        hint: |s| s.hint_compressor,
        aliases: "compressor compression dynamics компрессия сжатие динамика",
        make: Make::Now(|| Effect::Compressor(CompressorSpec::default())),
    },
    Addable {
        group: Group::Dynamics,
        glyph: glyph::LAYERS,
        name: |s| s.fx_multiband,
        about: |s| s.about_multiband,
        hint: |s| s.hint_multiband,
        aliases: "multiband multi-band dynamic eq многополосный мультиполосный полосы",
        make: Make::Now(|| Effect::Multiband(MultibandSpec::default())),
    },
    Addable {
        group: Group::Dynamics,
        glyph: glyph::GAUGE,
        name: |s| s.fx_leveller,
        about: |s| s.about_leveller,
        hint: |s| s.hint_leveller,
        aliases: "leveler leveller agc auto gain normalize loudness автоуровень нормализация громкость",
        make: Make::Now(|| Effect::Leveller(LevellerSpec { loudness: true, ..LevellerSpec::default() })),
    },
    Addable {
        group: Group::Dynamics,
        glyph: glyph::CEILING,
        name: |s| s.fx_limiter,
        about: |s| s.about_limiter,
        hint: |s| s.hint_limiter,
        aliases: "limiter limit ceiling clipping лимитер ограничитель потолок перегруз клиппинг",
        make: Make::Now(|| Effect::Limiter(LimiterSpec::default())),
    },
    // Loudness is measured where loudness is worked on, and usually after
    // the limiter: last in its group.
    Addable {
        group: Group::Dynamics,
        glyph: glyph::GAUGE,
        name: |s| s.fx_meter,
        about: |s| s.about_meter,
        hint: |s| s.hint_meter,
        aliases: "meter loudness lufs lu lra true peak dbtp ebu r128 measure analyzer analyser измеритель громкость измерение замер пик анализатор вимірювач гучність вимір",
        make: Make::Now(|| Effect::Meter(MeterSpec::default())),
    },
    Addable {
        group: Group::Space,
        glyph: glyph::REPEAT,
        name: |s| s.fx_echo,
        about: |s| s.about_echo,
        hint: |s| s.hint_echo,
        aliases: "echo delay repeat эхо задержка дилей повтор",
        make: Make::Now(|| Effect::Echo(EchoSpec::default())),
    },
    Addable {
        group: Group::Space,
        glyph: glyph::ROOM,
        name: |s| s.fx_reverb,
        about: |s| s.about_reverb,
        hint: |s| s.hint_reverb,
        aliases: "reverb reverberation room hall plate cathedral ambience реверб реверберация комната зал пластина собор пространство",
        make: Make::Now(|| Effect::Reverb(ReverbSpec::default())),
    },
    Addable {
        group: Group::Space,
        glyph: glyph::MUSIC,
        name: |s| s.fx_modulation,
        about: |s| s.about_modulation,
        hint: |s| s.hint_modulation,
        aliases: "modulation chorus flanger phaser ensemble tremolo модуляция модуляція хорус флэнджер фленджер фейзер ансамбль тремоло",
        make: Make::Now(|| Effect::Modulation(ModulationSpec::default())),
    },
    Addable {
        group: Group::Space,
        glyph: glyph::CLOCK,
        name: |s| s.fx_delay,
        about: |s| s.about_delay,
        hint: |s| s.hint_delay,
        aliases: "delay latency lip sync lipsync video bluetooth offset задержка синхронизация видео блютуз рассинхрон сдвиг",
        make: Make::Now(|| Effect::Delay(DelaySpec::default())),
    },
    Addable {
        group: Group::Space,
        glyph: glyph::ROOM,
        name: |s| s.fx_add_impulse,
        about: |s| s.about_impulse,
        hint: |s| s.fx_add_impulse_tip,
        aliases: "impulse response convolution convolver reverb ir cabinet room wav импульс свёртка свертка реверб реверберация комната кабинет",
        make: Make::File(FileKind::Impulse),
    },
    Addable {
        group: Group::Channels,
        glyph: glyph::SWAP,
        name: |s| s.fx_stereo,
        about: |s| s.about_stereo,
        hint: |s| s.hint_stereo,
        aliases: "stereo mono channels pan width swap left right стерео моно каналы панорама ширина левый правый",
        make: Make::Now(|| Effect::Stereo(StereoSpec::default())),
    },
    Addable {
        group: Group::External,
        glyph: glyph::OPEN_FILE,
        name: |s| s.fx_import,
        about: |s| s.about_import,
        hint: |s| s.fx_import_tip,
        aliases: "import file preset equalizer apo peace txt импорт файл пресет",
        make: Make::File(FileKind::Equaliser),
    },
    Addable {
        group: Group::External,
        glyph: glyph::PUZZLE,
        name: |s| s.fx_add_plugin,
        about: |s| s.about_plugin,
        hint: |s| s.fx_add_plugin_tip,
        aliases: "plugin vst vst2 vst3 dll плагин",
        make: Make::File(FileKind::Plugin),
    },
    Addable {
        group: Group::External,
        glyph: glyph::CODE,
        name: |s| s.fx_add_script,
        about: |s| s.about_script,
        hint: |s| s.fx_add_script_tip,
        aliases: "js jsfx script code скрипт код",
        make: Make::File(FileKind::Script),
    },
];

/// Text made ready for comparing: lower case, and "ё" read as "е", which is
/// how most people type it.
fn folded(text: &str) -> String {
    text.to_lowercase().replace('ё', "е")
}

/// Whether every word of `query` is found somewhere in `texts`, ignoring
/// case. An empty query is found everywhere.
fn matches_query(query: &str, texts: &[&str]) -> bool {
    let texts: Vec<String> = texts.iter().map(|text| folded(text)).collect();
    folded(query).split_whitespace().all(|word| texts.iter().any(|text| text.contains(word)))
}

/// The entries of [`ADDABLE`] a search finds, as places in it, in the order
/// shown. A name, its line and its group's heading are looked for in every
/// language, so an effect is found by what the user knows it as, whatever
/// the interface is set to, and a heading's word finds the whole group.
fn found(query: &str) -> Vec<usize> {
    let languages = crate::i18n::all();
    (0..ADDABLE.len())
        .filter(|&index| {
            let entry = &ADDABLE[index];
            let mut texts: Vec<&str> =
                languages.iter().flat_map(|strings| [(entry.name)(strings), (entry.about)(strings), entry.group.title(strings)]).collect();
            texts.push(entry.aliases);
            matches_query(query, &texts)
        })
        .collect()
}

/// How well an entry answers a search, lower being better: its name begins
/// with what was typed, holds it, or it was found only by what the entry
/// does. The list stays in its groups; this only picks where the keyboard
/// starts, so that "comp" + Enter adds a compressor and not the curve whose
/// line mentions one.
fn rank(query: &str, entry: &Addable) -> u8 {
    let query = folded(query.trim());
    let names: Vec<String> = crate::i18n::all().iter().map(|strings| folded((entry.name)(strings))).collect();
    if names.iter().any(|name| name.starts_with(&query)) {
        0
    } else if names.iter().any(|name| name.contains(&query)) {
        1
    } else {
        2
    }
}

/// Where the keyboard starts in what a search found (`shown`, places in
/// [`ADDABLE`]): the best answer among the entries that can be chosen, the
/// first of equals. Nowhere for an empty search: an entry lit by itself
/// would look chosen.
fn best_match(query: &str, shown: &[usize], enabled: &[bool]) -> Option<usize> {
    if query.trim().is_empty() {
        return None;
    }
    (0..shown.len()).filter(|&place| enabled[place]).min_by_key(|&place| rank(query, &ADDABLE[shown[place]]))
}

/// The first entry that can be chosen, among `enabled` (one per entry shown).
fn first_enabled(enabled: &[bool]) -> Option<usize> {
    enabled.iter().position(|&on| on)
}

/// Where the keyboard's place moves on Up (`direction` -1) or Down (+1):
/// to the nearest entry that way that can be chosen, skipping disabled ones,
/// and nowhere past the ends. From no place, Down goes to the first entry
/// and Up to the last.
fn step(selected: Option<usize>, enabled: &[bool], direction: i32) -> Option<usize> {
    let Some(from) = selected.filter(|&place| enabled.get(place) == Some(&true)) else {
        return if direction > 0 { first_enabled(enabled) } else { enabled.iter().rposition(|&on| on) };
    };
    let next = if direction > 0 {
        (from + 1..enabled.len()).find(|&place| enabled[place])
    } else {
        (0..from).rev().find(|&place| enabled[place])
    };
    Some(next.unwrap_or(from))
}

/// The list of effects to add, while it is open in the chain's window.
/// Kept in the toolkit's memory between frames.
#[derive(Clone, Default)]
struct Picker {
    open: bool,
    query: String,
    /// The keyboard's place, among the entries shown now. Nowhere until the
    /// user types or presses a key: an entry lit by itself would look chosen.
    selected: Option<usize>,
    /// Just opened: the search field is to get the keyboard, and the list
    /// to be scrolled into view.
    fresh: bool,
}

impl Picker {
    fn id(owner: Id) -> egui::Id {
        egui::Id::unique(("linemix-fx-picker", owner))
    }

    fn search_id() -> egui::Id {
        egui::Id::unique("linemix-fx-search")
    }

    fn opened() -> Self {
        Self { open: true, fresh: true, ..Self::default() }
    }

    /// How the list starts in a chain's window that has just been opened:
    /// closed, unless `LINEMIX_SHOW=fx:<id>:pick[:<words>]` asks for it open
    /// with those words in its search, for looking at it without a hand on
    /// the mouse. Like the rest of `LINEMIX_SHOW`, asked for only once.
    fn at_start(owner: Id) -> Self {
        static TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let asked = super::show_parts().into_iter().find_map(|wanted| {
            let mut parts = wanted.splitn(4, ':');
            let asked = parts.next() == Some("fx") && parts.next().and_then(|id| id.parse::<Id>().ok()) == Some(owner) && parts.next() == Some("pick");
            asked.then(|| parts.next().unwrap_or_default().to_owned())
        });
        match asked {
            Some(query) if !TAKEN.swap(true, std::sync::atomic::Ordering::Relaxed) => Self { query, ..Self::opened() },
            _ => Self::default(),
        }
    }

    /// Close the list, and take the keyboard back from its search field, so
    /// that the next Escape closes the window as it does elsewhere.
    fn close(&mut self, ctx: &egui::Context) {
        self.open = false;
        ctx.memory_mut(|memory| memory.surrender_focus(Self::search_id()));
        // The window changes shape: draw it again without waiting for the pointer.
        ctx.request_repaint();
    }
}

/// A line of text in the list of effects, set in from the edge as its
/// headings are.
fn picker_note(ui: &mut Ui, text: &str, size: f32, color: Color32) {
    egui::Frame::new().inner_margin(egui::Margin { left: 10, right: 10, top: 0, bottom: 0 }).show(ui, |ui| {
        ui.label(egui::RichText::new(text).font(theme::text(size)).color(color));
    });
}

/// The open list of effects to add, below the chain. Returns the place in
/// [`ADDABLE`] of the entry chosen, by a click or by Enter. `room` is whether
/// the chain can take one more effect; `file_busy`, whether a file dialog is
/// open already (a second cannot be).
fn effect_picker(ui: &mut Ui, picker: &mut Picker, room: bool, file_busy: bool, strings: &Strings) -> Option<usize> {
    // The heading, with a way out for the mouse.
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(pos2(head.left() + 10.0, head.center().y), Align2::LEFT_CENTER, strings.fx_add.to_uppercase(), theme::strong(10.5), theme::col().text_faint);
    let close = Rect::from_center_size(pos2(head.right() - 13.0, head.center().y), vec2(26.0, 26.0));
    if widgets::icon_button(ui, close, ui.scope_id().with("picker-close"), icon::CLOSE, 11.0, theme::col().text_dim)
        .on_hover_text(strings.fx_picker_close)
        .clicked()
    {
        picker.close(ui.ctx());
        return None;
    }
    if picker.fresh {
        // A long chain above can push the list out of sight: bring the
        // search and the first entries into view.
        ui.scroll_to_rect(Rect::from_min_size(head.min, vec2(head.width(), 260.0)), None);
    }

    // Up, Down and Enter belong to the list, not to the field, which would
    // move its cursor or let go of the keyboard. A held key can repeat more
    // than once in a frame; every press counts.
    let (down, up, enter) = ui.input_mut(|input| {
        (
            input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
            input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
        )
    });
    let before = picker.query.clone();
    let search = widgets::text_field(ui, Picker::search_id(), &mut picker.query, strings.fx_search, Some(glyph::SEARCH), ui.available_width(), strings.fx_search_clear);
    // The field keeps the keyboard while the list is open, so that typing
    // always searches and Escape always closes the list first.
    if picker.fresh || ui.memory(|memory| memory.focused().is_none()) {
        search.request_focus();
    }

    let shown = found(&picker.query);
    let enabled: Vec<bool> = shown.iter().map(|&index| room && !(file_busy && matches!(ADDABLE[index].make, Make::File(_)))).collect();
    let lost = picker.selected.is_some_and(|place| enabled.get(place) != Some(&true));
    if picker.fresh || picker.query != before || lost {
        // A search puts the keyboard on its best match, ready for Enter.
        picker.selected = best_match(&picker.query, &shown, &enabled);
    }
    picker.fresh = false;
    let by_keys = down + up > 0;
    for _ in 0..down {
        picker.selected = step(picker.selected, &enabled, 1);
    }
    for _ in 0..up {
        picker.selected = step(picker.selected, &enabled, -1);
    }
    let mut chosen = picker.selected.filter(|_| enter).map(|place| shown[place]);

    if !room {
        ui.add_space(4.0);
        picker_note(ui, strings.fx_chain_full, 12.0, theme::col().warning);
    }

    // The entries, under the heading of their group. The pointer moves the
    // keyboard's place only when it moves itself, so that a list scrolled
    // by the keys under a resting pointer keeps the place the keys gave it.
    let pointer_moved = ui.input(|input| input.pointer.delta() != egui::Vec2::ZERO);
    let mut group = None;
    for (place, &index) in shown.iter().enumerate() {
        let entry = &ADDABLE[index];
        if group != Some(entry.group) {
            group = Some(entry.group);
            ui.add_space(4.0);
            widgets::section(ui, entry.group.title(strings));
        }
        let usable = enabled[place];
        let mut response = widgets::choice_row(ui, entry.glyph, (entry.name)(strings), (entry.about)(strings), picker.selected == Some(place), usable);
        let why = if !room {
            strings.fx_chain_full
        } else if !usable {
            strings.fx_file_pending
        } else {
            (entry.hint)(strings)
        };
        if !why.is_empty() {
            response = response.on_hover_text(why);
        }
        if usable && response.hovered() && pointer_moved {
            picker.selected = Some(place);
        }
        if by_keys && picker.selected == Some(place) {
            response.scroll_to_me(None);
        }
        if usable && response.clicked() {
            chosen = Some(index);
        }
    }
    if shown.is_empty() {
        ui.add_space(6.0);
        picker_note(ui, strings.fx_nothing_found, 12.0, theme::col().text_dim);
    }
    ui.add_space(6.0);
    picker_note(ui, strings.fx_picker_keys, 11.0, theme::col().text_faint);

    if chosen.is_some() {
        picker.close(ui.ctx());
    }
    chosen
}

fn note_text(note: &Note, strings: &Strings) -> String {
    match note {
        Note::Unsupported(what) => format!("{} {what}", strings.note_unsupported),
        Note::OtherDevices => strings.note_other_devices.to_owned(),
        Note::OtherChannels => strings.note_other_channels.to_owned(),
        Note::Include(file) => format!("{} {file}", strings.note_include),
        Note::IncludeMissing(file) => format!("{} {file}", strings.note_include_missing),
        Note::IncludeLoop(file) => format!("{} {file}", strings.note_include_loop),
        Note::PluginState(name) => format!("{} {name}", strings.note_plugin_state),
        Note::TooManyEffects(count) => format!("{} {count}", strings.note_too_many_effects),
        Note::IirDesign(what) => format!("{} {what}", strings.note_iir_design),
        Note::TooManyBands(count) => format!("{} {count}", strings.note_too_many),
        Note::Effects => strings.note_effects.to_owned(),
        Note::Unreadable(line) => format!("{} {line}", strings.note_unreadable),
    }
}

impl App {
    /// A row that opens the effect chain of `id`, for the cable and node menus.
    pub(super) fn fx_row(&mut self, ui: &mut Ui, core: &Core, id: Id, strings: &Strings) {
        let active = core.fx(id).map_or(0, |chain| chain.slots.iter().filter(|slot| slot.enabled).count());
        let note = if active == 0 { strings.fx_none.to_owned() } else { active.to_string() };
        let color = if active > 0 { theme::col().text } else { theme::col().text_dim };
        if widgets::menu_row(ui, icon::EQUALIZER, strings.fx, &note, color).clicked() {
            self.open_window(Window::Fx(id), core);
        }
    }

    /// A row that starts or stops listening in on `id`.
    pub(super) fn listen_row(&mut self, ui: &mut Ui, core: &mut Core, id: Id, strings: &Strings) {
        let on = core.listening_to() == Some(id);
        let note = match (on, core.engine.listen_status()) {
            (false, _) => "",
            (true, ListenStatus::Feedback) => strings.listen_feedback,
            (true, ListenStatus::Waiting) => strings.listen_waiting,
            (true, ListenStatus::NoDevice) => strings.listen_no_device,
            (true, _) => strings.listen_on,
        };
        let color = if on { theme::col().control } else { theme::col().text_dim };
        if widgets::menu_row(ui, icon::HEADPHONES, strings.listen, note, color).on_hover_text(strings.listen_hint).clicked() {
            core.set_listen(if on { None } else { Some(id) }, "a line's menu");
        }
    }

    /// A button that starts or stops listening in on `id`, for the effect
    /// windows, with the reason next to it when listening cannot work.
    fn listen_button(&mut self, ui: &mut Ui, core: &mut Core, id: Id, strings: &Strings) {
        // What passes inside a virtual cable cannot be listened to here;
        // record from the cable to hear it.
        if core.listen_target(id).is_none() {
            return;
        }
        let on = core.listening_to() == Some(id);
        let (label, kind) = if on { (strings.listen_stop, ButtonKind::Primary) } else { (strings.listen, ButtonKind::Normal) };
        if widgets::button(ui, label, kind).on_hover_text(strings.listen_hint).clicked() {
            core.set_listen(if on { None } else { Some(id) }, "the button in an effect window");
        }
        if on {
            let problem = match core.engine.listen_status() {
                ListenStatus::Feedback => Some(strings.listen_feedback),
                ListenStatus::Waiting => Some(strings.listen_waiting),
                ListenStatus::NoDevice => Some(strings.listen_no_device),
                _ => None,
            };
            if let Some(problem) = problem {
                ui.label(egui::RichText::new(problem).font(theme::text(11.5)).color(theme::col().warning));
            }
        }
    }

    /// The closing row of a chain's window: listening in, comparing, and done.
    fn fx_footer(&mut self, ui: &mut Ui, core: &mut Core, id: Id, strings: &Strings) {
        ui.horizontal(|ui| {
            self.listen_button(ui, core, id, strings);
            // The chain heard without its effects at the same loudness: a
            // tool of this window only, never saved; it ends by itself once
            // the window is closed (or not drawn for a second).
            let comparing = core.comparing(id);
            let kind = if comparing { ButtonKind::Primary } else { ButtonKind::Normal };
            if widgets::button(ui, strings.fx_compare, kind).on_hover_text(strings.fx_compare_hint).clicked() {
                core.set_comparing(id, !comparing);
            }
            // While it compares and can be seen, the window is drawn often
            // enough to hold the comparison even with no meter moving. With
            // the main window minimised or in the tray this window is hidden
            // along with it, stops being drawn, and the comparison ends.
            if core.comparing(id) && self.main_window_seen() {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, strings.done, ButtonKind::Primary).clicked() {
                    self.pane.close = true;
                }
            });
        });
    }

    /// Take the answer of a file dialog, if one has arrived.
    pub(super) fn poll_import(&mut self, core: &mut Core) {
        let Some(pending) = &self.import else { return };
        let answer = match pending.answer.try_recv() {
            Ok(answer) => answer,
            Err(crossbeam_channel::TryRecvError::Empty) => return,
            Err(crossbeam_channel::TryRecvError::Disconnected) => None,
        };
        let owner = pending.owner;
        let pending_kind = pending.kind;
        let replace = pending.replace;
        self.import = None;
        let kind = pending_kind;
        let Some(path) = answer else { return };
        let name = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        if kind == FileKind::Script {
            let file = path.to_string_lossy().into_owned();
            match script_info(&file) {
                Ok(info) => {
                    if let Some(chain) = core.fx_mut(owner).filter(|chain| chain.slots.len() < MAX_EFFECTS) {
                        let id = chain.free_id();
                        let values = info.sliders.iter().map(|slider| slider.default).collect();
                        chain.slots.push(Slot { id, enabled: true, effect: Effect::Script(ScriptSpec { path: file, values }), key_id: 0, key: None, key_mode: Default::default() });
                        core.commit();
                    }
                }
                Err(reason) => {
                    self.import_report = Some(ImportReport { owner, name, outcome: Err(reason), notes: Vec::new() });
                }
            }
            return;
        }
        if kind == FileKind::Impulse {
            // Another file for the response already there.
            if let Some(slot_id) = replace {
                if let Some(Effect::Convolve(spec)) = core.fx_mut(owner).and_then(|chain| chain.slots.iter_mut().find(|slot| slot.id == slot_id)).map(|slot| &mut slot.effect) {
                    spec.path = path.to_string_lossy().into_owned();
                    core.commit();
                }
                return;
            }
            if let Some(chain) = core.fx_mut(owner).filter(|chain| chain.slots.len() < MAX_EFFECTS) {
                let id = chain.free_id();
                let spec = ConvolveSpec { path: path.to_string_lossy().into_owned(), ..ConvolveSpec::default() };
                chain.slots.push(Slot { id, enabled: true, effect: Effect::Convolve(spec), key_id: 0, key: None, key_mode: Default::default() });
                core.commit();
            }
            return;
        }
        if kind == FileKind::Plugin {
            let instance = core.new_plugin_instance();
            if let Some(chain) = core.fx_mut(owner).filter(|chain| chain.slots.len() < MAX_EFFECTS) {
                let id = chain.free_id();
                let spec = PluginSpec { instance, path: path.to_string_lossy().into_owned(), name, state: String::new(), blocked: false, at_48k: false };
                chain.slots.push(Slot { id, enabled: true, effect: Effect::Plugin(spec), key_id: 0, key: None, key_mode: Default::default() });
                core.commit();
            }
            return;
        }
        match import::read(&path) {
            Ok(imported) if !imported.natives.is_empty() => {
                self.import_choice = Some(ImportChoice { owner, name, imported });
            }
            Ok(imported) => self.apply_import(core, owner, name, imported),
            Err(reason) => self.import_report = Some(ImportReport { owner, name, outcome: Err(reason), notes: Vec::new() }),
        }
    }

    /// Add what a file brought to the chain of `owner`, and say how it went.
    fn apply_import(&mut self, core: &mut Core, owner: Id, name: String, mut imported: import::Imported) {
        let report = {
            {
                // Everything the file brings, in its order: the equaliser
                // (and a point-by-point curve after it) where the file's
                // first filter was. A file that is only such a curve brings
                // no empty band equaliser along; one with nothing but other
                // effects brings no equaliser at all.
                let only_curve = imported.curve.is_some() && imported.eq.bands.is_empty() && imported.eq.preamp_db == 0.0;
                let no_eq = imported.eq.bands.is_empty() && imported.eq.preamp_db == 0.0 && !imported.effects.is_empty();
                let summary = (imported.eq.bands.len(), imported.eq.preamp_db, imported.effects.len());
                let at = imported.eq_at.min(imported.effects.len());
                let mut effects: Vec<Effect> = imported.effects.drain(..at).collect();
                if !only_curve && !no_eq {
                    effects.push(Effect::Eq(imported.eq));
                }
                if let Some(curve) = imported.curve {
                    effects.push(Effect::Spectral(curve));
                }
                effects.append(&mut imported.effects);
                // Every plugin is a copy of its own.
                for effect in &mut effects {
                    if let Effect::Plugin(spec) = effect {
                        spec.instance = core.new_plugin_instance();
                    }
                }
                match core.fx_mut(owner) {
                    Some(chain) if chain.slots.len() < MAX_EFFECTS => {
                        let room = MAX_EFFECTS - chain.slots.len();
                        let left_out = effects.len().saturating_sub(room);
                        for effect in effects.into_iter().take(room) {
                            let id = chain.free_id();
                            chain.slots.push(Slot { id, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() });
                        }
                        core.commit();
                        let mut notes = imported.notes;
                        if left_out > 0 {
                            notes.push(Note::TooManyEffects(left_out));
                        }
                        ImportReport { owner, name, outcome: Ok(summary), notes }
                    }
                    _ => ImportReport { owner, name, outcome: Err(String::new()), notes: Vec::new() },
                }
            }
        };
        self.import_report = Some(report);
    }

    /// The question a file with recognised plugins asks, in the chain's
    /// window: their settings on LineMix's own effects, or the plugins as the
    /// file has them. Nothing is added until it is answered.
    fn import_choice_card(&mut self, ui: &mut Ui, core: &mut Core, id: Id, strings: &Strings) {
        let Some(choice) = self.import_choice.as_ref().filter(|choice| choice.owner == id) else { return };
        // Which plugins, each once, with how many of it.
        let mut counted: Vec<(&str, usize)> = Vec::new();
        for (_, known, _) in &choice.imported.natives {
            match counted.iter_mut().find(|(name, _)| *name == known.name()) {
                Some((_, count)) => *count += 1,
                None => counted.push((known.name(), 1)),
            }
        }
        let list: Vec<String> = counted.iter().map(|(name, count)| if *count > 1 { format!("{name} ×{count}") } else { (*name).to_owned() }).collect();
        let c = theme::col();
        let mut answer = None;
        egui::Frame::new()
            .fill(widgets::lerp_color(c.card, c.control, 0.06))
            .stroke(egui::Stroke::new(1.0, widgets::lerp_color(c.border, c.control, 0.5)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let title = format!("«{}»", choice.name);
                ui.label(egui::RichText::new(title).font(theme::strong(13.5)).color(c.text));
                let text = strings.import_natives_about.replace("{plugins}", &list.join(", "));
                ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(12.0)).color(c.text_dim)).wrap());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if widgets::button(ui, strings.import_natives_own, ButtonKind::Primary).on_hover_text(strings.import_natives_own_hint).clicked() {
                        answer = Some(Some(true));
                    }
                    if widgets::button(ui, strings.import_natives_plugins, ButtonKind::Normal).on_hover_text(strings.import_natives_plugins_hint).clicked() {
                        answer = Some(Some(false));
                    }
                    if widgets::button(ui, strings.cancel, ButtonKind::Normal).clicked() {
                        answer = Some(None);
                    }
                });
            });
        match answer {
            Some(Some(own)) => {
                if let Some(mut choice) = self.import_choice.take() {
                    if own {
                        choice.imported.use_natives();
                    }
                    self.apply_import(core, choice.owner, choice.name, choice.imported);
                }
            }
            Some(None) => self.import_choice = None,
            None => {}
        }
    }

    pub(super) fn import_pending(&self) -> bool {
        self.import.is_some()
    }

    /// What the effect at slot position `index` of the chain of `id`
    /// measured for its window, smoothed for display like the reduction:
    /// a peak shows at once and falls back over a quarter of a second.
    pub(super) fn read_readings(&mut self, ui: &Ui, core: &Core, id: Id, index: usize) -> Readings {
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        self.pane.follow_readings(&core.read_readings(id, index), dt);
        // Meters move by themselves: the window is drawn again while sound plays.
        self.pane.meters = true;
        self.pane.readings
    }

    /// What `effect:<id>:<slot>:<words>` in `LINEMIX_SHOW` (its part
    /// `wanted`) asks of the effect's window just opened beyond opening it,
    /// for looking at it without a hand on the mouse: `sliders` and `phase`
    /// for the equaliser's views, `band<n>` to select band n (counted from
    /// 1). Words are separated by commas.
    pub(super) fn show_options(&mut self, wanted: &str) {
        if !wanted.starts_with("effect:") {
            return;
        }
        for word in wanted.splitn(4, ':').nth(3).unwrap_or_default().split(',') {
            match word {
                "sliders" => self.eq_sliders = true,
                "phase" => self.eq_phase = true,
                _ => {
                    if let Some(band) = word.strip_prefix("band").and_then(|number| number.parse::<usize>().ok())
                        && let Some(window) = self.windows.last_mut()
                    {
                        window.pane.eq_selected = band.checked_sub(1);
                    }
                }
            }
        }
    }

    /// Gain reduction of every effect in the chain of `id`, smoothed for display.
    fn read_reduction(&mut self, ui: &Ui, core: &Core, id: Id) {
        let pane = &mut self.pane;
        // The load of each effect, read twice a second: steady enough to read.
        if pane.load_read.is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(500)) {
            pane.load_read = Some(std::time::Instant::now());
            core.read_load(id, &mut pane.load_raw);
            pane.load = pane.load_raw.clone();
        }
        core.read_reduction(id, &mut pane.raw);
        pane.follow_reduction(ui.input(|i| i.stable_dt).min(0.1));
    }

    /// The chain of a cable, source or output: what is on it, in order.
    pub(super) fn fx_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, id: Id) {
        let ctx = ui.ctx().clone();
        let Some(mut chain) = core.fx(id).cloned() else {
            // Its line is gone.
            self.pane.close = true;
            return;
        };
        let original = chain.clone();
        let mut open: Option<u64> = None;
        let mut start_import: Option<FileKind> = None;
        // A plugin from a file the user has allowed to run: its file.
        let mut allow: Option<String> = None;

        // The list of effects to add starts closed each time the window is opened.
        let mut picker: Picker = if self.pane.fresh {
            Picker::at_start(id)
        } else {
            ctx.data(|data| data.get_temp(Picker::id(id))).unwrap_or_default()
        };
        // Escape closes the list before the window. The window stays: its
        // own Escape is held back while a field has the keyboard, and the
        // list's search field has it the whole time the list is open.
        if picker.open && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            picker.close(&ctx);
        }
        let file_busy = self.import.is_some();

        self.body(ui, |app, ui| {
            // The title, and what the chain costs in delay, are in the title bar.
            app.read_reduction(ui, core, id);
            app.pane.meters = true;
            // Open, the window may be asked to compare at any moment: the
            // chain measures what that needs while it is.
            core.watch_compare(id);
            egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);

                // An empty chain has one thing to do: add the first effect.
                if chain.slots.is_empty() && !picker.open {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::col().background)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(18, 18))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 12.0);
                                ui.label(egui::RichText::new(strings.fx_empty).font(theme::text(12.5)).color(theme::col().text_dim));
                                if widgets::icon_text_button(ui, icon::ADD, strings.fx_add, ButtonKind::Primary).clicked() {
                                    picker = Picker::opened();
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                // One row per effect, in the order the sound passes them. A
                // row can be dragged by its name to another place; while it
                // is, the rows stand in the order it would make.
                let count = chain.slots.len();
                let mut action: Option<(usize, i32)> = None;
                let pitch = EFFECT_ROW + ui.spacing().item_spacing.y;
                let list_top = ui.cursor().top();
                let pointer = ui.input(|i| i.pointer.interact_pos());
                let dragging = app.pane.slot_drag.and_then(|(slot, grab)| chain.slots.iter().position(|s| s.id == slot).map(|from| (from, grab)));
                let mut order: Vec<usize> = (0..count).collect();
                let mut target = None;
                if let (Some((from, grab)), Some(at)) = (dragging, pointer) {
                    let to = (((at.y - grab - list_top) / pitch).round().max(0.0) as usize).min(count.saturating_sub(1));
                    let moving = order.remove(from);
                    order.insert(to, moving);
                    target = Some((from, to));
                }
                let mut dropped = false;
                for &index in &order {
                    let (place, _) = ui.allocate_exact_size(vec2(ui.available_width(), EFFECT_ROW), Sense::hover());
                    let lifted = dragging.is_some_and(|(from, _)| from == index);
                    let row = match (lifted, dragging, pointer) {
                        // Its place is shown empty; the row itself follows the pointer.
                        (true, Some((_, grab)), Some(at)) => {
                            dashed_place(ui, place);
                            let row = Rect::from_min_size(pos2(place.left(), at.y - grab), place.size());
                            ui.painter().rect_filled(row.translate(vec2(0.0, 5.0)).expand(2.0), CornerRadius::same(11), Color32::from_black_alpha(70));
                            row
                        }
                        _ => place,
                    };
                    // Named outside the row's own drawing, so that the row
                    // keeps its controls when it is lifted above the others.
                    let key = ui.scope_id().with(("slot", chain.slots[index].id));
                    let mut draw = |ui: &mut Ui| {
                        ui.painter().rect_filled(row, CornerRadius::same(9), theme::col().background);
                        let slot = &mut chain.slots[index];

                        let switch = Rect::from_min_size(pos2(row.left() + 10.0, row.center().y - 11.0), vec2(40.0, 22.0));
                        switch_at(ui, switch, key.with("on"), &mut slot.enabled);

                        // Order and removal, at the right.
                        let button = |n: f32| Rect::from_min_size(pos2(row.right() - 6.0 - 28.0 * n, row.center().y - 14.0), vec2(28.0, 28.0));
                        if widgets::icon_button(ui, button(1.0), key.with("remove"), icon::DELETE, 14.0, theme::col().text_dim)
                            .on_hover_text(strings.fx_remove)
                            .clicked()
                        {
                            action = Some((index, 0));
                        }
                        let (up, down) = (index > 0, index + 1 < count);
                        let tint = |possible: bool| if possible { theme::col().text_dim } else { theme::col().text_faint.gamma_multiply(0.4) };
                        if widgets::icon_button(ui, button(2.0), key.with("down"), icon::DOWN, 12.0, tint(down))
                            .on_hover_text(strings.fx_move_down)
                            .clicked()
                            && down
                        {
                            action = Some((index, 1));
                        }
                        if widgets::icon_button(ui, button(3.0), key.with("up"), icon::UP, 12.0, tint(up))
                            .on_hover_text(strings.fx_move_up)
                            .clicked()
                            && up
                        {
                            action = Some((index, -1));
                        }

                        // The name and summary open the editor, and carry the row
                        // to another place when dragged.
                        // A plugin made for 48 kHz on a line at another rate:
                        // whether LineMix gives it 48 kHz is the user's to
                        // say, with a small switch of its own here.
                        let rate_for = match &slot.effect {
                            Effect::Plugin(spec) => plugin::line_rate(spec.instance)
                                .filter(|rate| *rate != 48_000)
                                .filter(|_| plugin::made_for_48k(&spec.path, &spec.name) || spec.at_48k)
                                .map(|rate| (rate, spec.at_48k)),
                            _ => None,
                        };
                        let mut body_right = button(3.0).left() - 4.0;
                        if let Some((_, on)) = rate_for {
                            let chip = Rect::from_min_size(pos2(body_right - 64.0, row.center().y - 11.0), vec2(60.0, 22.0));
                            body_right = chip.left() - 4.0;
                            let response = ui.interact(chip, key.with("48k"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(strings.plugin_48k_hint);
                            let (fill, ink) = if on { (theme::col().control, theme::on_control()) } else { (Color32::TRANSPARENT, theme::col().warning) };
                            ui.painter().rect(chip, CornerRadius::same(11), fill, egui::Stroke::new(1.0, if on { theme::col().control } else { theme::col().warning }), egui::StrokeKind::Inside);
                            ui.painter().text(chip.center(), Align2::CENTER_CENTER, strings.plugin_48k, theme::text(11.5), ink);
                            if response.clicked()
                                && let Effect::Plugin(spec) = &mut slot.effect
                            {
                                spec.at_48k = !spec.at_48k;
                            }
                        }
                        let body = Rect::from_min_max(pos2(switch.right() + 8.0, row.top() + 2.0), pos2(body_right, row.bottom() - 2.0));
                        let response = ui.interact(body, key.with("open"), Sense::click_and_drag()).on_hover_cursor(if lifted { CursorIcon::Grabbing } else { CursorIcon::PointingHand });
                        if response.hovered() || lifted {
                            ui.painter().rect_filled(body, CornerRadius::same(7), theme::col().raised);
                        }
                        if count > 1
                            && response.drag_started_by(egui::PointerButton::Primary)
                            && let Some(at) = response.interact_pointer_pos()
                        {
                            app.pane.slot_drag = Some((slot.id, at.y - place.top()));
                        }
                        if lifted && response.drag_stopped() {
                            dropped = true;
                        }
                        if response.clicked() {
                            match &slot.effect {
                                // One not allowed yet asks first, and shows what it would run.
                                Effect::Plugin(spec) if spec.blocked => app.pane.allow_plugin = Some(spec.path.clone()),
                                // A plugin brings its own window.
                                Effect::Plugin(spec) => plugin::show_editor(spec.instance),
                                _ => open = Some(slot.id),
                            }
                        }
                        let ink = if slot.enabled { theme::col().text } else { theme::col().text_dim };
                        let plugin_name = match &slot.effect {
                            Effect::Plugin(_) | Effect::Script(_) => own_name(&slot.effect),
                            _ => None,
                        };
                        let name = plugin_name.as_deref().unwrap_or_else(|| effect_name(&slot.effect, strings));
                        ui.painter().text(pos2(body.left() + 8.0, body.top() + 12.0), Align2::LEFT_CENTER, name, theme::strong(13.0), ink);
                        let summary = match rate_for {
                            Some((rate, false)) => strings.plugin_48k_off.replace("{rate}", &format!("{}", rate / 1000)),
                            Some((_, true)) => strings.plugin_48k_on.to_owned(),
                            None => effect_summary(&slot.effect, strings),
                        };
                        // A plugin that does not run is said in red: the line
                        // does not sound as it should until it is dealt with.
                        let broken = match &slot.effect {
                            Effect::Plugin(spec) => spec.blocked || matches!(plugin::status(spec.instance), Some(PluginStatus::Failed(_) | PluginStatus::Blocked)),
                            // Subtracting with no noise recorded does nothing.
                            Effect::Spectral(spec) => spec.waits_for_print(),
                            _ => false,
                        };
                        let summary_ink = if broken {
                            theme::col().danger
                        } else if matches!(rate_for, Some((_, false))) {
                            theme::col().warning
                        } else {
                            theme::col().text_faint
                        };
                        ui.painter().text(pos2(body.left() + 8.0, body.bottom() - 10.0), Align2::LEFT_CENTER, summary, theme::text(11.5), summary_ink);

                        // Its share of the processor, as it runs.
                        if slot.enabled
                            && !broken
                            && let Some(Some(load)) = app.pane.load.get(index)
                        {
                            let text = format!("{} {}", strings.fx_load, percent(*load));
                            let at = pos2(body.right() - 8.0, body.bottom() - 10.0);
                            let ink = if *load >= 0.10 { theme::col().warning } else { theme::col().text_faint };
                            let shown = ui.painter().text(at, Align2::RIGHT_CENTER, text, theme::text(11.0), ink);
                            ui.interact(shown, key.with("load"), Sense::hover()).on_hover_text(strings.fx_load_hint);
                        }

                        // How hard it is working right now.
                        let reduction = app.pane.reduction.get(index).copied().unwrap_or(0.0);
                        if slot.enabled && reduction >= 0.1 && !matches!(slot.effect, Effect::Eq(_) | Effect::Plugin(_)) {
                            let text = format!("−{reduction:.1} {}", strings.db);
                            ui.painter().text(pos2(body.right() - 8.0, body.center().y), Align2::RIGHT_CENTER, text, theme::text(12.0), theme::col().warning);
                        }
                                    };
                    if lifted {
                        // Drawn above the rows it passes over.
                        ui.scope_builder(egui::UiBuilder::new().layer_id(egui::LayerId::new(egui::Order::Foreground, key.with("lifted"))), |ui| draw(ui));
                    } else {
                        draw(ui);
                    }
}
                // Let go: the effects take the order shown.
                if dropped || (app.pane.slot_drag.is_some() && !ui.input(|i| i.pointer.primary_down())) {
                    app.pane.slot_drag = None;
                    if let Some((from, to)) = target
                        && from != to
                    {
                        let moving = chain.slots.remove(from);
                        chain.slots.insert(to, moving);
                    }
                }
                if app.pane.slot_drag.is_some() {
                    ctx.request_repaint();
                }
                match action {
                    Some((index, 0)) => {
                        chain.slots.remove(index);
                    }
                    Some((index, direction)) => chain.slots.swap(index, (index as i32 + direction) as usize),
                    None => {}
                }

                // Adding: the list of effects takes the place of everything
                // below the chain while it is open.
                if picker.open {
                    ui.add_space(4.0);
                    let room = chain.slots.len() < MAX_EFFECTS;
                    if let Some(index) = effect_picker(ui, &mut picker, room, file_busy, strings)
                        && room
                    {
                        match ADDABLE[index].make {
                            Make::Now(make) => {
                                let slot = chain.free_id();
                                chain.slots.push(Slot { id: slot, enabled: true, effect: make(), key_id: 0, key: None, key_mode: Default::default() });
                                open = Some(slot);
                            }
                            Make::File(kind) => start_import = Some(kind),
                        }
                    }
                    ui.add_space(6.0);
                    app.fx_footer(ui, core, id, strings);
                    return;
                }
                // A plugin that came in a file and waits to be allowed.
                if let Some(path) = app.pane.allow_plugin.clone() {
                    match allow_plugin_card(ui, &path, strings) {
                        Some(true) => {
                            allow = Some(path);
                            app.pane.allow_plugin = None;
                        }
                        Some(false) => app.pane.allow_plugin = None,
                        None => {}
                    }
                }

                if !chain.slots.is_empty() {
                    let note = format!("{} {} {MAX_EFFECTS}", chain.slots.len(), strings.fx_of);
                    if widgets::add_row(ui, icon::ADD, strings.fx_add, &note).clicked() {
                        picker = Picker::opened();
                    }
                }

                // A file with plugins LineMix can do itself asks first.
                app.import_choice_card(ui, core, id, strings);

                // What the last import brought, and what it left behind:
                // next to where it was asked for.
                if let Some(report) = app.import_report.as_ref().filter(|report| report.owner == id) {
                    ui.add_space(2.0);
                    let (headline, color) = match &report.outcome {
                        // Only other effects, no equaliser of the file's own.
                        Ok((0, preamp, effects)) if *preamp == 0.0 && *effects > 0 => (
                            format!("{} «{}»: {} {effects}", strings.fx_imported_from, report.name, strings.fx_imported_effects),
                            theme::col().text,
                        ),
                        Ok((bands, preamp, 0)) => (
                            format!("{} «{}»: {bands} {}, {preamp:+.1} {}", strings.fx_imported, report.name, strings.fx_bands, strings.db),
                            theme::col().text,
                        ),
                        Ok((bands, preamp, effects)) => (
                            format!(
                                "{} «{}»: {bands} {}, {preamp:+.1} {}, {} {effects}",
                                strings.fx_imported, report.name, strings.fx_bands, strings.db, strings.fx_imported_effects
                            ),
                            theme::col().text,
                        ),
                        Err(reason) => (
                            format!("{} «{}». {}", strings.fx_import_failed, report.name, script_reason(reason, strings)),
                            theme::col().danger,
                        ),
                    };
                    ui.label(egui::RichText::new(headline).font(theme::text(12.0)).color(color));
                    const SHOWN: usize = 6;
                    for note in report.notes.iter().take(SHOWN) {
                        let text = format!("·  {}", note_text(note, strings));
                        ui.label(egui::RichText::new(text).font(theme::text(11.5)).color(theme::col().text_dim));
                    }
                    if report.notes.len() > SHOWN {
                        let text = format!("·  {} {}", strings.note_more, report.notes.len() - SHOWN);
                        ui.label(egui::RichText::new(text).font(theme::text(11.5)).color(theme::col().text_dim));
                    }
                }

                // Presets: whole chains kept under a name, for any line.
                ui.add_space(4.0);
                widgets::section(ui, strings.fx_presets);
                let mut apply: Option<usize> = None;
                let mut delete: Option<usize> = None;
                if !core.config.presets.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for (index, preset) in core.config.presets.iter().enumerate() {
                            let response = widgets::choice_chip(ui, &preset.name, preset.chain == chain).on_hover_text(strings.fx_preset_tip);
                            if response.clicked() {
                                apply = Some(index);
                            }
                            if response.secondary_clicked() {
                                delete = Some(index);
                            }
                        }
                    });
                }
                if let Some(index) = apply {
                    chain = core.config.presets[index].chain.clone();
                    // The sounds of a soundboard from a preset are sounds of
                    // their own here: their keys are set apart from the preset's.
                    for slot in &mut chain.slots {
                        if let Effect::Soundboard(spec) = &mut slot.effect {
                            for pad in &mut spec.pads {
                                pad.id = core.config.allocate_id();
                            }
                        }
                    }
                }
                if let Some(index) = delete {
                    core.delete_preset(index);
                }
                ui.horizontal(|ui| {
                    // The name takes whatever the button leaves.
                    let button_width = ui.painter().layout_no_wrap(strings.fx_preset_save.to_owned(), theme::text(13.0), theme::col().text).size().x + 24.0;
                    let width = ui.available_width() - button_width - ui.spacing().item_spacing.x;
                    // One field for each chain's window: several can be open.
                    let field_id = egui::Id::unique(("linemix-preset-name", id));
                    widgets::text_field(ui, field_id, &mut app.pane.preset_name, strings.fx_preset_name, None, width, strings.fx_search_clear);
                    let ready = !chain.slots.is_empty() && !app.pane.preset_name.trim().is_empty();
                    let response = widgets::button(ui, strings.fx_preset_save, ButtonKind::Normal);
                    if response.clicked() && ready && core.save_preset(&app.pane.preset_name, &chain) {
                        app.pane.preset_name.clear();
                    }
                });

                ui.add_space(6.0);
                app.fx_footer(ui, core, id, strings);
            });
        });
        if picker.fresh {
            // Opened by a click this frame and not drawn yet: draw it now,
            // not at the next movement of the pointer.
            ctx.request_repaint();
        }
        ctx.data_mut(|data| data.insert_temp(Picker::id(id), picker));

        if chain != original
            && let Some(target) = core.fx_mut(id)
        {
            *target = chain;
            core.commit();
        }
        if let Some(path) = allow {
            core.allow_plugin(&path);
        }
        if let Some(kind) = start_import
            && self.import.is_none()
        {
            let owner_window = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
            self.import = Some(PendingImport { owner: id, kind, replace: None, answer: import::pick_file(owner_window, kind) });
            self.import_report = None;
        }
        if let Some(slot) = open {
            // Each effect opens in a window of its own, beside this one, so
            // that several can be worked on side by side.
            self.open_window(Window::Effect(id, slot), core);
        }
    }

    /// The closing row shared by every effect's editor.
    pub(super) fn effect_footer(&mut self, ui: &mut Ui, core: &mut Core, id: Id, slot_id: u64, strings: &Strings) {
        self.ab_row(ui, core, id, slot_id, strings);
        // A key to switch it on and off, as a cable or a block has.
        if let Some(key_id) = core.effect_key_id(id, slot_id) {
            ui.add_space(4.0);
            self.hotkey_editor(ui, core, key_id, strings);
        }
        ui.horizontal(|ui| {
            self.listen_button(ui, core, id, strings);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, strings.done, ButtonKind::Primary).clicked() {
                    self.pane.close = true;
                }
            });
        });
    }

    /// Two versions of one effect's settings to switch between and hear
    /// the difference: A is what it had, B starts as a copy of it. The one
    /// not in use is kept (for as long as the program runs) and swapped in
    /// on a click. Not for plugins and soundboards, whose state is theirs,
    /// nor for a meter, which has nothing to set.
    fn ab_row(&mut self, ui: &mut Ui, core: &mut Core, id: Id, slot_id: u64, strings: &Strings) {
        let Some(current) = core.fx(id).and_then(|chain| chain.slots.iter().find(|slot| slot.id == slot_id)).map(|slot| slot.effect.clone()) else {
            return;
        };
        if matches!(current, Effect::Plugin(_) | Effect::Soundboard(_) | Effect::Meter(_)) {
            return;
        }
        let key = (id, slot_id);
        // A version kept for another effect that once had this place is no
        // version of this one.
        if self.ab.get(&key).is_some_and(|ab| std::mem::discriminant(&ab.other) != std::mem::discriminant(&current)) {
            self.ab.remove(&key);
        }
        let showing_b = self.ab.get(&key).is_some_and(|ab| ab.showing_b);
        let mut swap_to: Option<bool> = None;
        let mut copy = false;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(strings.ab_compare).font(theme::text(12.5)).color(theme::col().text_dim))
                .on_hover_text(strings.ab_compare_hint);
            for (label, b) in [("A", false), ("B", true)] {
                if widgets::choice_chip(ui, label, showing_b == b).clicked() && showing_b != b {
                    swap_to = Some(b);
                }
            }
            if self.ab.contains_key(&key) {
                let label = if showing_b { strings.ab_copy_to_a } else { strings.ab_copy_to_b };
                if widgets::button(ui, label, ButtonKind::Normal).clicked() {
                    copy = true;
                }
            }
        });
        if let Some(b) = swap_to {
            // The other version, or for the first B a copy of what is there.
            let other = self.ab.get(&key).map_or_else(|| current.clone(), |ab| ab.other.clone());
            if let Some(slot) = core.fx_mut(id).and_then(|chain| chain.slots.iter_mut().find(|slot| slot.id == slot_id)) {
                slot.effect = other;
                core.commit();
            }
            self.ab.insert(key, AbState { other: current, showing_b: b });
        } else if copy && let Some(ab) = self.ab.get_mut(&key) {
            ab.other = current;
        }
    }

    /// The editor of one effect in the chain of `id`. Its name, the way back
    /// to the chain and its on/off switch are in the window's title bar.
    pub(super) fn effect_popup(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings, id: Id, slot_id: u64) {
        let ctx = ui.ctx().clone();
        let found = core.fx(id).and_then(|chain: &ChainSpec| {
            chain.slots.iter().position(|slot| slot.id == slot_id).map(|index| (index, chain.slots[index].clone()))
        });
        let Some((index, mut slot)) = found else {
            // The effect is gone (removed, or its line was).
            self.pane.close = true;
            return;
        };
        if matches!(slot.effect, Effect::Eq(_)) {
            self.eq_popup(ui, core, strings, id, slot_id);
            return;
        }
        if matches!(slot.effect, Effect::Soundboard(_)) {
            self.soundboard_popup(ui, core, strings, id, slot_id);
            return;
        }
        let original = slot.clone();
        let accent = core.color_index_of(id).map_or(theme::col().control, theme::palette);

        // A noise print that was asked for: has the suppressor finished it?
        if let Effect::Denoise(spec) = &mut slot.effect
            && spec.learn
        {
            let found = core.take_findings(id).into_iter().find(|(slot, _)| *slot == slot_id);
            match (self.pane.learn_since, found) {
                // A request left behind by an earlier visit: whatever was
                // measured since then was not measured in a silence the user
                // chose, so it is not a print.
                (None, _) => spec.learn = false,
                (Some(_), Some((_, print))) => {
                    spec.print = print;
                    spec.use_print = true;
                    spec.learn = false;
                    self.pane.learn_since = None;
                }
                (Some(since), None) if since.elapsed() > std::time::Duration::from_secs(6) => {
                    // Nothing runs down this line, so there was nothing to hear.
                    spec.learn = false;
                    self.pane.learn_since = None;
                    self.pane.learn_failed = true;
                }
                (Some(_), None) => {}
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        // A print captured by the spectral curve: it arrives once the effect
        // has heard that the capture stopped.
        if let Effect::Spectral(spec) = &mut slot.effect
            && !spec.learn
            && let Some(since) = self.pane.learn_since
        {
            if let Some((_, print)) = core.take_findings(id).into_iter().find(|(slot, _)| *slot == slot_id) {
                spec.print = print;
                self.pane.learn_since = None;
            } else if since.elapsed() > std::time::Duration::from_secs(3) {
                // Nothing ran down this line while capturing.
                self.pane.learn_since = None;
                self.pane.learn_failed = true;
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        self.body(ui, |app, ui| {
            app.read_reduction(ui, core, id);
            // Levels in and out, and each band's reduction, for the effects
            // that show them.
            let levels = match slot.effect {
                Effect::Compressor(_) | Effect::Multiband(_) | Effect::Gate(_) | Effect::VoiceSynth(_) | Effect::Meter(_) if slot.enabled => app.read_readings(ui, core, id, index),
                _ => Readings::default(),
            };
            // The spectral curve draws what passes through it, and so do the
            // effects whose windows show what comes out.
            let spectrum = match slot.effect {
                Effect::Spectral(_) | Effect::Strip(_) | Effect::Amp(_) | Effect::Modulation(_) | Effect::VoiceSynth(_) if slot.enabled => live_spectrum(ui, core, id, slot_id, index),
                _ => None,
            };
            egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);

                let on = slot.enabled;
                let hint = match &slot.effect {
                    Effect::Denoise(_) => strings.hint_denoise,
                    Effect::Declick(_) => strings.hint_declick,
                    Effect::Pitch(_) => strings.hint_pitch,
                    Effect::Strip(_) => strings.hint_strip,
                    Effect::Tape(_) => strings.hint_tape,
                    Effect::Amp(_) => strings.hint_amp,
                    Effect::Modulation(_) => strings.hint_modulation,
                    Effect::VoiceSynth(_) => strings.hint_voice_synth,
                    Effect::Reverb(_) => strings.hint_reverb,
                    Effect::Gate(_) => strings.hint_gate,
                    Effect::Compressor(spec) if is_deesser(spec) => strings.hint_deesser,
                    Effect::Compressor(_) => strings.hint_compressor,
                    Effect::Multiband(_) => strings.hint_multiband,
                    Effect::Leveller(_) => strings.hint_leveller,
                    Effect::Echo(_) => strings.hint_echo,
                    Effect::Delay(_) => strings.hint_delay,
                    Effect::Limiter(_) => strings.hint_limiter,
                    Effect::Meter(_) => strings.hint_meter,
                    Effect::Stereo(_) => strings.hint_stereo,
                    Effect::Spectral(_) => strings.hint_spectral,
                    Effect::Convolve(_) => strings.hint_convolve,
                    Effect::Script(_) => strings.hint_script,
                    Effect::Eq(_) | Effect::Plugin(_) | Effect::Soundboard(_) | Effect::Voice(_) => "",
                };
                // The explanation is a hint: whoever switched hints off knows it.
                // (A voice's stands under its tabs: each has its own.)
                let hints = core.config.settings.hints;
                if hints && !matches!(slot.effect, Effect::Voice(_)) {
                    ui.label(egui::RichText::new(hint).font(theme::text(11.5)).color(theme::col().text_dim));
                }
                ui.add_space(4.0);

                // How much the effect is turning the sound down right now.
                // An echo only adds, and channel tools and a drawn equaliser turn
                // nothing down by themselves: they have nothing to show here.
                let reduction = if slot.enabled { app.pane.reduction.get(index).copied().unwrap_or(0.0) } else { 0.0 };
                let silent_meter = match &slot.effect {
                    Effect::VoiceSynth(_) | Effect::Meter(_) => true,
                    Effect::Amp(_) | Effect::Echo(_) | Effect::Reverb(_) | Effect::Modulation(_) | Effect::Delay(_) | Effect::Stereo(_) | Effect::Convolve(_) | Effect::Script(_) | Effect::Pitch(_) | Effect::Voice(_) | Effect::Tape(_) => true,
                    Effect::Spectral(spec) => !spec.gate.on && !spec.compressor.on && !spec.subtract.on,
                    _ => false,
                };
                if !silent_meter {
                    app.pane.meters = true;
                    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                    // Laid out like the rows of sliders below it.
                    let (_, columns, value_box) = row_columns(bar);
                    ui.painter().text(bar.left_center(), Align2::LEFT_CENTER, strings.fx_reduction, theme::text(12.0), theme::col().text_dim);
                    let track = Rect::from_min_max(pos2(columns.left(), bar.center().y - 3.0), pos2(columns.right(), bar.center().y + 3.0));
                    ui.painter().rect_filled(track, CornerRadius::same(3), theme::col().track);
                    const FULL_SCALE_DB: f32 = 30.0;
                    let filled = track.width() * (reduction / FULL_SCALE_DB).clamp(0.0, 1.0);
                    if filled > 0.5 {
                        let part = Rect::from_min_max(pos2(track.right() - filled, track.top()), track.max);
                        ui.painter().rect_filled(part, CornerRadius::same(3), theme::col().warning);
                    }
                    let text = if reduction < 0.05 { format!("0 {}", strings.db) } else { format!("−{reduction:.1} {}", strings.db) };
                    ui.painter().text(pos2(value_box.right() - 8.0, bar.center().y), Align2::RIGHT_CENTER, text, theme::text(12.0), theme::col().text_dim);
                    ui.add_space(4.0);
                }

                let db = |value: f32| format!("{value:.1} {}", strings.db);
                let signed_db = |value: f32| format!("{value:+.1} {}", strings.db);
                let ms = |value: f32| milliseconds(value, strings);
                let or_off = |value: f32, text: String| if value <= 0.0 { strings.off.to_owned() } else { text };
                match &mut slot.effect {
                    Effect::Denoise(spec) => {
                        let d = DenoiseSpec::default();
                        let text = format!("−{:.0} {}", spec.reduction_db, strings.db);
                        param(ui, accent, strings.p_reduction, &mut spec.reduction_db, d.reduction_db, (0.0, DenoiseSpec::MAX_REDUCTION_DB), Scale::Linear(1.0), &text);
                        let text = signed_db(spec.bias_db);
                        param(ui, accent, strings.p_bias, &mut spec.bias_db, d.bias_db, (-6.0, 12.0), Scale::Linear(0.5), &text);
                        let text = or_off(spec.pause_db, format!("−{:.0} {}", spec.pause_db, strings.db));
                        param(ui, accent, strings.p_pause, &mut spec.pause_db, d.pause_db, (0.0, DenoiseSpec::MAX_REDUCTION_DB), Scale::Linear(1.0), &text);
                        let text = ms(spec.hold_ms);
                        param(ui, accent, strings.p_hold, &mut spec.hold_ms, d.hold_ms, (20.0, 3000.0), Scale::Log, &text);

                        // The noise print: measured once, removed exactly.
                        ui.add_space(6.0);
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
                        ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.print_title, theme::text(12.0), theme::col().text_dim);
                        if spec.has_print() {
                            print_plot(ui, &spec.print, if spec.use_print { accent } else { theme::col().text_faint });
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            let (label, kind) = match (spec.learn, spec.has_print()) {
                                (true, _) => (strings.print_listening, ButtonKind::Primary),
                                (false, true) => (strings.print_retake, ButtonKind::Normal),
                                (false, false) => (strings.print_take, ButtonKind::Normal),
                            };
                            if widgets::button(ui, label, kind).on_hover_text(strings.print_take_hint).clicked() {
                                spec.learn = !spec.learn;
                                app.pane.learn_since = spec.learn.then(std::time::Instant::now);
                                app.pane.learn_failed = false;
                                // Anything measured before this click is stale.
                                core.take_findings(id);
                            }
                            if spec.has_print() {
                                widgets::toggle_chip(ui, strings.print_use, &mut spec.use_print).on_hover_text(strings.print_use_hint);
                                if widgets::button(ui, strings.print_forget, ButtonKind::Normal).clicked() {
                                    spec.print.clear();
                                    spec.use_print = false;
                                }
                            }
                        });
                        if app.pane.learn_failed {
                            ui.add(egui::Label::new(egui::RichText::new(strings.print_failed).font(theme::text(12.0)).color(theme::col().warning)).wrap());
                        }
                    }
                    Effect::Declick(spec) => {
                        let d = DeclickSpec::default();
                        let text = format!("{:.0}%", spec.sensitivity * 100.0);
                        param(ui, accent, strings.p_sensitivity, &mut spec.sensitivity, d.sensitivity, (0.0, DeclickSpec::MAX_SENSITIVITY), Scale::Percent(0.01), &text);
                        let text = or_off(spec.depth_db, format!("−{:.0} {}", spec.depth_db, strings.db));
                        param(ui, accent, strings.p_depth, &mut spec.depth_db, d.depth_db, (0.0, DeclickSpec::MAX_DEPTH_DB), Scale::Linear(1.0), &text);
                    }
                    Effect::Gate(spec) => {
                        let d = GateSpec::default();
                        let text = db(spec.threshold_db);
                        param(ui, accent, strings.p_threshold, &mut spec.threshold_db, d.threshold_db, (-90.0, 0.0), Scale::Linear(0.5), &text);
                        let text = if spec.range_db <= GateSpec::MIN_RANGE_DB { strings.p_silence.to_owned() } else { db(spec.range_db) };
                        param(ui, accent, strings.p_range, &mut spec.range_db, d.range_db, (GateSpec::MIN_RANGE_DB, 0.0), Scale::Linear(1.0), &text);
                        let text = ms(spec.attack_ms);
                        param(ui, accent, strings.p_attack, &mut spec.attack_ms, d.attack_ms, (0.1, 200.0), Scale::Log, &text);
                        let text = or_off(spec.hold_ms, ms(spec.hold_ms));
                        param(ui, accent, strings.p_hold, &mut spec.hold_ms, d.hold_ms, (5.0, 3000.0), Scale::LogOrOff, &text);
                        let text = ms(spec.release_ms);
                        param(ui, accent, strings.p_release, &mut spec.release_ms, d.release_ms, (5.0, 3000.0), Scale::Log, &text);
                        let text = db(spec.hysteresis_db);
                        param(ui, accent, strings.p_hysteresis, &mut spec.hysteresis_db, d.hysteresis_db, (0.0, 24.0), Scale::Linear(0.5), &text);
                        let text = or_off(spec.lookahead_ms, ms(spec.lookahead_ms));
                        param(ui, accent, strings.p_preopen, &mut spec.lookahead_ms, d.lookahead_ms, (0.2, linemix_engine::fx::MAX_PRECOMP_MS), Scale::LogOrOff, &text);
                        let text = if spec.rms_ms <= 0.0 { strings.p_peaks.to_owned() } else { ms(spec.rms_ms) };
                        param(ui, accent, strings.p_rms, &mut spec.rms_ms, d.rms_ms, (0.5, 1000.0), Scale::LogOrOff, &text);
                        let text = or_off(spec.detector_hp_hz, hertz(spec.detector_hp_hz, strings));
                        param(ui, accent, strings.p_detector_from, &mut spec.detector_hp_hz, d.detector_hp_hz, (20.0, 20000.0), Scale::LogOrOff, &text);
                        let text = or_off(spec.detector_lp_hz, hertz(spec.detector_lp_hz, strings));
                        param(ui, accent, strings.p_detector_to, &mut spec.detector_lp_hz, d.detector_lp_hz, (20.0, 20000.0), Scale::LogOrOff, &text);
                        let text = if spec.dry_db <= GateSpec::DRY_OFF_DB { strings.off.to_owned() } else { signed_db(spec.dry_db) };
                        param(ui, accent, strings.p_dry, &mut spec.dry_db, d.dry_db, (GateSpec::DRY_OFF_DB, 12.0), Scale::Linear(0.5), &text);
                        ui.add_space(2.0);
                        gate_level_row(ui, levels.detector, spec, accent, strings);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            widgets::toggle_chip(ui, strings.p_invert, &mut spec.invert).on_hover_text(strings.p_invert_hint);
                            widgets::toggle_chip(ui, strings.p_listen_detector, &mut spec.listen_detector).on_hover_text(strings.p_listen_detector_gate_hint);
                        });
                        key_row(ui, core, strings, &mut spec.key, id, KeyUse::Gate { inverted: spec.invert });
                    }
                    Effect::Stereo(spec) => {
                        let d = StereoSpec::default();
                        *spec = spec.sanitised();
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                        ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.p_take, theme::text(12.0), theme::col().text_dim);
                        let takes = [Take::Both, Take::Left, Take::Right];
                        let chosen = takes.iter().position(|take| *take == spec.take).unwrap_or(0);
                        if let Some(choice) = widgets::segmented(ui, &[strings.take_both, strings.take_left, strings.take_right], chosen) {
                            spec.take = takes[choice];
                        }
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            let switches: [(&str, &str, &mut bool); 3] = [
                                (strings.p_swap, strings.p_swap_hint, &mut spec.swap),
                                (strings.p_invert_left, strings.p_invert_side_hint, &mut spec.invert_left),
                                (strings.p_invert_right, strings.p_invert_side_hint, &mut spec.invert_right),
                            ];
                            for (label, hint, value) in switches {
                                widgets::toggle_chip(ui, label, value).on_hover_text(hint);
                            }
                        });
                        ui.add_space(2.0);
                        let text = match spec.balance {
                            pan if pan.abs() < 0.005 => strings.pan_centre.to_owned(),
                            pan if pan < 0.0 => format!("{} {:.0}%", strings.pan_left, -pan * 100.0),
                            pan => format!("{} {:.0}%", strings.pan_right, pan * 100.0),
                        };
                        param(ui, accent, strings.p_pan, &mut spec.balance, d.balance, (-1.0, 1.0), Scale::Percent(0.01), &text);
                        let text = if spec.width < 0.005 { strings.width_mono.to_owned() } else { format!("{:.0}%", spec.width * 100.0) };
                        param(ui, accent, strings.p_width, &mut spec.width, d.width, (0.0, 2.0), Scale::Percent(0.01), &text);
                        let text = if spec.crossfeed <= 0.0 { strings.off.to_owned() } else { format!("{:.0}%", spec.crossfeed * 100.0) };
                        param(ui, accent, strings.p_crossfeed, &mut spec.crossfeed, d.crossfeed, (0.0, 1.0), Scale::Percent(0.01), &text);
                        if spec.crossfeed > 0.0 {
                            let text = format!("{:.2} {}", spec.crossfeed_delay_ms, strings.ms);
                            param(ui, accent, strings.p_crossfeed_delay, &mut spec.crossfeed_delay_ms, d.crossfeed_delay_ms, CROSSFEED_DELAY_RANGE_MS, Scale::Log, &text);
                            let text = hertz(spec.crossfeed_hz, strings);
                            param(ui, accent, strings.p_crossfeed_cutoff, &mut spec.crossfeed_hz, d.crossfeed_hz, CROSSFEED_CUTOFF_RANGE_HZ, Scale::Log, &text);
                        }
                        let text = if spec.widen <= 0.0 { strings.off.to_owned() } else { format!("{:.0}%", spec.widen * 100.0) };
                        param(ui, accent, strings.p_widen, &mut spec.widen, d.widen, (0.0, 1.0), Scale::Percent(0.01), &text);
                        if spec.widen > 0.0 {
                            let text = ms(spec.widen_ms);
                            param(ui, accent, strings.p_widen_time, &mut spec.widen_ms, d.widen_ms, WIDEN_RANGE_MS, Scale::Log, &text);
                            ui.horizontal(|ui| {
                                widgets::toggle_chip(ui, strings.p_widen_smooth, &mut spec.widen_smooth).on_hover_text(strings.p_widen_smooth_hint);
                            });
                        }
                        // Bass in mono, and, while something is widened,
                        // holding the widening back for mono.
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            let mut bass = spec.mono_below_hz > 0.0;
                            if widgets::toggle_chip(ui, strings.p_mono_bass, &mut bass).on_hover_text(strings.p_mono_bass_hint).changed() {
                                spec.mono_below_hz = if bass { MONO_BASS_HZ } else { 0.0 };
                            }
                            if spec.width > 1.0 || spec.widen > 0.0 {
                                widgets::toggle_chip(ui, strings.p_mono_safe, &mut spec.mono_safe).on_hover_text(strings.p_mono_safe_hint);
                            }
                        });
                        if spec.mono_below_hz > 0.0 {
                            let text = hertz(spec.mono_below_hz, strings);
                            param(ui, accent, strings.p_mono_below, &mut spec.mono_below_hz, MONO_BASS_HZ, MONO_BASS_RANGE_HZ, Scale::Log, &text);
                        }
                        let delay = |value: f32| if value <= 0.0 { strings.off.to_owned() } else { format!("{value:.1} {}", strings.ms) };
                        let text = delay(spec.delay_left_ms);
                        param(ui, accent, strings.p_delay_left, &mut spec.delay_left_ms, d.delay_left_ms, (0.0, MAX_CHANNEL_DELAY_MS), Scale::Linear(0.1), &text);
                        let text = delay(spec.delay_right_ms);
                        param(ui, accent, strings.p_delay_right, &mut spec.delay_right_ms, d.delay_right_ms, (0.0, MAX_CHANNEL_DELAY_MS), Scale::Linear(0.1), &text);
                        let text = signed_db(spec.gain_db);
                        param(ui, accent, strings.p_master_gain, &mut spec.gain_db, d.gain_db, (-24.0, 24.0), Scale::Linear(0.5), &text);
                    }
                    Effect::Script(spec) => match script_info(&spec.path) {
                        Err(reason) => {
                            let text = format!("{}: {}", strings.script_failed, script_reason(&reason, strings));
                            ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(12.5)).color(theme::col().warning)).wrap());
                        }
                        Ok(info) => {
                            // The file was saved again with a mistake: what
                            // plays is the version before it, and why.
                            if let Some(problem) = linemix_engine::fx::script_problem(&spec.path) {
                                let text = format!("{} {}", strings.script_saved_broken, script_reason(&problem, strings));
                                ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(12.5)).color(theme::col().warning)).wrap());
                            }
                            // One value for each slider the file has.
                            if spec.values.len() != info.sliders.len() {
                                let mut values: Vec<f32> = info.sliders.iter().map(|slider| slider.default).collect();
                                for (value, saved) in values.iter_mut().zip(&spec.values) {
                                    *value = *saved;
                                }
                                spec.values = values;
                            }
                            let mut shown = 0;
                            for (index, slider) in info.sliders.iter().enumerate() {
                                if slider.hidden || slider.max <= slider.min {
                                    continue;
                                }
                                shown += 1;
                                let value = &mut spec.values[index];
                                *value = if value.is_finite() { value.clamp(slider.min, slider.max) } else { reset_target(slider.default, (slider.min, slider.max)) };
                                let step = if slider.step > 0.0 { slider.step } else { (slider.max - slider.min) / 1000.0 };
                                let text = if slider.choices.is_empty() {
                                    let decimals = if step >= 1.0 { 0 } else if step >= 0.1 { 1 } else if step >= 0.01 { 2 } else { 3 };
                                    format!("{:.*}", decimals, *value)
                                } else {
                                    let position = ((*value - slider.min) / step.max(1e-6)).round().max(0.0) as usize;
                                    slider.choices.get(position).cloned().unwrap_or_else(|| format!("{:.0}", *value))
                                };
                                // Long names give way to the slider.
                                let name: String = if slider.name.chars().count() > 24 {
                                    slider.name.chars().take(23).chain(std::iter::once('…')).collect()
                                } else {
                                    slider.name.clone()
                                };
                                ui.push_id(index, |ui| param(ui, accent, &name, value, slider.default, (slider.min, slider.max), Scale::Linear(step), &text))
                                    .response
                                    .on_hover_text(&slider.name);
                            }
                            if shown == 0 {
                                ui.label(egui::RichText::new(strings.script_no_sliders).font(theme::text(12.0)).color(theme::col().text_dim));
                            }
                        }
                    },
                    Effect::Convolve(spec) => {
                        if impulse_panel(ui, app, accent, strings, spec) && app.import.is_none() {
                            let owner_window = app.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
                            app.import = Some(PendingImport { owner: id, kind: FileKind::Impulse, replace: Some(slot_id), answer: import::pick_file(owner_window, FileKind::Impulse) });
                        }
                    }
                    Effect::Strip(spec) => strip_panel(ui, app, accent, strings, spec, spectrum.as_ref()),
                    Effect::Meter(_) => {
                        if meter_panel(ui, accent, strings, &levels.loudness.unwrap_or_default()) {
                            core.start_over(id, slot_id);
                            // Shown as started over at once, not when the
                            // line next measures.
                            app.pane.readings.loudness = Some(Loudness::default());
                        }
                    }
                    Effect::Tape(spec) => {
                        let d = TapeSpec::default();
                        *spec = spec.sanitised();
                        let text = format!("{:.0}%", spec.drive * 100.0);
                        param(ui, accent, strings.p_tape_drive, &mut spec.drive, d.drive, (0.0, 1.0), Scale::Percent(0.01), &text);
                        let text = format!("{:.0}%", spec.mix * 100.0);
                        param(ui, accent, strings.p_tape_mix, &mut spec.mix, d.mix, (0.0, 1.0), Scale::Percent(0.01), &text);
                    }
                    Effect::Amp(spec) => {
                        live_plot(ui, accent, None, spectrum.as_ref());
                        amp_panel(ui, app, accent, strings, spec)
                    }
                    Effect::Modulation(spec) => {
                        live_plot(ui, accent, None, spectrum.as_ref());
                        modulation_panel(ui, accent, strings, spec)
                    }
                    Effect::VoiceSynth(spec) => {
                        note_strip(ui, accent, strings, &levels, (id, slot_id));
                        voice_synth_panel(ui, app, accent, strings, spec, on)
                    }
                    Effect::Reverb(spec) => {
                        let d = ReverbSpec::default();
                        *spec = spec.sanitised();
                        widgets::section(ui, strings.fx_presets);
                        let active = spec.preset();
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(8.0);
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for preset in ReverbPreset::ALL {
                                let mut chosen = active == Some(preset);
                                if widgets::toggle_chip(ui, reverb_preset_name(preset, strings), &mut chosen).clicked() {
                                    *spec = ReverbSpec { wet_db: spec.wet_db, dry_db: spec.dry_db, ..preset.spec() };
                                }
                            }
                        });
                        ui.add_space(4.0);
                        let text = format!("{:.0}%", spec.size * 100.0);
                        param(ui, accent, strings.p_reverb_size, &mut spec.size, d.size, ReverbSpec::SIZE_RANGE, Scale::Percent(0.01), &text);
                        let text = format!("{:.2} {}", spec.decay_seconds, strings.impulse_seconds);
                        param(ui, accent, strings.p_reverb_decay, &mut spec.decay_seconds, d.decay_seconds, ReverbSpec::DECAY_RANGE, Scale::Log, &text);
                        let text = format!("{:.0}%", spec.damping * 100.0);
                        param(ui, accent, strings.p_reverb_damping, &mut spec.damping, d.damping, (0.0, 1.0), Scale::Percent(0.01), &text);
                        let text = ms(spec.pre_delay_ms);
                        param(ui, accent, strings.p_reverb_pre_delay, &mut spec.pre_delay_ms, d.pre_delay_ms, (0.0, ReverbSpec::MAX_PRE_DELAY_MS), Scale::Linear(0.5), &text);
                        let text = format!("{:.0}%", spec.width * 100.0);
                        param(ui, accent, strings.p_width, &mut spec.width, d.width, (0.0, 1.5), Scale::Percent(0.01), &text);
                        let level = |db| if db <= ReverbSpec::OFF_DB { strings.off.to_owned() } else { signed_db(db) };
                        let text = level(spec.wet_db);
                        param(ui, accent, strings.p_reverb_wet, &mut spec.wet_db, d.wet_db, ReverbSpec::LEVEL_RANGE, Scale::Linear(0.5), &text);
                        let text = level(spec.dry_db);
                        param(ui, accent, strings.p_dry, &mut spec.dry_db, d.dry_db, ReverbSpec::LEVEL_RANGE, Scale::Linear(0.5), &text);
                    }
                    Effect::Voice(spec) => voice_panel(ui, accent, strings, spec, on.then(|| app.pane.load.get(index).copied().flatten()).flatten(), hints),
                    Effect::Pitch(spec) => {
                        let d = PitchSpec::default();
                        *spec = spec.sanitised();
                        let shift = format!("{:+.1}", spec.semitones).replace('-', "\u{2212}");
                        param(ui, accent, strings.p_pitch, &mut spec.semitones, d.semitones, (-MAX_SEMITONES, MAX_SEMITONES), Scale::Linear(0.1), &shift);
                        // A few voices to start from, one click each.
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(8.0);
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for (label, semitones) in [
                                (strings.pitch_emperor, -5.0f32),
                                (strings.pitch_giant, -9.0),
                                (strings.pitch_gnome, 6.0),
                                (strings.pitch_chipmunk, 12.0),
                                (strings.pitch_as_is, 0.0),
                            ] {
                                let mut chosen = (spec.semitones - semitones).abs() < 0.05;
                                let text = if semitones == 0.0 { label.to_owned() } else { format!("{label} {semitones:+.0}").replace('-', "\u{2212}") };
                                if widgets::toggle_chip(ui, &text, &mut chosen).clicked() {
                                    spec.semitones = semitones;
                                }
                            }
                        });
                        ui.add_space(4.0);
                        let mix = format!("{:.0}%", spec.mix * 100.0);
                        param(ui, accent, strings.p_pitch_mix, &mut spec.mix, d.mix, (0.0, 1.0), Scale::Percent(0.01), &mix);
                        let window = ms(spec.window_ms);
                        param(ui, accent, strings.p_pitch_window, &mut spec.window_ms, d.window_ms, (MIN_WINDOW_MS, MAX_WINDOW_MS), Scale::Linear(1.0), &window);
                        ui.add(egui::Label::new(egui::RichText::new(strings.p_pitch_window_hint).font(theme::text(11.5)).color(theme::col().text_faint)).wrap());
                    }
                    Effect::Delay(spec) => {
                        let d = DelaySpec::default();
                        let time = |value: f32| if value <= 0.0 { strings.off.to_owned() } else { ms(value) };
                        let label = if spec.linked { strings.p_delay_time } else { strings.p_delay_left };
                        let text = time(spec.left_ms);
                        param(ui, accent, label, &mut spec.left_ms, d.left_ms, (1.0, MAX_DELAY_MS), Scale::LogOrOff, &text);
                        if spec.linked {
                            spec.right_ms = spec.left_ms;
                        } else {
                            let text = time(spec.right_ms);
                            param(ui, accent, strings.p_delay_right, &mut spec.right_ms, d.right_ms, (1.0, MAX_DELAY_MS), Scale::LogOrOff, &text);
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            widgets::toggle_chip(ui, strings.p_delay_linked, &mut spec.linked).on_hover_text(strings.p_delay_linked_hint);
                        });
                    }
                    Effect::Spectral(spec) => {
                        let learning = spec.learn;
                        *spec = spec.sanitised();
                        // 1. The sections in the order they work: each shown by
                        // a click, switched on and off by its own switch, and
                        // moved along the line by dragging.
                        section_chain(ui, spec, accent, strings);
                        let view = spec.view;
                        let d = SpectralSection::resting(view);
                        // A section that is off switches itself on when it is changed.
                        let before = spec.section(view).clone();
                        let mut reset = false;
                        ui.add_space(6.0);
                        // 2. The section shown, all of it in one frame: its
                        // line, what the line means here, its own dials.
                        egui::Frame::new()
                            .fill(theme::col().raised)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                // Noise reduction with nothing recorded does
                                // nothing at all: said first, with the button.
                                if view == SpectralMode::Subtract && !spec.has_print() && !learning {
                                    ui.add(egui::Label::new(egui::RichText::new(strings.subtract_no_print).font(theme::text(12.5)).color(theme::col().warning)).wrap());
                                }
                                if view == SpectralMode::Subtract {
                                    // The print: captured for as long as wanted,
                                    // averaged, then shaped by hand on the curve.
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                        // Bright until there is a print: without one this
                                        // mode does nothing, so recording is the first step.
                                        let (label, kind) = if learning {
                                            (strings.print_capture_stop, ButtonKind::Primary)
                                        } else if spec.has_print() {
                                            (strings.print_capture_start, ButtonKind::Normal)
                                        } else {
                                            (strings.print_capture_start, ButtonKind::Primary)
                                        };
                                        if widgets::button(ui, label, kind).on_hover_text(strings.print_capture_hint).clicked() {
                                            spec.learn = !learning;
                                            app.pane.learn_failed = false;
                                            if spec.learn {
                                                // Anything measured before this click is stale.
                                                core.take_findings(id);
                                                app.pane.learn_since = None;
                                            } else {
                                                // The print arrives once the effect has heard the stop.
                                                app.pane.learn_since = Some(std::time::Instant::now());
                                            }
                                        }
                                        if spec.has_print() && !learning && widgets::button(ui, strings.print_reset, ButtonKind::Normal).clicked() {
                                            spec.print.clear();
                                        }
                                    });
                                    if learning {
                                        ui.label(egui::RichText::new(strings.print_listening).font(theme::text(12.0)).color(accent));
                                    }
                                    if app.pane.learn_failed {
                                        ui.add(egui::Label::new(egui::RichText::new(strings.print_failed).font(theme::text(12.0)).color(theme::col().warning)).wrap());
                                    }
                                }
                                let picked = curve_plot(ui, spec, accent, spectrum.as_ref());
                                let meaning = match view {
                                    SpectralMode::Eq => strings.spectral_line_eq,
                                    SpectralMode::Gate => strings.gate_help,
                                    SpectralMode::Compressor => strings.spectral_line_compressor,
                                    SpectralMode::Subtract => strings.subtract_help,
                                };
                                ui.label(egui::RichText::new(meaning).font(theme::text(12.0)).color(theme::col().text_dim));
                                ui.label(egui::RichText::new(strings.curve_help).font(theme::text(11.0)).color(theme::col().text_faint));
                                if let Some(index) = picked {
                                    curve_point_rows(ui, spec, index, accent, strings);
                                }
                                let section = spec.section_mut(view);
                                match view {
                                    SpectralMode::Eq => {}
                                    SpectralMode::Gate => {
                                        let text = if section.range_db <= -99.5 { strings.p_silence.to_owned() } else { db(section.range_db) };
                                        param(ui, accent, strings.p_range, &mut section.range_db, d.range_db, (-100.0, 0.0), Scale::Linear(1.0), &text);
                                        let text = or_off(section.hold_ms, ms(section.hold_ms));
                                        param(ui, accent, strings.p_hold, &mut section.hold_ms, d.hold_ms, (5.0, 3000.0), Scale::LogOrOff, &text);
                                        let text = db(section.hysteresis_db);
                                        param(ui, accent, strings.p_hysteresis, &mut section.hysteresis_db, d.hysteresis_db, (0.0, 24.0), Scale::Linear(0.5), &text);
                                    }
                                    SpectralMode::Compressor => {
                                        let text = format!("{:.1}:1", section.ratio);
                                        param(ui, accent, strings.p_ratio, &mut section.ratio, d.ratio, (1.0, 30.0), Scale::Log, &text);
                                    }
                                    SpectralMode::Subtract => {
                                        let text = format!("{:.0}%", section.amount * 100.0);
                                        param(ui, accent, strings.p_amount, &mut section.amount, d.amount, (0.0, 4.0), Scale::Percent(0.05), &text);
                                        let text = if section.range_db <= -99.5 { strings.p_silence.to_owned() } else { db(section.range_db) };
                                        param(ui, accent, strings.p_subtract_floor, &mut section.range_db, d.range_db, (-100.0, 0.0), Scale::Linear(1.0), &text);
                                    }
                                }
                                if view != SpectralMode::Eq {
                                    let text = ms(section.attack_ms.max(0.1));
                                    param(ui, accent, strings.p_attack, &mut section.attack_ms, d.attack_ms, (0.5, 500.0), Scale::Log, &text);
                                    let text = ms(section.release_ms);
                                    param(ui, accent, strings.p_release, &mut section.release_ms, d.release_ms, (5.0, 5000.0), Scale::Log, &text);
                                }
                                ui.add_space(2.0);
                                if widgets::button(ui, strings.spectral_reset_section, ButtonKind::Normal).clicked() {
                                    // This section back to where it starts, on or
                                    // off as it was. A noise print took a
                                    // recording to make: it stays.
                                    let section = spec.section_mut(view);
                                    *section = SpectralSection { on: section.on, ..SpectralSection::resting(view) };
                                    reset = true;
                                }
                            });
                        if !before.on && !reset && *spec.section(view) != before {
                            spec.section_mut(view).on = true;
                        }
                        // 3. What holds for every section.
                        ui.add_space(6.0);
                        widgets::section(ui, strings.spectral_common);
                        let text = signed_db(spec.gain_db);
                        param(ui, accent, strings.p_master_gain, &mut spec.gain_db, 0.0, (-24.0, 24.0), Scale::Linear(0.5), &text);
                        ui.horizontal(|ui| {
                            widgets::toggle_chip(ui, strings.p_smooth, &mut spec.smooth).on_hover_text(strings.p_smooth_hint);
                        });
                        // How long the frames are, and what that buys and costs.
                        let sizes = SpectralSize::ALL;
                        let names: Vec<String> = sizes.iter().map(|size| format!("{:.0} {}", size.seconds() * 1000.0, strings.ms)).collect();
                        let names: Vec<&str> = names.iter().map(String::as_str).collect();
                        let chosen = sizes.iter().position(|size| *size == spec.size).unwrap_or(0);
                        if let Some(choice) = choice_param(ui, strings.p_spectral_size, strings.p_spectral_size_hint, &names, chosen) {
                            spec.size = sizes[choice];
                        }
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
                        let cost = format!(
                            "{} {:.0} {}  ·  {} {:.1} {}",
                            strings.spectral_resolution,
                            spec.size.resolution_hz(),
                            strings.hz,
                            strings.spectral_delay,
                            spec.latency_ms(),
                            strings.ms
                        );
                        ui.painter().text(row.right_center(), Align2::RIGHT_CENTER, cost, theme::text(11.5), theme::col().text_dim);
                    }
                    Effect::Leveller(spec) => {
                        let d = LevellerSpec::default();
                        // As the ear hears, the target and the floor are loudness.
                        let level = |value: f32| if spec.loudness { format!("{value:.1} LUFS") } else { db(value) };
                        let text = level(spec.target_db);
                        param(ui, accent, strings.p_target, &mut spec.target_db, d.target_db, (-50.0, 0.0), Scale::Linear(0.5), &text);
                        let text = signed_db(spec.max_boost_db);
                        param(ui, accent, strings.p_max_boost, &mut spec.max_boost_db, d.max_boost_db, (0.0, 30.0), Scale::Linear(0.5), &text);
                        let text = format!("−{:.1} {}", spec.max_cut_db, strings.db);
                        param(ui, accent, strings.p_max_cut, &mut spec.max_cut_db, d.max_cut_db, (0.0, 30.0), Scale::Linear(0.5), &text);
                        let text = ms(spec.speed_ms);
                        param(ui, accent, strings.p_speed, &mut spec.speed_ms, d.speed_ms, (50.0, 10000.0), Scale::Log, &text);
                        let text = level(spec.floor_db);
                        param(ui, accent, strings.p_floor, &mut spec.floor_db, d.floor_db, (-90.0, -10.0), Scale::Linear(1.0), &text);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            widgets::toggle_chip(ui, strings.p_loudness, &mut spec.loudness).on_hover_text(strings.p_loudness_hint);
                        });
                    }
                    Effect::Echo(spec) => {
                        let (d, dt) = (EchoSpec::default(), Tap::default());
                        *spec = spec.sanitised();
                        // Which of the echoes is on the table.
                        let count = spec.taps.len();
                        let index = app.pane.eq_selected.unwrap_or(0).min(count - 1);
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                        ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.p_echo_which, theme::text(12.0), theme::col().text_dim);
                        let names: Vec<String> = spec.taps.iter().map(|tap| ms(tap.time_ms)).collect();
                        let names: Vec<&str> = names.iter().map(String::as_str).collect();
                        if count > 1
                            && let Some(choice) = widgets::segmented(ui, &names, index)
                        {
                            app.pane.eq_selected = Some(choice);
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            if count < MAX_TAPS && widgets::button(ui, strings.echo_add, ButtonKind::Normal).clicked() {
                                // A new echo lands after the longest one, so
                                // that it is heard as a new repeat at once.
                                let longest = spec.taps.iter().map(|tap| tap.time_ms).fold(0.0f32, f32::max);
                                let time_ms = tidy((longest * 1.5).min(linemix_engine::fx::MAX_ECHO_MS));
                                spec.taps.push(Tap { time_ms, ..spec.taps[index] });
                                app.pane.eq_selected = Some(count);
                            }
                            if count > 1 && widgets::button(ui, strings.echo_remove, ButtonKind::Normal).clicked() {
                                spec.taps.remove(index);
                                app.pane.eq_selected = Some(index.min(count - 2));
                            }
                        });
                        let index = app.pane.eq_selected.unwrap_or(0).min(spec.taps.len() - 1);
                        let tap = &mut spec.taps[index];
                        ui.add_space(2.0);
                        let text = ms(tap.time_ms);
                        param(ui, accent, strings.p_echo_time, &mut tap.time_ms, dt.time_ms, (1.0, linemix_engine::fx::MAX_ECHO_MS), Scale::Log, &text);
                        let text = format!("{:.0}%", tap.feedback * 100.0);
                        param(ui, accent, strings.p_echo_feedback, &mut tap.feedback, dt.feedback, (-MAX_FEEDBACK, MAX_FEEDBACK), Scale::Percent(0.01), &text);
                        let text = if tap.level_db <= EchoSpec::OFF_DB { strings.off.to_owned() } else { signed_db(tap.level_db) };
                        param(ui, accent, strings.p_echo_own_level, &mut tap.level_db, dt.level_db, (EchoSpec::OFF_DB, 6.0), Scale::Linear(0.5), &text);
                        let text = match tap.pan {
                            pan if pan.abs() < 0.005 => strings.pan_centre.to_owned(),
                            pan if pan < 0.0 => format!("{} {:.0}%", strings.pan_left, -pan * 100.0),
                            pan => format!("{} {:.0}%", strings.pan_right, pan * 100.0),
                        };
                        param(ui, accent, strings.p_pan, &mut tap.pan, dt.pan, (-1.0, 1.0), Scale::Percent(0.01), &text);
                        let text = match tap.width {
                            width if width.abs() < 0.005 => strings.width_mono.to_owned(),
                            width if width < 0.0 => format!("{} {:.0}%", strings.width_swapped, -width * 100.0),
                            width => format!("{:.0}%", width * 100.0),
                        };
                        param(ui, accent, strings.p_width, &mut tap.width, dt.width, (-1.0, 1.0), Scale::Percent(0.01), &text);
                        let text = or_off(tap.highpass_hz, hertz(tap.highpass_hz, strings));
                        param(ui, accent, strings.p_echo_from, &mut tap.highpass_hz, dt.highpass_hz, (20.0, 20000.0), Scale::LogOrOff, &text);
                        let text = or_off(tap.lowpass_hz, hertz(tap.lowpass_hz, strings));
                        param(ui, accent, strings.p_echo_to, &mut tap.lowpass_hz, dt.lowpass_hz, (20.0, 20000.0), Scale::LogOrOff, &text);
                        // Coarseness grows to the right: from untouched down to two bits.
                        let text = if tap.bits < 2.0 { strings.off.to_owned() } else { format!("{:.0} {}", tap.bits, strings.bits) };
                        param(ui, accent, strings.p_bits, &mut tap.bits, dt.bits, (2.0, 24.0), Scale::Bits, &text);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            widgets::toggle_chip(ui, strings.p_echo_on, &mut tap.enabled).on_hover_text(strings.p_echo_on_hint);
                            widgets::toggle_chip(ui, strings.p_ping_pong, &mut tap.ping_pong).on_hover_text(strings.p_ping_pong_hint);
                        });
                        ui.add_space(2.0);
                        // The tempo helper: the selected echo's time in notes.
                        let text = format!("{:.0} {}", spec.bpm, strings.bpm);
                        param(ui, accent, strings.p_bpm, &mut spec.bpm, d.bpm, (EchoSpec::MIN_BPM, EchoSpec::MAX_BPM), Scale::Linear(1.0), &text);
                        let tempo = ui.scope_id().with("echo-tempo");
                        let (mut taps, mut dotted, mut triplet): (Vec<f64>, bool, bool) = ui.data(|data| data.get_temp(tempo)).unwrap_or_default();
                        let mut note = None;
                        let current = spec.taps[index].time_ms;
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            if widgets::button(ui, strings.tap_tempo, ButtonKind::Normal).on_hover_text(strings.tap_tempo_hint).clicked() {
                                let now = ui.input(|i| i.time);
                                // A pause of more than two seconds starts counting anew.
                                if taps.last().is_some_and(|last| now - last > 2.0) {
                                    taps.clear();
                                }
                                taps.push(now);
                                if taps.len() > 5 {
                                    taps.remove(0);
                                }
                                if let (Some(first), Some(last)) = (taps.first(), taps.last())
                                    && taps.len() >= 2
                                {
                                    let beat = (last - first) / (taps.len() - 1) as f64;
                                    spec.bpm = ((60.0 / beat) as f32).round().clamp(EchoSpec::MIN_BPM, EchoSpec::MAX_BPM);
                                }
                            }
                            for (label, division) in [("1/1", 1.0), ("1/2", 0.5), ("1/4", 0.25), ("1/8", 0.125), ("1/16", 0.0625)] {
                                // Lit when the echo is already at this note.
                                let at_note = (tidy_ms(Tap::note_ms(spec.bpm, division, dotted, triplet)) - current).abs() < 0.06;
                                if widgets::choice_chip(ui, label, at_note).on_hover_text(strings.note_hint).clicked() {
                                    note = Some(division);
                                }
                            }
                            widgets::toggle_chip(ui, strings.note_dotted, &mut dotted);
                            if dotted {
                                triplet = false;
                            }
                            widgets::toggle_chip(ui, strings.note_triplet, &mut triplet);
                            if triplet {
                                dotted = false;
                            }
                        });
                        ui.data_mut(|data| data.insert_temp(tempo, (taps, dotted, triplet)));
                        if let Some(division) = note {
                            let time = Tap::note_ms(spec.bpm, division, dotted, triplet);
                            spec.taps[index].time_ms = tidy_ms(time.min(linemix_engine::fx::MAX_ECHO_MS));
                        }
                        ui.add_space(2.0);
                        let text = if spec.wet_db <= EchoSpec::OFF_DB { strings.off.to_owned() } else { signed_db(spec.wet_db) };
                        param(ui, accent, strings.p_echo_all_level, &mut spec.wet_db, d.wet_db, (EchoSpec::OFF_DB, 6.0), Scale::Linear(0.5), &text);
                        let text = if spec.dry_db <= EchoSpec::OFF_DB { strings.off.to_owned() } else { signed_db(spec.dry_db) };
                        param(ui, accent, strings.p_dry, &mut spec.dry_db, d.dry_db, (EchoSpec::OFF_DB, 6.0), Scale::Linear(0.5), &text);
                        let text = if spec.duck_db <= 0.0 { strings.off.to_owned() } else { format!("\u{2212}{:.0} {}", spec.duck_db, strings.db) };
                        param(ui, accent, strings.p_echo_duck, &mut spec.duck_db, d.duck_db, (0.0, EchoSpec::MAX_DUCK_DB), Scale::Linear(0.5), &text);
                    }
                    Effect::Compressor(spec) => {
                        // A de-esser starts from its own settings, not a compressor's.
                        let d = if is_deesser(spec) { deesser() } else { CompressorSpec::default() };
                        ui.columns(2, |columns| {
                            // Left: the curve, and what shapes it.
                            let ui = &mut columns[0];
                            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                            compressor_plot(ui, spec, &levels, accent, strings);
                            ui.add_space(4.0);
                            let text = db(spec.threshold_db);
                            param(ui, accent, strings.p_threshold, &mut spec.threshold_db, d.threshold_db, (-70.0, 0.0), Scale::Linear(0.5), &text);
                            let text = if spec.ratio >= CompressorSpec::MAX_RATIO { "∞:1".to_owned() } else { format!("{:.1}:1", spec.ratio) };
                            param(ui, accent, strings.p_ratio, &mut spec.ratio, d.ratio, (1.0, CompressorSpec::MAX_RATIO), Scale::Log, &text);
                            let text = db(spec.knee_db);
                            param(ui, accent, strings.p_knee, &mut spec.knee_db, d.knee_db, (0.0, 30.0), Scale::Linear(1.0), &text);
                            let text = signed_db(spec.makeup_db);
                            param(ui, accent, strings.p_makeup, &mut spec.makeup_db, d.makeup_db, (-12.0, 36.0), Scale::Linear(0.5), &text);

                            // Right: how it moves, and what it listens to.
                            let ui = &mut columns[1];
                            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                            let text = ms(spec.attack_ms);
                            param(ui, accent, strings.p_attack, &mut spec.attack_ms, d.attack_ms, (0.05, 500.0), Scale::Log, &text);
                            let text = ms(spec.release_ms);
                            param(ui, accent, strings.p_release, &mut spec.release_ms, d.release_ms, (5.0, 5000.0), Scale::Log, &text);
                            let text = if spec.rms_ms <= 0.0 { strings.p_peaks.to_owned() } else { ms(spec.rms_ms) };
                            param(ui, accent, strings.p_rms, &mut spec.rms_ms, d.rms_ms, (0.5, 1000.0), Scale::LogOrOff, &text);
                            let text = or_off(spec.lookahead_ms, ms(spec.lookahead_ms));
                            param(ui, accent, strings.p_lookahead, &mut spec.lookahead_ms, d.lookahead_ms, (0.2, linemix_engine::fx::MAX_PRECOMP_MS), Scale::LogOrOff, &text);
                            let text = or_off(spec.detector_hp_hz, hertz(spec.detector_hp_hz, strings));
                            param(ui, accent, strings.p_detector_from, &mut spec.detector_hp_hz, d.detector_hp_hz, (20.0, 20000.0), Scale::LogOrOff, &text);
                            let text = or_off(spec.detector_lp_hz, hertz(spec.detector_lp_hz, strings));
                            param(ui, accent, strings.p_detector_to, &mut spec.detector_lp_hz, d.detector_lp_hz, (20.0, 20000.0), Scale::LogOrOff, &text);
                            let text = if spec.dry_db <= CompressorSpec::DRY_OFF_DB { strings.off.to_owned() } else { signed_db(spec.dry_db) };
                            param(ui, accent, strings.p_dry, &mut spec.dry_db, d.dry_db, (CompressorSpec::DRY_OFF_DB, 12.0), Scale::Linear(0.5), &text);
                            let modes = [Oversampling::Off, Oversampling::X2, Oversampling::X4];
                            let chosen = modes.iter().position(|mode| *mode == spec.oversampling).unwrap_or(0);
                            if let Some(choice) = choice_param(ui, strings.p_oversampling, strings.p_oversampling_hint, &[strings.off, "2×", "4×"], chosen) {
                                spec.oversampling = modes[choice];
                            }
                            ui.add_space(6.0);
                            // The switches, as chips.
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                let switches: [(&str, &str, &mut bool); 6] = [
                                    (strings.p_auto_makeup, strings.p_auto_makeup_hint, &mut spec.auto_makeup),
                                    (strings.p_auto_release, strings.p_auto_release_hint, &mut spec.auto_release),
                                    (strings.p_classic_attack, strings.p_classic_attack_hint, &mut spec.classic_attack),
                                    (strings.p_feedback, strings.p_feedback_hint, &mut spec.feedback),
                                    (strings.p_limit_output, strings.p_limit_output_hint, &mut spec.limit_output),
                                    (strings.p_listen_detector, strings.p_listen_detector_hint, &mut spec.listen_detector),
                                ];
                                for (label, hint, value) in switches {
                                    widgets::toggle_chip(ui, label, value).on_hover_text(hint);
                                }
                            });
                        });
                        key_row(ui, core, strings, &mut spec.key, id, KeyUse::Compressor);
                    }
                    Effect::Multiband(spec) => {
                        *spec = spec.sanitised();
                        let count = spec.bands.len();
                        let mut index = app.pane.eq_selected.unwrap_or(0).min(count - 1);
                        // The bands on the spectrum: where they meet, their
                        // thresholds and how far each is turning down now.
                        multiband_plot(ui, spec, &mut index, &levels.bands, accent, strings);
                        app.pane.eq_selected = Some(index);
                        ui.label(egui::RichText::new(strings.multiband_graph_hint).font(theme::text(11.0)).color(theme::col().text_faint));
                        ui.add_space(2.0);
                        // How many bands...
                        let counts: Vec<String> = (MIN_SPLIT_BANDS..=MAX_SPLIT_BANDS).map(|n| n.to_string()).collect();
                        let counts: Vec<&str> = counts.iter().map(String::as_str).collect();
                        if let Some(choice) = choice_param(ui, strings.p_bands, "", &counts, count - MIN_SPLIT_BANDS) {
                            let wanted = choice + MIN_SPLIT_BANDS;
                            while spec.bands.len() < wanted {
                                // A new band takes the upper part of the
                                // widest band, and starts out doing nothing.
                                let tops: Vec<f32> = spec.bands.iter().map(|band| band.top_hz).collect();
                                let widest = (0..tops.len())
                                    .max_by(|a, b| {
                                        let span = |i: usize| (if i + 1 == tops.len() { 20_000.0 } else { tops[i] }) / if i == 0 { 20.0 } else { tops[i - 1] };
                                        span(*a).total_cmp(&span(*b))
                                    })
                                    .unwrap_or(0);
                                let low = if widest == 0 { 20.0 } else { tops[widest - 1] };
                                let high = if widest + 1 == tops.len() { 20_000.0 } else { tops[widest] };
                                let middle = (low * high).sqrt();
                                let new = SplitBand { top_hz: high, ratio: 1.0, ..SplitBand::default() };
                                spec.bands[widest].top_hz = middle;
                                spec.bands.insert(widest + 1, new);
                            }
                            spec.bands.truncate(wanted);
                            spec.solo = None;
                            *spec = spec.sanitised();
                        }
                        // ...and which of them is on the table: by name while
                        // there is room for names, by frequency when there is not.
                        let count = spec.bands.len();
                        let names: Vec<String> = (0..count)
                            .map(|index| match (index + 1 < count, count <= 4) {
                                (true, true) => format!("{} {}", strings.band_up_to, hertz(spec.bands[index].top_hz, strings)),
                                (false, true) => format!("{} {}", strings.band_above, hertz(spec.bands[count - 2].top_hz, strings)),
                                (true, false) => format!("≤{}", short_hertz(spec.bands[index].top_hz)),
                                (false, false) => format!(">{}", short_hertz(spec.bands[count - 2].top_hz)),
                            })
                            .collect();
                        let names: Vec<&str> = names.iter().map(String::as_str).collect();
                        index = index.min(count - 1);
                        if let Some(choice) = widgets::segmented(ui, &names, index) {
                            index = choice;
                        }
                        app.pane.eq_selected = Some(index);
                        let last = index + 1 == count;
                        // A band returns to the settings a band starts with, and
                        // its upper edge to where the usual four bands put it.
                        let d = SplitBand::default();
                        let top_default = MultibandSpec::default().bands.get(index).map_or(d.top_hz, |band| band.top_hz);
                        let band = &mut spec.bands[index];
                        if !last {
                            let text = hertz(band.top_hz, strings);
                            param(ui, accent, strings.p_band_top, &mut band.top_hz, top_default, (40.0, 20000.0), Scale::Log, &text);
                        }
                        let text = db(band.threshold_db);
                        param(ui, accent, strings.p_threshold, &mut band.threshold_db, d.threshold_db, (-70.0, 0.0), Scale::Linear(0.5), &text);
                        let text = format!("{:.1}:1", band.ratio);
                        param(ui, accent, strings.p_ratio, &mut band.ratio, d.ratio, (1.0, 30.0), Scale::Log, &text);
                        let text = db(band.knee_db);
                        param(ui, accent, strings.p_knee, &mut band.knee_db, d.knee_db, (0.0, 30.0), Scale::Linear(1.0), &text);
                        let text = ms(band.attack_ms);
                        param(ui, accent, strings.p_attack, &mut band.attack_ms, d.attack_ms, (0.05, 500.0), Scale::Log, &text);
                        let text = ms(band.release_ms);
                        param(ui, accent, strings.p_release, &mut band.release_ms, d.release_ms, (5.0, 5000.0), Scale::Log, &text);
                        let text = signed_db(band.gain_db);
                        param(ui, accent, strings.p_band_gain, &mut band.gain_db, d.gain_db, (-24.0, 24.0), Scale::Linear(0.5), &text);
                        let text = if band.rms_ms <= 0.0 { strings.p_peaks.to_owned() } else { ms(band.rms_ms) };
                        param(ui, accent, strings.p_rms, &mut band.rms_ms, d.rms_ms, (0.5, 1000.0), Scale::LogOrOff, &text);
                        ui.add_space(4.0);
                        // This band's switches.
                        let mut solo = spec.solo == Some(index);
                        let band = &mut spec.bands[index];
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            let switches: [(&str, &str, &mut bool); 5] = [
                                (strings.p_band_on, strings.p_band_on_hint, &mut band.enabled),
                                (strings.p_auto_makeup, strings.p_auto_makeup_hint, &mut band.auto_makeup),
                                (strings.p_auto_release, strings.p_auto_release_hint, &mut band.auto_release),
                                (strings.p_feedback, strings.p_feedback_hint, &mut band.feedback),
                                (strings.p_band_solo, strings.p_band_solo_hint, &mut solo),
                            ];
                            for (label, hint, value) in switches {
                                widgets::toggle_chip(ui, label, value).on_hover_text(hint);
                            }
                        });
                        spec.solo = match (solo, spec.solo) {
                            (true, _) => Some(index),
                            (false, Some(other)) if other != index => Some(other),
                            (false, _) => None,
                        };
                        ui.add_space(2.0);
                        let text = signed_db(spec.gain_db);
                        param(ui, accent, strings.p_master_gain, &mut spec.gain_db, MultibandSpec::default().gain_db, (-24.0, 24.0), Scale::Linear(0.5), &text);
                    }
                    Effect::Limiter(spec) => {
                        let d = LimiterSpec::default();
                        let text = db(spec.ceiling_db);
                        param(ui, accent, strings.p_ceiling, &mut spec.ceiling_db, d.ceiling_db, (-40.0, 0.0), Scale::Linear(0.5), &text);
                        let text = signed_db(spec.gain_db);
                        param(ui, accent, strings.p_drive, &mut spec.gain_db, d.gain_db, (0.0, 36.0), Scale::Linear(0.5), &text);
                        let text = ms(spec.release_ms);
                        param(ui, accent, strings.p_release, &mut spec.release_ms, d.release_ms, (5.0, 2000.0), Scale::Log, &text);
                        let text = or_off(spec.lookahead_ms, ms(spec.lookahead_ms));
                        param(ui, accent, strings.p_lookahead, &mut spec.lookahead_ms, d.lookahead_ms, (0.2, 20.0), Scale::LogOrOff, &text);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            widgets::toggle_chip(ui, strings.p_true_peak, &mut spec.true_peak).on_hover_text(strings.p_true_peak_hint);
                        });
                    }
                    Effect::Eq(_) | Effect::Plugin(_) | Effect::Soundboard(_) => {}
                }

                let latency = slot.effect.latency_ms();
                if latency > 0.05 {
                    ui.add_space(2.0);
                    let text = format!("{}  {latency:.1} {}", strings.fx_adds_latency, strings.ms);
                    ui.label(egui::RichText::new(text).font(theme::text(11.5)).color(theme::col().text_faint));
                }
                // Put in before the last row, whose A and B swap what is in:
                // after it, this would be written over the version chosen.
                if slot != original
                    && let Some(target) = core.fx_mut(id).and_then(|chain| chain.slots.iter_mut().find(|slot| slot.id == slot_id))
                {
                    *target = slot;
                    core.commit();
                }
                ui.add_space(6.0);
                app.effect_footer(ui, core, id, slot_id, strings);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Scale, reset_target};

    #[test]
    fn shift_moves_a_linear_setting_in_fifths_of_its_step() {
        let gain = Scale::Linear(0.5);
        let range = (-24.0, 24.0);
        // Ordinarily on the half decibel; with Shift on the tenth.
        let t = (1.23 + 24.0) / 48.0;
        assert_eq!(gain.value_at(range, t), 1.0);
        assert_eq!(gain.value_at_fine(range, t, true), 1.2);
        assert_eq!(gain.nudged(range, 1.2, 1.0, true), 1.3);
        assert_eq!(gain.nudged(range, 1.2, -1.0, false), 0.7);
        let t = (0.31 + 24.0) / 48.0;
        assert_eq!(gain.value_at_fine(range, t, true), 0.3);
        assert_eq!(gain.value_at_fine(range, 1.0, true), 24.0);
    }

    const OFF: [&str; 2] = ["выкл", "off"];

    #[test]
    fn typed_values_are_held_to_the_range_but_not_to_steps() {
        let linear = Scale::Linear(0.5);
        assert_eq!(linear.parse_entry((-90.0, 0.0), "-45,3", &OFF), Some(-45.3));
        assert_eq!(linear.parse_entry((-90.0, 0.0), "−120", &OFF), Some(-90.0));
        assert_eq!(linear.parse_entry((-90.0, 0.0), "+7", &OFF), Some(0.0));
        assert_eq!(linear.parse_entry((-90.0, 0.0), "ерунда", &OFF), None);
        // A linear row has no "off": the word is rubbish there.
        assert_eq!(linear.parse_entry((-90.0, 0.0), "off", &OFF), None);
        assert_eq!(Scale::Log.parse_entry((1.0, 30.0), "2.75:1", &OFF), None);
        assert_eq!(Scale::Log.parse_entry((1.0, 30.0), "2.75 x", &OFF), Some(2.75));
    }

    #[test]
    fn off_can_be_typed_where_there_is_an_off() {
        let scale = Scale::LogOrOff;
        let range = (5.0, 3000.0);
        for text in ["0", "", "  ", "off", "OFF", "выкл", "Выкл", "-3"] {
            assert_eq!(scale.parse_entry(range, text, &OFF), Some(0.0), "{text:?}");
        }
        assert_eq!(scale.parse_entry(range, "150", &OFF), Some(150.0));
        // Between off and the smallest value is the smallest value.
        assert_eq!(scale.parse_entry(range, "1", &OFF), Some(5.0));
        assert_eq!(scale.parse_entry(range, "9999", &OFF), Some(3000.0));
        assert_eq!(scale.parse_entry((20.0, 20000.0), "1.5k", &OFF), Some(1500.0));
    }

    #[test]
    fn percentages_are_typed_as_percent() {
        let scale = Scale::Percent(0.01);
        assert_eq!(scale.entry_text(0.35), "35");
        assert_eq!(scale.entry_text(-0.4), "-40");
        let typed = scale.parse_entry((0.0, 0.95), "50 %", &OFF).unwrap();
        assert!((typed - 0.5).abs() < 1e-6);
        assert_eq!(scale.parse_entry((0.0, 0.95), "100", &OFF), Some(0.95));
    }

    #[test]
    fn bits_go_off_at_zero_and_at_full_depth() {
        let range = (2.0, 24.0);
        assert_eq!(Scale::Bits.parse_entry(range, "0", &OFF), Some(0.0));
        assert_eq!(Scale::Bits.parse_entry(range, "off", &OFF), Some(0.0));
        assert_eq!(Scale::Bits.parse_entry(range, "24", &OFF), Some(0.0));
        assert_eq!(Scale::Bits.parse_entry(range, "8 бит", &OFF), Some(8.0));
        assert_eq!(Scale::Bits.parse_entry(range, "1", &OFF), Some(2.0));
    }

    #[test]
    fn the_text_to_edit_shows_the_value_exactly() {
        assert_eq!(Scale::Linear(0.5).entry_text(-18.0), "-18");
        assert_eq!(Scale::Linear(0.5).entry_text(-45.3), "-45.3");
        assert_eq!(Scale::Log.entry_text(0.05), "0.05");
        assert_eq!(Scale::LogOrOff.entry_text(0.0), "0");
        assert_eq!(Scale::Linear(0.1).entry_text(-0.0), "0");
        // Written back, the text gives the same value.
        for value in [3.0f32, 0.3, 1234.5678, 0.07, -17.625] {
            let text = Scale::Linear(1.0).entry_text(value);
            let back = Scale::Linear(1.0).parse_entry((-1e6, 1e6), &text, &OFF).unwrap();
            assert!((back - value).abs() <= value.abs() * 1e-4, "{value} -> {text} -> {back}");
        }
    }

    #[test]
    fn positions_round_trip_through_the_slider() {
        let cases = [
            (Scale::Linear(0.5), (-90.0, 0.0), -45.0),
            (Scale::Percent(0.01), (-1.0, 1.0), 0.25),
            (Scale::Log, (0.05, 500.0), 5.0),
            (Scale::LogOrOff, (5.0, 3000.0), 150.0),
            (Scale::LogOrOff, (5.0, 3000.0), 0.0),
            (Scale::Bits, (2.0, 24.0), 8.0),
            (Scale::Bits, (2.0, 24.0), 0.0),
        ];
        for (scale, range, value) in cases {
            let back = scale.value_at(range, scale.position(range, value));
            assert!((back - value).abs() <= value.abs() * 0.06 + 1e-6, "{value} -> {back}");
        }
    }

    #[test]
    fn steps_are_counted_from_the_minimum() {
        // A range that does not start on a multiple of its step.
        let range = (0.5, 10.0);
        let linear = Scale::Linear(1.0);
        assert_eq!(linear.value_at(range, 0.0), 0.5);
        assert_eq!(linear.value_at(range, 1.0), 10.0);
        assert_eq!(linear.value_at(range, 0.2), 2.5);
        // One that does: nothing changes.
        assert_eq!(Scale::Linear(0.5).value_at((-90.0, 0.0), 0.5), -45.0);
        assert_eq!(Scale::Percent(0.01).value_at((-1.0, 1.0), 0.0), -1.0);
        // The arrow keys move from the value itself and stop at the ends.
        assert_eq!(linear.nudged(range, 0.5, -1.0, false), 0.5);
        assert_eq!(linear.nudged(range, 0.5, 1.0, false), 1.5);
        assert_eq!(linear.nudged(range, 9.5, 1.0, false), 10.0);
    }

    #[test]
    fn a_default_that_is_not_a_number_is_no_reset_target() {
        assert_eq!(reset_target(f32::NAN, (-3.0, 5.0)), -3.0);
        assert_eq!(reset_target(f32::INFINITY, (-3.0, 5.0)), -3.0);
        assert_eq!(reset_target(2.0, (-3.0, 5.0)), 2.0);
        assert_eq!(reset_target(9.0, (-3.0, 5.0)), 5.0);
    }

    #[test]
    fn arrow_keys_move_one_step_and_shift_a_fifth_of_it() {
        let range = (-90.0, 0.0);
        assert_eq!(Scale::Linear(0.5).nudged(range, -45.0, 1.0, false), -44.5);
        assert_eq!(Scale::Linear(0.5).nudged(range, -45.0, -1.0, true), -45.1);
        assert_eq!(Scale::Linear(0.5).nudged(range, 0.0, 1.0, false), 0.0);
        let up = Scale::Log.nudged((1.0, 30.0), 3.0, 1.0, false);
        assert!((up - 3.06).abs() < 1e-5);
        assert_eq!(Scale::Log.nudged((1.0, 30.0), 1.0, -1.0, false), 1.0);
    }

    #[test]
    fn arrow_keys_step_over_off() {
        let range = (5.0, 3000.0);
        assert_eq!(Scale::LogOrOff.nudged(range, 0.0, 1.0, false), 5.0);
        assert_eq!(Scale::LogOrOff.nudged(range, 0.0, -1.0, false), 0.0);
        assert_eq!(Scale::LogOrOff.nudged(range, 5.0, -1.0, false), 0.0);
        assert!(Scale::LogOrOff.nudged(range, 100.0, -1.0, false) < 100.0);
        // Bits: right is coarser, one bit at a time, from untouched to 23.
        assert_eq!(Scale::Bits.nudged((2.0, 24.0), 0.0, 1.0, false), 23.0);
        assert_eq!(Scale::Bits.nudged((2.0, 24.0), 8.0, 1.0, false), 7.0);
        assert_eq!(Scale::Bits.nudged((2.0, 24.0), 2.0, 1.0, false), 2.0);
        assert_eq!(Scale::Bits.nudged((2.0, 24.0), 23.0, -1.0, false), 0.0);
    }

    #[test]
    fn the_line_under_a_leveller_and_a_strip_says_what_their_windows_say() {
        use linemix_engine::{Effect, LevellerSpec, StripPreset, StripSpec};
        for strings in crate::i18n::all() {
            let summary = |effect: Effect| super::effect_summary(&effect, strings);
            // One that measures as the ear hears aims at a loudness.
            let leveller = |loudness| summary(Effect::Leveller(LevellerSpec { loudness, ..LevellerSpec::default() }));
            assert_eq!(leveller(true), "-20 LUFS");
            assert_eq!(leveller(false), format!("-20 {}", strings.db));
            // A strip as it is added has no colour: said as that, not as a
            // bare "None" under the strip's name.
            let plain = summary(Effect::Strip(StripSpec::default()));
            assert!(plain.starts_with(strings.strip_presets) && plain != strings.strip_plain, "{plain:?}");
            let bright = summary(Effect::Strip(StripSpec::default().with_preset(StripPreset::Bright)));
            assert_eq!(bright, strings.strip_bright);
        }
    }
}

#[cfg(test)]
mod picker_tests {
    use super::{ADDABLE, Make, Picker, best_match, effect_picker, found, matches_query, step};
    use crate::i18n;
    use egui::{Event, Key, Modifiers, RawInput, Rect, pos2, vec2};
    use linemix_engine::{AmpPreset, Effect, VoiceSynthPreset};

    /// One frame of the open list, with these keys pressed and this text
    /// typed, in a chain with room or without; what was chosen.
    fn frame(ctx: &egui::Context, picker: &mut Picker, keys: &[Key], typed: &str, room: bool) -> Option<usize> {
        let mut events: Vec<Event> =
            keys.iter().map(|&key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }).collect();
        if !typed.is_empty() {
            events.push(Event::Text(typed.to_owned()));
        }
        let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(470.0, 2000.0))), events, ..Default::default() };
        let mut chosen = None;
        let mut output = ctx.run_ui(input, |ui| chosen = effect_picker(ui, picker, room, false, i18n::all()[0]));
        // Nothing is painted here, so nobody takes the textures.
        output.textures_delta.clear();
        chosen
    }

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        ctx
    }

    #[test]
    fn the_keyboard_walks_the_list_and_enter_adds() {
        let ctx = context();
        let mut picker = Picker::opened();
        assert_eq!(frame(&ctx, &mut picker, &[], "", true), None);
        // Nothing is lit by itself.
        assert_eq!(picker.selected, None);
        assert_eq!(frame(&ctx, &mut picker, &[Key::ArrowDown, Key::ArrowDown], "", true), None);
        assert_eq!(picker.selected, Some(1));
        assert_eq!(frame(&ctx, &mut picker, &[Key::ArrowUp], "", true), None);
        assert_eq!(picker.selected, Some(0));
        assert_eq!(frame(&ctx, &mut picker, &[Key::Enter], "", true), Some(0));
        assert!(!picker.open);
    }

    #[test]
    fn typing_searches_and_enter_takes_the_best_match() {
        let ctx = context();
        let mut picker = Picker::opened();
        frame(&ctx, &mut picker, &[], "", true);
        // The search field has the keyboard from the start.
        frame(&ctx, &mut picker, &[], "эхо", true);
        assert_eq!(picker.query, "эхо");
        assert_eq!(picker.selected, Some(0));
        assert_eq!(frame(&ctx, &mut picker, &[Key::Enter], "", true), Some(entry("Эхо")));
    }

    #[test]
    fn a_full_chain_offers_nothing_to_the_keyboard() {
        let ctx = context();
        let mut picker = Picker { query: "эхо".to_owned(), ..Picker::opened() };
        frame(&ctx, &mut picker, &[], "", false);
        assert_eq!(picker.selected, None);
        assert_eq!(frame(&ctx, &mut picker, &[Key::ArrowDown, Key::Enter], "", false), None);
        assert!(picker.open);
    }

    /// The place in the list of the entry with this Russian name.
    fn entry(name: &str) -> usize {
        let russian = i18n::all()[0];
        ADDABLE.iter().position(|entry| (entry.name)(russian) == name).unwrap_or_else(|| panic!("no entry {name:?}"))
    }

    #[test]
    fn an_empty_search_shows_everything_in_order() {
        assert_eq!(found(""), (0..ADDABLE.len()).collect::<Vec<_>>());
        assert_eq!(found("   "), (0..ADDABLE.len()).collect::<Vec<_>>());
    }

    #[test]
    fn finds_by_russian_words_whatever_their_case() {
        assert!(found("эхо").contains(&entry("Эхо")));
        assert!(found("ЭХО").contains(&entry("Эхо")));
        assert!(found("Шум").contains(&entry("Шумодав")));
        // By what it does, from the line under the name.
        assert!(found("вентилятор").contains(&entry("Шумодав")));
        assert!(found("гул").contains(&entry("Шумодав")));
        // A heading's word finds its whole group.
        let loudness = ["Компрессор", "Компрессор по полосам", "Выравниватель", "Лимитер"].map(entry);
        assert!(loudness.iter().all(|index| found("громкость").contains(index)));
    }

    #[test]
    fn e_with_dots_and_plain_e_are_the_same_letter() {
        let impulse = entry("Импульс (WAV)…");
        assert!(found("свертка").contains(&impulse));
        assert!(found("свёртка").contains(&impulse));
        assert!(found("СВЁРТКА").contains(&impulse));
    }

    #[test]
    fn finds_by_english_words_in_any_interface_language() {
        assert!(found("echo").contains(&entry("Эхо")));
        assert!(found("Limiter").contains(&entry("Лимитер")));
        assert!(found("reverb").contains(&entry("Импульс (WAV)…")));
        assert_eq!(found("vst"), vec![entry("Плагин VST2/VST3…")]);
        assert_eq!(found("de-esser"), vec![entry("Де-эссер")]);
    }

    #[test]
    fn every_word_of_a_search_must_be_found() {
        assert_eq!(found("компрессор полос"), vec![entry("Компрессор по полосам")]);
        assert!(found("эхо vst").is_empty());
        assert!(found("zzzz").is_empty());
        assert!(matches_query("eq  APO", &["Equalizer APO"]));
        assert!(!matches_query("eq peace", &["Equalizer APO"]));
    }

    #[test]
    fn the_keyboard_starts_on_the_best_answer_not_the_first() {
        let best = |query: &str| {
            let shown = found(query);
            let enabled = vec![true; shown.len()];
            best_match(query, &shown, &enabled).map(|place| shown[place])
        };
        // The curve, listed earlier, only mentions a compressor in its line.
        assert_eq!(best("comp"), Some(entry("Компрессор")));
        assert_eq!(best("Gate"), Some(entry("Гейт")));
        assert_eq!(best("эквал"), Some(entry("Эквалайзер")));
        assert_eq!(best("apo"), Some(entry("Из Equalizer APO или Peace…")));
        assert_eq!(best("ревер"), Some(entry("Реверберация")));
        assert_eq!(best("tube rig"), Some(entry("Гитарный усилитель")));
        assert_eq!(best("комбик"), Some(entry("Гитарный усилитель")));
        for alias in ["chorus", "flanger", "phaser", "ensemble", "tremolo", "хорус", "флэнджер", "фленджер", "фейзер", "тремоло", "модуляция"] {
            assert_eq!(best(alias), Some(entry("Модуляция")));
        }
        assert_eq!(best("reverb"), Some(entry("Реверберация")));
        for alias in ["vocoder", "synth", "talkbox", "вокодер", "синтезатор"] {
            assert_eq!(best(alias), Some(entry("Синтезатор")));
        }
        assert_eq!(best(""), None);
        // What cannot be chosen is passed over.
        let shown = found("компрессор");
        let mut enabled = vec![true; shown.len()];
        enabled[shown.iter().position(|&index| index == entry("Компрессор")).unwrap()] = false;
        assert_eq!(best_match("компрессор", &shown, &enabled).map(|place| shown[place]), Some(entry("Компрессор по полосам")));
    }

    #[test]
    fn groups_stay_together_and_in_their_order() {
        assert!(ADDABLE.windows(2).all(|pair| pair[0].group <= pair[1].group));
    }

    #[test]
    fn every_entry_is_named_and_explained_in_every_language() {
        for strings in i18n::all() {
            for entry in &ADDABLE {
                let (name, about) = ((entry.name)(strings), (entry.about)(strings));
                assert!(!name.is_empty() && !about.is_empty(), "{name:?}");
                // One line under the name, read at a glance.
                assert!(about.chars().count() <= 64, "{about:?}");
            }
        }
    }

    #[test]
    fn entries_without_a_file_make_the_effect_they_are_named_for() {
        let made = |name: &str| match ADDABLE[entry(name)].make {
            Make::Now(make) => make(),
            Make::File(_) => panic!("{name:?} asks for a file"),
        };
        assert!(matches!(made("Гитарный усилитель"), Effect::Amp(spec) if spec.preset() == Some(AmpPreset::Crunch)));
        assert!(matches!(made("Эхо"), Effect::Echo(_)));
        assert!(matches!(made("Синтезатор"), Effect::VoiceSynth(spec) if spec.preset() == Some(VoiceSynthPreset::SynthLead)));
        assert!(matches!(made("Модуляция"), Effect::Modulation(spec) if spec == Default::default()));
        assert!(matches!(made("Реверберация"), Effect::Reverb(spec) if spec == Default::default()));
        assert!(matches!(made("Эквалайзер"), Effect::Eq(spec) if spec.enabled));
        assert!(matches!(made("Де-эссер"), Effect::Compressor(spec) if super::is_deesser(&spec)));
        assert!(matches!(made("Компрессор"), Effect::Compressor(spec) if !super::is_deesser(&spec)));
    }

    #[test]
    fn the_keys_move_through_the_entries_that_can_be_chosen() {
        let all = [true, true, true];
        // From nowhere: Down to the first, Up to the last.
        assert_eq!(step(None, &all, 1), Some(0));
        assert_eq!(step(None, &all, -1), Some(2));
        assert_eq!(step(Some(0), &all, 1), Some(1));
        assert_eq!(step(Some(1), &all, -1), Some(0));
        // The ends hold.
        assert_eq!(step(Some(2), &all, 1), Some(2));
        assert_eq!(step(Some(0), &all, -1), Some(0));
    }

    #[test]
    fn the_keys_skip_what_cannot_be_chosen() {
        let some = [false, true, false, true, false];
        assert_eq!(step(None, &some, 1), Some(1));
        assert_eq!(step(None, &some, -1), Some(3));
        assert_eq!(step(Some(1), &some, 1), Some(3));
        assert_eq!(step(Some(3), &some, 1), Some(3));
        assert_eq!(step(Some(3), &some, -1), Some(1));
        assert_eq!(step(Some(1), &some, -1), Some(1));
        // A place that has become unusable, or lies past a list that has
        // shrunk, starts over.
        assert_eq!(step(Some(2), &some, 1), Some(1));
        assert_eq!(step(Some(9), &some, -1), Some(3));
        assert_eq!(step(Some(0), &[false, false], 1), None);
        assert_eq!(step(None, &[], 1), None);
    }

    #[test]
    fn the_keys_move_within_what_a_search_found() {
        // The list as filtered is what the keys walk: here two entries.
        let shown = found("компрессор");
        assert!(shown.len() >= 2);
        let enabled = vec![true; shown.len()];
        let mut place = step(None, &enabled, 1);
        for _ in 0..shown.len() + 3 {
            place = step(place, &enabled, 1);
        }
        assert_eq!(place, Some(shown.len() - 1));
    }
}

/// The height of an effect's row in the list of a chain.
const EFFECT_ROW: f32 = 42.0;

/// The empty place an effect's row left while it is dragged.
fn dashed_place(ui: &Ui, rect: Rect) {
    let c = theme::col();
    let r = rect.shrink(1.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, egui::Stroke::new(1.5, c.border), 6.0, 5.0));
}

/// A share of one processor core as a percentage, as precise as it is worth.
fn percent(load: f32) -> String {
    let value = load * 100.0;
    if value < 0.1 {
        "<0.1%".to_owned()
    } else if value < 10.0 {
        format!("{value:.1}%")
    } else {
        format!("{value:.0}%")
    }
}

/// A loudness meter's window: the last three seconds in large figures, what
/// was measured since the start and the highest peak beside them, the
/// loudness right now as a bar like the other effects' meters, and a button
/// to start over. Says whether that button was pressed.
fn meter_panel(ui: &mut Ui, accent: Color32, strings: &Strings, read: &Loudness) -> bool {
    let c = theme::col();
    let figure = |value: f32| if value.is_finite() { format!("{value:.1}").replace('-', "\u{2212}") } else { "—".to_owned() };
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), Sense::hover());
    let painter = ui.painter();
    let big = painter.text(pos2(area.left(), area.top() + 24.0), Align2::LEFT_CENTER, figure(read.short_term), theme::strong(30.0), c.text);
    painter.text(pos2(big.right() + 6.0, big.bottom() - 6.0), Align2::LEFT_BOTTOM, "LUFS", theme::text(12.0), c.text_dim);
    painter.text(pos2(area.left(), area.bottom() - 8.0), Align2::LEFT_CENTER, strings.meter_short_term, theme::text(11.5), c.text_dim);
    // A peak over -1 dBTP is what platforms ask to stay under; the range is
    // only rough for its first minute.
    let peak_ink = if read.true_peak > -1.0 { c.warning } else { c.text };
    let range_ink = if read.seconds < 60.0 { c.text_dim } else { c.text };
    let beside = [
        (strings.meter_integrated, format!("{} LUFS", figure(read.integrated)), strings.meter_integrated_hint, c.text),
        (strings.meter_true_peak, format!("{} dBTP", figure(read.true_peak)), "", peak_ink),
        (strings.meter_range, format!("{} LU", figure(read.range)), strings.meter_range_hint, range_ink),
    ];
    let left = area.left() + area.width() * 0.5;
    for (row, (label, value, hint, ink)) in beside.into_iter().enumerate() {
        let line = Rect::from_min_size(pos2(left, area.top() + 2.0 + row as f32 * 21.0), vec2(area.right() - left, 20.0));
        painter.text(line.left_center(), Align2::LEFT_CENTER, label, theme::text(12.0), c.text_dim);
        painter.text(line.right_center(), Align2::RIGHT_CENTER, value, theme::strong(13.0), ink);
        if !hint.is_empty() {
            ui.interact(line, ui.scope_id().with(("meter", row)), Sense::hover()).on_hover_text(hint);
        }
    }
    ui.add_space(4.0);
    // The loudness right now, laid out like the effects' reduction meters.
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let (_, columns, value_box) = row_columns(bar);
    let painter = ui.painter();
    painter.text(bar.left_center(), Align2::LEFT_CENTER, strings.meter_momentary, theme::text(12.0), c.text_dim);
    let track = Rect::from_min_max(pos2(columns.left(), bar.center().y - 3.0), pos2(columns.right(), bar.center().y + 3.0));
    painter.rect_filled(track, CornerRadius::same(3), c.track);
    // From -60 LUFS, about as quiet as a voice gets, to full scale.
    const FLOOR_LUFS: f32 = -60.0;
    let filled = track.width() * ((read.momentary - FLOOR_LUFS) / -FLOOR_LUFS).clamp(0.0, 1.0);
    if filled > 0.5 {
        painter.rect_filled(Rect::from_min_size(track.min, vec2(filled, track.height())), CornerRadius::same(3), accent);
    }
    painter.text(pos2(value_box.right() - 8.0, bar.center().y), Align2::RIGHT_CENTER, format!("{} LUFS", figure(read.momentary)), theme::text(12.0), c.text_dim);
    ui.add_space(6.0);
    widgets::button(ui, strings.meter_start_over, ButtonKind::Normal).clicked()
}

/// The channel strip: the fit to the microphone and the colour, the four
/// settings most often wanted, and the rest folded away.
fn strip_panel(ui: &mut Ui, app: &mut App, accent: Color32, strings: &Strings, spec: &mut StripSpec, spectrum: Option<&Spectrum>) {
    let d = StripSpec::default();
    *spec = spec.sanitised();
    // What the strip does to the voice's tone (the fit as last found and
    // the colour), over what comes out.
    let voicing = spec.voicing();
    live_plot(ui, accent, Some(&|hz: &[f32]| voicing.curve_db(hz, 48_000.0, 0)), spectrum);
    let db = |value: f32| format!("{value:+.1} {}", strings.db);
    let share = |value: f32| if value <= 0.0 { strings.off.to_owned() } else { format!("{:.0}%", value * 100.0) };

    // The fit: followed, kept, or off.
    let fit = if spec.fit <= 0.0 { 2 } else if spec.fit_mode == FitMode::Keep { 1 } else { 0 };
    let hint = [strings.fit_follow_hint, strings.fit_keep_hint, strings.fit_off_hint][fit];
    if let Some(chosen) = choice_param(ui, strings.fit_section, hint, &[strings.fit_follow, strings.fit_keep, strings.fit_off], fit) {
        match chosen {
            2 => spec.fit = 0.0,
            mode => {
                spec.fit_mode = if mode == 1 { FitMode::Keep } else { FitMode::Follow };
                if spec.fit <= 0.0 {
                    spec.fit = 1.0;
                }
            }
        }
    }
    // What the choice does, in words, under it.
    {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 0.0), Sense::hover());
        let (label_width, _, _) = row_columns(row);
        ui.horizontal(|ui| {
            ui.add_space(label_width);
            ui.add(egui::Label::new(egui::RichText::new(hint).font(theme::text(11.5)).color(theme::col().text_dim)).wrap());
        });
    }
    // Measured afresh on request, when it is fixed.
    if spec.fit > 0.0 && spec.fit_mode == FitMode::Keep {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let (label_width, _, _) = row_columns(row);
        let place = Rect::from_min_max(pos2(row.left() + label_width, row.top()), row.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(place), |ui| {
            let (label, kind) = if spec.fit_measure { (strings.fit_listening, ButtonKind::Primary) } else { (strings.fit_measure, ButtonKind::Normal) };
            if widgets::button(ui, label, kind).on_hover_text(strings.fit_measure_hint).clicked() {
                spec.fit_measure = !spec.fit_measure;
            }
        });
    }

    // The colour, if any.
    let colour = spec.preset().and_then(|preset| StripPreset::ALL.iter().position(|p| *p == preset)).unwrap_or(usize::MAX);
    let names: Vec<&str> = StripPreset::ALL.iter().map(|preset| strip_preset_name(*preset, strings)).collect();
    if let Some(chosen) = choice_param(ui, strings.strip_presets, "", &names, colour) {
        *spec = spec.with_preset(StripPreset::ALL[chosen]);
    }
    ui.add_space(4.0);

    let text = if spec.low_cut_hz <= 0.0 { strings.off.to_owned() } else { format!("{:.0} {}", spec.low_cut_hz, strings.hz) };
    param(ui, accent, strings.p_strip_low_cut, &mut spec.low_cut_hz, d.low_cut_hz, (0.0, MAX_LOW_CUT_HZ), Scale::Linear(1.0), &text);
    let text = share(spec.sibilance);
    param(ui, accent, strings.p_strip_sibilance, &mut spec.sibilance, d.sibilance, (0.0, 1.0), Scale::Percent(0.01), &text);
    let text = share(spec.density);
    param(ui, accent, strings.p_strip_density, &mut spec.density, d.density, (0.0, 1.0), Scale::Percent(0.01), &text);
    let text = db(spec.gain_db);
    param(ui, accent, strings.volume, &mut spec.gain_db, d.gain_db, (-MAX_STRIP_GAIN_DB, MAX_STRIP_GAIN_DB), Scale::Linear(0.1), &text);

    // The rest, folded away until asked for.
    if fold(ui, strings.strip_fine, &mut app.strip_fine) {
        if spec.fit > 0.0 {
            let text = format!("{:.0}%", spec.fit * 100.0);
            param(ui, accent, strings.p_strip_fit, &mut spec.fit, d.fit, (0.0, 1.0), Scale::Percent(0.01), &text);
        }
        let text = db(spec.body_db);
        param(ui, accent, strings.p_strip_body, &mut spec.body_db, d.body_db, (-MAX_BODY_DB, MAX_BODY_DB), Scale::Linear(0.1), &text);
        let text = if spec.clean_db <= 0.0 { strings.off.to_owned() } else { format!("\u{2212}{:.1} {}", spec.clean_db, strings.db) };
        param(ui, accent, strings.p_strip_clean, &mut spec.clean_db, d.clean_db, (0.0, MAX_TONE_DB), Scale::Linear(0.1), &text);
        let text = db(spec.presence_db);
        param(ui, accent, strings.p_strip_presence, &mut spec.presence_db, d.presence_db, (-MAX_TONE_DB, MAX_TONE_DB), Scale::Linear(0.1), &text);
        let text = db(spec.air_db);
        param(ui, accent, strings.p_strip_air, &mut spec.air_db, d.air_db, (-MAX_TONE_DB, MAX_AIR_DB), Scale::Linear(0.1), &text);
        let text = share(spec.tube);
        param(ui, accent, strings.p_strip_tube, &mut spec.tube, d.tube, (0.0, 1.0), Scale::Percent(0.01), &text);
    }
}

fn modulation_panel(ui: &mut Ui, accent: Color32, strings: &Strings, spec: &mut ModulationSpec) {
    *spec = spec.sanitised();
    // The five modes across the whole width: their names need the room.
    let mode = ModulationMode::ALL.iter().position(|mode| *mode == spec.mode).unwrap_or(0);
    if let Some(chosen) = widgets::segmented(ui, &strings.modulation_modes, mode) {
        spec.mode = ModulationMode::ALL[chosen];
    }
    widgets::section(ui, strings.fx_presets);
    let (active, mode) = (spec.preset(), spec.mode);
    ui.horizontal_wrapped(|ui| {
        for (preset, name) in ModulationPreset::ALL.into_iter().zip(strings.modulation_presets).filter(|(preset, _)| preset.mode() == mode) {
            if widgets::choice_chip(ui, name, active == Some(preset)).clicked() { preset.apply_to(spec); }
        }
    });
    ui.add_space(4.0);
    let default = ModulationSpec::default();
    let mut slider = |label, value: &mut f32, reset, range, scale, unit: &str| {
        let text = match scale {
            Scale::Percent(_) => format!("{:.0}%", *value * 100.0),
            _ if unit.is_empty() => format!("{value:.0}"),
            _ if unit == strings.ms => milliseconds(*value, strings),
            _ if *value < 10.0 => format!("{value:.2} {unit}"),
            _ => format!("{value:.1} {unit}"),
        };
        param(ui, accent, label, value, reset, range, scale, &text);
    };
    let percent = Scale::Percent(0.01);
    match spec.mode {
        ModulationMode::Chorus => {
            let (k, d) = (&mut spec.chorus, default.chorus);
            slider(strings.modulation_rate, &mut k.rate_hz, d.rate_hz, ModulationSpec::RATE, Scale::Log, strings.hz);
            slider(strings.modulation_depth, &mut k.depth_ms, d.depth_ms, ModulationSpec::DEPTH_MS, Scale::Linear(0.05), strings.ms);
            slider(strings.fx_delay, &mut k.delay_ms, d.delay_ms, ModulationSpec::CHORUS_DELAY, Scale::Linear(0.05), strings.ms);
            slider(strings.p_feedback, &mut k.feedback, d.feedback, ModulationSpec::CHORUS_FEEDBACK, percent, "");
            slider(strings.modulation_voices, &mut k.voices, d.voices, ModulationSpec::VOICES, Scale::Linear(1.0), "");
            slider(strings.modulation_spread, &mut k.spread, d.spread, ModulationSpec::UNIT, percent, "");
            slider(strings.modulation_mix, &mut k.mix, d.mix, ModulationSpec::UNIT, percent, "");
        }
        ModulationMode::Flanger => {
            let (k, d) = (&mut spec.flanger, default.flanger);
            slider(strings.modulation_rate, &mut k.rate_hz, d.rate_hz, ModulationSpec::RATE, Scale::Log, strings.hz);
            slider(strings.modulation_depth, &mut k.depth_ms, d.depth_ms, ModulationSpec::DEPTH_MS, Scale::Linear(0.05), strings.ms);
            slider(strings.fx_delay, &mut k.delay_ms, d.delay_ms, ModulationSpec::FLANGER_DELAY, Scale::Linear(0.05), strings.ms);
            slider(strings.p_feedback, &mut k.feedback, d.feedback, ModulationSpec::FEEDBACK, percent, "");
            slider(strings.modulation_spread, &mut k.spread, d.spread, ModulationSpec::UNIT, percent, "");
            slider(strings.modulation_mix, &mut k.mix, d.mix, ModulationSpec::UNIT, percent, "");
        }
        ModulationMode::Phaser => {
            let (k, d) = (&mut spec.phaser, default.phaser);
            slider(strings.modulation_rate, &mut k.rate_hz, d.rate_hz, ModulationSpec::RATE, Scale::Log, strings.hz);
            slider(strings.modulation_depth, &mut k.depth, d.depth, ModulationSpec::UNIT, percent, "");
            slider(strings.modulation_center, &mut k.center_hz, d.center_hz, ModulationSpec::CENTER_HZ, Scale::Log, strings.hz);
            slider(strings.p_feedback, &mut k.feedback, d.feedback, ModulationSpec::FEEDBACK, percent, "");
            slider(strings.modulation_stages, &mut k.stages, d.stages, ModulationSpec::STAGES, Scale::Linear(1.0), "");
            slider(strings.modulation_spread, &mut k.spread, d.spread, ModulationSpec::UNIT, percent, "");
            slider(strings.modulation_mix, &mut k.mix, d.mix, ModulationSpec::UNIT, percent, "");
        }
        ModulationMode::Ensemble => {
            let (k, d) = (&mut spec.ensemble, default.ensemble);
            slider(strings.modulation_rate, &mut k.rate_hz, d.rate_hz, ModulationSpec::RATE, Scale::Log, strings.hz);
            slider(strings.modulation_depth, &mut k.depth, d.depth, ModulationSpec::UNIT, percent, "");
            slider(strings.p_width, &mut k.width, d.width, ModulationSpec::WIDTH, percent, "");
            slider(strings.modulation_mix, &mut k.mix, d.mix, ModulationSpec::UNIT, percent, "");
        }
        ModulationMode::Tremolo => {
            let (k, d) = (&mut spec.tremolo, default.tremolo);
            slider(strings.modulation_rate, &mut k.rate_hz, d.rate_hz, ModulationSpec::RATE, Scale::Log, strings.hz);
            slider(strings.modulation_depth, &mut k.depth, d.depth, ModulationSpec::UNIT, percent, "");
            slider(strings.modulation_spread, &mut k.spread, d.spread, ModulationSpec::UNIT, percent, "");
            slider(strings.modulation_mix, &mut k.mix, d.mix, ModulationSpec::UNIT, percent, "");
        }
    }
}

/// An effect's curve: its gain, dB, at each frequency asked.
type CurveAt<'a> = &'a dyn Fn(&[f32]) -> Vec<f32>;

/// The picture at the top of an effect's window: what comes out, as a
/// live spectrum, and, if given, the effect's own curve over it (dB at the
/// frequencies asked, against its 0 dB line), as the equaliser draws.
fn live_plot(ui: &mut Ui, accent: Color32, curve: Option<CurveAt<'_>>, spectrum: Option<&Spectrum>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), if curve.is_some() { 150.0 } else { 110.0 }), Sense::hover());
    let plot = rect.shrink2(vec2(8.0, 8.0));
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);
    let span = (CURVE_TO_HZ / CURVE_FROM_HZ).ln();
    let x = |hz: f32| plot.left() + (hz / CURVE_FROM_HZ).ln() / span * plot.width();
    let faint = egui::Stroke::new(1.0, theme::col().border.gamma_multiply(0.55));
    for (hz, label) in [(50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10_000.0, "10k"), (20_000.0, "20k")] {
        painter.vline(x(hz), rect.y_range(), faint);
        painter.text(pos2(x(hz) + 3.0, rect.bottom() - 3.0), Align2::LEFT_BOTTOM, label, theme::text(9.5), theme::col().text_faint);
    }
    if let Some(spectrum) = spectrum {
        draw_spectrum(&painter, spectrum, plot.bottom(), x, |db| plot.bottom() - (db + 100.0) / 100.0 * plot.height());
    }
    if let Some(curve) = curve {
        let range = 12.0;
        let y = |db: f32| plot.center().y - db.clamp(-range, range) / range * plot.height() / 2.0;
        painter.hline(rect.x_range(), y(0.0), egui::Stroke::new(1.0, theme::col().border));
        for db in [-6.0f32, 6.0] {
            painter.hline(rect.x_range(), y(db), faint);
            painter.text(pos2(rect.left() + 4.0, y(db) - 1.0), Align2::LEFT_BOTTOM, format!("{db:+.0}"), theme::text(9.5), theme::col().text_faint);
        }
        let steps = 160;
        let freqs: Vec<f32> = (0..=steps).map(|step| CURVE_FROM_HZ * (span * step as f32 / steps as f32).exp()).collect();
        let points: Vec<egui::Pos2> = freqs.iter().zip(curve(&freqs)).map(|(hz, db)| pos2(x(*hz), y(db))).collect();
        fill_under(&painter, &points, y(0.0), accent.gamma_multiply(0.12));
        painter.add(egui::Shape::line(points, egui::Stroke::new(2.0, accent)));
    }
    ui.add_space(4.0);
}

/// The note a synth hears and the one it plays, on a keyboard that stands
/// still (five octaves, C1 to B5: a low voice an octave down to a whistle):
/// the key played is lit, the note heard is a mark over its key. (Moved to
/// keep the note in view, the keyboard put every note in the same place.)
fn note_strip(ui: &mut Ui, accent: Color32, strings: &Strings, levels: &Readings, window: (Id, u64)) {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    const LOW: f32 = 24.0;
    const KEYS: usize = 60;
    // Each window's own: two synths open at once showed each other's notes.
    let key = egui::Id::unique("linemix-synth-notes").with(window);
    // Each note is held for a moment after its last reading, so a short
    // gap between readings does not blink; each on its own clock, so one
    // still coming does not keep the other lit for ever.
    const HOLD_SECONDS: f64 = 0.3;
    let mut held: [(f32, f64); 2] = ui.data(|data| data.get_temp(key)).unwrap_or_default();
    let now = ui.input(|i| i.time);
    for ((hz, seen), reading) in held.iter_mut().zip([levels.heard_hz, levels.played_hz]) {
        if reading > 0.0 {
            (*hz, *seen) = (reading, now);
        } else if now - *seen >= HOLD_SECONDS {
            *hz = 0.0;
        }
    }
    ui.data_mut(|data| data.insert_temp(key, held));
    let (heard, played) = (held[0].0, held[1].0);
    let note = |hz: f32| if hz > 0.0 { Some(69.0 + 12.0 * (hz / 440.0).log2()) } else { None };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);
    let name = |n: f32| {
        let nearest = n.round();
        format!("{}{}", NAMES[nearest.rem_euclid(12.0) as usize], (nearest / 12.0).floor() as i32 - 1)
    };
    let text = match (note(heard), note(played)) {
        (Some(h), Some(p)) => format!("{} {}   \u{2192}   {} {}", strings.synth_heard, name(h), strings.synth_played, name(p)),
        (Some(h), None) => format!("{} {}", strings.synth_heard, name(h)),
        (None, Some(p)) => format!("{} {}", strings.synth_played, name(p)),
        (None, None) => strings.synth_silent.to_owned(),
    };
    painter.text(pos2(rect.left() + 12.0, rect.top() + 14.0), Align2::LEFT_CENTER, text, theme::text(12.5), theme::col().text);
    let keys = Rect::from_min_max(pos2(rect.left() + 10.0, rect.top() + 28.0), pos2(rect.right() - 10.0, rect.bottom() - 8.0));
    let is_black = |n: f32| [1, 3, 6, 8, 10].contains(&(n.rem_euclid(12.0) as i32));
    let whites: Vec<f32> = (0..KEYS).map(|k| LOW + k as f32).filter(|n| !is_black(*n)).collect();
    let width = keys.width() / whites.len() as f32;
    // A note off the keyboard is shown on its nearest end.
    let at_key = |n: f32| n.round().clamp(LOW, LOW + KEYS as f32 - 1.0);
    let (heard_key, played_key) = (note(heard).map(at_key), note(played).map(at_key));
    let mut centre_of = [0.0f32; KEYS];
    for (index, n) in whites.iter().enumerate() {
        let key_rect = Rect::from_min_size(pos2(keys.left() + index as f32 * width, keys.top() + 6.0), vec2(width - 1.0, keys.height() - 6.0));
        centre_of[(*n - LOW) as usize] = key_rect.center().x;
        let fill = if played_key == Some(*n) { accent } else { theme::col().raised };
        painter.rect_filled(key_rect, CornerRadius::same(2), fill);
        // The Cs are named, to tell the octaves apart.
        if n.rem_euclid(12.0) == 0.0 {
            let ink = if played_key == Some(*n) { theme::on_control() } else { theme::col().text_faint };
            painter.text(pos2(key_rect.center().x, key_rect.bottom() - 2.0), Align2::CENTER_BOTTOM, format!("{}", (*n / 12.0) as i32 - 1), theme::text(8.5), ink);
        }
    }
    for (index, n) in whites.iter().enumerate() {
        let black = n + 1.0;
        if is_black(black) && black < LOW + KEYS as f32 {
            let key_rect = Rect::from_min_size(pos2(keys.left() + (index as f32 + 0.68) * width, keys.top() + 6.0), vec2(width * 0.62, (keys.height() - 6.0) * 0.58));
            centre_of[(black - LOW) as usize] = key_rect.center().x;
            let fill = if played_key == Some(black) { accent } else { theme::col().background };
            painter.rect_filled(key_rect, CornerRadius::same(2), fill);
        }
    }
    // The note heard: a mark over its key.
    if let Some(n) = heard_key {
        let x = centre_of[(n - LOW) as usize];
        painter.rect_filled(Rect::from_center_size(pos2(x, keys.top() + 2.0), vec2(width.max(4.0) - 1.0, 3.0)), CornerRadius::same(1), theme::col().text);
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    ui.add_space(4.0);
}

/// A row with a name at the left, like a slider's, and a drop-down list in
/// the rest of it. Returns the newly chosen one.
fn select_param(ui: &mut Ui, label: &str, options: &[&str], selected: usize) -> Option<usize> {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let (label_width, _, _) = row_columns(row);
    let galley = widgets::elided(ui, label, theme::text(13.0), theme::col().text, label_width - 10.0);
    ui.painter().galley(pos2(row.left(), row.center().y - galley.size().y / 2.0), galley, theme::col().text);
    let field = Rect::from_min_max(pos2(row.left() + label_width, row.top() + 2.0), pos2(row.right(), row.bottom() - 2.0));
    let shown = options.get(selected).copied().unwrap_or_default();
    let id = ui.scope_id().with(("select-param", label));
    ui.scope_builder(egui::UiBuilder::new().max_rect(field), |ui| widgets::select(ui, id, field.width(), shown, options, &[], Some(selected))).inner
}

/// The guitar amp, laid out like the amp itself and the same whatever is
/// chosen (nothing moves when a channel or a sound is switched): the sound,
/// the channel and its preamp, its tone knobs, the cabinet, the pedal in
/// front, the gate; the input level and the amp's finer knobs folded away.
fn amp_panel(ui: &mut Ui, app: &mut App, accent: Color32, strings: &Strings, spec: &mut AmpSpec) {
    *spec = spec.sanitised();
    let default = AmpSpec::default();
    let signed_db = |value: f32| format!("{value:+.1} {}", strings.db);
    let percent = |ui: &mut Ui, label, v: &mut f32, reset| {
        let text = format!("{:.0}%", *v * 100.0);
        param(ui, accent, label, v, reset, (0.0, 1.0), Scale::Percent(0.01), &text);
    };

    let sound = spec.preset().map_or(usize::MAX, |preset| preset as usize);
    if let Some(chosen) = choice_param(ui, strings.fx_presets, "", &strings.amp_presets, sound) {
        AmpPreset::ALL[chosen].apply_to(spec);
    }
    let channels = [AmpChannel::Clean, AmpChannel::Lead];
    let channel = channels.iter().position(|c| *c == spec.channel).unwrap_or(0);
    if let Some(chosen) = choice_param(ui, strings.amp_channel, "", &[strings.amp_presets[0], strings.amp_presets[2]], channel) {
        spec.channel = channels[chosen];
    }
    let (knobs, reset) = match spec.channel {
        AmpChannel::Clean => (&mut spec.clean, default.clean),
        AmpChannel::Lead => (&mut spec.lead, default.lead),
    };
    let circuit = AmpCircuit::ALL.iter().position(|c| *c == knobs.circuit).unwrap_or(0);
    if let Some(chosen) = select_param(ui, strings.amp_circuit, &strings.amp_circuits, circuit) {
        knobs.circuit = AmpCircuit::ALL[chosen];
    }
    let text = format!("{:.1}", knobs.gain);
    param(ui, accent, strings.amp_gain, &mut knobs.gain, reset.gain, (0.0, 10.0), Scale::Linear(0.1), &text);
    percent(ui, strings.amp_bass, &mut knobs.bass, reset.bass);
    percent(ui, strings.amp_middle, &mut knobs.middle, reset.middle);
    percent(ui, strings.amp_treble, &mut knobs.treble, reset.treble);
    percent(ui, strings.amp_master, &mut knobs.master, reset.master);

    let cabinet = AmpCabinet::ALL.iter().position(|c| *c == spec.cabinet).unwrap_or(0);
    if let Some(chosen) = select_param(ui, strings.amp_cabinet, &strings.amp_cabinets, cabinet) {
        spec.cabinet = AmpCabinet::ALL[chosen];
    }

    let pedal = usize::from(spec.pedal);
    if let Some(chosen) = choice_param(ui, strings.amp_pedal, "", &[strings.fit_off, strings.amp_pedal_on], pedal) {
        spec.pedal = chosen == 1;
    }
    percent(ui, strings.amp_drive, &mut spec.drive, default.drive);
    percent(ui, strings.amp_tone, &mut spec.pedal_tone, default.pedal_tone);
    let text = signed_db(spec.pedal_level_db);
    param(ui, accent, strings.amp_level, &mut spec.pedal_level_db, default.pedal_level_db, AmpSpec::PEDAL_DB, Scale::Linear(0.5), &text);

    let text = if spec.gate_db == AmpSpec::GATE_DB.0 { strings.off.to_owned() } else { signed_db(spec.gate_db) };
    param(ui, accent, strings.amp_gate, &mut spec.gate_db, default.gate_db, AmpSpec::GATE_DB, Scale::Linear(0.5), &text);

    if fold(ui, strings.strip_fine, &mut app.amp_fine) {
        let text = format!("{:.2} V", spec.input_volts);
        param(ui, accent, strings.amp_input, &mut spec.input_volts, default.input_volts, AmpSpec::VOLTS, Scale::Log, &text);
        let (knobs, reset) = match spec.channel {
            AmpChannel::Clean => (&mut spec.clean, default.clean),
            AmpChannel::Lead => (&mut spec.lead, default.lead),
        };
        percent(ui, strings.amp_presence, &mut knobs.presence, reset.presence);
        percent(ui, strings.amp_resonance, &mut knobs.resonance, reset.resonance);
    }
}

/// An impulse response: its file (another can be chosen), its shape with
/// what is trimmed off shaded, the levels, and the finer settings folded
/// away. Returns whether another file was asked for.
fn impulse_panel(ui: &mut Ui, app: &mut App, accent: Color32, strings: &Strings, spec: &mut ConvolveSpec) -> bool {
    let d = ConvolveSpec::default();
    let signed_db = |value: f32| format!("{value:+.1} {}", strings.db);
    let level = |value: f32| if value <= ConvolveSpec::OFF_DB { strings.off.to_owned() } else { signed_db(value) };

    // The file, what is known of it, and a way to another.
    let mut asked = false;
    let file = std::path::Path::new(&spec.path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(file).font(theme::strong(13.0)).color(theme::col().text));
            let failed = matches!(impulse_status(&spec.path), Some(ImpulseStatus::Failed(_)));
            let color = if failed { theme::col().warning } else { theme::col().text_dim };
            ui.add(egui::Label::new(egui::RichText::new(impulse_text(&spec.path, strings)).font(theme::text(11.5)).color(color)).wrap());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            asked = widgets::button(ui, strings.impulse_choose, ButtonKind::Normal).clicked();
        });
    });
    ui.add_space(4.0);

    // Its shape over time, what is trimmed off shaded.
    let key = egui::Id::unique("linemix-impulse-outline").with(&spec.path);
    // Read once for a file (kept under the same type it is asked for by:
    // kept as another, it was never found and the file was read again
    // every frame).
    type Outline = Option<(Vec<f32>, f32)>;
    let outline: Outline = ui.data(|data| data.get_temp::<Outline>(key)).unwrap_or_else(|| {
        let found: Outline = impulse_outline(&spec.path, 240).ok();
        ui.data_mut(|data| data.insert_temp::<Outline>(key, found.clone()));
        found
    });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 96.0), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::col().background);
    let plot = rect.shrink2(vec2(8.0, 8.0));
    if let Some((outline, seconds)) = &outline {
        let x = |at: f32| plot.left() + at * plot.width();
        let y = |db: f32| plot.bottom() - (db + 60.0).max(0.0) / 60.0 * plot.height();
        let points: Vec<egui::Pos2> = outline.iter().enumerate().map(|(n, db)| pos2(x(n as f32 / (outline.len() - 1).max(1) as f32), y(*db))).collect();
        fill_under(&painter, &points, plot.bottom(), accent.gamma_multiply(0.18));
        painter.add(egui::Shape::line(points, egui::Stroke::new(1.5, accent)));
        let shade = theme::col().background.gamma_multiply(0.75);
        let start = (spec.trim_start_ms / 1000.0 / seconds).clamp(0.0, 1.0);
        let end = (spec.trim_end_ms / 1000.0 / seconds).clamp(0.0, 1.0);
        if start > 0.0 {
            painter.rect_filled(Rect::from_min_max(plot.left_top(), pos2(x(start), plot.bottom())), CornerRadius::ZERO, shade);
        }
        if end > 0.0 {
            painter.rect_filled(Rect::from_min_max(pos2(x(1.0 - end), plot.top()), plot.right_bottom()), CornerRadius::ZERO, shade);
        }
        painter.text(pos2(rect.right() - 6.0, rect.bottom() - 3.0), Align2::RIGHT_BOTTOM, format!("{seconds:.2} {}", strings.impulse_seconds), theme::text(9.5), theme::col().text_faint);
    } else {
        painter.text(rect.center(), Align2::CENTER_CENTER, strings.impulse_no_picture, theme::text(11.5), theme::col().text_faint);
    }
    ui.add_space(4.0);

    let text = level(spec.wet_db);
    param(ui, accent, strings.p_convolved, &mut spec.wet_db, d.wet_db, (ConvolveSpec::OFF_DB, 24.0), Scale::Linear(0.5), &text);
    let text = level(spec.dry_db);
    param(ui, accent, strings.p_dry, &mut spec.dry_db, d.dry_db, (ConvolveSpec::OFF_DB, 24.0), Scale::Linear(0.5), &text);
    if fold(ui, strings.strip_fine, &mut app.impulse_fine) {
        let ms = |value: f32| milliseconds(value, strings);
        let or_off = |value: f32, text: String| if value <= 0.0 { strings.off.to_owned() } else { text };
        let text = signed_db(spec.gain_db);
        param(ui, accent, strings.p_ir_gain, &mut spec.gain_db, d.gain_db, (-ConvolveSpec::MAX_GAIN_DB, ConvolveSpec::MAX_GAIN_DB), Scale::Linear(0.5), &text);
        let text = or_off(spec.trim_start_ms, ms(spec.trim_start_ms));
        param(ui, accent, strings.p_trim_start, &mut spec.trim_start_ms, d.trim_start_ms, (0.5, ConvolveSpec::MAX_TRIM_MS), Scale::LogOrOff, &text);
        let text = or_off(spec.trim_end_ms, ms(spec.trim_end_ms));
        param(ui, accent, strings.p_trim_end, &mut spec.trim_end_ms, d.trim_end_ms, (0.5, ConvolveSpec::MAX_TRIM_MS), Scale::LogOrOff, &text);
        let auto = usize::from(spec.auto_level);
        if let Some(chosen) = choice_param(ui, strings.p_auto_level, strings.p_auto_level_hint, &[strings.fit_off, strings.amp_pedal_on], auto) {
            spec.auto_level = chosen == 1;
        }
        let normalise = usize::from(spec.normalise);
        if let Some(chosen) = choice_param(ui, strings.p_normalise, strings.p_normalise_hint, &[strings.fit_off, strings.amp_pedal_on], normalise) {
            spec.normalise = chosen == 1;
        }
    }
    asked
}

/// A folding heading: clicked, it opens or closes what is under it.
/// Returns whether it is open.
fn fold(ui: &mut Ui, title: &str, open: &mut bool) -> bool {
    ui.add_space(2.0);
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        *open = !*open;
    }
    let ink = if response.hovered() { theme::col().text } else { theme::col().text_dim };
    let arrow = if *open { icon::UP } else { icon::DOWN };
    ui.painter().text(pos2(row.left() + 10.0, row.center().y), Align2::LEFT_CENTER, arrow, theme::icons(10.0), ink);
    ui.painter().text(pos2(row.left() + 28.0, row.center().y), Align2::LEFT_CENTER, title, theme::text(12.5), ink);
    *open
}

fn reverb_preset_name(preset: ReverbPreset, strings: &Strings) -> &'static str {
    match preset {
        ReverbPreset::SmallRoom => strings.reverb_small_room,
        ReverbPreset::Room => strings.reverb_room,
        ReverbPreset::Hall => strings.reverb_hall,
        ReverbPreset::BrightPlate => strings.reverb_plate,
        ReverbPreset::Cathedral => strings.reverb_cathedral,
    }
}

fn strip_preset_name(preset: StripPreset, strings: &Strings) -> &'static str {
    match preset {
        StripPreset::Plain => strings.strip_plain,
        StripPreset::Bright => strings.strip_bright,
        StripPreset::Warm => strings.strip_warm,
    }
}

/// The name of a voice changer's character.
fn character_name(character: VoiceCharacter, strings: &Strings) -> &'static str {
    match character {
        VoiceCharacter::Woman => strings.voice_woman,
        VoiceCharacter::NoCharacter => "",
        VoiceCharacter::Own => strings.voice_own,
        VoiceCharacter::Man => strings.voice_man,
        VoiceCharacter::Child => strings.voice_child,
        VoiceCharacter::Giant => strings.voice_giant,
        VoiceCharacter::Ghost => strings.voice_ghost,
        VoiceCharacter::Robot => strings.voice_robot,
        VoiceCharacter::Alien => strings.voice_alien,
        VoiceCharacter::Radio => strings.voice_radio,
        VoiceCharacter::Anonymous => strings.voice_anonymous,
    }
}
