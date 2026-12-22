//! A matrix laid out for multiplying many rows at once: nearly all of the
//! network's work (41 of its 42 million multiplications a chunk) is this.
//!
//! The outputs are taken sixteen at a time, and for each sixteen the weights
//! lie in the order they are read in: sixteen for the first input, sixteen
//! for the second, and so on. Several rows go through the same sixteen
//! together, so each weight fetched is used several times and the sums of
//! one row do not wait on each other.
//!
//! Three ways of doing it, the quickest the processor has (found out when
//! the program runs): with the wide registers of AVX, multiplying and adding
//! at once (FMA) or, on older processors, one after the other; and with the
//! SSE2 every 64-bit processor has. (Left to the compiler, plain code was
//! three times slower than the first in the finished program and ten times
//! in a development build, a core and a half: it stays only to check the
//! others against, and for processors of another kind.)

/// Outputs worked out together.
const WIDE: usize = 16;

/// Sixteen weights in one line of the processor's cache.
#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Line([f32; WIDE]);

/// How the multiplying is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    #[cfg(any(test, not(target_arch = "x86_64")))]
    Plain,
    #[cfg(target_arch = "x86_64")]
    Sse2,
    #[cfg(target_arch = "x86_64")]
    Avx,
    #[cfg(target_arch = "x86_64")]
    Fma,
}

impl Way {
    /// The quickest this processor can do.
    pub(super) fn best() -> Self {
        #[cfg(target_arch = "x86_64")]
        return match (is_x86_feature_detected!("avx"), is_x86_feature_detected!("fma")) {
            (true, true) => Way::Fma,
            (true, false) => Way::Avx,
            (false, _) => Way::Sse2,
        };
        #[cfg(not(target_arch = "x86_64"))]
        Way::Plain
    }
}

#[cfg(test)]
impl Way {
    /// Every way this processor can do.
    pub(super) fn all() -> Vec<Self> {
        let mut ways = vec![Way::Plain];
        #[cfg(target_arch = "x86_64")]
        {
            ways.push(Way::Sse2);
            if is_x86_feature_detected!("avx") {
                ways.push(Way::Avx);
            }
        }
        if !ways.contains(&Way::best()) {
            ways.push(Way::best());
        }
        ways
    }
}

/// `inputs` numbers to `outputs`: a weighted sum of them and an offset each.
pub(super) struct Matrix {
    inputs: usize,
    outputs: usize,
    /// `inputs` lines for each sixteen outputs.
    lines: Vec<Line>,
    offsets: Vec<Line>,
}

impl Matrix {
    /// From weights with one row for each output, and the offsets (none:
    /// all zero).
    pub(super) fn new(weights: &[f32], offsets: &[f32], inputs: usize) -> Self {
        let outputs = weights.len() / inputs;
        assert!(outputs.is_multiple_of(WIDE) && weights.len() == inputs * outputs && (offsets.is_empty() || offsets.len() == outputs));
        let mut lines = Vec::with_capacity(inputs * outputs / WIDE);
        for sixteen in weights.chunks_exact(inputs * WIDE) {
            for input in 0..inputs {
                lines.push(Line(std::array::from_fn(|output| sixteen[output * inputs + input])));
            }
        }
        let mut lined = vec![Line([0.0; WIDE]); outputs / WIDE];
        for (line, sixteen) in lined.iter_mut().zip(offsets.chunks_exact(WIDE)) {
            line.0.copy_from_slice(sixteen);
        }
        Self { inputs, outputs, lines, offsets: lined }
    }

    /// Multiply `rows` rows of `input`, each starting `step` numbers after
    /// the one before, into the rows of `output`, one after another.
    pub(super) fn multiply(&self, way: Way, input: &[f32], step: usize, rows: usize, output: &mut [f32]) {
        // The quick way reads and writes by address: everything it touches
        // is inside the slices, or it does not start.
        assert!(rows > 0 && input.len() >= (rows - 1) * step + self.inputs && output.len() >= rows * self.outputs);
        for (index, (lines, offsets)) in self.lines.chunks_exact(self.inputs).zip(&self.offsets).enumerate() {
            let output = &mut output[index * WIDE..];
            match way {
                #[cfg(any(test, not(target_arch = "x86_64")))]
                Way::Plain => plain(lines, offsets, input, step, rows, output, self.outputs),
                // Safe, all three: the ranges are checked above, and the
                // last two are only ever chosen where the processor has them.
                #[cfg(target_arch = "x86_64")]
                Way::Sse2 => unsafe { sse2::all_rows(lines, offsets, input, step, rows, output, self.outputs) },
                #[cfg(target_arch = "x86_64")]
                Way::Avx => unsafe { avx::all_rows(lines, offsets, input, step, rows, output, self.outputs) },
                #[cfg(target_arch = "x86_64")]
                Way::Fma => unsafe { fma::all_rows(lines, offsets, input, step, rows, output, self.outputs) },
            }
        }
    }
}

/// Sixteen outputs of every row, in plain code, three rows at a time.
#[cfg(any(test, not(target_arch = "x86_64")))]
fn plain(lines: &[Line], offsets: &Line, input: &[f32], step: usize, rows: usize, output: &mut [f32], out_step: usize) {
    let mut row = 0;
    while row < rows {
        let count = (rows - row).min(3);
        let (input, output) = (&input[row * step..], &mut output[row * out_step..]);
        match count {
            3 => some_rows::<3>(lines, offsets, input, step, output, out_step),
            2 => some_rows::<2>(lines, offsets, input, step, output, out_step),
            _ => some_rows::<1>(lines, offsets, input, step, output, out_step),
        }
        row += count;
    }
}

#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline(always)]
fn some_rows<const ROWS: usize>(lines: &[Line], offsets: &Line, input: &[f32], step: usize, output: &mut [f32], out_step: usize) {
    let mut sums = [offsets.0; ROWS];
    let inputs: [&[f32]; ROWS] = std::array::from_fn(|row| &input[row * step..row * step + lines.len()]);
    for (at, line) in lines.iter().enumerate() {
        for (sum, input) in sums.iter_mut().zip(&inputs) {
            let value = input[at];
            for (sum, weight) in sum.iter_mut().zip(&line.0) {
                *sum += value * weight;
            }
        }
    }
    for (row, sum) in sums.iter().enumerate() {
        output[row * out_step..row * out_step + WIDE].copy_from_slice(sum);
    }
}

/// Lines gone through before the next rows: half of the smallest first
/// cache there is (32 KB), so that the next rows find them there.
#[cfg(target_arch = "x86_64")]
const AT_ONCE: usize = 256;

#[cfg(target_arch = "x86_64")]
mod sse2 {
    use std::arch::x86_64::{__m128, _mm_add_ps, _mm_load_ps, _mm_loadu_ps, _mm_mul_ps, _mm_set1_ps, _mm_setzero_ps, _mm_storeu_ps};

    use super::{AT_ONCE, Line, WIDE};

    /// Sixteen outputs of every row, eight of them at once for up to five
    /// rows: ten sums in the sixteen registers there are. (All sixteen for
    /// three rows leave no register to spare, and took half as long again.)
    ///
    /// # Safety
    /// `input` holds `lines.len()` numbers from `row * step` on and `output`
    /// sixteen from `row * out_step` on, for each row.
    pub(super) unsafe fn all_rows(lines: &[Line], offsets: &Line, input: &[f32], step: usize, rows: usize, output: &mut [f32], out_step: usize) {
        let turns = rows.div_ceil(5);
        for row in 0..rows {
            output[row * out_step..row * out_step + WIDE].copy_from_slice(&offsets.0);
        }
        for (part, lines) in lines.chunks(AT_ONCE).enumerate() {
            let mut row = 0;
            for turn in 0..turns {
                let count = (rows - row).div_ceil(turns - turn);
                for half in [0, WIDE / 2] {
                    unsafe {
                        let from = input.as_ptr().add(row * step + part * AT_ONCE);
                        let to = output.as_mut_ptr().add(row * out_step + half);
                        match count {
                            5 => some_rows::<5>(lines, half, from, step, to, out_step),
                            4 => some_rows::<4>(lines, half, from, step, to, out_step),
                            3 => some_rows::<3>(lines, half, from, step, to, out_step),
                            2 => some_rows::<2>(lines, half, from, step, to, out_step),
                            _ => some_rows::<1>(lines, half, from, step, to, out_step),
                        }
                    }
                }
                row += count;
            }
        }
    }

    /// Eight outputs, from `half` on, of `ROWS` rows of a part of the lines,
    /// added to what `to` holds.
    #[inline(always)]
    unsafe fn some_rows<const ROWS: usize>(lines: &[Line], half: usize, from: *const f32, step: usize, to: *mut f32, out_step: usize) {
        unsafe {
            let mut sums: [[__m128; 2]; ROWS] = [[_mm_setzero_ps(); 2]; ROWS];
            for (at, line) in lines.iter().enumerate() {
                let low = _mm_load_ps(line.0.as_ptr().add(half));
                let high = _mm_load_ps(line.0.as_ptr().add(half + 4));
                for (row, sum) in sums.iter_mut().enumerate() {
                    let value = _mm_set1_ps(*from.add(row * step + at));
                    sum[0] = _mm_add_ps(sum[0], _mm_mul_ps(value, low));
                    sum[1] = _mm_add_ps(sum[1], _mm_mul_ps(value, high));
                }
            }
            for (row, sum) in sums.iter().enumerate() {
                let to = to.add(row * out_step);
                _mm_storeu_ps(to, _mm_add_ps(_mm_loadu_ps(to), sum[0]));
                _mm_storeu_ps(to.add(4), _mm_add_ps(_mm_loadu_ps(to.add(4)), sum[1]));
            }
        }
    }
}

/// The wide registers' way, for processors with `$features`: what is given
/// adds the product of `$value` and `$weights` to `$sum`.
#[cfg(target_arch = "x86_64")]
macro_rules! wide {
    ($name:ident, $features:tt, |$sum:ident, $value:ident, $weights:ident| $added:expr) => {
        #[cfg(target_arch = "x86_64")]
        mod $name {
            use std::arch::x86_64::*;

            use super::{AT_ONCE, Line, WIDE};

            /// Sixteen outputs of every row, up to six rows at a time: twelve
            /// sums in the sixteen registers there are.
            ///
            /// # Safety
            /// The processor has the features above; `input` holds
            /// `lines.len()` numbers from `row * step` on and `output` sixteen
            /// from `row * out_step` on, for each row.
            #[target_feature(enable = $features)]
            pub(super) unsafe fn all_rows(lines: &[Line], offsets: &Line, input: &[f32], step: usize, rows: usize, output: &mut [f32], out_step: usize) {
                // Shared out evenly (13 are 5, 4 and 4, not 6, 6 and 1): one
                // row alone would wait on its own sums.
                let turns = rows.div_ceil(6);
                for row in 0..rows {
                    output[row * out_step..row * out_step + WIDE].copy_from_slice(&offsets.0);
                }
                for (part, lines) in lines.chunks(AT_ONCE).enumerate() {
                    let mut row = 0;
                    for turn in 0..turns {
                        let count = (rows - row).div_ceil(turns - turn);
                        unsafe {
                            let from = input.as_ptr().add(row * step + part * AT_ONCE);
                            let to = output.as_mut_ptr().add(row * out_step);
                            match count {
                                6 => some_rows::<6>(lines, from, step, to, out_step),
                                5 => some_rows::<5>(lines, from, step, to, out_step),
                                4 => some_rows::<4>(lines, from, step, to, out_step),
                                3 => some_rows::<3>(lines, from, step, to, out_step),
                                2 => some_rows::<2>(lines, from, step, to, out_step),
                                _ => some_rows::<1>(lines, from, step, to, out_step),
                            }
                        }
                        row += count;
                    }
                }
            }

            /// `ROWS` rows of a part of the lines, added to what `to` holds.
            #[inline]
            #[target_feature(enable = $features)]
            unsafe fn some_rows<const ROWS: usize>(lines: &[Line], from: *const f32, step: usize, to: *mut f32, out_step: usize) {
                unsafe {
                    let mut sums: [[__m256; 2]; ROWS] = [[_mm256_setzero_ps(); 2]; ROWS];
                    for (at, line) in lines.iter().enumerate() {
                        let low = _mm256_load_ps(line.0.as_ptr());
                        let high = _mm256_load_ps(line.0.as_ptr().add(8));
                        for (row, sum) in sums.iter_mut().enumerate() {
                            let value = _mm256_broadcast_ss(&*from.add(row * step + at));
                            sum[0] = with_product(sum[0], value, low);
                            sum[1] = with_product(sum[1], value, high);
                        }
                    }
                    for (row, sum) in sums.iter().enumerate() {
                        let to = to.add(row * out_step);
                        _mm256_storeu_ps(to, _mm256_add_ps(_mm256_loadu_ps(to), sum[0]));
                        _mm256_storeu_ps(to.add(8), _mm256_add_ps(_mm256_loadu_ps(to.add(8)), sum[1]));
                    }
                }
            }

            #[inline]
            #[target_feature(enable = $features)]
            fn with_product($sum: __m256, $value: __m256, $weights: __m256) -> __m256 {
                $added
            }
        }
    };
}

wide!(fma, "avx,fma", |sum, value, weights| _mm256_fmadd_ps(value, weights, sum));
wide!(avx, "avx", |sum, value, weights| _mm256_add_ps(sum, _mm256_mul_ps(value, weights)));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_gives_the_sums_worked_out_one_by_one() {
        let mut seed = 7u32;
        let mut random = |count: usize| -> Vec<f32> {
            (0..count)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as f32 / u32::MAX as f32 - 0.5
                })
                .collect()
        };
        // The shapes the network has, and rows from one to a decoder's 26.
        for (inputs, outputs, step) in [(48, 512, 16), (512, 512, 512), (256, 512, 256), (512, 80, 512), (7, 16, 9)] {
            let (weights, offsets) = (random(inputs * outputs), random(outputs));
            let matrix = Matrix::new(&weights, &offsets, inputs);
            for rows in [1, 2, 3, 4, 5, 6, 7, 13, 26] {
                let input = random((rows - 1) * step + inputs);
                for way in Way::all() {
                    let mut output = vec![9.0f32; rows * outputs];
                    matrix.multiply(way, &input, step, rows, &mut output);
                    for row in 0..rows {
                        for n in 0..outputs {
                            let x = &input[row * step..row * step + inputs];
                            let w = &weights[n * inputs..(n + 1) * inputs];
                            let sum: f64 = f64::from(offsets[n]) + x.iter().zip(w).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum::<f64>();
                            let got = f64::from(output[row * outputs + n]);
                            assert!((got - sum).abs() < 2e-5, "{way:?} {inputs}x{outputs}, row {row} of {rows}, output {n}: {got} for {sum}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[should_panic]
    fn too_little_input_is_refused_not_read_past() {
        let matrix = Matrix::new(&[0.0; 16 * 16], &[], 16);
        matrix.multiply(Way::best(), &[0.0; 31], 16, 2, &mut [0.0; 32]);
    }

    /// `cargo test --release -p linemix-engine voice_net_kernel -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, not a check"]
    fn voice_net_kernel_cost() {
        for (inputs, outputs, rows) in [(512, 512, 13), (512, 512, 12), (256, 32, 12), (256, 32, 13)] {
            let matrix = Matrix::new(&vec![0.01; inputs * outputs], &[], inputs);
            let (input, mut output) = (vec![0.5f32; rows * inputs], vec![0.0f32; rows * outputs]);
            for way in Way::all() {
                let times = 2000;
                let started = std::time::Instant::now();
                for _ in 0..times {
                    matrix.multiply(way, std::hint::black_box(&input), inputs, rows, &mut output);
                }
                let each = started.elapsed().as_secs_f64() / f64::from(times);
                println!("{inputs}x{outputs}, {rows} rows, {way:?}: {:.1} us, {:.1} billion multiplications a second", each * 1e6, (inputs * outputs * rows) as f64 / each / 1e9);
            }
        }
    }
}
