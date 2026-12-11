//! The inverter drives two output valves in push-pull. Presence and resonance
//! shape the negative feedback. The classic circuit draws down its reservoir
//! in proportion to output voltage. The loaded circuit follows plate current
//! and includes the speaker impedance before the plates saturate.

use super::triode::one_pole;

/// How the power stage's tubes, load and supply behave (see the module's text).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PowerLaw {
    Classic,
    /// `order`: the plates' saturation knee k; `attack_s`: the supply's fall time when the draw rises
    Loaded {
        order: f64,
        attack_s: f64,
    },
}

/// A speaker as the power stage's load: Z(s) = Re + (s L || Rx) + a motional parallel resonance of resistance Rm
/// at fm with quality Qm; the tubes' source resistance rp and the nominal resistance rn the stage is rated into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speaker {
    pub re: f64,
    pub l: f64,
    pub rx: f64,
    pub rm: f64,
    pub fm: f64,
    pub qm: f64,
    pub rp: f64,
    pub rn: f64,
}

impl Speaker {
    /// The load's H(s) = (Z || rp) / (rn || rp) as (numerator, denominator) coefficients of s^0..s^3.
    fn polynomials(&self) -> ([f64; 4], [f64; 4]) {
        let wm = std::f64::consts::TAU * self.fm;
        let bw = wm / self.qm;
        let e = self.rx / self.l; // the coil's corner (rad/s)
        // Z = N / D, D = (s^2 + bw s + wm^2)(s + e); N = Re D + Rx s (s^2 + bw s + wm^2) + Rm bw s (s + e)
        let m = [wm * wm, bw, 1.0];
        let d = [m[0] * e, m[0] + m[1] * e, m[1] + m[2] * e, m[2]];
        let n = [
            self.re * d[0],
            self.re * d[1] + self.rx * m[0] + self.rm * bw * e,
            self.re * d[2] + self.rx * m[1] + self.rm * bw,
            self.re * d[3] + self.rx * m[2],
        ];
        // Z rp / (Z + rp) / nominal = N rp / (nominal (N + rp D))
        let nominal = self.rn * self.rp / (self.rn + self.rp);
        (n.map(|v| v * self.rp / nominal), [0, 1, 2, 3].map(|k| n[k] + self.rp * d[k]))
    }
    /// The bilinear transform at `fs`: (b, a) with a[0] = 1.
    pub fn digital(&self, fs: f64) -> ([f64; 4], [f64; 4]) {
        let (bn, an) = self.polynomials();
        // s = K (1 - z^-1) / (1 + z^-1): s^k -> K^k (1 - z^-1)^k (1 + z^-1)^(3 - k) over (1 + z^-1)^3
        const EXPAND: [[f64; 4]; 4] =
            [[1.0, 3.0, 3.0, 1.0], [1.0, 1.0, -1.0, -1.0], [1.0, -1.0, -1.0, 1.0], [1.0, -3.0, 3.0, -1.0]];
        let k = 2.0 * fs;
        let (mut b, mut a) = ([0.0; 4], [0.0; 4]);
        let mut kk = 1.0;
        for p in 0..4 {
            for i in 0..4 {
                b[i] += bn[p] * kk * EXPAND[p][i];
                a[i] += an[p] * kk * EXPAND[p][i];
            }
            kk *= k;
        }
        let a0 = a[0];
        (b.map(|v| v / a0), a.map(|v| v / a0))
    }
}

/// The power stage's parts and choices (ours per circuit; see circuits.rs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerParts {
    pub law: PowerLaw,
    /// the phase inverter's voltage gain
    pub inverter_gain: f64,
    /// the output tubes' grid bias (V): the inverter's swing that drives one tube to cutoff
    pub bias_volts: f64,
    /// the class AB idle point (fraction of the bias)
    pub idle: f64,
    /// the feedback loop gain beta
    pub feedback: f64,
    pub presence_hz: f64,
    pub resonance_hz: f64,
    /// supply: rectifier and winding resistance (ohm), reservoir capacitance (F), B+ (V), full-power current (A)
    pub r_supply: f64,
    pub c_supply: f64,
    pub b_plus: f64,
    pub i_full: f64,
    /// output transformer band (Hz)
    pub ot_low_hz: f64,
    pub ot_high_hz: f64,
}

impl PowerParts {
    pub fn sag_depth(&self) -> f64 {
        self.r_supply * self.i_full / self.b_plus
    }
    pub fn sag_seconds(&self) -> f64 {
        self.r_supply * self.c_supply
    }
}

const KNEE: f32 = 0.1;

/// Each knot stores grid drive and the corresponding difference in plate currents.
pub(super) struct PowerCurve {
    knots: Vec<(f32, f32)>,
}

impl PowerCurve {
    pub fn new(parts: &PowerParts) -> Self {
        let idle = parts.idle;
        let (knee, scale) = match parts.law {
            PowerLaw::Classic => (f64::from(KNEE), f64::from(push_pull_scale(idle as f32))),
            PowerLaw::Loaded { .. } => (0.0, (1.0 + idle).powf(-1.5)),
        };
        let current = |v: f64| (0.5 * (v + v.hypot(knee))).powf(1.5);
        // The closely spaced knots around idle preserve small signals. The outer
        // knots cover the largest plate swing with the master fully open.
        let knots = (-8192..=8192)
            .map(|i| {
                let drive = (i as f64 * 0.001).sinh();
                (drive as f32, (scale * (current(idle + drive) - current(idle - drive))) as f32)
            })
            .collect();
        Self { knots }
    }
}

/// Normalising the slope at idle preserves the small-signal gain.
fn push_pull_scale(idle: f32) -> f32 {
    let r = (idle * idle + KNEE * KNEE).sqrt();
    let s = 0.5 * (idle + r);
    1.0 / (1.5 * s.sqrt() * (1.0 + idle / r))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Power {
    /// Loaded law: the saturation order (0: Classic), the supply's attack per sample
    order: f32,
    attack: f32,
    /// the speaker's load, transposed direct form (b, a with a0 = 1) and its state - in f64: its poles sit near
    /// z = 1 at the oversampled rate, where f32 coefficients of a third-order direct form misplace them (a 75 Hz
    /// ring of -70 dBFS on silence)
    load_b: [f64; 4],
    load_a: [f64; 4],
    load_z: [f64; 3],
    drive: f32,
    idle: f32,
    scale: f32,
    beta: f32,
    g_pres: f32,
    g_res: f32,
    presence: f32,
    resonance: f32,
    depth: f32,
    sag_rate: f32,
    ot_hp: f32,
    ot_lp: f32,
    // state
    cell: usize,
    cell_step: isize,
    s_pres: f32,
    s_res: f32,
    sag: f32,
    z_hp: f32,
    z_lp: f32,
}

impl Power {
    pub fn new(parts: &PowerParts, fs: f64) -> Self {
        let (order, attack, scale) = match parts.law {
            PowerLaw::Classic => (0.0, 0.0, push_pull_scale(parts.idle as f32)),
            // full drive (u = 1, the other tube cut off) gives 1
            PowerLaw::Loaded { order, attack_s } => (
                order as f32,
                (1.0 - (-1.0 / (fs * attack_s)).exp()) as f32,
                (1.0 / (1.0 + parts.idle).powf(1.5)) as f32,
            ),
        };
        Self {
            order,
            attack,
            cell: 8192,
            load_b: [1.0, 0.0, 0.0, 0.0],
            load_a: [1.0, 0.0, 0.0, 0.0],
            drive: (parts.inverter_gain / parts.bias_volts) as f32,
            idle: parts.idle as f32,
            scale,
            beta: parts.feedback as f32,
            g_pres: one_pole(parts.presence_hz, fs),
            g_res: one_pole(parts.resonance_hz, fs),
            depth: parts.sag_depth() as f32,
            sag_rate: (1.0 - (-1.0 / (fs * parts.sag_seconds())).exp()) as f32,
            ot_hp: one_pole(parts.ot_low_hz, fs),
            ot_lp: one_pole(parts.ot_high_hz, fs),
            ..Default::default()
        }
    }
    pub fn set_knobs(&mut self, presence: f32, resonance: f32) {
        self.presence = presence;
        self.resonance = resonance;
    }
    /// The speaker the stage pushes into (Loaded law; None: the nominal resistor). Off the audio path's hot loop:
    /// called when the cabinet changes; the load's memory restarts.
    pub fn set_load(&mut self, load: ([f64; 4], [f64; 4])) {
        if self.order > 0.0 {
            (self.load_b, self.load_a) = load;
        }
        self.load_z = [0.0; 3];
    }
    pub fn reset(&mut self) {
        *self = Self {
            cell: 8192,
            cell_step: 0,
            s_pres: 0.0,
            s_res: 0.0,
            sag: 0.0,
            z_hp: 0.0,
            z_lp: 0.0,
            load_z: [0.0; 3],
            ..*self
        };
    }
    pub fn flush_tail(&mut self) {
        for value in [&mut self.s_pres, &mut self.s_res, &mut self.sag, &mut self.z_hp, &mut self.z_lp] {
            *value = super::flush(*value);
        }
        for value in &mut self.load_z {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }

    /// The supply as a fraction of its idle voltage.
    pub fn supply(&self) -> f32 {
        1.0 - self.depth * self.sag
    }

    /// The supply limits the voltage across the speaker.
    #[inline]
    fn plate_voltage(&self, d: f32, s: f32) -> f32 {
        if self.order > 0.0 {
            // this sample's share of the speaker's response plus its memory, against the plates' knee
            let v = (self.load_b[0] * f64::from(d) + self.load_z[0]) as f32;
            let x = v / s;
            let base = if self.order >= 3.0 {
                let x2 = x * x;
                1.0 + x2 * x2
            } else {
                1.0 + x * x
            };
            let root = if self.order >= 3.0 { base.sqrt().sqrt() } else { base.sqrt() };
            return v / root;
        }
        // tanh by Lambert's continued fraction to the 7th order (|error| < 1e-4 up to |z| = 4.9, flat
        // to 1e-4 beyond)
        let z = (d / s).clamp(-4.9, 4.9);
        let z2 = z * z;
        let t = (z * (135_135.0 + z2 * (17_325.0 + z2 * (378.0 + z2)))
            / (135_135.0 + z2 * (62_370.0 + z2 * (3_150.0 + z2 * 28.0))))
            .clamp(-1.0, 1.0);
        s * t
    }

    /// One sample at the oversampled rate: `x` volts from the preamp after the master volume.
    #[inline]
    pub fn process(&mut self, x: f32, curve: &PowerCurve) -> f32 {
        let u0 = x * self.drive;
        let s = self.supply();
        let (p, r) = (self.presence, self.resonance);
        let c = (1.0 - p * (1.0 - self.g_pres) - r * self.g_res).max(0.0);
        let k = p * (1.0 - self.g_pres) * self.s_pres - r * (1.0 - self.g_res) * self.s_res;
        let (bc, target) = (self.beta * c, u0 - self.beta * k);
        // Feedback moves each knot's input from u to u + bc*y. This mapping
        // stays monotone as the supply sags and the speaker rings. Interpolating
        // between the two adjacent knots needs no iterative circuit solve.
        let knots = &curve.knots;
        let at = |index: usize| {
            let (u, current) = knots[index];
            let y = self.plate_voltage(current, s);
            (u + bc * y, y)
        };
        // Adjacent oversampled samples usually cross a similar number of knots.
        // Start there, then expand the bracket if a hard pick transient needs it.
        let last = knots.len() - 1;
        let mut left = self.cell.saturating_add_signed(self.cell_step).min(last - 1);
        let mut right = left + 1;
        let (mut low, mut high) = (at(left), at(right));
        let mut stride = 1;
        while target < low.0 && left != 0 {
            right = left;
            high = low;
            left = left.saturating_sub(stride);
            low = at(left);
            stride *= 2;
        }
        while target > high.0 && right < last {
            left = right;
            low = high;
            right = (right + stride).min(last);
            high = at(right);
            stride *= 2;
        }
        while right - left > 1 {
            let mid = (left + right) / 2;
            let point = at(mid);
            if point.0 < target {
                left = mid;
                low = point;
            } else {
                right = mid;
                high = point;
            }
        }
        self.cell_step = left as isize - self.cell as isize;
        self.cell = left;
        let fraction = ((target - low.0) / (high.0 - low.0).max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
        let y = low.1 + fraction * (high.1 - low.1);
        let v = (y - self.s_pres) * self.g_pres;
        self.s_pres += 2.0 * v;
        let v = (y - self.s_res) * self.g_res;
        self.s_res += 2.0 * v;
        if self.order > 0.0 {
            // the load's memory takes this sample's current; the supply follows the tubes' summed current
            let u = knots[left].0 + fraction * (knots[right].0 - knots[left].0);
            let d = f64::from(knots[left].1 + fraction * (knots[right].1 - knots[left].1));
            let lin = self.load_b[0] * d + self.load_z[0];
            self.load_z[0] = self.load_b[1] * d - self.load_a[1] * lin + self.load_z[1];
            self.load_z[1] = self.load_b[2] * d - self.load_a[2] * lin + self.load_z[2];
            self.load_z[2] = self.load_b[3] * d - self.load_a[3] * lin;
            let (a, b) = ((self.idle + u).max(0.0), (self.idle - u).max(0.0));
            // the tubes cannot draw more than the supply can give: past four times the full-power current (an
            // overdriven grid, u > 2.5) the draw stays there (the supply would otherwise fall through zero)
            let draw = (self.scale * (a * a.sqrt() + b * b.sqrt())).min(4.0);
            self.sag += (draw - self.sag) * if draw > self.sag { self.attack } else { self.sag_rate };
        } else {
            // the supply's draw follows |y| through R C
            self.sag += (y.abs() - self.sag) * self.sag_rate;
        }
        // output transformer: one-pole high-pass and low-pass
        let v = (y - self.z_hp) * self.ot_hp;
        let lp = v + self.z_hp;
        self.z_hp = lp + v;
        let hp = y - lp;
        let v = (hp - self.z_lp) * self.ot_lp;
        let out = v + self.z_lp;
        self.z_lp = out + v;
        out
    }
}
