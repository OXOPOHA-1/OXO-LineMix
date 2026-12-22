//! The window of the voice changer: the characters as tiles to pick from
//! with the knobs of the one picked under them, the pitch of the whole voice
//! with its named places the same way, autotune, and the voice of the neural
//! network on a tab of its own.

use egui::Response;
use linemix_engine::fx::VoiceChoice;

use super::*;

/// The tiles of the voices: how many in a row, how tall, and how far apart.
const COLUMNS: usize = 5;
const TILE_HEIGHT: f32 = 60.0;
const GAP: f32 = 6.0;
/// The side of a voice's picture.
const PICTURE: f32 = 26.0;

/// The voice changer: the two ways as tabs, what the one chosen is under
/// them if hints are wanted, and then what it has to set. `load` is the
/// share of one core the effect takes, if it runs.
pub(super) fn voice_panel(ui: &mut Ui, accent: Color32, strings: &Strings, spec: &mut VoiceSpec, load: Option<f32>, hints: bool) {
    *spec = spec.sanitised();
    let chosen = VoiceWay::ALL.iter().position(|way| *way == spec.way).unwrap_or(0);
    if let Some(choice) = widgets::segmented(ui, &strings.voice_ways, chosen) {
        spec.way = VoiceWay::ALL[choice];
    }
    if hints {
        let hint = match spec.way {
            VoiceWay::Shift => strings.hint_voice,
            VoiceWay::Network => strings.hint_voice_network,
        };
        ui.add_space(4.0);
        faint(ui, hint, theme::col().text_dim);
    }
    ui.add_space(4.0);
    match spec.way {
        VoiceWay::Shift => shift_panel(ui, accent, strings, spec, hints),
        VoiceWay::Network => network_panel(ui, strings, load),
    }
    ui.add_space(4.0);
}

/// A line of small print.
fn faint(ui: &mut Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(color)).wrap());
}

/// What belongs together, on a sheet of its own.
fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(theme::col().background).corner_radius(CornerRadius::same(10)).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

/// The ground of something to pick, the chosen one tinted and edged; what is
/// to be written on it is left to the caller, in the ink returned.
fn ground(ui: &Ui, rect: Rect, on: bool, response: &Response) -> Color32 {
    let c = theme::col();
    let resting = if on { widgets::lerp_color(c.raised, c.control, 0.24) } else { c.raised };
    let fill = if response.is_pointer_button_down_on() {
        widgets::lerp_color(resting, c.background, 0.5)
    } else if response.hovered() {
        widgets::lerp_color(resting, c.text, 0.07)
    } else {
        resting
    };
    let edge = if on { widgets::lerp_color(c.control, c.text, 0.1) } else { widgets::lerp_color(c.raised, c.text, 0.1) };
    ui.painter().rect(rect, CornerRadius::same(8), fill, egui::Stroke::new(if on { 1.5 } else { 1.0 }, edge), egui::StrokeKind::Inside);
    if on || response.hovered() { c.text } else { c.text_dim }
}

/// One small cell to pick, with a word in it.
fn cell(ui: &Ui, rect: Rect, name: &str, word: &str, on: bool) -> Response {
    let response = ui.interact(rect, ui.scope_id().with(("voice-cell", name)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let ink = ground(ui, rect, on, &response);
    let galley = widgets::elided(ui, word, theme::text(12.0), ink, rect.width() - 8.0);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, ink);
    response
}

fn voice_name(voice: VoiceChoice, strings: &Strings) -> &'static str {
    match voice {
        VoiceChoice::AsIs => strings.pitch_as_is,
        VoiceChoice::Emperor => strings.pitch_emperor,
        VoiceChoice::Monster => strings.voice_monster,
        VoiceChoice::Gnome => strings.pitch_gnome,
        VoiceChoice::Chipmunk => strings.pitch_chipmunk,
        character => character_name(character.character(), strings),
    }
}

/// What is written on a voice's tile: a plain pitch says how much it is.
fn tile_name(voice: VoiceChoice, strings: &Strings) -> String {
    let name = voice_name(voice, strings);
    if voice.semitones() == 0.0 { name.to_owned() } else { format!("{name} {:+.0}", voice.semitones()).replace('-', "\u{2212}") }
}

/// Voices to pick from, all of one size, the chosen one lit. Returns the one
/// just picked.
fn tiles(ui: &mut Ui, strings: &Strings, voices: &[VoiceChoice], chosen: Option<VoiceChoice>) -> Option<VoiceChoice> {
    let rows = voices.len().div_ceil(COLUMNS);
    let height = rows as f32 * (TILE_HEIGHT + GAP) - GAP;
    let (grid, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let width = (grid.width() + GAP) / COLUMNS as f32 - GAP;
    let mut picked = None;
    for (place, voice) in voices.iter().copied().enumerate() {
        let (row, column) = (place / COLUMNS, place % COLUMNS);
        let corner = grid.min + vec2(column as f32 * (width + GAP), row as f32 * (TILE_HEIGHT + GAP));
        let tile = Rect::from_min_size(corner, vec2(width, TILE_HEIGHT));
        let response = ui.interact(tile, ui.scope_id().with(("voice-tile", voice as usize)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let ink = ground(ui, tile, chosen == Some(voice), &response);
        let square = Rect::from_center_size(pos2(tile.center().x, tile.top() + 23.0), egui::Vec2::splat(PICTURE));
        voice_icons::draw(ui.painter(), square, voice, ink);
        // A long name is written smaller rather than cut.
        let (name, room) = (tile_name(voice, strings), tile.width() - 8.0);
        let whole = ui.painter().layout_no_wrap(name.clone(), theme::text(12.0), ink).size().x <= room;
        let name = widgets::elided(ui, &name, theme::text(if whole { 12.0 } else { 11.0 }), ink, room);
        ui.painter().galley(pos2(tile.center().x - name.size().x / 2.0, tile.bottom() - 13.0 - name.size().y / 2.0), name, ink);
        if response.clicked() {
            picked = Some(voice);
        }
    }
    picked
}

/// A heading, and at the other end of its line what is to be known of what
/// is under it.
fn heading(ui: &mut Ui, title: &str, note: &str) {
    let line = Rect::from_min_size(ui.cursor().min + vec2(0.0, 2.0), vec2(ui.available_width(), 20.0));
    widgets::section(ui, title);
    let ink = theme::col().text_faint;
    let note = widgets::elided(ui, note, theme::text(11.5), ink, line.width() * 0.7);
    ui.painter().galley(line.right_center() - vec2(note.size().x + 4.0, note.size().y / 2.0), note, ink);
}

/// The usual voices. Two kinds, each with its own tiles and its own pitch
/// under them: the characters, and the pitch of the whole voice, which works
/// under a character too. And autotune.
fn shift_panel(ui: &mut Ui, accent: Color32, strings: &Strings, spec: &mut VoiceSpec, hints: bool) {
    let chosen = spec.choice();
    widgets::section(ui, strings.voice_characters);
    let character = tiles(ui, strings, &VoiceChoice::CHARACTERS, chosen);
    ui.add_space(4.0);
    card(ui, |ui| character_knobs(ui, accent, strings, spec));
    heading(ui, strings.voice_pitch, if hints { strings.voice_pitch_note } else { "" });
    let pitch = tiles(ui, strings, &VoiceChoice::PITCHES, chosen);
    ui.add_space(4.0);
    card(ui, |ui| {
        // The notch is the voice's own pitch, and a double-click goes back
        // to it, whatever stands at the pitch chosen.
        let text = semitones(spec.pitch);
        param(ui, accent, strings.p_pitch, &mut spec.pitch, VoiceSpec::default().pitch, (-MAX_SEMITONES, MAX_SEMITONES), Scale::Linear(0.1), &text);
    });
    ui.add_space(4.0);
    card(ui, |ui| autotune(ui, accent, strings, spec));
    // Last: a number being typed when another voice is clicked is taken
    // above, and belongs to the voice it was typed for.
    if let Some(voice) = character.or(pitch) {
        spec.choose(voice);
        ui.ctx().request_repaint();
    }
}

/// With its sign, a minus as wide as a plus; nothing moved has none.
fn signed(value: f32, text: String) -> String {
    if value == 0.0 { text.replace(['+', '-'], "") } else { text.replace('-', "\u{2212}") }
}

fn semitones(value: f32) -> String {
    signed(value, format!("{value:+.1}"))
}

/// What a character has: how much of it there is, its pitch and its timbre.
/// The last two are there without one as well, to be seen and not to be
/// moved: what is under them stays in its place whatever is picked.
fn character_knobs(ui: &mut Ui, accent: Color32, strings: &Strings, spec: &mut VoiceSpec) {
    let d = VoiceSpec::default();
    let amount = format!("{:.0}%", spec.amount * 100.0);
    param(ui, accent, strings.p_voice_amount, &mut spec.amount, d.amount, (0.0, 1.0), Scale::Percent(0.01), &amount);
    let picked = spec.character != VoiceCharacter::NoCharacter;
    ui.add_enabled_ui(picked, |ui| {
        // Without a character they say nothing, whatever an older version
        // may have left in them.
        let (mut none, mut nothing) = (d.shift, d.formant);
        let (shift, formant) = if picked { (&mut spec.shift, &mut spec.formant) } else { (&mut none, &mut nothing) };
        let told = |ui: &mut Ui, name: &str, hint: &str, value: &mut f32, most: f32, scale: Scale, text: String| {
            let row = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), ROW_HEIGHT));
            param(ui, accent, name, value, 0.0, (-most, most), scale, &text);
            let word = Rect::from_min_size(row.min, vec2(row_columns(row).0 - 10.0, row.height()));
            ui.interact(word, ui.scope_id().with(("voice-told", name)), Sense::hover()).on_hover_text(hint);
        };
        let text = semitones(*shift);
        told(ui, strings.p_voice_shift, strings.p_voice_shift_hint, shift, MAX_VOICE_SHIFT, Scale::Linear(0.1), text);
        let text = signed(*formant, format!("{:+.0}%", *formant * 100.0));
        told(ui, strings.p_voice_formant, strings.p_voice_formant_hint, formant, MAX_VOICE_FORMANT, Scale::Percent(0.01), text);
    });
}

/// Autotune: one slider while it is off; its speed and its key once it is on.
fn autotune(ui: &mut Ui, accent: Color32, strings: &Strings, spec: &mut VoiceSpec) {
    let d = VoiceSpec::default();
    let tune = if spec.tune <= 0.0 { strings.off.to_owned() } else { format!("{:.0}%", spec.tune * 100.0) };
    param(ui, accent, strings.voice_tune, &mut spec.tune, d.tune, (0.0, MAX_TUNE), Scale::Percent(0.01), &tune);
    if spec.tune <= 0.0 {
        return;
    }
    // From 100% on the voice is on the note at once, whatever the speed.
    ui.add_enabled_ui(spec.tune < 1.0, |ui| {
        let speed = if spec.tune_speed_ms <= 0.0 { strings.tune_instant.to_owned() } else { milliseconds(spec.tune_speed_ms, strings) };
        param(ui, accent, strings.p_tune_speed, &mut spec.tune_speed_ms, d.tune_speed_ms, (0.0, MAX_TUNE_SPEED_MS), Scale::Linear(1.0), &speed);
    });
    ui.add_space(4.0);
    key_row(ui, strings, spec);
    ui.add_space(2.0);
    faint(ui, strings.tune_hint, theme::col().text_faint);
}

/// The white keys of an octave, and the black ones with the white key each
/// stands after; the notes counted from C.
const WHITE_KEYS: [usize; 7] = [0, 2, 4, 5, 7, 9, 11];
const BLACK_KEYS: [(usize, usize); 5] = [(1, 0), (3, 1), (6, 3), (8, 4), (10, 5)];

/// What the voice is tuned to: every note, or a key picked on a keyboard and
/// its scale. The notes the voice may land on are dotted.
fn key_row(ui: &mut Ui, strings: &Strings, spec: &mut VoiceSpec) {
    const HEIGHT: f32 = 52.0;
    const SIDE: f32 = 84.0;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    let every = Rect::from_min_size(row.min, vec2(SIDE, HEIGHT));
    if cell(ui, every, "every", strings.tune_all_notes, spec.tune_key < 0).clicked() {
        spec.tune_key = -1;
    }
    let side = Rect::from_min_max(pos2(row.right() - SIDE, row.top()), row.max);
    ui.add_enabled_ui(spec.tune_key >= 0, |ui| {
        let half = (HEIGHT - 4.0) / 2.0;
        for (place, (minor, word)) in [(false, strings.tune_major), (true, strings.tune_minor)].into_iter().enumerate() {
            let rect = Rect::from_min_size(side.min + vec2(0.0, place as f32 * (half + 4.0)), vec2(SIDE, half));
            if cell(ui, rect, word, &capitalised(word), spec.tune_key >= 0 && spec.tune_minor == minor).clicked() {
                spec.tune_minor = minor;
            }
        }
    });
    let keyboard = Rect::from_min_max(pos2(every.right() + 8.0, row.top()), pos2(side.left() - 8.0, row.bottom()));
    if let Some(note) = keys(ui, keyboard, strings, spec) {
        spec.tune_key = note as i32;
    }
}

/// An octave of a keyboard with the key lit and a dot on each note the voice
/// may land on. Returns the key just pressed.
fn keys(ui: &Ui, rect: Rect, strings: &Strings, spec: &VoiceSpec) -> Option<usize> {
    let c = theme::col();
    let landing = spec.tune_notes();
    let step = (rect.width() + 2.0) / WHITE_KEYS.len() as f32;
    let black = vec2((step * 0.6).round(), (rect.height() * 0.56).round());
    let white_ink = if c.light { c.card } else { widgets::lerp_color(c.raised, c.text, 0.22) };
    let black_ink = if c.light { widgets::lerp_color(c.text, c.card, 0.12) } else { c.card };
    let mut pressed = None;
    let mut key = |note: usize, area: Rect, ground: Color32, named: bool| {
        let response = ui.interact(area, ui.scope_id().with(("voice-key", note)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let root = spec.tune_key == note as i32;
        let resting = if root { c.control } else { ground };
        let fill = if response.hovered() { widgets::lerp_color(resting, c.text, 0.12) } else { resting };
        // Between white keys a dark line; around a black one, which in the
        // dark is hardly darker than what is behind it, a light one.
        let edge = match (c.light, named) {
            (true, _) => widgets::lerp_color(ground, c.text, 0.3),
            (false, true) => widgets::lerp_color(ground, c.background, 0.7),
            (false, false) => widgets::lerp_color(ground, c.text, 0.2),
        };
        ui.painter().rect(area, CornerRadius { nw: 2, ne: 2, sw: 5, se: 5 }, fill, egui::Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        let mark = if root { theme::on_control() } else { c.control };
        if named {
            let ink = if root { theme::on_control() } else { c.text_dim };
            ui.painter().text(pos2(area.center().x, area.bottom() - 10.0), Align2::CENTER_CENTER, strings.tune_notes[note], theme::text(10.0), ink);
        }
        if landing & 1 << note != 0 {
            let dot = if named { area.bottom() - 20.0 } else { area.bottom() - 7.0 };
            // On a light key a light lime is lost: edged with its own shade.
            ui.painter().circle(pos2(area.center().x, dot), 2.4, mark, egui::Stroke::new(if c.light { 0.8 } else { 0.0 }, widgets::lerp_color(mark, c.text, 0.45)));
        }
        if response.on_hover_text(strings.tune_notes[note]).clicked() {
            pressed = Some(note);
        }
    };
    for (place, note) in WHITE_KEYS.into_iter().enumerate() {
        let left = rect.left() + place as f32 * step;
        key(note, Rect::from_min_max(pos2(left, rect.top()), pos2(left + step - 2.0, rect.bottom())), white_ink, true);
    }
    // Over the white ones, so that a click on them is theirs.
    for (note, after) in BLACK_KEYS {
        let centre = rect.left() + (after + 1) as f32 * step - 1.0;
        key(note, Rect::from_min_size(pos2(centre - black.x / 2.0, rect.top()), black), black_ink, false);
    }
    pressed
}

fn capitalised(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// The share of one core at which the network voice may come too late: its
/// work is done in pieces, one for every 13 ms of sound, and now and then a
/// piece takes nearly twice as long as the others.
const NETWORK_TOO_SLOW: f32 = 0.4;

/// The network's voice: who it is, and what it takes of the processor, with
/// a word if that is too much for this one. It has nothing to set.
fn network_panel(ui: &mut Ui, strings: &Strings, load: Option<f32>) {
    let c = theme::col();
    card(ui, |ui| {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
        let centre = pos2(row.left() + 22.0, row.center().y);
        ui.painter().circle(centre, 22.0, widgets::lerp_color(c.raised, c.control, 0.24), egui::Stroke::new(1.5, widgets::lerp_color(c.control, c.text, 0.1)));
        voice_icons::draw(ui.painter(), Rect::from_center_size(centre, egui::Vec2::splat(PICTURE)), VoiceChoice::Woman, c.text);
        let left = centre.x + 22.0 + 12.0;
        ui.painter().text(pos2(left, row.center().y - 9.0), Align2::LEFT_CENTER, strings.voice_woman, theme::strong(14.0), c.text);
        let note = widgets::elided(ui, strings.voice_network_note, theme::text(12.0), c.text_dim, row.right() - left);
        ui.painter().galley(pos2(left, row.center().y + 10.0 - note.size().y / 2.0), note, c.text_dim);

        ui.add_space(4.0);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::hover());
        let (_, slider, field) = row_columns(row);
        let slow = load.is_some_and(|load| load >= NETWORK_TOO_SLOW);
        ui.painter().text(row.left_center(), Align2::LEFT_CENTER, strings.voice_network_load, theme::text(13.0), c.text);
        let track = Rect::from_center_size(slider.center(), vec2(slider.width(), 6.0));
        ui.painter().rect_filled(track, CornerRadius::same(3), c.track);
        let taken = Rect::from_min_size(track.min, vec2(track.width() * load.unwrap_or(0.0).clamp(0.0, 1.0), track.height()));
        ui.painter().rect_filled(taken, CornerRadius::same(3), if slow { c.warning } else { c.control });
        let share = load.map_or_else(|| "\u{2013}".to_owned(), |load| strings.voice_network_share.replace("{share}", &percent(load)));
        ui.painter().text(pos2(field.right(), row.center().y), Align2::RIGHT_CENTER, share, theme::text(12.0), if slow { c.warning } else { c.text_dim });
        if slow {
            faint(ui, strings.voice_network_slow, c.warning);
        }
    });
    // The figure moves by itself, and comes back by itself when there was
    // none for a moment.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Shape};

    use super::*;
    use crate::i18n;

    /// How wide the window's inside is: 500 less the margins.
    const WIDTH: f32 = 484.0;

    /// A setting of the first tab.
    fn woman() -> VoiceSpec {
        VoiceSpec { character: VoiceCharacter::Woman, amount: 0.8, shift: -4.0, formant: -0.06, ..VoiceSpec::default() }
    }

    struct Window<'a> {
        ctx: egui::Context,
        strings: &'a Strings,
        load: Option<f32>,
        hints: bool,
    }

    impl<'a> Window<'a> {
        fn new(strings: &'a Strings) -> Self {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            Self { ctx, strings, load: None, hints: true }
        }

        /// One frame of the voice's settings with these events, and the words
        /// written in it, each with the middle of its place.
        fn frame(&self, spec: &mut VoiceSpec, events: Vec<Event>) -> Vec<(String, Pos2)> {
            fn words(shape: &Shape, all: &mut Vec<(String, Pos2)>) {
                match shape {
                    Shape::Text(text) => all.push((text.galley.text().to_owned(), text.pos + text.galley.rect.center().to_vec2())),
                    Shape::Vec(shapes) => shapes.iter().for_each(|shape| words(shape, all)),
                    _ => {}
                }
            }
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, 900.0))), events, ..Default::default() };
            let mut output = self.ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                voice_panel(ui, theme::palette(0), self.strings, spec, self.load, self.hints);
            });
            // Nothing is painted here, so nobody takes the textures.
            output.textures_delta.clear();
            let mut all = Vec::new();
            output.shapes.iter().for_each(|clipped| words(&clipped.shape, &mut all));
            all
        }

        fn text(&self, spec: &mut VoiceSpec) -> String {
            self.frame(spec, vec![]).into_iter().map(|(word, _)| word + "\n").collect()
        }

        /// Where `word` is written.
        fn place(&self, spec: &mut VoiceSpec, word: &str) -> Pos2 {
            let all = self.frame(spec, vec![]);
            all.iter().find(|(written, _)| written == word).unwrap_or_else(|| panic!("no {word:?} in {all:?}")).1
        }

        /// Taken hold of at one place and let go of at another.
        fn drag(&self, spec: &mut VoiceSpec, from: Pos2, to: Pos2) {
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            for events in [vec![Event::PointerMoved(from)], vec![button(from, true)], vec![Event::PointerMoved(from.lerp(to, 0.5))], vec![Event::PointerMoved(to)], vec![button(to, false)], vec![]] {
                self.frame(spec, events);
            }
        }

        fn click(&self, spec: &mut VoiceSpec, at: Pos2) {
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            for events in [vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![]] {
                self.frame(spec, events);
            }
        }
    }

    #[test]
    fn a_click_on_a_tab_turns_the_way_and_leaves_the_settings_alone() {
        let window = Window::new(i18n::all()[0]);
        let mut spec = woman();
        for (tab, way) in [(1, VoiceWay::Network), (0, VoiceWay::Shift)] {
            let at = window.place(&mut spec, window.strings.voice_ways[tab]);
            window.click(&mut spec, at);
            assert_eq!(spec, VoiceSpec { way, ..woman() });
        }
    }

    #[test]
    fn each_tab_shows_its_own_and_a_processor_too_slow_is_warned_of() {
        for strings in i18n::all() {
            let mut window = Window::new(strings);
            let usual = window.text(&mut woman());
            // The names whole: one cut short would end in dots.
            for voice in VoiceChoice::all() {
                assert!(usual.lines().any(|line| line == tile_name(voice, strings)), "{voice:?} in {usual}");
            }
            assert!(usual.contains(strings.voice_tune) && usual.contains(strings.hint_voice), "{usual}");
            assert!(usual.lines().any(|line| line == strings.voice_pitch_note), "{usual}");
            assert!(!usual.contains(strings.voice_network_note) && !usual.contains(strings.hint_voice_network), "{usual}");
            // At rest, at work, and at more work than there is time for.
            for (load, share, slow) in [(None, "\u{2013}", false), (Some(0.14), "14%", false), (Some(NETWORK_TOO_SLOW + 0.05), "45%", true)] {
                window.load = load;
                let network = window.text(&mut VoiceSpec { way: VoiceWay::Network, ..woman() });
                assert!(!network.contains(strings.voice_tune) && !network.contains(strings.voice_robot), "{network}");
                assert!(network.contains(strings.voice_network_note) && network.contains(strings.hint_voice_network), "{network}");
                assert!(network.contains(share) && !network.contains("{share}"), "{network}");
                assert_eq!(network.contains(strings.voice_network_slow), slow, "{network}");
            }
            // The words about them are hints, and can be switched off.
            window.hints = false;
            for way in VoiceWay::ALL {
                let bare = window.text(&mut VoiceSpec { way, ..woman() });
                assert!(!bare.contains(strings.hint_voice) && !bare.contains(strings.hint_voice_network), "{bare}");
                assert!(!bare.contains(strings.voice_pitch_note), "{bare}");
            }
        }
    }

    #[test]
    fn a_click_on_a_tile_picks_its_voice_and_the_one_left_is_found_as_it_was() {
        let window = Window::new(i18n::all()[0]);
        let mut spec = woman();
        for voice in VoiceChoice::all().rev().chain([VoiceChoice::AsIs, VoiceChoice::Woman]) {
            let at = window.place(&mut spec, &tile_name(voice, window.strings));
            window.click(&mut spec, at);
            assert_eq!(spec.choice(), Some(voice));
        }
        assert_eq!(spec, woman());
        // On the picture as well as on the name.
        let at = window.place(&mut spec, window.strings.voice_robot) - vec2(0.0, 24.0);
        window.click(&mut spec, at);
        assert_eq!(spec.choice(), Some(VoiceChoice::Robot));
    }

    #[test]
    fn a_number_being_typed_goes_to_the_voice_it_was_typed_for() {
        let strings = i18n::all()[0];
        // Left when the mouse goes down on another voice, as in the program;
        // and when it comes up, together with the click itself.
        for left_on in [egui::SurrenderFocusOn::Presses, egui::SurrenderFocusOn::Clicks] {
            let window = Window::new(strings);
            window.ctx.options_mut(|options| options.input_options.surrender_focus_on = left_on);
            let mut spec = woman();
            let number = window.place(&mut spec, "\u{2212}4.0");
            window.click(&mut spec, number);
            window.frame(&mut spec, vec![]);
            window.frame(&mut spec, vec![Event::Text("3".into())]);
            // Not taken yet.
            assert_eq!(spec, woman());
            let robot = window.place(&mut spec, strings.voice_robot);
            window.click(&mut spec, robot);
            assert_eq!((spec.choice(), spec.shift), (Some(VoiceChoice::Robot), 0.0), "{left_on:?}");
            let back = window.place(&mut spec, strings.voice_woman);
            window.click(&mut spec, back);
            assert_eq!(spec, VoiceSpec { shift: 3.0, ..woman() }, "{left_on:?}");
        }
    }

    #[test]
    fn a_character_has_a_pitch_of_its_own_and_the_whole_voice_another() {
        for strings in i18n::all() {
            let window = Window::new(strings);
            for voice in VoiceChoice::all() {
                let mut start = VoiceSpec::default();
                start.choose(voice);
                let is_character = voice.character() != VoiceCharacter::NoCharacter;
                // Both are there with every voice, and in the same places.
                for (name, own) in [(strings.p_voice_shift, true), (strings.p_pitch, false)] {
                    let mut spec = start;
                    let row = window.place(&mut spec, name);
                    let end = pos2(400.0, row.y);
                    window.drag(&mut spec, pos2(300.0, row.y), end);
                    let (shift, pitch) = (spec.shift, spec.pitch);
                    assert_eq!(VoiceSpec { shift: start.shift, pitch: start.pitch, ..spec }, start, "{voice:?}, {name}");
                    if own {
                        assert_eq!((shift > 1.0, pitch), (is_character, start.pitch), "{voice:?}, {name}: {shift}, {pitch}");
                    } else {
                        assert!(shift == start.shift && pitch != start.pitch && pitch > 1.0, "{voice:?}, {name}: {shift}, {pitch}");
                    }
                }
            }
        }
    }

    #[test]
    fn what_is_under_the_tiles_stays_in_its_place_whichever_is_picked() {
        let strings = i18n::all()[0];
        let window = Window::new(strings);
        let places = |spec: &mut VoiceSpec| [strings.p_voice_amount, strings.p_voice_shift, strings.p_voice_formant, strings.p_pitch, strings.voice_tune].map(|word| window.place(spec, word));
        let first = places(&mut VoiceSpec::default());
        for voice in VoiceChoice::all() {
            let mut spec = VoiceSpec::default();
            spec.choose(voice);
            assert_eq!(places(&mut spec), first, "{voice:?}");
        }
    }

    #[test]
    fn what_an_older_version_left_without_a_character_is_not_shown() {
        let window = Window::new(i18n::all()[0]);
        let mut left = VoiceSpec { shift: -4.0, formant: -0.06, ..VoiceSpec::default() };
        let text = window.text(&mut left);
        assert!(!text.contains("\u{2212}4.0") && !text.contains("\u{2212}6%"), "{text}");
        assert_eq!((left.shift, left.formant), (-4.0, -0.06));
    }

    #[test]
    fn the_key_is_picked_on_the_keyboard_and_the_scale_beside_it() {
        let strings = i18n::all()[0];
        let window = Window::new(strings);
        let mut spec = VoiceSpec { tune: 0.5, ..VoiceSpec::default() };
        // Off, nothing of it but its slider is there.
        assert!(!window.text(&mut VoiceSpec::default()).contains(strings.tune_all_notes));
        // The scale waits for a key.
        let minor = window.place(&mut spec, &capitalised(strings.tune_minor));
        window.click(&mut spec, minor);
        assert!(!spec.tune_minor);
        for note in WHITE_KEYS {
            let at = window.place(&mut spec, strings.tune_notes[note]);
            window.click(&mut spec, at);
            assert_eq!(spec.tune_key, note as i32);
        }
        let first = window.place(&mut spec, strings.tune_notes[0]);
        let step = window.place(&mut spec, strings.tune_notes[2]).x - first.x;
        for (note, after) in BLACK_KEYS {
            window.click(&mut spec, first + vec2((after as f32 + 0.5) * step, -32.0));
            assert_eq!(spec.tune_key, note as i32);
        }
        window.click(&mut spec, minor);
        assert!(spec.tune_minor);
        let every = window.place(&mut spec, strings.tune_all_notes);
        window.click(&mut spec, every);
        assert_eq!(spec.tune_key, -1);
    }

    #[test]
    fn the_line_under_a_network_voice_says_so_and_nothing_of_the_other_tab() {
        for strings in i18n::all() {
            let line = |way| effect_summary(&Effect::Voice(VoiceSpec { way, tune: 1.0, ..woman() }), strings);
            assert_eq!(line(VoiceWay::Network), strings.voice_ways[1]);
            assert!(line(VoiceWay::Shift).starts_with(strings.voice_woman));
        }
    }
}
