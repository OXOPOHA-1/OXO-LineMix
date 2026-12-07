//! Settings of a few plugins people commonly run in Equalizer APO, read from
//! the line that names them and turned into LineMix's own effects: ReaEQ,
//! ReaComp, ReaXcomp and the RNNoise suppressor. An
//! Equalizer APO chain built of them can then sound here as it did there,
//! with no plugin at all.
//!
//! Only the stored settings are read, as Equalizer APO writes them: ReaEQ
//! and ReaXcomp as their own binary chunk (Base64), ReaComp as its named
//! parameters, each a 0-to-1 value that is scaled back to its unit here.
//! Nothing of the plugins themselves is used.

use linemix_engine::fx::Oversampling;
use linemix_engine::{Band, BandKind, CompressorSpec, DenoiseSpec, Effect, EqSpec, MultibandSpec, SplitBand};

/// Which plugin a library is, by its file's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    ReaEq,
    ReaComp,
    ReaXcomp,
    RnNoise,
}

impl Known {
    pub fn of(file: &str) -> Option<Self> {
        let name = file.to_lowercase();
        // ReaXcomp before ReaComp: the one name holds the other.
        if name.contains("reaxcomp") {
            Some(Known::ReaXcomp)
        } else if name.contains("reacomp") {
            Some(Known::ReaComp)
        } else if name.contains("reaeq") {
            Some(Known::ReaEq)
        } else if name.contains("rnnoise") {
            Some(Known::RnNoise)
        } else {
            None
        }
    }

    /// The plugin's own name, for telling the user what was recognised.
    pub fn name(self) -> &'static str {
        match self {
            Known::ReaEq => "ReaEQ",
            Known::ReaComp => "ReaComp",
            Known::ReaXcomp => "ReaXcomp",
            Known::RnNoise => "RNNoise",
        }
    }
}

/// The effect of LineMix that does what plugin `known` was set to do, from
/// the rest of its `VSTPlugin:` line (`ChunkData "..."` or named values).
/// `None` when its settings are in a form not understood here.
pub fn native(known: Known, line: &str) -> Option<Effect> {
    match known {
        Known::ReaEq => reaeq(&crate::share::from_base64(&quoted_after(line, "ChunkData")?)?),
        Known::ReaXcomp => reaxcomp(&crate::share::from_base64(&quoted_after(line, "ChunkData")?)?),
        Known::ReaComp => reacomp(&named_values(line)),
        // RNNoise's own settings (when to count a sound as a voice) have no
        // counterpart: the suppressor here takes its place as it comes.
        Known::RnNoise => Some(Effect::Denoise(DenoiseSpec::default())),
    }
}

/// The text in quotes after `key` on the line.
fn quoted_after(line: &str, key: &str) -> Option<String> {
    let mut parts = line.split('"');
    while let Some(part) = parts.next() {
        if part.trim().eq_ignore_ascii_case(key) {
            return parts.next().map(str::to_owned);
        }
    }
    None
}

/// `Name value Name value ...` after the library, a name in quotes when it
/// has a space: every name with its number.
fn named_values(line: &str) -> Vec<(String, f64)> {
    // What follows the library's quoted path.
    let rest = line.splitn(3, '"').nth(2).unwrap_or("");
    let mut words: Vec<String> = Vec::new();
    let mut quoted = false;
    let mut word = String::new();
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                if !quoted {
                    words.push(std::mem::take(&mut word));
                }
            }
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words.chunks(2).filter_map(|pair| Some((pair.first()?.to_lowercase(), pair.get(1)?.parse::<f64>().ok()?))).collect()
}

fn to_db(gain: f64) -> f32 {
    if gain > 0.0 { (20.0 * gain.log10()) as f32 } else { -120.0 }
}

/// A bandwidth in octaves as the Q of the same width.
fn octaves_to_q(octaves: f64) -> f32 {
    if octaves <= 0.0 {
        return 0.71;
    }
    let ratio = 2f64.powf(octaves);
    (ratio.sqrt() / (ratio - 1.0)) as f32
}

fn read_i32(bytes: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_f64(bytes: &[u8], at: usize) -> Option<f64> {
    let value = f64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
    value.is_finite().then_some(value)
}

/// ReaEQ's chunk: a version, the number of bands, then each band in 33
/// bytes (type, on, frequency, gain as a factor, width in octaves, a flag),
/// and after them the output gain.
fn reaeq(chunk: &[u8]) -> Option<Effect> {
    const BAND: usize = 33;
    let count = usize::try_from(read_i32(chunk, 4)?).ok().filter(|count| *count <= 64)?;
    let mut bands = Vec::with_capacity(count);
    for index in 0..count {
        let at = 8 + index * BAND;
        let kind = match read_i32(chunk, at)? {
            0 => BandKind::LowShelf,
            1 => BandKind::HighShelf,
            3 => BandKind::LowPass,
            4 => BandKind::HighPass,
            5 => BandKind::AllPass,
            6 => BandKind::Notch,
            7 => BandKind::BandPass,
            // The band and its variants.
            _ => BandKind::Peak,
        };
        let enabled = read_i32(chunk, at + 4)? != 0;
        let freq = read_f64(chunk, at + 8)? as f32;
        let gain_db = to_db(read_f64(chunk, at + 16)?).clamp(-24.0, 24.0);
        let octaves = read_f64(chunk, at + 24)?;
        let q = match kind {
            // A cut drawn as ReaEQ draws it at the top of the range: even,
            // with no bump before the corner.
            BandKind::LowPass if freq > 10_000.0 => 0.71,
            _ => octaves_to_q(octaves),
        };
        bands.push(Band { enabled, ..Band::new(kind, freq.clamp(10.0, 24_000.0), gain_db, q.clamp(0.1, 30.0)) });
    }
    let tail = 8 + count * BAND;
    let preamp_db = read_f64(chunk, tail + 8).map_or(0.0, to_db).clamp(-24.0, 24.0);
    let preamp_db = if preamp_db.abs() < 0.05 { 0.0 } else { preamp_db };
    Some(Effect::Eq(EqSpec { enabled: true, preamp_db, bands, ..EqSpec::default() }))
}

/// ReaComp's named values, each scaled back from 0..1 to its unit.
fn reacomp(values: &[(String, f64)]) -> Option<Effect> {
    let get = |name: &str| values.iter().find(|(key, _)| key == name).map(|(_, value)| *value);
    // Without a threshold and a ratio this is not a ReaComp line we know.
    let threshold = get("thresh")?;
    let ratio = get("ratio")?;
    let on = |name: &str| get(name).is_some_and(|value| value >= 0.5);
    let hipass = get("hipass").unwrap_or(0.0) * 20_000.0;
    let lowpass = get("lowpass").unwrap_or(1.0) * 20_000.0;
    let dry = get("dry").unwrap_or(0.0);
    let spec = CompressorSpec {
        threshold_db: to_db(threshold).clamp(-60.0, 0.0),
        ratio: if ratio >= 1.0 { 30.0 } else { (1.0 + 99.0 * ratio).min(30.0) as f32 },
        knee_db: (get("knee").unwrap_or(0.0) * 24.0) as f32,
        attack_ms: (get("attack").unwrap_or(0.006) * 500.0) as f32,
        release_ms: (get("release").unwrap_or(0.02) * 5000.0) as f32,
        makeup_db: to_db(get("wet").unwrap_or(1.0)).clamp(-24.0, 24.0),
        auto_makeup: on("automkup"),
        rms_ms: (get("rms size").unwrap_or(0.0) * 1000.0) as f32,
        lookahead_ms: (get("pre-comp").unwrap_or(0.0) * 250.0) as f32,
        detector_hp_hz: if hipass >= 1.0 { hipass as f32 } else { 0.0 },
        detector_lp_hz: if lowpass < 19_999.0 { lowpass as f32 } else { 0.0 },
        auto_release: on("autorel"),
        classic_attack: on("clsattk"),
        limit_output: on("limitout"),
        dry_db: if dry > 0.001 { to_db(dry) } else { CompressorSpec::DRY_OFF_DB },
        oversampling: match get("antials").unwrap_or(0.0) {
            value if value >= 0.66 => Oversampling::X4,
            value if value >= 0.33 => Oversampling::X2,
            _ => Oversampling::Off,
        },
        ..CompressorSpec::default()
    };
    Some(Effect::Compressor(spec.sanitised()))
}

/// ReaXcomp's chunk: the size of a band's record and the number of bands,
/// then each band: its upper edge, its gain and threshold as factors, its
/// ratio and knee, then attack, release and RMS time in milliseconds.
fn reaxcomp(chunk: &[u8]) -> Option<Effect> {
    let stride = usize::try_from(read_i32(chunk, 0)?).ok().filter(|size| (48..=256).contains(size))?;
    let count = usize::try_from(read_i32(chunk, 4)?).ok().filter(|count| (2..=16).contains(count))?;
    let mut bands = Vec::with_capacity(count);
    for index in 0..count {
        let at = 8 + index * stride;
        let top_hz = read_f64(chunk, at)? as f32;
        let gain = read_f64(chunk, at + 8)?;
        let threshold = read_f64(chunk, at + 16)?;
        let ratio = read_f64(chunk, at + 24)?;
        let knee = read_f64(chunk, at + 32)?;
        let attack = read_i32(chunk, at + 40)?;
        let release = read_i32(chunk, at + 44)?;
        let rms = read_i32(chunk, at + 48)?;
        bands.push(SplitBand {
            top_hz: top_hz.clamp(40.0, 20_000.0),
            enabled: true,
            threshold_db: to_db(threshold).clamp(-70.0, 0.0),
            ratio: (ratio as f32).clamp(1.0, 30.0),
            knee_db: (knee as f32).clamp(0.0, 30.0),
            attack_ms: attack as f32,
            release_ms: release as f32,
            gain_db: to_db(gain).clamp(-24.0, 24.0),
            rms_ms: rms as f32,
            ..SplitBand::default()
        });
    }
    let spec = MultibandSpec { bands, ..MultibandSpec::default() };
    Some(Effect::Multiband(spec.sanitised()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eq_chunk(bands: &[(i32, i32, f64, f64, f64)], output: f64) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(33i32.to_le_bytes());
        bytes.extend((bands.len() as i32).to_le_bytes());
        for (kind, on, freq, gain, octaves) in bands {
            bytes.extend(kind.to_le_bytes());
            bytes.extend(on.to_le_bytes());
            bytes.extend(freq.to_le_bytes());
            bytes.extend(gain.to_le_bytes());
            bytes.extend(octaves.to_le_bytes());
            bytes.push(1);
        }
        bytes.extend(1i32.to_le_bytes());
        bytes.extend(1i32.to_le_bytes());
        bytes.extend(output.to_le_bytes());
        bytes.extend(0i32.to_le_bytes());
        bytes
    }

    #[test]
    fn plugins_are_known_by_their_file() {
        assert_eq!(Known::of(r"C:\VSTPlugins\reaxcomp-standalone.dll"), Some(Known::ReaXcomp));
        assert_eq!(Known::of("reacomp-standalone.dll"), Some(Known::ReaComp));
        assert_eq!(Known::of("ReaEQ.dll"), Some(Known::ReaEq));
        assert_eq!(Known::of("rnnoise_stereo.dll"), Some(Known::RnNoise));
        assert_eq!(Known::of("TDR Nova.dll"), None);
    }

    #[test]
    fn a_reaeq_chunk_becomes_an_equaliser_with_the_same_bands() {
        let gain = |db: f64| 10f64.powf(db / 20.0);
        let chunk = eq_chunk(&[(4, 1, 82.4, 1.0, 1.66), (8, 1, 240.0, gain(-2.4), 0.94), (3, 1, 16_000.0, 1.0, 1.22), (8, 0, 6500.0, gain(-3.5), 2.5)], 1.0);
        let Some(Effect::Eq(eq)) = reaeq(&chunk) else { panic!() };
        assert_eq!(eq.preamp_db, 0.0);
        let kinds: Vec<BandKind> = eq.bands.iter().map(|band| band.kind).collect();
        assert_eq!(kinds, [BandKind::HighPass, BandKind::Peak, BandKind::LowPass, BandKind::Peak]);
        assert!((eq.bands[1].gain_db + 2.4).abs() < 0.01);
        assert!((eq.bands[1].q - 1.51).abs() < 0.01);
        assert!((eq.bands[0].q - 0.82).abs() < 0.01);
        assert_eq!(eq.bands[2].q, 0.71);
        assert!(!eq.bands[3].enabled);
        // Cut short, it is not taken at all.
        assert!(reaeq(&chunk[..40]).is_none());
    }

    #[test]
    fn reacomp_values_come_back_in_their_units() {
        let line = r#"Library "C:\VSTPlugins\reacomp-standalone.dll" Attack 0.03 Hipass 0.19 Thresh 0.100351 Release 0.02 Ratio 0.020202 Pre-comp 0.004 Lowpass 0.5 Dry 3.16228e-08 Wet 1 AutoMkUp 0 "RMS size" 0.005 Knee 0.166667 AutoRel 1 ClsAttk 1 AntiAls 0"#;
        let Some(Effect::Compressor(spec)) = native(Known::ReaComp, line) else { panic!() };
        assert!((spec.threshold_db + 20.0).abs() < 0.05);
        assert!((spec.ratio - 3.0).abs() < 0.01);
        assert!((spec.knee_db - 4.0).abs() < 0.01);
        assert!((spec.attack_ms - 15.0).abs() < 0.01);
        assert!((spec.release_ms - 100.0).abs() < 0.01);
        assert!((spec.rms_ms - 5.0).abs() < 0.01);
        assert!((spec.lookahead_ms - 1.0).abs() < 0.01);
        assert!((spec.detector_hp_hz - 3800.0).abs() < 1.0);
        assert!((spec.detector_lp_hz - 10_000.0).abs() < 1.0);
        assert!(spec.auto_release && spec.classic_attack && !spec.auto_makeup);
        assert_eq!(spec.dry_db, CompressorSpec::DRY_OFF_DB);
        assert!(native(Known::ReaComp, r#"Library "x.dll" Foo 1"#).is_none());
    }

    #[test]
    fn a_reaxcomp_chunk_becomes_the_same_bands() {
        let mut chunk = Vec::new();
        chunk.extend(56i32.to_le_bytes());
        chunk.extend(2i32.to_le_bytes());
        for (top, threshold, ratio, knee, attack, release, rms) in [(2000.0f64, 1.0f64, 1.0f64, 0.0f64, 15, 150, 5), (24_000.0, 0.01, 8.0, 4.0, 1, 75, 1)] {
            for value in [top, 1.0, threshold, ratio, knee] {
                chunk.extend(value.to_le_bytes());
            }
            for value in [attack, release, rms, 0i32] {
                chunk.extend(value.to_le_bytes());
            }
        }
        let Some(Effect::Multiband(spec)) = reaxcomp(&chunk) else { panic!() };
        assert_eq!(spec.bands.len(), 2);
        assert_eq!(spec.bands[0].top_hz, 2000.0);
        assert!((spec.bands[1].threshold_db + 40.0).abs() < 0.01);
        assert_eq!(spec.bands[1].ratio, 8.0);
        assert_eq!(spec.bands[1].knee_db, 4.0);
        assert_eq!((spec.bands[1].attack_ms, spec.bands[1].release_ms, spec.bands[1].rms_ms), (1.0, 75.0, 1.0));
    }
}
