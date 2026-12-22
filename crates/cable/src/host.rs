//! The USB/IP server: a loopback listener that exports the cables.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use parking_lot::Mutex;

use crate::session::{InsertFactory, RecordingWatch, Session, Tap};
use crate::uac1::{self, CableSpec};
use crate::uac2;
use crate::usbip::{self, DeviceSummary};

/// A cable as the host sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CableInfo {
    pub spec: CableSpec,
    /// The id to attach it by.
    pub busid: String,
    /// Plugged into Windows right now.
    pub attached: bool,
    /// Gaps in prompt mode since it was plugged in: spans the recording side
    /// filled with silence because playback audio came too late.
    pub gaps: u32,
}

struct Slot {
    spec: CableSpec,
    session: Option<Arc<Session>>,
    /// Makes the processing the cable applies to what passes through it.
    insert: Option<InsertFactory>,
    /// Told when a program starts or stops recording from the cable.
    watch: Option<RecordingWatch>,
    /// Given what Windows plays into the cable as it arrives.
    tap: Option<Arc<dyn Tap>>,
}

struct Shared {
    cables: Mutex<HashMap<u32, Slot>>,
    stop: AtomicBool,
}

/// Owns the cables and serves them to the USB/IP host controller.
pub struct CableHost {
    port: u16,
    shared: Arc<Shared>,
    listener: Option<JoinHandle<()>>,
}

fn busid(id: u32) -> String {
    format!("1-{id}")
}

fn summary(spec: &CableSpec) -> DeviceSummary {
    let (speed, product, (class, subclass, protocol), interfaces) = if spec.quality.is_uac2() {
        (usbip::SPEED_HIGH, uac2::PRODUCT_ID, uac2::DEVICE_CLASS, uac2::INTERFACES)
    } else {
        (usbip::SPEED_FULL, uac1::PRODUCT_ID, (0, 0, 0), uac1::INTERFACES)
    };
    DeviceSummary {
        path: format!("/linemix/cable/{}", spec.id),
        busid: busid(spec.id),
        busnum: 1,
        devnum: spec.id,
        speed,
        vendor: uac1::VENDOR_ID,
        product,
        bcd_device: uac1::BCD_DEVICE,
        class,
        subclass,
        protocol,
        configuration_value: 1,
        num_configurations: 1,
        interfaces: interfaces.to_vec(),
    }
}

impl CableHost {
    /// Start listening on `127.0.0.1:port`; port 0 picks a free one. Only
    /// this computer can connect.
    pub fn start(port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared { cables: Mutex::new(HashMap::new()), stop: AtomicBool::new(false) });
        let thread = std::thread::Builder::new().name("linemix-cable-host".into()).spawn({
            let shared = shared.clone();
            move || {
                for stream in listener.incoming() {
                    if shared.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let shared = shared.clone();
                    let _ = std::thread::Builder::new()
                        .name("linemix-cable".into())
                        .spawn(move || serve(&shared, stream));
                }
            }
        })?;
        Ok(Self { port, shared, listener: Some(thread) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Make a cable available for attaching. Replaces (and unplugs) a cable
    /// with the same id whose definition differs. Returns its bus id.
    pub fn add(&self, spec: CableSpec) -> String {
        let id = spec.id;
        let mut cables = self.shared.cables.lock();
        match cables.get_mut(&id) {
            Some(slot) if slot.spec == spec => {}
            Some(slot) => {
                if let Some(session) = slot.session.take() {
                    session.disconnect();
                }
                slot.spec = spec;
            }
            None => {
                cables.insert(id, Slot { spec, session: None, insert: None, watch: None, tap: None });
            }
        }
        busid(id)
    }

    /// Give a cable something to do to the audio passing through it. Takes
    /// effect the next time the cable is plugged in, so call it before
    /// attaching.
    pub fn set_insert(&self, id: u32, insert: Option<InsertFactory>) {
        if let Some(slot) = self.shared.cables.lock().get_mut(&id) {
            slot.insert = insert;
        }
    }

    /// Have `tap` given what Windows plays into the cable, the moment it
    /// arrives. Takes effect the next time the cable is plugged in, so call
    /// it before attaching.
    pub fn set_tap(&self, id: u32, tap: Option<Arc<dyn Tap>>) {
        if let Some(slot) = self.shared.cables.lock().get_mut(&id) {
            slot.tap = tap;
        }
    }

    /// Have `watch` told whenever a program starts or stops recording from
    /// the cable; it is told the state right away too. Takes effect for the
    /// connection that is open and every one after it.
    pub fn set_watch(&self, id: u32, watch: Option<RecordingWatch>) {
        let session = {
            let mut cables = self.shared.cables.lock();
            let Some(slot) = cables.get_mut(&id) else { return };
            slot.watch = watch.clone();
            slot.session.clone()
        };
        match (session, watch) {
            // Told by the session, in turn with what it tells as it happens.
            (Some(session), watch) => session.set_watch(watch),
            (None, Some(watch)) => watch(false),
            (None, None) => {}
        }
    }

    /// LineMix is about to have the driver unplug cable `id` itself (see
    /// `attach::detach`): its connection closing is then said as the
    /// unplugging it is, not as a failure.
    pub fn expect_unplug(&self, id: u32) {
        if let Some(session) = self.shared.cables.lock().get(&id).and_then(|slot| slot.session.as_ref()) {
            session.expect_unplug();
        }
    }

    /// Remove a cable. If it is attached, Windows sees it unplugged.
    pub fn remove(&self, id: u32) {
        if let Some(slot) = self.shared.cables.lock().remove(&id)
            && let Some(session) = slot.session
        {
            session.disconnect();
        }
    }

    pub fn list(&self) -> Vec<CableInfo> {
        let cables = self.shared.cables.lock();
        let mut list: Vec<CableInfo> = cables
            .values()
            .map(|slot| CableInfo {
                spec: slot.spec.clone(),
                busid: busid(slot.spec.id),
                attached: slot.session.is_some(),
                gaps: slot.session.as_ref().map_or(0, |session| session.gaps()),
            })
            .collect();
        list.sort_by_key(|info| info.spec.id);
        list
    }
}

impl Drop for CableHost {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        for (_, slot) in self.shared.cables.lock().drain() {
            if let Some(session) = slot.session {
                session.disconnect();
            }
        }
        // Unblock the accept loop.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

/// Handle one connection: either a device listing, or an import that turns
/// the connection into a cable's USB traffic until it is unplugged.
fn serve(shared: &Shared, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let mut header = [0u8; 8];
    if stream.read_exact(&mut header).is_err() {
        return;
    }
    match u16::from_be_bytes([header[2], header[3]]) {
        usbip::OP_REQ_DEVLIST => {
            let devices: Vec<DeviceSummary> = shared.cables.lock().values().map(|slot| summary(&slot.spec)).collect();
            let _ = stream.write_all(&usbip::devlist_reply(&devices));
        }
        usbip::OP_REQ_IMPORT => {
            let mut wanted = [0u8; 32];
            if stream.read_exact(&mut wanted).is_err() {
                return;
            }
            let end = wanted.iter().position(|&b| b == 0).unwrap_or(wanted.len());
            let wanted = String::from_utf8_lossy(&wanted[..end]).into_owned();

            // Claim the cable while holding the lock, so two imports of the
            // same cable cannot both succeed.
            let claimed = {
                let mut cables = shared.cables.lock();
                cables.values_mut().find(|slot| busid(slot.spec.id) == wanted && slot.session.is_none()).and_then(
                    |slot| {
                        let insert = slot.insert.as_ref().map(|make| make(slot.spec.quality.rate()));
                        let session = Session::new(slot.spec.clone(), &stream, insert, slot.watch.clone(), slot.tap.clone()).ok()?;
                        slot.session = Some(session.clone());
                        Some((session, slot.spec.clone(), slot.watch.clone()))
                    },
                )
            };
            let Some((session, spec, watch)) = claimed else {
                let _ = stream.write_all(&usbip::import_reply(None));
                return;
            };
            if stream.write_all(&usbip::import_reply(Some(&summary(&spec)))).is_ok() {
                log::info!("cable {} attached", spec.id);
                session.run(stream);
                log::info!("cable {} detached", spec.id);
            }
            // Unplugged: nothing records from it any more.
            if session.is_recorded() {
                session.set_watch(None);
                if let Some(watch) = watch {
                    watch(false);
                }
            }
            // Release the claim, unless the cable was redefined meanwhile.
            let mut cables = shared.cables.lock();
            if let Some(slot) = cables.get_mut(&spec.id)
                && slot.session.as_ref().is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                slot.session = None;
            }
        }
        _ => {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}
