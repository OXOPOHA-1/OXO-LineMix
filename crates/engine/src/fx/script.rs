//! JS effects: effects written as text files in a small language of their
//! own (see [`super::eel`]), with sliders described at the top of the file.
//!
//! The file is read and compiled away from the audio thread, on first
//! mention, and kept: every line that uses the same file shares the
//! compiled code and has its own numbers. Until the code arrives, and if it
//! cannot be run at all, the sound passes unchanged.
//!
//! What such a file can ask of its host and does not get here: drawing a
//! window of its own, MIDI, text strings, and writing files. A file that
//! needs one of those is refused with the reason, not run halfway.
//!
//! Data files are read, never written: a slider that chooses a file
//! (`slider1:/amp_models:none:Model`) lists the folder of that name in the
//! effects' data folder, which is the folder `Data` next to the effect's
//! file or next to one of the folders above it (`...\JS\Data` for an effect
//! in `...\JS\Effects\guitar`). Every file of such a folder is read and
//! taken apart when the effect is loaded, so that choosing one on the
//! slider costs the audio thread no reading.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use crossbeam_channel::{Sender, bounded, select, unbounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::eel::{DataFile, Program, State};
use super::{Effect, Processor};
use crate::dsp::CHANNELS;

/// Most sliders one effect can have.
pub const MAX_SLIDERS: usize = 64;
/// Loop turns allowed while starting up, per block, and per sample.
const INIT_TURNS: u32 = 1 << 24;
const BLOCK_TURNS: u32 = 1 << 20;
const SAMPLE_TURNS: u32 = 1 << 16;
/// What is read of a folder of data files: this many files, each up to this
/// size, all together up to the last.
const MAX_DATA_FILES: usize = 256;
const MAX_DATA_FILE_BYTES: u64 = 16 << 20;
const MAX_DATA_BYTES: u64 = 64 << 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptSpec {
    /// The effect's file.
    pub path: String,
    /// The sliders' values, in the order the file lists them. Missing ones
    /// take the file's defaults.
    pub values: Vec<f32>,
}

/// One slider as the file describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct SliderInfo {
    pub name: String,
    pub default: f32,
    pub min: f32,
    pub max: f32,
    /// 0 when the file gives none.
    pub step: f32,
    /// Names of the positions, for a slider that is a list of choices.
    pub choices: Vec<String>,
    /// The file asks for this one not to be shown.
    pub hidden: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScriptInfo {
    pub name: String,
    pub sliders: Vec<SliderInfo>,
}

struct Compiled {
    info: Arc<ScriptInfo>,
    program: Program,
    init: Option<u32>,
    slider: Option<u32>,
    block: Option<u32>,
    sample: Option<u32>,
    /// The variable of each slider, in the order of `info.sliders`.
    slider_slots: Vec<u32>,
    srate: u32,
    samplesblock: u32,
    spl: [u32; CHANNELS],
    pdc_delay: u32,
    /// Variables a host sets once: name's slot and value.
    fixed: Vec<(u32, f64)>,
}

/// A file once read: its code, or why it has none.
type Known = Result<Arc<Compiled>, String>;

/// When a file was last written and how long it is: a file saved again
/// shows a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

fn stamp(path: &str) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(Stamp { modified: metadata.modified().ok(), len: metadata.len() })
}

/// What is known of one file.
struct Entry {
    /// The file as it was read last.
    stamp: Option<Stamp>,
    /// The code that runs: the newest that compiled, or why none did.
    known: Known,
    /// Why the file as it is now cannot be run, while an older version of
    /// it still does.
    problem: Option<String>,
}

static CACHE: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);

fn compile_file(path: &str) -> Known {
    let data = data_root(Path::new(path));
    let result = std::fs::read(path).map_err(|error| error.to_string()).and_then(|bytes| compile_with(&decode(&bytes), data.as_deref())).map(Arc::new);
    if let Err(reason) = &result {
        log::warn!("JS effect {path} cannot be run: {reason}");
    }
    result
}

fn compiled(path: &str) -> Known {
    if let Some(entry) = CACHE.lock().get(path) {
        return entry.known.clone();
    }
    let stamped = stamp(path);
    let known = compile_file(path);
    CACHE.lock().insert(path.to_owned(), Entry { stamp: stamped, known: known.clone(), problem: None });
    known
}

/// What the file at `path` calls itself and which sliders it has, or why it
/// cannot be run. Reads and compiles the file the first time it is asked.
pub fn script_info(path: &str) -> Result<Arc<ScriptInfo>, String> {
    compiled(path).map(|compiled| compiled.info.clone())
}

/// Why the file at `path`, saved again, cannot be run, while the version
/// read before it goes on playing; `None` when there is nothing wrong.
pub fn script_problem(path: &str) -> Option<String> {
    CACHE.lock().get(path).and_then(|entry| entry.problem.clone())
}

/// Read again every file that was saved since it was last read. Gives the
/// files whose new code compiled, to be put into the lines that run them.
/// A file that no longer compiles keeps its older code running and says
/// why in [`script_problem`].
fn recheck() -> Vec<(String, Arc<Compiled>)> {
    let paths: Vec<(String, Option<Stamp>)> = CACHE.lock().iter().map(|(path, entry)| (path.clone(), entry.stamp)).collect();
    let mut renewed = Vec::new();
    for (path, before) in paths {
        let now = stamp(&path);
        // A file that went away (being saved over, say) is left as it was.
        if now.is_none() || now == before {
            continue;
        }
        let result = compile_file(&path);
        let mut cache = CACHE.lock();
        let Some(entry) = cache.get_mut(&path) else { continue };
        entry.stamp = now;
        match result {
            Ok(code) => {
                log::info!("JS effect {path} was saved again and is running anew");
                entry.known = Ok(code.clone());
                entry.problem = None;
                renewed.push((path, code));
            }
            Err(reason) if entry.known.is_ok() => entry.problem = Some(reason),
            Err(reason) => entry.known = Err(reason),
        }
    }
    renewed
}

/// How often the files of running effects are looked at for a new save.
const RECHECK_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// These files are older than the habit of UTF-8: a byte that is not valid
/// UTF-8 is taken as the Latin-1 character of the same number.
fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().map(|byte| *byte as char).collect(),
    }
}

/// The folder data files are looked for in: `Data` beside the effect's
/// file, or beside one of the few folders above it (`...\JS\Data` for
/// `...\JS\Effects\author\effect`), and never further up: an effect only
/// reads what was put next to it.
fn data_root(effect: &Path) -> Option<PathBuf> {
    effect.ancestors().skip(1).take(DATA_LEVELS).map(|folder| folder.join("Data")).find(|candidate| candidate.is_dir())
}

/// How many folders above an effect's file its data folder may be found.
const DATA_LEVELS: usize = 4;

/// The folder a slider takes its files from, below the data folder `data`:
/// only names going down. A file that says `..`, a drive or a root (to read
/// somebody's documents, say) gets nothing.
fn data_folder(data: &Path, folder: &str) -> Option<PathBuf> {
    let mut path = data.to_path_buf();
    for part in Path::new(folder.trim_matches(['/', '\\'])).components() {
        match part {
            std::path::Component::Normal(name) => path.push(name),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    Some(path)
}

/// A slider that chooses a file: the folder, below the data folder, and
/// the name of the file it starts on.
struct FileChoice {
    folder: String,
    default: String,
}

/// A slider as declared: its number, its own variable name if it has one,
/// its description, and the folder it chooses a file from, if it does.
type Declared = (usize, Option<String>, SliderInfo, Option<FileChoice>);

/// The files of `folder`, in the order a slider lists them: by name.
fn data_files(folder: &Path) -> Vec<(String, Arc<DataFile>)> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|path| path.is_file()).collect();
    paths.sort_by_key(|path| path.file_name().map(|name| name.to_string_lossy().to_lowercase()));
    let mut total = 0u64;
    let mut files = Vec::new();
    for path in paths.into_iter().take(MAX_DATA_FILES) {
        let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(u64::MAX);
        if size > MAX_DATA_FILE_BYTES || total + size > MAX_DATA_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        total += size;
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        files.push((name, Arc::new(DataFile::parse(&bytes))));
    }
    files
}

/// `sliderN:` lines look like `0<-60,12,0.1>Gain (dB)`, optionally with a
/// list of choices `{Off,On}` inside the brackets and a variable name and
/// `=` in front. Gives the slider's number, variable and description.
fn slider_line(line: &str) -> Option<Result<Declared, String>> {
    let rest = line.strip_prefix("slider")?;
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let number: usize = rest[..digits].parse().ok()?;
    let rest = rest[digits..].strip_prefix(':')?;
    if !(1..=MAX_SLIDERS).contains(&number) {
        return Some(Err(format!("slider {number} is out of range")));
    }
    if let Some(choice) = rest.trim_start().strip_prefix('/') {
        // "/folder:default:Name": a list of the files in a folder.
        let mut parts = choice.splitn(3, ':');
        let folder = parts.next().unwrap_or("").trim().to_owned();
        let default = parts.next().unwrap_or("").trim().to_owned();
        let name = parts.next().unwrap_or("").trim();
        let info = SliderInfo {
            name: name.trim_start_matches('-').trim().to_owned(),
            default: 0.0,
            min: 0.0,
            max: 0.0,
            step: 1.0,
            choices: Vec::new(),
            hidden: name.starts_with('-'),
        };
        return Some(Ok((number, None, info, Some(FileChoice { folder, default }))));
    }
    // An own variable name: "gain_db=0<...>".
    let (alias, rest) = match rest.split_once('=') {
        Some((name, after)) if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.') && !name.starts_with(|c: char| c.is_ascii_digit()) => {
            (Some(name.trim().to_owned()), after)
        }
        _ => (None, rest),
    };
    let number_at_start = |text: &str| -> (f32, usize) {
        let length = text.char_indices().take_while(|(index, c)| c.is_ascii_digit() || *c == '.' || (*index == 0 && (*c == '-' || *c == '+'))).count();
        (text[..length].parse().unwrap_or(0.0), length)
    };
    let rest = rest.trim_start();
    let (default, used) = number_at_start(rest);
    let rest = &rest[used..];
    let mut info = SliderInfo { name: String::new(), default, min: 0.0, max: 1.0, step: 0.0, choices: Vec::new(), hidden: false };
    let name = match (rest.find('<'), rest.find('>')) {
        (Some(open), Some(close)) if open < close => {
            let inside = &rest[open + 1..close];
            let (numbers, choices) = match (inside.find('{'), inside.rfind('}')) {
                (Some(from), Some(to)) if from < to => (&inside[..from], Some(&inside[from + 1..to])),
                _ => (inside, None),
            };
            let mut numbers = numbers.split(',').map(|number| number.trim().parse::<f32>().unwrap_or(0.0));
            info.min = numbers.next().unwrap_or(0.0);
            info.max = numbers.next().unwrap_or(1.0);
            info.step = numbers.next().unwrap_or(0.0);
            if let Some(choices) = choices {
                info.choices = choices.split(',').map(|choice| choice.trim().to_owned()).collect();
            }
            &rest[close + 1..]
        }
        _ => rest.trim_start_matches(','),
    };
    let name = name.trim();
    info.hidden = name.starts_with('-');
    info.name = name.trim_start_matches('-').trim().to_owned();
    if info.min > info.max {
        std::mem::swap(&mut info.min, &mut info.max);
    }
    if !info.default.is_finite() || !info.min.is_finite() || !info.max.is_finite() || !info.step.is_finite() {
        return Some(Err(format!("slider {number} has impossible numbers")));
    }
    Some(Ok((number, alias, info, None)))
}

/// Compile an effect's text that has no data files.
#[cfg(test)]
fn compile(text: &str) -> Result<Compiled, String> {
    compile_with(text, None)
}

/// Compile an effect's text; `data` is the folder its data files are in.
fn compile_with(text: &str, data: Option<&Path>) -> Result<Compiled, String> {
    let mut name = String::new();
    let mut sliders: Vec<Declared> = Vec::new();
    let mut sections: HashMap<&str, String> = HashMap::new();
    let mut current: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if let Some(rest) = trimmed.strip_prefix('@') {
            let word = rest.split_whitespace().next().unwrap_or("");
            current = Some(match word {
                "init" => "init",
                "slider" => "slider",
                "block" => "block",
                "sample" => "sample",
                // A window of its own and saved state: not run here.
                _ => "other",
            });
            continue;
        }
        match current {
            Some(section) => {
                let code = sections.entry(section).or_default();
                code.push_str(line);
                code.push('\n');
            }
            None => {
                if let Some(rest) = trimmed.strip_prefix("desc:") {
                    if name.is_empty() {
                        name = rest.trim().to_owned();
                    }
                } else if let Some(slider) = slider_line(trimmed) {
                    let slider = slider?;
                    if !sliders.iter().any(|(number, ..)| *number == slider.0) {
                        sliders.push(slider);
                    }
                } else if trimmed.starts_with("import ") {
                    return Err("it is built from other files".into());
                }
            }
        }
    }
    if !sections.contains_key("sample") && !sections.contains_key("block") {
        return Err("it has no code that works on sound".into());
    }

    let mut program = Program::new();
    let mut slider_slots = Vec::new();
    for (number, alias, info, choice) in &mut sliders {
        let slot = match alias {
            Some(alias) => program.variable(alias),
            None => program.variable(&format!("slider{number}")),
        };
        slider_slots.push(slot);
        if let Some(choice) = choice {
            // The slider's positions are the folder's files.
            let files = data.and_then(|data| data_folder(data, &choice.folder)).map(|folder| data_files(&folder)).unwrap_or_default();
            let wanted = choice.default.to_lowercase();
            let default = files.iter().position(|(name, _)| {
                let name = name.to_lowercase();
                name == wanted || name.rsplit_once('.').is_some_and(|(stem, _)| stem == wanted)
            });
            info.choices = files.iter().map(|(name, _)| name.clone()).collect();
            info.max = files.len().saturating_sub(1) as f32;
            info.default = default.unwrap_or(0) as f32;
            program.data_folder(slot, files.into_iter().map(|(_, file)| file).collect());
        }
    }
    let mut root = |section: &str| -> Result<Option<u32>, String> {
        match sections.get(section) {
            Some(code) => program.compile(code).map(Some).map_err(|reason| format!("@{section}: it uses {reason}")),
            None => Ok(None),
        }
    };
    let init = root("init")?;
    let slider = root("slider")?;
    let block = root("block")?;
    let sample = root("sample")?;
    let fixed = [("num_ch", 2.0), ("tempo", 120.0), ("play_state", 1.0), ("ts_num", 4.0), ("ts_denom", 4.0)]
        .into_iter()
        .map(|(name, value)| (program.variable(name), value))
        .collect();
    Ok(Compiled {
        info: Arc::new(ScriptInfo { name, sliders: sliders.into_iter().map(|(_, _, info, _)| info).collect() }),
        init,
        slider,
        block,
        sample,
        slider_slots,
        srate: program.variable("srate"),
        samplesblock: program.variable("samplesblock"),
        spl: [program.variable("spl0"), program.variable("spl1")],
        pdc_delay: program.variable("pdc_delay"),
        fixed,
        program,
    })
}

/// One running copy of an effect.
struct Instance {
    compiled: Arc<Compiled>,
    state: State,
}

impl Instance {
    fn new(compiled: Arc<Compiled>, rate: u32) -> Self {
        let mut state = State::new(&compiled.program);
        state.vars[compiled.srate as usize] = rate as f64;
        // Until the first block says otherwise.
        state.vars[compiled.samplesblock as usize] = (rate / 100) as f64;
        for (slot, value) in &compiled.fixed {
            state.vars[*slot as usize] = *value;
        }
        for (slot, slider) in compiled.slider_slots.iter().zip(&compiled.info.sliders) {
            state.vars[*slot as usize] = slider.default as f64;
        }
        let mut instance = Self { compiled, state };
        if let Some(init) = instance.compiled.init {
            instance.state.run(&instance.compiled.program, init, INIT_TURNS);
        }
        instance.sliders_moved();
        instance
    }

    fn set_sliders(&mut self, values: &[f32]) {
        let compiled = &self.compiled;
        for (index, (slot, slider)) in compiled.slider_slots.iter().zip(&compiled.info.sliders).enumerate() {
            let value = values.get(index).copied().filter(|value| value.is_finite()).unwrap_or(slider.default);
            self.state.vars[*slot as usize] = if slider.min < slider.max { value.clamp(slider.min, slider.max) } else { value } as f64;
        }
        self.sliders_moved();
    }

    fn sliders_moved(&mut self) {
        if let Some(slider) = self.compiled.slider {
            self.state.run(&self.compiled.program, slider, BLOCK_TURNS);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        let compiled = &*self.compiled;
        let state = &mut self.state;
        state.vars[compiled.samplesblock as usize] = (stereo.len() / CHANNELS) as f64;
        if let Some(block) = compiled.block {
            state.run(&compiled.program, block, BLOCK_TURNS);
        }
        let Some(sample) = compiled.sample else { return };
        let [left, right] = compiled.spl.map(|slot| slot as usize);
        for frame in stereo.chunks_exact_mut(CHANNELS) {
            state.vars[left] = frame[0] as f64;
            state.vars[right] = frame[1] as f64;
            state.run(&compiled.program, sample, SAMPLE_TURNS);
            // Whatever the code did, what leaves is a sound a device can take.
            let out = [state.vars[left] as f32, state.vars[right] as f32];
            frame[0] = if out[0].is_finite() { out[0].clamp(-64.0, 64.0) } else { 0.0 };
            frame[1] = if out[1].is_finite() { out[1].clamp(-64.0, 64.0) } else { 0.0 };
            if state.stuck {
                return;
            }
        }
    }

    fn latency(&self) -> usize {
        let delay = self.state.vars[self.compiled.pdc_delay as usize];
        if delay.is_finite() && delay > 0.0 { (delay as usize).min(1 << 20) } else { 0 }
    }
}

type Mailbox = Arc<Mutex<Option<Box<Instance>>>>;

/// A line that runs a file: the file, the line's rate, where its code goes.
type Running = (String, u32, std::sync::Weak<Mutex<Option<Box<Instance>>>>);

struct Request {
    path: String,
    rate: u32,
    mailbox: Mailbox,
}

/// The loading thread, and the way to it.
struct Loader {
    requests: Sender<Request>,
    /// Instances no longer wanted, to be freed there: their memory can be
    /// many megabytes, which is no thing to give back on the audio thread.
    /// Room is made once, so that sending does not allocate.
    graveyard: Sender<Box<Instance>>,
}

static LOADER: LazyLock<Loader> = LazyLock::new(|| {
    let (requests, wanted) = unbounded::<Request>();
    let (graveyard, buried) = bounded::<Box<Instance>>(16);
    let _ = std::thread::Builder::new().name("linemix-script".into()).spawn(move || {
        // Every line that runs a file, to hand a new version of it to.
        let mut running: Vec<Running> = Vec::new();
        loop {
            select! {
                recv(wanted) -> request => {
                    let Ok(request) = request else { return };
                    if let Ok(compiled) = compiled(&request.path) {
                        *request.mailbox.lock() = Some(Box::new(Instance::new(compiled, request.rate)));
                    }
                    running.push((request.path, request.rate, Arc::downgrade(&request.mailbox)));
                }
                // Only to be dropped, here.
                recv(buried) -> instance => {
                    if instance.is_err() {
                        return;
                    }
                }
                default(RECHECK_EVERY) => {
                    running.retain(|(_, _, mailbox)| mailbox.strong_count() > 0);
                    if running.is_empty() {
                        continue;
                    }
                    for (path, code) in recheck() {
                        for (_, rate, mailbox) in running.iter().filter(|(of, _, _)| *of == path) {
                            if let Some(mailbox) = mailbox.upgrade() {
                                let old = mailbox.lock().replace(Box::new(Instance::new(code.clone(), *rate)));
                                drop(old);
                            }
                        }
                    }
                }
            }
        }
    });
    Loader { requests, graveyard }
});

/// Give an instance up without freeing it on this thread. If the way to
/// the loading thread is full, it is freed here after all: that is rare.
fn bury(instance: Box<Instance>) {
    drop(LOADER.graveyard.try_send(instance));
}

pub(crate) struct ScriptUnit {
    rate: u32,
    spec: ScriptSpec,
    values: [f32; MAX_SLIDERS],
    count: usize,
    /// The sliders have moved since the code last heard of them.
    moved: bool,
    instance: Option<Box<Instance>>,
    mailbox: Mailbox,
    /// The code looped without end and was taken out of the line.
    stuck: bool,
    /// The version that ran before a new save, fading out over
    /// `fade_frames` while the new one fades in, so that the switch does
    /// not click; and what came in, for it to run on.
    previous: Option<Box<Instance>>,
    fade_left: u32,
    fade_frames: u32,
    before: Vec<f32>,
}

impl ScriptUnit {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            rate: sample_rate,
            spec: ScriptSpec { path: String::new(), values: Vec::with_capacity(MAX_SLIDERS) },
            values: [0.0; MAX_SLIDERS],
            count: 0,
            moved: false,
            instance: None,
            mailbox: Mailbox::default(),
            stuck: false,
            previous: None,
            fade_left: 0,
            fade_frames: ((sample_rate as f32 * crate::dsp::RAMP_SECONDS) as u32).max(1),
            // Room for any block a device asks for, so that the audio
            // thread never has to ask for memory.
            before: Vec::with_capacity(sample_rate as usize * CHANNELS),
        }
    }

    fn configure(&mut self, spec: &ScriptSpec) {
        if spec.path != self.spec.path {
            if let Some(instance) = self.instance.take() {
                bury(instance);
            }
            self.stuck = false;
            self.mailbox = Mailbox::default();
            if !spec.path.is_empty() {
                let _ = LOADER.requests.send(Request { path: spec.path.clone(), rate: self.rate, mailbox: self.mailbox.clone() });
            }
        }
        self.count = spec.values.len().min(MAX_SLIDERS);
        self.values[..self.count].copy_from_slice(&spec.values[..self.count]);
        self.moved = true;
        self.spec.clone_from(spec);
    }
}

impl Drop for ScriptUnit {
    fn drop(&mut self) {
        if let Some(instance) = self.instance.take() {
            bury(instance);
        }
        if let Some(instance) = self.previous.take() {
            bury(instance);
        }
    }
}

impl Processor for ScriptUnit {
    fn apply(&mut self, effect: &Effect) {
        if let Effect::Script(spec) = effect
            && *spec != self.spec
        {
            self.configure(spec);
        }
    }

    fn run(&mut self, stereo: &mut [f32]) {
        // The code, at first, or anew after its file was saved again: the
        // version that ran fades out as the new one comes in.
        if let Some(mut mailbox) = self.mailbox.try_lock()
            && let Some(instance) = mailbox.take()
        {
            if let Some(old) = self.instance.replace(instance) {
                if let Some(older) = self.previous.replace(old) {
                    bury(older);
                }
                self.fade_left = self.fade_frames;
            }
            self.stuck = false;
            self.moved = true;
        }
        let fading = self.previous.is_some() && self.before.capacity() >= stereo.len();
        if fading {
            self.before.clear();
            self.before.extend_from_slice(stereo);
        }
        self.run_current(stereo);
        if fading
            && let Some(previous) = &mut self.previous
        {
            if !previous.state.stuck {
                previous.run(&mut self.before);
            }
            for (frame, old) in stereo.chunks_exact_mut(CHANNELS).zip(self.before.chunks_exact(CHANNELS)) {
                if self.fade_left == 0 {
                    break;
                }
                let new = 1.0 - self.fade_left as f32 / self.fade_frames as f32;
                frame[0] = old[0] + (frame[0] - old[0]) * new;
                frame[1] = old[1] + (frame[1] - old[1]) * new;
                self.fade_left -= 1;
            }
        }
        if self.fade_left == 0
            && let Some(previous) = self.previous.take()
        {
            bury(previous);
        }
    }

    fn clear(&mut self) {}

    fn latency(&self) -> usize {
        self.instance.as_ref().map_or(0, |instance| instance.latency())
    }
}

impl ScriptUnit {
    /// Run the code that is in the line now over `stereo`.
    fn run_current(&mut self, stereo: &mut [f32]) {
        if self.stuck {
            return;
        }
        let Some(instance) = &mut self.instance else { return };
        // Its start-up code may have run away already, before any sound came.
        if !instance.state.stuck {
            if self.moved {
                self.moved = false;
                instance.set_sliders(&self.values[..self.count]);
            }
            if !instance.state.stuck {
                instance.run(stereo);
            }
        }
        if instance.state.stuck {
            // It would hold up the whole line: out it goes.
            log::warn!("JS effect {} loops without end and was switched off", self.spec.path);
            self.stuck = true;
            if let Some(instance) = self.instance.take() {
                bury(instance);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::eel::made_up::{Dice, expression, garbage};
    use super::*;

    const VOLUME: &str = "\
// A comment before anything else.
desc: Test volume
slider1:0<-60,24,0.5>Gain (dB)
slider2:0<0,2,1{Stereo,Left only,Silence}>Mode
slider5:mix=1<0,1>-Hidden mix

@init
count = 0;

@slider
gain = 10 ^ (slider1 / 20);

@block
count += 1;

@sample
slider2 == 1 ? spl1 = 0;
slider2 == 2 ? (spl0 = 0; spl1 = 0;);
spl0 *= gain * mix;
spl1 *= gain * mix;

@gfx 200 100
gfx_x = 10; gfx_drawnumber(count, 0);
";

    fn instance(text: &str, rate: u32) -> Instance {
        Instance::new(Arc::new(compile(text).unwrap()), rate)
    }

    const READER: &str = r#"desc: Table reader
slider1:/tables:second.txt:Table
slider2:/sounds:none:Sound

@slider
h = file_open(slider1);
is_text = file_text(h);
avail = file_avail(h);
file_var(h, first);
got = file_mem(h, 100, 10);
file_close(h);
closed = file_avail(h);
w = file_open(slider2);
file_riff(w, channels, rate);
values = file_avail(w);
file_mem(w, 200, values);
file_close(w);
nothing = file_open(12345);

@sample
spl0 = spl0;
"#;

    #[test]
    fn data_files_are_read_from_the_data_folder_beside_the_effects() {
        let root = std::env::temp_dir().join(format!("linemix-js-data-{}", std::process::id()));
        let effects = root.join("Effects").join("tools");
        std::fs::create_dir_all(&effects).unwrap();
        std::fs::create_dir_all(root.join("Data").join("tables")).unwrap();
        std::fs::create_dir_all(root.join("Data").join("sounds")).unwrap();
        std::fs::write(root.join("Data").join("tables").join("first.txt"), "9").unwrap();
        std::fs::write(root.join("Data").join("tables").join("second.txt"), "1, 2 3\n4 // four\n").unwrap();
        // Two frames of stereo, 16 bits, 44.1 kHz.
        let samples: Vec<u8> = [16384i16, -16384, 8192, 0].iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        for value in [1u16, 2] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        for value in [4u16, 16] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(&samples);
        std::fs::write(root.join("Data").join("sounds").join("click.wav"), wav).unwrap();
        let file = effects.join("reader");
        std::fs::write(&file, READER).unwrap();

        let info = script_info(&file.to_string_lossy()).unwrap();
        // The slider lists the folder's files and starts on the one named.
        assert_eq!(info.sliders[0].choices, ["first.txt", "second.txt"]);
        assert_eq!((info.sliders[0].default, info.sliders[0].max), (1.0, 1.0));
        let compiled = compiled(&file.to_string_lossy()).unwrap();
        let effect = Instance::new(compiled.clone(), 48000);
        let var = |name: &str| effect.state.vars[compiled.program.slot_of(name).unwrap() as usize];
        assert_eq!((var("is_text"), var("avail"), var("first"), var("got")), (1.0, 1.0, 1.0, 3.0));
        assert_eq!([effect.state.peek(100.0), effect.state.peek(101.0), effect.state.peek(102.0)], [2.0, 3.0, 4.0]);
        // Closed, the handle is no file; a number that is no file opens nothing.
        assert_eq!((var("closed"), var("nothing")), (-1.0, -1.0));
        // A sound file: its channels and rate, then its samples in frames.
        assert_eq!((var("channels"), var("rate"), var("values")), (2.0, 44100.0, 4.0));
        assert_eq!([effect.state.peek(200.0), effect.state.peek(201.0), effect.state.peek(202.0)], [0.5, -0.5, 0.25]);
        // The data folder is found from deeper down too, and not where there is none.
        assert_eq!(data_root(&effects.join("deeper").join("x")), Some(root.join("Data")));
        assert_eq!(data_root(&std::env::temp_dir().join("nowhere-near").join("x")).filter(|found| found.starts_with(&root)), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_effect_reads_no_files_but_its_own() {
        let data = Path::new(r"C:\JS\Data");
        assert_eq!(data_folder(data, "tables"), Some(data.join("tables")));
        assert_eq!(data_folder(data, "/amp_models/"), Some(data.join("amp_models")));
        for escape in ["..", r"..\..\Users\me\Documents", "tables/../../secret", r"C:\Users", "C:secret"] {
            assert_eq!(data_folder(data, escape), None, "{escape}");
        }
        // Leading slashes are dropped: what follows stays inside.
        for inside in [r"\\server\share", "/etc"] {
            assert!(data_folder(data, inside).is_some_and(|folder| folder.starts_with(data)), "{inside}");
        }
        // The data folder is looked for only a few folders up.
        let deep = std::env::temp_dir().join(format!("linemix-js-deep-{}", std::process::id()));
        let effect = deep.join("a").join("b").join("c").join("d").join("e").join("fx");
        std::fs::create_dir_all(effect.parent().unwrap()).unwrap();
        std::fs::create_dir_all(deep.join("Data")).unwrap();
        assert_eq!(data_root(&effect), None);
        assert_eq!(data_root(&deep.join("a").join("b").join("fx")), Some(deep.join("Data")));
        let _ = std::fs::remove_dir_all(&deep);
    }

    #[test]
    fn the_head_of_the_file_describes_the_effect() {
        let compiled = compile(VOLUME).unwrap();
        assert_eq!(compiled.info.name, "Test volume");
        let sliders = &compiled.info.sliders;
        assert_eq!(sliders.len(), 3);
        assert_eq!((sliders[0].name.as_str(), sliders[0].default, sliders[0].min, sliders[0].max, sliders[0].step), ("Gain (dB)", 0.0, -60.0, 24.0, 0.5));
        assert_eq!(sliders[1].choices, ["Stereo", "Left only", "Silence"]);
        assert!(sliders[2].hidden && sliders[2].name == "Hidden mix" && sliders[2].default == 1.0);
        assert!(!sliders[0].hidden);

        assert!(compile("desc: nothing\n@gfx\nx = 1;\n").is_err());
        assert!(compile("desc: midi\n@block\nmidisend(0, 144, 60);\n").err().unwrap().contains("midisend"));
        // Without a data folder, a slider that chooses a file has no files
        // to choose from; the effect runs all the same.
        let files = compile("desc: files\nslider1:/amp_models:none:Model\n@sample\nspl0 = 0;\n").unwrap();
        assert!(files.info.sliders[0].choices.is_empty() && files.info.sliders[0].name == "Model");
        assert!(compile("desc: broken\n@sample\nspl0 = (1 + ;\n").is_err());
    }

    #[test]
    fn sliders_reach_the_code_and_the_code_shapes_the_sound() {
        let mut effect = instance(VOLUME, 48000);
        let mut audio = vec![0.5f32; 64];
        effect.run(&mut audio);
        assert_eq!(audio, vec![0.5f32; 64]);

        // +6.02 dB, left only.
        effect.set_sliders(&[6.0206, 1.0]);
        let mut audio = vec![0.25f32; 64];
        effect.run(&mut audio);
        assert!((audio[0] - 0.5).abs() < 1e-4 && audio[1] == 0.0);

        // Values out of range are held to the range; missing ones are the defaults.
        effect.set_sliders(&[900.0]);
        let mut audio = vec![0.01f32; 8];
        effect.run(&mut audio);
        assert!((audio[0] - 0.01 * 10f32.powf(24.0 / 20.0)).abs() < 1e-4);
        assert!((audio[1] - audio[0]).abs() < 1e-9);
        assert!(!effect.state.stuck);
    }

    #[test]
    fn the_array_makes_a_delay_at_any_rate() {
        const DELAY: &str = "desc: ten milliseconds\n@init\nlen = floor(srate * 0.01); pos = 0; pdc_delay = len;\n@sample\nl = 0[pos]; r = 100000[pos];\n0[pos] = spl0; 100000[pos] = spl1;\npos += 1; pos >= len ? pos = 0;\nspl0 = l; spl1 = r;\n";
        for rate in [44100u32, 48000, 192000] {
            let mut effect = instance(DELAY, rate);
            let frames = rate as usize / 10;
            let mut audio = vec![0.0f32; frames * CHANNELS];
            audio[0] = 1.0;
            audio[1] = -1.0;
            for block in audio.chunks_mut(300) {
                effect.run(block);
            }
            let late = rate as usize / 100;
            assert_eq!(audio[0], 0.0);
            assert_eq!((audio[late * CHANNELS], audio[late * CHANNELS + 1]), (1.0, -1.0), "{rate}");
            assert_eq!(effect.latency(), late);
        }
    }

    #[test]
    fn code_that_misbehaves_cannot_hurt_the_line() {
        // Not a number, and far too loud.
        let mut effect = instance("desc: wild\n@sample\nspl0 = log(-1); spl1 = 1e30;\n", 48000);
        let mut audio = vec![0.1f32; 16];
        effect.run(&mut audio);
        assert_eq!((audio[0], audio[1]), (0.0, 64.0));

        // A loop without end: the unit takes the effect out and passes sound on.
        let dir = std::env::temp_dir().join(format!("linemix-script-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stuck");
        std::fs::write(&path, "desc: stuck\n@sample\nwhile(1);\nspl0 = 0;\n").unwrap();
        let path = path.to_string_lossy().into_owned();
        let mut unit = ScriptUnit::new(48000);
        unit.apply(&Effect::Script(ScriptSpec { path: path.clone(), values: Vec::new() }));
        let mut waited = 0;
        while !unit.stuck && waited < 300 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            unit.run(&mut [0.3; 2]);
            waited += 1;
        }
        assert!(unit.stuck && unit.instance.is_none());
        let mut audio = vec![0.3f32; 32];
        unit.run(&mut audio);
        assert_eq!(audio, vec![0.3f32; 32]);

        // A file run through the unit, with a slider moved.
        let path = dir.join("volume");
        std::fs::write(&path, VOLUME).unwrap();
        let path = path.to_string_lossy().into_owned();
        assert_eq!(script_info(&path).unwrap().name, "Test volume");
        let mut unit = ScriptUnit::new(48000);
        unit.apply(&Effect::Script(ScriptSpec { path: path.clone(), values: vec![-6.0206] }));
        let mut waited = 0;
        while unit.instance.is_none() && waited < 300 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            unit.run(&mut [0.0; 2]);
            waited += 1;
        }
        let mut audio = vec![0.5f32; 32];
        unit.run(&mut audio);
        assert!((audio[0] - 0.25).abs() < 1e-4, "{}", audio[0]);
        unit.apply(&Effect::Script(ScriptSpec { path, values: vec![0.0, 2.0] }));
        let mut audio = vec![0.5f32; 32];
        unit.run(&mut audio);
        assert_eq!(audio, vec![0.0f32; 32]);

        // A file that is not there, or cannot be run, changes nothing.
        let missing = dir.join("nothing").to_string_lossy().into_owned();
        assert!(script_info(&missing).is_err());
        let mut unit = ScriptUnit::new(48000);
        unit.apply(&Effect::Script(ScriptSpec { path: missing, values: Vec::new() }));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut audio = vec![0.3f32; 32];
        unit.run(&mut audio);
        assert_eq!(audio, vec![0.3f32; 32]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slider_lines_that_make_no_sense_are_refused_or_made_sense_of() {
        let mut dice = Dice(0xD1B5_4A32_D192_ED03);
        const PIECES: &[&str] = &[
            "slider1:", "slider64:", "slider65:", "slider0:", "slider99999999999999999999:", "slider:", "slider1:/", "gain=", "a.b=", "9=", "=", "0", "1", "-", "+", "-60",
            "1e39", "-1e39", "inf", "nan", "1.2.3", ".", "<", ">", ",", "{", "}", "{a,b}", "<0,1>", "<0,1,0.1{x,y}>", "<1,0>", "é", "日本", "\u{1F600}", " ", "\t", "-hidden", "name",
        ];
        for round in 0..5000 {
            let mut line = String::from(if round % 2 == 0 { "slider" } else { "" });
            if round % 2 == 0 {
                line += &(1 + dice.below(70)).to_string();
                line.push(':');
            }
            for _ in 0..dice.below(12) {
                line += dice.pick(PIECES);
            }
            if let Some(Ok((number, _, info, _))) = slider_line(&line) {
                assert!((1..=MAX_SLIDERS).contains(&number));
                assert!(info.default.is_finite() && info.min.is_finite() && info.max.is_finite() && info.step.is_finite(), "{line}");
                assert!(info.min <= info.max, "{line}");
            }
        }
        // A step that is no number would reach whatever draws the slider.
        assert!(matches!(slider_line("slider1:0<0,1,inf>x"), Some(Err(_))));
        // Non-ASCII text in every place a line is cut up.
        let slider = slider_line("slider3:é=0<-1,1,0.5{ü,日}>名前").unwrap().unwrap();
        assert_eq!((slider.0, slider.2.name.as_str(), slider.2.choices.len()), (3, "名前", 2));
        let slider = slider_line("slider4:gain_é=0<0,1>x");
        assert!(slider.is_some());
    }

    #[test]
    fn whole_files_of_garbage_are_refused_or_run_without_a_panic() {
        let mut dice = Dice(0x1234_5678_9ABC_DEF1);
        const PARTS: &[&str] = &[
            "desc: x\n", "desc:\n", "slider1:0<0,1>a\n", "slider2:é<\n", "slider3:/x\n", "import a\n", "@init\n", "@slider\n", "@block\n", "@sample\n", "@gfx 1 1\n", "@\n", "@é\n",
            "@sample", "\r", "\r\n", "\n", "\0", "spl0 = spl1;\n", "x = 1 +", "/*", "*/", "function f(x) (", ")", "é", "日本語", "\u{1F600}",
        ];
        let mut working = 0;
        for round in 0..4000 {
            let mut text = String::new();
            for _ in 0..dice.below(14) {
                match dice.below(4) {
                    0 => text += &garbage(&mut dice),
                    _ => text += dice.pick(PARTS),
                }
            }
            if round % 4 == 0 {
                text = format!("desc: g\n@sample\n{text}\n");
            }
            working += compile(&text).is_ok() as usize;
        }
        assert!(working > 20, "{working}");

        // Code that is well formed and tries everything, run for a few frames.
        for _ in 0..100 {
            let code = expression(&mut dice, 3);
            let text = format!("desc: g\nslider1:0<0,1>s\n@sample\nx = 1; y = 2; function f(a, b) ( a + b ); spl0 = {code}; spl1 = {code};\n");
            let Ok(compiled) = compile(&text) else { continue };
            let mut effect = Instance::new(Arc::new(compiled), 48_000);
            let mut audio = vec![0.25f32; 8];
            effect.run(&mut audio);
            assert!(audio.iter().all(|sample| sample.is_finite() && sample.abs() <= 64.0));
        }
        // Not text at all: the bytes are taken as the letters of the old files.
        for _ in 0..500 {
            let bytes: Vec<u8> = (0..dice.below(200)).map(|_| dice.below(256) as u8).collect();
            let _ = compile(&decode(&bytes));
        }
    }

    #[test]
    fn code_that_runs_away_while_starting_is_not_let_near_the_sound() {
        let dir = std::env::temp_dir().join(format!("linemix-script-start-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("runaway");
        std::fs::write(&path, "desc: runaway\n@init\nloop(100, while(1););\n@sample\nspl0 = 0; spl1 = 0;\n").unwrap();
        let mut unit = ScriptUnit::new(48000);
        unit.apply(&Effect::Script(ScriptSpec { path: path.to_string_lossy().into_owned(), values: Vec::new() }));
        let mut waited = 0;
        while !unit.stuck && waited < 1500 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let mut audio = [0.3f32; 2];
            unit.run(&mut audio);
            assert_eq!(audio, [0.3, 0.3]);
            waited += 1;
        }
        assert!(unit.stuck && unit.instance.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_function_calling_itself_in_a_file_switches_the_effect_off() {
        let mut effect = instance("desc: loop\n@sample\nfunction f(x) ( f(x) + 1 );\nspl0 = f(spl0);\n", 48000);
        let mut audio = vec![0.3f32; 8];
        effect.run(&mut audio);
        assert!(effect.state.stuck);
    }

    /// Not a test of the code but a survey of somebody's folder of effects:
    /// `LINEMIX_JS_DIR=<folder> cargo test -p linemix-engine survey -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn survey_a_folder_of_effects() {
        let Some(root) = std::env::var_os("LINEMIX_JS_DIR") else { return };
        let mut stack = vec![std::path::PathBuf::from(root)];
        let (mut fine, mut reasons): (Vec<String>, HashMap<String, Vec<String>>) = Default::default();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else { continue };
                let text = decode(&bytes);
                if !text.lines().any(|line| line.starts_with("desc:")) {
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                match compile_with(&text, data_root(&path).as_deref()) {
                    Ok(compiled) => {
                        // It must also survive a second of sound.
                        let mut effect = Instance::new(Arc::new(compiled), 48000);
                        let mut audio: Vec<f32> = (0..9600).map(|n| ((n * 7919) % 2000) as f32 / 4000.0 - 0.25).collect();
                        for _ in 0..10 {
                            effect.run(&mut audio);
                        }
                        if effect.state.stuck {
                            reasons.entry("loops without end".into()).or_default().push(name);
                        } else {
                            fine.push(name);
                        }
                    }
                    Err(reason) => {
                        // Group by the kind of reason, not by every detail.
                        let kind = reason.split("which this cannot run").next().unwrap_or(&reason).trim_end_matches(", ").to_owned();
                        reasons.entry(kind).or_default().push(name);
                    }
                }
            }
        }
        println!("run: {}", fine.len());
        let mut reasons: Vec<_> = reasons.into_iter().collect();
        reasons.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
        for (reason, names) in reasons {
            println!("{:3}  {reason}  [{}]", names.len(), names.iter().take(6).cloned().collect::<Vec<_>>().join(", "));
        }
    }

    /// How long the interpreter takes per frame on a real compressor at a high
    /// rate: `LINEMIX_JS_DIR=<folder> cargo test --release -p linemix-engine --lib speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn speed_of_a_real_compressor() {
        let Some(root) = std::env::var_os("LINEMIX_JS_DIR") else { return };
        let text = decode(&std::fs::read(std::path::PathBuf::from(root).join("sstillwell/1175")).unwrap());
        let mut effect = Instance::new(Arc::new(compile(&text).unwrap()), 192_000);
        let source: Vec<f32> = (0..192_000 * CHANNELS).map(|n| ((n / CHANNELS) as f32 * 0.05).sin() * 0.5).collect();
        let mut best = u128::MAX;
        for _ in 0..5 {
            let mut audio = source.clone();
            let start = std::time::Instant::now();
            for block in audio.chunks_mut(960 * CHANNELS) {
                effect.run(block);
            }
            best = best.min(start.elapsed().as_nanos());
        }
        println!("1175 at 192 kHz: {:.1} ns per frame", best as f64 / 192_000.0);
    }

    /// A few effects from the same folder, checked for doing what they say.
    #[test]
    #[ignore]
    fn real_effects_do_what_they_say() {
        let Some(root) = std::env::var_os("LINEMIX_JS_DIR") else { return };
        let root = std::path::PathBuf::from(root);
        let load = |relative: &str| {
            let text = decode(&std::fs::read(root.join(relative)).unwrap());
            Instance::new(Arc::new(compile(&text).unwrap()), 48000)
        };
        let tone = |amplitude: f32| -> Vec<f32> {
            (0..48000).flat_map(|n| [(n as f32 * 0.05).sin() * amplitude; 2]).collect()
        };
        let level = |audio: &[f32]| {
            let tail = &audio[audio.len() / 2..];
            10.0 * (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32 * 2.0).max(1e-20).log10()
        };
        let through = |effect: &mut Instance, mut audio: Vec<f32>| {
            for block in audio.chunks_mut(960) {
                effect.run(block);
            }
            audio
        };

        // Volume: +6 on its slider doubles the level.
        let mut volume = load("utility/volume");
        println!("{}: {:?}", volume.compiled.info.name, volume.compiled.info.sliders.iter().map(|s| &s.name).collect::<Vec<_>>());
        volume.set_sliders(&[6.0, 0.0]);
        let out = through(&mut volume, tone(0.1));
        println!("volume +6: {:.2} dB (from -20.00)", level(&out));
        assert!((level(&out) + 14.0).abs() < 0.1);

        // A compressor: with the threshold far below a loud tone it turns the tone down.
        let mut compressor = load("sstillwell/1175");
        println!("{}: {:?}", compressor.compiled.info.name, compressor.compiled.info.sliders.iter().map(|s| &s.name).collect::<Vec<_>>());
        compressor.set_sliders(&[0.0]);
        let untouched = level(&through(&mut compressor, tone(0.5)));
        let mut compressor = load("sstillwell/1175");
        compressor.set_sliders(&[-30.0]);
        let squeezed = level(&through(&mut compressor, tone(0.5)));
        println!("1175: threshold 0 dB gives {untouched:.1} dB, threshold -30 dB gives {squeezed:.1} dB");
        assert!((untouched + 6.0).abs() < 1.0);
        assert!(squeezed < untouched - 10.0);

        // A steady offset is taken away, the tone is kept.
        let mut dc = load("filters/dc_remove");
        let mut audio = tone(0.1);
        for sample in &mut audio {
            *sample += 0.5;
        }
        let out = through(&mut dc, audio);
        let tail = &out[out.len() / 2..];
        let mean = tail.iter().sum::<f32>() / tail.len() as f32;
        println!("dc_remove: offset left {mean:.5}, tone at {:.1} dB", level(&out));
        assert!(mean.abs() < 0.01);
        assert!((level(&out) + 20.0).abs() < 1.0);

        // The modified cosine transform, there and back with nothing changed
        // in between, keeps a tone's level; turned down in its bands it is
        // gone.
        let mut mdct = load("filters/mdct-filter");
        mdct.set_sliders(&[128.0, 0.0, 128.0, 0.0]);
        let kept = level(&through(&mut mdct, tone(0.1)));
        let mut mdct = load("filters/mdct-filter");
        mdct.set_sliders(&[128.0, 0.0, 128.0, -60.0]);
        let cut = level(&through(&mut mdct, tone(0.1)));
        println!("mdct-filter: untouched {kept:.2} dB, all bands down 60 dB: {cut:.1} dB");
        assert!((kept + 20.0).abs() < 0.1);
        assert!(cut < -70.0);
    }

    #[test]
    fn an_effect_saved_again_plays_its_new_code_and_a_broken_save_changes_nothing() {
        let path = std::env::temp_dir().join(format!("linemix-live-{}.jsfx", std::process::id()));
        let write = |gain: &str| std::fs::write(&path, format!("desc: Live\n@sample\nspl0 *= {gain};\nspl1 *= {gain};\n")).unwrap();
        write("0.5");
        let spec = ScriptSpec { path: path.display().to_string(), values: Vec::new() };
        let mut unit = ScriptUnit::new(48000);
        unit.apply(&Effect::Script(spec.clone()));
        // Run blocks of a steady 1.0 until the output settles at `wanted`,
        // for up to five seconds; give every sample that came out on the way.
        let mut heard = Vec::new();
        let settle = |unit: &mut ScriptUnit, wanted: f32, heard: &mut Vec<f32>| -> bool {
            for _ in 0..500 {
                let mut block = vec![1.0f32; 480 * CHANNELS];
                unit.run(&mut block);
                heard.extend_from_slice(&block);
                if block.iter().all(|v| (v - wanted).abs() < 1e-6) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        };
        assert!(settle(&mut unit, 0.5, &mut heard), "the first version never ran");
        heard.clear();
        write("0.25");
        assert!(settle(&mut unit, 0.25, &mut heard), "the file saved again was not taken up");
        // From one version to the other without a jump.
        let steepest = heard.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(steepest < 0.01, "the switch jumped by {steepest}");
        assert!(script_problem(&spec.path).is_none());
        // A save that does not compile: the last good version plays on, and
        // the window can say why.
        std::fs::write(&path, "desc: Live\n@sample\nspl0 *= (;\n").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while script_problem(&spec.path).is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(script_problem(&spec.path).is_some(), "the broken save was not noticed");
        let mut block = vec![1.0f32; 480 * CHANNELS];
        unit.run(&mut block);
        assert!(block.iter().all(|v| (v - 0.25).abs() < 1e-6), "the broken save stopped the effect");
        assert!(script_info(&spec.path).is_ok());
        // Put right, it runs again.
        write("0.125");
        assert!(settle(&mut unit, 0.125, &mut heard), "the corrected file was not taken up");
        assert!(script_problem(&spec.path).is_none());
        let _ = std::fs::remove_file(&path);
    }

}
