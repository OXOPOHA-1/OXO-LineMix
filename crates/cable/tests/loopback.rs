//! Plays the part of the USB/IP host controller against a real `CableHost`:
//! imports a cable, enumerates it, and streams audio through it.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use linemix_cable::usbip::{self, IsoPacket};
use linemix_cable::{CableHost, CableSpec, Quality};

struct Host {
    stream: TcpStream,
    seqnum: u32,
}

struct Reply {
    seqnum: u32,
    status: i32,
    start_frame: i32,
    data: Vec<u8>,
    packets: Vec<IsoPacket>,
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

impl Host {
    fn import(port: u16, busid: &str) -> Option<Self> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut request = Vec::new();
        request.extend_from_slice(&usbip::VERSION.to_be_bytes());
        request.extend_from_slice(&usbip::OP_REQ_IMPORT.to_be_bytes());
        request.extend_from_slice(&0u32.to_be_bytes());
        let mut name = [0u8; 32];
        name[..busid.len()].copy_from_slice(busid.as_bytes());
        request.extend_from_slice(&name);
        stream.write_all(&request).unwrap();

        let mut header = [0u8; 8];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(u16::from_be_bytes([header[2], header[3]]), usbip::OP_REP_IMPORT);
        if be32(&header, 4) != 0 {
            return None;
        }
        let mut device = [0u8; 312];
        stream.read_exact(&mut device).unwrap();
        assert_eq!(u16::from_be_bytes([device[300], device[301]]), 0x1209, "vendor id");
        Some(Self { stream, seqnum: 0 })
    }

    fn submit(&mut self, direction: u32, endpoint: u32, length: usize, setup: [u8; 8], data: &[u8], packets: &[IsoPacket]) -> u32 {
        self.seqnum += 1;
        let mut wire = Vec::new();
        let count = if packets.is_empty() { u32::MAX } else { packets.len() as u32 };
        for word in [usbip::CMD_SUBMIT, self.seqnum, 0x0001_0001, direction, endpoint, 0, length as u32, 0, count, 0] {
            wire.extend_from_slice(&word.to_be_bytes());
        }
        wire.extend_from_slice(&setup);
        wire.extend_from_slice(data);
        for packet in packets {
            wire.extend_from_slice(&packet.offset.to_be_bytes());
            wire.extend_from_slice(&packet.length.to_be_bytes());
            wire.extend_from_slice(&[0u8; 8]);
        }
        self.stream.write_all(&wire).unwrap();
        self.seqnum
    }

    /// Read one `RET_SUBMIT`. `is_in` says whether the transfer it answers
    /// was an IN transfer, which a real host knows from its own bookkeeping.
    fn reply(&mut self, is_in: bool) -> Reply {
        let mut header = [0u8; 48];
        self.stream.read_exact(&mut header).unwrap();
        assert_eq!(be32(&header, 0), usbip::RET_SUBMIT);
        let actual = be32(&header, 24) as usize;
        let packet_count = be32(&header, 32) as usize;
        let mut data = vec![0u8; if is_in { actual } else { 0 }];
        self.stream.read_exact(&mut data).unwrap();
        let mut packets = Vec::new();
        for _ in 0..packet_count {
            let mut raw = [0u8; 16];
            self.stream.read_exact(&mut raw).unwrap();
            packets.push(IsoPacket {
                offset: be32(&raw, 0),
                length: be32(&raw, 4),
                actual_length: be32(&raw, 8),
                status: be32(&raw, 12) as i32,
            });
        }
        Reply { seqnum: be32(&header, 4), status: be32(&header, 20) as i32, start_frame: be32(&header, 28) as i32, data, packets }
    }

    /// Withdraw a transfer. Gives what the cable says to that: an error if
    /// the transfer was still waiting, 0 if it had been answered.
    fn unlink(&mut self, target: u32) -> i32 {
        self.seqnum += 1;
        let mut wire = Vec::new();
        for word in [usbip::CMD_UNLINK, self.seqnum, 0x0001_0001, 0, 0, target] {
            wire.extend_from_slice(&word.to_be_bytes());
        }
        wire.extend_from_slice(&[0u8; 24]);
        self.stream.write_all(&wire).unwrap();
        let mut header = [0u8; 48];
        self.stream.read_exact(&mut header).unwrap();
        assert_eq!((be32(&header, 0), be32(&header, 4)), (usbip::RET_UNLINK, self.seqnum));
        be32(&header, 20) as i32
    }

    fn control_in(&mut self, setup: [u8; 8]) -> Reply {
        let length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        self.submit(usbip::DIR_IN, 0, length, setup, &[], &[]);
        self.reply(true)
    }

    fn control_out(&mut self, setup: [u8; 8]) -> Reply {
        self.submit(usbip::DIR_OUT, 0, 0, setup, &[], &[]);
        self.reply(false)
    }
}

fn spec(id: u32, quality: Quality) -> CableSpec {
    CableSpec { id, name: format!("Test Cable {id}"), quality, prompt: false }
}

#[test]
fn enumerates_like_a_usb_sound_card() {
    let host = CableHost::start(0).unwrap();
    let busid = host.add(spec(7, Quality::High));
    let mut usb = Host::import(host.port(), &busid).expect("import");
    assert!(host.list()[0].attached);

    let device = usb.control_in([0x80, 6, 0, 1, 0, 0, 18, 0]);
    assert_eq!(device.status, 0);
    assert_eq!(device.data.len(), 18);

    // Hosts first ask for the 9-byte header to learn the full length.
    let head = usb.control_in([0x80, 6, 0, 2, 0, 0, 9, 0]);
    assert_eq!(head.data.len(), 9);
    let total = u16::from_le_bytes([head.data[2], head.data[3]]);
    let [lo, hi] = total.to_le_bytes();
    let full = usb.control_in([0x80, 6, 0, 2, 0, 0, lo, hi]);
    assert_eq!(full.data.len(), total as usize);

    let product = usb.control_in([0x80, 6, 2, 3, 9, 4, 255, 0]);
    let name: Vec<u16> = product.data[2..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(String::from_utf16(&name).unwrap(), "Test Cable 7");

    // Things a full-speed UAC1 device does not have are refused, not ignored.
    assert_ne!(usb.control_in([0x80, 6, 0, 6, 0, 0, 10, 0]).status, 0, "device qualifier");
    assert_ne!(usb.control_in([0xA1, 0x81, 0, 1, 0, 2, 2, 0]).status, 0, "class request");

    assert_eq!(usb.control_out([0x00, 9, 1, 0, 0, 0, 0, 0]).status, 0, "set configuration");
    assert_eq!(usb.control_out([0x01, 11, 1, 0, 1, 0, 0, 0]).status, 0, "set interface");
    assert_eq!(usb.control_in([0x81, 10, 0, 0, 1, 0, 1, 0]).data, [1]);

    // The same cable cannot be plugged in twice.
    assert!(Host::import(host.port(), &busid).is_none());
    drop(usb);

    // Unplugging frees it again.
    let deadline = Instant::now() + Duration::from_secs(2);
    while host.list()[0].attached && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!host.list()[0].attached);
}

/// How to run audio through a cable.
struct Run {
    quality: Quality,
    insert: Option<linemix_cable::InsertFactory>,
    prompt: bool,
    /// Send the playback transfer with this number one transfer late.
    late: Option<usize>,
    tap: Option<std::sync::Arc<dyn linemix_cable::Tap>>,
}

impl Run {
    fn new(quality: Quality) -> Self {
        Self { quality, insert: None, prompt: false, late: None, tap: None }
    }
}

/// What came out.
struct Outcome {
    played: Vec<i32>,
    /// What was recorded, from the first sound on.
    heard: Vec<i32>,
    /// Gaps the cable counted.
    gaps: u32,
    /// Samples per millisecond.
    per_ms: usize,
}

impl Outcome {
    /// Where in what was played the first sample heard comes from.
    fn offset(&self) -> usize {
        self.played.iter().position(|sample| *sample == self.heard[0]).expect("heard something never played")
    }

    /// Everything heard is what was played, without a bit changed.
    fn assert_bit_exact(&self, what: &str) {
        let offset = self.offset();
        let played = &self.played[offset..];
        let length = self.heard.len().min(played.len());
        assert_eq!(self.heard[..length], played[..length], "audio was altered in the {what} cable");
    }
}

/// Windows' own audio driver, whose part is played here, answers a cable at
/// once however busy the computer is. So must this thread: left waiting for
/// its turn behind a compiler, it sends a transfer late and the cable is
/// blamed for it. (Not given back: the thread ends with its test.)
fn answer_at_once() {
    use windows::Win32::System::Threading::{AVRT_PRIORITY_CRITICAL, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority};
    let mut task = 0;
    unsafe {
        if let Ok(handle) = AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut task) {
            let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL);
        }
    }
}

/// Runs in real time are played by threads that have to get their turn, and
/// now and then a computer taken up by something else stands still for longer
/// than the transfers in flight last. What such a run shows says nothing of
/// the cable: it is done again. The runs are such that a fault of the cable's
/// own shows in every one.
fn in_real_time(run: impl Fn() -> Result<(), String>) {
    const TRIES: usize = 10;
    let mut spoilt = Vec::new();
    while spoilt.len() < TRIES {
        match run() {
            Ok(()) => return,
            Err(why) => spoilt.push(why),
        }
    }
    panic!("out of step every time:\n{}", spoilt.join("\n"));
}

/// What the computer standing still can undo, for `in_real_time`. (What it
/// cannot is asserted.)
fn on_time(holds: bool, otherwise: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(otherwise()) }
}

/// Play a counting signal into a cable and record what comes out the other
/// end. An error if the two did not keep in step.
fn pass_through(run: Run) -> Result<Outcome, String> {
    const MS: usize = 10; // 10 ms per transfer, as Windows does
    const TRANSFERS: usize = 30;
    // One at a time: this plays the host in real time, and several runs
    // competing for the processor make it send transfers late for real.
    // Prompt mode, having less reserve, would then show gaps that are the
    // test's doing rather than the cable's.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    answer_at_once();
    let Run { quality, insert, prompt, late, tap } = run;
    let sample_bytes = quality.sample_bytes();
    // A packet per frame at full speed, per microframe at high speed.
    let packets_per_ms = quality.packets_per_ms() as usize;
    let packets = MS * packets_per_ms;
    let per_ms = quality.rate() as usize / 1000 * 2 * sample_bytes;
    let per_packet = per_ms / packets_per_ms;
    let max_packet = per_packet + 2 * sample_bytes;

    let host = CableHost::start(0).unwrap();
    let busid = host.add(CableSpec { prompt, ..spec(1, quality) });
    host.set_insert(1, insert);
    host.set_tap(1, tap);
    let mut usb = Host::import(host.port(), &busid).expect("import");
    usb.control_out([0x00, 9, 1, 0, 0, 0, 0, 0]);
    usb.control_out([0x01, 11, 1, 0, 1, 0, 0, 0]);
    usb.control_out([0x01, 11, 1, 0, 2, 0, 0, 0]);

    // A recognisable signal: a counter as wide as a sample that never
    // repeats in the test.
    let mut counter = 1u32;
    let mut played: Vec<u8> = Vec::new();
    let mut recorded: Vec<u8> = Vec::new();
    // Where the transfers were put: those of playback, those of recording.
    let mut frames_seen: [Vec<i32>; 2] = Default::default();

    let out_packets: Vec<IsoPacket> = (0..packets)
        .map(|i| IsoPacket { offset: (i * per_packet) as u32, length: per_packet as u32, ..Default::default() })
        .collect();
    let in_packets: Vec<IsoPacket> = (0..packets)
        .map(|i| IsoPacket { offset: (i * max_packet) as u32, length: max_packet as u32, ..Default::default() })
        .collect();
    // Transfers kept in flight per endpoint. Windows keeps two; prompt mode
    // is tested with three so that what is tested is its logic, not how
    // promptly this test's own thread gets the processor (with two, a
    // stall of 10 ms in this process is a real late transfer).
    let in_flight = if prompt { 3 } else { 2 };
    // Transfers made so far, recording replies received, the IN ones among
    // the seqnums, and playback transfers not yet sent (held back while
    // the late one is late; Windows sends them in order).
    let (mut made, mut answered) = (0usize, 0usize);
    let mut in_seqnums = std::collections::HashSet::new();
    let mut pending: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    // The late transfer goes when the recording transfer just before it
    // has been answered: after the cable needed its audio.
    let holding = |answered: usize| late.is_some_and(|late| answered < late);
    let flush = |usb: &mut Host, pending: &mut std::collections::VecDeque<Vec<u8>>, sent_out: &mut usize, answered: usize| {
        while !pending.is_empty() && !(late == Some(*sent_out) && holding(answered)) {
            let audio = pending.pop_front().expect("checked");
            usb.submit(usbip::DIR_OUT, 1, audio.len(), [0; 8], &audio, &out_packets);
            *sent_out += 1;
        }
    };
    let mut sent_out = 0usize;
    let mut make = |played: &mut Vec<u8>, pending: &mut std::collections::VecDeque<Vec<u8>>| {
        let mut audio = Vec::with_capacity(MS * per_ms);
        for _ in 0..MS * per_ms / sample_bytes {
            audio.extend_from_slice(&counter.to_le_bytes()[..sample_bytes]);
            counter = (counter + 1) & ((1 << (8 * sample_bytes - 1)) - 1);
        }
        played.extend_from_slice(&audio);
        pending.push_back(audio);
    };

    let started = Instant::now();
    for _ in 0..in_flight {
        make(&mut played, &mut pending);
        flush(&mut usb, &mut pending, &mut sent_out, answered);
        in_seqnums.insert(usb.submit(usbip::DIR_IN, 2, packets * max_packet, [0; 8], &[], &in_packets));
        made += 1;
    }
    let mut finished = 0;
    while finished < TRANSFERS * 2 {
        // Peek at the seqnum to know the direction, as a real host knows
        // from its own bookkeeping.
        let mut header = [0u8; 8];
        usb.stream.peek(&mut header).unwrap();
        let seqnum = be32(&header, 4);
        let is_in = in_seqnums.contains(&seqnum);
        let reply = usb.reply(is_in);
        assert_eq!(reply.status, 0);
        assert_eq!(reply.seqnum, seqnum);
        assert_eq!(reply.packets.len(), packets);
        finished += 1;
        frames_seen[usize::from(is_in)].push(reply.start_frame);
        if is_in {
            // Exactly the sample rate: the same amount in every packet.
            assert!(reply.packets.iter().all(|p| p.actual_length as usize == per_packet && p.status == 0));
            assert_eq!(reply.data.len(), MS * per_ms);
            recorded.extend_from_slice(&reply.data);
            answered += 1;
            flush(&mut usb, &mut pending, &mut sent_out, answered);
            if made < TRANSFERS {
                make(&mut played, &mut pending);
                flush(&mut usb, &mut pending, &mut sent_out, answered);
                in_seqnums.insert(usb.submit(usbip::DIR_IN, 2, packets * max_packet, [0; 8], &[], &in_packets));
                made += 1;
            }
        }
    }
    let elapsed = started.elapsed();
    let gaps = host.list()[0].gaps;

    // Real time: 30 transfers of 10 ms each take about 300 ms, not 0 and not 600.
    let expected = Duration::from_millis((TRANSFERS * MS) as u64);
    assert!(elapsed > expected.mul_f32(0.9), "took only {elapsed:?}");
    on_time(elapsed < expected.mul_f32(1.5), || format!("took {elapsed:?}"))?;

    // Consecutive transfers occupy consecutive frames (milliseconds, at
    // either speed), but where one was sent late on purpose.
    let [playback, recording] = &frames_seen;
    let in_step = |frames: &[i32]| frames.windows(2).all(|pair| pair[1] - pair[0] == MS as i32);
    on_time(in_step(recording), || format!("recording in frames {recording:?}"))?;
    on_time(in_step(playback) || late.is_some(), || format!("playback in frames {playback:?}"))?;
    on_time(gaps <= u32::from(late.is_some()), || format!("{gaps} gaps"))?;

    let samples = |bytes: &[u8]| -> Vec<i32> {
        let shift = 32 - 8 * sample_bytes as u32;
        bytes
            .chunks_exact(sample_bytes)
            .map(|b| {
                let mut word = [0u8; 4];
                word[4 - sample_bytes..].copy_from_slice(b);
                i32::from_le_bytes(word) >> shift
            })
            .collect()
    };
    let recorded = samples(&recorded);
    let first = recorded.iter().position(|s| *s != 0).expect("nothing but silence came out");
    let heard = recorded[first..].to_vec();
    let played = samples(&played);
    assert!(heard.len() > played.len() / 2, "too little audio came through");
    // Without added delay: at most a couple of frames of silence in front.
    let per_ms_samples = per_ms / sample_bytes;
    on_time(first <= 3 * per_ms_samples, || format!("{} ms of latency inside the cable", first / per_ms_samples))?;
    Ok(Outcome { played, heard, gaps, per_ms: per_ms_samples })
}

const QUALITIES: [Quality; 4] = [Quality::Standard, Quality::High, Quality::Studio, Quality::Ultra];

#[test]
fn audio_passes_through_bit_exact_and_in_real_time() {
    for quality in QUALITIES {
        in_real_time(|| {
            let outcome = pass_through(Run::new(quality))?;
            // Played and heard line up from the first sample.
            on_time(outcome.offset() == 0, || format!("{quality:?}: heard from sample {} on", outcome.offset()))?;
            outcome.assert_bit_exact(&format!("{quality:?}"));
            Ok(())
        });
    }
}

/// Prompt mode: the same audio, unchanged, about 8 ms sooner.
#[test]
fn prompt_mode_passes_through_bit_exact_and_sooner() {
    for quality in QUALITIES {
        in_real_time(|| {
            let outcome = pass_through(Run { prompt: true, ..Run::new(quality) })?;
            outcome.assert_bit_exact(&format!("prompt {quality:?}"));
            // The recording side starts with audio played 8 ms on (a moment
            // more if the two streams began a slot apart).
            let ahead = outcome.offset();
            on_time((8 * outcome.per_ms..=9 * outcome.per_ms).contains(&ahead), || format!("{quality:?}: {ahead} samples ahead"))
        });
    }
}

/// Prompt mode with a playback transfer sent late: silence where its audio
/// was needed and had not come, one gap counted, and afterwards the audio
/// carries on in step, 2 ms further behind (the cushion it now keeps), not
/// shifted by however late the transfer was.
#[test]
fn a_late_transfer_in_prompt_mode_costs_one_gap_and_nothing_after() {
    for quality in [Quality::Standard, Quality::Ultra] {
        in_real_time(|| {
            let outcome = pass_through(Run { prompt: true, late: Some(10), ..Run::new(quality) })?;
            assert_eq!(outcome.gaps, 1, "{quality:?}");
            let (heard, per_ms) = (&outcome.heard, outcome.per_ms);
            let offset = outcome.offset();

            // Up to the gap, everything as played.
            let gap = heard.iter().position(|s| *s == 0).expect("no gap");
            assert_eq!(heard[..gap], outcome.played[offset..offset + gap], "{quality:?}");
            // One stretch of silence: the 8 ms the late audio was needed for,
            // and the 2 ms of cushion (up to a frame more if the two streams
            // began in different frames).
            let resumed = gap + heard[gap..].iter().position(|s| *s != 0).expect("never resumed");
            on_time((10 * per_ms..=12 * per_ms).contains(&(resumed - gap)), || format!("{quality:?}: {} samples of silence", resumed - gap))?;
            // Then exactly in step to the end, the cushion behind where it was.
            let source = outcome.played.iter().position(|s| *s == heard[resumed]).unwrap();
            assert_eq!(source + 2 * per_ms, offset + resumed, "{quality:?}: out of step after the gap");
            let length = (heard.len() - resumed).min(outcome.played.len() - source);
            assert_eq!(heard[resumed..resumed + length], outcome.played[source..source + length], "{quality:?}");
            assert!(length > 10 * per_ms, "{quality:?}: too little after the gap");
            Ok(())
        });
    }
}

/// The 192 kHz cable is a high-speed UAC2 device: it says so when imported,
/// describes itself consistently, and answers the clock's class requests.
#[test]
fn the_ultra_cable_enumerates_as_a_high_speed_uac2_device() {
    let host = CableHost::start(0).unwrap();
    let busid = host.add(spec(3, Quality::Ultra));

    // The import reply carries speed, ids and device class.
    let mut stream = TcpStream::connect(("127.0.0.1", host.port())).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut request = Vec::new();
    request.extend_from_slice(&usbip::VERSION.to_be_bytes());
    request.extend_from_slice(&usbip::OP_REQ_IMPORT.to_be_bytes());
    request.extend_from_slice(&0u32.to_be_bytes());
    let mut name = [0u8; 32];
    name[..busid.len()].copy_from_slice(busid.as_bytes());
    request.extend_from_slice(&name);
    stream.write_all(&request).unwrap();
    let mut reply = [0u8; 8 + 312];
    stream.read_exact(&mut reply).unwrap();
    let device = &reply[8..];
    assert_eq!(be32(device, 296), usbip::SPEED_HIGH);
    assert_eq!(u16::from_be_bytes([device[302], device[303]]), linemix_cable::uac2::PRODUCT_ID);
    assert_ne!(linemix_cable::uac2::PRODUCT_ID, linemix_cable::uac1::PRODUCT_ID);
    assert_eq!(device[306..309], [0xEF, 0x02, 0x01]);
    let mut usb = Host { stream, seqnum: 0 };

    let descriptor = usb.control_in([0x80, 6, 0, 1, 0, 0, 18, 0]).data;
    assert_eq!(descriptor[4..7], [0xEF, 0x02, 0x01]);
    assert_eq!(u16::from_le_bytes([descriptor[10], descriptor[11]]), linemix_cable::uac2::PRODUCT_ID);
    let qualifier = usb.control_in([0x80, 6, 0, 6, 0, 0, 10, 0]);
    assert_eq!(qualifier.status, 0);
    assert_eq!(qualifier.data.len(), 10);

    // The configuration is a chain of descriptors that adds up.
    let head = usb.control_in([0x80, 6, 0, 2, 0, 0, 9, 0]).data;
    let [lo, hi] = [head[2], head[3]];
    let full = usb.control_in([0x80, 6, 0, 2, 0, 0, lo, hi]).data;
    assert_eq!(full.len(), u16::from_le_bytes([lo, hi]) as usize);
    let mut at = 0;
    while at < full.len() {
        assert!(full[at] >= 2 && at + full[at] as usize <= full.len(), "broken chain at {at}");
        // Data endpoints: every microframe, room for one microframe of audio.
        if full[at + 1] == 0x05 {
            let size = u16::from_le_bytes([full[at + 4], full[at + 5]]) as usize;
            assert_eq!(full[at + 6], 1);
            assert!((24 * 6..=1024).contains(&size), "packet size {size}");
        }
        at += full[at] as usize;
    }

    // Clock source 10 on interface 0: sample rate, its range, validity.
    let rate = usb.control_in([0xA1, 0x01, 0, 1, 0, 10, 4, 0]);
    assert_eq!((rate.status, rate.data.as_slice()), (0, &192_000u32.to_le_bytes()[..]));
    // Hosts read the number of subranges first, then the whole block.
    assert_eq!(usb.control_in([0xA1, 0x02, 0, 1, 0, 10, 2, 0]).data, [1, 0]);
    let range = usb.control_in([0xA1, 0x02, 0, 1, 0, 10, 14, 0]).data;
    assert_eq!(range[2..6], 192_000u32.to_le_bytes());
    assert_eq!(range[6..10], 192_000u32.to_le_bytes());
    assert_eq!(usb.control_in([0xA1, 0x01, 0, 2, 0, 10, 1, 0]).data, [1]);
    // A terminal has no controls.
    assert_ne!(usb.control_in([0xA1, 0x01, 0, 1, 0, 2, 4, 0]).status, 0);
}

/// A stand-in for an effect chain: a plain gain that can be switched off.
struct Gain {
    factor: f32,
    active: bool,
}

impl linemix_cable::Insert for Gain {
    fn is_active(&self) -> bool {
        self.active
    }

    fn process(&mut self, stereo: &mut [f32]) {
        for sample in stereo {
            *sample *= self.factor;
        }
    }
}

#[test]
fn an_insert_processes_what_passes_and_an_idle_one_changes_nothing() {
    use std::sync::Arc;
    // In prompt mode the insert runs as playback arrives rather than in
    // step with the clock; it must work the same either way.
    for prompt in [false, true] {
        // Idle: the audio is not even converted, let alone changed.
        let idle: linemix_cable::InsertFactory = Arc::new(|_rate| Box::new(Gain { factor: 0.0, active: false }));
        in_real_time(|| {
            pass_through(Run { insert: Some(idle.clone()), prompt, ..Run::new(Quality::Standard) })?.assert_bit_exact("idle insert");
            Ok(())
        });

        // Active but doing nothing: the trip to floats and back loses no
        // bit, at 16 bits and at 24 bits and 192 kHz alike.
        for (quality, expected_rate) in [(Quality::Standard, 48_000), (Quality::Ultra, 192_000)] {
            let unity: linemix_cable::InsertFactory = Arc::new(move |rate| {
                assert_eq!(rate, expected_rate);
                Box::new(Gain { factor: 1.0, active: true })
            });
            in_real_time(|| {
                pass_through(Run { insert: Some(unity.clone()), prompt, ..Run::new(quality) })?.assert_bit_exact("unity insert");
                Ok(())
            });
        }

        // Active and halving: every sample comes out at half its value.
        for quality in [Quality::Standard, Quality::Ultra] {
            let half: linemix_cable::InsertFactory = Arc::new(|_rate| Box::new(Gain { factor: 0.5, active: true }));
            in_real_time(|| {
                let Outcome { played, heard, .. } = pass_through(Run { insert: Some(half.clone()), prompt, ..Run::new(quality) })?;
                // Small values halve to equal neighbours by rounding; line the
                // two up on a run of samples rather than on one.
                let offset = (0..played.len() - 8)
                    .find(|&at| (0..8).all(|k| (played[at + k] as f32 * 0.5).round() as i32 == heard[k]))
                    .expect("no match");
                for (out, input) in heard.iter().zip(&played[offset..]) {
                    assert!((out - (*input as f32 * 0.5).round() as i32).abs() <= 1, "{input} came out as {out}");
                }
                Ok(())
            });
        }
    }
}

/// An effect whose work comes all at once, as a neural network's does:
/// nothing for a while, then what that while's sound asks for.
struct Bursts {
    frames: usize,
    every: usize,
    work: Duration,
}

impl linemix_cable::Insert for Bursts {
    fn is_active(&self) -> bool {
        true
    }

    fn process(&mut self, stereo: &mut [f32]) {
        self.frames += stereo.len() / 2;
        while self.frames >= self.every {
            self.frames -= self.every;
            let from = Instant::now();
            while from.elapsed() < self.work {
                std::hint::spin_loop();
            }
        }
    }
}

#[test]
fn an_insert_that_works_in_bursts_does_not_put_the_cable_out_of_step() {
    // Five milliseconds of work for every 13 of sound, more than twice what
    // the voice's network takes. Several times a run the next burst is at
    // work while the transfers that follow the last one come in: these were
    // here in time, and go where they belong however long the cable's clock
    // is taken up. Nothing is lost and no frame skipped (which
    // `pass_through` sees to).
    for quality in [Quality::Standard, Quality::Ultra] {
        let bursts: linemix_cable::InsertFactory =
            std::sync::Arc::new(|rate| Box::new(Bursts { frames: 0, every: rate as usize * 13 / 1000, work: Duration::from_millis(5) }));
        in_real_time(|| {
            pass_through(Run { insert: Some(bursts.clone()), ..Run::new(quality) })?.assert_bit_exact("cable with an effect that works in bursts");
            Ok(())
        });
    }
}

#[test]
fn a_transfer_can_be_withdrawn_while_an_effect_works_on_it() {
    answer_at_once();
    in_real_time(|| {
        let host = CableHost::start(0).unwrap();
        let busid = host.add(spec(1, Quality::Standard));
        // A fifth of a second of work for a transfer of 10 ms.
        host.set_insert(1, Some(std::sync::Arc::new(|_rate| Box::new(Bursts { frames: 0, every: 480, work: Duration::from_millis(200) }))));
        let mut usb = Host::import(host.port(), &busid).expect("import");
        usb.control_out([0x00, 9, 1, 0, 0, 0, 0, 0]);
        usb.control_out([0x01, 11, 1, 0, 1, 0, 0, 0]);
        let packets: Vec<IsoPacket> =
            (0..10).map(|n| IsoPacket { offset: n * 192, length: 192, actual_length: 0, status: 0 }).collect();
        let first = usb.submit(usbip::DIR_OUT, 1, 1920, [0; 8], &[0; 1920], &packets);
        std::thread::sleep(Duration::from_millis(30));
        let asked = Instant::now();
        assert_eq!(usb.unlink(first), -usbip::ECONNRESET);
        // Told at once: the effect has nobody wait for it.
        let told = asked.elapsed();
        on_time(told < Duration::from_millis(100), || format!("told after {told:?}"))?;
        // The next transfer goes its way, and nothing is heard of the first.
        let next = usb.submit(usbip::DIR_OUT, 1, 1920, [0; 8], &[0; 1920], &packets);
        let reply = usb.reply(false);
        assert_eq!((reply.seqnum, reply.status), (next, 0));
        assert!(reply.packets.iter().all(|packet| (packet.actual_length, packet.status) == (192, 0)));
        Ok(())
    });
}

/// A tap that keeps what it is given.
#[derive(Default)]
struct Kept {
    sound: std::sync::Mutex<Vec<f32>>,
    stops: std::sync::atomic::AtomicU32,
}

impl linemix_cable::Tap for Kept {
    fn sound(&self, stereo: &[f32]) {
        self.sound.lock().unwrap().extend_from_slice(stereo);
    }

    fn stopped(&self) {
        self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn a_tap_is_given_all_that_is_played_as_it_was_played() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    for quality in [Quality::Standard, Quality::High, Quality::Ultra] {
        in_real_time(|| {
            let kept = Arc::new(Kept::default());
            // The cable halves what passes through it: the tap gets the sound
            // as it was played, the recording side as the cable made it.
            let half: linemix_cable::InsertFactory = Arc::new(|_rate| Box::new(Gain { factor: 0.5, active: true }));
            let outcome = pass_through(Run { tap: Some(kept.clone()), insert: Some(half), ..Run::new(quality) })?;
            let full = (1u32 << (8 * quality.sample_bytes() - 1)) as f32;
            let given = kept.sound.lock().unwrap().clone();
            // Every transfer, the last ones too, which the recording side had
            // not been asked for when the run ended.
            assert_eq!(given.len(), outcome.played.len(), "{quality:?}");
            for (at, (given, played)) in given.iter().zip(&outcome.played).enumerate() {
                assert_eq!(*given, *played as f32 / full, "{quality:?}, sample {at}");
            }
            assert_ne!(outcome.heard[..8], outcome.played[outcome.offset()..][..8], "the cable did not process");
            // Unplugged at the end of the run: told that the sound stopped.
            let waited = Instant::now();
            while kept.stops.load(Ordering::SeqCst) == 0 {
                assert!(waited.elapsed() < Duration::from_secs(2), "{quality:?}: never told that it stopped");
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        });
    }
}

#[test]
fn a_tap_is_told_when_windows_stops_playing() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    let kept = Arc::new(Kept::default());
    let host = CableHost::start(0).unwrap();
    let busid = host.add(spec(7, Quality::High));
    host.set_tap(7, Some(kept.clone()));
    let mut usb = Host::import(host.port(), &busid).expect("import");
    usb.control_out([0x00, 9, 1, 0, 0, 0, 0, 0]);
    // Recording starts and stops: nothing to the tap.
    usb.control_out([0x01, 11, 1, 0, 2, 0, 0, 0]);
    usb.control_out([0x01, 11, 0, 0, 2, 0, 0, 0]);
    assert_eq!(kept.stops.load(Ordering::SeqCst), 0);
    // Playback starts: not a stop. It stops: told, before Windows has its answer.
    usb.control_out([0x01, 11, 1, 0, 1, 0, 0, 0]);
    assert_eq!(kept.stops.load(Ordering::SeqCst), 0);
    usb.control_out([0x01, 11, 0, 0, 1, 0, 0, 0]);
    assert_eq!(kept.stops.load(Ordering::SeqCst), 1);
    // The device is set up anew while playing: a stop too.
    usb.control_out([0x01, 11, 1, 0, 1, 0, 0, 0]);
    usb.control_out([0x00, 9, 1, 0, 0, 0, 0, 0]);
    assert_eq!(kept.stops.load(Ordering::SeqCst), 2);
}
