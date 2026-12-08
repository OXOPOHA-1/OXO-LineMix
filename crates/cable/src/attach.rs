//! Plugging cables into Windows through the `usbip-win2` host controller.
//!
//! `usbip-win2` (BSD-2-Clause, <https://github.com/vadimgrn/usbip-win2>) is
//! installed separately; this module only runs its command-line client.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::defaults;
use crate::uac1::Quality;

/// Do not flash a console window when running the client.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Where the `usbip.exe` client is, if `usbip-win2` is installed.
///
/// Only where its installer puts it, under Program Files, which takes an
/// administrator to write to. Not along `PATH`: any folder on it that an
/// ordinary user can write to would let a planted `usbip.exe` be run.
pub fn client_path() -> Option<PathBuf> {
    ["ProgramFiles", "ProgramW6432"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join("USBip").join("usbip.exe"))
        .find(|path| path.is_file())
}

/// Whether the host controller is installed.
pub fn is_available() -> bool {
    client_path().is_some()
}

fn run(arguments: &[&str]) -> Result<String, String> {
    let client = client_path().ok_or("usbip-win2 is not installed")?;
    let output = Command::new(client)
        .args(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| error.to_string())?;
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if output.status.success() { Ok(text) } else { Err(text.trim().to_owned()) }
}

/// Plug the cable with `busid`, served on the loopback `port`, into Windows.
/// Returns the hub port it was plugged into, which [`detach`] takes.
pub fn attach(port: u16, busid: &str) -> Result<u32, String> {
    // `--once`: if the cable is gone, fail instead of retrying forever in
    // the driver. `--terse`: print just the port number.
    let output =
        run(&["--tcp-port", &port.to_string(), "attach", "--remote", "127.0.0.1", "--bus-id", busid, "--once", "--terse"])?;
    output
        .split(|c: char| !c.is_ascii_digit())
        .find_map(|word| word.parse::<u32>().ok())
        .ok_or_else(|| format!("unexpected reply from usbip: {}", output.trim()))
}

/// Plug a cable in and see it safely through its arrival: wait until
/// Windows has created its endpoints, and undo Windows making the newcomer
/// the default device (except for the roles in `keep`, see [`defaults`]),
/// and make Windows use the cable's own sample format.
///
/// `serial` is the cable's USB serial number (`CableSpec::serial`). Returns
/// the hub port, as [`attach`] does.
pub fn plug(port: u16, busid: &str, serial: &str, quality: Quality, keep: u8) -> Result<u32, String> {
    let before = defaults::snapshot();
    let hub_port = attach(port, busid)?;

    // Driver setup on a first plug-in can take a few seconds, and Windows
    // may switch defaults a moment after the endpoints appear. Poll quickly
    // so that a taken default is given back before anyone can hear it.
    let give_up = Instant::now() + Duration::from_secs(10);
    let mut calm = 0;
    while Instant::now() < give_up && calm < 20 {
        std::thread::sleep(Duration::from_millis(50));
        let restored = defaults::restore_taken(&before, keep);
        if restored == 0 && defaults::arrived_since(&before) >= 2 {
            calm += 1;
        } else {
            calm = 0;
        }
    }
    // Windows may remember this device with another format (the cable's
    // quality was changed since); a stale one would make it unusable.
    if defaults::set_format_of_cable(serial, quality.rate(), quality.sample_bytes()) > 0 {
        // Changing the format restarts the endpoints, which can reshuffle
        // defaults once more.
        std::thread::sleep(Duration::from_millis(200));
        defaults::restore_taken(&before, keep);
    }
    Ok(hub_port)
}

/// Wait until Windows has let go of the endpoints of the cable whose serial
/// is `serial` after it was unplugged, so that plugging it in again starts
/// clean.
pub fn wait_gone(serial: &str) {
    let give_up = Instant::now() + Duration::from_secs(4);
    while Instant::now() < give_up && defaults::live_endpoints(serial) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Unplug whatever is on hub port `port`.
pub fn detach(port: u32) -> Result<(), String> {
    run(&["detach", "--port", &port.to_string()]).map(|_| ())
}

/// What the host controller currently has attached, as the client prints it.
pub fn ports() -> Result<String, String> {
    run(&["port"])
}
