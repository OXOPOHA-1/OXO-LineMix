//! The USB/IP wire protocol (version 1.1.1), server side.
//!
//! Reference: <https://www.kernel.org/doc/html/latest/usb/usbip_protocol.html>.
//! Everything on the wire is big-endian except the 8 setup bytes and the
//! transfer data, which are passed through untouched.

use std::io::{self, Read};

pub const VERSION: u16 = 0x0111;
pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;

pub const CMD_SUBMIT: u32 = 1;
pub const CMD_UNLINK: u32 = 2;
pub const RET_SUBMIT: u32 = 3;
pub const RET_UNLINK: u32 = 4;

pub const DIR_OUT: u32 = 0;
pub const DIR_IN: u32 = 1;

/// Speeds as numbered by Linux (`enum usb_device_speed`).
pub const SPEED_FULL: u32 = 2;
pub const SPEED_HIGH: u32 = 3;

/// Linux errno values carried in status fields.
pub const EPIPE: i32 = 32;
pub const ECONNRESET: i32 = 104;

/// Largest transfer buffer we are willing to allocate for one request.
const MAX_TRANSFER: usize = 1 << 20;
/// Largest number of isochronous packets in one request.
const MAX_PACKETS: usize = 1024;

/// What a device says about itself during listing and import.
#[derive(Clone, Debug)]
pub struct DeviceSummary {
    pub path: String,
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: u32,
    pub vendor: u16,
    pub product: u16,
    pub bcd_device: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub configuration_value: u8,
    pub num_configurations: u8,
    /// `(class, subclass, protocol)` of every interface.
    pub interfaces: Vec<(u8, u8, u8)>,
}

fn put_padded(out: &mut Vec<u8>, text: &str, size: usize) {
    let bytes = text.as_bytes();
    let take = bytes.len().min(size - 1);
    out.extend_from_slice(&bytes[..take]);
    out.resize(out.len() + size - take, 0);
}

impl DeviceSummary {
    /// The 312-byte device record shared by the list and import replies.
    fn encode(&self, out: &mut Vec<u8>) {
        put_padded(out, &self.path, 256);
        put_padded(out, &self.busid, 32);
        out.extend_from_slice(&self.busnum.to_be_bytes());
        out.extend_from_slice(&self.devnum.to_be_bytes());
        out.extend_from_slice(&self.speed.to_be_bytes());
        out.extend_from_slice(&self.vendor.to_be_bytes());
        out.extend_from_slice(&self.product.to_be_bytes());
        out.extend_from_slice(&self.bcd_device.to_be_bytes());
        out.extend_from_slice(&[
            self.class,
            self.subclass,
            self.protocol,
            self.configuration_value,
            self.num_configurations,
            self.interfaces.len() as u8,
        ]);
    }
}

/// Reply to `OP_REQ_DEVLIST`.
pub fn devlist_reply(devices: &[DeviceSummary]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&VERSION.to_be_bytes());
    out.extend_from_slice(&OP_REP_DEVLIST.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&(devices.len() as u32).to_be_bytes());
    for device in devices {
        device.encode(&mut out);
        for &(class, subclass, protocol) in &device.interfaces {
            out.extend_from_slice(&[class, subclass, protocol, 0]);
        }
    }
    out
}

/// Reply to `OP_REQ_IMPORT`; `None` reports that the bus id is unknown.
pub fn import_reply(device: Option<&DeviceSummary>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&VERSION.to_be_bytes());
    out.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
    out.extend_from_slice(&u32::from(device.is_none()).to_be_bytes());
    if let Some(device) = device {
        device.encode(&mut out);
    }
    out
}

/// One isochronous packet inside a transfer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IsoPacket {
    pub offset: u32,
    pub length: u32,
    pub actual_length: u32,
    pub status: i32,
}

/// A request from the host.
#[derive(Debug)]
pub enum Command {
    Submit(Submit),
    Unlink { seqnum: u32, devid: u32, target: u32 },
}

#[derive(Debug)]
pub struct Submit {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: u32,
    pub endpoint: u32,
    pub buffer_length: usize,
    pub start_frame: i32,
    pub setup: [u8; 8],
    /// Data sent by the host (OUT transfers only).
    pub data: Vec<u8>,
    /// Empty for control, bulk and interrupt transfers.
    pub packets: Vec<IsoPacket>,
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Read the next request of the transfer phase.
pub fn read_command(stream: &mut impl Read) -> io::Result<Command> {
    let mut header = [0u8; 48];
    stream.read_exact(&mut header)?;
    let command = be32(&header, 0);
    let seqnum = be32(&header, 4);
    let devid = be32(&header, 8);
    let direction = be32(&header, 12);
    let endpoint = be32(&header, 16);

    match command {
        CMD_UNLINK => Ok(Command::Unlink { seqnum, devid, target: be32(&header, 20) }),
        CMD_SUBMIT => {
            let buffer_length = be32(&header, 24) as usize;
            let start_frame = be32(&header, 28) as i32;
            // Non-isochronous transfers carry 0 or -1 here.
            let packet_count = match be32(&header, 32) {
                u32::MAX => 0,
                count => count as usize,
            };
            if buffer_length > MAX_TRANSFER || packet_count > MAX_PACKETS {
                return Err(invalid("oversized transfer"));
            }
            let mut setup = [0u8; 8];
            setup.copy_from_slice(&header[40..48]);

            let mut data = Vec::new();
            if direction == DIR_OUT && buffer_length > 0 {
                data.resize(buffer_length, 0);
                stream.read_exact(&mut data)?;
            }
            let mut packets = Vec::with_capacity(packet_count);
            let mut raw = [0u8; 16];
            for _ in 0..packet_count {
                stream.read_exact(&mut raw)?;
                packets.push(IsoPacket {
                    offset: be32(&raw, 0),
                    length: be32(&raw, 4),
                    actual_length: be32(&raw, 8),
                    status: be32(&raw, 12) as i32,
                });
            }
            Ok(Command::Submit(Submit {
                seqnum,
                devid,
                direction,
                endpoint,
                buffer_length,
                start_frame,
                setup,
                data,
                packets,
            }))
        }
        _ => Err(invalid("unknown command")),
    }
}

/// Build a `RET_SUBMIT`.
///
/// `data` is what the device sends back (IN transfers; for isochronous IN the
/// packets' data back to back, without gaps). `status` is 0 or a negated errno.
#[allow(clippy::too_many_arguments)]
pub fn submit_reply(
    seqnum: u32,
    devid: u32,
    direction: u32,
    endpoint: u32,
    status: i32,
    actual_length: usize,
    start_frame: i32,
    data: &[u8],
    packets: &[IsoPacket],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(48 + data.len() + packets.len() * 16);
    for word in [RET_SUBMIT, seqnum, devid, direction, endpoint] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    out.extend_from_slice(&status.to_be_bytes());
    out.extend_from_slice(&(actual_length as u32).to_be_bytes());
    out.extend_from_slice(&start_frame.to_be_bytes());
    let packet_count = if packets.is_empty() { 0u32 } else { packets.len() as u32 };
    out.extend_from_slice(&packet_count.to_be_bytes());
    let errors = packets.iter().filter(|p| p.status != 0).count() as u32;
    out.extend_from_slice(&errors.to_be_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(data);
    for packet in packets {
        out.extend_from_slice(&packet.offset.to_be_bytes());
        out.extend_from_slice(&packet.length.to_be_bytes());
        out.extend_from_slice(&packet.actual_length.to_be_bytes());
        out.extend_from_slice(&packet.status.to_be_bytes());
    }
    out
}

/// Build a `RET_UNLINK`. `status` is `-ECONNRESET` when the transfer was
/// still pending and has been cancelled, 0 when it had already completed.
pub fn unlink_reply(seqnum: u32, devid: u32, status: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(48);
    for word in [RET_UNLINK, seqnum, devid, 0, 0] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    out.extend_from_slice(&status.to_be_bytes());
    out.extend_from_slice(&[0u8; 24]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> DeviceSummary {
        DeviceSummary {
            path: "/linemix/cable/1".into(),
            busid: "1-1".into(),
            busnum: 1,
            devnum: 1,
            speed: SPEED_FULL,
            vendor: 0x1209,
            product: 0x0001,
            bcd_device: 0x0100,
            class: 0,
            subclass: 0,
            protocol: 0,
            configuration_value: 1,
            num_configurations: 1,
            interfaces: vec![(1, 1, 0), (1, 2, 0), (1, 2, 0)],
        }
    }

    #[test]
    fn reply_sizes_match_the_protocol() {
        assert_eq!(import_reply(Some(&summary())).len(), 8 + 312);
        assert_eq!(import_reply(None).len(), 8);
        assert_eq!(devlist_reply(&[summary()]).len(), 12 + 312 + 3 * 4);
        assert_eq!(unlink_reply(1, 2, -ECONNRESET).len(), 48);
    }

    #[test]
    fn parses_an_isochronous_out_submit() {
        let mut wire = Vec::new();
        for word in [CMD_SUBMIT, 7, 0x0001_0001, DIR_OUT, 1, 0, 8, 0, 2, 1] {
            wire.extend_from_slice(&word.to_be_bytes());
        }
        wire.extend_from_slice(&[0u8; 8]);
        wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        for (offset, length) in [(0u32, 4u32), (4, 4)] {
            wire.extend_from_slice(&offset.to_be_bytes());
            wire.extend_from_slice(&length.to_be_bytes());
            wire.extend_from_slice(&[0u8; 8]);
        }
        let Command::Submit(submit) = read_command(&mut wire.as_slice()).unwrap() else { panic!("not a submit") };
        assert_eq!(submit.seqnum, 7);
        assert_eq!(submit.endpoint, 1);
        assert_eq!(submit.data, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(submit.packets.len(), 2);
        assert_eq!(submit.packets[1].offset, 4);
    }

    #[test]
    fn rejects_absurd_sizes() {
        let mut wire = Vec::new();
        for word in [CMD_SUBMIT, 1, 1, DIR_OUT, 1, 0, u32::MAX / 2, 0, 0, 0] {
            wire.extend_from_slice(&word.to_be_bytes());
        }
        wire.extend_from_slice(&[0u8; 8]);
        assert!(read_command(&mut wire.as_slice()).is_err());
    }
}
