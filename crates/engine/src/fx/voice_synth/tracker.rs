//! Pitch is measured on the past 27 ms. The audio path never waits for a window.
//!
//! What it must not do was measured on the author's speech against a slow,
//! careful reading of the same recordings (a 48 ms window and the best path
//! through its candidates): read as it first was, a minute of speech had
//! some forty stray notes over 330 Hz, nearly all at the start of a word,
//! and as many jumps of a fourth or more inside a note. The synth played
//! each of them, and a ringing filter made a click of each.

const RATE: u32 = 12_000;
const HOP: usize = 60;
const WINDOW: usize = 150;
/// The longest period looked for, samples at 12 kHz: 70 Hz. A low speaking
/// voice spends a twentieth of its time under 80 Hz, and read from 80 Hz
/// up, those moments came out as some other note.
const LONGEST: usize = 171;
/// The lowest and highest pitch read, Hz.
const RANGE: (f32, f32) = (70.0, 1000.0);
/// The shortest period looked for, samples at 12 kHz: 1 kHz, the top of a
/// guitar solo or a whistle (a voice stops near 500 Hz).
const SHORTEST: usize = 12;
const HISTORY: usize = WINDOW + LONGEST + 1;
/// How alike the voice must be to itself one period on for its pitch to be
/// read, and for a pitched stretch to go on (holding the pitch last read):
/// within a vowel a voice dips below the first now and then, and taken at
/// its word, the synth flickered on and off some 20 times a second, heard
/// as a rasp. A weaker reading is not trusted for the pitch itself: it is
/// an octave off as often as not.
const START_VOICED: f32 = 0.72;
const STAY_VOICED: f32 = 0.5;
/// How many readings in a row without a pitch end a pitched stretch.
const UNVOICED_READINGS: u8 = 2;
/// A jump of more than this many semitones while pitched (most often a
/// reading an octave off) is taken only once so many readings in a row
/// agree on it (20 ms: a note really jumped to stays, a stray reading does
/// not; on a speaking voice one reading's agreement let three jumps a
/// second through, and the synth yodelled).
const LEAP_SEMITONES: f32 = 5.0;
const LEAP_READINGS: u8 = 6;
/// A note begins once so many readings in a row agree on it: the first
/// reading of a word is as often a consonant's as the voice's. Over 300 Hz
/// (no speaking voice; a whistle or a guitar holds its note anyway) twice
/// as many: the stray notes were nearly all up there.
const START_READINGS: u8 = 2;
const HIGH_START_READINGS: u8 = 4;
const HIGH_START_HZ: f32 = 300.0;

pub(super) struct Tracker {
    rate: u32,
    phase: u32,
    integral: f32,
    samples: [f32; HISTORY + HOP],
    filled: usize,
    pub hz: f32,
    pub snapped: f32,
    pub voiced: bool,
    /// Readings without a pitch in a row, and a jump waiting for the next
    /// reading to agree.
    missed: u8,
    /// A jump waiting to be agreed on, and how many readings have so far.
    leap: Option<(f32, u8)>,
}

impl Tracker {
    pub fn new(rate: u32) -> Self {
        Self { rate, phase: 0, integral: 0.0, samples: [0.0; HISTORY + HOP], filled: HISTORY, hz: 140.0, snapped: 138.59, voiced: false, missed: 0, leap: None }
    }

    pub fn push(&mut self, input: f32) {
        // Integrating the fraction on either side of the boundary keeps the analysis
        // rate at exactly 12 kHz even when the stream runs at 44.1 kHz.
        let used = RATE.min(self.rate - self.phase);
        self.integral += input * used as f32;
        self.phase += used;
        if self.phase == self.rate {
            self.samples[self.filled] = self.integral / self.rate as f32;
            self.filled += 1;
            self.phase = RATE - used;
            self.integral = input * self.phase as f32;
            if self.filled == self.samples.len() {
                let least = if self.voiced { STAY_VOICED } else { START_VOICED };
                match pitch(&self.samples[HOP..], least) {
                    // Not a reading of the pitch: whatever was waiting to be
                    // agreed on is no longer agreed on in a row.
                    Some((_, score)) if score < START_VOICED => {
                        self.missed = 0;
                        self.leap = None;
                    }
                    Some((hz, _)) => {
                        self.missed = 0;
                        let leap = (12.0 * (hz / self.hz).log2()).abs();
                        let seen = match self.leap {
                            Some((waiting, seen)) if (12.0 * (hz / waiting).log2()).abs() < 1.0 => seen + 1,
                            _ => 1,
                        };
                        let needed = match (self.voiced, hz > HIGH_START_HZ) {
                            (true, _) if leap > LEAP_SEMITONES => LEAP_READINGS,
                            (true, _) => 1,
                            (false, true) => HIGH_START_READINGS,
                            (false, false) => START_READINGS,
                        };
                        if seen < needed {
                            self.leap = Some((hz, seen));
                        } else {
                            self.leap = None;
                            self.hz = hz;
                            self.snapped = 440.0 * ((12.0 * (hz / 440.0).log2()).round() / 12.0).exp2();
                            self.voiced = true;
                        }
                    }
                    None => {
                        self.missed = self.missed.saturating_add(1);
                        self.leap = None;
                        if self.missed >= UNVOICED_READINGS {
                            self.voiced = false;
                        }
                    }
                }
                self.samples.copy_within(HOP.., 0);
                self.filled = HISTORY;
            }
        }
    }
}

/// The pitch, and how alike the voice is to itself one period on.
fn pitch(history: &[f32], least: f32) -> Option<(f32, f32)> {
    let start = LONGEST + 1;
    let recent = &history[start..];
    let energy: f32 = recent.iter().map(|x| x * x).sum();
    let sum: f32 = recent.iter().sum();
    let variance = energy - sum * sum / WINDOW as f32;
    if variance < 1e-9 * WINDOW as f32 {
        return None;
    }

    let mut scores = [0.0f32; LONGEST + 2];
    let mut best = 0.0f32;
    let mut earlier_energy = energy;
    let mut earlier_sum = sum;
    for (lag, score) in scores.iter_mut().enumerate().skip(1) {
        let first = start - lag;
        let (enter, leave) = (history[first], history[first + WINDOW]);
        earlier_sum += enter - leave;
        earlier_energy += enter * enter - leave * leave;
        if lag + 1 < SHORTEST {
            continue;
        }
        let earlier = &history[first..first + WINDOW];
        let cross: f32 = recent.iter().zip(earlier).map(|(a, b)| a * b).sum();
        let covariance = cross - sum * earlier_sum / WINDOW as f32;
        let earlier_variance = earlier_energy - earlier_sum * earlier_sum / WINDOW as f32;
        *score = covariance / (variance * earlier_variance.max(0.0)).sqrt().max(1e-12);
        if (SHORTEST..=LONGEST).contains(&lag) {
            best = best.max(*score);
        }
    }
    // The earliest convincing peak is the fundamental period. Later peaks
    // often match just as well because they span two or more complete cycles.
    let threshold = 0.9 * best;
    if best < least {
        return None;
    }
    // (Keeping to the peak by the pitch last read was tried: it saved a
    // few jumps more and could hold a whole note an octave low.)
    let lag = (SHORTEST..=LONGEST).find(|lag| scores[*lag] >= threshold && scores[*lag] > scores[*lag - 1] && scores[*lag] >= scores[*lag + 1])?;
    let (a, b, c) = (scores[lag - 1], scores[lag], scores[lag + 1]);
    let offset = 0.5 * (a - c) / (a - 2.0 * b + c);
    Some(((RATE as f32 / (lag as f32 + offset)).clamp(RANGE.0, RANGE.1), best))
}
