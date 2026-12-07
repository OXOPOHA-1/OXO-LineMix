//! Measure the round trip between two devices from the command line:
//! `cargo run --example measure -- <output name part> <input name part>`.
//! With a LineMix cable (its speakers in, its microphone out) nothing is
//! heard in the room.

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (Some(output), Some(input)) = (arguments.first(), arguments.get(1)) else {
        eprintln!("usage: measure <output name part> <input name part>");
        for device in linemix_engine::list_devices().unwrap_or_default() {
            eprintln!("  {:?}  {}", device.flow, device.name);
        }
        std::process::exit(2);
    };
    let devices = linemix_engine::list_devices().unwrap_or_default();
    let find = |flow: linemix_engine::Flow, part: &str| devices.iter().find(|d| d.flow == flow && d.name.contains(part)).map(|d| (d.id.clone(), d.name.clone()));
    let (Some((out_id, out_name)), Some((in_id, in_name))) = (find(linemix_engine::Flow::Render, output), find(linemix_engine::Flow::Capture, input)) else {
        eprintln!("no such devices");
        std::process::exit(1);
    };
    for _ in 0..3 {
        println!("{out_name} -> {in_name}: {:?}", linemix_engine::round_trip(&out_id, &in_id));
    }
}
