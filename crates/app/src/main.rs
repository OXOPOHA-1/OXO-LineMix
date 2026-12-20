//! OXO LineMix: a visual audio router for Windows.

// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod cables;
mod config;
mod filetype;
mod core;
mod hotkeys;
mod i18n;
mod import;
mod intercept;
mod own_output;
mod keys;
mod platform;
mod plugin_settings;
mod share;
mod ui;
mod update;

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use linemix_engine::{Engine, EngineEvent};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

use crate::config::Config;
pub use linemix_look::{logo, theme, widgets, wordmark};
use crate::core::Core;
use crate::platform::{Shared, Signals};

/// UTF-16, NUL-terminated.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open a web page in the default browser.
/// Tell Windows how to start the program again after a failure: hidden,
/// and, if it was quit with its cables kept (`resting`), as that again: the
/// cables alone, not the whole program the user had closed.
pub(crate) fn register_restart(resting: bool) {
    let arguments = if resting { w!("--hidden --rest") } else { w!("--hidden") };
    unsafe {
        let _ = windows::Win32::System::Recovery::RegisterApplicationRestart(arguments, windows::Win32::System::Recovery::RESTART_NO_REBOOT);
    }
}

pub(crate) fn open_url(url: &str) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;
    let url = wide(url);
    // Windows answers with a number over 32 when it has opened it.
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL).0 as usize > 32 }
}

/// The cable driver's installer the LineMix installer left next to the
/// program when the user chose to install the driver later.
pub(crate) fn bundled_driver() -> Option<std::path::PathBuf> {
    let path = std::env::current_exe().ok()?.parent()?.join("usbip-win2-setup.exe");
    path.is_file().then_some(path)
}

/// Run the cable driver's installer quietly, as administrator: Windows asks
/// first. The cables window notices the driver once it is there.
pub(crate) fn install_bundled_driver(installer: &std::path::Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;
    let file = wide(&installer.display().to_string());
    unsafe {
        ShellExecuteW(None, w!("runas"), PCWSTR(file.as_ptr()), w!("/SILENT /SUPPRESSMSGBOXES /NORESTART /SP-"), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// What goes to the thread that writes the log.
enum LogLine {
    Text(String),
    /// Write out everything sent so far, then answer.
    Flush(crossbeam_channel::Sender<()>),
}

/// Writes warnings and errors next to the configuration file, on a thread
/// of its own: whoever logs only hands the line over and goes on. A sound
/// thread that waited for the disk (busy with something else, a slow drive)
/// would leave a gap in the sound, which it would then log, and wait again.
struct FileLogger(crossbeam_channel::Sender<LogLine>);

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if cfg!(debug_assertions) {
            eprintln!("[{}] {}", record.level(), record.args());
        }
        // The time of day, to the millisecond: to match what is written here
        // to the moment something was heard.
        let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let line = format!(
            "{:02}:{:02}:{:02}.{:03} [{}] {}: {}
",
            now.wHour,
            now.wMinute,
            now.wSecond,
            now.wMilliseconds,
            record.level(),
            record.target(),
            record.args()
        );
        let _ = self.0.send(LogLine::Text(line));
    }

    /// Wait (a second at most) until what was logged is on the disk: for the
    /// last words of a crash.
    fn flush(&self) {
        let (done, wait) = crossbeam_channel::bounded(1);
        if self.0.send(LogLine::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(1));
        }
    }
}

fn init_logging() {
    let path = Config::path().with_file_name("linemix.log");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Start a fresh log each run so it can never grow without bound; the
    // previous run's stays beside it, for when that run ended badly.
    let _ = std::fs::rename(&path, path.with_file_name("linemix.previous.log"));
    let mut file = std::fs::File::create(path).ok();
    let (lines, inbox) = crossbeam_channel::unbounded::<LogLine>();
    let _ = std::thread::Builder::new().name("log".into()).spawn(move || {
        for line in inbox {
            match line {
                LogLine::Text(text) => {
                    if let Some(file) = file.as_mut() {
                        let _ = file.write_all(text.as_bytes());
                    }
                }
                LogLine::Flush(done) => {
                    if let Some(file) = file.as_mut() {
                        let _ = file.flush();
                    }
                    let _ = done.send(());
                }
            }
        }
    });
    let logger = Box::leak(Box::new(FileLogger(lines)));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    // A failure anywhere ends the program at once (the release build does not
    // unwind); say where in the log first, since there is no console.
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        log::error!("crashed on thread {}: {info}", thread.name().unwrap_or("unnamed"));
        log::logger().flush();
    }));
}

fn main() {
    let start_hidden = std::env::args().any(|arg| arg == "--hidden");

    // One instance only: two routers fighting over the same devices would
    // double every sound. A second launch just brings the first to front.
    let _instance = unsafe { CreateMutexW(None, false, w!("OXO.LineMix.Instance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // A settings file named on the command line (one double-clicked in
        // Explorer) is opened by the copy that is running.
        let file = std::env::args_os().skip(1).map(std::path::PathBuf::from).find(|path| path.is_file());
        let file = file.map(|path| std::path::absolute(&path).unwrap_or(path));
        platform::activate_running_instance(file.as_deref());
        return;
    }

    init_logging();
    // Should the program ever fail or hang, Windows starts it again, into
    // the tray: the cables come back under the ids they had, and every line
    // runs again. Not after a restart of Windows: starting with Windows is
    // a setting of its own. (Windows does this only for a program that has
    // run a minute, so a failure at start cannot loop.)
    register_restart(false);
    // For checking the above: fail on purpose, as a real failure would.
    // Only in a build made for that check, as a release build is made
    // (`cargo build --release -p linemix --features fail-after`), and only
    // with LINEMIX_FAIL_AFTER set to the seconds to wait.
    #[cfg(feature = "fail-after")]
    if let Some(seconds) = std::env::var("LINEMIX_FAIL_AFTER").ok().and_then(|value| value.parse::<u64>().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            panic!("failing on purpose after {seconds} s (LINEMIX_FAIL_AFTER)");
        });
    }
    // Not when started for a look at the interface (a check, not a use).
    if std::env::var_os("LINEMIX_SHOW").is_none() {
        filetype::register();
    }
    let config = Config::load();
    let signals = Arc::new(Signals::default());
    let engine = Engine::new({
        let signals = signals.clone();
        move |event| {
            if event == EngineEvent::DevicesChanged {
                signals.devices_dirty.store(true, Ordering::Release);
            }
            signals.repaint();
        }
    });
    let watch = engine.cable_watch();
    let shared = Arc::new(Shared::new(Core::new(config, engine, cables::Cables::new(signals.clone(), watch)), signals.clone()));
    // Plugins report from their own thread: new settings to save, and
    // loading finished or failed.
    linemix_engine::plugin::set_listener({
        let shared = shared.clone();
        move |event| {
            if let linemix_engine::PluginEvent::State { instance, state } = &event {
                shared.core.lock().plugin_state_changed(*instance, state);
            }
            shared.signals.repaint();
        }
    });
    // Started again by Windows after a failure while quit with the cables
    // kept: the cables alone, as it was.
    if std::env::args().any(|arg| arg == "--rest") {
        let mut core = shared.core.lock();
        if core.quits_to_cables() {
            core.rest();
            shared.resting.store(true, Ordering::Release);
            register_restart(true);
        }
    }
    let platform_thread = platform::spawn(shared.clone());

    let accent = shared.core.lock().config.settings.accent.unwrap_or(theme::DEFAULT_ACCENT);
    shared.set_accent(accent);
    let icon = egui::IconData { rgba: logo::render_tinted(64, accent), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("OXO LineMix")
            .with_inner_size([1160.0, 680.0])
            .with_min_inner_size([900.0, 480.0])
            // The application draws its own title bar and window buttons.
            .with_decorations(false)
            .with_icon(Arc::new(icon))
            // Asked to show a window for a check of the interface: do not
            // take the keyboard away from whoever is working.
            .with_active(std::env::var_os("LINEMIX_SHOW").is_none())
            .with_visible(!start_hidden),
        // Every window is drawn on this one thread, one after another: with
        // each waiting for the screen's refresh after its frame, two windows
        // with moving meters wait for each other and stutter. The program
        // paces its frames itself (about 60 a second while meters move).
        glow_options: eframe::egui_glow::GlowConfiguration { vsync: false, ..Default::default() },
        ..Default::default()
    };
    let result = eframe::run_native("OXO LineMix", options, {
        let shared = shared.clone();
        let signals = signals.clone();
        Box::new(move |cc| Ok(Box::new(ui::Shell::new(cc, shared, signals))))
    });
    if let Err(error) = result {
        log::error!("window error: {error}");
    }

    shared.shutdown();
    let _ = platform_thread.join();
    // The programs given outputs of their own play where Windows plays
    // again: their cables go with this process.
    shared.core.lock().give_programs_back();
    shared.core.lock().save_if_due(true);
}

#[cfg(test)]
mod logo_preview {
    /// Writes the mark as raw RGBA for a look at full size:
    /// `LINEMIX_LOGO_OUT=<file> cargo test -p linemix write_the_logo -- --ignored`
    #[test]
    #[ignore = "writes a file"]
    fn write_the_logo() {
        let Some(path) = std::env::var_os("LINEMIX_LOGO_OUT") else { return };
        std::fs::write(path, crate::logo::render(256)).unwrap();
    }
}
