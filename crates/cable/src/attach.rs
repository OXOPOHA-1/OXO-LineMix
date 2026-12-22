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

/// How the driver is to take in what a cable answers it: as it comes, at the
/// moment it arrives. Left to itself the driver gives each cable a thread of
/// ordinary priority for it, which on a busy computer waits its turn behind
/// everything else that runs. Two cables side by side, every core busy, 20 s
/// of sound at each quality: 20 to 281 gaps that way, none this way. That
/// thread can also bring Windows down (in 0.9.8.1, the driver's issue 209):
/// it lets go of the buffer of a finished transfer too late.
const AS_IT_COMES: [&str; 2] = ["--receive-mode", "low-latency"];

/// Whether the client turned a request down because it does not know
/// [`AS_IT_COMES`]: it came with version 0.9.8.0.
fn is_unknown_mode(error: &str) -> bool {
    error.contains(AS_IT_COMES[0])
}

/// Plug the cable with `busid`, served on the loopback `port`, into Windows.
/// Returns the hub port it was plugged into, which [`detach`] takes.
pub fn attach(port: u16, busid: &str) -> Result<u32, String> {
    let port = port.to_string();
    // `--once`: if the cable is gone, fail instead of retrying forever in
    // the driver. `--terse`: print just the port number.
    let plain = ["--tcp-port", &port, "attach", "--remote", "127.0.0.1", "--bus-id", busid, "--once", "--terse"];
    let output = match run(&[&plain[..], &AS_IT_COMES].concat()) {
        Err(error) if is_unknown_mode(&error) => {
            log::warn!("usbip-win2 is older than 0.9.8.0: cables may crackle while the computer is busy");
            run(&plain)?
        }
        result => result?,
    };
    output
        .split(|c: char| !c.is_ascii_digit())
        .find_map(|word| word.parse::<u32>().ok())
        .ok_or_else(|| format!("unexpected reply from usbip: {}", output.trim()))
}

/// A cable just plugged in.
#[derive(Clone, Copy, Debug)]
pub struct Plugged {
    /// The hub port, as [`attach`] returns it.
    pub hub_port: u32,
    /// Both its endpoints were there before `plug` returned, and the
    /// cable's sample format was set on them. If not (on a computer that
    /// has never seen the cable Windows first installs its driver, which
    /// can take minutes), [`set_format`] is for whoever sees them arrive.
    pub arrived: bool,
}

/// Plug a cable in and see it through the first seconds of its arrival:
/// wait (10 s at most) until Windows has created its endpoints, calling
/// `tend` every 50 ms meanwhile, and make Windows use the cable's own
/// sample format. `tend` looks after the default roles (see
/// [`crate::roles::Keeper`]); it returns how many it gave back, and keeps
/// doing so after this returns, for as long as the cable is arriving.
///
/// `serial` is the cable's USB serial number (`CableSpec::serial`).
pub fn plug(port: u16, busid: &str, serial: &str, quality: Quality, mut tend: impl FnMut() -> usize) -> Result<Plugged, String> {
    let hub_port = attach(port, busid)?;
    // Windows may switch defaults a moment after the endpoints appear:
    // they are looked at quickly, and given back before anyone can hear
    // them; until a second has passed with nothing to give back.
    let give_up = Instant::now() + Duration::from_secs(10);
    let mut calm = 0;
    let mut arrived = false;
    while Instant::now() < give_up && calm < 20 {
        std::thread::sleep(Duration::from_millis(50));
        let given = tend();
        arrived = arrived || defaults::endpoints_there(serial) >= 2;
        if given == 0 && arrived {
            calm += 1;
        } else {
            calm = 0;
        }
    }
    if arrived {
        set_format(serial, quality, &mut tend);
    }
    Ok(Plugged { hub_port, arrived })
}

/// Windows may remember a cable with another format (its quality was
/// changed since), and a stale one would make it unusable: set the cable's
/// own on its endpoints. `tend` as for [`plug`].
pub fn set_format(serial: &str, quality: Quality, mut tend: impl FnMut() -> usize) {
    if defaults::set_format_of_cable(serial, quality.rate(), quality.sample_bytes()) > 0 {
        // Changing the format restarts the endpoints, which can reshuffle
        // defaults once more.
        std::thread::sleep(Duration::from_millis(200));
        tend();
    }
}

/// Wait until Windows has let go of the endpoints of the cable whose serial
/// is `serial` after it was unplugged, so that plugging it in again starts
/// clean.
pub fn wait_gone(serial: &str) {
    let give_up = Instant::now() + Duration::from_secs(4);
    while Instant::now() < give_up && defaults::endpoints_there(serial) > 0 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_client_that_does_not_know_the_mode_is_asked_without_it() {
        // As the client words it for an option it does not have, for a value
        // it does not have, and for a cable that is not there.
        assert!(is_unknown_mode("attach: The following arguments were not expected: --receive-mode low-latency\r\nRun with --help for more information."));
        assert!(is_unknown_mode("--receive-mode: low-latency not in {zero-copy}\r\nRun with --help for more information."));
        assert!(!is_unknown_mode("error: can't connect to 127.0.0.1:50321"));
        assert!(!is_unknown_mode(""));
    }
}
