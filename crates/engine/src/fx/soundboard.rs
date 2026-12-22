//! A soundboard: sounds from files, each started by its own key or a click,
//! mixed into the line the pad sits on.
//!
//! Each sound has a way of answering its key (`PadMode`): start again from
//! the beginning on every press (a horn being spammed), play once more on top,
//! start and stop, pause and go on, or play only while the key is held. A
//! sound can loop. Every start and stop is faded over a few milliseconds, so
//! that cutting a sound off never clicks.
//!
//! Where the sounds join the line is a choice: after every effect of the
//! chain (they are heard as they are), or at the pad's own place in it (the
//! effects below the pad work on them too: a voice changer on a sound).
//!
//! Files are read and brought to the line's rate on a thread of their own,
//! once for every line that plays them; the audio thread only ever receives
//! the finished sound. WAV is read here; everything else (MP3, AAC/M4A, WMA,
//! FLAC, and whatever else Windows can play) by Windows' own decoders. Only
//! files on a local drive are opened.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};

use crossbeam_channel::{Sender, bounded, select, unbounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::{Effect, Processor};

/// Most sounds on one pad. Far more than keys anyone has to spare; the
/// window stays tidy with a search when there are many.
pub const MAX_PADS: usize = 200;
/// Longest part of a file that is played, in seconds: ten minutes of music.
pub const MAX_SOUND_SECONDS: f32 = 600.0;
/// Largest file that is read.
const MAX_FILE_BYTES: u64 = 512 << 20;
/// Most sounds heard at once on one pad; the oldest gives way.
const MAX_VOICES: usize = 32;
/// Most copies of one sound playing over each other.
const MAX_OVERLAP: usize = 8;
/// How long a sound takes to fade in or out when started over, stopped or
/// paused part way, so that it never clicks.
const FADE_MS: f32 = 6.0;

/// How a sound answers its key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadMode {
    /// Every press starts it again from the beginning.
    #[default]
    Restart,
    /// Every press plays it once more, over what is still playing.
    Overlap,
    /// A press starts it; the next stops it.
    Toggle,
    /// A press starts it; the next pauses it, the next goes on from there.
    Pause,
    /// It plays while the key is held.
    Hold,
}

/// A key as it is kept with a sound: the key and its modifiers, the same as
/// the application's own hotkeys, and whether the key is LineMix's alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PadKey {
    /// Windows virtual-key code.
    pub key: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ctrl: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub shift: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub win: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub numpad: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub block: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One sound on the pad.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pad {
    /// Unique in the whole configuration: what its key works on.
    pub id: u64,
    pub name: String,
    /// The sound's file.
    pub path: String,
    /// Its own volume, dB.
    pub volume_db: f32,
    pub mode: PadMode,
    /// Starts over by itself when it ends, until stopped.
    pub looped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<PadKey>,
    /// The colour of its tile: 0 for none, else one more than a place in
    /// the application's palette. Only for the eye.
    #[serde(skip_serializing_if = "is_zero")]
    pub color: u8,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

impl Default for Pad {
    fn default() -> Self {
        Self { id: 0, name: String::new(), path: String::new(), volume_db: 0.0, mode: PadMode::default(), looped: false, key: None, color: 0 }
    }
}

impl Pad {
    pub const MIN_VOLUME_DB: f32 = -40.0;
    pub const MAX_VOLUME_DB: f32 = 12.0;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundboardSpec {
    pub pads: Vec<Pad>,
    /// Volume of every sound, dB.
    pub volume_db: f32,
    /// The sounds join the line at the pad's place in the chain, and the
    /// effects after it work on them; otherwise they join after every effect.
    pub through_effects: bool,
}

impl Default for SoundboardSpec {
    fn default() -> Self {
        Self { pads: Vec::new(), volume_db: 0.0, through_effects: false }
    }
}

impl SoundboardSpec {
    pub const MIN_VOLUME_DB: f32 = -40.0;
    pub const MAX_VOLUME_DB: f32 = 12.0;
}

/// What a key or a click asks of a sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadAction {
    /// Its key went down (or it was clicked).
    Press,
    /// Its key came up.
    Release,
    /// Stop it, whatever its way.
    Stop,
    /// Stop every sound on the pad.
    StopAll,
    /// Start what it measures over (a loudness meter's Reset); a pad has
    /// nothing of the kind.
    StartOver,
}

/// A sound being heard, for the pad's window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadPlaying {
    /// The slot the pad sits in, in its chain.
    pub slot: u64,
    pub pad: u64,
    /// How far through, 0 to 1.
    pub progress: f32,
    pub paused: bool,
}

/// What is known about a sound's file.
#[derive(Clone, Debug, PartialEq)]
pub enum SoundStatus {
    Loading,
    Ready { seconds: f32 },
    Failed(String),
}

static STATUS: LazyLock<Mutex<HashMap<String, SoundStatus>>> = LazyLock::new(Default::default);

/// The state of the file at `path`, once any pad has asked for it.
pub fn sound_status(path: &str) -> Option<SoundStatus> {
    STATUS.lock().get(path).cloned()
}

/// A sound ready to play: interleaved stereo at the rate it was asked for.
pub(crate) struct Sound {
    samples: Vec<f32>,
}

impl Sound {
    fn frames(&self) -> usize {
        self.samples.len() / 2
    }
}

type Mailbox = Arc<Mutex<Option<Arc<Sound>>>>;

struct Request {
    path: String,
    rate: u32,
    mailbox: Mailbox,
}

/// Sounds already read, by file and rate, for as long as a pad plays them.
/// A file at a rate.
type SoundKey = (String, u32);

static CACHE: LazyLock<Mutex<HashMap<SoundKey, Weak<Sound>>>> = LazyLock::new(Default::default);

/// The loading thread, and the way to it.
struct Loader {
    requests: Sender<Request>,
    /// Sounds taken off a pad, to be freed there: one can be hundreds of
    /// megabytes, which is no thing to give back on the audio thread. Room
    /// is made once, so that sending does not allocate.
    graveyard: Sender<Vec<Loaded>>,
}

static LOADER: LazyLock<Loader> = LazyLock::new(|| {
    let (requests, wanted) = unbounded::<Request>();
    let (graveyard, buried) = bounded::<Vec<Loaded>>(16);
    let _ = std::thread::Builder::new().name("linemix-sounds".into()).spawn(move || {
        let _media = media::Session::start();
        loop {
            select! {
                recv(wanted) -> request => {
                    let Ok(request) = request else { return };
                    // What was given up goes first: it may hold the last
                    // one waiting for this request.
                    while buried.try_recv().is_ok() {}
                    serve(request);
                }
                // Only to be dropped, here.
                recv(buried) -> pads => {
                    if pads.is_err() {
                        return;
                    }
                }
            }
        }
    });
    Loader { requests, graveyard }
});

/// Read the sound a request asks for (or find it read already) and leave it
/// in its mailbox.
fn serve(request: Request) {
    // Nobody waits for this one any more.
    if Arc::strong_count(&request.mailbox) == 1 {
        return;
    }
    let key = (request.path.clone(), request.rate);
    if let Some(sound) = CACHE.lock().get(&key).and_then(Weak::upgrade) {
        *request.mailbox.lock() = Some(sound);
        return;
    }
    STATUS.lock().entry(request.path.clone()).or_insert(SoundStatus::Loading);
    let status = match load(&request.path, request.rate) {
        Ok(sound) => {
            let seconds = sound.frames() as f32 / request.rate as f32;
            let sound = Arc::new(sound);
            CACHE.lock().insert(key, Arc::downgrade(&sound));
            *request.mailbox.lock() = Some(sound);
            SoundStatus::Ready { seconds }
        }
        Err(reason) => {
            log::warn!("sound {} is unusable: {reason}", request.path);
            SoundStatus::Failed(reason)
        }
    };
    STATUS.lock().insert(request.path, status);
    CACHE.lock().retain(|_, sound| sound.strong_count() > 0);
}

/// Give sounds up without freeing them on this thread. If the way to the
/// loading thread is full, they are freed here after all: that is rare.
fn bury(pads: Vec<Loaded>) {
    if !pads.is_empty() {
        drop(LOADER.graveyard.try_send(pads));
    }
}

/// Whether `path` is on a local drive (`C:\...`): the only files opened.
/// A network path would have Windows log on to somebody's server, and a
/// web address would have it download. A name Windows keeps for a device
/// is not a file either (see [`is_device_name`]).
pub fn is_local_file(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
        && !path[2..].contains(':')
        && !path.chars().any(char::is_control)
        && !is_device_name(path)
}

/// Whether the last part of `path` is a name Windows keeps for a device
/// (`CON`, `NUL`, `COM1`...), in any case and with any extension
/// (`con.wav`): in any folder it opens the device, and reading one can wait
/// for ever, holding up every other sound behind it.
fn is_device_name(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    // What comes before the first dot, without spaces at its end.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    // COM0 to COM9 and LPT0 to LPT9, and the same with a raised 1, 2 or 3.
    stem.strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|number| matches!(number, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

/// Read the file at `path` for a hotkey's sound (see `crate::cue`): stereo
/// at `rate`, read as a soundboard reads its sounds.
pub(crate) fn load_for_cue(path: &str, rate: u32) -> Result<Vec<f32>, String> {
    let _media = media::Session::start();
    load(path, rate).map(|sound| sound.samples)
}

/// Read the file at `path` and bring it to `rate`, stereo.
fn load(path: &str, rate: u32) -> Result<Sound, String> {
    if !is_local_file(path) {
        return Err("only files on this computer's drives are played".into());
    }
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    // A folder, or a device behind a file's name, is not opened: reading
    // some of them never ends.
    if !metadata.is_file() {
        return Err("this is not a file".into());
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err("the file is too large".into());
    }
    let (channels, from) = decode(path)?;
    let longest = (MAX_SOUND_SECONDS * from as f32) as usize;
    let (left, right) = match channels.as_slice() {
        [] => return Err("there is no sound in it".into()),
        [mono] => (mono, mono),
        [left, right, ..] => (left, right),
    };
    let frames = left.len().min(right.len()).min(longest);
    if frames == 0 {
        return Err("there is no sound in it".into());
    }
    let mut stereo = Vec::with_capacity(frames * 2);
    for frame in 0..frames {
        stereo.push(left[frame]);
        stereo.push(right[frame]);
    }
    // The channels as they were read are not needed past here.
    drop(channels);
    let samples = if from == rate { stereo } else { crate::dsp::resample_all(&stereo, from, rate) };
    if samples.is_empty() {
        return Err("there is no sound in it".into());
    }
    Ok(Sound { samples })
}

/// The channels of a file and its rate: WAV here, anything else by Windows.
fn decode(path: &str) -> Result<(Vec<Vec<f32>>, u32), String> {
    let bytes_start = {
        use std::io::Read;
        let mut head = [0u8; 12];
        let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        let read = file.read(&mut head).map_err(|error| error.to_string())?;
        head[..read].to_vec()
    };
    if bytes_start.len() == 12 && &bytes_start[0..4] == b"RIFF" && &bytes_start[8..12] == b"WAVE" {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        // What is past the longest sound played is never decoded.
        if let Ok(wave) = super::convolve::read_wav_part(&bytes, MAX_SOUND_SECONDS) {
            return Ok((wave.channels, wave.rate));
        }
        // A WAV of a kind not read here (compressed): Windows may know it.
    }
    media::decode(path)
}

/// Windows' own decoders, through Media Foundation.
mod media {
    use windows::Win32::Media::MediaFoundation::{
        IMFMediaType, IMFSourceReader, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MFAudioFormat_Float,
        MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFSTARTUP_LITE, MFShutdown, MFStartup,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::core::PCWSTR;

    /// Media Foundation's version, as `MFStartup` wants it.
    const MF_VERSION: u32 = 0x0002_0070;

    /// Media Foundation, started on this thread for as long as it lives.
    pub(super) struct Session {
        com: bool,
        started: bool,
    }

    impl Session {
        pub(super) fn start() -> Self {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            let started = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok() };
            Self { com, started }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            unsafe {
                if self.started {
                    let _ = MFShutdown();
                }
                if self.com {
                    CoUninitialize();
                }
            }
        }
    }

    pub(super) fn decode(path: &str) -> Result<(Vec<Vec<f32>>, u32), String> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let fail = |error: windows::core::Error| error.message().trim().to_owned();
        unsafe {
            let reader: IMFSourceReader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None).map_err(|error| {
                // What Windows says about a file it has no decoder for.
                if error.code().0 as u32 == 0xC00D_36C4 { "Windows cannot read this kind of file".to_owned() } else { fail(error) }
            })?;
            let first = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).map_err(fail)?;
            reader.SetStreamSelection(first, true).map_err(|_| "there is no sound in it".to_owned())?;
            let wanted: IMFMediaType = MFCreateMediaType().map_err(fail)?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(fail)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).map_err(fail)?;
            reader.SetCurrentMediaType(first, None, &wanted).map_err(fail)?;
            let got = reader.GetCurrentMediaType(first).map_err(fail)?;
            let channels = got.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).map_err(fail)? as usize;
            let rate = got.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map_err(fail)?;
            if channels == 0 || !(8000..=768_000).contains(&rate) {
                return Err("an impossible format".into());
            }
            let longest = (super::MAX_SOUND_SECONDS * rate as f32) as usize;
            let mut out: Vec<Vec<f32>> = vec![Vec::new(); channels.min(2)];
            loop {
                let mut flags = 0u32;
                let mut sample = None;
                reader.ReadSample(first, 0, None, Some(&mut flags), None, Some(&mut sample)).map_err(fail)?;
                if let Some(sample) = sample {
                    let buffer = sample.ConvertToContiguousBuffer().map_err(fail)?;
                    let mut data = std::ptr::null_mut();
                    let mut length = 0u32;
                    buffer.Lock(&mut data, None, Some(&mut length)).map_err(fail)?;
                    if !data.is_null() {
                        let values = std::slice::from_raw_parts(data as *const f32, length as usize / 4);
                        for frame in values.chunks_exact(channels) {
                            for (channel, value) in out.iter_mut().zip(frame) {
                                channel.push(if value.is_finite() { *value } else { 0.0 });
                            }
                        }
                    }
                    let _ = buffer.Unlock();
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || out[0].len() >= longest {
                    break;
                }
            }
            Ok((out, rate))
        }
    }
}

// ------------------------------------------------------------- playing ----

/// A sound of the pad as the audio thread has it.
struct Loaded {
    id: u64,
    path: String,
    gain: f32,
    mode: PadMode,
    looped: bool,
    mailbox: Mailbox,
    sound: Option<Arc<Sound>>,
}

/// One sound being heard.
struct Voice {
    pad: u64,
    /// Frames played.
    position: usize,
    /// Its loudness right now, 0 to 1, and where it is going.
    level: f32,
    target: f32,
    /// It is to rest at silence, keeping its place, rather than end.
    pausing: bool,
    paused: bool,
}

pub(crate) struct SoundboardUnit {
    rate: u32,
    spec: SoundboardSpec,
    pads: Vec<Loaded>,
    voices: Vec<Voice>,
    master: f32,
    /// Loudness change per frame while fading.
    step: f32,
    /// What is playing, for the window; and whether it changed since told.
    playing: Vec<PadPlaying>,
    told_quiet: bool,
}

fn db_to_gain(db: f32) -> f32 {
    if db.is_finite() { 10f32.powf(db / 20.0) } else { 1.0 }
}

impl SoundboardUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            rate: sample_rate,
            spec: SoundboardSpec::default(),
            pads: Vec::new(),
            voices: Vec::with_capacity(MAX_VOICES),
            master: 1.0,
            step: 1.0 / (FADE_MS / 1000.0 * sample_rate as f32).max(1.0),
            playing: Vec::with_capacity(MAX_VOICES),
            told_quiet: true,
        }
    }

    fn configure(&mut self, spec: &SoundboardSpec) {
        let count = spec.pads.len().min(MAX_PADS);
        let mut old = std::mem::take(&mut self.pads);
        for pad in &spec.pads[..count] {
            let volume = pad.volume_db.clamp(Pad::MIN_VOLUME_DB, Pad::MAX_VOLUME_DB);
            // A sound already read for this pad from the same file is kept.
            let kept = old.iter().position(|loaded| loaded.id == pad.id && loaded.path == pad.path).map(|index| old.swap_remove(index));
            let loaded = match kept {
                Some(mut loaded) => {
                    loaded.gain = db_to_gain(volume);
                    loaded.mode = pad.mode;
                    loaded.looped = pad.looped;
                    loaded
                }
                None => {
                    let mailbox = Mailbox::default();
                    if !pad.path.is_empty() {
                        let _ = LOADER.requests.send(Request { path: pad.path.clone(), rate: self.rate, mailbox: mailbox.clone() });
                    }
                    Loaded {
                        id: pad.id,
                        path: pad.path.clone(),
                        gain: db_to_gain(volume),
                        mode: pad.mode,
                        looped: pad.looped,
                        mailbox,
                        sound: None,
                    }
                }
            };
            self.pads.push(loaded);
        }
        // Sounds taken off the pad, or given another file: they may be the
        // last hold on a long one, which is freed elsewhere.
        bury(old);
        // A sound taken off the pad, or given another file, stops.
        let pads = &self.pads;
        self.voices.retain(|voice| pads.iter().any(|pad| pad.id == voice.pad && pad.sound.is_some()));
        self.master = db_to_gain(spec.volume_db.clamp(SoundboardSpec::MIN_VOLUME_DB, SoundboardSpec::MAX_VOLUME_DB));
        self.spec.clone_from(spec);
    }

    /// Start pad `pad` from the beginning, making room if need be.
    fn start(&mut self, pad: u64) {
        if self.voices.len() >= MAX_VOICES {
            self.voices.remove(0);
        }
        // Begun at full loudness: its own first sample is where it starts.
        self.voices.push(Voice { pad, position: 0, level: 1.0, target: 1.0, pausing: false, paused: false });
    }

    /// Fade out every voice of pad `pad` (or of every pad).
    fn stop(&mut self, pad: Option<u64>) {
        for voice in self.voices.iter_mut().filter(|voice| pad.is_none_or(|pad| voice.pad == pad)) {
            voice.target = 0.0;
            voice.pausing = false;
            if voice.paused {
                voice.level = 0.0;
            }
        }
    }

    /// Voices of `pad` that are heard or about to be (not fading away).
    fn sounding(&self, pad: u64) -> impl Iterator<Item = &Voice> {
        self.voices.iter().filter(move |voice| voice.pad == pad && (voice.target > 0.0 || voice.pausing || voice.paused))
    }

    /// Whether anything is being heard (not just waiting, paused).
    #[cfg(test)]
    fn makes_sound(&self) -> bool {
        self.voices.iter().any(|voice| !voice.paused)
    }

    /// Add every voice into `stereo`.
    fn mix(&mut self, stereo: &mut [f32]) {
        if self.voices.is_empty() {
            return;
        }
        let step = self.step;
        let master = self.master;
        for voice in &mut self.voices {
            if voice.paused {
                continue;
            }
            let Some(pad) = self.pads.iter().find(|pad| pad.id == voice.pad) else {
                voice.level = 0.0;
                voice.target = 0.0;
                continue;
            };
            let Some(sound) = &pad.sound else { continue };
            let frames = sound.frames();
            let gain = pad.gain * master;
            for out in stereo.chunks_exact_mut(2) {
                if voice.position >= frames {
                    if pad.looped && frames > 0 {
                        voice.position = 0;
                    } else {
                        voice.level = 0.0;
                        voice.target = 0.0;
                        break;
                    }
                }
                if voice.level != voice.target {
                    voice.level = if voice.level < voice.target { (voice.level + step).min(voice.target) } else { (voice.level - step).max(voice.target) };
                    if voice.level == 0.0 && voice.target == 0.0 {
                        if voice.pausing {
                            voice.paused = true;
                            voice.pausing = false;
                        }
                        break;
                    }
                }
                let at = voice.position * 2;
                let g = gain * voice.level;
                out[0] += sound.samples[at] * g;
                out[1] += sound.samples[at + 1] * g;
                voice.position += 1;
            }
        }
        self.voices.retain(|voice| voice.paused || voice.level > 0.0 || voice.target > 0.0);
    }
}

impl Drop for SoundboardUnit {
    fn drop(&mut self) {
        // The pad taken out of its chain, on the audio thread.
        bury(std::mem::take(&mut self.pads));
    }
}

impl Processor for SoundboardUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Soundboard(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        for pad in &mut self.pads {
            if pad.sound.is_none()
                && let Some(mut mailbox) = pad.mailbox.try_lock()
            {
                pad.sound = mailbox.take();
            }
        }
        if self.spec.through_effects {
            self.mix(stereo);
        }
    }

    fn mix_after(&mut self, stereo: &mut [f32]) {
        if !self.spec.through_effects {
            self.mix(stereo);
        }
    }

    fn clear(&mut self) {
        // Switched back on after a while: nothing goes on where it was.
        self.voices.clear();
    }

    fn event(&mut self, pad: u64, action: PadAction) {
        let Some(index) = self.pads.iter().position(|loaded| loaded.id == pad) else {
            if action == PadAction::StopAll {
                self.stop(None);
            }
            return;
        };
        let (mode, ready) = (self.pads[index].mode, self.pads[index].sound.is_some());
        match action {
            PadAction::StopAll => self.stop(None),
            PadAction::Stop => self.stop(Some(pad)),
            PadAction::StartOver => {}
            PadAction::Release => {
                if mode == PadMode::Hold {
                    self.stop(Some(pad));
                }
            }
            PadAction::Press if !ready => {}
            PadAction::Press => match mode {
                PadMode::Restart | PadMode::Hold => {
                    self.stop(Some(pad));
                    self.start(pad);
                }
                PadMode::Overlap => {
                    if self.sounding(pad).count() >= MAX_OVERLAP
                        && let Some(oldest) = self.voices.iter_mut().find(|voice| voice.pad == pad && voice.target > 0.0)
                    {
                        oldest.target = 0.0;
                    }
                    self.start(pad);
                }
                PadMode::Toggle => {
                    if self.sounding(pad).next().is_some() {
                        self.stop(Some(pad));
                    } else {
                        self.start(pad);
                    }
                }
                PadMode::Pause => {
                    let voice = self.voices.iter_mut().rev().find(|voice| voice.pad == pad && (voice.target > 0.0 || voice.pausing || voice.paused));
                    match voice {
                        Some(voice) if voice.paused || voice.pausing => {
                            voice.paused = false;
                            voice.pausing = false;
                            voice.target = 1.0;
                        }
                        Some(voice) => {
                            voice.target = 0.0;
                            voice.pausing = true;
                        }
                        None => self.start(pad),
                    }
                }
            },
        }
    }

    fn is_generator(&self) -> bool {
        true
    }

    fn playing(&mut self, slot: u64) -> Option<&[PadPlaying]> {
        if self.voices.is_empty() && self.told_quiet {
            return None;
        }
        self.told_quiet = self.voices.is_empty();
        self.playing.clear();
        for voice in &self.voices {
            let frames = self.pads.iter().find(|pad| pad.id == voice.pad).and_then(|pad| pad.sound.as_ref()).map_or(1, |sound| sound.frames().max(1));
            self.playing.push(PadPlaying { slot, pad: voice.pad, progress: voice.position as f32 / frames as f32, paused: voice.paused });
        }
        Some(&self.playing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_with(sound: Vec<f32>, mode: PadMode, looped: bool) -> SoundboardUnit {
        let mut unit = SoundboardUnit::new(48000);
        let pad = Pad { id: 7, name: "x".into(), path: String::new(), mode, looped, ..Pad::default() };
        unit.apply(&Effect::Soundboard(SoundboardSpec { pads: vec![pad], ..SoundboardSpec::default() }));
        unit.pads[0].sound = Some(Arc::new(Sound { samples: sound }));
        unit
    }

    /// One block of silence through the unit, the way a chain runs it.
    fn block(unit: &mut SoundboardUnit, frames: usize) -> Vec<f32> {
        let mut audio = vec![0.0f32; frames * 2];
        unit.run(&mut audio);
        unit.mix_after(&mut audio);
        audio
    }

    fn ones(frames: usize) -> Vec<f32> {
        vec![0.5; frames * 2]
    }

    #[test]
    fn a_press_plays_the_sound_once_into_the_line() {
        let mut unit = unit_with(ones(100), PadMode::Restart, false);
        assert!(block(&mut unit, 64).iter().all(|s| *s == 0.0));
        unit.event(7, PadAction::Press);
        let first = block(&mut unit, 64);
        assert!(first.iter().all(|s| (*s - 0.5).abs() < 1e-6));
        let second = block(&mut unit, 64);
        // 36 frames were left; then it is over.
        assert!(second[..72].iter().all(|s| (*s - 0.5).abs() < 1e-6));
        assert!(second[72..].iter().all(|s| *s == 0.0));
        assert!(!unit.makes_sound());
    }

    #[test]
    fn restart_starts_over_and_never_doubles() {
        let mut unit = unit_with((0..2000).map(|i| (i / 2) as f32 * 1e-4).collect(), PadMode::Restart, false);
        unit.event(7, PadAction::Press);
        block(&mut unit, 500);
        unit.event(7, PadAction::Press);
        let audio = block(&mut unit, 600);
        // The old one fades out over a few milliseconds while the new one
        // starts; after that only one is heard.
        assert_eq!(unit.voices.len(), 1);
        assert!((audio[1000] - 500.0 * 1e-4).abs() < 1e-6);
    }

    #[test]
    fn overlap_plays_over_itself() {
        let mut unit = unit_with(ones(1000), PadMode::Overlap, false);
        unit.event(7, PadAction::Press);
        block(&mut unit, 10);
        unit.event(7, PadAction::Press);
        let audio = block(&mut unit, 10);
        assert!((audio[0] - 1.0).abs() < 1e-6);
        for _ in 0..20 {
            unit.event(7, PadAction::Press);
        }
        block(&mut unit, 1000);
        assert!(unit.voices.iter().filter(|voice| voice.target > 0.0).count() <= MAX_OVERLAP);
    }

    #[test]
    fn toggle_starts_and_stops() {
        let mut unit = unit_with(ones(100_000), PadMode::Toggle, false);
        unit.event(7, PadAction::Press);
        assert!(block(&mut unit, 10)[0] > 0.0);
        unit.event(7, PadAction::Press);
        block(&mut unit, 1000);
        assert!(block(&mut unit, 10).iter().all(|s| *s == 0.0));
        // And from the beginning again.
        unit.event(7, PadAction::Press);
        block(&mut unit, 5);
        assert_eq!(unit.voices[0].position, 5);
    }

    #[test]
    fn pause_goes_on_where_it_was() {
        let mut unit = unit_with(ones(100_000), PadMode::Pause, false);
        unit.event(7, PadAction::Press);
        block(&mut unit, 1000);
        unit.event(7, PadAction::Press);
        block(&mut unit, 1000);
        assert!(unit.voices[0].paused);
        let at = unit.voices[0].position;
        assert!(block(&mut unit, 100).iter().all(|s| *s == 0.0));
        unit.event(7, PadAction::Press);
        block(&mut unit, 100);
        assert_eq!(unit.voices[0].position, at + 100);
        assert!(!unit.makes_sound() || unit.voices[0].level > 0.0);
    }

    #[test]
    fn hold_plays_only_while_held_and_loops_go_round() {
        let mut unit = unit_with(ones(50), PadMode::Hold, true);
        unit.event(7, PadAction::Press);
        let audio = block(&mut unit, 500);
        assert!(audio.iter().all(|s| (*s - 0.5).abs() < 1e-6), "a loop never stops by itself");
        unit.event(7, PadAction::Release);
        block(&mut unit, 1000);
        assert!(unit.voices.is_empty());
    }

    #[test]
    fn stopping_fades_instead_of_clicking() {
        let mut unit = unit_with(ones(100_000), PadMode::Toggle, false);
        unit.event(7, PadAction::Press);
        block(&mut unit, 10);
        unit.event(7, PadAction::StopAll);
        let audio = block(&mut unit, 1000);
        let left: Vec<f32> = audio.iter().step_by(2).copied().collect();
        // Down step by step, never a jump of more than a fade step.
        for pair in left.windows(2) {
            assert!(pair[1] <= pair[0] + 1e-6 && pair[0] - pair[1] < 0.01, "{pair:?}");
        }
        assert_eq!(*left.last().unwrap(), 0.0);
    }

    #[test]
    fn only_local_files_are_opened() {
        for path in [r"\\server\share\horn.mp3", "https://example.com/horn.mp3", r"C:\x.mp3:stream", "horn.mp3"] {
            assert!(!is_local_file(path), "{path}");
            assert!(load(path, 48000).is_err());
        }
        assert!(is_local_file(r"C:\Sounds\horn.mp3"));
        // Names Windows keeps for devices, in any folder, case and extension.
        for path in [
            r"C:\x\CON",
            r"C:\x\con.wav",
            r"C:\NUL",
            r"C:\x\Aux.mp3",
            r"C:\x\prn.tar.gz",
            r"C:\x\COM1",
            r"C:/x/lpt9.wav",
            r"C:\x\CON .wav",
            r"C:\x\conin$",
            r"C:\x\COM².mp3",
        ] {
            assert!(!is_local_file(path), "{path}");
            assert!(load(path, 48000).is_err());
        }
        // Only those names: longer ones that start the same are files.
        for path in [r"C:\x\console.wav", r"C:\x\COM10.wav", r"C:\x\nullify.mp3", r"C:\x\com.wav", r"C:\CON\horn.mp3"] {
            assert!(is_local_file(path), "{path}");
        }
        // A folder is not read.
        let folder = std::env::temp_dir();
        assert!(load(&folder.to_string_lossy(), 48000).is_err());
    }

    /// A WAV file of `frames` frames of a steady 0.5, 16-bit stereo at 48 kHz.
    fn steady_wav(path: &std::path::Path, frames: usize) {
        let data = (frames * 4) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        for value in [1u16, 2] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        for value in [48000u32, 192000] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        for value in [4u16, 16] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        for _ in 0..frames * 2 {
            wav.extend_from_slice(&16384i16.to_le_bytes());
        }
        std::fs::write(path, &wav).unwrap();
    }

    #[test]
    fn a_key_reaches_the_pad_through_the_chain_and_the_effects_below_only_when_asked() {
        use crate::fx::{ChainShared, ChainSpec, ChainState, Slot, StereoSpec};
        let dir = std::env::temp_dir().join(format!("linemix-pad-chain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("steady.wav");
        steady_wav(&path, 48000);
        for through in [false, true] {
            let pad = Pad { id: 9, name: "x".into(), path: path.to_string_lossy().into_owned(), ..Pad::default() };
            let quieter = StereoSpec { gain_db: -20.0, ..StereoSpec::default() };
            let chain = ChainSpec::from_slots(vec![
                Slot { id: 1, enabled: true, effect: Effect::Soundboard(SoundboardSpec { pads: vec![pad], through_effects: through, ..SoundboardSpec::default() }), key_id: 0, key: None, key_mode: Default::default() },
                Slot { id: 2, enabled: true, effect: Effect::Stereo(quieter), key_id: 0, key: None, key_mode: Default::default() },
            ]);
            let shared = ChainShared::new();
            shared.set(&chain);
            let mut state = ChainState::new(48000);
            state.prepare(&shared);
            assert!(state.has_generator());
            // The file is read on its own thread: press until it plays.
            let mut audio = vec![0.0f32; 960];
            for _ in 0..400 {
                shared.pad(1, 9, PadAction::Press);
                audio.fill(0.0);
                state.process(&shared, &mut audio);
                if audio[400] != 0.0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(matches!(sound_status(&path.to_string_lossy()), Some(SoundStatus::Ready { .. })));
            let level = audio[400];
            if through {
                // The stereo effect below the pad made it 20 dB quieter.
                assert!((level - 0.05).abs() < 0.005, "{level}");
            } else {
                assert!((level - 0.5).abs() < 0.005, "{level}");
            }
            assert!(shared.pad_playing(1).iter().any(|(pad, progress, _)| *pad == 9 && *progress > 0.0));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real compressed file through Windows' decoders: run with
    /// `LINEMIX_TEST_SOUND` naming one (an MP3, an M4A...).
    #[test]
    #[ignore]
    fn a_compressed_file_is_read_by_windows() {
        let Some(path) = std::env::var_os("LINEMIX_TEST_SOUND") else { return };
        let path = path.to_string_lossy().into_owned();
        let _media = media::Session::start();
        let started = std::time::Instant::now();
        let sound = load(&path, 48000).unwrap();
        let seconds = sound.frames() as f32 / 48000.0;
        let peak = sound.samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        println!("{path}: {seconds:.2} s, peak {peak:.3}, read in {:?}", started.elapsed());
        assert!(seconds > 0.5 && peak > 0.01);
    }

    #[test]
    fn a_wav_file_is_read_and_brought_to_the_rate() {
        let dir = std::env::temp_dir().join(format!("linemix-pad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("beep.wav");
        // 0.1 s of 16-bit mono at 24 kHz.
        let samples: Vec<i16> = (0..2400).map(|i| ((i as f32 * 0.1).sin() * 16000.0) as i16).collect();
        let mut wav = Vec::new();
        let data = samples.len() as u32 * 2;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&24000u32.to_le_bytes());
        wav.extend_from_slice(&48000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        for sample in &samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&path, &wav).unwrap();
        let sound = load(&path.to_string_lossy(), 48000).unwrap();
        // Twice the rate: twice the frames, both sides the same.
        assert!((sound.frames() as i64 - 4800).abs() <= 2, "{}", sound.frames());
        assert!(sound.samples.chunks_exact(2).all(|frame| frame[0] == frame[1]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
