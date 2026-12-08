//! Play a steady 1 kHz tone on one output from the command line:
//! `cargo run --example tone -- <output name part> <seconds>`. Into a
//! LineMix cable it is heard nowhere in the room, and it gives a line a
//! sound that is always there, to see when it starts and stops.

use std::sync::Arc;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (Some(output), Some(seconds)) = (arguments.first(), arguments.get(1).and_then(|s| s.parse::<f32>().ok())) else {
        eprintln!("usage: tone <output name part> <seconds>");
        for device in linemix_engine::list_devices().unwrap_or_default() {
            eprintln!("  {:?}  {}", device.flow, device.name);
        }
        std::process::exit(2);
    };
    let devices = linemix_engine::list_devices().unwrap_or_default();
    let Some(device) = devices.iter().find(|d| d.flow == linemix_engine::Flow::Render && d.name.contains(output.as_str())) else {
        eprintln!("no such output");
        std::process::exit(1);
    };
    let rate = 48_000u32;
    let samples = (0..(seconds * rate as f32) as usize)
        .map(|i| 0.25 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / rate as f32).sin())
        .collect();
    let mut player = linemix_engine::CuePlayer::new();
    player.play(Some(&device.id), &Arc::new(linemix_engine::CueSound { rate, samples }), 1.0);
    println!("playing on {}", device.name);
    std::thread::sleep(std::time::Duration::from_secs_f32(seconds + 0.5));
}
