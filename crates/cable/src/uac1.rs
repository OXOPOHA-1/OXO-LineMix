//! USB Audio Class 1.0 descriptors for one cable.
//!
//! A cable is a USB device with two audio functions that share one clock: a
//! "speaker" the computer plays into and a "line input" it records from.
//! Whatever is played into the first comes out of the second, bit for bit.
//!
//! There are deliberately no feature units (hardware volume/mute): Windows
//! then applies volume in software and the cable itself stays transparent.

/// Sample formats a cable can be created with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quality {
    /// 48 kHz, 16-bit: what games, browsers and voice chat use.
    Standard,
    /// 48 kHz, 24-bit.
    High,
    /// 96 kHz, 24-bit.
    Studio,
    /// 192 kHz, 24-bit. Too much for a full-speed device: this one is a
    /// high-speed USB Audio Class 2 device (see [`crate::uac2`]).
    Ultra,
}

impl Quality {
    pub fn rate(self) -> u32 {
        match self {
            Quality::Standard | Quality::High => 48_000,
            Quality::Studio => 96_000,
            Quality::Ultra => 192_000,
        }
    }

    /// Bytes per sample.
    pub fn sample_bytes(self) -> usize {
        match self {
            Quality::Standard => 2,
            Quality::High | Quality::Studio | Quality::Ultra => 3,
        }
    }

    /// Whether the cable is the high-speed UAC2 device rather than the
    /// full-speed UAC1 one.
    pub fn is_uac2(self) -> bool {
        self == Quality::Ultra
    }

    /// Isochronous packets per millisecond: one per frame at full speed, one
    /// per microframe at high speed.
    pub fn packets_per_ms(self) -> u32 {
        if self.is_uac2() { crate::uac2::PACKETS_PER_MS } else { 1 }
    }
}

pub const CHANNELS: usize = 2;

/// Everything that defines a cable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CableSpec {
    /// Stable identity of the cable; keeps Windows' device instance, and with
    /// it every program's device selection, the same across runs.
    pub id: u32,
    /// Name shown by Windows, e.g. "LineMix Cable 1".
    pub name: String,
    pub quality: Quality,
    /// Hand playback audio to the recording side as soon as its transfer
    /// arrives, instead of at the moment it is nominally played. About 8 ms
    /// less latency, at the cost of less reserve against a transfer that
    /// Windows sends late (see `session`). Changes no descriptor: Windows
    /// sees the same device either way.
    pub prompt: bool,
}

impl CableSpec {
    /// Bytes per audio frame (all channels).
    pub fn frame_bytes(&self) -> usize {
        CHANNELS * self.quality.sample_bytes()
    }

    /// The USB serial number, which is what Windows tells devices apart by.
    ///
    /// It is derived from the id and the *name*, and from nothing else:
    ///
    /// * the same cable is the same device on every run, so programs keep
    ///   their device selection;
    /// * a renamed cable is a new device, because Windows fixes a device's
    ///   name when it first sees it and would keep showing the old one;
    /// * changing the quality keeps the device, so Windows does not collect
    ///   same-named leftovers and start numbering them ("2- Cable").
    pub fn serial(&self) -> String {
        // FNV-1a, 48 bits of it: stable across builds and platforms.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in self.id.to_le_bytes().into_iter().chain(self.name.bytes()) {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("LMX{:012X}", hash & 0xFFFF_FFFF_FFFF)
    }

    /// Audio in one isochronous packet (a frame at full speed, a microframe
    /// at high speed), in bytes. Every rate divides evenly.
    pub fn packet_bytes(&self) -> usize {
        (self.quality.rate() / (1000 * self.quality.packets_per_ms())) as usize * self.frame_bytes()
    }

    /// Largest isochronous packet: one packet's worth of audio plus one
    /// extra sample frame of slack.
    pub fn max_packet(&self) -> u16 {
        (self.packet_bytes() + self.frame_bytes()) as u16
    }
}

/// Vendor id of pid.codes, which hands out product ids to open-source
/// projects; 0x0001 is its shared test id until LineMix has one of its own.
pub const VENDOR_ID: u16 = 0x1209;
pub const PRODUCT_ID: u16 = 0x0001;
pub const BCD_DEVICE: u16 = 0x0100;

/// Endpoint numbers (without the direction bit).
pub const EP_PLAYBACK: u8 = 1;
pub const EP_CAPTURE: u8 = 2;
/// Interface numbers.
pub const IF_CONTROL: u8 = 0;
pub const IF_PLAYBACK: u8 = 1;
pub const IF_CAPTURE: u8 = 2;

const CLASS_AUDIO: u8 = 0x01;
const SUBCLASS_CONTROL: u8 = 0x01;
const SUBCLASS_STREAMING: u8 = 0x02;
const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;

pub const STRING_MANUFACTURER: u8 = 1;
pub const STRING_PRODUCT: u8 = 2;
pub const STRING_SERIAL: u8 = 3;

/// `(class, subclass, protocol)` of the three interfaces.
pub const INTERFACES: [(u8, u8, u8); 3] =
    [(CLASS_AUDIO, SUBCLASS_CONTROL, 0), (CLASS_AUDIO, SUBCLASS_STREAMING, 0), (CLASS_AUDIO, SUBCLASS_STREAMING, 0)];

pub fn device_descriptor() -> [u8; 18] {
    let [vendor_lo, vendor_hi] = VENDOR_ID.to_le_bytes();
    let [product_lo, product_hi] = PRODUCT_ID.to_le_bytes();
    let [device_lo, device_hi] = BCD_DEVICE.to_le_bytes();
    [
        18, 0x01, // device descriptor
        0x00, 0x02, // USB 2.0
        0, 0, 0,  // class is defined per interface
        64, // control endpoint packet size
        vendor_lo, vendor_hi, product_lo, product_hi, device_lo, device_hi,
        STRING_MANUFACTURER, STRING_PRODUCT, STRING_SERIAL,
        1, // one configuration
    ]
}

/// The complete configuration descriptor.
pub fn configuration_descriptor(spec: &CableSpec) -> Vec<u8> {
    let rate = spec.quality.rate().to_le_bytes();
    let subframe = spec.quality.sample_bytes() as u8;
    let [packet_lo, packet_hi] = spec.max_packet().to_le_bytes();

    // Audio control: two independent paths.
    //   playback: USB stream (1) -> speaker terminal (2)
    //   capture:  line-in terminal (3) -> USB stream (4)
    let mut control = Vec::new();
    let input_terminal = |id: u8, kind: u16| {
        let [lo, hi] = kind.to_le_bytes();
        [12, CS_INTERFACE, 0x02, id, lo, hi, 0, CHANNELS as u8, 0x03, 0x00, 0, 0]
    };
    let output_terminal = |id: u8, kind: u16, source: u8| {
        let [lo, hi] = kind.to_le_bytes();
        [9, CS_INTERFACE, 0x03, id, lo, hi, 0, source, 0]
    };
    control.extend_from_slice(&input_terminal(1, 0x0101)); // USB streaming
    control.extend_from_slice(&output_terminal(2, 0x0301, 1)); // speaker
    // A line input, not a microphone: Windows runs voice processing (noise
    // suppression, which erases steady tones) on anything that calls itself
    // a microphone, and a cable must not alter what passes through it.
    control.extend_from_slice(&input_terminal(3, 0x0603)); // line connector
    control.extend_from_slice(&output_terminal(4, 0x0101, 3)); // USB streaming
    let control_total = (10 + control.len()) as u16;
    let [control_lo, control_hi] = control_total.to_le_bytes();

    let mut body = Vec::new();
    body.extend_from_slice(&[9, 0x04, IF_CONTROL, 0, 0, CLASS_AUDIO, SUBCLASS_CONTROL, 0, 0]);
    body.extend_from_slice(&[10, CS_INTERFACE, 0x01, 0x00, 0x01, control_lo, control_hi, 2, IF_PLAYBACK, IF_CAPTURE]);
    body.extend_from_slice(&control);

    // A streaming interface: alternate 0 carries nothing (idle), alternate 1
    // carries the stream. Windows selects 1 only while audio is flowing.
    let mut streaming = |interface: u8, terminal: u8, endpoint_address: u8| {
        body.extend_from_slice(&[9, 0x04, interface, 0, 0, CLASS_AUDIO, SUBCLASS_STREAMING, 0, 0]);
        body.extend_from_slice(&[9, 0x04, interface, 1, 1, CLASS_AUDIO, SUBCLASS_STREAMING, 0, 0]);
        // General: linked terminal, 1 frame of delay, PCM.
        body.extend_from_slice(&[7, CS_INTERFACE, 0x01, terminal, 1, 0x01, 0x00]);
        // Format type I, one fixed sampling frequency.
        body.extend_from_slice(&[
            11, CS_INTERFACE, 0x02, 0x01, CHANNELS as u8, subframe, subframe * 8, 1, rate[0], rate[1], rate[2],
        ]);
        // Isochronous, synchronous (locked to the USB frame clock), every frame.
        body.extend_from_slice(&[9, 0x05, endpoint_address, 0x0D, packet_lo, packet_hi, 1, 0, 0]);
        body.extend_from_slice(&[7, CS_ENDPOINT, 0x01, 0x00, 0, 0, 0]);
    };
    streaming(IF_PLAYBACK, 1, EP_PLAYBACK);
    streaming(IF_CAPTURE, 4, 0x80 | EP_CAPTURE);

    let total = (9 + body.len()) as u16;
    let [total_lo, total_hi] = total.to_le_bytes();
    let mut descriptor = vec![
        9, 0x02, total_lo, total_hi, 3, // three interfaces
        1,    // configuration value
        0,    // no name
        0xC0, // self powered
        0,    // draws nothing from the bus
    ];
    descriptor.extend_from_slice(&body);
    descriptor
}

/// A string descriptor; index 0 is the language table.
pub fn string_descriptor(spec: &CableSpec, index: u8) -> Option<Vec<u8>> {
    let text = match index {
        0 => return Some(vec![4, 0x03, 0x09, 0x04]), // US English
        STRING_MANUFACTURER => "OXO".to_owned(),
        STRING_PRODUCT => spec.name.clone(),
        STRING_SERIAL => spec.serial(),
        _ => return None,
    };
    // A descriptor is at most 255 bytes: 2 of header and 126 UTF-16 units.
    let units: Vec<u16> = text.encode_utf16().take(126).collect();
    let mut descriptor = vec![(2 + units.len() * 2) as u8, 0x03];
    for unit in units {
        descriptor.extend_from_slice(&unit.to_le_bytes());
    }
    Some(descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(quality: Quality) -> CableSpec {
        CableSpec { id: 0x2A, name: "LineMix Cable 1".into(), quality, prompt: false }
    }

    /// Walk the descriptor chain the way a host does.
    fn walk(descriptor: &[u8]) -> Vec<&[u8]> {
        let mut parts = Vec::new();
        let mut at = 0;
        while at < descriptor.len() {
            let length = descriptor[at] as usize;
            assert!(length >= 2 && at + length <= descriptor.len(), "broken chain at {at}");
            parts.push(&descriptor[at..at + length]);
            at += length;
        }
        parts
    }

    #[test]
    fn configuration_is_well_formed() {
        for quality in [Quality::Standard, Quality::High, Quality::Studio] {
            let spec = spec(quality);
            let descriptor = configuration_descriptor(&spec);
            // Prompt mode is the cable's own business; Windows sees the same device.
            assert_eq!(descriptor, configuration_descriptor(&CableSpec { prompt: true, ..spec.clone() }));
            let total = u16::from_le_bytes([descriptor[2], descriptor[3]]) as usize;
            assert_eq!(total, descriptor.len());
            let parts = walk(&descriptor);

            // Interface 0, then two alternates each for interfaces 1 and 2.
            let interfaces: Vec<(u8, u8, u8)> =
                parts.iter().filter(|p| p[1] == 0x04).map(|p| (p[2], p[3], p[4])).collect();
            assert_eq!(interfaces, [(0, 0, 0), (1, 0, 0), (1, 1, 1), (2, 0, 0), (2, 1, 1)]);

            // The class-specific control header covers exactly its units.
            let header = parts.iter().find(|p| p[1] == CS_INTERFACE && p[2] == 0x01 && p.len() == 10).unwrap();
            let claimed = u16::from_le_bytes([header[5], header[6]]) as usize;
            let units: usize = parts.iter().filter(|p| p[1] == CS_INTERFACE && p.len() != 7 && p.len() != 11).map(|p| p.len()).sum();
            assert_eq!(claimed, units);

            // One isochronous endpoint per direction, big enough for a frame.
            let endpoints: Vec<&&[u8]> = parts.iter().filter(|p| p[1] == 0x05).collect();
            assert_eq!(endpoints.iter().map(|p| p[2]).collect::<Vec<_>>(), [0x01, 0x82]);
            for endpoint in endpoints {
                let size = u16::from_le_bytes([endpoint[4], endpoint[5]]) as usize;
                assert!(size >= spec.quality.rate() as usize / 1000 * spec.frame_bytes());
                assert!(size <= 1023, "does not fit a full-speed frame");
            }
        }
    }

    #[test]
    fn strings() {
        let spec = spec(Quality::Standard);
        let serial = spec.serial();
        // usbip-win2 accepts at most 15 alphanumeric characters.
        assert!(serial.len() <= 15 && serial.chars().all(|c| c.is_ascii_alphanumeric()), "{serial}");
        assert_eq!(serial, CableSpec { quality: Quality::Studio, ..spec.clone() }.serial(), "quality must not change it");
        assert_eq!(serial, CableSpec { prompt: true, ..spec.clone() }.serial(), "prompt mode must not change it");
        assert_ne!(serial, CableSpec { name: "Other".into(), ..spec.clone() }.serial());
        assert_ne!(serial, CableSpec { id: 43, ..spec.clone() }.serial());
        let product = string_descriptor(&spec, STRING_PRODUCT).unwrap();
        assert_eq!(product[0] as usize, product.len());
        assert_eq!(product.len(), 2 + "LineMix Cable 1".len() * 2);
        assert!(string_descriptor(&spec, 9).is_none());
        // Non-ASCII names survive.
        let named = CableSpec { name: "Стрим".into(), ..spec };
        assert_eq!(string_descriptor(&named, STRING_PRODUCT).unwrap().len(), 2 + 5 * 2);
    }
}
