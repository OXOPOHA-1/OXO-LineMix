//! Which LineMix cable each audio endpoint belongs to, by the USB serial
//! number of its device: `cargo run --example serial_check -- <endpoint id>...`.

fn main() {
    for id in std::env::args().skip(1) {
        match linemix_cable::defaults::cable_serial_of(&id) {
            Some(serial) => println!("{id}: cable {serial}"),
            None => println!("{id}: not a LineMix cable"),
        }
    }
}
