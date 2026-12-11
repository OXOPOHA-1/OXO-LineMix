//! Whether a newer LineMix is out, and getting it.
//!
//! Once a day GitHub is asked which release of LineMix is the latest: one
//! request, carrying nothing but the program's name and version. The day
//! is counted from GitHub's last answer, which is kept with the settings:
//! starting the program again does not ask again. A newer one is said in
//! the settings, with a dot on their button. Installed (not the portable
//! copy), it can be fetched and started from there: the installer is
//! checked against the SHA-256 GitHub keeps for it, and is not started
//! unless it matches. That sum comes from the same release as the file: it
//! shows that the file arrived whole and is the one GitHub has, not who put
//! it there (the installer is not signed).
//!
//! The installer is kept in a folder of its own that only this account,
//! Windows and administrators may open, and held open so that nothing else
//! can write to it or put another file in its place between the check and
//! the start. The hold is on the file alone; that nothing lying beside it
//! gets into the installer is seen to by the folder being closed to others
//! and by the installer itself, which takes its libraries from System32
//! (its `build.rs` and `main`).
//!
//! Everything here goes through Windows' own HTTP client and hashing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

use crate::platform::Signals;

/// Where the releases are.
const LATEST: &str = "https://api.github.com/repos/OXOPOHA-1/OXO-LineMix/releases/latest";
/// How often to ask, and how soon after start when it is time.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const AFTER_START: Duration = Duration::from_secs(15);
/// How soon to ask again when no answer came at all.
const AGAIN_AFTER_FAILURE: Duration = Duration::from_secs(15 * 60);
/// The most an installer may weigh: past this, something is wrong.
const LARGEST: usize = 256 * 1024 * 1024;
/// How the name of every folder an installer is kept in starts.
const FOLDER: &str = "OXO-LineMix-update-";

/// A release newer than this program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// "1.0.4".
    pub version: String,
    /// Its page on GitHub.
    pub page: String,
    /// The installer, with the SHA-256 GitHub keeps for it (lower-case
    /// hex), when there is one and GitHub says its sum.
    pub installer: Option<(String, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    /// Not asked yet.
    Unknown,
    Checking,
    UpToDate,
    Available(Release),
    Downloading(Release),
    /// Fetched and checked; the installer is at this path.
    Ready(Release, PathBuf),
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// GitHub could not be reached, or said something unexpected.
    Unreachable(String),
    /// The installer fetched is not the one GitHub keeps the sum of.
    WrongSum,
    /// The installer came and matched, but could not be kept on this
    /// computer (a full disk, a folder that cannot be written to).
    NotKept(String),
}

/// Why nothing was fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Trouble {
    /// No answer came: no network, no such host, nothing in time.
    NoAnswer(String),
    /// The server answered, but not with what was asked for.
    Answered(String),
}

impl Trouble {
    fn said(self) -> String {
        match self {
            Trouble::NoAnswer(why) | Trouble::Answered(why) => why,
        }
    }
}

/// When to ask next without being told to, and when GitHub last answered.
struct Asking {
    due: Instant,
    /// In seconds since 1970, to be kept with the settings.
    answered: Option<u64>,
}

impl Asking {
    /// What a question came to. Answered, whatever the answer (a newer
    /// version, none, an error of GitHub's), it is not asked again for a
    /// day. With no answer at all (the network may not be up yet right
    /// after the computer starts) it is asked again soon, not in a day.
    fn note<T>(&mut self, got: &Result<T, Trouble>) {
        match got {
            Err(Trouble::NoAnswer(_)) => self.due = Instant::now() + AGAIN_AFTER_FAILURE,
            _ => {
                self.due = Instant::now() + EVERY;
                self.answered = Some(clock());
            }
        }
    }
}

/// Now, in seconds since 1970.
fn clock() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

/// How long after the program starts the first question is due: a little,
/// unless GitHub answered (at `answered`, by the same clock as `now`) less
/// than a day ago; then when that day is over. An answer dated after now
/// (the clock was set back) counts for nothing.
fn first_wait(answered: Option<u64>, now: u64) -> Duration {
    match answered {
        Some(answered) if answered <= now => AFTER_START.max(EVERY.saturating_sub(Duration::from_secs(now - answered))),
        _ => AFTER_START,
    }
}

pub struct Updates {
    state: Arc<Mutex<UpdateState>>,
    signals: Arc<Signals>,
    started: Instant,
    asking: Arc<Mutex<Asking>>,
    /// Whether what earlier runs left in the folder for temporary files
    /// has been cleared away.
    swept: AtomicBool,
    /// The installer fetched, held open for reading only: while it is,
    /// Windows lets nobody write to it, delete it or rename it.
    held: Arc<Mutex<Option<std::fs::File>>>,
}

impl Updates {
    /// `answered`: when GitHub last answered, as the settings keep it
    /// ([`Updates::answered`]).
    pub fn new(signals: Arc<Signals>, answered: Option<u64>) -> Self {
        let started = Instant::now();
        Self {
            state: Arc::new(Mutex::new(UpdateState::Unknown)),
            signals,
            started,
            asking: Arc::new(Mutex::new(Asking { due: started + first_wait(answered, clock()), answered })),
            swept: AtomicBool::new(false),
            held: Arc::new(Mutex::new(None)),
        }
    }

    pub fn state(&self) -> UpdateState {
        self.state.lock().clone()
    }

    /// Whether a newer version is out (fetched or not).
    pub fn newer(&self) -> bool {
        matches!(*self.state.lock(), UpdateState::Available(_) | UpdateState::Downloading(_) | UpdateState::Ready(..))
    }

    /// When GitHub last answered, in seconds since 1970: for the settings
    /// to keep, so that the day between two questions is counted across
    /// starts of the program. The time used to be kept in memory alone,
    /// and every start asked again.
    pub fn answered(&self) -> Option<u64> {
        self.asking.lock().answered
    }

    /// Call now and again (every frame will do). Asks if it is time (once
    /// a day), and once, a little after start, clears away the installers
    /// earlier runs fetched.
    pub fn check_if_due(&self, allowed: bool) {
        if self.started.elapsed() >= AFTER_START && !self.swept.swap(true, Ordering::AcqRel) {
            let _ = std::thread::Builder::new().name("linemix-update".into()).spawn(|| sweep(&std::env::temp_dir(), &this_run()));
        }
        if allowed && self.is_due() {
            self.check();
        }
    }

    fn is_due(&self) -> bool {
        Instant::now() >= self.asking.lock().due
    }

    /// Ask GitHub now, unless asking or fetching already.
    pub fn check(&self) {
        {
            let mut state = self.state.lock();
            if matches!(*state, UpdateState::Checking | UpdateState::Downloading(_) | UpdateState::Ready(..)) {
                return;
            }
            *state = UpdateState::Checking;
        }
        // Not again while this one is on its way.
        self.asking.lock().due = Instant::now() + EVERY;
        let (state, signals, asking) = (self.state.clone(), self.signals.clone(), self.asking.clone());
        let _ = std::thread::Builder::new().name("linemix-update".into()).spawn(move || {
            let got = latest();
            asking.lock().note(&got);
            let found = match got {
                Ok(Some(release)) => UpdateState::Available(release),
                Ok(None) => UpdateState::UpToDate,
                Err(trouble) => {
                    log::warn!("update check: {trouble:?}");
                    UpdateState::Failed(Failure::Unreachable(trouble.said()))
                }
            };
            *state.lock() = found;
            signals.repaint();
        });
    }

    /// Fetch the installer of the newer version, and check it.
    pub fn download(&self) {
        let release = {
            let mut state = self.state.lock();
            let UpdateState::Available(release) = &*state else { return };
            if release.installer.is_none() {
                return;
            }
            let release = release.clone();
            *state = UpdateState::Downloading(release.clone());
            release
        };
        let (state, signals, held) = (self.state.clone(), self.signals.clone(), self.held.clone());
        let _ = std::thread::Builder::new().name("linemix-update".into()).spawn(move || {
            let (name, url, sum) = release.installer.clone().unwrap_or_default();
            let done = match fetch(&url, LARGEST) {
                Ok(bytes) if hex(&sha256(&bytes)) == sum => match keep(&std::env::temp_dir(), &name, &bytes) {
                    Ok((path, file)) => {
                        *held.lock() = Some(file);
                        UpdateState::Ready(release, path)
                    }
                    // Not GitHub's doing, and not said as if it were.
                    Err(error) => {
                        log::warn!("update: {name} could not be kept: {error}");
                        UpdateState::Failed(Failure::NotKept(error.to_string()))
                    }
                },
                Ok(_) => {
                    log::warn!("update: {name} does not match the sum GitHub keeps for it; not kept");
                    UpdateState::Failed(Failure::WrongSum)
                }
                Err(trouble) => {
                    log::warn!("update download: {trouble:?}");
                    UpdateState::Failed(Failure::Unreachable(trouble.said()))
                }
            };
            *state.lock() = done;
            signals.repaint();
        });
    }

    /// The installer fetched and checked, ready to start.
    pub fn installer(&self) -> Option<PathBuf> {
        match &*self.state.lock() {
            UpdateState::Ready(_, path) => Some(path.clone()),
            _ => None,
        }
    }
}

/// Write the installer into a new folder of its own in `temp`, then hold it
/// open for reading with nobody else allowed to write to it, delete it or
/// rename it, and read it back through that hold: what is held is what was
/// checked, and stays so until it is started. (Held open for writing it
/// could not be started at all, so it is written first and checked again
/// once held.) Of an installer that could not be kept nothing is left.
fn keep(temp: &Path, name: &str, bytes: &[u8]) -> std::io::Result<(PathBuf, std::fs::File)> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos());
    let folder = temp.join(format!("{}{stamp:x}", this_run()));
    make_closed_folder(&folder)?;
    let path = folder.join(name);
    let held = write_and_hold(&path, bytes);
    if held.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    Ok((path, held?))
}

fn write_and_hold(path: &Path, bytes: &[u8]) -> std::io::Result<std::fs::File> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    std::fs::write(path, bytes)?;
    let mut file = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(path)?;
    let mut held = Vec::with_capacity(bytes.len());
    file.read_to_end(&mut held)?;
    if held != bytes {
        return Err(std::io::Error::other("the installer was changed while it was being kept"));
    }
    Ok(file)
}

/// How the names of the folders this run keeps installers in start.
fn this_run() -> String {
    format!("{FOLDER}{}-", std::process::id())
}

/// Make the folder `folder`, which must not be there yet, open to the
/// account that makes it, to Windows itself and to administrators (the
/// installer may be let in under another account's name), and to nobody
/// else. Made the usual way it took after the folder for temporary files,
/// which on some computers every account can write to: anyone could then
/// lay a file beside the installer for it to pick up as administrator.
fn make_closed_folder(folder: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    let path: Vec<u16> = folder.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(CLOSED, SDDL_REVISION_1, &mut descriptor, None)?;
        let attributes = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: false.into() };
        let made = CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes));
        LocalFree(Some(HLOCAL(descriptor.0)));
        Ok(made?)
    }
}

/// Who may do what with such a folder and what is in it, as Windows writes
/// it: nothing taken over from the folder above (`P`); everything allowed
/// (`FA`), in the folder and all below it (`OICI`), to whoever owns it
/// (`OW`), to Windows (`SY`) and to administrators (`BA`).
const CLOSED: PCWSTR = windows::core::w!("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");

/// Remove from `temp` the folders installers were kept in, all but those
/// whose names start with `keep` (this run's own: one of them may be in
/// the making). Nothing ever removed them: every installer fetched, some
/// 40 MB, stayed for good. One still in use (an installer that runs) does
/// not go, and is left for the next time.
fn sweep(temp: &Path, keep: &str) {
    let Ok(entries) = std::fs::read_dir(temp) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(FOLDER) && !name.starts_with(keep) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether this copy was put in by the installer (and so can be updated by
/// the next one); the portable copy is updated by hand.
pub fn installed() -> bool {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join("uninstall.exe").is_file())).unwrap_or(false)
}

/// The latest release, if it is newer than this program.
fn latest() -> Result<Option<Release>, Trouble> {
    let body = fetch(LATEST, 1024 * 1024)?;
    let json: serde_json::Value = serde_json::from_slice(&body).map_err(|error| Trouble::Answered(error.to_string()))?;
    let tag = json["tag_name"].as_str().ok_or_else(|| Trouble::Answered("no tag in the answer".into()))?;
    if !is_newer(tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let installer = json["assets"].as_array().into_iter().flatten().find_map(|asset| {
        let name = asset["name"].as_str()?;
        let url = asset["browser_download_url"].as_str()?;
        let sum = asset["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
        // A plain file name: nothing in it that could lead out of the folder
        // it is kept in.
        let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        (plain && name.starts_with("OXO-LineMix-Setup-") && name.ends_with(".exe") && sum.len() == 64 && url.starts_with("https://"))
            .then(|| (name.to_owned(), url.to_owned(), sum))
    });
    Ok(Some(Release {
        version: tag.trim_start_matches('v').to_owned(),
        page: json["html_url"].as_str().unwrap_or("https://github.com/OXOPOHA-1/OXO-LineMix/releases").to_owned(),
        installer,
    }))
}

/// Whether release `tag` ("v1.0.4") is newer than version `current`
/// ("1.0.3"), number by number. A tag that is not plain numbers (a test
/// build, "1.1.0-beta") is not taken for newer.
fn is_newer(tag: &str, current: &str) -> bool {
    let numbers = |text: &str| -> Option<Vec<u32>> { text.trim_start_matches('v').split('.').map(|part| part.parse().ok()).collect() };
    match (numbers(tag), numbers(current)) {
        (Some(tag), Some(current)) => tag > current,
        _ => false,
    }
}

/// The SHA-256 of `bytes`, by Windows.
fn sha256(bytes: &[u8]) -> [u8; 32] {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut out = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut out) };
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A WinHTTP handle, closed when dropped.
struct Handle(*mut std::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// GET `url` (https only), following redirects, no more than `most` bytes.
/// Up to the moment the server's answer starts to come, what goes wrong is
/// no answer; after it, an answer that is not what was asked for.
fn fetch(url: &str, most: usize) -> Result<Vec<u8>, Trouble> {
    let no_answer = |error: windows::core::Error| Trouble::NoAnswer(error.message());
    let answered = |error: windows::core::Error| Trouble::Answered(error.message());
    let rest = url.strip_prefix("https://").ok_or_else(|| Trouble::NoAnswer("not an https address".into()))?;
    let (host, path) = rest.split_once('/').map(|(host, path)| (host, format!("/{path}"))).unwrap_or((rest, "/".into()));
    let agent = crate::wide(&format!("OXO-LineMix/{}", env!("CARGO_PKG_VERSION")));
    let (host, path) = (crate::wide(host), crate::wide(&path));
    unsafe {
        let session = Handle(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(no_answer(windows::core::Error::from_thread()));
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 30_000);
        let connection = Handle(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0));
        if connection.0.is_null() {
            return Err(no_answer(windows::core::Error::from_thread()));
        }
        let request = Handle(WinHttpOpenRequest(connection.0, windows::core::w!("GET"), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if request.0.is_null() {
            return Err(no_answer(windows::core::Error::from_thread()));
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n".encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(no_answer)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(no_answer)?;
        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(answered)?;
        if status != 200 {
            return Err(Trouble::Answered(format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut _, chunk.len() as u32, &mut read).map_err(answered)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > most {
                return Err(Trouble::Answered("larger than expected".into()));
            }
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_higher_plain_version_is_newer() {
        assert!(is_newer("v1.0.4", "1.0.3"));
        assert!(is_newer("v1.1.0", "1.0.9"));
        assert!(is_newer("v1.0.10", "1.0.9"), "numbers, not letters");
        assert!(is_newer("v2.0", "1.9.9"));
        assert!(!is_newer("v1.0.3", "1.0.3"));
        assert!(!is_newer("v1.0.2", "1.0.3"));
        assert!(!is_newer("v1.1.0-beta", "1.0.3"));
        assert!(!is_newer("nonsense", "1.0.3"));
    }

    #[test]
    fn sums_are_those_of_the_standard() {
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn a_question_answered_less_than_a_day_ago_waits_until_that_day_is_over() {
        let (now, hour) = (1_800_000_000, 3600);
        assert_eq!(first_wait(None, now), AFTER_START);
        assert_eq!(first_wait(Some(now - hour), now), EVERY - Duration::from_secs(hour));
        assert_eq!(first_wait(Some(now - 25 * hour), now), AFTER_START);
        assert_eq!(first_wait(Some(now - 24 * hour + 5), now), AFTER_START, "never sooner than a little after start");
        assert_eq!(first_wait(Some(now + hour), now), AFTER_START, "the clock was set back since: the answer counts for nothing");
    }

    #[test]
    fn started_again_the_same_day_the_program_does_not_ask_again() {
        let signals = Arc::new(Signals::default());
        let first_ever = Updates::new(signals.clone(), None);
        assert!(first_ever.asking.lock().due <= Instant::now() + AFTER_START);
        let an_hour_ago = clock() - 3600;
        let an_hour_after_an_answer = Updates::new(signals, Some(an_hour_ago));
        assert!(an_hour_after_an_answer.asking.lock().due > Instant::now() + Duration::from_secs(22 * 3600));
        assert!(!an_hour_after_an_answer.is_due());
        assert_eq!(an_hour_after_an_answer.answered(), Some(an_hour_ago), "kept as it was until GitHub answers again");
    }

    #[test]
    fn with_no_answer_it_is_asked_again_in_a_quarter_of_an_hour_and_once_answered_in_a_day() {
        let left = |asking: &Asking| asking.due.saturating_duration_since(Instant::now());
        let nearly = |wait: Duration| wait - Duration::from_secs(5);
        let mut asking = Asking { due: Instant::now(), answered: None };
        // Also on a computer started less than a day ago: the time to ask
        // again was once reckoned back from now, further than its clock
        // goes, and came out as "at once", over and over.
        asking.note::<()>(&Err(Trouble::NoAnswer("no network".into())));
        assert!(left(&asking) > nearly(AGAIN_AFTER_FAILURE) && left(&asking) <= AGAIN_AFTER_FAILURE);
        assert_eq!(asking.answered, None);
        // An error of GitHub's own is an answer: asking again every quarter
        // of an hour would be asking it a hundred times a day.
        asking.note::<()>(&Err(Trouble::Answered("HTTP 403".into())));
        assert!(left(&asking) > nearly(EVERY));
        assert!(asking.answered.is_some_and(|at| clock() - at < 5));
        asking = Asking { due: Instant::now(), answered: None };
        asking.note(&Ok(()));
        assert!(left(&asking) > nearly(EVERY) && asking.answered.is_some());
    }

    /// A folder of the test's own to stand for the one for temporary files.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("linemix-update-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Who may do what with `path`, as Windows writes it.
    fn who_may(path: &Path) -> String {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT};
        use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            GetNamedSecurityInfoW(PCWSTR(wide.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, &mut descriptor).ok().unwrap();
            let mut text = windows::core::PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, None).unwrap();
            let said = text.to_string().unwrap();
            LocalFree(Some(HLOCAL(text.0 as *mut _)));
            LocalFree(Some(HLOCAL(descriptor.0)));
            said
        }
    }

    #[test]
    fn the_folder_an_installer_is_kept_in_is_closed_to_other_accounts() {
        let temp = scratch("closed");
        let (path, held) = keep(&temp, "OXO-LineMix-Setup-9.9.9.exe", b"the installer").unwrap();
        // Nothing taken over from the folder above (P; Windows may add AI,
        // which changes nothing), and three entries: the owner, Windows,
        // administrators.
        let folder = who_may(path.parent().unwrap()).replace("D:PAI", "D:P");
        assert_eq!(folder, "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        // The installer in it has those and no others.
        let file = who_may(&path);
        assert_eq!(file.matches('(').count(), 3, "{file}");
        assert!(["OW", "SY", "BA"].iter().all(|who| file.contains(&format!(";FA;;;{who})"))), "{file}");
        assert_eq!(std::fs::read(&path).unwrap(), b"the installer", "the account that keeps it can read it, and so start it");
        drop(held);
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn of_an_installer_that_could_not_be_kept_nothing_is_left() {
        let temp = scratch("unkept");
        assert!(keep(&temp, "no such folder\\setup.exe", b"the installer").is_err());
        assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0);
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn installers_earlier_runs_left_are_cleared_away_and_nothing_else() {
        let temp = scratch("sweep");
        let earlier = temp.join(format!("{FOLDER}11-17f3a"));
        let in_use = temp.join(format!("{FOLDER}12-17f3b"));
        let this_run = temp.join(format!("{FOLDER}1-17f3c"));
        let not_ours = temp.join("Something-else-11-17f3a");
        for folder in [&earlier, &in_use, &this_run, &not_ours] {
            std::fs::create_dir(folder).unwrap();
            std::fs::write(folder.join("OXO-LineMix-Setup-9.9.9.exe"), b"an installer").unwrap();
        }
        let a_file = temp.join(format!("{FOLDER}notes.txt"));
        std::fs::write(&a_file, b"a file, not a folder").unwrap();
        // As a program that runs holds its file.
        let running = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(1).open(in_use.join("OXO-LineMix-Setup-9.9.9.exe")).unwrap()
        };
        sweep(&temp, &format!("{FOLDER}1-"));
        assert!(!earlier.exists());
        assert!(in_use.join("OXO-LineMix-Setup-9.9.9.exe").exists(), "what is in use stays");
        assert!(this_run.exists() && not_ours.exists() && a_file.exists());
        drop(running);
        sweep(&temp, &format!("{FOLDER}1-"));
        assert!(!in_use.exists(), "and goes the next time");
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    #[ignore = "asks GitHub over the network"]
    fn the_latest_release_is_read_from_github() {
        let body = fetch(LATEST, 1024 * 1024).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        println!("latest: {}", json["tag_name"]);
        assert!(json["tag_name"].as_str().unwrap().starts_with('v'));
        let asset = json["assets"].as_array().unwrap().iter().find(|a| a["name"].as_str().unwrap().ends_with(".exe")).unwrap();
        println!("{} {}", asset["name"], asset["digest"]);
        assert!(asset["digest"].as_str().unwrap().starts_with("sha256:"));
        // Fetched through GitHub's redirect, it is the file of that sum.
        let bytes = fetch(asset["browser_download_url"].as_str().unwrap(), LARGEST).unwrap();
        assert_eq!(format!("sha256:{}", hex(&sha256(&bytes))), asset["digest"].as_str().unwrap());
    }
}
