//! Bridges a short gap in a sound, so that it is not heard as a click or a
//! hole: the sound's last period is played on, dying away, and what comes
//! after the gap is faded in over it.
//!
//! The way is the one speech decoders have for lost packets (repeat the last
//! pitch period, fade it, overlap it with what comes next); the numbers here
//! are our own, chosen for gaps of a few milliseconds to a few tens.

use crate::dsp::CHANNELS;

/// The periods looked for: from a high voice to the lowest.
const SHORTEST_SECONDS: f32 = 0.0025;
const LONGEST_SECONDS: f32 = 0.016;
/// How much sound two places are compared by.
const COMPARED_SECONDS: f32 = 0.02;
/// How long the bridge keeps its full level, and when it has died away.
const FULL_SECONDS: f32 = 0.01;
const GONE_SECONDS: f32 = 0.04;
/// How long the sound after the gap takes to come in over the bridge.
const JOIN_SECONDS: f32 = 0.004;
/// How fast the step from the last sample to the bridge melts away.
const STEP_SECONDS: f32 = 0.001;
/// How much sharper than the sound before it a bend of the wave may be where
/// two blocks meet, and the bend that is nothing in any sound.
const USUAL_BEND: f32 = 1.5;
const NO_BEND: f32 = 5e-5;
/// The shortest dead silence taken for a hole: USB sends sound by the
/// millisecond, and loses it so.
const HOLE_SECONDS: f32 = 0.0008;
/// The sound a hole breaks off is looked at over this long. It had not died
/// down by itself if it was still this share of what it had been, and no
/// less than the hiss of the quietest microphone.
const BROKE_OFF_SECONDS: f32 = 0.004;
const DIED_DOWN: f32 = 0.125;
const QUIETEST: f32 = 1e-4;
/// A device that is digital all the way (a virtual cable, a capture card)
/// gives dead silence whenever nothing plays, and what is cut off in it was
/// cut off so: nothing is lost there. A device is known for one by its long
/// silences: by what they last beyond `LONG_SECONDS`, when that comes to
/// `DIGITAL_SECONDS`. A microphone cut off for a while is one too, until it
/// has given `TRUST` times as much sound.
const LONG_SECONDS: f32 = 0.25;
const DIGITAL_SECONDS: f32 = 0.4;
const TRUST: f32 = 60.0;
/// The rate the period is first looked for at: fine enough to find it, a
/// fraction of the work.
const COARSE_RATE: u32 = 8000;

pub struct Conceal {
    /// The last sound heard, oldest first, interleaved.
    past: Vec<f32>,
    /// Frames of `past` that are sound, at its end.
    known: usize,
    /// The period being repeated, interleaved, made so that it follows
    /// itself without a seam.
    turn: Vec<f32>,
    period: usize,
    /// The step between the last sample and the bridge, melting away.
    step: [f32; CHANNELS],
    melt: f32,
    /// Frames of bridge made since the gap began; `None`: no gap.
    made: Option<usize>,
    /// Frames left until the sound after the gap has taken over.
    joining: usize,
    /// Working room for the search of the period.
    mono: Vec<f32>,
    coarse: Vec<f32>,
    shortest: usize,
    longest: usize,
    compared: usize,
    full: usize,
    gone: usize,
    join: usize,
    decimation: usize,
    hole: usize,
    broke_off: usize,
    /// Frames of dead silence just now, and the silences of the device so
    /// far, in frames (see `DIGITAL_SECONDS`).
    dead: usize,
    silences: f32,
    digital: bool,
    long: usize,
    enough: f32,
}

impl Conceal {
    pub fn new(rate: u32) -> Self {
        let frames = |seconds: f32| ((rate as f32 * seconds) as usize).max(1);
        let longest = frames(LONGEST_SECONDS);
        let compared = frames(COMPARED_SECONDS);
        // The seam inside a turn takes a quarter of a period more.
        let kept = longest + compared.max(longest / 4) + 1;
        let decimation = (rate / COARSE_RATE).max(1) as usize;
        Self {
            past: vec![0.0; kept * CHANNELS],
            known: 0,
            turn: vec![0.0; longest * CHANNELS],
            period: longest,
            step: [0.0; CHANNELS],
            melt: (-1.0 / (rate as f32 * STEP_SECONDS)).exp(),
            made: None,
            joining: 0,
            mono: vec![0.0; kept],
            coarse: vec![0.0; kept / decimation + 1],
            shortest: frames(SHORTEST_SECONDS),
            longest,
            compared,
            full: frames(FULL_SECONDS),
            gone: frames(GONE_SECONDS),
            join: frames(JOIN_SECONDS),
            decimation,
            hole: frames(HOLE_SECONDS),
            broke_off: frames(BROKE_OFF_SECONDS),
            dead: 0,
            silences: 0.0,
            digital: false,
            long: frames(LONG_SECONDS),
            enough: rate as f32 * DIGITAL_SECONDS,
        }
    }

    /// Forget everything: what comes next has nothing to do with what was.
    pub fn reset(&mut self) {
        self.known = 0;
        self.made = None;
        self.joining = 0;
    }

    /// A gap has been opened and what comes after it has not begun yet.
    pub fn is_bridging(&self) -> bool {
        self.made.is_some() && self.joining == 0
    }

    /// The bridge has died away: from here on it is silence.
    pub fn is_spent(&self) -> bool {
        self.made.is_some_and(|made| made >= self.gone)
    }

    /// Fill `out` with what bridges the gap, from where the bridge got to.
    pub fn bridge(&mut self, out: &mut [f32]) {
        if !self.is_bridging() {
            self.begin();
        }
        for frame in out.chunks_exact_mut(CHANNELS) {
            let next = self.next();
            frame.copy_from_slice(&next);
        }
    }

    /// Sound has come. If it comes after a gap, its beginning is laid over
    /// the end of the bridge, in place. Every block of real sound goes
    /// through here: it is what the next bridge is made of.
    pub fn heard(&mut self, stereo: &mut [f32]) {
        if self.is_bridging() {
            self.joining = self.join;
        }
        if self.joining > 0 {
            for frame in stereo.chunks_exact_mut(CHANNELS) {
                if self.joining == 0 {
                    break;
                }
                let come = 1.0 - self.joining as f32 / (self.join + 1) as f32;
                let come = 0.5 - 0.5 * (std::f32::consts::PI * come).cos();
                for (value, old) in frame.iter_mut().zip(self.next()) {
                    *value = old + (*value - old) * come;
                }
                self.joining -= 1;
            }
            if self.joining == 0 {
                self.made = None;
            }
        }
        self.remember(stereo);
    }

    /// Whether `stereo` goes on where the sound before it ended, with no
    /// break between the two: the wave bends there no sharper than it did
    /// all along.
    pub fn follows_on(&self, stereo: &[f32]) -> bool {
        let end = self.past.len() / CHANNELS;
        if self.known < end || self.made.is_some() || stereo.len() < 2 * CHANNELS {
            return false;
        }
        let bend = |a: f32, b: f32, c: f32| (a - 2.0 * b + c).abs();
        (0..CHANNELS).all(|channel| {
            let past = |frame: usize| self.past[frame * CHANNELS + channel];
            let usual = (end - self.compared..end - 2).map(|n| bend(past(n), past(n + 1), past(n + 2))).fold(0.0, f32::max);
            let (before, last) = (past(end - 2), past(end - 1));
            let (first, second) = (stereo[channel], stereo[CHANNELS + channel]);
            bend(before, last, first).max(bend(last, first, second)) <= usual * USUAL_BEND + NO_BEND
        })
    }

    /// `heard` for sound straight from a device. What a USB device did not
    /// send in time Windows' driver puts dead silence in place of, a
    /// millisecond or more of exact zeros, and mostly says nothing of it
    /// (measured 25.12.2026 on a device frozen for 3 to 200 ms: neither its
    /// count nor its clock tells). A live microphone never gives that: such
    /// holes are bridged. Gives the frames of hole.
    pub fn heard_with_holes(&mut self, stereo: &mut [f32]) -> usize {
        self.count_silences(stereo);
        if self.digital {
            self.heard(stereo);
            return 0;
        }
        let dead = |stereo: &[f32], from: usize| stereo[from * CHANNELS..].chunks_exact(CHANNELS).take_while(|frame| frame.iter().all(|v| *v == 0.0)).count();
        let frames = stereo.len() / CHANNELS;
        let (mut at, mut from, mut holes) = (0, 0, 0);
        while at < frames {
            let run = dead(stereo, at);
            // The rest of a hole begun in the block before counts however
            // short it is.
            if run < self.hole && !(run > 0 && at == 0 && self.is_bridging()) {
                at += run.max(1);
                continue;
            }
            if at > from {
                self.heard(&mut stereo[from * CHANNELS..at * CHANNELS]);
            }
            let silence = &mut stereo[at * CHANNELS..(at + run) * CHANNELS];
            if self.is_bridging() || self.breaks_off() {
                self.bridge(silence);
                holes += run;
            } else {
                self.heard(silence);
            }
            at += run;
            from = at;
        }
        if at > from {
            self.heard(&mut stereo[from * CHANNELS..]);
        }
        holes
    }

    /// Whether the device gives dead silence of its own (see
    /// `DIGITAL_SECONDS`), by what it has given up to and with `stereo`.
    fn count_silences(&mut self, stereo: &[f32]) {
        for frame in stereo.chunks_exact(CHANNELS) {
            if frame.iter().any(|value| *value != 0.0) {
                self.dead = 0;
                self.silences = (self.silences - 1.0 / TRUST).max(0.0);
            } else {
                self.dead = self.dead.saturating_add(1);
                if self.dead > self.long {
                    self.silences = (self.silences + 1.0).min(self.enough);
                }
            }
        }
        self.digital = if self.digital { self.silences > 0.0 } else { self.silences >= self.enough };
    }

    /// Whether the sound was in full flow to its very end: silence now has
    /// cut it off, it has not died down.
    fn breaks_off(&self) -> bool {
        let peak = |sound: &[f32]| sound.iter().fold(0.0f32, |peak, v| peak.max(v.abs()));
        let end = self.past.len();
        let last = peak(&self.past[end - self.broke_off * CHANNELS..]);
        self.known * CHANNELS >= end && last >= QUIETEST && last >= DIED_DOWN * peak(&self.past[end - self.compared * CHANNELS..])
    }

    /// What comes next does not go on where the sound before it ended,
    /// though nothing is known to be missing.
    pub fn break_here(&mut self) {
        if !self.is_bridging() {
            self.begin();
        }
    }

    /// The same for sound that follows a gap nothing was played in: the
    /// break where the two ends meet is laid over.
    pub fn joined(&mut self, stereo: &mut [f32]) {
        self.break_here();
        self.heard(stereo);
    }

    fn remember(&mut self, stereo: &[f32]) {
        let room = self.past.len();
        let new = stereo.len().min(room);
        self.past.copy_within(new.., 0);
        self.past[room - new..].copy_from_slice(&stereo[stereo.len() - new..]);
        self.known = (self.known + new / CHANNELS).min(room / CHANNELS);
    }

    /// The next frame of the bridge.
    fn next(&mut self) -> [f32; CHANNELS] {
        let made = self.made.unwrap_or(0);
        self.made = Some(made + 1);
        let level = match made {
            made if made < self.full => 1.0,
            made if made < self.gone => 1.0 - (made - self.full) as f32 / (self.gone - self.full) as f32,
            _ => return [0.0; CHANNELS],
        };
        let at = made % self.period * CHANNELS;
        let mut frame = [0.0; CHANNELS];
        for ((value, turn), step) in frame.iter_mut().zip(&self.turn[at..]).zip(&mut self.step) {
            *value = (*turn + *step) * level;
            *step *= self.melt;
        }
        frame
    }

    /// A gap opens here: find the period of the sound before it and make a
    /// turn of it that can be repeated.
    fn begin(&mut self) {
        self.made = Some(0);
        self.joining = 0;
        self.step = [0.0; CHANNELS];
        let end = self.past.len() / CHANNELS;
        if self.known < end {
            // Too little to go by (sound has only just started): the last
            // sample melts away.
            self.period = self.longest;
            self.turn.fill(0.0);
            if self.known > 0 {
                self.step.copy_from_slice(&self.past[(end - 1) * CHANNELS..]);
            }
            return;
        }
        self.period = self.find_period();
        let period = self.period;
        let seam = period / 4;
        for frame in 0..period {
            // Its last quarter turns into what came before its beginning.
            let into = (frame + seam).saturating_sub(period);
            let share = if seam > 0 { into as f32 / seam as f32 } else { 0.0 };
            for channel in 0..CHANNELS {
                let here = self.past[(end - period + frame) * CHANNELS + channel];
                let value = match into {
                    0 => here,
                    _ => here + (self.past[(end - period - period + frame) * CHANNELS + channel] - here) * share,
                };
                self.turn[frame * CHANNELS + channel] = value;
            }
        }
        for channel in 0..CHANNELS {
            self.step[channel] = self.past[(end - 1) * CHANNELS + channel] - self.past[(end - period - 1) * CHANNELS + channel];
        }
    }

    /// After how many frames the last sound is most like itself.
    fn find_period(&mut self) -> usize {
        for (mono, frame) in self.mono.iter_mut().zip(self.past.chunks_exact(CHANNELS)) {
            *mono = frame.iter().sum();
        }
        let by = self.decimation;
        // From the end, so that the newest sound is whole.
        let count = self.mono.len() / by;
        let skipped = self.mono.len() - count * by;
        for (coarse, group) in self.coarse.iter_mut().zip(self.mono[skipped..].chunks_exact(by)) {
            *coarse = group.iter().sum();
        }
        let coarse = most_alike(&self.coarse[..count], self.compared / by, (self.shortest / by).max(1), self.longest / by);
        let from = ((coarse.max(1) - 1) * by).max(self.shortest);
        let to = ((coarse + 1) * by).min(self.longest);
        most_alike(&self.mono, self.compared / 2, from, to)
    }
}

/// By how much (from `shortest` to `longest`) the last `compared` values of
/// `sound` have to be moved back to be most like what was there.
fn most_alike(sound: &[f32], compared: usize, shortest: usize, longest: usize) -> usize {
    let end = sound.len();
    let longest = longest.min(end.saturating_sub(compared));
    let last = &sound[end - compared..];
    let mut best = (f32::MIN, longest.max(1));
    for lag in shortest..=longest {
        let before = &sound[end - compared - lag..end - lag];
        let (mut together, mut power) = (0.0f32, 1e-9f32);
        for (a, b) in last.iter().zip(before) {
            together += a * b;
            power += b * b;
        }
        let alike = together / power.sqrt();
        if alike > best.0 {
            best = (alike, lag);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn voice(frames: std::ops::Range<usize>, hz: f32) -> Vec<f32> {
        frames
            .flat_map(|n| {
                let t = n as f32 / RATE as f32 * hz * std::f32::consts::TAU;
                [0.2 * t.sin() + 0.1 * (2.0 * t + 0.4).sin() + 0.05 * (5.0 * t + 1.0).sin(); CHANNELS]
            })
            .collect()
    }

    fn steepest(stereo: &[f32]) -> f32 {
        stereo.windows(CHANNELS + 1).step_by(CHANNELS).map(|w| (w[CHANNELS] - w[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn a_gap_in_a_voice_is_filled_with_the_voice() {
        for hz in [82.0, 121.0, 210.0, 333.0] {
            let whole = voice(0..9600, hz);
            let mut conceal = Conceal::new(RATE);
            let mut out = whole.clone();
            let (gap, after) = (4800 * CHANNELS, 5280 * CHANNELS);
            for block in out[..gap].chunks_mut(960) {
                conceal.heard(block);
            }
            assert!(out[..gap] == whole[..gap], "sound without a gap is left alone");
            conceal.bridge(&mut out[gap..after]);
            assert!(conceal.is_bridging());
            for block in out[after..].chunks_mut(960) {
                conceal.heard(block);
            }
            assert!(!conceal.is_bridging());
            let wrong: f32 = out.iter().zip(&whole).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
            let gone: f32 = whole[gap..after].iter().map(|b| b * b).sum::<f32>().sqrt();
            assert!(wrong < gone * 0.35, "{hz} Hz: {wrong} against {gone} for a hole");
            assert!(steepest(&out) < steepest(&whole) * 1.5, "{hz} Hz: {} against {}", steepest(&out), steepest(&whole));
        }
    }

    #[test]
    fn two_ends_that_do_not_meet_are_joined_without_a_step() {
        let mut conceal = Conceal::new(RATE);
        let mut out = voice(0..4800, 140.0);
        conceal.heard(&mut out);
        // 5 ms and a bit are missing here.
        let mut next = voice(5060..9860, 140.0);
        let usual = steepest(&next);
        let bare = (next[0] - out[out.len() - CHANNELS]).abs();
        conceal.joined(&mut next);
        out.extend_from_slice(&next);
        assert!(bare > usual * 3.0, "a step to begin with: {bare} against {usual}");
        assert!(steepest(&out) < usual * 1.6, "{} against {usual}", steepest(&out));
    }

    /// Dead silence that cuts a voice off is bridged, wherever the blocks
    /// are cut; silence a sound dies down into is left alone, and so is
    /// sound that has none.
    #[test]
    fn dead_silence_in_the_middle_of_a_voice_is_bridged() {
        for (hz, from, length) in [(121.0, 4_800, 480), (121.0, 5_000, 48), (210.0, 5_136, 960), (96.0, 4_752, 528)] {
            let whole = voice(0..9_600, hz);
            let mut out = whole.clone();
            out[from * CHANNELS..(from + length) * CHANNELS].fill(0.0);
            let mut conceal = Conceal::new(RATE);
            let holes: usize = out.chunks_mut(480 * CHANNELS).map(|block| conceal.heard_with_holes(block)).sum();
            assert_eq!(holes, length, "{hz} Hz");
            assert!(!conceal.is_bridging());
            assert!(out[..from * CHANNELS] == whole[..from * CHANNELS]);
            assert!(out[(from + length + 200) * CHANNELS..] == whole[(from + length + 200) * CHANNELS..], "what comes after is as it was");
            let place = from * CHANNELS..(from + length) * CHANNELS;
            let wrong: f32 = out[place.clone()].iter().zip(&whole[place.clone()]).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
            let gone: f32 = whole[place].iter().map(|b| b * b).sum::<f32>().sqrt();
            assert!(wrong < gone * 0.4, "{hz} Hz, {length}: {wrong} against {gone} for a hole");
            assert!(steepest(&out) < steepest(&whole) * 1.5, "{hz} Hz, {length}: a step of {} against {}", steepest(&out), steepest(&whole));
        }
        // A sound that fades to nothing by itself, and one that begins.
        let mut fading = voice(0..9_600, 140.0);
        fading.chunks_exact_mut(CHANNELS).enumerate().for_each(|(n, frame)| {
            let level = (1.0 - n as f32 / 4_800.0).max(0.0);
            frame.iter_mut().for_each(|value| *value *= level * level);
        });
        fading[9_000 * CHANNELS..].copy_from_slice(&voice(0..600, 140.0));
        let (was, mut conceal) = (fading.clone(), Conceal::new(RATE));
        let holes: usize = fading.chunks_mut(480 * CHANNELS).map(|block| conceal.heard_with_holes(block)).sum();
        assert_eq!(holes, 0);
        assert!(fading == was);
    }

    /// Clicks with dead silence between them, as a metronome in a virtual
    /// cable gives them: after the first two they are left as they are, to
    /// the bit. A microphone has its holes bridged however many there are.
    #[test]
    fn a_device_that_gives_dead_silence_by_itself_is_left_alone() {
        let second = RATE as usize * CHANNELS;
        let mut clicks = vec![0.0; second * 5];
        for click in clicks.chunks_mut(second / 2) {
            click[..96 * CHANNELS].copy_from_slice(&voice(20..116, 900.0));
        }
        let (was, mut conceal) = (clicks.clone(), Conceal::new(RATE));
        clicks.chunks_mut(480 * CHANNELS).for_each(|block| {
            conceal.heard_with_holes(block);
        });
        assert!(clicks[second..] == was[second..]);
        // A microphone in its place, half a minute later: bridged again.
        let mut talk = voice(0..RATE as usize * 25, 140.0);
        talk.chunks_mut(480 * CHANNELS).for_each(|block| {
            conceal.heard_with_holes(block);
        });
        let mut holes = 0;
        for _ in 0..40 {
            let mut sound = voice(0..9_600, 140.0);
            sound[4_800 * CHANNELS..9_120 * CHANNELS].fill(0.0);
            holes += sound.chunks_mut(480 * CHANNELS).map(|block| conceal.heard_with_holes(block)).sum::<usize>();
        }
        assert_eq!(holes, 40 * 4_320);
    }

    /// Whole sound is known for whole wherever it is cut into blocks, with
    /// the hiss of a microphone in it or without; a millisecond less is not.
    #[test]
    fn a_whole_wave_is_told_from_a_broken_one() {
        let mut seed = 7u32;
        let mut hiss = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 65_536.0 - 0.5
        };
        for (hz, noise) in [(90.0, 0.0), (140.0, 0.001), (233.0, 0.004)] {
            let mut whole = voice(0..48_000, hz);
            whole.iter_mut().for_each(|value| *value += hiss() * noise);
            let (mut taken_for_broken, mut found) = (0, 0);
            for cut in (4_800..43_200).step_by(481) {
                let mut conceal = Conceal::new(RATE);
                conceal.heard(&mut whole[(cut - 4_800) * CHANNELS..cut * CHANNELS].to_vec());
                taken_for_broken += usize::from(!conceal.follows_on(&whole[cut * CHANNELS..]));
                found += usize::from(!conceal.follows_on(&whole[(cut + 48) * CHANNELS..]));
            }
            assert_eq!(taken_for_broken, 0, "{hz} Hz, hiss {noise}");
            // Of 80: by chance the two ends meet all the same.
            assert!(found >= 60, "{hz} Hz, hiss {noise}: only {found} breaks found");
        }
        // Nothing is known of what came first, nor inside a gap.
        assert!(!Conceal::new(RATE).follows_on(&voice(0..480, 140.0)));
    }

    #[test]
    fn a_long_gap_dies_away_and_noise_does_not_grow() {
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 65_536.0 - 0.5
        };
        let mut conceal = Conceal::new(RATE);
        let mut before: Vec<f32> = (0..9600).map(|_| noise()).collect();
        conceal.heard(&mut before);
        let mut out = vec![1.0; 4800 * CHANNELS];
        conceal.bridge(&mut out);
        assert!(out.iter().all(|v| v.abs() <= 1.1), "never far above what it is made of");
        assert!(conceal.is_spent());
        assert!(out[(RATE as f32 * GONE_SECONDS) as usize * CHANNELS + CHANNELS..].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn at_the_very_start_there_is_nothing_to_repeat_and_nothing_breaks() {
        for rate in [8_000, 44_100, 48_000, 192_000] {
            let mut conceal = Conceal::new(rate);
            let mut out = vec![1.0; 64];
            conceal.bridge(&mut out);
            assert!(out.iter().all(|v| *v == 0.0));
            conceal.heard(&mut [0.1; 20]);
            conceal.reset();
            conceal.heard(&mut [0.3; 40]);
            conceal.bridge(&mut out);
            assert!(out[0] > 0.2 && out.iter().all(|v| (0.0..=0.3).contains(v)));
        }
    }
}
