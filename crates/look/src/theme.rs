//! Colours, fonts and icon glyphs.

use std::sync::Arc;

use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId};
use serde::{Deserialize, Serialize};

/// The overall look of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Neutral dark grey.
    #[default]
    Graphite,
    /// Dark with a blue cast.
    Midnight,
    Light,
}

/// Number of colours cables cycle through.
pub const PALETTE_SIZE: usize = 8;

/// Every colour the interface is drawn with.
#[derive(Clone, Copy, PartialEq)]
pub struct Colors {
    pub background: Color32,
    pub header: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub raised: Color32,
    pub raised_hover: Color32,
    pub border: Color32,
    pub track: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    /// The user's colour: the layer under the logo, and the window icon.
    pub accent: Color32,
    /// What is switched on, turned up or chosen: switches, sliders, the
    /// chosen one of several, the main button. Lime while the accent is the
    /// default shadow grey (a grey switch does not look switched on); the
    /// accent itself once the user has picked one.
    pub control: Color32,
    pub danger: Color32,
    pub warning: Color32,
    pub meter_low: Color32,
    pub meter_high: Color32,
    pub meter_clip: Color32,
    /// Whether this is a light theme (dark text on a light background).
    pub light: bool,
}

/// The accent used until the user picks another.
/// A shadow grey: white drawing, grey under it, until a colour is chosen.
pub const DEFAULT_ACCENT: [u8; 3] = [118, 118, 126];

/// The colour of controls while the accent is the default grey.
pub const DEFAULT_CONTROL: [u8; 3] = [163, 230, 53];

const fn grey(level: u8) -> Color32 {
    Color32::from_rgb(level, level, level)
}

impl Colors {
    /// The colours of a theme with an accent of the user's choice.
    pub fn of(theme: Theme, accent: [u8; 3]) -> Self {
        let control = if accent == DEFAULT_ACCENT { DEFAULT_CONTROL } else { accent };
        let control = Color32::from_rgb(control[0], control[1], control[2]);
        let accent = Color32::from_rgb(accent[0], accent[1], accent[2]);
        let shared = Self {
            background: grey(0),
            header: grey(0),
            card: grey(0),
            card_hover: grey(0),
            raised: grey(0),
            raised_hover: grey(0),
            border: grey(0),
            track: grey(0),
            text: grey(0),
            text_dim: grey(0),
            text_faint: grey(0),
            accent,
            control,
            danger: Color32::from_rgb(240, 97, 109),
            warning: Color32::from_rgb(245, 185, 74),
            meter_low: Color32::from_rgb(61, 214, 140),
            meter_high: Color32::from_rgb(250, 204, 21),
            meter_clip: Color32::from_rgb(248, 113, 113),
            light: false,
        };
        match theme {
            // Neutral and close to black.
            Theme::Graphite => Self {
                background: grey(12),
                header: grey(16),
                card: grey(23),
                card_hover: grey(29),
                raised: grey(36),
                raised_hover: grey(50),
                border: grey(42),
                track: grey(56),
                text: grey(238),
                text_dim: grey(158),
                text_faint: grey(106),
                ..shared
            },
            // The same, leaning towards blue.
            Theme::Midnight => Self {
                background: Color32::from_rgb(14, 16, 20),
                header: Color32::from_rgb(18, 20, 26),
                card: Color32::from_rgb(26, 29, 37),
                card_hover: Color32::from_rgb(31, 35, 45),
                raised: Color32::from_rgb(38, 43, 55),
                raised_hover: Color32::from_rgb(48, 54, 69),
                border: Color32::from_rgb(44, 49, 62),
                track: Color32::from_rgb(48, 54, 68),
                text: Color32::from_rgb(232, 234, 240),
                text_dim: Color32::from_rgb(140, 148, 165),
                text_faint: Color32::from_rgb(92, 100, 117),
                ..shared
            },
            Theme::Light => Self {
                background: grey(243),
                header: grey(250),
                card: grey(255),
                card_hover: grey(247),
                raised: grey(233),
                raised_hover: grey(220),
                border: grey(214),
                track: grey(200),
                text: grey(28),
                text_dim: grey(96),
                text_faint: grey(142),
                warning: Color32::from_rgb(196, 124, 12),
                danger: Color32::from_rgb(214, 62, 78),
                light: true,
                ..shared
            },
        }
    }
}

thread_local! {
    static CURRENT: std::cell::Cell<Colors> = std::cell::Cell::new(Colors::of(Theme::Graphite, DEFAULT_ACCENT));
    /// Whether egui's own widgets have been given the current colours.
    static STYLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The colours in use right now.
pub fn col() -> Colors {
    CURRENT.with(std::cell::Cell::get)
}

/// The colour for text written on the control colour: white on a dark one,
/// near black on a light one, so that any colour the user picks stays
/// readable.
pub fn on_control() -> Color32 {
    let control = col().control;
    let brightness = (0.299 * control.r() as f32 + 0.587 * control.g() as f32 + 0.114 * control.b() as f32) / 255.0;
    if brightness > 0.58 { Color32::from_rgb(14, 14, 16) } else { Color32::WHITE }
}

/// Switch to a theme. Cheap to call every frame with the same arguments.
pub fn apply(ctx: &egui::Context, theme: Theme, accent: [u8; 3]) {
    let colors = Colors::of(theme, accent);
    let changed = CURRENT.with(|current| current.replace(colors)) != colors;
    if changed || !STYLED.with(|styled| styled.replace(true)) {
        install_style(ctx);
    }
    // A box being typed in is left when the mouse goes down elsewhere, not
    // when it comes up again: what was typed is taken before the click on
    // something else (another preset, version B) does its work.
    let left_on_press = egui::SurrenderFocusOn::Presses;
    if ctx.options(|options| options.input_options.surrender_focus_on) != left_on_press {
        ctx.options_mut(|options| options.input_options.surrender_focus_on = left_on_press);
    }
}

/// How long the pointer rests on a control before its hint appears.
const TOOLTIP_DELAY: f32 = 0.5;

/// Show hover hints, or never show them. Cheap to call every frame.
pub fn hints(ctx: &egui::Context, on: bool) {
    // A hint that would appear only after forever never appears.
    let wanted = if on { TOOLTIP_DELAY } else { f32::INFINITY };
    if ctx.global_style().interaction.tooltip_delay != wanted {
        ctx.all_styles_mut(|style| style.interaction.tooltip_delay = wanted);
    }
}

/// Cable colours; an output owns one and every cable into it wears it.
pub const PALETTE: [Color32; PALETTE_SIZE] = [
    Color32::from_rgb(45, 212, 191),
    Color32::from_rgb(59, 130, 246),
    Color32::from_rgb(251, 146, 60),
    Color32::from_rgb(56, 189, 248),
    Color32::from_rgb(244, 114, 182),
    Color32::from_rgb(163, 230, 53),
    Color32::from_rgb(250, 204, 21),
    Color32::from_rgb(248, 113, 113),
];

pub fn palette(index: usize) -> Color32 {
    PALETTE[index % PALETTE.len()]
}

/// Glyphs from the system icon font (Segoe Fluent Icons / Segoe MDL2 Assets,
/// which share code points).
pub mod icon {
    pub const MICROPHONE: &str = "\u{E720}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUTE: &str = "\u{E74F}";
    pub const SPEAKERS: &str = "\u{E7F5}";
    pub const HEADPHONES: &str = "\u{E7F6}";
    pub const APP: &str = "\u{ECAA}";
    pub const AUDIO: &str = "\u{E8D6}";
    pub const ADD: &str = "\u{E710}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const MORE: &str = "\u{E712}";
    pub const DELETE: &str = "\u{E74D}";
    pub const EQUALIZER: &str = "\u{E9E9}";
    pub const UP: &str = "\u{E70E}";
    pub const DOWN: &str = "\u{E70D}";
    pub const BACK: &str = "\u{E72B}";
    pub const CLOSE: &str = "\u{E711}";
    pub const MINUS: &str = "\u{E738}";
    pub const LOCK: &str = "\u{E72E}";
    pub const WINDOW_MINIMIZE: &str = "\u{E921}";
    pub const WINDOW_MAXIMIZE: &str = "\u{E922}";
    pub const WINDOW_RESTORE: &str = "\u{E923}";
    pub const WINDOW_CLOSE: &str = "\u{E8BB}";
    pub const CHECK: &str = "\u{E73E}";
    pub const SAVE: &str = "\u{E74E}";
    pub const PALETTE: &str = "\u{E790}";
    pub const INFO: &str = "\u{E946}";
    pub const SYNC: &str = "\u{E8AB}";
    pub const OPEN_FILE: &str = "\u{E8E5}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const KEYBOARD: &str = "\u{E765}";
}

pub fn text(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

/// The pictures of Windows' emoji font, in one colour. It is large, and is
/// read when first asked for: the pictures come with the next frame.
pub fn emoji(ctx: &egui::Context, size: f32) -> FontId {
    static READ: std::sync::Once = std::sync::Once::new();
    READ.call_once(|| {
        if let Ok(bytes) = std::fs::read(fonts_dir().join("seguiemj.ttf")) {
            let families = vec![egui::epaint::text::InsertFontFamily { family: FontFamily::Name("emoji".into()), priority: egui::epaint::text::FontPriority::Highest }];
            ctx.add_font(egui::epaint::text::FontInsert::new("ui-emoji", FontData::from_owned(bytes), families));
            ctx.request_repaint();
        }
    });
    FontId::new(size, FontFamily::Name("emoji".into()))
}

fn fonts_dir() -> std::path::PathBuf {
    let windows = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    windows.join("Fonts")
}

/// Use the fonts Windows ships with, so the interface looks native and
/// covers every script, falling back to egui's built-in font.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let dir = fonts_dir();
    let mut load = |name: &str, files: &[&str]| -> bool {
        for file in files {
            if let Ok(bytes) = std::fs::read(dir.join(file)) {
                fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
                return true;
            }
        }
        false
    };
    let has_regular = load("ui", &["segoeui.ttf"]);
    let has_strong = load("ui-strong", &["seguisb.ttf", "segoeuib.ttf"]);
    let has_icons = load("ui-icons", &["SegoeIcons.ttf", "segmdl2.ttf"]);

    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let family = |first: Option<&str>| -> Vec<String> {
        first.map(str::to_owned).into_iter().chain(fallback.iter().cloned()).collect()
    };
    fonts.families.insert(FontFamily::Proportional, family(has_regular.then_some("ui")));
    let strong = if has_strong { Some("ui-strong") } else { has_regular.then_some("ui") };
    fonts.families.insert(FontFamily::Name("strong".into()), family(strong));
    fonts.families.insert(FontFamily::Name("icons".into()), family(has_icons.then_some("ui-icons")));
    // Until its own font is read (see `emoji`).
    fonts.families.insert(FontFamily::Name("emoji".into()), family(None));
    ctx.set_fonts(fonts);
}

/// Base egui style for the few stock widgets we use (text fields, tooltips,
/// scroll bars), in the current colours.
fn install_style(ctx: &egui::Context) {
    let c = col();
    ctx.set_visuals(if c.light { egui::Visuals::light() } else { egui::Visuals::dark() });
    ctx.all_styles_mut(|style| {
        let visuals = &mut style.visuals;
        visuals.panel_fill = c.background;
        visuals.window_fill = c.card;
        visuals.extreme_bg_color = c.header;
        visuals.override_text_color = Some(c.text);
        visuals.selection.bg_fill = c.control.gamma_multiply(0.45);
        visuals.selection.stroke = egui::Stroke::new(1.0, c.control);
        visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, c.border);
        visuals.widgets.inactive.bg_fill = c.raised;
        visuals.widgets.inactive.weak_bg_fill = c.raised;
        visuals.widgets.hovered.bg_fill = c.raised_hover;
        visuals.widgets.hovered.weak_bg_fill = c.raised_hover;
        visuals.widgets.active.bg_fill = c.raised_hover;
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating = true;
        style.interaction.tooltip_delay = TOOLTIP_DELAY;
        // The words of the window are not a text to mark with the mouse:
        // only what is typed into a field can be marked.
        style.interaction.selectable_labels = false;
        // Hints wrap at this width, so that a long one fits a narrow window
        // instead of running off its edge.
        style.spacing.tooltip_width = 280.0;
    });
}
