//! A recording of the sound at several points of its way, for finding where
//! something goes wrong with it: the microphone as Windows hands it over,
//! a processing block before and after each of its effects, and what an
//! output sends. For the developer only: it exists only in a build with
//! the `tap` feature (`cargo build --release --features linemix-engine/tap`);
//! in any other build these are empty functions the compiler leaves out,
//! with not even a check on the audio threads. Even then it is off unless
//! the environment variable `LINEMIX_TAP_DIR` names a folder; then the first
//! two minutes are recorded and written there as WAV files, one per point,
//! and recording stops.

#[cfg(feature = "tap")]
pub use recorder::{on, record};

/// Never: the recording is not in this build.
#[cfg(not(feature = "tap"))]
#[inline(always)]
pub fn on() -> bool {
    false
}

#[cfg(not(feature = "tap"))]
#[inline(always)]
pub fn record(_label: &str, _stereo: &[f32], _rate: u32) {}

#[cfg(feature = "tap")]
mod recorder {

    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use parking_lot::Mutex;

    const SECONDS: usize = 120;

    struct Point {
        label: String,
        rate: u32,
        audio: Vec<f32>,
    }

    struct Tap {
        folder: std::path::PathBuf,
        points: Mutex<Vec<Point>>,
        done: AtomicBool,
        writer: AtomicBool,
    }

    static TAP: LazyLock<Option<Tap>> = LazyLock::new(|| {
        let folder = std::env::var_os("LINEMIX_TAP_DIR")?;
        log::warn!("recording the sound for inspection into {}", folder.to_string_lossy());
        Some(Tap { folder: folder.into(), points: Mutex::new(Vec::new()), done: AtomicBool::new(false), writer: AtomicBool::new(false) })
    });

    /// Whether the sound is being recorded.
    pub fn on() -> bool {
        TAP.as_ref().is_some_and(|tap| !tap.done.load(Ordering::Relaxed))
    }

    /// Add a block of interleaved stereo heard at `label`.
    pub fn record(label: &str, stereo: &[f32], rate: u32) {
        let Some(tap) = TAP.as_ref() else { return };
        if tap.done.load(Ordering::Relaxed) {
            return;
        }
        if !tap.writer.swap(true, Ordering::Relaxed) {
            std::thread::spawn(|| write_when_full(TAP.as_ref().expect("on")));
        }
        let Some(mut points) = tap.points.try_lock() else { return };
        let index = match points.iter().position(|point| point.label == label) {
            Some(index) => index,
            None => {
                points.push(Point { label: label.to_owned(), rate, audio: Vec::with_capacity(rate as usize * 2 * SECONDS) });
                points.len() - 1
            }
        };
        let point = &mut points[index];
        let room = point.audio.capacity() - point.audio.len();
        point.audio.extend_from_slice(&stereo[..stereo.len().min(room)]);
    }

    fn write_when_full(tap: &Tap) {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let points = tap.points.lock();
            if points.iter().any(|point| point.audio.len() >= point.rate as usize * 2 * SECONDS) {
                tap.done.store(true, Ordering::Relaxed);
                for point in points.iter() {
                    let name: String = point.label.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
                    write_wav(&tap.folder.join(format!("{name}.wav")), &point.audio, point.rate);
                }
                log::warn!("the recording for inspection is written: {} points", points.len());
                return;
            }
        }
    }

    fn write_wav(path: &std::path::Path, stereo: &[f32], rate: u32) {
        let data: Vec<u8> = stereo.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut file = Vec::with_capacity(44 + data.len());
        file.extend_from_slice(b"RIFF");
        file.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt ");
        file.extend_from_slice(&16u32.to_le_bytes());
        file.extend_from_slice(&3u16.to_le_bytes());
        file.extend_from_slice(&2u16.to_le_bytes());
        file.extend_from_slice(&rate.to_le_bytes());
        file.extend_from_slice(&(rate * 8).to_le_bytes());
        file.extend_from_slice(&8u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        file.extend_from_slice(b"data");
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(&data);
        if let Err(error) = std::fs::write(path, file) {
            log::warn!("could not write {}: {error}", path.display());
        }
    }
}
