//! This passive tone stack uses the third-order circuit model from Yeh and Smith's
//! DAFx-06 paper on the '59 Bassman. The bilinear transform at the oversampled
//! rate maps the component values and pot positions into digital coefficients.
//! Double precision keeps the low-frequency poles stable at high sample rates.

/// Component values of a stack (ohms, farads): R1 treble pot, R2 bass pot, R3 middle pot, R4 slope resistor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StackParts {
    pub r1: f64,
    pub r2: f64,
    pub r3: f64,
    pub r4: f64,
    pub c1: f64,
    pub c2: f64,
    pub c3: f64,
}

/// The bass pot's log taper. The paper says only that the bass control "is swept logarithmically"; the curve
/// l = exp(3.4 (bass - 1)) is the one the Guitarix project's tone stack gives it (tonestacks.lib in the Faust
/// libraries).
pub fn bass_taper(bass: f64) -> f64 {
    (3.4 * (bass.clamp(0.0, 1.0) - 1.0)).exp()
}

impl StackParts {
    /// H(s) = (b1 s + b2 s^2 + b3 s^3) / (1 + a1 s + a2 s^2 + a3 s^3) at pot positions t (treble), m (middle),
    /// l (bass, already tapered): returns ([0, b1, b2, b3], [1, a1, a2, a3]).
    pub fn analog(&self, t: f64, m: f64, l: f64) -> ([f64; 4], [f64; 4]) {
        let StackParts { r1, r2, r3, r4, c1, c2, c3 } = *self;
        let b1 = t * c1 * r1 + m * c3 * r3 + l * (c1 * r2 + c2 * r2) + (c1 * r3 + c2 * r3);
        let b2 = t * (c1 * c2 * r1 * r4 + c1 * c3 * r1 * r4) - m * m * (c1 * c3 * r3 * r3 + c2 * c3 * r3 * r3)
            + m * (c1 * c3 * r1 * r3 + c1 * c3 * r3 * r3 + c2 * c3 * r3 * r3)
            + l * (c1 * c2 * r1 * r2 + c1 * c2 * r2 * r4 + c1 * c3 * r2 * r4)
            + l * m * (c1 * c3 * r2 * r3 + c2 * c3 * r2 * r3)
            + (c1 * c2 * r1 * r3 + c1 * c2 * r3 * r4 + c1 * c3 * r3 * r4);
        let ccc = c1 * c2 * c3;
        let b3 = l * m * (ccc * r1 * r2 * r3 + ccc * r2 * r3 * r4) - m * m * (ccc * r1 * r3 * r3 + ccc * r3 * r3 * r4)
            + m * (ccc * r1 * r3 * r3 + ccc * r3 * r3 * r4)
            + t * ccc * r1 * r3 * r4
            - t * m * ccc * r1 * r3 * r4
            + t * l * ccc * r1 * r2 * r4;
        let a1 = (c1 * r1 + c1 * r3 + c2 * r3 + c2 * r4 + c3 * r4) + m * c3 * r3 + l * (c1 * r2 + c2 * r2);
        let a2 = m * (c1 * c3 * r1 * r3 - c2 * c3 * r3 * r4 + c1 * c3 * r3 * r3 + c2 * c3 * r3 * r3)
            + l * m * (c1 * c3 * r2 * r3 + c2 * c3 * r2 * r3)
            - m * m * (c1 * c3 * r3 * r3 + c2 * c3 * r3 * r3)
            + l * (c1 * c2 * r2 * r4 + c1 * c2 * r1 * r2 + c1 * c3 * r2 * r4 + c2 * c3 * r2 * r4)
            + (c1 * c2 * r1 * r4
                + c1 * c3 * r1 * r4
                + c1 * c2 * r3 * r4
                + c1 * c2 * r1 * r3
                + c1 * c3 * r3 * r4
                + c2 * c3 * r3 * r4);
        let a3 = l * m * (ccc * r1 * r2 * r3 + ccc * r2 * r3 * r4) - m * m * (ccc * r1 * r3 * r3 + ccc * r3 * r3 * r4)
            + m * (ccc * r3 * r3 * r4 + ccc * r1 * r3 * r3 - ccc * r1 * r3 * r4)
            + l * ccc * r1 * r2 * r4
            + ccc * r1 * r3 * r4;
        ([0.0, b1, b2, b3], [1.0, a1, a2, a3])
    }

    /// The bilinear transform (s = 2 fs (1 - 1/z) / (1 + 1/z)) of [`Self::analog`], normalised to A0 = 1.
    pub fn digital(&self, treble: f64, middle: f64, bass: f64, fs: f64) -> ([f64; 4], [f64; 3]) {
        let (b, a) = self.analog(treble.clamp(0.0, 1.0), middle.clamp(0.0, 1.0), bass_taper(bass));
        let c = 2.0 * fs;
        let bl = |p: [f64; 4]| {
            let (p0, p1, p2, p3) = (p[0], p[1] * c, p[2] * c * c, p[3] * c * c * c);
            [p0 + p1 + p2 + p3, 3.0 * p0 + p1 - p2 - 3.0 * p3, 3.0 * p0 - p1 - p2 + 3.0 * p3, p0 - p1 + p2 - p3]
        };
        let (bz, az) = (bl(b), bl(a));
        let n = 1.0 / az[0];
        ([bz[0] * n, bz[1] * n, bz[2] * n, bz[3] * n], [az[1] * n, az[2] * n, az[3] * n])
    }
}

/// The running digital stack.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToneStack {
    b: [f64; 4],
    a: [f64; 3],
    z: [f64; 3],
}

impl ToneStack {
    pub fn set(&mut self, parts: &StackParts, treble: f64, middle: f64, bass: f64, fs: f64) {
        (self.b, self.a) = parts.digital(treble, middle, bass, fs);
    }
    pub fn flush_tail(&mut self) {
        for value in &mut self.z {
            if value.abs() < 1e-30 {
                *value = 0.0;
            }
        }
    }
    pub fn reset(&mut self) {
        self.z = [0.0; 3];
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = f64::from(x);
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y + self.z[2];
        self.z[2] = self.b[3] * x - self.a[2] * y;
        y as f32
    }
}
