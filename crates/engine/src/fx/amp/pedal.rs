//! The pedal follows the 808 overdrive model of Yeh, Abel and Smith (DAFx-07).
//! The ground leg passes high frequencies into the diode clipping network while
//! the clean input carries the bass. The tone pot filters the combined signal.

use super::triode::one_pole;

const R_GROUND: f64 = 4.7e3;
const C_GROUND: f64 = 47e-9;
const R_FIXED: f64 = 51e3;
const R_DRIVE: f64 = 500e3;
const C_FEEDBACK: f64 = 51e-12;
/// Rebeat models a pair of silicon diodes at room temperature.
const I_SAT: f64 = 2.52e-9;
const N_VT: f64 = 1.752 * 0.025852;
const R_TONE_FIXED: f64 = 1e3;
const C_TONE_FIXED: f64 = 220e-9;

/// A pot at half turn passes ten percent of its full level.
pub fn audio_taper(p: f64) -> f64 {
    (81f64.powf(p.clamp(0.0, 1.0)) - 1.0) / 80.0
}

/// The ground leg's high-pass corner (Hz).
pub fn ground_corner() -> f64 {
    1.0 / (std::f64::consts::TAU * R_GROUND * C_GROUND)
}

/// The current rises exponentially. Even the loudest guitar stays well within this voltage range.
fn diode_curve() -> &'static [f64] {
    static CURRENT: std::sync::OnceLock<Vec<f64>> = std::sync::OnceLock::new();
    CURRENT.get_or_init(|| (0..=8192).map(|i| 2.0 * I_SAT * (i as f64 / 4096.0 / N_VT).sinh()).collect())
}

/// Build the diode curve now, on the thread that asks, not on the one that
/// makes the first pedal (the sound's).
pub fn warm() {
    diode_curve();
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pedal {
    diode: &'static [f64],
    // coefficients
    hp_g: f32,
    k_cap: f64,
    g_f: f64,
    fixed_lp: f32,
    tone_lp: f32,
    level: f32,
    // state
    hp: f32,
    i_prev: f64,
    v_prev: f64,
    id_prev: f64,
    fixed: f32,
    tone: f32,
}

impl Pedal {
    pub fn new(fs: f64) -> Self {
        let mut p = Self {
            diode: diode_curve(),
            hp_g: one_pole(ground_corner(), fs),
            fixed_lp: one_pole(1.0 / (std::f64::consts::TAU * R_TONE_FIXED * C_TONE_FIXED), fs),
            ..Default::default()
        };
        p.k_cap = 2.0 * C_FEEDBACK * fs;
        p.set(0.5, 0.5, 0.0, fs);
        p
    }
    /// drive and tone 0..1, level in dB.
    pub fn set(&mut self, drive: f64, tone: f64, level_db: f64, fs: f64) {
        self.g_f = 1.0 / (R_FIXED + R_DRIVE * audio_taper(drive));
        self.tone_lp = one_pole(350.0 * (9000.0f64 / 350.0).powf(tone.clamp(0.0, 1.0)), fs);
        self.level = 10f32.powf(level_db as f32 / 20.0);
    }
    pub fn reset(&mut self) {
        let keep = Self { hp: 0.0, i_prev: 0.0, v_prev: 0.0, id_prev: 0.0, fixed: 0.0, tone: 0.0, ..*self };
        *self = keep;
    }

    pub fn flush_tail(&mut self) {
        for value in [&mut self.hp, &mut self.fixed, &mut self.tone] {
            *value = super::flush(*value);
        }
        for value in [&mut self.i_prev, &mut self.v_prev, &mut self.id_prev] {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        // ground-leg current: (x - LP(x)) / R_g
        let v = (x - self.hp) * self.hp_g;
        let lp = v + self.hp;
        self.hp = lp + v;
        let i = f64::from(x - lp) / R_GROUND;
        // trapezoid on C dv/dt = i - g v - i_d(v), k = 2 C fs:
        // (k + g) v + 2 Is sinh(v / nVt) = i + i_prev + (k - g) v_prev - i_d(v_prev)
        let g = self.g_f;
        let k = self.k_cap;
        let rhs = i + self.i_prev + (k - g) * self.v_prev - self.id_prev;
        let a = rhs.abs();
        // Each knot includes the current through the feedback resistor and capacitor.
        // Those terms are linear in voltage, so the same diode table serves every drive setting.
        let step = (k + g) / 4096.0;
        let mut lo = 0;
        let mut hi = self.diode.len() - 1;
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if self.diode[mid] + mid as f64 * step < a {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let lower = self.diode[lo] + lo as f64 * step;
        let fraction = ((a - lower) / (self.diode[hi] - self.diode[lo] + step)).clamp(0.0, 1.0);
        let vf = ((lo as f64 + fraction) / 4096.0).copysign(rhs);
        self.i_prev = i;
        self.v_prev = vf;
        self.id_prev = (self.diode[lo] + fraction * (self.diode[hi] - self.diode[lo])).copysign(rhs);
        let out = x + vf as f32;
        let v = (out - self.fixed) * self.fixed_lp;
        let f = v + self.fixed;
        self.fixed = f + v;
        let v = (f - self.tone) * self.tone_lp;
        let t = v + self.tone;
        self.tone = t + v;
        t * self.level
    }
}
