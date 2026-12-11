//! Reading equaliser settings written by other programs: Equalizer APO
//! configuration files (`*.txt`) and Peace presets (`*.peace`).
//!
//! Only the file formats are understood here; no code of either program is
//! used. What comes out is an ordinary [`EqSpec`] (a preamp and a list of
//! bands) and, from Equalizer APO, the other effects of the file that have a
//! counterpart here, in the order the file has them: delays, simple channel
//! mixes, convolution, plugins. Included files are followed. Whatever has no
//! counterpart is reported in [`Imported::notes`] rather than silently
//! dropped, so the user knows what the import does not cover.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crossbeam_channel::Receiver;
use linemix_engine::fx::{Channels, CurvePoint, MAX_BANDS, MAX_CURVE_POINTS, MAX_DELAY_MS, PASS_SLOPES, PassCharacter, SpectralMode, SpectralSection};
use linemix_engine::{Band, BandKind, ConvolveSpec, DelaySpec, Effect, EqSpec, PluginSpec, SpectralSpec, StereoSpec, plugin};

/// Something in the file that was not, or not fully, carried over.
#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    /// A command or feature that has no counterpart here.
    Unsupported(String),
    /// The file has settings for several devices; the first set was taken.
    OtherDevices,
    /// Settings for single channels or extra speakers were left out.
    OtherChannels,
    /// The file pulls in another file, which has to be imported by itself.
    Include(String),
    /// An included file that is not there.
    IncludeMissing(String),
    /// An included file that includes itself, or files nested too deep.
    IncludeLoop(String),
    /// A plugin was added, but with its own default settings: the file's
    /// were in a form it may not take.
    PluginState(String),
    /// More effects than the chain had room for; this many were left out.
    TooManyEffects(usize),
    /// A filter of a design that has no counterpart (Bessel, Chebyshev).
    IirDesign(String),
    /// More bands than one equaliser holds; this many were left out.
    TooManyBands(usize),
    /// Peace effects (balance, surround, delays and so on) were left out.
    Effects,
    /// A line that looked like a filter but could not be understood.
    Unreadable(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// The file's name without extension.
    pub name: String,
    pub eq: EqSpec,
    /// A curve given point by point (Equalizer APO's GraphicEQ), if the
    /// file has one.
    pub curve: Option<SpectralSpec>,
    /// The other effects, in the order the file has them. A plugin's
    /// `instance` is 0 here: the chain it goes into gives it one.
    pub effects: Vec<Effect>,
    /// Where the equaliser (and the curve after it) goes among `effects`:
    /// before `effects[eq_at]`, which is where the file's first filter was.
    pub eq_at: usize,
    pub notes: Vec<Note>,
    /// Plugins among `effects` that LineMix can do with its own effects:
    /// the plugin's path (as in its `PluginSpec`), which one it is, and the
    /// effect with its settings, in the order the plugins come.
    pub natives: Vec<(String, crate::plugin_settings::Known, Effect)>,
}

impl Imported {
    /// Put LineMix's own effect in the place of every plugin it can do.
    pub fn use_natives(&mut self) {
        let mut natives = std::mem::take(&mut self.natives).into_iter().peekable();
        let mut replaced: Vec<String> = Vec::new();
        for effect in &mut self.effects {
            if let Effect::Plugin(spec) = effect
                && natives.peek().is_some_and(|(path, _, _)| *path == spec.path)
                && let Some((_, _, native)) = natives.next()
            {
                let file = Path::new(&spec.path).file_name().map(|file| file.to_string_lossy().into_owned()).unwrap_or_default();
                replaced.push(file);
                *effect = native;
            }
        }
        // A plugin that is not used any more has no settings to lose.
        let still_plugins: Vec<String> = self
            .effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Plugin(spec) => Path::new(&spec.path).file_name().map(|file| file.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        self.notes.retain(|note| !matches!(note, Note::PluginState(file) if replaced.contains(file) && !still_plugins.contains(file)));
    }
}

/// Read a file of either kind, decided by its extension.
pub fn read(path: &Path) -> Result<Imported, String> {
    if std::fs::metadata(path).map_err(|error| error.to_string())?.len() > MAX_SETTINGS_FILE {
        return Err("the file is too large for a settings file".into());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let name = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let is_peace = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("peace"));
    if is_peace {
        let (eq, notes) = peace(&decode(&bytes));
        return Ok(Imported { name, eq, curve: None, effects: Vec::new(), eq_at: 0, notes, natives: Vec::new() });
    }
    let apo = read_apo(&bytes, Some(path));
    Ok(Imported { name, eq: apo.eq, curve: apo.curve, effects: apo.effects, eq_at: apo.eq_at, notes: apo.notes, natives: apo.natives })
}

/// The last `GraphicEQ:` line of an Equalizer APO file, as a curve:
/// "GraphicEQ: 25 -1.5; 40 0; 63 2.1" is pairs of frequency and gain.
#[cfg(test)]
fn graphic_eq(text: &str) -> Option<SpectralSpec> {
    let mut found = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        if key.trim().eq_ignore_ascii_case("GraphicEQ")
            && let Some(curve) = graphic_eq_value(value)
        {
            found = Some(curve);
        }
    }
    found
}

/// The value of one `GraphicEQ:` line as a curve, if it has any points.
fn graphic_eq_value(value: &str) -> Option<SpectralSpec> {
    let mut points: Vec<CurvePoint> = value
        .split(';')
        .filter_map(|pair| {
            let mut numbers = pair.split_whitespace().map(|number| number.replace(',', ".").parse::<f32>());
            match (numbers.next(), numbers.next()) {
                (Some(Ok(hz)), Some(Ok(db))) if hz.is_finite() && db.is_finite() && hz > 0.0 => Some(CurvePoint { hz, db }),
                _ => None,
            }
        })
        .collect();
    if points.is_empty() {
        return None;
    }
    points.sort_by(|a, b| a.hz.total_cmp(&b.hz));
    // A longer list is thinned evenly; the ends stay.
    if points.len() > MAX_CURVE_POINTS {
        let last = points.len() - 1;
        points = (0..MAX_CURVE_POINTS).map(|index| points[index * last / (MAX_CURVE_POINTS - 1)]).collect();
    }
    Some(SpectralSpec::only(SpectralMode::Eq, SpectralSection { points, ..SpectralSection::resting(SpectralMode::Eq) }).sanitised())
}

// ------------------------------------------------------------- text ----

/// Bytes of the system's legacy code page as text.
fn ansi(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let length = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if length <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; length as usize];
        MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut wide));
        String::from_utf16_lossy(&wide)
    }
}

/// UTF-8 if it is valid, otherwise the legacy code page. Peace writes the
/// latter; Equalizer APO's editor writes the former.
fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => ansi(bytes),
    }
}

/// The number a token starts with: `12dB` gives 12, `1000Hz` gives 1000.
fn leading_number(token: &str) -> Option<f64> {
    let end = token
        .char_indices()
        .find(|(index, c)| {
            !(c.is_ascii_digit() || *c == '.' || ((*c == '-' || *c == '+') && *index == 0))
                && !((*c == 'e' || *c == 'E') && token[index + 1..].starts_with(|n: char| n.is_ascii_digit() || n == '-'))
        })
        .map_or(token.len(), |(index, _)| index);
    token[..end].parse().ok()
}

// ------------------------------------------------------- band shapes ----

/// A filter as Equalizer APO describes one.
#[derive(Debug, Default, Clone, Copy)]
struct Described<'a> {
    /// `PK`, `LSC`, `HPQ` and so on.
    kind: &'a str,
    freq: f64,
    gain: f64,
    q: Option<f64>,
    /// Bandwidth in octaves.
    bandwidth: Option<f64>,
    /// Shelf slope in dB per octave.
    slope: Option<f64>,
}

/// Q of a shelf with slope parameter `s` (1 is the steepest without
/// overshoot) and a gain of `gain` dB.
fn shelf_q(s: f64, gain: f64) -> f64 {
    let a = 10f64.powf(gain / 40.0);
    1.0 / ((a + 1.0 / a) * (1.0 / s - 1.0) + 2.0).max(1e-9).sqrt()
}

/// Translate a described filter into a band, or `None` for a type that does
/// not exist or lacks a required value.
fn band(d: Described) -> Option<Band> {
    let given = |value: Option<f64>| value.filter(|v| *v != 0.0 && v.is_finite());
    let (q, bandwidth, slope) = (given(d.q), given(d.bandwidth), given(d.slope));
    // Bandwidth in octaves to Q; the two differ slightly near the top of
    // the spectrum, where the original's digital form bends the width.
    let from_bandwidth = |octaves: f64| {
        let ratio = 2f64.powf(octaves);
        ratio.sqrt() / (ratio - 1.0)
    };
    let width = bandwidth.map(from_bandwidth).or(q);
    let butterworth = std::f64::consts::FRAC_1_SQRT_2;
    if !(d.freq.is_finite() && d.freq > 0.0) {
        return None;
    }

    let mut shelf_slope = 0.0;
    let (kind, freq, q) = match d.kind {
        "PK" | "PEQ" | "Modal" => (BandKind::Peak, d.freq, width?),
        "LP" | "LPQ" => (BandKind::LowPass, d.freq, width.unwrap_or(butterworth)),
        "HP" | "HPQ" => (BandKind::HighPass, d.freq, width.unwrap_or(butterworth)),
        "BP" => (BandKind::BandPass, d.freq, width.unwrap_or(butterworth)),
        "NO" => (BandKind::Notch, d.freq, width.unwrap_or(30.0)),
        "AP" => (BandKind::AllPass, d.freq, width?),
        "LS" | "LSC" | "HS" | "HSC" => {
            let low = d.kind.starts_with('L');
            let kind = if low { BandKind::LowShelf } else { BandKind::HighShelf };
            // A slope overrides Q; neither means the default slope with the
            // frequency at the middle of the shelf.
            let (q, s) = match (slope, q) {
                (Some(slope), _) => {
                    // Kept as a slope too, so that the shelf keeps its
                    // steepness when its gain is changed here later.
                    shelf_slope = slope;
                    (shelf_q(slope / 12.0, d.gain), Some(slope / 12.0))
                }
                (None, Some(q)) => {
                    let a = 10f64.powf(d.gain / 40.0);
                    (q, Some(1.0 / ((1.0 / (q * q) - 2.0) / (a + 1.0 / a) + 1.0)))
                }
                (None, None) => (shelf_q(0.9, d.gain), None),
            };
            // Without the C the frequency names the corner of the shelf, not
            // its middle; move it there.
            let freq = match s {
                Some(s) if !d.kind.ends_with('C') && s > 0.0 => {
                    let shift = 10f64.powf(d.gain.abs() / (80.0 * s));
                    if low { d.freq * shift } else { d.freq / shift }
                }
                _ => d.freq,
            };
            (kind, freq, q)
        }
        _ => return None,
    };
    let gain = if kind.has_gain() { d.gain } else { 0.0 };
    Some(Band { shelf_slope_db: shelf_slope as f32, ..Band::new(kind, freq as f32, gain as f32, q as f32) })
}

/// A steep high-pass or low-pass of Peace's: `order` (which Peace calls its
/// quality), Linkwitz-Riley or Butterworth. Where the order is one of the
/// slopes a band has (12 to 48 dB per octave), it is one band; a steeper
/// one is a row of plain bands, one per section.
fn steep_cut(kind: BandKind, freq: f64, order: usize, linkwitz_riley: bool) -> Vec<Band> {
    let character = if linkwitz_riley { PassCharacter::LinkwitzRiley } else { PassCharacter::Butterworth };
    let butterworth = std::f32::consts::FRAC_1_SQRT_2;
    match PASS_SLOPES.iter().find(|slope| **slope as usize == order * 6) {
        Some(slope) => vec![Band { slope_db: *slope, character, ..Band::new(kind, freq as f32, 0.0, butterworth) }],
        None => cascade(order, linkwitz_riley).into_iter().map(|q| Band::new(kind, freq as f32, 0.0, q as f32)).collect(),
    }
}

/// The Q of each second-order section of a cut of `order`, for one plain
/// band each.
fn cascade(order: usize, linkwitz_riley: bool) -> Vec<f64> {
    if !linkwitz_riley {
        return butterworth_sections(order);
    }
    // A Butterworth of half the order, twice.
    let half = butterworth_sections(order / 2);
    let mut twice: Vec<f64> = half.iter().filter(|q| **q != 0.5).flat_map(|q| [*q, *q]).collect();
    if (order / 2) % 2 == 1 {
        // Two first-order halves make one section.
        twice.insert(0, 0.5);
    }
    twice
}

/// The second-order sections of a Butterworth filter of order `order`, as
/// their Q values. An odd order's remaining first-order part is stood in
/// for by a section with a Q of one half.
fn butterworth_sections(order: usize) -> Vec<f64> {
    let n = order as f64;
    let mut sections: Vec<f64> = (1..=order / 2)
        .map(|k| 1.0 / (-2.0 * (std::f64::consts::PI * (2.0 * k as f64 + n - 1.0) / (2.0 * n)).cos()))
        .collect();
    if order % 2 == 1 {
        sections.insert(0, 0.5);
    }
    sections
}

fn finish(preamp_db: f64, mut bands: Vec<Band>, notes: &mut Vec<Note>) -> EqSpec {
    if bands.len() > MAX_BANDS {
        notes.push(Note::TooManyBands(bands.len() - MAX_BANDS));
        bands.truncate(MAX_BANDS);
    }
    notes.dedup();
    EqSpec { enabled: true, preamp_db: preamp_db as f32, bands, ..EqSpec::default() }
}

// ------------------------------------------------------ Equalizer APO ----

/// Parse one `Filter` line's value.
fn apo_filter(value: &str) -> Result<Option<Band>, ()> {
    let value = value.replace(',', ".").replace('\u{a0}', "");
    let tokens: Vec<&str> = value.split_whitespace().collect();
    // Switched-off filters are simply not there.
    if tokens.first() != Some(&"ON") {
        return Ok(None);
    }
    let Some(kind_token) = tokens.get(1) else { return Err(()) };
    let letters = kind_token.len() - kind_token.trim_start_matches(|c: char| c.is_ascii_alphabetic()).len();
    let kind = &kind_token[..letters];
    if kind == "None" {
        return Ok(None);
    }
    let mut described = Described { kind, ..Described::default() };

    // A slope sits right after the type: "LS 12dB", "LSC 10.8 dB", "LS12dB".
    let rest = &kind_token[letters..];
    if let Some(slope) = leading_number(rest) {
        described.slope = Some(slope);
    } else if let Some(next) = tokens.get(2)
        && let Some(slope) = leading_number(next)
        && (next.ends_with("dB") || tokens.get(3) == Some(&"dB"))
    {
        described.slope = Some(slope);
    }

    let mut have_freq = false;
    let mut have_gain = false;
    for (index, token) in tokens.iter().enumerate().skip(1) {
        let next = tokens.get(index + 1).copied().unwrap_or("");
        match *token {
            "Fc" => {
                if let Some(mut freq) = leading_number(next) {
                    // Room EQ Wizard writes 1.000 for a thousand.
                    let digits = next.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                    let chars: Vec<char> = digits.chars().collect();
                    if chars.len() >= 5 && !digits.contains(['e', 'E']) && chars[chars.len() - 4] == '.' {
                        freq *= 1000.0;
                    }
                    described.freq = freq;
                    have_freq = true;
                }
            }
            "Gain" => {
                if let Some(gain) = leading_number(next) {
                    described.gain = gain;
                    have_gain = true;
                }
            }
            "Q" => described.q = leading_number(next),
            "BW" if next == "Oct" => described.bandwidth = tokens.get(index + 2).and_then(|t| leading_number(t)),
            _ => {}
        }
    }
    let needs_gain = matches!(kind, "PK" | "PEQ" | "Modal" | "LS" | "LSC" | "HS" | "HSC");
    if !have_freq || (needs_gain && !have_gain) {
        return Err(());
    }
    band(described).map(Some).ok_or(())
}

/// How deep files may include each other.
const MAX_INCLUDE_DEPTH: usize = 8;
/// Most files read through `Include:` lines in all, however they nest: a
/// file that names another many times over is not followed for ever.
const MAX_INCLUDED_FILES: usize = 64;
/// Largest settings file (or included file) that is read.
const MAX_SETTINGS_FILE: u64 = 1 << 20;
/// The sample rate a delay given in samples is taken at: the file does not
/// say, and this is the usual one.
const ASSUMED_RATE: f64 = 48_000.0;

/// A `Filter: ON IIR ...` line. Equalizer APO's own form gives raw
/// coefficients, which have no counterpart; a high-pass or low-pass named by
/// its design, order and frequency ("IIR HP Butterworth Order 4 Fc 80 Hz",
/// in whatever order and spelling) becomes the band of that slope, or a row
/// of bands where the order is not one of the slopes.
fn apo_iir(value: &str) -> Result<Vec<Band>, Note> {
    let value = value.replace(',', ".");
    let words: Vec<String> = value.split_whitespace().map(str::to_lowercase).collect();
    let has = |names: &[&str]| words.iter().any(|word| names.contains(&word.as_str()));
    let after = |names: &[&str]| words.iter().position(|word| names.contains(&word.as_str())).and_then(|at| words.get(at + 1)).and_then(|next| leading_number(next));
    if has(&["coefficients"]) {
        return Err(Note::Unsupported("IIR".into()));
    }
    let kind = if has(&["hp", "highpass", "high-pass", "hpq"]) {
        BandKind::HighPass
    } else if has(&["lp", "lowpass", "low-pass", "lpq"]) {
        BandKind::LowPass
    } else {
        return Err(Note::Unsupported("IIR".into()));
    };
    for design in ["bessel", "chebyshev", "chebyshev1", "chebyshev2", "elliptic"] {
        if has(&[design]) {
            return Err(Note::IirDesign(format!("IIR {design}")));
        }
    }
    let linkwitz_riley = words.iter().any(|word| word.starts_with("linkwitz") || word == "lr" || word.starts_with("lr") && word[2..].chars().all(|c| c.is_ascii_digit()));
    // "LR4" names its order itself.
    let named_order = words.iter().find_map(|word| word.strip_prefix("lr").filter(|rest| !rest.is_empty()).and_then(|rest| rest.parse::<f64>().ok()));
    let order = after(&["order"]).or(named_order).or_else(|| after(&["slope"]).map(|db| db / 6.0));
    let (Some(order), Some(freq)) = (order, after(&["fc"])) else { return Err(Note::Unsupported("IIR".into())) };
    let order = order.round();
    if !(1.0..=16.0).contains(&order) || !(freq.is_finite() && freq > 0.0) || (linkwitz_riley && order as usize % 2 == 1) {
        return Err(Note::Unsupported("IIR".into()));
    }
    Ok(steep_cut(kind, freq, order as usize, linkwitz_riley))
}

/// A `Copy` line as a mix of left and right: row `target` holds how much of
/// left and of right goes into it. `None` for anything that is not a mix of
/// those two (other channels, constants other than silence).
fn apo_copy(value: &str) -> Option<[[f64; 2]; 2]> {
    let channel = |name: &str| match name.trim() {
        "L" | "1" => Some(0),
        "R" | "2" => Some(1),
        _ => None,
    };
    let factor = |text: &str| -> Option<f64> {
        let text = text.trim();
        match text.strip_suffix("dB").or_else(|| text.strip_suffix("db")) {
            Some(db) => db.trim().parse::<f64>().ok().map(|db| 10f64.powf(db / 20.0)),
            None => text.parse::<f64>().ok(),
        }
    };
    let mut mix = [[1.0, 0.0], [0.0, 1.0]];
    for assignment in value.split_whitespace() {
        let (target, sum) = assignment.split_once('=')?;
        let target = channel(target)?;
        let mut row = [0.0; 2];
        for term in sum.split('+') {
            match term.split_once('*') {
                Some((amount, source)) => row[channel(source)?] += factor(amount)?,
                None => match channel(term) {
                    Some(source) => row[source] += 1.0,
                    // A constant: only silence is a mix.
                    None if factor(term)? == 0.0 => {}
                    None => return None,
                },
            }
        }
        mix[target] = row;
    }
    Some(mix)
}

/// What a mix of left and right is here: nothing, a plain gain (in dB), or
/// the channel tool set to it; `None` when it has no counterpart.
enum Mix {
    Nothing,
    Gain(f64),
    Stereo(StereoSpec),
}

fn classify_mix(mix: [[f64; 2]; 2]) -> Option<Mix> {
    let same = |a: f64, b: f64| (a - b).abs() < 1e-6;
    let [[a, b], [c, d]] = mix;
    let db = |gain: f64| (20.0 * gain.log10()) as f32;
    let spec = StereoSpec::default();
    if same(b, 0.0) && same(c, 0.0) && a != 0.0 && d != 0.0 {
        if same(a, 1.0) && same(d, 1.0) {
            return Some(Mix::Nothing);
        }
        if same(a, d) && a > 0.0 {
            return Some(Mix::Gain(20.0 * a.log10()));
        }
        // Each side its own level, either one turned over.
        let (left, right) = (a.abs(), d.abs());
        let louder = left.max(right);
        let balance = if left >= right { (right / left - 1.0) as f32 } else { (1.0 - left / right) as f32 };
        return Some(Mix::Stereo(StereoSpec { invert_left: a < 0.0, invert_right: d < 0.0, balance, gain_db: db(louder), ..spec }));
    }
    if same(a, 0.0) && same(d, 0.0) && same(b, c) && b > 0.0 {
        return Some(Mix::Stereo(StereoSpec { swap: true, gain_db: db(b), ..spec }));
    }
    if same(a, b) && same(b, c) && same(c, d) && a > 0.0 {
        // Width 0 is the average of the two; this sum may be louder.
        return Some(Mix::Stereo(StereoSpec { width: 0.0, gain_db: db(2.0 * a), ..spec }));
    }
    if same(b, 0.0) && same(d, 0.0) && same(a, c) && a > 0.0 {
        return Some(Mix::Stereo(StereoSpec { take: linemix_engine::fx::Take::Left, gain_db: db(a), ..spec }));
    }
    if same(a, 0.0) && same(c, 0.0) && same(b, d) && b > 0.0 {
        return Some(Mix::Stereo(StereoSpec { take: linemix_engine::fx::Take::Right, gain_db: db(b), ..spec }));
    }
    None
}

/// What one device section of an Equalizer APO file holds.
#[derive(Default)]
struct Block {
    preamp_db: f64,
    bands: Vec<Band>,
    curve: Option<SpectralSpec>,
    effects: Vec<Effect>,
    /// How many effects came before the first filter.
    eq_at: Option<usize>,
    /// Delays read but not yet made an effect: consecutive ones, for one
    /// channel and then the other, make one, and add up.
    delay_ms: Option<[f64; 2]>,
    touched: bool,
    /// Plugins of this block LineMix can do itself (see `Imported::natives`).
    natives: Vec<(String, crate::plugin_settings::Known, Effect)>,
}

impl Block {
    /// Make the delays read so far an effect, before anything that is not
    /// a delay.
    fn settle_delay(&mut self) {
        if let Some([left, right]) = self.delay_ms.take() {
            let (left, right) = (left.min(MAX_DELAY_MS as f64) as f32, right.min(MAX_DELAY_MS as f64) as f32);
            self.effects.push(Effect::Delay(DelaySpec { left_ms: left, right_ms: right, linked: left == right }));
        }
    }

    fn push(&mut self, effect: Effect) {
        self.settle_delay();
        self.effects.push(effect);
        self.touched = true;
    }
}

/// What an Equalizer APO file (with what it includes) comes to.
struct Apo {
    eq: EqSpec,
    curve: Option<SpectralSpec>,
    effects: Vec<Effect>,
    eq_at: usize,
    notes: Vec<Note>,
    natives: Vec<(String, crate::plugin_settings::Known, Effect)>,
}

/// Reads an Equalizer APO file line by line, following its includes.
struct ApoReader {
    notes: Vec<Note>,
    /// One block per `Device:` section; lines before the first belong to all.
    blocks: Vec<Block>,
    /// The channels the following lines work on; `None` for a set that has
    /// no counterpart here (a centre speaker, rear speakers).
    channels: Option<Channels>,
    /// The files being read, the outermost first: includes are found next
    /// to the file that names them, and none may include itself.
    files: Vec<PathBuf>,
    /// How many files `Include:` lines have read so far.
    included: usize,
}

impl ApoReader {
    fn read(&mut self, bytes: &[u8]) {
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        for raw in bytes.split(|byte| *byte == b'\n') {
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            // Each line is UTF-8 or, failing that, the legacy code page.
            let line = match std::str::from_utf8(raw) {
                Ok(text) => text.to_owned(),
                Err(_) => ansi(raw),
            };
            let Some((key, value)) = line.split_once(':') else { continue };
            self.line(key.trim(), value, &line);
        }
    }

    fn block(&mut self) -> &mut Block {
        self.blocks.last_mut().expect("there is always a block")
    }

    /// Where a file named in this one is: next to it, unless the name says
    /// where.
    fn beside(&self, name: &str) -> PathBuf {
        let name = name.trim().trim_matches('"');
        let path = PathBuf::from(name);
        match self.files.last().and_then(|file| file.parent()) {
            Some(folder) if path.is_relative() => folder.join(path),
            _ => path,
        }
    }

    fn line(&mut self, key: &str, value: &str, line: &str) {
        match key {
            "Device" => {
                self.block().settle_delay();
                self.blocks.push(Block::default());
                self.channels = Some(Channels::Both);
            }
            "Channel" => {
                let words: Vec<String> = value.split_whitespace().map(str::to_uppercase).collect();
                let has = |name: &str| words.iter().any(|word| word == name);
                let left = has("L") || has("1");
                let right = has("R") || has("2");
                self.channels = if has("ALL") || (left && right && words.len() == 2) {
                    Some(Channels::Both)
                } else if left && words.len() == 1 {
                    Some(Channels::Left)
                } else if right && words.len() == 1 {
                    Some(Channels::Right)
                } else {
                    None
                };
                if self.channels.is_none() {
                    self.notes.push(Note::OtherChannels);
                }
            }
            "Preamp" => match self.channels {
                Some(Channels::Both) => {
                    if let Some(db) = leading_number(value.replace(',', ".").trim()) {
                        let block = self.block();
                        block.preamp_db += db;
                        block.touched = true;
                    }
                }
                // A level for one channel alone has no place in a preamp.
                _ => self.notes.push(Note::OtherChannels),
            },
            "Copy" => match apo_copy(value).and_then(classify_mix) {
                Some(Mix::Nothing) => {}
                // A gain between two filters is not the same as one before
                // them all once effects that react to level follow, but for
                // an equaliser, which is linear, it is.
                Some(Mix::Gain(db)) => {
                    let block = self.block();
                    block.preamp_db += db;
                    block.touched = true;
                }
                Some(Mix::Stereo(spec)) => self.block().push(Effect::Stereo(spec)),
                None => self.notes.push(Note::Unsupported("Copy".into())),
            },
            "Delay" => self.delay(value),
            "Convolution" => {
                if self.channels != Some(Channels::Both) {
                    self.notes.push(Note::OtherChannels);
                }
                let mut path = self.beside(value).to_string_lossy().into_owned();
                // A response anywhere but on this computer's drives is never opened.
                if !crate::share::is_local_path(&path) {
                    path.clear();
                }
                // As the file it comes from has it: its level left alone.
                self.block().push(Effect::Convolve(ConvolveSpec { path, auto_level: false, ..ConvolveSpec::default() }));
            }
            "Include" => self.include(value),
            "VSTPlugin" => self.plugin(value),
            "GraphicEQ" => {
                if let Some(curve) = graphic_eq_value(value) {
                    let block = self.block();
                    block.curve = Some(curve);
                    block.touched = true;
                }
            }
            "LoudnessCorrection" | "Stage" | "If" | "ElseIf" | "Else" | "EndIf" | "Eval" => self.notes.push(Note::Unsupported(key.to_owned())),
            _ if key.starts_with("Filter") => self.filter(value, line),
            _ => {}
        }
    }

    fn filter(&mut self, value: &str, line: &str) {
        let Some(channels) = self.channels else { return };
        let bands = if value.trim_start().starts_with("ON IIR") {
            match apo_iir(value) {
                Ok(bands) => bands,
                Err(note) => {
                    self.notes.push(note);
                    return;
                }
            }
        } else {
            match apo_filter(value) {
                Ok(Some(band)) => vec![band],
                Ok(None) => return,
                Err(()) => {
                    self.notes.push(Note::Unreadable(line.trim().to_owned()));
                    return;
                }
            }
        };
        let block = self.block();
        block.settle_delay();
        if block.eq_at.is_none() {
            block.eq_at = Some(block.effects.len());
        }
        block.bands.extend(bands.into_iter().map(|band| Band { channels, ..band }));
        block.touched = true;
    }

    /// `Delay: 20 ms` or `Delay: 960 samples`, on the channels in force.
    fn delay(&mut self, value: &str) {
        let words: Vec<&str> = value.split_whitespace().collect();
        let Some(amount) = words.first().and_then(|word| leading_number(&word.replace(',', "."))) else {
            self.notes.push(Note::Unreadable(format!("Delay:{value}")));
            return;
        };
        let samples = words.get(1).is_some_and(|unit| unit.eq_ignore_ascii_case("samples")) || words.first().is_some_and(|word| word.ends_with("samples"));
        let ms = if samples { amount / ASSUMED_RATE * 1000.0 } else { amount }.max(0.0);
        let sides = match self.channels {
            Some(Channels::Both) => [true, true],
            Some(Channels::Left) => [true, false],
            Some(Channels::Right) => [false, true],
            _ => {
                self.notes.push(Note::OtherChannels);
                return;
            }
        };
        let block = self.block();
        let delay = block.delay_ms.get_or_insert([0.0, 0.0]);
        for (time, on) in delay.iter_mut().zip(sides) {
            if on {
                *time += ms;
            }
        }
        block.touched = true;
    }

    /// `VSTPlugin: Library "path" ChunkData "..."`: a plugin slot, with the
    /// settings carried over where they are the plugin's own chunk.
    fn plugin(&mut self, value: &str) {
        let library = value.split('"').nth(1).unwrap_or(value.trim());
        let path = self.beside(&library.replace("\\\\", "\\"));
        let name = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let file = path.file_name().map(|file| file.to_string_lossy().into_owned()).unwrap_or_default();
        let mut quoted = value.split('"').skip(2);
        let chunk = std::iter::from_fn(|| {
            let key = quoted.next()?;
            let text = quoted.next()?;
            Some((key.trim().to_owned(), text.to_owned()))
        })
        .find(|(key, _)| key.eq_ignore_ascii_case("ChunkData"))
        .map(|(_, text)| text);
        let is_vst2 = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
        // One LineMix can do with its own effects is noted, with them.
        let known = crate::plugin_settings::Known::of(&file);
        let native = known.and_then(|known| crate::plugin_settings::native(known, value).map(|effect| (known, effect)));
        let state = match chunk.as_deref().filter(|_| is_vst2).and_then(plugin::state_from_vst2_chunk) {
            Some(state) => state,
            None => {
                self.notes.push(Note::PluginState(file));
                String::new()
            }
        };
        // Named by a file, not picked by the user: not run until allowed.
        let spec = PluginSpec { instance: 0, path: path.to_string_lossy().into_owned(), name, state, blocked: true, at_48k: false };
        if let Some((known, effect)) = native {
            let spec_path = spec.path.clone();
            self.block().natives.push((spec_path, known, effect));
        }
        self.block().push(Effect::Plugin(spec));
    }

    fn include(&mut self, value: &str) {
        let shown = value.trim().to_owned();
        if self.files.is_empty() {
            // Read from memory: there is no folder to look in.
            self.notes.push(Note::Include(shown));
            return;
        }
        let path = self.beside(value);
        // Only a file on this computer's drives, of a sensible size, and only
        // so many in all: a file from somebody else must not make Windows
        // log on to a server, nor read for ever.
        let local = crate::share::is_local_path(&path.to_string_lossy());
        let small = local && std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_SETTINGS_FILE);
        if self.included >= MAX_INCLUDED_FILES {
            self.notes.push(Note::IncludeLoop(shown));
            return;
        }
        let Some(bytes) = small.then(|| std::fs::read(&path).ok()).flatten() else {
            self.notes.push(Note::IncludeMissing(shown));
            return;
        };
        self.included += 1;
        // The same file however it is named: compared in canonical form.
        let real = std::fs::canonicalize(&path).ok();
        let looping = self.files.iter().any(|file| std::fs::canonicalize(file).ok() == real && real.is_some());
        if looping || self.files.len() > MAX_INCLUDE_DEPTH {
            self.notes.push(Note::IncludeLoop(shown));
            return;
        }
        self.files.push(plain_canonical(&path));
        self.read(&bytes);
        self.files.pop();
    }

    fn finish(mut self) -> Apo {
        self.block().settle_delay();
        let mut with_settings = self.blocks.into_iter().filter(|block| block.touched);
        let chosen = with_settings.next().unwrap_or_default();
        if with_settings.next().is_some() {
            self.notes.push(Note::OtherDevices);
        }
        let eq_at = chosen.eq_at.unwrap_or(chosen.effects.len());
        let eq = finish(chosen.preamp_db, chosen.bands, &mut self.notes);
        Apo { eq, curve: chosen.curve, effects: chosen.effects, eq_at, notes: self.notes, natives: chosen.natives }
    }
}

/// Read an Equalizer APO file's text; `file` is where it is, for the files
/// it names (`None` when there is no such place).
fn read_apo(bytes: &[u8], file: Option<&Path>) -> Apo {
    let files = file.map(|file| vec![plain_canonical(file)]).unwrap_or_default();
    let mut reader = ApoReader { notes: Vec::new(), blocks: vec![Block::default()], channels: Some(Channels::Both), files, included: 0 };
    reader.read(bytes);
    reader.finish()
}

/// The full path of `file`, in the plain form (`C:\...`) rather than the one
/// Windows gives a canonical path (`\\?\C:\...`): the files a settings file
/// names are found next to it, and only plain local paths are opened.
fn plain_canonical(file: &Path) -> PathBuf {
    match std::fs::canonicalize(file) {
        Ok(real) => match real.to_string_lossy().strip_prefix(r"\\?\") {
            Some(plain) if crate::share::is_local_path(plain) => PathBuf::from(plain),
            _ => real,
        },
        Err(_) => file.to_path_buf(),
    }
}

#[cfg(test)]
fn equalizer_apo(bytes: &[u8]) -> (EqSpec, Vec<Note>) {
    let apo = read_apo(bytes, None);
    (apo.eq, apo.notes)
}

// --------------------------------------------------------------- Peace ----

/// Keys of the `[General]` section that describe the preset itself or the
/// first speaker; any other key there is an effect.
const PEACE_PLAIN_KEYS: &[&str] = &[
    "id",
    "description",
    "web page",
    "configuration icon",
    "device",
    "device guid",
    "preamp",
    "delay",
    "delay unit",
    "graphiceq",
    "off",
];

fn peace(text: &str) -> (EqSpec, Vec<Note>) {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            current = name.trim().to_lowercase();
            sections.entry(current.clone()).or_default();
        } else if let Some((key, value)) = line.split_once('=') {
            sections.entry(current.clone()).or_default().insert(key.trim().to_lowercase(), value.trim().to_owned());
        }
    }
    let empty = HashMap::new();
    let section = |name: &str| sections.get(name).unwrap_or(&empty);
    let number = |name: &str, key: &str| -> Option<f64> { section(name).get(key)?.replace(',', ".").parse().ok() };
    let general = section("general");
    let mut notes = Vec::new();

    // What this import leaves behind.
    let is_plain = |key: &str| {
        PEACE_PLAIN_KEYS.iter().any(|plain| key.strip_prefix(plain).is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit())))
    };
    let has_effects = general.keys().any(|key| !is_plain(key))
        || ["surround", "upmix", "midside", "commands"].iter().any(|name| !section(name).is_empty());
    if has_effects {
        notes.push(Note::Effects);
    }
    // Peace lists the standard speakers in every preset; they only count
    // if one of them is actually set to do something.
    let nonzero = |value: &String| value.replace(',', ".").parse::<f64>().is_ok_and(|number| number != 0.0);
    let other_speakers = sections.iter().any(|(name, keys)| {
        name.strip_prefix("gains").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
            && keys.values().any(nonzero)
    }) || general.iter().any(|(key, value)| {
        key.strip_prefix("preamp").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
            && nonzero(value)
    });
    let targets = section("speakers").get("speakertargets0").map(|targets| targets.to_uppercase());
    let partial_target = targets.is_some_and(|targets| {
        let words: Vec<&str> = targets.split_whitespace().collect();
        !(words.contains(&"ALL") || (words.contains(&"L") && words.contains(&"R")))
    });
    if other_speakers || partial_target {
        notes.push(Note::OtherChannels);
    }
    if number("general", "graphiceq") == Some(1.0) {
        notes.push(Note::Unsupported("GraphicEQ".into()));
    }
    if number("general", "delay").is_some_and(|delay| delay != 0.0) {
        notes.push(Note::Unsupported("Delay".into()));
    }

    let mut bands = Vec::new();
    // A speaker that is switched off writes nothing at all.
    let off = number("general", "off") == Some(1.0);
    for index in 1..=31 {
        if off {
            break;
        }
        let Some(freq) = number("frequencies", &format!("frequency{index}")).filter(|freq| *freq > 0.0) else { continue };
        if number("disabled", &format!("disabled{index}")).is_some_and(|flag| flag != 0.0) {
            continue;
        }
        let gain = number("gains", &format!("gain{index}")).unwrap_or(0.0);
        let quality = number("qualities", &format!("quality{index}")).unwrap_or(1.41);
        let code = number("filters", &format!("filter{index}")).unwrap_or(0.0) as i64;
        let plain = |kind: &'static str, q: Option<f64>, slope: Option<f64>| Described { kind, freq, gain, q, slope, bandwidth: None };
        let described = match code {
            0 => plain("PK", Some(quality), None),
            1 => plain("LPQ", Some(quality), None),
            2 => plain("HPQ", Some(quality), None),
            3 => plain("BP", Some(quality), None),
            4 => plain("LS", None, None),
            5 => plain("HS", None, None),
            6 => plain("NO", Some(quality), None),
            7 => plain("AP", Some(quality), None),
            8 => plain("LSC", None, Some(quality)),
            9 => plain("HSC", None, Some(quality)),
            14 => plain("LSC", Some(quality), None),
            15 => plain("HSC", Some(quality), None),
            16 => plain("LS", Some(quality), None),
            17 => plain("HS", Some(quality), None),
            10..=13 => {
                // Steep cuts; the "quality" is the order.
                let order = quality.round().clamp(1.0, 16.0) as usize;
                let kind = if code % 2 == 0 { BandKind::LowPass } else { BandKind::HighPass };
                bands.extend(steep_cut(kind, freq, order, code >= 12));
                continue;
            }
            _ => {
                notes.push(Note::Unreadable(format!("Filter{index}={code}")));
                continue;
            }
        };
        // Bands that boost or cut by nothing are not written by Peace.
        let has_gain = matches!(described.kind, "PK" | "LS" | "LSC" | "HS" | "HSC");
        if has_gain && gain == 0.0 {
            continue;
        }
        match band(described) {
            Some(band) => bands.push(band),
            None => notes.push(Note::Unreadable(format!("Filter{index}={code}"))),
        }
    }
    let preamp = if off { 0.0 } else { number("general", "preamp").unwrap_or(0.0) };
    (finish(preamp, bands, &mut notes), notes)
}

// --------------------------------------------------------- file dialog ----

/// Ask the user for a file. The dialog runs on its own thread so that
/// nothing else waits for it; the answer arrives on the returned channel
/// (`None` if the dialog was cancelled).
pub fn pick_file(owner: isize, wanted: FileKind) -> Receiver<Option<PathBuf>> {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("linemix-dialog".into()).spawn(move || {
        let _ = sender.send(unsafe { run_dialog(owner, wanted) });
    });
    if let Err(error) = spawned {
        log::error!("could not open the file dialog: {error}");
    }
    receiver
}

/// What the file dialog is asked to show.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// Peace presets and Equalizer APO files.
    Equaliser,
    /// VST2 and VST3 plugins.
    Plugin,
    /// Impulse responses.
    Impulse,
    /// JS effects: text files, usually without an extension.
    Script,
    /// Settings in a file (`share`).
    Package,
    /// Sounds for a soundboard.
    Sound,
}

/// Ask the user for files (several at once with `many`). Like `pick_file`;
/// the answer is empty if the dialog was cancelled.
pub fn pick_files(owner: isize, wanted: FileKind, many: bool) -> Receiver<Vec<PathBuf>> {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("linemix-dialog".into()).spawn(move || {
        let _ = sender.send(unsafe { run_dialog_many(owner, wanted, many) });
    });
    if let Err(error) = spawned {
        log::error!("could not open the file dialog: {error}");
    }
    receiver
}

/// Ask the user where to save a package, offering `name`. Like `pick_file`.
pub fn pick_save(owner: isize, name: String) -> Receiver<Option<PathBuf>> {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("linemix-dialog".into()).spawn(move || {
        let _ = sender.send(unsafe { run_save_dialog(owner, &name) });
    });
    if let Err(error) = spawned {
        log::error!("could not open the file dialog: {error}");
    }
    receiver
}

unsafe fn run_save_dialog(owner: isize, name: &str) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileSaveDialog, IFileSaveDialog, SIGDN_FILESYSPATH};
    use windows::core::{PCWSTR, w};

    unsafe {
        let initialised = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| -> windows::core::Result<PathBuf> {
            let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("OXO LineMix (*.linemix)"), pszSpec: w!("*.linemix") }])?;
            dialog.SetDefaultExtension(w!("linemix"))?;
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            dialog.SetFileName(PCWSTR(wide.as_ptr()))?;
            let options = dialog.GetOptions()?;
            dialog.SetOptions(options | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)?;
            let owner = (owner != 0).then_some(HWND(owner as *mut _));
            dialog.Show(owner)?;
            let item = dialog.GetResult()?;
            let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(String::from_utf16_lossy(raw.as_wide()));
            CoTaskMemFree(Some(raw.as_ptr() as *const _));
            Ok(path)
        })();
        if initialised {
            CoUninitialize();
        }
        picked.ok()
    }
}

unsafe fn run_dialog(owner: isize, wanted: FileKind) -> Option<PathBuf> {
    unsafe { run_dialog_many(owner, wanted, false) }.into_iter().next()
}

unsafe fn run_dialog_many(owner: isize, wanted: FileKind, many: bool) -> Vec<PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::w;

    unsafe {
        let initialised = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| -> windows::core::Result<Vec<PathBuf>> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let first = match wanted {
                FileKind::Equaliser => COMDLG_FILTERSPEC { pszName: w!("Peace, Equalizer APO"), pszSpec: w!("*.peace;*.txt") },
                FileKind::Plugin => COMDLG_FILTERSPEC { pszName: w!("VST2, VST3 (*.dll, *.vst3)"), pszSpec: w!("*.dll;*.vst3") },
                FileKind::Impulse => COMDLG_FILTERSPEC { pszName: w!("WAV (*.wav)"), pszSpec: w!("*.wav") },
                FileKind::Script => COMDLG_FILTERSPEC { pszName: w!("JS (*.*)"), pszSpec: w!("*.*") },
                // Also the program's own settings file, copied by hand.
                FileKind::Package => COMDLG_FILTERSPEC { pszName: w!("OXO LineMix (*.linemix)"), pszSpec: w!("*.linemix;config*.json") },
                FileKind::Sound => COMDLG_FILTERSPEC {
                    pszName: w!("Звуки, sounds (mp3, wav, m4a, flac, ogg, wma, aac, opus)"),
                    pszSpec: w!("*.mp3;*.wav;*.m4a;*.flac;*.ogg;*.oga;*.wma;*.aac;*.opus;*.mp4;*.webm;*.aif;*.aiff"),
                },
            };
            let filters = [first, COMDLG_FILTERSPEC { pszName: w!("*.*"), pszSpec: w!("*.*") }];
            dialog.SetFileTypes(&filters)?;
            let options = dialog.GetOptions()?;
            let multi = if many { FOS_ALLOWMULTISELECT } else { Default::default() };
            dialog.SetOptions(options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | multi)?;
            let owner = (owner != 0).then_some(HWND(owner as *mut _));
            dialog.Show(owner)?;
            let items = dialog.GetResults()?;
            let mut paths = Vec::new();
            for index in 0..items.GetCount()? {
                let item = items.GetItemAt(index)?;
                let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
                paths.push(PathBuf::from(String::from_utf16_lossy(raw.as_wide())));
                CoTaskMemFree(Some(raw.as_ptr() as *const _));
            }
            Ok(paths)
        })();
        if initialised {
            CoUninitialize();
        }
        picked.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apo(text: &str) -> (EqSpec, Vec<Note>) {
        equalizer_apo(text.as_bytes())
    }

    fn close(a: f32, b: f64) -> bool {
        (a as f64 - b).abs() <= b.abs() * 1e-3 + 1e-4
    }

    #[test]
    fn a_peace_generated_file_reads_as_written() {
        let (eq, notes) = apo(concat!(
            "\r\nDevice: all\r\nChannel: all\r\nPreamp: -12.7 dB\r\n",
            "Filter 1: ON HS Fc 10 Hz Gain 20 dB\r\n",
            "Filter 2: ON PK Fc 21 Hz Gain -15.7 dB Q 1.41\r\n",
            "Filter 5: ON LSC Fc 166 Hz Gain 25 dB Q 0.4\r\n",
            "Filter 8: ON PK Fc 1000 Hz Gain 3 dB Q 1.41\r\n",
        ));
        assert!(notes.is_empty(), "{notes:?}");
        assert!(eq.enabled);
        assert!(close(eq.preamp_db, -12.7));
        assert_eq!(eq.bands.len(), 4);
        // A shelf without Q: default slope, frequency in the middle.
        assert_eq!(eq.bands[0].kind, BandKind::HighShelf);
        assert!(close(eq.bands[0].freq, 10.0) && close(eq.bands[0].gain_db, 20.0));
        assert!(close(eq.bands[0].q, shelf_q(0.9, 20.0)));
        assert_eq!(eq.bands[1].kind, BandKind::Peak);
        assert!(close(eq.bands[1].q, 1.41) && close(eq.bands[1].gain_db, -15.7));
        // LSC with a Q: used as it is.
        assert_eq!(eq.bands[2].kind, BandKind::LowShelf);
        assert!(close(eq.bands[2].freq, 166.0) && close(eq.bands[2].q, 0.4));
    }

    #[test]
    fn shelves_follow_every_way_of_writing_them() {
        let one = |line: &str| apo(&format!("Filter: {line}\n")).0.bands[0];
        // The centre-frequency forms keep the frequency.
        assert!(close(one("ON LSC 12 dB Fc 300 Hz Gain 6 dB").freq, 300.0));
        assert!(close(one("ON LSC 12 dB Fc 300 Hz Gain 6 dB").q, std::f64::consts::FRAC_1_SQRT_2));
        // 10.8 dB per octave is the default slope.
        assert!(close(one("ON LSC 10.8 dB Fc 300 Hz Gain 6 dB").q, one("ON LS Fc 300 Hz Gain 6 dB").q as f64));
        // A corner frequency moves towards the middle of the shelf: up for
        // a low shelf, down for a high one. 12 dB at 12 dB/oct is half an
        // octave of slope either side.
        let low = one("ON LS 12dB Fc 100 Hz Gain 12 dB");
        assert!(close(low.freq, 100.0 * 10f64.powf(12.0 / 80.0)), "{}", low.freq);
        let high = one("ON HS 12 dB Fc 8000 Hz Gain -12 dB");
        assert!(close(high.freq, 8000.0 / 10f64.powf(12.0 / 80.0)), "{}", high.freq);
        // Corner form with a Q.
        let with_q = one("ON LS Fc 170 Hz Gain 2 dB Q 0.707");
        assert_eq!(with_q.kind, BandKind::LowShelf);
        assert!(with_q.freq > 170.0 && with_q.freq < 190.0, "{}", with_q.freq);
        assert!(close(with_q.q, 0.707));
    }

    #[test]
    fn every_filter_type_and_number_format_is_understood() {
        let (eq, notes) = apo(concat!(
            "Filter 1: ON PK Fc 1,5 Hz Gain +2,5 dB Q 2\n",
            "Filter 2: ON PEQ Fc 1.000 Hz Gain -3 dB BW Oct 1\n",
            "Filter 3: ON HPQ Fc 55 Hz Q 0.707\n",
            "Filter 4: ON LP Fc 16000 Hz\n",
            "Filter 5: ON NO Fc 50 Hz\n",
            "Filter 6: ON BP Fc 1000 Hz Q 4\n",
            "Filter 7: ON AP Fc 900 Hz Q 0.9\n",
            "Filter 8: OFF PK Fc 100 Hz Gain 9 dB Q 1\n",
            "Filter 9: ON None\n",
            "# Filter 10: ON PK Fc 100 Hz Gain 9 dB Q 1\n",
        ));
        assert!(notes.is_empty(), "{notes:?}");
        let kinds: Vec<BandKind> = eq.bands.iter().map(|band| band.kind).collect();
        assert_eq!(
            kinds,
            [
                BandKind::Peak,
                BandKind::Peak,
                BandKind::HighPass,
                BandKind::LowPass,
                BandKind::Notch,
                BandKind::BandPass,
                BandKind::AllPass
            ]
        );
        assert!(close(eq.bands[0].freq, 1.5) && close(eq.bands[0].gain_db, 2.5));
        // "1.000" is a thousand; one octave is a Q of 1.414.
        assert!(close(eq.bands[1].freq, 1000.0) && close(eq.bands[1].q, std::f64::consts::SQRT_2));
        assert!(close(eq.bands[3].q, std::f64::consts::FRAC_1_SQRT_2));
        assert!(close(eq.bands[4].q, 30.0));
    }

    #[test]
    fn what_is_not_an_equaliser_is_reported_not_dropped() {
        let (eq, notes) = apo(concat!(
            "Device: {aaa}; {bbb}\n",
            "# Nothing for these devices.\n",
            "Device: {mic}\n",
            "Copy: L=1.156387445497*L R=1.156387445497*R\n",
            "Filter 1: ON LS Fc 160 Hz Gain +2.0000 dB Q 0.707\n",
            "Filter 2: ON PK Fc 420 Hz Gain -3.5000 dB Q 0.900\n",
            "Channel: C\n",
            "Filter 3: ON PK Fc 1000 Hz Gain 9 dB Q 1\n",
            "Channel: all\n",
            "Stage: post-mix\n",
            "Device: all\n",
            "Include: other.txt\n",
            "Preamp: -3 dB\n",
            "GraphicEQ: 20 0; 100 3\n",
            "Filter 9: ON PK Fc 100 Hz\n",
        ));
        // The first device section that has settings is the one imported.
        assert_eq!(eq.bands.len(), 2);
        assert!(close(eq.preamp_db, 20.0 * 1.156387445497f64.log10()));
        // A centre speaker's filter has no place on a stereo line.
        assert!(notes.contains(&Note::OtherChannels));
        assert!(notes.contains(&Note::OtherDevices));
        assert!(notes.contains(&Note::Unsupported("Stage".into())));
        // Read from memory, an include has no folder to be found in.
        assert!(notes.contains(&Note::Include("other.txt".into())));
        assert!(!notes.contains(&Note::Unsupported("GraphicEQ".into())));
        assert!(notes.iter().any(|note| matches!(note, Note::Unreadable(line) if line.contains("Filter 9"))));
    }

    fn apo_all(text: &str) -> Apo {
        read_apo(text.as_bytes(), None)
    }

    #[test]
    fn filters_for_one_channel_stay_on_that_channel() {
        let apo = apo_all(concat!(
            "Preamp: -2 dB\n",
            "Filter 1: ON PK Fc 100 Hz Gain 3 dB Q 1\n",
            "Channel: L\n",
            "Filter 2: ON PK Fc 1000 Hz Gain 9 dB Q 1\n",
            "Preamp: -6 dB\n",
            "Channel: 2\n",
            "Filter 3: ON HP Fc 80 Hz\n",
            "Channel: R L\n",
            "Filter 4: ON PK Fc 3000 Hz Gain -2 dB Q 2\n",
        ));
        let sides: Vec<Channels> = apo.eq.bands.iter().map(|band| band.channels).collect();
        assert_eq!(sides, [Channels::Both, Channels::Left, Channels::Right, Channels::Both]);
        // A preamp of one channel alone is not a preamp: left out, and said so.
        assert!(close(apo.eq.preamp_db, -2.0));
        assert!(apo.notes.contains(&Note::OtherChannels));
    }

    #[test]
    fn known_plugins_in_a_file_can_come_in_as_linemix_effects() {
        let text = concat!(
            r#"VSTPlugin: Library "C:\VST\rnnoise_stereo.dll" ChunkData "AQID""#,
            "\n",
            r#"VSTPlugin: Library "C:\VST\reacomp-standalone.dll" Attack 0.03 Thresh 0.100351 Release 0.02 Ratio 0.020202 Knee 0.166667"#,
            "\n",
            r#"VSTPlugin: Library "C:\VST\other.dll" ChunkData "AQID""#,
            "\n",
        );
        let apo = read_apo(text.as_bytes(), None);
        let mut imported = Imported { name: String::new(), eq: apo.eq, curve: apo.curve, effects: apo.effects, eq_at: apo.eq_at, notes: apo.notes, natives: apo.natives };
        assert_eq!(imported.natives.len(), 2);
        assert!(imported.effects.iter().all(|effect| matches!(effect, Effect::Plugin(_))));
        // ReaComp's settings are named, not a chunk: as a plugin they are lost.
        assert!(imported.notes.contains(&Note::PluginState("reacomp-standalone.dll".into())));
        imported.use_natives();
        assert!(matches!(imported.effects[0], Effect::Denoise(_)));
        let Effect::Compressor(spec) = &imported.effects[1] else { panic!() };
        assert!((spec.ratio - 3.0).abs() < 0.01);
        // The one LineMix does not know stays a plugin.
        assert!(matches!(imported.effects[2], Effect::Plugin(_)));
        assert!(!imported.notes.contains(&Note::PluginState("reacomp-standalone.dll".into())));
    }

    #[test]
    fn delays_mixes_convolution_and_plugins_become_effects_in_order() {
        let apo = apo_all(concat!(
            "VSTPlugin: Library \"C:\\VST\\gate.dll\" ChunkData \"AQID\"\n",
            "Delay: 120 ms\n",
            "Channel: R\n",
            "Delay: 480 samples\n",
            "Channel: all\n",
            "Filter: ON PK Fc 1000 Hz Gain 3 dB Q 1\n",
            "Copy: L=R R=L\n",
            "Copy: L=0.5*L+0.5*R R=0.5*L+0.5*R\n",
            "Copy: R=L\n",
            "Copy: L=L R=0.5*R\n",
            "Copy: L=R+-6dB*C\n",
            "Convolution: C:\\rooms\\hall.wav\n",
            "VSTPlugin: Library \"C:\\VST\\comp.vst3\" ChunkData \"AQID\"\n",
        ));
        let kinds: Vec<&str> = apo
            .effects
            .iter()
            .map(|effect| match effect {
                Effect::Plugin(_) => "plugin",
                Effect::Delay(_) => "delay",
                Effect::Stereo(_) => "stereo",
                Effect::Convolve(_) => "convolve",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["plugin", "delay", "stereo", "stereo", "stereo", "stereo", "convolve", "plugin"]);
        // The equaliser goes where its first filter was: after the delay.
        assert_eq!(apo.eq_at, 2);
        // A VST2 plugin's chunk is carried over as its state; a VST3 one's
        // cannot be, and that is said.
        let Effect::Plugin(gate) = &apo.effects[0] else { unreachable!() };
        assert!(gate.path.ends_with("gate.dll") && gate.name == "gate" && !gate.state.is_empty());
        assert_eq!(gate.state, plugin::state_from_vst2_chunk("AQID").unwrap());
        let Effect::Plugin(comp) = &apo.effects[7] else { unreachable!() };
        assert!(comp.state.is_empty());
        assert!(apo.notes.contains(&Note::PluginState("comp.vst3".into())));
        // Both channels 120 ms, the right 10 ms more (480 samples at 48 kHz).
        let Effect::Delay(delay) = apo.effects[1] else { unreachable!() };
        assert_eq!((delay.left_ms, delay.right_ms, delay.linked), (120.0, 130.0, false));
        // Swap, mono, the left on both sides, a quieter right.
        let stereo: Vec<StereoSpec> = apo.effects[2..6].iter().map(|effect| match effect { Effect::Stereo(spec) => *spec, _ => unreachable!() }).collect();
        assert!(stereo[0].swap && stereo[0].gain_db.abs() < 1e-4);
        assert!(stereo[1].width == 0.0 && stereo[1].gain_db.abs() < 1e-4);
        assert_eq!(stereo[2].take, linemix_engine::fx::Take::Left);
        assert!((stereo[3].balance + 0.5).abs() < 1e-6 && stereo[3].gain_db.abs() < 1e-4);
        // A mix with a centre channel has no counterpart.
        assert!(apo.notes.contains(&Note::Unsupported("Copy".into())));
        let Effect::Convolve(convolve) = &apo.effects[6] else { unreachable!() };
        assert_eq!(convolve.path, "C:\\rooms\\hall.wav");
    }

    #[test]
    fn designed_cuts_become_steep_bands() {
        let apo = apo_all(concat!(
            "Filter 1: ON IIR HP Butterworth Order 4 Fc 80 Hz\n",
            "Filter 2: ON IIR LP LinkwitzRiley Order 8 Fc 12000 Hz\n",
            "Filter 3: ON IIR LP LR4 Fc 5000 Hz\n",
            "Filter 4: ON IIR HP Bessel Order 2 Fc 50 Hz\n",
            "Filter 5: ON IIR Order 2 Coefficients 0.0380602 0.0761205 0.0380602 1.2706 -1.84776 0.729402\n",
            "Filter 6: ON IIR HP Butterworth Order 3 Fc 40 Hz\n",
        ));
        let bands = &apo.eq.bands;
        assert_eq!((bands[0].kind, bands[0].slope_db, bands[0].character), (BandKind::HighPass, 24, PassCharacter::Butterworth));
        assert!(close(bands[0].freq, 80.0));
        assert_eq!((bands[1].kind, bands[1].slope_db, bands[1].character), (BandKind::LowPass, 48, PassCharacter::LinkwitzRiley));
        assert_eq!((bands[2].slope_db, bands[2].character), (24, PassCharacter::LinkwitzRiley));
        // An odd order is a row of plain bands: a first-order part and one pair.
        assert_eq!(bands.len(), 5);
        assert!(apo.notes.contains(&Note::IirDesign("IIR bessel".into())));
        assert!(apo.notes.contains(&Note::Unsupported("IIR".into())));
    }

    #[test]
    fn a_hostile_settings_file_opens_nothing_off_this_computer_and_reads_only_so_much() {
        let dir = std::env::temp_dir().join(format!("linemix-import-hostile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "Include: \\\\server\\share\\x.txt\nConvolution: \\\\server\\share\\ir.wav\nInclude: b.txt\n").unwrap();
        // Each file names the next many times over: without a budget, a
        // few levels of this would take for ever.
        let many = |next: &str| format!("Filter: ON PK Fc 100 Hz Gain 1 dB Q 1\n{}", format!("Include: {next}\n").repeat(40));
        std::fs::write(dir.join("b.txt"), many("c.txt")).unwrap();
        std::fs::write(dir.join("c.txt"), many("d.txt")).unwrap();
        std::fs::write(dir.join("d.txt"), "Filter: ON PK Fc 200 Hz Gain 1 dB Q 1\n").unwrap();
        let imported = read(&dir.join("a.txt")).unwrap();
        assert!(imported.notes.contains(&Note::IncludeMissing(r"\\server\share\x.txt".into())));
        let Effect::Convolve(convolve) = &imported.effects[0] else { panic!("{:?}", imported.effects) };
        assert!(convolve.path.is_empty());
        assert!(imported.notes.iter().any(|note| matches!(note, Note::IncludeLoop(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn included_files_are_followed_next_to_the_one_that_names_them() {
        let dir = std::env::temp_dir().join(format!("linemix-import-{}", std::process::id()));
        let nested = dir.join("more");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(dir.join("config.txt"), "Preamp: -3 dB\nInclude: more\\headphones.txt\nInclude: missing.txt\nInclude: config.txt\n").unwrap();
        // Relative to its own folder, and back up again: the loop is caught.
        std::fs::write(nested.join("headphones.txt"), "Filter: ON PK Fc 100 Hz Gain 2 dB Q 1\nConvolution: ir.wav\nInclude: ..\\config.txt\n").unwrap();
        let imported = read(&dir.join("config.txt")).unwrap();
        assert!(close(imported.eq.preamp_db, -3.0));
        assert_eq!(imported.eq.bands.len(), 1);
        let Effect::Convolve(convolve) = &imported.effects[0] else { panic!("{:?}", imported.effects) };
        assert_eq!(std::path::Path::new(&convolve.path).file_name().unwrap(), "ir.wav");
        assert!(std::path::Path::new(&convolve.path).parent().unwrap().ends_with("more"));
        assert!(imported.notes.contains(&Note::IncludeMissing("missing.txt".into())));
        assert!(imported.notes.contains(&Note::IncludeLoop("config.txt".into())));
        assert!(imported.notes.contains(&Note::IncludeLoop("..\\config.txt".into())));
        // A file that includes the next, deeper than allowed, stops there.
        for depth in 0..12 {
            std::fs::write(dir.join(format!("deep{depth}.txt")), format!("Filter: ON PK Fc {} Hz Gain 1 dB Q 1\nInclude: deep{}.txt\n", 100 + depth, depth + 1)).unwrap();
        }
        let deep = read(&dir.join("deep0.txt")).unwrap();
        assert_eq!(deep.eq.bands.len(), MAX_INCLUDE_DEPTH + 1);
        assert!(deep.notes.iter().any(|note| matches!(note, Note::IncludeLoop(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_graphic_equaliser_becomes_a_curve() {
        let curve = graphic_eq("Preamp: -3 dB\nGraphicEQ: 1000 -2,5; 25 0; 16000 4; nonsense; 400\n").unwrap();
        assert!(curve.eq.on && curve.working().count() == 1);
        let points: Vec<(f32, f32)> = curve.eq.points.iter().map(|point| (point.hz, point.db)).collect();
        assert_eq!(points, [(25.0, 0.0), (1000.0, -2.5), (16000.0, 4.0)]);
        assert!(graphic_eq("Filter: ON PK Fc 100 Hz Gain 3 dB Q 1\n").is_none());
        // A long list is thinned to what a curve can hold, keeping both ends.
        let long: String = (0..500).map(|n| format!("{} {}; ", 20 + n * 40, n % 7)).collect();
        let curve = graphic_eq(&format!("GraphicEQ: {long}")).unwrap();
        assert_eq!(curve.eq.points.len(), MAX_CURVE_POINTS);
        assert_eq!(curve.eq.points[0].hz, 20.0);
        assert_eq!(curve.eq.points[MAX_CURVE_POINTS - 1].hz, 19980.0);
    }

    #[test]
    fn a_peace_preset_reads_like_the_file_peace_would_write() {
        let preset = concat!(
            "[Frequencies]\r\nFrequency1=10\r\nFrequency2=21\r\nFrequency3=42\r\nFrequency4=83\r\nFrequency5=166\r\n",
            "Frequency8=1000\r\nFrequency10=4000\r\nFrequency11=0\r\n",
            "[Gains]\r\nGain1=20\r\nGain2=-15.7\r\nGain3=-8.9\r\nGain5=25\r\nGain8=3\r\nGain11=12\r\n",
            "[Qualities]\r\nQuality5=0.4\r\nQuality10=0.7\r\n",
            "[Filters]\r\nFilter1=5\r\nFilter5=14\r\nFilter10=15\r\n",
            "[General]\r\nPreAmp=-12.7\r\nConfiguration Icon=7\r\n",
            "[Speakers]\r\nSpeakerId0=0\r\nSpeakerTargets0=all\r\nSpeakerName0=All\r\n",
        );
        let (from_preset, notes) = peace(preset);
        assert!(notes.is_empty(), "{notes:?}");
        // Bands 4 and 10 have no gain and band 11 no frequency: not written.
        let (from_file, _) = apo(concat!(
            "Preamp: -12.7 dB\n",
            "Filter 1: ON HS Fc 10 Hz Gain 20 dB\n",
            "Filter 2: ON PK Fc 21 Hz Gain -15.7 dB Q 1.41\n",
            "Filter 3: ON PK Fc 42 Hz Gain -8.9 dB Q 1.41\n",
            "Filter 5: ON LSC Fc 166 Hz Gain 25 dB Q 0.4\n",
            "Filter 8: ON PK Fc 1000 Hz Gain 3 dB Q 1.41\n",
        ));
        assert_eq!(from_preset, from_file);
    }

    #[test]
    fn peace_slopes_orders_effects_and_code_pages() {
        // The preset is in the legacy code page, as Peace writes it.
        let mut bytes = b"[Speakers]\r\nSpeakerTargets0=all\r\nSpeakerName0=".to_vec();
        bytes.extend_from_slice(&[0xC2, 0xF1, 0xE5]);
        bytes.extend_from_slice(
            concat!(
                "\r\n[Frequencies]\r\nFrequency1=166\r\nFrequency2=80\r\nFrequency3=5000\r\n",
                "[Gains]\r\nGain1=-17.5\r\n",
                "[Qualities]\r\nQuality1=6\r\nQuality2=4\r\nQuality3=4\r\n",
                "[Filters]\r\nFilter1=8\r\nFilter2=11\r\nFilter3=12\r\n",
                "[General]\r\nPreAmp=30\r\nCrossfeed=0.7\r\n",
                "[Frequencies3]\r\nFrequency1=100\r\n[Gains3]\r\nGain1=4\r\n[Frequencies4]\r\nFrequency1=100\r\n",
            )
            .as_bytes(),
        );
        let (eq, notes) = peace(&decode(&bytes));
        assert!(notes.contains(&Note::Effects));
        assert!(notes.contains(&Note::OtherChannels));
        assert!(close(eq.preamp_db, 30.0));
        // A 6 dB/oct low shelf, a 4th-order Butterworth high-pass and a
        // 4th-order Linkwitz-Riley low-pass, each one band.
        assert_eq!(eq.bands.len(), 3);
        assert_eq!(eq.bands[0].kind, BandKind::LowShelf);
        assert!(close(eq.bands[0].q, shelf_q(0.5, -17.5)));
        assert_eq!(eq.bands[0].shelf_slope_db, 6.0);
        assert_eq!((eq.bands[1].kind, eq.bands[1].slope_db, eq.bands[1].character), (BandKind::HighPass, 24, PassCharacter::Butterworth));
        assert!(close(eq.bands[1].freq, 80.0));
        assert_eq!((eq.bands[2].kind, eq.bands[2].slope_db, eq.bands[2].character), (BandKind::LowPass, 24, PassCharacter::LinkwitzRiley));
    }

    #[test]
    fn steep_peace_cuts_sound_as_the_bands_they_used_to_be() {
        // Each order a band can take is one band now; it must sound exactly
        // like the row of plain bands it used to be brought in as.
        let flat = |bands: Vec<Band>| EqSpec { enabled: true, bands, ..EqSpec::default() };
        for linkwitz_riley in [false, true] {
            for kind in [BandKind::HighPass, BandKind::LowPass] {
                for order in [2usize, 4, 6, 8] {
                    let one = steep_cut(kind, 700.0, order, linkwitz_riley);
                    assert_eq!(one.len(), 1);
                    let old = flat(cascade(order, linkwitz_riley).into_iter().map(|q| Band::new(kind, 700.0, 0.0, q as f32)).collect());
                    let new = flat(one);
                    for rate in [44100.0f32, 48000.0, 192000.0] {
                        for step in 0..60 {
                            let freq = 20.0 * 1000f32.powf(step as f32 / 59.0);
                            let (was, is) = (old.response_db(freq, rate), new.response_db(freq, rate));
                            // Deep down the curve only the shape matters.
                            if was > -120.0 {
                                assert!((was - is).abs() < 0.01, "{kind:?} {order} LR {linkwitz_riley} at {freq} Hz, {rate}: {was} against {is}");
                            }
                        }
                    }
                }
            }
        }
        // Steeper than a band goes, it is still a row of plain bands.
        assert_eq!(steep_cut(BandKind::HighPass, 100.0, 12, true).len(), 6);
        assert_eq!(steep_cut(BandKind::HighPass, 100.0, 10, false).len(), 5);
    }

    #[test]
    fn more_bands_than_fit_are_counted() {
        let text: String = (0..40).map(|i| format!("Filter {i}: ON PK Fc {} Hz Gain 1 dB Q 1\n", 100 + i)).collect();
        let (eq, notes) = apo(&text);
        assert_eq!(eq.bands.len(), MAX_BANDS);
        assert_eq!(notes, [Note::TooManyBands(40 - MAX_BANDS)]);
    }

    /// Reads every preset in a folder of your own and prints what it found:
    /// `LINEMIX_IMPORT_DIR=<folder> cargo test -p linemix read_a_folder -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a folder of presets"]
    fn read_a_folder() {
        let Some(dir) = std::env::var_os("LINEMIX_IMPORT_DIR") else { return };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().filter_map(|entry| Some(entry.ok()?.path())).collect();
        files.sort();
        for path in files {
            let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if extension != "peace" && extension != "txt" {
                continue;
            }
            let imported = read(&path).unwrap();
            println!(
                "{:<44} {:>2} bands, preamp {:+6.1} dB, {} notes {:?}",
                imported.name,
                imported.eq.bands.len(),
                imported.eq.preamp_db,
                imported.notes.len(),
                imported.notes.iter().take(3).collect::<Vec<_>>()
            );
        }
    }
}
