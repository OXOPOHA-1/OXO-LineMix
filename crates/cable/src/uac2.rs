//! USB Audio Class 2.0 descriptors and class requests, for the qualities a
//! full-speed UAC1 device cannot carry.
//!
//! 192 kHz × 24-bit × stereo is 1152 bytes a millisecond, more than the 1023
//! a full-speed isochronous endpoint may move in a frame. So this device runs
//! at high speed, where a packet goes every 125 µs microframe, and speaks
//! UAC2, which is what Windows' inbox driver (`usbaudio2.sys`) supports at
//! high speed.
//!
//! The layout mirrors the UAC1 cable: one clock, a "speaker" path the
//! computer plays into and a "line input" path it records from, no feature
//! units (Windows then applies volume in software and the cable stays
//! transparent).
//!
//! Synchronisation. The emulation completes packets in step with the bus
//! clock (see `session`), exactly 24 sample frames every microframe; the
//! cable's clock *is* the host's start-of-frame clock. So:
//!
//! * the clock source is an internal fixed clock synchronised to SOF;
//! * playback (OUT) is **adaptive**: the device takes whatever the host sends
//!   each microframe. An asynchronous OUT endpoint would need an explicit
//!   feedback endpoint, which would only ever report the nominal rate;
//! * recording (IN) is **asynchronous**: the host takes the rate from how
//!   much arrives, which is exactly the nominal rate. Asynchronous IN needs
//!   no feedback and is the form every UAC2 recording interface supports.

use crate::uac1::{CHANNELS, CableSpec, EP_CAPTURE, EP_PLAYBACK, IF_CAPTURE, IF_CONTROL, IF_PLAYBACK};

/// Product id of the UAC2 cable. Different from the UAC1 one, so Windows
/// does not apply what it remembers about one device to the other.
pub const PRODUCT_ID: u16 = 0x0002;

/// Packets per millisecond: one per microframe (`bInterval` 1).
pub const PACKETS_PER_MS: u32 = 8;

const CLASS_AUDIO: u8 = 0x01;
const SUBCLASS_CONTROL: u8 = 0x01;
const SUBCLASS_STREAMING: u8 = 0x02;
/// `bInterfaceProtocol` of every interface of a UAC2 function.
const IP_VERSION_02_00: u8 = 0x20;
const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;

/// Entity ids inside the audio control interface.
pub const CLOCK_ID: u8 = 10;
const TERMINAL_USB_IN: u8 = 1;
const TERMINAL_SPEAKER: u8 = 2;
const TERMINAL_LINE: u8 = 3;
const TERMINAL_USB_OUT: u8 = 4;

/// Class request codes and clock source control selectors.
pub const REQUEST_CUR: u8 = 0x01;
pub const REQUEST_RANGE: u8 = 0x02;
pub const CS_SAM_FREQ_CONTROL: u8 = 0x01;
pub const CS_CLOCK_VALID_CONTROL: u8 = 0x02;

/// `(class, subclass, protocol)` of the three interfaces.
pub const INTERFACES: [(u8, u8, u8); 3] = [
    (CLASS_AUDIO, SUBCLASS_CONTROL, IP_VERSION_02_00),
    (CLASS_AUDIO, SUBCLASS_STREAMING, IP_VERSION_02_00),
    (CLASS_AUDIO, SUBCLASS_STREAMING, IP_VERSION_02_00),
];

/// Device class, subclass and protocol: "defined by an interface
/// association", which is how a UAC2 function announces itself.
pub const DEVICE_CLASS: (u8, u8, u8) = (0xEF, 0x02, 0x01);

pub fn device_descriptor() -> [u8; 18] {
    let [vendor_lo, vendor_hi] = crate::uac1::VENDOR_ID.to_le_bytes();
    let [product_lo, product_hi] = PRODUCT_ID.to_le_bytes();
    let [device_lo, device_hi] = crate::uac1::BCD_DEVICE.to_le_bytes();
    let (class, subclass, protocol) = DEVICE_CLASS;
    [
        18, 0x01, // device descriptor
        0x00, 0x02, // USB 2.0
        class, subclass, protocol,
        64, // control endpoint packet size
        vendor_lo, vendor_hi, product_lo, product_hi, device_lo, device_hi,
        crate::uac1::STRING_MANUFACTURER, crate::uac1::STRING_PRODUCT, crate::uac1::STRING_SERIAL,
        1, // one configuration
    ]
}

/// A high-speed device must answer for its device qualifier. This one has
/// no full-speed configuration (192 kHz does not fit full speed), so it
/// offers none.
pub fn device_qualifier() -> [u8; 10] {
    let (class, subclass, protocol) = DEVICE_CLASS;
    [10, 0x06, 0x00, 0x02, class, subclass, protocol, 64, 0, 0]
}

/// The complete configuration descriptor.
pub fn configuration_descriptor(spec: &CableSpec) -> Vec<u8> {
    let subslot = spec.quality.sample_bytes() as u8;
    let [packet_lo, packet_hi] = spec.max_packet().to_le_bytes();
    let channel_config = 0x0000_0003u32.to_le_bytes(); // front left, front right

    // Audio control: one clock, two independent paths.
    //   playback: USB stream (1) -> speaker terminal (2)
    //   capture:  line-in terminal (3) -> USB stream (4)
    let mut control = Vec::new();
    // Clock source: internal, fixed, synchronised to SOF; its frequency and
    // validity can be read, not set.
    control.extend_from_slice(&[8, CS_INTERFACE, 0x0A, CLOCK_ID, 0x05, 0x05, 0, 0]);
    let input_terminal = |id: u8, kind: u16| {
        let [lo, hi] = kind.to_le_bytes();
        let mut unit = vec![17, CS_INTERFACE, 0x02, id, lo, hi, 0, CLOCK_ID, CHANNELS as u8];
        unit.extend_from_slice(&channel_config);
        unit.extend_from_slice(&[0, 0, 0, 0]); // channel names, controls (2), name
        unit
    };
    let output_terminal = |id: u8, kind: u16, source: u8| {
        let [lo, hi] = kind.to_le_bytes();
        [12, CS_INTERFACE, 0x03, id, lo, hi, 0, source, CLOCK_ID, 0, 0, 0]
    };
    control.extend_from_slice(&input_terminal(TERMINAL_USB_IN, 0x0101)); // USB streaming
    control.extend_from_slice(&output_terminal(TERMINAL_SPEAKER, 0x0301, TERMINAL_USB_IN)); // speaker
    // A line input, not a microphone: Windows runs voice processing on
    // anything that calls itself a microphone (see `uac1`).
    control.extend_from_slice(&input_terminal(TERMINAL_LINE, 0x0603)); // line connector
    control.extend_from_slice(&output_terminal(TERMINAL_USB_OUT, 0x0101, TERMINAL_LINE)); // USB streaming
    let control_total = (9 + control.len()) as u16;
    let [control_lo, control_hi] = control_total.to_le_bytes();

    let mut body = Vec::new();
    // Interface association: interfaces 0..3 form one audio function.
    body.extend_from_slice(&[8, 0x0B, IF_CONTROL, 3, CLASS_AUDIO, 0x00, IP_VERSION_02_00, 0]);
    body.extend_from_slice(&[9, 0x04, IF_CONTROL, 0, 0, CLASS_AUDIO, SUBCLASS_CONTROL, IP_VERSION_02_00, 0]);
    // Header: ADC 2.0, category "I/O box", no latency control.
    body.extend_from_slice(&[9, CS_INTERFACE, 0x01, 0x00, 0x02, 0x08, control_lo, control_hi, 0]);
    body.extend_from_slice(&control);

    // A streaming interface: alternate 0 carries nothing (idle), alternate 1
    // carries the stream. Windows selects 1 only while audio is flowing.
    let mut streaming = |interface: u8, terminal: u8, endpoint_address: u8, sync: u8| {
        body.extend_from_slice(&[9, 0x04, interface, 0, 0, CLASS_AUDIO, SUBCLASS_STREAMING, IP_VERSION_02_00, 0]);
        body.extend_from_slice(&[9, 0x04, interface, 1, 1, CLASS_AUDIO, SUBCLASS_STREAMING, IP_VERSION_02_00, 0]);
        // General: linked terminal, no controls, format type I, PCM, stereo.
        body.extend_from_slice(&[16, CS_INTERFACE, 0x01, terminal, 0, 0x01, 0x01, 0, 0, 0, CHANNELS as u8]);
        body.extend_from_slice(&channel_config);
        body.push(0);
        // Format type I: subslot size and bits used.
        body.extend_from_slice(&[6, CS_INTERFACE, 0x02, 0x01, subslot, subslot * 8]);
        // Isochronous data endpoint, one packet every microframe.
        body.extend_from_slice(&[7, 0x05, endpoint_address, 0x01 | sync, packet_lo, packet_hi, 1]);
        // No pitch or over/underrun controls, no lock delay.
        body.extend_from_slice(&[8, CS_ENDPOINT, 0x01, 0, 0, 0, 0, 0]);
    };
    const ASYNCHRONOUS: u8 = 0x04;
    const ADAPTIVE: u8 = 0x08;
    streaming(IF_PLAYBACK, TERMINAL_USB_IN, EP_PLAYBACK, ADAPTIVE);
    streaming(IF_CAPTURE, TERMINAL_USB_OUT, 0x80 | EP_CAPTURE, ASYNCHRONOUS);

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

/// Answer a class request addressed to the audio control interface.
/// `request_type` is 0xA1 (get) or 0x21 (set); `value` and `index` as in the
/// setup packet; `data` is what a set request carries. `None` stalls.
///
/// Only the clock source has controls; terminals declare none.
pub fn class_request(spec: &CableSpec, request_type: u8, request: u8, value: u16, index: u16, data: &[u8]) -> Option<Vec<u8>> {
    let (entity, interface) = ((index >> 8) as u8, index as u8);
    let (selector, channel) = ((value >> 8) as u8, value as u8);
    if interface != IF_CONTROL || entity != CLOCK_ID || channel != 0 {
        return None;
    }
    let rate = spec.quality.rate();
    match (request_type, request, selector) {
        // Layout 3 (32-bit) current value, and its range: one subrange that
        // is the single rate.
        (0xA1, REQUEST_CUR, CS_SAM_FREQ_CONTROL) => Some(rate.to_le_bytes().to_vec()),
        (0xA1, REQUEST_RANGE, CS_SAM_FREQ_CONTROL) => {
            let mut range = 1u16.to_le_bytes().to_vec();
            for part in [rate, rate, 0] {
                range.extend_from_slice(&part.to_le_bytes());
            }
            Some(range)
        }
        // Layout 1 (boolean): the clock is always valid.
        (0xA1, REQUEST_CUR, CS_CLOCK_VALID_CONTROL) => Some(vec![1]),
        // The frequency is fixed, but a host that sets it to what it already
        // is has done nothing wrong.
        (0x21, REQUEST_CUR, CS_SAM_FREQ_CONTROL) if data.get(..4) == Some(&rate.to_le_bytes()[..]) => Some(Vec::new()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uac1::Quality;

    fn spec() -> CableSpec {
        CableSpec { id: 0x2A, name: "LineMix Cable 1".into(), quality: Quality::Ultra, prompt: false }
    }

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
        let spec = spec();
        let descriptor = configuration_descriptor(&spec);
        assert_eq!(descriptor, configuration_descriptor(&CableSpec { prompt: true, ..spec.clone() }));
        let total = u16::from_le_bytes([descriptor[2], descriptor[3]]) as usize;
        assert_eq!(total, descriptor.len());
        let parts = walk(&descriptor);

        // The association comes first and covers the three interfaces.
        assert_eq!(parts[1][1], 0x0B);
        assert_eq!((parts[1][2], parts[1][3]), (0, 3));
        let interfaces: Vec<(u8, u8, u8, u8)> =
            parts.iter().filter(|p| p[1] == 0x04).map(|p| (p[2], p[3], p[4], p[7])).collect();
        assert_eq!(interfaces, [(0, 0, 0, 0x20), (1, 0, 0, 0x20), (1, 1, 1, 0x20), (2, 0, 0, 0x20), (2, 1, 1, 0x20)]);

        // The control header covers itself and the clock and terminals that
        // follow it, up to the first streaming interface.
        let header_at = parts.iter().position(|p| p[1] == CS_INTERFACE && p[2] == 0x01).unwrap();
        let claimed = u16::from_le_bytes([parts[header_at][6], parts[header_at][7]]) as usize;
        let units: usize = parts[header_at..].iter().take_while(|p| p[1] == CS_INTERFACE).map(|p| p.len()).sum();
        assert_eq!(claimed, units);
        assert_eq!(claimed, 9 + 8 + 2 * 17 + 2 * 12);

        // Every terminal uses the one clock.
        for part in parts.iter().filter(|p| p[1] == CS_INTERFACE) {
            match (part[2], part.len()) {
                (0x02, 17) => assert_eq!(part[7], CLOCK_ID),
                (0x03, 12) => assert_eq!(part[8], CLOCK_ID),
                _ => {}
            }
        }

        // Isochronous endpoints every microframe, big enough for one (and
        // one sample frame of slack) and within a high-speed packet.
        let endpoints: Vec<&&[u8]> = parts.iter().filter(|p| p[1] == 0x05).collect();
        assert_eq!(endpoints.iter().map(|p| (p[2], p[3])).collect::<Vec<_>>(), [(0x01, 0x09), (0x82, 0x05)]);
        for endpoint in endpoints {
            assert_eq!(endpoint.len(), 7);
            assert_eq!(endpoint[6], 1, "bInterval");
            let size = u16::from_le_bytes([endpoint[4], endpoint[5]]) as usize;
            let per_microframe = (spec.quality.rate() / 8000) as usize * spec.frame_bytes();
            assert_eq!(size, per_microframe + spec.frame_bytes());
            assert!(size <= 1024 && size & 0x1800 == 0, "one transaction per microframe");
        }
        // Each data endpoint is followed by its class-specific descriptor.
        assert_eq!(parts.iter().filter(|p| p[1] == CS_ENDPOINT && p.len() == 8).count(), 2);
    }

    #[test]
    fn the_clock_reports_its_one_rate() {
        let spec = spec();
        let index = (CLOCK_ID as u16) << 8;
        let get = |request, selector: u8| class_request(&spec, 0xA1, request, (selector as u16) << 8, index, &[]);
        assert_eq!(get(REQUEST_CUR, CS_SAM_FREQ_CONTROL).unwrap(), 192_000u32.to_le_bytes());
        let range = get(REQUEST_RANGE, CS_SAM_FREQ_CONTROL).unwrap();
        assert_eq!(range.len(), 2 + 12);
        assert_eq!(range[..2], [1, 0]);
        assert_eq!(range[2..6], 192_000u32.to_le_bytes());
        assert_eq!(range[6..10], 192_000u32.to_le_bytes());
        assert_eq!(get(REQUEST_CUR, CS_CLOCK_VALID_CONTROL).unwrap(), [1]);
        // Anything else, or anything else addressed, is refused.
        assert!(class_request(&spec, 0xA1, REQUEST_CUR, 0x0100, 1 << 8, &[]).is_none());
        assert!(class_request(&spec, 0x21, REQUEST_CUR, 0x0100, index, &48_000u32.to_le_bytes()).is_none());
        assert!(class_request(&spec, 0x21, REQUEST_CUR, 0x0100, index, &192_000u32.to_le_bytes()).is_some());
    }
}
