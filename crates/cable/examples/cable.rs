//! Command-line harness for the cables.
//!
//! ```text
//! cable [count] [standard|high|studio|ultra] [prompt]
//! ```
//!
//! Creates the cables, plugs them into Windows (if `usbip-win2` is
//! installed) and keeps them alive until Enter is pressed. `prompt` hands
//! playback audio to the recording side as soon as it arrives (see
//! `CableSpec::prompt`).

use linemix_cable::{CableHost, CableSpec, Quality, attach};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let count: u32 = args.first().and_then(|a| a.parse().ok()).unwrap_or(1);
    let quality = match args.get(1).map(String::as_str) {
        Some("high") => Quality::High,
        Some("studio") => Quality::Studio,
        Some("ultra") => Quality::Ultra,
        _ => Quality::Standard,
    };
    let prompt = args.get(2).is_some_and(|a| a == "prompt");

    let host = CableHost::start(0).expect("start the cable host");
    println!("serving on 127.0.0.1:{}", host.port());
    let mut plugged = Vec::new();
    for id in 1..=count {
        let name = format!("LineMix Cable {id}");
        let spec = CableSpec { id, name: name.clone(), quality, prompt };
        let serial = spec.serial();
        let busid = host.add(spec);
        if !attach::is_available() {
            println!("cable {id}: bus id {busid} (usbip-win2 is not installed, not attaching)");
            continue;
        }
        match attach::plug(host.port(), &busid, &serial, quality, 0) {
            Ok(port) => {
                println!("cable {id}: plugged into hub port {port}");
                plugged.push(port);
            }
            Err(error) => println!("cable {id}: could not attach: {error}"),
        }
    }

    println!("press Enter to unplug and exit");
    let _ = std::io::stdin().read_line(&mut String::new());
    for cable in host.list() {
        println!("cable {}: attached = {}, prompt = {}, gaps = {}", cable.spec.id, cable.attached, cable.spec.prompt, cable.gaps);
    }
    for port in plugged {
        let _ = attach::detach(port);
    }
}
