//! Triode gain stages: Koren's 12AX7, the operating points of a chain of stages on one decoupled supply, the
//! load-line curve of each stage tabulated off the audio thread, and the per-sample grid network (coupling
//! capacitor, grid leak, grid conduction and blocking, Miller pole, cathode bypass shelf).

/// Koren's published 12AX7 constants (N. Koren, "Improved vacuum tube models for SPICE simulations", Glass Audio
/// 8(5), 1996, p. 18; the 12AX7 row of its Table 1, as Koren's own normankoren.com prints it): mu, ex, kg1, kp,
/// kvb.
pub const MU: f64 = 100.0;
pub const EX: f64 = 1.4;
pub const KG1: f64 = 1060.0;
pub const KP: f64 = 600.0;
pub const KVB: f64 = 300.0;
/// 12AX7 grid-cathode and grid-plate capacitances of the bare valve, each section, no shield: "input" 1.6 pF and
/// "grid to plate" 1.7 pF in General Electric's sheet ET-T509B (6-53) and in RCA's manual RC-29. Koren's table
/// has 2.3 pF and 2.4 pF because he adds 0.7 pF for the socket and its leads; these are the valve alone.
pub const C_GK: f64 = 1.6e-12;
pub const C_GP: f64 = 1.7e-12;

/// Koren's plate current (A) of a 12AX7 at grid-cathode `vgk` and plate-cathode `vpk` volts:
/// E1 = (Vpk / kp) ln(1 + exp(kp (1/mu + Vgk / sqrt(kvb + Vpk^2)))), Ip = (E1^ex / kg1) (1 + sgn E1).
pub fn plate_current(vgk: f64, vpk: f64) -> f64 {
    if vpk <= 0.0 {
        return 0.0;
    }
    let a = KP * (1.0 / MU + vgk / (KVB + vpk * vpk).sqrt());
    // ln(1 + e^a), written so that a large a does not overflow
    let soft = if a > 30.0 { a + (-a).exp().ln_1p() } else { a.exp().ln_1p() };
    let e1 = vpk / KP * soft;
    if e1 > 0.0 { 2.0 * e1.powf(EX) / KG1 } else { 0.0 }
}

/// The parts of one stage, in ohms and farads.
#[derive(Clone, Copy, Debug)]
pub struct StageParts {
    pub r_plate: f64,
    pub r_cathode: f64,
    /// the cathode bypass capacitor; 0 = unbypassed (the stage degenerates)
    pub c_cathode: f64,
    /// the coupling capacitor in front of the grid; 0 = the input stage (fed directly through its stopper)
    pub c_couple: f64,
    /// the grid leak (or the pot that serves as one) to ground
    pub r_leak: f64,
    /// the grid stopper
    pub r_stop: f64,
    /// the decoupling resistor between this stage's supply node and the next one toward the supply
    pub r_decouple: f64,
    /// what the plate drives at audio frequencies (the next grid leak, the tone stack, the inverter)
    pub r_load: f64,
    /// a fixed divider in front of the grid (mixing resistors), 1 = none
    pub divider: f64,
}

/// A stage's solved operating point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OperatingPoint {
    /// the supply node it hangs from (V)
    pub node: f64,
    /// quiescent plate current (A), plate and cathode voltages (V)
    pub ip: f64,
    pub vp: f64,
    pub vk: f64,
    /// the triode's own plate resistance at the point (ohm)
    pub r_internal: f64,
    /// small-signal voltage gain grid -> plate (magnitude) with the AC load
    pub gain: f64,
}

/// The DC point of one stage on `node` volts: Ip from Vs = Vp + Ip (Rp + Rk), Vgk = -Ip Rk (grid at 0 V DC).
fn stage_point(node: f64, s: &StageParts) -> f64 {
    let (mut lo, mut hi) = (0.0, node / (s.r_plate + s.r_cathode));
    for _ in 0..200 {
        let ip = 0.5 * (lo + hi);
        let vk = ip * s.r_cathode;
        let vp = node - ip * s.r_plate;
        if plate_current(-vk, vp - vk) > ip { lo = ip } else { hi = ip }
    }
    0.5 * (lo + hi)
}

/// All stages' operating points solved together: the supply feeds the LAST stage's node first, each decoupling
/// resistor k carries the current of stages 0..=k (the input stage sits at the end of the chain, the most filtered
/// node). Solved by a damped fixed point of node voltages and currents (converges in a few dozen sweeps).
pub fn operating_points(supply: f64, stages: &[StageParts]) -> Vec<OperatingPoint> {
    let n = stages.len();
    let mut current = vec![0.5e-3; n];
    let mut nodes = vec![supply; n];
    for _ in 0..400 {
        let mut v = supply;
        for k in (0..n).rev() {
            v -= stages[k].r_decouple * current[..=k].iter().sum::<f64>();
            nodes[k] = v;
        }
        let mut moved = 0.0f64;
        for k in 0..n {
            let ip = stage_point(nodes[k], &stages[k]);
            moved = moved.max((ip - current[k]).abs());
            current[k] = 0.5 * (current[k] + ip);
        }
        if moved < 1e-13 {
            break;
        }
    }
    (0..n)
        .map(|k| {
            let s = &stages[k];
            let ip = stage_point(nodes[k], s);
            let (vp, vk) = (nodes[k] - ip * s.r_plate, ip * s.r_cathode);
            let h = 1e-4;
            let gm = (plate_current(-vk + h, vp - vk) - plate_current(-vk - h, vp - vk)) / (2.0 * h);
            let gp = (plate_current(-vk, vp - vk + h) - plate_current(-vk, vp - vk - h)) / (2.0 * h);
            let r_internal = 1.0 / gp;
            let mu = gm * r_internal;
            let r_ac = parallel(s.r_plate, s.r_load);
            let zk = if s.c_cathode > 0.0 { 0.0 } else { s.r_cathode };
            let gain = mu * r_ac / (r_internal + r_ac + (mu + 1.0) * zk);
            OperatingPoint { node: nodes[k], ip, vp, vk, r_internal, gain }
        })
        .collect()
}

pub fn parallel(a: f64, b: f64) -> f64 {
    a * b / (a + b)
}

/// Points of each stage's tabulated curve.
pub const CURVE_POINTS: usize = 1024;

/// One stage's plate swing (V, relative to the quiescent plate) against its grid voltage (V, relative to ground,
/// the DC grid being 0 V): the load-line solution with the AC load Rp || r_load, the cathode held by its bypass
/// capacitor (bypassed) or following the current (unbypassed). Built off the audio thread.
///
/// Read by cubic Hermite interpolation through the exact values AND exact slopes at the points: the curve and its
/// slope are continuous across points (linear interpolation put a slope step at every point; a small swing
/// crossing one made high harmonics that folded at the 4x rate, louder relative to the signal the smaller the
/// signal). One point sits at vg = 0 and the position inside a cell is taken from vg itself (not from vg - lo):
/// a small swing keeps its full relative precision in f32.
#[derive(Clone, Debug)]
pub struct Curve {
    pub lo: f32,
    pub hi: f32,
    inv_step: f32,
    /// the index of the point at vg = 0
    zero: i32,
    /// per cell: value, slope x step, and the cubic's two upper coefficients
    cells: Vec<[f32; 4]>,
    /// the antiderivative at each cell's left point (V^2, zero at vg = 0) and the step (V), for the
    /// antiderivative anti-aliasing of [`Curve::averaged`]
    integral: Vec<f64>,
    step: f64,
}

/// The exact load-line solution of one stage at grid voltage `vg` (what the table holds).
pub fn plate_swing(s: &StageParts, op: &OperatingPoint, vg: f64) -> f64 {
    let r_ac = parallel(s.r_plate, s.r_load);
    let bypassed = s.c_cathode > 0.0;
    // f(ip) = koren(vgk(ip), vpk(ip)) - ip falls as ip rises
    let at = |ip: f64| {
        let vk = if bypassed { op.vk } else { ip * s.r_cathode };
        let vp = op.vp - r_ac * (ip - op.ip);
        plate_current(vg - vk, vp - vk) - ip
    };
    let (mut lo, mut hi) = (0.0, op.ip + (op.vp - op.vk) / r_ac);
    if at(lo) <= 0.0 {
        return r_ac * op.ip;
    }
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if at(mid) > 0.0 { lo = mid } else { hi = mid }
    }
    -r_ac * (0.5 * (lo + hi) - op.ip)
}

impl Curve {
    pub fn build(s: &StageParts, op: &OperatingPoint) -> Self {
        let (lo, hi) = (-(op.vk + 2.0 * op.node / MU + 3.0), op.vk + 8.0);
        let step = (hi - lo) / (CURVE_POINTS - 1) as f64;
        let zero = (-lo / step).round() as i32;
        let at = |j: usize| (j as f64 - f64::from(zero)) * step;
        // slope by a central difference far inside the cell (the solution is smooth; 80 bisections leave ~1e-17 A)
        let h = 1e-3 * step;
        let points: Vec<(f64, f64)> = (0..CURVE_POINTS)
            .map(|j| {
                let v = at(j);
                (plate_swing(s, op, v), (plate_swing(s, op, v + h) - plate_swing(s, op, v - h)) / (2.0 * h) * step)
            })
            .collect();
        let cells = points
            .windows(2)
            .map(|w| {
                let ((p0, m0), (p1, m1)) = (w[0], w[1]);
                [p0 as f32, m0 as f32, (3.0 * (p1 - p0) - 2.0 * m0 - m1) as f32, (2.0 * (p0 - p1) + m0 + m1) as f32]
            })
            .collect();
        let mut curve = Self {
            lo: at(0) as f32,
            hi: at(CURVE_POINTS - 1) as f32,
            inv_step: (1.0 / step) as f32,
            zero,
            cells,
            integral: vec![0.0; CURVE_POINTS - 1],
            step,
        };
        // integral of each cell's cubic over the whole cell, summed outward from the point at vg = 0
        let whole = |c: &[f32; 4]| {
            step * (f64::from(c[0]) + f64::from(c[1]) / 2.0 + f64::from(c[2]) / 3.0 + f64::from(c[3]) / 4.0)
        };
        let z = zero as usize;
        for c in z + 1..CURVE_POINTS - 1 {
            curve.integral[c] = curve.integral[c - 1] + whole(&curve.cells[c - 1]);
        }
        for c in (0..z.min(CURVE_POINTS - 1)).rev() {
            curve.integral[c] = curve.integral[c + 1] - whole(&curve.cells[c]);
        }
        curve
    }
    /// The cell of `vg` and the position inside it (exact inside the range; 1 at the clamped top end).
    #[inline]
    fn locate(&self, vg: f32) -> (usize, f32) {
        let t = vg.clamp(self.lo, self.hi) * self.inv_step;
        let cell = ((t.floor() as i32 + self.zero).max(0) as usize).min(CURVE_POINTS - 2);
        (cell, t - (cell as i32 - self.zero) as f32)
    }
    /// The antiderivative of the curve at `vg` (V^2, zero at vg = 0; beyond the table's ends the curve is held).
    #[inline]
    fn antiderivative(&self, vg: f64) -> f64 {
        // the position in f64: divided by a small step of vg, an f32 position error would be the loudest error
        let v = vg.clamp(f64::from(self.lo), f64::from(self.hi));
        let t = v / self.step;
        let cell = ((t.floor() as i32 + self.zero).max(0) as usize).min(CURVE_POINTS - 2);
        let f64v = t - f64::from(cell as i32 - self.zero);
        let [p, m, c2, c3] = self.cells[cell].map(f64::from);
        let inside =
            self.integral[cell] + self.step * f64v * (p + f64v * (m / 2.0 + f64v * (c2 / 3.0 + f64v * c3 / 4.0)));
        // held value times the distance past either end
        if vg < f64::from(self.lo) || vg > f64::from(self.hi) {
            inside + (vg - v) * f64::from(self.at(vg as f32))
        } else {
            inside
        }
    }
    /// First-order antiderivative anti-aliasing (Parker, Zavalishin & Le Bivic, "Reducing the aliasing of
    /// nonlinear waveshaping using continuous-time convolution", DAFx-16, Brno 2016; its rectangular kernel): the
    /// curve's mean over the straight segment from the previous grid sample to this one, (F(v) - F(v_prev)) /
    /// (v - v_prev). A hard knee crossed between two samples gives its exact segment mean instead of a sampled
    /// corner; the cost, for a small signal, is that of the mean of two neighbouring samples (the paper's equation
    /// 17): half a sample of delay at the oversampled rate and a gentle top roll-off (-0.47 dB at 20 kHz at four
    /// times 48 kHz).
    #[inline]
    pub fn averaged(&self, st: &mut StageState, vg: f32) -> f32 {
        if st.wide {
            // the measured circuits: the grid voltage as the wide path left it, the previous one kept in f64
            let v = st.vg_w;
            let big = self.antiderivative(v);
            let dv = v - st.f_prev_v;
            let y = if dv.abs() > 1e-5 {
                ((big - st.f_curve) / dv) as f32
            } else {
                self.at((0.5 * (v + st.f_prev_v)) as f32)
            };
            st.f_prev_v = v;
            st.f_curve = big;
            return y;
        }
        let big = self.antiderivative(f64::from(vg));
        let dv = f64::from(vg) - f64::from(st.v_curve);
        let y = if dv.abs() > 1e-5 { ((big - st.f_curve) / dv) as f32 } else { self.at(0.5 * (vg + st.v_curve)) };
        st.v_curve = vg;
        st.f_curve = big;
        y
    }
    #[inline]
    pub fn at(&self, vg: f32) -> f32 {
        let (cell, f) = self.locate(vg);
        let [p, m, c2, c3] = self.cells[cell];
        p + f * (m + f * (c2 + f * c3))
    }
}

/// A TPT one-pole low-pass coefficient G = g / (1 + g), g = tan(pi f / fs).
pub fn one_pole(hz: f64, fs: f64) -> f32 {
    let g = (std::f64::consts::PI * hz.min(0.49 * fs) / fs).tan();
    (g / (1.0 + g)) as f32
}

/// Grid current law (A) at grid-cathode `vgk`: i = (u + sqrt(u^2 + a^2)) / (2 r), u = vgk - V_on - a hyperbolic
/// diode knee at V_on = -0.1 V, width a = 20 mV, about 1/r above it (2 kOhm grid-cathode resistance) and tens of
/// nanoamperes at the usual bias. The 2 kOhm is the RGI of Koren's 12AX7 (the same Table 1), which he calls a
/// rough estimate; where conduction starts and how wide the knee is are our own choice of a grid that begins to
/// conduct a little below the cathode, not checked against a measured grid-current curve. With this law the grid
/// node has a closed-form solution (one square root), see [`StageCoefs::grid`].
const GRID_ON: f64 = -0.1;
const GRID_A: f64 = 0.02;
const GRID_R: f64 = 2000.0;

/// The runtime coefficients of one stage at the oversampled rate (from its parts and operating point).
#[derive(Clone, Copy, Debug, Default)]
pub struct StageCoefs {
    divider: f32,
    /// T / (2 Cc); 0 = no coupling capacitor
    half_t_over_c: f32,
    miller: f32,
    /// cathode shelf: y = x - depth * LP(x)
    shelf_g: f32,
    shelf_depth: f32,
    /// the grid node's closed form v = w lin + e(d), d = w / R_eq - A c0 (see [`StageCoefs::grid`])
    inv_r_eq: f64,
    a_c0: f64,
    lin: f32,
    q: f64,
    c3: f64,
    /// below this d the knee is far (e smooth, |q d| > 4 sqrt(c3), about 0.5 V below conduction; the resting grid
    /// sits beyond it): the segment mean is taken as the midpoint
    /// value there (equal to second order), the antiderivative only near and in conduction
    d_far: f64,
    pub noise: f32,
    /// the measured circuits' stages: the grid node and the curve's input carried in f64 ([`StageCoefs::grid`])
    pub wide: bool,
    /// the measured circuits' grid law (with `wide`): conduction from `knee_on` volts on passes `knee_share` of the
    /// overshoot, the rest charges the coupling capacitor (per sample `knee_charge` of it shifts the bias) which
    /// leaks back by `knee_leak` a sample; knee_share = 0: the diode law above
    knee_on: f64,
    knee_share: f64,
    knee_charge: f64,
    knee_leak: f64,
}

/// The per-sample state of one stage.
#[derive(Clone, Copy, Debug, Default)]
pub struct StageState {
    v_cap: f32,
    i_prev: f32,
    miller: f32,
    shelf: f32,
    /// the previous curve input and the antiderivative there (anti-aliasing)
    v_curve: f32,
    f_curve: f64,
    /// the previous grid drive w, its d and the conduction part's antiderivative there (NaN: not computed)
    w_prev: f32,
    d_prev: f64,
    e_prev: f64,
    /// the wide (f64) path's own state: capacitor, current, previous drive, Miller and shelf memories, the grid
    /// voltage handed to the curve
    wide: bool,
    v_cap_w: f64,
    i_prev_w: f64,
    w_prev_w: f64,
    miller_w: f64,
    shelf_w: f64,
    vg_w: f64,
    f_prev_v: f64,
    shift: f64,
}

impl StageState {
    pub fn flush_tail(&mut self) {
        for value in
            [&mut self.v_cap, &mut self.i_prev, &mut self.miller, &mut self.shelf, &mut self.v_curve, &mut self.w_prev]
        {
            *value = super::flush(*value);
        }
        for value in [
            &mut self.f_curve,
            &mut self.d_prev,
            &mut self.e_prev,
            &mut self.v_cap_w,
            &mut self.i_prev_w,
            &mut self.w_prev_w,
            &mut self.miller_w,
            &mut self.shelf_w,
            &mut self.vg_w,
            &mut self.f_prev_v,
            &mut self.shift,
        ] {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
}

impl StageCoefs {
    /// `r_source`: the resistance driving the stage's coupling network (the previous plate's output resistance
    /// plus the grid stopper, or the stopper alone at the input). `noise_r` > 0: thermal noise of that resistance.
    pub fn new(s: &StageParts, op: &OperatingPoint, r_source: f64, fs: f64, noise_r: f64) -> Self {
        let t = 1.0 / fs;
        let half = if s.c_couple > 0.0 { t / (2.0 * s.c_couple) } else { 0.0 };
        let r_eq = r_source + half;
        let r_thevenin = parallel(r_source, s.r_leak);
        let c_in = C_GK + C_GP * (1.0 + op.gain);
        let miller_hz = 1.0 / (std::f64::consts::TAU * r_thevenin * c_in);
        let (shelf_g, shelf_depth) = if s.c_cathode > 0.0 {
            // Zk = Rk || 1/(s Ck); A(s)/A(inf) = Rx / (Rx + Zk), Rx = (rp + Rac) / (mu + 1): DC gain Rx/(Rx+Rk),
            // pole at 1 / (Ck (Rk || Rx)), zero at 1 / (Ck Rk).
            let mu = MU;
            let rx = (op.r_internal + parallel(s.r_plate, s.r_load)) / (mu + 1.0);
            let dc = rx / (rx + s.r_cathode);
            let pole = 1.0 / (std::f64::consts::TAU * s.c_cathode * parallel(s.r_cathode, rx));
            (one_pole(pole, fs), (1.0 - dc) as f32)
        } else {
            (0.0, 0.0)
        };
        // Johnson noise of `noise_r` over the band of the oversampled rate: sqrt(4 k T R fs/2), T = 300 K
        let noise = if noise_r > 0.0 { (4.0 * 1.380649e-23 * 300.0 * noise_r * fs / 2.0).sqrt() } else { 0.0 };
        // KCL at the grid: (w - v)/R_eq = v/R_leak + k (u + sqrt(u^2 + a^2)), u = v - c0, k = 1/(2 r), A = 1/R_eq
        // + 1/R_leak. With d = w/R_eq - A c0: d - (A + k) u = k sqrt(u^2 + a^2) (the right side >= 0), squared a
        // quadratic whose smaller root is u = [d (A + k) - k sqrt(d^2 + (A^2 + 2 A k) a^2)] / (A^2 + 2 A k).
        // Written as v = u + c0 = w / (R_eq A) + e with the conduction part e = -(q d + sqrt(q^2 d^2 + c3)),
        // q = k / (A^2 + 2 A k), c3 = k^2 a^2 / (A^2 + 2 A k): the linear divider is exact and the small e carries
        // no difference of the large d / A and c0 (that difference cost the f32 grid its precision at small
        // signals: 1.2e-7 V of rounding against a millivolt swing).
        let a = 1.0 / r_eq + 1.0 / s.r_leak;
        let k = 0.5 / GRID_R;
        let den = a * a + 2.0 * a * k;
        Self {
            divider: s.divider as f32,
            half_t_over_c: half as f32,
            miller: one_pole(miller_hz, fs),
            shelf_g,
            shelf_depth,
            inv_r_eq: 1.0 / r_eq,
            a_c0: a * (op.vk + GRID_ON),
            lin: (1.0 / (r_eq * a)) as f32,
            q: k / den,
            c3: k * k * GRID_A * GRID_A / den,
            d_far: -4.0 * (k * k * GRID_A * GRID_A / den).sqrt() / (k / den),
            noise: noise as f32,
            wide: false,
            knee_on: 0.0,
            knee_share: 0.0,
            knee_charge: 0.0,
            knee_leak: 1.0,
        }
    }

    /// The measured circuits' grid law: a grid-cathode resistance r_gk conducting from `onset` volts below the
    /// cathode (published 12AX7 grid-current curves put the start at a few tenths of a volt; 0.3 V here) - of an
    /// overshoot the grid keeps r_gk / (r_src + r_gk) (`share`), the capacitor takes the rest and charges in
    /// (r_src + r_gk) Cc (`charge_s`), leaking back through the grid leak in (r_leak + r_src) Cc (`leak_s`). Values
    /// per stage measured on the bench.
    pub fn set_knee(&mut self, vk: f64, onset: f64, share: f64, charge_s: f64, leak_s: f64, fs: f64) {
        self.knee_on = vk - onset;
        self.knee_share = share;
        self.knee_charge = 1.0 / (charge_s * fs);
        self.knee_leak = (-1.0 / (leak_s * fs)).exp();
    }

    /// The conduction part e(d) = -(q d + sqrt(q^2 d^2 + c3)), cancellation-free below conduction.
    #[inline]
    fn conduction(&self, d: f64) -> f64 {
        let qd = self.q * d;
        let m = (qd * qd + self.c3).sqrt();
        if d < 0.0 { -self.c3 / (m - qd) } else { -(qd + m) }
    }
    /// Its antiderivative: E(d) = d e(d) / 2 - c3 / (2 q) asinh(q d / sqrt(c3)) (zero at d = 0).
    #[inline]
    fn conduction_integral(&self, d: f64) -> f64 {
        0.5 * d * self.conduction(d) - self.c3 / (2.0 * self.q) * (self.q * d / self.c3.sqrt()).asinh()
    }
    /// The state of a stage at rest (no signal): the anti-aliasing memories at the resting grid drive.
    pub fn rest(&self) -> StageState {
        if self.q == 0.0 {
            return StageState::default(); // a stage the circuit does not have
        }
        StageState { d_prev: -self.a_c0, e_prev: f64::NAN, wide: self.wide, ..StageState::default() }
    }

    /// The grid voltage for an input `x` (V at the coupling network), advancing the coupling capacitor.
    /// `noise`: a unit Gaussian draw (scaled here).
    ///
    /// The grid node is a memoryless function of the drive w (the capacitor's state enters only through w), with
    /// a hard knee where the grid starts to conduct: it is anti-aliased like the plate curve (first-order
    /// antiderivative, Parker, Zavalishin & Le Bivic, DAFx-16, as in [`Curve::averaged`]): the mean of v(w) over the
    /// segment from the previous drive to this one, the linear part as the mean of the two drives and the conduction
    /// part as (E(d) - E(d_prev)) / (d - d_prev). Without it the knee was where the high-gain circuits' aliases were
    /// born.
    #[inline]
    pub fn grid(&self, st: &mut StageState, x: f32, noise: f32) -> f32 {
        if self.wide {
            return self.grid_wide(st, x, noise);
        }
        let x = x * self.divider;
        let w = x - st.v_cap - self.half_t_over_c * st.i_prev;
        let d = f64::from(w) * self.inv_r_eq - self.a_c0;
        let step = d - st.d_prev;
        let e = if d.max(st.d_prev) < self.d_far || step.abs() <= 1e-13 {
            st.e_prev = f64::NAN;
            self.conduction(0.5 * (d + st.d_prev))
        } else {
            let before = if st.e_prev.is_nan() { self.conduction_integral(st.d_prev) } else { st.e_prev };
            st.e_prev = self.conduction_integral(d);
            (st.e_prev - before) / step
        };
        let mean_w = 0.5 * (w + st.w_prev);
        (st.w_prev, st.d_prev) = (w, d);
        let vg = mean_w * self.lin + e as f32;
        if self.half_t_over_c > 0.0 {
            let i = ((f64::from(mean_w) - f64::from(vg)) * self.inv_r_eq) as f32;
            st.v_cap += self.half_t_over_c * (i + st.i_prev);
            st.i_prev = i;
        }
        let vg = vg + noise * self.noise;
        // Miller pole of the grid's input capacitance
        let v = (vg - st.miller) * self.miller;
        let lp = v + st.miller;
        st.miller = lp + v;
        // cathode bypass shelf
        if self.shelf_depth > 0.0 {
            let v = (lp - st.shelf) * self.shelf_g;
            let s = v + st.shelf;
            st.shelf = s + v;
            lp - self.shelf_depth * s
        } else {
            lp
        }
    }

    /// [`Self::grid`] in f64 (the measured circuits): their megohm grid networks put the coupling capacitor's
    /// slow memories and the 10 Hz cathode shelf where f32 rounding left a fixed floor of about 4e-8 V - at a
    /// 0.1 mV input -72 dBc of non-harmonic residue. Same law, same order.
    #[inline]
    fn grid_wide(&self, st: &mut StageState, x: f32, noise: f32) -> f32 {
        let x = f64::from(x) * f64::from(self.divider);
        let half = f64::from(self.half_t_over_c);
        let w = x - st.v_cap_w - half * st.i_prev_w;
        let d = w * self.inv_r_eq - self.a_c0;
        let step = d - st.d_prev;
        let e = if self.knee_share > 0.0 {
            0.0
        } else if d.max(st.d_prev) < self.d_far || step.abs() <= 1e-13 {
            st.e_prev = f64::NAN;
            self.conduction(0.5 * (d + st.d_prev))
        } else {
            let before = if st.e_prev.is_nan() { self.conduction_integral(st.d_prev) } else { st.e_prev };
            st.e_prev = self.conduction_integral(d);
            (st.e_prev - before) / step
        };
        let mean_w = 0.5 * (w + st.w_prev_w);
        (st.w_prev_w, st.d_prev) = (w, d);
        let vg = mean_w * f64::from(self.lin) + e;
        if half > 0.0 {
            let i = (mean_w - vg) * self.inv_r_eq;
            st.v_cap_w += half * (i + st.i_prev_w);
            st.i_prev_w = i;
        }
        let vg = vg + f64::from(noise) * f64::from(self.noise);
        let g = f64::from(self.miller);
        let v = (vg - st.miller_w) * g;
        let lp = v + st.miller_w;
        st.miller_w = lp + v;
        let out = if self.shelf_depth > 0.0 {
            let v = (lp - st.shelf_w) * f64::from(self.shelf_g);
            let s = v + st.shelf_w;
            st.shelf_w = s + v;
            lp - f64::from(self.shelf_depth) * s
        } else {
            lp
        };
        let out = if self.knee_share > 0.0 {
            let mut v = out + st.shift;
            if v > self.knee_on {
                let over = v - self.knee_on;
                v = self.knee_on + over * self.knee_share;
                st.shift -= over * self.knee_charge;
            }
            st.shift *= self.knee_leak;
            v
        } else {
            out
        };
        st.vg_w = out;
        out as f32
    }
}
