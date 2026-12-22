//! How clean is each effect, and what does it cost? A pure tone goes through
//! an effect and what comes out is taken apart: how much of it is the tone's
//! own harmonics (distortion), how much is anything else (tones folded back
//! from above half the rate, aliasing, and noise), how far the limiter's wave
//! goes over its ceiling between the samples, and how much of one core each
//! effect takes. The numbers are a baseline: a change that makes an effect
//! dirtier fails here, naming the reading and how far it moved. The time an
//! effect takes is only reported, never checked (the machine may be busy).
//! `LAB_REPORT=1` prints every table; `LAB_BASELINE=1` prints the readings
//! in the form the table of baselines below takes and checks nothing (for
//! after a change meant to move them).

use std::f64::consts::{PI, TAU};
use std::fmt::Write as _;
use std::time::Instant;

use linemix_engine::fx::FIT_BANDS;
use linemix_engine::{AmpPreset, ChainShared, ChainSpec, ChainState, Effect, FitMode, MultibandSpec, StripSpec, TapeSpec};
use realfft::RealFftPlanner;
use serde_json::{Value, json};

const RATE: u32 = 48_000;
const BLOCK: usize = 480;
/// One second is taken apart: every tone of a whole number of hertz then
/// sits exactly on one line of the spectrum, and nothing smears.
const WINDOW: usize = RATE as usize;

/// How much worse than when it was set a reading may get, dB, before the
/// test fails; and the level that is clean enough whatever it was (a
/// reading this far under the tone is far under hearing: a change down
/// there, in the rounding of the samples, fails nothing).
const MARGIN_DB: f64 = 4.0;
const CLEAN_ENOUGH_DB: f64 = -120.0;
/// The same for a true peak, dB over full scale: here half a decibel is
/// already a real step over the ceiling.
const PEAK_MARGIN_DB: f64 = 0.5;

/// Every reading as it was measured when its limit was set, dB: to the
/// tone for distortion and the rest, over full scale for true peaks. The
/// limit is this plus the margin above (never stricter than clean enough).
/// Measured on release 1.0.5; the limiter's rows again once it held its gain
/// across a bass note and rebuilt true peaks finer; the tape's when its drive
/// came to follow the sound's own level. The tape's sweep reads its worst
/// over all (-43 dB at the middle of the knob, -36 dB at the top) where a
/// high harmonic falls just past half the rate, between 24 and 26.4 kHz, and
/// the way down folds it to 21.6 to 24 kHz. The amp's sweep reads
/// over 0 dB: its cabinet takes a high tone almost away, and what the tone
/// folds back to below lies well over what is left of it.
const BASELINE: &[(&str, f64)] = &[
    ("1k/clean/-24/thd", -179.7),
    ("1k/clean/-24/rest", -152.4),
    ("1k/clean/-12/thd", -185.9),
    ("1k/clean/-12/rest", -152.8),
    ("1k/clean/-6/thd", -187.1),
    ("1k/clean/-6/rest", -153.0),
    ("1k/clean/-1/thd", -182.4),
    ("1k/clean/-1/rest", -153.0),
    ("1k/comp fast x1/-24/thd", -179.7),
    ("1k/comp fast x1/-24/rest", -152.4),
    ("1k/comp fast x1/-12/thd", -82.4),
    ("1k/comp fast x1/-12/rest", -69.6),
    ("1k/comp fast x1/-6/thd", -79.9),
    ("1k/comp fast x1/-6/rest", -69.8),
    ("1k/comp fast x1/-1/thd", -79.0),
    ("1k/comp fast x1/-1/rest", -69.9),
    ("1k/comp fast x2/-24/thd", -168.3),
    ("1k/comp fast x2/-24/rest", -139.9),
    ("1k/comp fast x2/-12/thd", -82.4),
    ("1k/comp fast x2/-12/rest", -85.2),
    ("1k/comp fast x2/-6/thd", -79.9),
    ("1k/comp fast x2/-6/rest", -85.2),
    ("1k/comp fast x2/-1/thd", -79.0),
    ("1k/comp fast x2/-1/rest", -85.3),
    ("1k/comp fast x4/-24/thd", -168.4),
    ("1k/comp fast x4/-24/rest", -139.3),
    ("1k/comp fast x4/-12/thd", -82.4),
    ("1k/comp fast x4/-12/rest", -102.2),
    ("1k/comp fast x4/-6/thd", -79.9),
    ("1k/comp fast x4/-6/rest", -102.5),
    ("1k/comp fast x4/-1/thd", -79.0),
    ("1k/comp fast x4/-1/rest", -102.3),
    ("1k/comp typical/-24/thd", -179.7),
    ("1k/comp typical/-24/rest", -152.4),
    ("1k/comp typical/-12/thd", -117.9),
    ("1k/comp typical/-12/rest", -89.4),
    ("1k/comp typical/-6/thd", -115.4),
    ("1k/comp typical/-6/rest", -89.4),
    ("1k/comp typical/-1/thd", -114.5),
    ("1k/comp typical/-1/rest", -89.4),
    ("1k/multiband/-24/thd", -111.9),
    ("1k/multiband/-24/rest", -90.8),
    ("1k/multiband/-12/thd", -110.8),
    ("1k/multiband/-12/rest", -89.6),
    ("1k/multiband/-6/thd", -109.9),
    ("1k/multiband/-6/rest", -89.9),
    ("1k/multiband/-1/thd", -109.6),
    ("1k/multiband/-1/rest", -90.1),
    ("1k/limiter +6/-24/thd", -179.3),
    ("1k/limiter +6/-24/rest", -149.5),
    ("1k/limiter +6/-12/thd", -179.0),
    ("1k/limiter +6/-12/rest", -150.0),
    ("1k/limiter +6/-6/thd", -184.3),
    ("1k/limiter +6/-6/rest", -148.4),
    ("1k/limiter +6/-1/thd", -179.2),
    ("1k/limiter +6/-1/rest", -147.0),
    ("1k/limiter +6 tp/-24/thd", -179.3),
    ("1k/limiter +6 tp/-24/rest", -149.5),
    ("1k/limiter +6 tp/-12/thd", -179.0),
    ("1k/limiter +6 tp/-12/rest", -150.0),
    ("1k/limiter +6 tp/-6/thd", -179.1),
    ("1k/limiter +6 tp/-6/rest", -148.5),
    ("1k/limiter +6 tp/-1/thd", -180.0),
    ("1k/limiter +6 tp/-1/rest", -148.2),
    ("1k/limiter +12/-24/thd", -183.6),
    ("1k/limiter +12/-24/rest", -149.6),
    ("1k/limiter +12/-12/thd", -179.0),
    ("1k/limiter +12/-12/rest", -148.3),
    ("1k/limiter +12/-6/thd", -182.0),
    ("1k/limiter +12/-6/rest", -148.4),
    ("1k/limiter +12/-1/thd", -177.4),
    ("1k/limiter +12/-1/rest", -147.3),
    ("1k/limiter +12 tp/-24/thd", -183.6),
    ("1k/limiter +12 tp/-24/rest", -149.6),
    ("1k/limiter +12 tp/-12/thd", -179.1),
    ("1k/limiter +12 tp/-12/rest", -148.4),
    ("1k/limiter +12 tp/-6/thd", -180.0),
    ("1k/limiter +12 tp/-6/rest", -148.4),
    ("1k/limiter +12 tp/-1/thd", -176.2),
    ("1k/limiter +12 tp/-1/rest", -148.2),
    ("1k/strip tube 0/-24/thd", -180.6),
    ("1k/strip tube 0/-24/rest", -147.6),
    ("1k/strip tube 0/-12/thd", -178.3),
    ("1k/strip tube 0/-12/rest", -148.0),
    ("1k/strip tube 0/-6/thd", -180.3),
    ("1k/strip tube 0/-6/rest", -148.2),
    ("1k/strip tube 0/-1/thd", -177.6),
    ("1k/strip tube 0/-1/rest", -148.2),
    ("1k/strip tube 0.5/-24/thd", -54.1),
    ("1k/strip tube 0.5/-24/rest", -147.3),
    ("1k/strip tube 0.5/-12/thd", -54.1),
    ("1k/strip tube 0.5/-12/rest", -147.9),
    ("1k/strip tube 0.5/-6/thd", -54.1),
    ("1k/strip tube 0.5/-6/rest", -148.1),
    ("1k/strip tube 0.5/-1/thd", -54.1),
    ("1k/strip tube 0.5/-1/rest", -147.7),
    ("1k/strip tube 1/-24/thd", -27.9),
    ("1k/strip tube 1/-24/rest", -136.0),
    ("1k/strip tube 1/-12/thd", -27.8),
    ("1k/strip tube 1/-12/rest", -137.2),
    ("1k/strip tube 1/-6/thd", -27.8),
    ("1k/strip tube 1/-6/rest", -138.8),
    ("1k/strip tube 1/-1/thd", -27.9),
    ("1k/strip tube 1/-1/rest", -105.0),
    ("1k/amp clean/-24/thd", -40.5),
    ("1k/amp clean/-24/rest", -72.9),
    ("1k/amp clean/-12/thd", -28.4),
    ("1k/amp clean/-12/rest", -84.5),
    ("1k/amp clean/-6/thd", -22.2),
    ("1k/amp clean/-6/rest", -89.3),
    ("1k/amp clean/-1/thd", -17.0),
    ("1k/amp clean/-1/rest", -92.9),
    ("1k/tape light/-24/thd", -38.7),
    ("1k/tape light/-24/rest", -126.1),
    ("1k/tape light/-12/thd", -38.7),
    ("1k/tape light/-12/rest", -126.1),
    ("1k/tape light/-6/thd", -38.7),
    ("1k/tape light/-6/rest", -126.1),
    ("1k/tape light/-1/thd", -38.7),
    ("1k/tape light/-1/rest", -126.2),
    ("1k/tape mid/-24/thd", -18.4),
    ("1k/tape mid/-24/rest", -110.0),
    ("1k/tape mid/-12/thd", -18.4),
    ("1k/tape mid/-12/rest", -110.0),
    ("1k/tape mid/-6/thd", -18.4),
    ("1k/tape mid/-6/rest", -110.0),
    ("1k/tape mid/-1/thd", -18.4),
    ("1k/tape mid/-1/rest", -110.0),
    ("1k/tape hot/-24/thd", -11.7),
    ("1k/tape hot/-24/rest", -64.4),
    ("1k/tape hot/-12/thd", -11.7),
    ("1k/tape hot/-12/rest", -64.4),
    ("1k/tape hot/-6/thd", -11.7),
    ("1k/tape hot/-6/rest", -64.4),
    ("1k/tape hot/-1/thd", -11.7),
    ("1k/tape hot/-1/rest", -64.4),
    ("low/release 80/ahead 1/thd", -165.6),
    ("low/release 80/ahead 1/rest", -148.4),
    ("low/release 80/ahead 5/thd", -165.6),
    ("low/release 80/ahead 5/rest", -148.4),
    ("low/release 20/ahead 1/thd", -165.6),
    ("low/release 20/ahead 1/rest", -148.4),
    ("low/release 20/ahead 5/thd", -165.6),
    ("low/release 20/ahead 5/rest", -148.4),
    ("sweep/comp fast x1/rest", -23.1),
    ("sweep/comp fast x1/alias", -26.4),
    ("sweep/comp fast x1/alias below 15k", -26.4),
    ("sweep/comp fast x2/rest", -29.8),
    ("sweep/comp fast x2/alias", -33.2),
    ("sweep/comp fast x2/alias below 15k", -38.4),
    ("sweep/comp fast x4/rest", -42.3),
    ("sweep/comp fast x4/alias", -45.6),
    ("sweep/comp fast x4/alias below 15k", -50.7),
    ("sweep/limiter +12/rest", -25.5),
    ("sweep/limiter +12/alias", -29.1),
    ("sweep/limiter +12/alias below 15k", -29.1),
    ("sweep/strip tube 1/rest", -80.8),
    ("sweep/strip tube 1/alias", -83.8),
    ("sweep/strip tube 1/alias below 15k", -83.8),
    ("sweep/amp clean/rest", 59.4),
    ("sweep/amp clean/alias", 59.4),
    ("sweep/amp clean/alias below 15k", 59.4),
    ("sweep/tape light/rest", -67.3),
    ("sweep/tape light/alias", -67.3),
    ("sweep/tape light/alias below 15k", -84.2),
    ("sweep/tape mid/rest", -42.9),
    ("sweep/tape mid/alias", -42.9),
    ("sweep/tape mid/alias below 15k", -66.7),
    ("sweep/tape hot/rest", -35.7),
    ("sweep/tape hot/alias", -35.7),
    ("sweep/tape hot/alias below 15k", -40.5),
    ("tp/fs/4 sine, +3 dB between samples +6/off", 2.0),
    ("tp/fs/4 sine, +3 dB between samples +6/on", -1.0),
    ("tp/pink-ish noise +6/off", -0.2),
    ("tp/pink-ish noise +6/on", -1.0),
    ("tp/pink-ish noise +12/off", -0.2),
    ("tp/pink-ish noise +12/on", -1.0),
    ("tp/pink-ish noise +18/off", -0.2),
    ("tp/pink-ish noise +18/on", -1.0),
    ("tp/white bursts +12/off", 4.3),
    ("tp/white bursts +12/on", -0.8),
];

// ---------------------------------------------------------------- tones ----

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The whole number of hertz nearest to the wanted one that shares no
/// factor with the rate: a harmonic folded back from above half the rate
/// then never lands on another harmonic's line, and shows as what it is.
fn tone_hz(wanted: u32) -> u32 {
    (0..wanted).flat_map(|d| [wanted - d, wanted + d]).find(|hz| gcd(*hz, RATE) == 1).expect("a tone is found")
}

/// A sine on both channels, its peak at `dbfs`. The phase is worked out
/// from whole turns, so it does not drift however long it plays.
fn sine(hz: u32, dbfs: f64, seconds: f64) -> Vec<f32> {
    let size = 10f64.powf(dbfs / 20.0);
    let frames = (seconds * f64::from(RATE)) as usize;
    (0..frames)
        .flat_map(|n| {
            let turn = (u64::from(hz) * n as u64 % u64::from(RATE)) as f64 / f64::from(RATE);
            let v = (size * (TAU * turn).sin()) as f32;
            [v, v]
        })
        .collect()
}

/// Random numbers from -1 to 1, the same every run.
struct Random(u32);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        f64::from(self.0) / f64::from(u32::MAX) * 2.0 - 1.0
    }
}

/// The voice-like noise the latency test uses: white, a little darkened.
fn voice_noise(frames: usize) -> Vec<f32> {
    let mut random = Random(0x1234_5678);
    let mut low = 0.0f32;
    (0..frames)
        .flat_map(|_| {
            let white = random.next() as f32 * 0.5;
            low = 0.6 * white + 0.4 * low;
            let v = 0.5 * low;
            [v, v]
        })
        .collect()
}

/// The voice `tests/golden.rs` fingerprints, made the same way: glottal
/// pulses with a slow glide and vibrato through two formants, breath noise,
/// phrases of 1.2 s with 0.3 s pauses. One channel.
fn golden_voice(seconds: f64) -> Vec<f64> {
    let frames = (seconds * f64::from(RATE)) as usize;
    let rate = RATE as f32;
    let mut seed = 0x2468_ace1u32;
    let mut phase = 0.0f32;
    let (mut f1, mut f2) = ([0.0f32; 2], [0.0f32; 2]);
    let resonate = |state: &mut [f32; 2], hz: f32, r: f32, x: f32| {
        let c = 2.0 * r * (std::f32::consts::TAU * hz / rate).cos();
        let y = x + c * state[0] - r * r * state[1];
        state[1] = state[0];
        state[0] = y;
        y
    };
    (0..frames)
        .map(|n| {
            let t = n as f32 / rate;
            let pitch = 120.0 + 25.0 * (std::f32::consts::TAU * 0.35 * t).sin() + 3.0 * (std::f32::consts::TAU * 5.5 * t).sin();
            phase += pitch / rate;
            let pulse = if phase >= 1.0 {
                phase -= 1.0;
                1.0
            } else {
                0.0
            };
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let breath = (seed as f32 / u32::MAX as f32 - 0.5) * 0.02;
            let place = t % 1.5;
            let on = if place < 1.2 { (place / 0.03).min(1.0) * ((1.2 - place) / 0.05).min(1.0) } else { 0.0 };
            let x = pulse * on + breath * (0.3 + on);
            f64::from(0.06 * resonate(&mut f1, 700.0, 0.995, x) + 0.04 * resonate(&mut f2, 1200.0, 0.993, x))
        })
        .collect()
}

/// A low tone of whole hertz, one channel, peak 1.
fn low_tone(hz: u32, seconds: f64) -> Vec<f64> {
    (0..(seconds * f64::from(RATE)) as usize).map(|n| (TAU * (u64::from(hz) * n as u64 % u64::from(RATE)) as f64 / f64::from(RATE)).sin()).collect()
}

/// A bass-heavy mix: the 83 Hz tone, its octave a little softer, and the
/// voice over them.
fn bass_mix(seconds: f64) -> Vec<f64> {
    let voice = golden_voice(seconds);
    let voice_peak = voice.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    low_tone(83, seconds).iter().zip(low_tone(166, seconds)).zip(&voice).map(|((a, b), v)| 0.45 * a + 0.25 * b + 0.5 * v / voice_peak).collect()
}

/// A signal brought to a sample peak of `dbfs`, on both channels.
fn to_peak(mono: &[f64], dbfs: f64) -> Vec<f32> {
    let peak = mono.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let scale = 10f64.powf(dbfs / 20.0) / peak;
    mono.iter().flat_map(|v| [(v * scale) as f32; 2]).collect()
}

// --------------------------------------------------------------- chains ----

fn chain(effect: &Value) -> (ChainShared, ChainState) {
    let effect: Effect = serde_json::from_value(effect.clone()).expect("the setting reads");
    let spec: ChainSpec = serde_json::from_value(json!({ "slots": [ { "id": 1, "enabled": true, "effect": effect } ] })).unwrap();
    let shared = ChainShared::new();
    shared.set(&spec);
    let mut state = ChainState::new(RATE);
    state.prepare(&shared);
    (shared, state)
}

/// The sound through one effect, in blocks as the engine sends them.
fn through(effect: &Value, mut audio: Vec<f32>) -> Vec<f32> {
    let (shared, mut state) = chain(effect);
    for block in audio.chunks_mut(BLOCK * 2) {
        state.process(&shared, block);
    }
    audio
}

fn effect(effect: Effect) -> Value {
    serde_json::to_value(effect).unwrap()
}

fn compressor(attack_ms: f32, release_ms: f32, ratio: f32, oversampling: &str) -> Value {
    json!({ "type": "compressor", "threshold_db": -20.0, "ratio": ratio, "attack_ms": attack_ms, "release_ms": release_ms, "oversampling": oversampling })
}

fn limiter(gain_db: f32, true_peak: bool) -> Value {
    json!({ "type": "limiter", "ceiling_db": -1.0, "gain_db": gain_db, "true_peak": true_peak })
}

/// The multiband with every band's threshold low enough that a tone at any
/// of the levels measured is turned down.
fn multiband() -> Value {
    let mut spec = MultibandSpec::default();
    for band in &mut spec.bands {
        band.threshold_db = -40.0;
    }
    effect(Effect::Multiband(spec))
}

/// The channel strip standing still, with only its tube at work. With the
/// fit at zero its level rider still follows the tone; a fit kept flat, with
/// the level rider and the level out kept at 0 dB, holds everything where
/// it is (the compressors rest at no density, the de-esser at no sibilance).
fn strip(tube: f32) -> Value {
    effect(Effect::Strip(StripSpec {
        low_cut_hz: 0.0,
        body_db: 0.0,
        clean_db: 0.0,
        fit: 1.0,
        fit_mode: FitMode::Keep,
        fit_curve: Some([0.0; FIT_BANDS]),
        fit_levels: Some([0.0, 0.0]),
        fit_measure: false,
        presence_db: 0.0,
        air_db: 0.0,
        sibilance: 0.0,
        tube,
        density: 0.0,
        gain_db: 0.0,
    }))
}

fn amp_clean() -> Value {
    effect(Effect::Amp(AmpPreset::Clean.spec()))
}

/// The tape driven lightly (0), moderately (0.5) or hot (1), all of it heard.
fn tape(drive: f32) -> Value {
    effect(Effect::Tape(TapeSpec { drive, mix: 1.0 }))
}

/// How long a tone plays before the last second of it is taken apart, s:
/// long enough for every follower in the effect to have settled.
fn settle_seconds(name: &str) -> f64 {
    if name.starts_with("strip") { 10.0 } else { 4.0 }
}

// ------------------------------------------------------------- analysis ----

/// What one tone came out as, dB to the tone.
struct Heard {
    /// Its harmonics below half the rate, together.
    thd: f64,
    /// Everything that is neither the tone nor its harmonics nor a direct
    /// current: tones folded back and noise, together.
    rest: f64,
    /// The loudest single line of the rest, and where it is, Hz.
    loudest: f64,
    loudest_hz: usize,
    /// The same, among lines below 15 kHz.
    loudest_low: f64,
    loudest_low_hz: usize,
    /// The loudest line of the rest over full scale, dBFS: where an effect
    /// takes the tone itself away (the amp's cabinet a high one), what is
    /// folded back can be louder than the tone, and this says how loud it
    /// is.
    loudest_dbfs: f64,
}

fn db(power: f64, to: f64) -> f64 {
    10.0 * (power / to).max(1e-30).log10()
}

/// The last second of the left channel taken apart around the tone.
fn hear(out: &[f32], hz: u32) -> Heard {
    let mut left: Vec<f64> = out[out.len() - 2 * WINDOW..].iter().step_by(2).map(|v| f64::from(*v)).collect();
    let fft = RealFftPlanner::<f64>::new().plan_fft_forward(WINDOW);
    let mut spectrum = fft.make_output_vec();
    fft.process(&mut left, &mut spectrum).unwrap();
    // The line at half the rate stands for one frequency, every other for
    // two (its own and its mirror).
    let power = |k: usize| spectrum[k].norm_sqr() * if k == WINDOW / 2 { 0.5 } else { 1.0 };
    let hz = hz as usize;
    let tone = power(hz);
    let (mut harmonics, mut rest) = (0.0, 0.0);
    let (mut loudest, mut loudest_low) = ((0.0, 0), (0.0, 0));
    for k in 1..spectrum.len() {
        let p = power(k);
        if k == hz {
            continue;
        }
        if k % hz == 0 {
            harmonics += p;
            continue;
        }
        rest += p;
        if p > loudest.0 {
            loudest = (p, k);
        }
        if k < 15_000 && p > loudest_low.0 {
            loudest_low = (p, k);
        }
    }
    Heard {
        thd: db(harmonics, tone),
        rest: db(rest, tone),
        loudest: db(loudest.0, tone),
        loudest_hz: loudest.1,
        loudest_low: db(loudest_low.0, tone),
        loudest_low_hz: loudest_low.1,
        // A sine of peak A makes a line of A times half the window.
        loudest_dbfs: db(loudest.0 * 4.0, (WINDOW * WINDOW) as f64),
    }
}

/// The highest point of the wave as a player rebuilds it between the
/// samples, dB over full scale. Our own rebuilding, not the engine's: a
/// windowed sinc (Kaiser) 128 samples long, at 16 points between each two
/// samples. Exact below some 23 kHz, a little low between that and half
/// the rate.
fn true_peak_db(out: &[f32]) -> f64 {
    const TAPS: usize = 128;
    const POINTS: usize = 16;
    const BETA: f64 = 9.0;
    let bessel = |x: f64| {
        // I0 by its series: terms shrink fast for the values used here.
        let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
        while term > 1e-12 * sum {
            term *= (x / (2.0 * k)).powi(2);
            sum += term;
            k += 1.0;
        }
        sum
    };
    let half = (TAPS / 2) as f64;
    let kernels: Vec<Vec<f64>> = (0..POINTS)
        .map(|point| {
            let mut kernel: Vec<f64> = (0..TAPS)
                .map(|j| {
                    // The distance from the point wanted to sample j.
                    let t = point as f64 / POINTS as f64 + (half - 1.0) - j as f64;
                    let sinc = if t == 0.0 { 1.0 } else { (PI * t).sin() / (PI * t) };
                    let edge = (t / half).clamp(-1.0, 1.0);
                    sinc * bessel(BETA * (1.0 - edge * edge).sqrt()) / bessel(BETA)
                })
                .collect();
            let sum: f64 = kernel.iter().sum();
            kernel.iter_mut().for_each(|k| *k /= sum);
            kernel
        })
        .collect();
    let left: Vec<f64> = out.iter().step_by(2).map(|v| f64::from(*v)).collect();
    let mut highest = left.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    for window in left.windows(TAPS) {
        for kernel in &kernels[1..] {
            let value: f64 = window.iter().zip(kernel).map(|(x, k)| x * k).sum();
            highest = highest.max(value.abs());
        }
    }
    20.0 * highest.max(1e-15).log10()
}

// ------------------------------------------------------------- checking ----

/// Readings kept to be checked against the baseline and printed.
#[derive(Default)]
struct Readings(Vec<(String, f64, bool)>);

impl Readings {
    fn tone(&mut self, key: String, value: f64) {
        self.0.push((key, value, false));
    }

    fn peak(&mut self, key: String, value: f64) {
        self.0.push((key, value, true));
    }

    /// Fails naming every reading past its limit; with `LAB_BASELINE=1`
    /// prints them in the baseline's own form instead.
    fn check(self) {
        if std::env::var_os("LAB_BASELINE").is_some() {
            let mut lines = String::new();
            for (key, value, _) in &self.0 {
                writeln!(lines, "    (\"{key}\", {value:.1}),").unwrap();
            }
            print!("{lines}");
            return;
        }
        let mut moved = Vec::new();
        for (key, now, is_peak) in &self.0 {
            let Some((_, was)) = BASELINE.iter().find(|(k, _)| k == key) else {
                moved.push(format!("{key}: {now:.1}, no baseline for it"));
                continue;
            };
            let limit = if *is_peak { was + PEAK_MARGIN_DB } else { (was + MARGIN_DB).max(CLEAN_ENOUGH_DB) };
            if *now > limit {
                moved.push(format!("{key}: now {now:.1} dB, {was:.1} when the limit was set ({:+.1} dB), the limit {limit:.1}", now - was));
            }
        }
        assert!(moved.is_empty(), "{}", moved.join("\n"));
    }
}

fn report(text: &str) {
    if std::env::var_os("LAB_REPORT").is_some() {
        println!("{text}");
    }
}

/// A reading to print: a very low one is shown as what it is, nothing.
fn shown(db: f64) -> String {
    if db < -199.0 { "  <-199".to_owned() } else { format!("{db:7.1}") }
}

// ---------------------------------------------------------------- tests ----

#[test]
fn a_tone_near_1_khz_comes_out_as_clean_as_it_did() {
    let hz = tone_hz(997);
    assert_eq!(hz, 997);
    let levels = [-24.0, -12.0, -6.0, -1.0];
    let rows = vec![
        ("clean", json!({ "type": "eq", "enabled": true, "bands": [ { "kind": "peak", "freq": 1000.0, "gain_db": 0.0, "q": 1.0 } ] })),
        ("comp fast x1", compressor(1.0, 50.0, 4.0, "off")),
        ("comp fast x2", compressor(1.0, 50.0, 4.0, "x2")),
        ("comp fast x4", compressor(1.0, 50.0, 4.0, "x4")),
        ("comp typical", compressor(10.0, 200.0, 2.0, "off")),
        ("multiband", multiband()),
        ("limiter +6", limiter(6.0, false)),
        ("limiter +6 tp", limiter(6.0, true)),
        ("limiter +12", limiter(12.0, false)),
        ("limiter +12 tp", limiter(12.0, true)),
        ("strip tube 0", strip(0.0)),
        ("strip tube 0.5", strip(0.5)),
        ("strip tube 1", strip(1.0)),
        ("amp clean", amp_clean()),
        ("tape light", tape(0.0)),
        ("tape mid", tape(0.5)),
        ("tape hot", tape(1.0)),
    ];
    let mut readings = Readings::default();
    let mut table = format!("THD near 1 kHz ({hz} Hz), dB to the tone; in brackets the rest (aliasing and noise)\n{:<16}", "");
    for level in levels {
        write!(table, "{:>20}", format!("{level} dBFS")).unwrap();
    }
    for (name, setting) in rows {
        write!(table, "\n{name:<16}").unwrap();
        for level in levels {
            let heard = hear(&through(&setting, sine(hz, level, settle_seconds(name))), hz);
            write!(table, "     {} ({})", shown(heard.thd), shown(heard.rest)).unwrap();
            readings.tone(format!("1k/{name}/{level}/thd"), heard.thd);
            readings.tone(format!("1k/{name}/{level}/rest"), heard.rest);
            if name == "clean" {
                assert!(heard.thd < CLEAN_ENOUGH_DB && heard.rest < CLEAN_ENOUGH_DB, "the clean path at {level} dBFS: {:.1} / {:.1}", heard.thd, heard.rest);
            }
        }
    }
    report(&table);
    readings.check();
}

#[test]
fn a_low_tone_through_the_limiter_comes_out_as_clean_as_it_did() {
    // A limiter whose gain follows the wave of a low tone within each cycle
    // makes harmonics of it: held across the gap between the crests, the
    // gain stays still and they are gone.
    let hz = tone_hz(83);
    assert_eq!(hz, 83);
    let mut readings = Readings::default();
    let mut table = format!("Limiter on {hz} Hz at -1 dBFS, gain +10 dB, ceiling -1 dB: THD (rest), dB to the tone");
    for release_ms in [80.0, 20.0] {
        for lookahead_ms in [1.0, 5.0] {
            let setting = json!({ "type": "limiter", "ceiling_db": -1.0, "gain_db": 10.0, "release_ms": release_ms, "lookahead_ms": lookahead_ms });
            let heard = hear(&through(&setting, sine(hz, -1.0, 4.0)), hz);
            write!(table, "\nrelease {release_ms:>3} ms, look-ahead {lookahead_ms} ms   {} ({})", shown(heard.thd), shown(heard.rest)).unwrap();
            readings.tone(format!("low/release {release_ms}/ahead {lookahead_ms}/thd"), heard.thd);
            readings.tone(format!("low/release {release_ms}/ahead {lookahead_ms}/rest"), heard.rest);
        }
    }
    report(&table);
    readings.check();
}

#[test]
fn high_tones_fold_back_no_more_than_they_did() {
    let tones: Vec<u32> = (2..=19).map(|k| tone_hz(k * 1000)).collect();
    let rows = vec![
        ("comp fast x1", compressor(1.0, 50.0, 4.0, "off")),
        ("comp fast x2", compressor(1.0, 50.0, 4.0, "x2")),
        ("comp fast x4", compressor(1.0, 50.0, 4.0, "x4")),
        ("limiter +12", limiter(12.0, false)),
        ("strip tube 1", strip(1.0)),
        ("amp clean", amp_clean()),
        ("tape light", tape(0.0)),
        ("tape mid", tape(0.5)),
        ("tape hot", tape(1.0)),
    ];
    let mut readings = Readings::default();
    let mut table = format!(
        "Tones {}..{} Hz at -1 dBFS, worst over the sweep, dB to the tone (the tone that made it)\n{:<14}{:>22}{:>44}{:>32}",
        tones[0],
        tones[tones.len() - 1],
        "",
        "rest, all of it",
        "loudest alias (its level, dBFS)",
        "loudest alias below 15 kHz"
    );
    for (name, setting) in rows {
        let (mut rest, mut loudest, mut low) = ((f64::MIN, 0), (f64::MIN, 0, 0, 0.0), (f64::MIN, 0, 0));
        for &hz in &tones {
            let heard = hear(&through(&setting, sine(hz, -1.0, settle_seconds(name))), hz);
            if heard.rest > rest.0 {
                rest = (heard.rest, hz);
            }
            if heard.loudest > loudest.0 {
                loudest = (heard.loudest, heard.loudest_hz, hz, heard.loudest_dbfs);
            }
            if heard.loudest_low > low.0 {
                low = (heard.loudest_low, heard.loudest_low_hz, hz);
            }
        }
        write!(
            table,
            "\n{name:<14}{:>22}{:>44}{:>32}",
            format!("{} ({} Hz)", shown(rest.0), rest.1),
            format!("{} at {} Hz, {:.1} dBFS ({} Hz)", shown(loudest.0), loudest.1, loudest.3, loudest.2),
            format!("{} at {} Hz ({} Hz)", shown(low.0), low.1, low.2)
        )
        .unwrap();
        readings.tone(format!("sweep/{name}/rest"), rest.0);
        readings.tone(format!("sweep/{name}/alias"), loudest.0);
        readings.tone(format!("sweep/{name}/alias below 15k"), low.0);
    }
    report(&table);
    readings.check();
}

#[test]
fn the_limiter_lets_true_peaks_over_no_further_than_it_did() {
    // A tone at a quarter of the rate, half a sample late: every sample
    // sits at 0.707 of the wave's peak, which lies between them, 3 dB over
    // the samples. Brought so that its samples touch -1 dBFS.
    let quarter: Vec<f64> = (0..2 * WINDOW).map(|n| (PI / 2.0 * n as f64 + PI / 4.0).sin()).collect();
    // Noise darkened by a one-pole low-pass at about 2 kHz: some way to
    // pink, loud in the middle, with a top still there.
    let mut random = Random(0x9e37_79b9);
    let pole = (-TAU * 2000.0 / f64::from(RATE)).exp();
    let mut low = 0.0;
    let pinkish: Vec<f64> = (0..2 * WINDOW)
        .map(|_| {
            low = (1.0 - pole) * random.next() + pole * low;
            low
        })
        .collect();
    // White noise in bursts of 30 ms, 220 ms apart: sudden, and bright to
    // the top.
    let mut random = Random(0x0bad_f00d);
    let bursts: Vec<f64> = (0..2 * WINDOW)
        .map(|n| {
            let white = random.next();
            if n % (RATE as usize / 4) < RATE as usize * 3 / 100 { white } else { 0.0 }
        })
        .collect();
    // With true peaks on, how far over the -1 dB ceiling each may go at
    // most, dBTP: the promise, whatever the baseline. The tone and the
    // noise are held to five hundredths of a decibel; white noise, loudest
    // right at the top of the band where a live rebuilding is weakest, to
    // a quarter.
    let signals = [
        ("fs/4 sine, +3 dB between samples", &quarter, 6.0, -0.95),
        ("pink-ish noise", &pinkish, 6.0, -0.95),
        ("pink-ish noise", &pinkish, 12.0, -0.95),
        ("pink-ish noise", &pinkish, 18.0, -0.95),
        ("white bursts", &bursts, 12.0, -0.75),
    ];
    let mut broken = Vec::new();
    let mut readings = Readings::default();
    let mut table = format!(
        "True peak out of the limiter, ceiling -1 dB, look-ahead 1 ms, dBTP (sample peaks at -1 dBFS before the push)\n{:<40}{:>10}{:>10}",
        "",
        "tp off",
        "tp on"
    );
    for (name, signal, push, promised) in signals {
        write!(table, "\n{:<40}", format!("{name} +{push} dB")).unwrap();
        for true_peak in [false, true] {
            let setting = json!({ "type": "limiter", "ceiling_db": -1.0, "gain_db": push, "lookahead_ms": 1.0, "true_peak": true_peak });
            let peak = true_peak_db(&through(&setting, to_peak(signal, -1.0)));
            write!(table, "{peak:>10.2}").unwrap();
            readings.peak(format!("tp/{name} +{push}/{}", if true_peak { "on" } else { "off" }), peak);
            if true_peak && peak > promised {
                broken.push(format!("{name} +{push} dB: {peak:.2} dBTP, at most {promised}"));
            }
        }
    }
    report(&table);
    assert!(broken.is_empty(), "{}", broken.join("\n"));
    readings.check();
}

#[test]
fn the_cost_of_each_effect_is_measured_for_the_report() {
    // Only for the report: run alone it measures nothing worth the time.
    if std::env::var_os("LAB_REPORT").is_none() {
        return;
    }
    let rows = vec![
        (
            "eq, 5 bands",
            json!({ "type": "eq", "enabled": true, "bands": [
                { "kind": "high_pass", "freq": 80.0, "q": 0.7 },
                { "kind": "low_shelf", "freq": 150.0, "gain_db": 3.0, "q": 0.7 },
                { "kind": "peak", "freq": 400.0, "gain_db": -2.0, "q": 1.0 },
                { "kind": "peak", "freq": 3000.0, "gain_db": 2.0, "q": 1.0 },
                { "kind": "high_shelf", "freq": 8000.0, "gain_db": 2.0, "q": 0.7 } ] }),
        ),
        ("gate", json!({ "type": "gate" })),
        ("compressor", json!({ "type": "compressor", "threshold_db": -30.0 })),
        ("compressor x2", json!({ "type": "compressor", "threshold_db": -30.0, "oversampling": "x2" })),
        ("compressor x4", json!({ "type": "compressor", "threshold_db": -30.0, "oversampling": "x4" })),
        ("multiband", json!({ "type": "multiband" })),
        ("leveller", json!({ "type": "leveller" })),
        ("limiter, under the ceiling", limiter(0.0, false)),
        ("limiter tp, under the ceiling", limiter(0.0, true)),
        ("limiter, pushed +12 dB", limiter(12.0, false)),
        ("limiter tp, pushed +12 dB", limiter(12.0, true)),
        ("strip", json!({ "type": "strip" })),
        ("amp", json!({ "type": "amp" })),
        ("denoise", json!({ "type": "denoise" })),
        ("reverb", json!({ "type": "reverb" })),
        ("declick", json!({ "type": "declick" })),
        ("meter", json!({ "type": "meter" })),
        ("tape, moderate", tape(0.5)),
    ];
    let input = voice_noise(2 * RATE as usize);
    let frames = input.len() / 2;
    let mut table = format!("Cost over 2 s of voice-like noise, blocks of {BLOCK}, best of 5\n{:<32}{:>12}{:>16}", "", "ns a frame", "of one core");
    for (name, setting) in rows {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let (shared, mut state) = chain(&setting);
            let mut audio = input.clone();
            let start = Instant::now();
            for block in audio.chunks_mut(BLOCK * 2) {
                state.process(&shared, block);
            }
            best = best.min(start.elapsed().as_secs_f64());
            std::hint::black_box(&audio);
        }
        let ns = best * 1e9 / frames as f64;
        write!(table, "\n{name:<32}{ns:>12.1}{:>15.2}%", ns * f64::from(RATE) / 1e9 * 100.0).unwrap();
    }
    // The tape on what it is meant for, a voice, and on the worst there is
    // for it: white noise at full scale, driven as hard as it goes, which
    // makes its model take the most steps; there the slowest block counts,
    // against the 10 ms the block lasts.
    let speech = to_peak(&golden_voice(2.0), -6.0);
    let mut seed = Random(0x7f4a_7c15);
    let white: Vec<f32> = (0..2 * RATE as usize).flat_map(|_| [seed.next() as f32, seed.next() as f32]).collect();
    for (name, setting, input) in [("tape, moderate, speech", tape(0.5), &speech), ("tape, hot, full-scale white noise", tape(1.0), &white)] {
        let (mut best, mut slowest) = (f64::MAX, 0.0f64);
        for _ in 0..5 {
            let (shared, mut state) = chain(&setting);
            let mut audio = input.clone();
            let start = Instant::now();
            for block in audio.chunks_mut(BLOCK * 2) {
                let started = Instant::now();
                state.process(&shared, block);
                slowest = slowest.max(started.elapsed().as_secs_f64());
            }
            best = best.min(start.elapsed().as_secs_f64());
            std::hint::black_box(&audio);
        }
        let ns = best * 1e9 / (input.len() / 2) as f64;
        write!(table, "\n{name:<32}{ns:>12.1}{:>15.2}%   slowest block {:.3} ms of 10", ns * f64::from(RATE) / 1e9 * 100.0, slowest * 1e3).unwrap();
    }
    // The meter on a voice: once its loudest syllable has passed, the wave
    // is rebuilt between the samples only where it comes near that peak
    // (steady noise comes near it all the time: the row above).
    let meter = json!({ "type": "meter" });
    let mut best = f64::MAX;
    for _ in 0..5 {
        let (shared, mut state) = chain(&meter);
        let mut audio = speech.clone();
        let start = Instant::now();
        for block in audio.chunks_mut(BLOCK * 2) {
            state.process(&shared, block);
        }
        best = best.min(start.elapsed().as_secs_f64());
        std::hint::black_box(&audio);
    }
    let ns = best * 1e9 / (speech.len() / 2) as f64;
    write!(table, "\n{:<32}{ns:>12.1}{:>15.2}%", "meter, speech", ns * f64::from(RATE) / 1e9 * 100.0).unwrap();
    // A chain that does next to nothing (a flat equaliser), as it costs with
    // nobody looking (what it cost before there was a comparison), with its
    // window open (what a comparison needs is measured), and compared (only
    // ever while its window is open).
    let flat = json!({ "type": "eq", "enabled": true });
    for (name, watched, compared) in [("chain, nobody watching", false, false), ("chain, its window open", true, false), ("chain, compared", true, true)] {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let (shared, mut state) = chain(&flat);
            shared.set_comparing(compared);
            let mut audio = input.clone();
            let start = Instant::now();
            for block in audio.chunks_mut(BLOCK * 2) {
                if watched {
                    shared.watch_compare();
                }
                state.process(&shared, block);
            }
            best = best.min(start.elapsed().as_secs_f64());
            std::hint::black_box(&audio);
        }
        let ns = best * 1e9 / frames as f64;
        write!(table, "\n{name:<32}{ns:>12.1}{:>15.2}%", ns * f64::from(RATE) / 1e9 * 100.0).unwrap();
    }
    println!("{table}");
}

#[test]
fn how_loud_speech_comes_out_of_the_limiter_is_measured_for_the_report() {
    // Only for the report: a change to how the limiter rides its gain must
    // not make ordinary speech come out louder or softer.
    if std::env::var_os("LAB_REPORT").is_none() {
        return;
    }
    let voice = to_peak(&golden_voice(8.0), -1.0);
    let rms = |audio: &[f32]| 10.0 * (audio.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / audio.len() as f64).log10();
    let mut table = format!("The golden voice (peak -1 dBFS) through the default limiter, RMS out, dBFS\n{:<12}{:>10}{:>10}", "", "tp off", "tp on");
    for push in [6.0, 12.0] {
        write!(table, "\n{:<12}", format!("+{push} dB")).unwrap();
        for true_peak in [false, true] {
            write!(table, "{:>10.3}", rms(&through(&limiter(push, true_peak), voice.clone()))).unwrap();
        }
    }
    println!("{table}");
}

/// A WAV file of 16-bit stereo at the lab's rate, its header written here.
/// Its last 50 ms fade out, so that a file of a sound cut off in the middle
/// does not end with a click.
fn write_wav(path: &std::path::Path, stereo: &[f32]) {
    let fade = (RATE as usize / 20).min(stereo.len() / 2);
    let start = stereo.len() / 2 - fade;
    let stereo: Vec<f32> = stereo
        .chunks_exact(2)
        .enumerate()
        .flat_map(|(n, frame)| {
            let left = n.saturating_sub(start) as f64 / fade.max(1) as f64;
            let gain = if n < start { 1.0 } else { 0.5 + 0.5 * (std::f64::consts::PI * left).cos() } as f32;
            [frame[0] * gain, frame[1] * gain]
        })
        .collect();
    let data = (stereo.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for sample in stereo {
        bytes.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
    }
    std::fs::write(path, bytes).expect("the WAV is written");
}

#[test]
fn the_limiter_s_sound_is_written_out_for_listening() {
    // Only when asked: `LAB_WAV` names the folder the files go to.
    let Some(folder) = std::env::var_os("LAB_WAV") else { return };
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).expect("the folder is made");
    let cases = [
        ("voice +12", to_peak(&golden_voice(9.0), -1.0), 12.0),
        ("83 Hz +10", to_peak(&low_tone(83, 4.0), -1.0), 10.0),
        ("bass mix +10", to_peak(&bass_mix(9.0), -1.0), 10.0),
    ];
    for (name, input, push) in cases {
        for true_peak in [false, true] {
            let file = format!("limiter {name} tp {}.wav", if true_peak { "on" } else { "off" });
            write_wav(&folder.join(file), &through(&limiter(push, true_peak), input.clone()));
        }
    }
}

#[test]
fn the_tape_s_sound_is_written_out_for_listening() {
    // Only when asked: `LAB_WAV` names the folder the files go to. Each
    // input as it went in and through the tape at three drives, all heard;
    // each taped one brought to the loudness of the dry one (the tape makes
    // up for the loudness it squashes away, but at the top only in part),
    // so that only the colour differs.
    let Some(folder) = std::env::var_os("LAB_WAV") else { return };
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).expect("the folder is made");
    let rms = |audio: &[f32]| (audio.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / audio.len() as f64).sqrt();
    for (name, input) in [("voice", to_peak(&golden_voice(9.0), -1.0)), ("bass mix", to_peak(&bass_mix(9.0), -1.0))] {
        write_wav(&folder.join(format!("tape {name} dry.wav")), &input);
        for (drive_name, drive) in [("light", 0.0), ("moderate", 0.5), ("hot", 1.0)] {
            let taped = through(&tape(drive), input.clone());
            let gain = rms(&input) / rms(&taped);
            let matched: Vec<f32> = taped.iter().map(|v| (f64::from(*v) * gain) as f32).collect();
            write_wav(&folder.join(format!("tape {name} {drive_name}.wav")), &matched);
            println!("tape {name} {drive_name}: brought up {:+.2} dB to the dry one's loudness", 20.0 * gain.log10());
        }
    }
}
