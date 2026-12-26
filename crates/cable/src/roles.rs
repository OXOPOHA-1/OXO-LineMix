//! Which Windows "default device" roles a cable may hold, decided from what
//! Windows shows; nothing here talks to Windows (see `defaults` for that).
//!
//! The rule: **a cable never becomes a default device unless the user made
//! it one in Windows, on this computer.**
//!
//! * While a cable is arriving (from the moment it is plugged in until a
//!   minute after its endpoints have appeared, however long that takes: on
//!   a computer that has never seen it, Windows first installs the driver),
//!   a role that moves to it is given back to the device that held it
//!   before ([`Event::GiveBack`]). Windows makes a device it meets for the
//!   first time the default for everything; nobody chose that. Unless the
//!   user is choosing just then: Windows' sound settings are the window in
//!   front ([`Snapshot::choosing`]), and the few seconds in which Windows
//!   hands its roles out ([`HANDED_OUT`]) are over.
//! * Once it has settled, a role that moves to it is the user's choice only
//!   if the device that held the role is still there: the user picked the
//!   cable in Windows' sound settings ([`Event::Recorded`]). If that device
//!   is gone, Windows fell back to the cable by itself ([`Event::Fell`]):
//!   not recorded, and the role is given back to that device as soon as it
//!   is there again.
//! * A recorded role that another device holds is forgotten
//!   ([`Event::Dropped`]).
//! * A cable that Windows made a default as it arrived is plugged in once
//!   more ([`Keeper::replug_due`]): giving the role back does not bring
//!   back a program that moved its sound onto the cable in the moment it
//!   held the role, and it would go on playing into the cable (a call
//!   played into a cable a call records from: everyone hears themselves).
//!   Unplugged, every program falls back to the real default device; on
//!   its second arrival Windows knows the cable and hands it nothing. Once
//!   only: a second arrival handed a role again is given back and said
//!   ([`Event::TakenAgain`]), never plugged in a third time. The roles the
//!   user had given it, and which unplugging it took away, it gets back
//!   ([`Event::GiveBack`] to the cable itself).
//!
//! Roles are bits, one per role, in the order of [`ROLE_NAMES`].

use std::time::{Duration, Instant};

/// Number of default roles: playback and recording, each for general use,
/// media and calls.
pub const ROLES: usize = 6;

/// The roles in words, by bit.
pub const ROLE_NAMES: [&str; ROLES] = [
    "default playback device",
    "default multimedia playback device",
    "default communications playback device",
    "default recording device",
    "default multimedia recording device",
    "default communications recording device",
];

/// The roles in `bits`, in words.
pub fn roles_in_words(bits: u8) -> String {
    let named: Vec<&str> = (0..ROLES).filter(|slot| bits & (1 << slot) != 0).map(|slot| ROLE_NAMES[slot]).collect();
    if named.is_empty() { "none".to_owned() } else { named.join(", ") }
}

/// How long after its endpoints have appeared a role moving to a cable is
/// still taken to be Windows' doing.
pub const SETTLE: Duration = Duration::from_secs(60);
/// How long after its endpoints have appeared Windows is still handing
/// roles out: whatever window is in front, nothing in these seconds is the
/// user's doing. (Seen: a cable new to Windows holds them within 0.2 s.)
pub const HANDED_OUT: Duration = Duration::from_secs(3);
/// Looked at this often for this long after plugging in and after the
/// endpoints appear: Windows moves defaults just then, and a role given
/// back at once is not heard.
const QUICK: Duration = Duration::from_millis(50);
const QUICK_FOR: Duration = Duration::from_secs(10);
/// And this often for the rest of the time a cable is arriving, besides
/// whenever Windows tells of a change.
const SLOW: Duration = Duration::from_secs(1);
/// A cable that is only renamed, or given another quality, is out for this
/// long at the most. What is known of the roles holds over that time. After
/// a longer one with no cable there and nobody looking, the user may have
/// chosen anew.
const OUT_FOR: Duration = Duration::from_secs(60);
/// Endpoints that have not appeared this long after plugging in are no
/// longer looked for on a timer; Windows' own notice of them still is.
const ARRIVAL_LOOKED_FOR: Duration = Duration::from_secs(10 * 60);

/// What an endpoint is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Not a LineMix cable.
    Device,
    /// An endpoint of the LineMix cable with this USB serial number.
    Cable(String),
    /// On a LineMix cable whose serial Windows cannot give yet (it has just
    /// been plugged in).
    CableNotYet,
}

/// An audio endpoint as Windows shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// The instance id of the hardware it is part of, as far as Windows
    /// tells: the same for the playback and the recording side of a device.
    pub hardware: String,
}

impl Endpoint {
    fn is_cable(&self, serial: &str) -> bool {
        matches!(&self.kind, Kind::Cable(own) if own.eq_ignore_ascii_case(serial))
    }
}

/// The audio endpoints at one moment: who holds each role, and who is there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The endpoint holding each role, by bit.
    pub holders: [Option<Endpoint>; ROLES],
    /// Every live endpoint, both directions.
    pub live: Vec<Endpoint>,
    /// The cables' endpoints that are there but switched off in Windows.
    pub off: Vec<Endpoint>,
    /// The window in front is one where default devices are chosen.
    pub choosing: bool,
}

impl Snapshot {
    pub fn is_live(&self, id: &str) -> bool {
        self.live.iter().any(|endpoint| endpoint.id == id)
    }

    /// How many endpoints of the cable whose serial is `serial` are there,
    /// those switched off in Windows too: a cable with one side switched
    /// off has arrived like any other.
    pub fn endpoints_of(&self, serial: &str) -> usize {
        self.live.iter().chain(&self.off).filter(|endpoint| endpoint.is_cable(serial)).count()
    }

    /// What endpoint `id` is called, for the log: its name and its id.
    pub fn describe(&self, id: &str) -> String {
        match self.live.iter().chain(self.holders.iter().flatten()).find(|endpoint| endpoint.id == id) {
            Some(endpoint) if !endpoint.name.is_empty() => format!("\u{ab}{}\u{bb} ({id})", endpoint.name),
            _ => id.to_owned(),
        }
    }
}

/// How long after the last role given back a cable is plugged in again:
/// Windows moves several roles one after another as a device arrives.
pub const REPLUG_AFTER: Duration = Duration::from_secs(1);

/// What happened to a cable's roles, and what is to be done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Both endpoints of the cable are there, `after` it was plugged in.
    Arrived { serial: String, after: Duration },
    /// To do: make endpoint `to` hold role `slot` again. Windows put the
    /// role on the cable as it arrived (`returned` false), or the cable got
    /// it when `to` went away and `to` is back (`returned` true); `to` may
    /// be the cable itself, back after it was plugged in again.
    GiveBack { serial: String, slot: usize, to: String, returned: bool },
    /// The user made the cable hold role `slot`, taking it from `from`,
    /// which is still there.
    Recorded { serial: String, slot: usize, from: String },
    /// The cable no longer holds role `slot`, which the user had given it;
    /// `to` holds it now.
    Dropped { serial: String, slot: usize, to: String },
    /// The cable holds role `slot` and nobody chose that: the device that
    /// held it (`from`, if one is known) is gone. Not recorded; given back
    /// to `from` when it is there again.
    Fell { serial: String, slot: usize, from: Option<String> },
    /// The cable was plugged in again because Windows had made it a
    /// default, and Windows made it one again on this arrival as well: given
    /// back as before, and not plugged in a third time. Said once.
    TakenAgain { serial: String },
}

/// What is kept of one plugged-in cable.
#[derive(Clone, Debug)]
struct Watched {
    serial: String,
    /// The roles the user has given it (`Cable::default_roles`).
    keep: u8,
    /// Who held each role before it was plugged in, or since then while the
    /// cable was still arriving and did not hold it: minutes may pass until
    /// a driver is installed, and the default may change meanwhile. Never a
    /// cable, unless that cable holds the role as the user's.
    before: [Option<String>; ROLES],
    plugged: Instant,
    /// When both its endpoints were first seen.
    arrived: Option<Instant>,
    /// Looked at once it had settled (see `Keeper::next_look`).
    settled_seen: bool,
    /// When a role Windows gave it as it arrived was last given back on
    /// this arrival; none while Windows gave it none.
    given_back: Option<Instant>,
    /// It has been plugged in again for that (see `Keeper::replug_due`),
    /// and whether `Event::TakenAgain` has been said.
    replugged: bool,
    taken_again_said: bool,
    /// The roles it held as the user's when it was plugged in again, each
    /// with its endpoint that held it: they are owed to it.
    owed: [Option<String>; ROLES],
    /// The roles it holds that nobody gave it, and who held each before.
    fell: u8,
    fell_from: [Option<String>; ROLES],
}

/// A role LineMix gave to the device Windows had chosen in place of one that
/// was gone. Being given counts as being chosen: Windows would leave it there
/// when the other comes back, and not give it back as it does by itself.
#[derive(Clone, Debug)]
struct StandIn {
    /// The cable that had taken the role.
    serial: String,
    /// The device that is gone, and the one the role was given to meanwhile.
    gone: String,
    given_to: String,
    /// How many times the role was given to the one that was gone, now that
    /// it is here again, and when last.
    tries: u8,
    tried: Option<Instant>,
}

/// Windows may refuse a role to a device that has only just come: given this
/// many times at the most, [`SLOW`] apart, so as not to fight whatever else
/// gives it away.
const TRIES: u8 = 3;

impl StandIn {
    /// Cable `serial` had a role that is given to `given_to` now, while
    /// `gone` is the device it was chosen for, if that is gone.
    fn of(serial: &str, gone: Option<&String>, given_to: &str) -> Option<Self> {
        let gone = gone.filter(|gone| *gone != given_to)?.clone();
        Some(Self { serial: serial.to_owned(), gone, given_to: given_to.to_owned(), tries: 0, tried: None })
    }
}

impl Watched {
    /// Still arriving: a role moving to it is Windows' doing.
    fn arriving(&self, at: Instant) -> bool {
        self.arrived.is_none_or(|arrived| at.saturating_duration_since(arrived) < SETTLE)
    }

    /// Its endpoints have been there long enough for Windows to have handed
    /// out the roles it gives a new device (see [`HANDED_OUT`]).
    fn handed_out(&self, at: Instant) -> bool {
        self.arrived.is_some_and(|arrived| at.saturating_duration_since(arrived) >= HANDED_OUT)
    }

    /// The device that really held role `slot`, if this cable holds it now:
    /// the cable itself if the role is the user's, else whom it came from.
    fn origin(&self, slot: usize, own: &str) -> Option<String> {
        if self.keep & (1 << slot) != 0 {
            Some(own.to_owned())
        } else if self.fell & (1 << slot) != 0 {
            self.fell_from[slot].clone()
        } else {
            self.before[slot].clone()
        }
    }
}

/// The roles of every plugged-in cable, from one look at Windows to the
/// next.
#[derive(Debug, Default)]
pub struct Keeper {
    cables: Vec<Watched>,
    /// What the last look saw.
    last: Option<Snapshot>,
    /// When the last cable was unplugged: Windows is not looked at since.
    alone: Option<Instant>,
    /// The device each role was last chosen for, if it is gone and Windows
    /// has put another in its place.
    gone: [Option<String>; ROLES],
    /// The roles given to such another (see [`StandIn`]).
    stand_ins: [Option<StandIn>; ROLES],
}

impl Keeper {
    /// Cable `serial` is about to be plugged in; `keep` are the roles the
    /// user has given it, `before` is how things stand just before.
    pub fn plugging(&mut self, serial: &str, keep: u8, before: &Snapshot, at: Instant) {
        self.forget(serial, at);
        let mut previous: [Option<String>; ROLES] = Default::default();
        for (slot, held) in previous.iter_mut().enumerate() {
            *held = before.holders[slot].as_ref().and_then(|holder| self.real_holder(slot, holder));
        }
        self.cables.push(Watched {
            serial: serial.to_owned(),
            keep,
            before: previous,
            plugged: at,
            arrived: None,
            settled_seen: false,
            given_back: None,
            replugged: false,
            taken_again_said: false,
            owed: Default::default(),
            fell: 0,
            fell_from: Default::default(),
        });
        // Nothing was looked at while there was no cable. What was known
        // stands where all is as it was (a cable that is renamed is out for
        // a moment): the same device has the role, and the other is not back.
        if self.cables.len() == 1 {
            let moment = self.alone.is_some_and(|alone| at.saturating_duration_since(alone) < OUT_FOR);
            for slot in 0..ROLES {
                let holder = |look: &Snapshot| look.holders[slot].as_ref().map(|holder| holder.id.clone());
                let same = moment && holder(before).is_some() && self.last.as_ref().and_then(holder) == holder(before);
                self.gone[slot].take_if(|gone| !same || before.is_live(gone));
                self.stand_ins[slot].take_if(|stand_in| !same || before.is_live(&stand_in.gone));
            }
        }
        // A look that saw nobody hold anything tells nothing: with other
        // cables watched, what the last one saw still stands.
        if self.cables.len() == 1 || before.holders.iter().any(Option::is_some) {
            self.last = Some(before.clone());
        }
    }

    /// The device that is the true holder of role `slot` when `holder` holds
    /// it: `holder` itself, unless it is a cable that holds the role without
    /// the user having given it; then whom that cable took it from.
    fn real_holder(&self, slot: usize, holder: &Endpoint) -> Option<String> {
        match &holder.kind {
            Kind::Device => Some(holder.id.clone()),
            Kind::Cable(serial) => {
                self.cables.iter().find(|cable| cable.serial.eq_ignore_ascii_case(serial)).and_then(|cable| cable.origin(slot, &holder.id))
            }
            Kind::CableNotYet => self.cables.iter().find_map(|cable| cable.before[slot].clone()),
        }
    }

    /// The cables to plug in once more now, by serial: Windows made each a
    /// default as it arrived (a role had to be given back, not one the user
    /// gave it), its endpoints are all there, the last role was given back
    /// `REPLUG_AFTER` ago, and it has not been plugged in again for that
    /// yet. Call [`Keeper::replugging`] for each when it is.
    pub fn replug_due(&self, at: Instant) -> Vec<String> {
        self.cables
            .iter()
            .filter(|cable| {
                !cable.replugged
                    && cable.arrived.is_some()
                    && cable.given_back.is_some_and(|given| at.saturating_duration_since(given) >= REPLUG_AFTER)
            })
            .map(|cable| cable.serial.clone())
            .collect()
    }

    /// Cable `serial` is being unplugged and plugged in again (see
    /// [`Keeper::replug_due`]): it is watched as arriving anew, from `at`,
    /// with what was known of the roles before its first arrival.
    pub fn replugging(&mut self, serial: &str, at: Instant) {
        let holders = self.last.as_ref().map(|last| last.holders.clone()).unwrap_or_default();
        if let Some(cable) = self.cables.iter_mut().find(|cable| cable.serial.eq_ignore_ascii_case(serial)) {
            // Called before the cable is out and again after it: a look in
            // between sees it hold nothing, which changes nothing here.
            for (slot, holder) in holders.into_iter().enumerate() {
                if let Some(holder) = holder
                    && cable.keep & (1 << slot) != 0
                    && holder.is_cable(&cable.serial)
                {
                    cable.owed[slot] = Some(holder.id);
                }
            }
            cable.replugged = true;
            cable.plugged = at;
            cable.arrived = None;
            cable.settled_seen = false;
            cable.given_back = None;
            cable.fell = 0;
            cable.fell_from = Default::default();
        }
    }

    /// Whether cable `serial` is arriving: plugged in, and not yet settled
    /// (see [`SETTLE`]).
    pub fn is_arriving(&self, serial: &str, at: Instant) -> bool {
        self.cables.iter().any(|cable| cable.serial.eq_ignore_ascii_case(serial) && cable.arriving(at))
    }

    /// Whether cable `serial` has been plugged in again (see
    /// [`Keeper::replug_due`]).
    pub fn was_replugged(&self, serial: &str) -> bool {
        self.cables.iter().any(|cable| cable.serial.eq_ignore_ascii_case(serial) && cable.replugged)
    }

    /// Cable `serial` has been unplugged, at `at`.
    pub fn forget(&mut self, serial: &str, at: Instant) {
        let watching = !self.cables.is_empty();
        self.cables.retain(|cable| !cable.serial.eq_ignore_ascii_case(serial));
        if watching && self.cables.is_empty() {
            self.alone = Some(at);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cables.is_empty()
    }

    /// The roles the user has given cable `serial`, as far as known now.
    pub fn keep_of(&self, serial: &str) -> Option<u8> {
        self.cables.iter().find(|cable| cable.serial.eq_ignore_ascii_case(serial)).map(|cable| cable.keep)
    }

    /// Whether both endpoints of cable `serial` have been seen.
    pub fn has_arrived(&self, serial: &str) -> bool {
        self.cables.iter().any(|cable| cable.serial.eq_ignore_ascii_case(serial) && cable.arrived.is_some())
    }

    /// How long from `at` until Windows is to be looked at again; `None`
    /// when no cable needs it (Windows' notices of changes still do).
    pub fn next_look(&self, at: Instant) -> Option<Duration> {
        // A role given to a device just back, and not seen with it yet.
        let giving = !self.cables.is_empty() && self.stand_ins.iter().flatten().any(|stand_in| stand_in.tried.is_some());
        self.cables
            .iter()
            .filter_map(|cable| match cable.arrived {
                None => {
                    let since = at.saturating_duration_since(cable.plugged);
                    if since < QUICK_FOR {
                        Some(QUICK)
                    } else {
                        (since < ARRIVAL_LOOKED_FOR).then_some(SLOW)
                    }
                }
                Some(arrived) if at.saturating_duration_since(arrived) < QUICK_FOR => Some(QUICK),
                // Due to be plugged in again: looked at until it is.
                Some(_) if !cable.replugged && cable.given_back.is_some() => Some(QUICK),
                // Once more after it has settled: a role the user had given
                // it and that was not back by then is let go of.
                Some(_) => (!cable.settled_seen).then_some(SLOW),
            })
            .chain(giving.then_some(SLOW))
            .min()
    }

    /// Take in how things stand now (`now`, seen at `at`): returns what
    /// happened, and the roles to give back.
    pub fn step(&mut self, mut now: Snapshot, at: Instant) -> Vec<Event> {
        // Nobody holds a role for a moment when Windows starts its audio
        // service again, or while a device is gone and no other is there.
        // Until somebody does, it is still with whoever held it last.
        if let Some(last) = &self.last {
            for (holder, before) in now.holders.iter_mut().zip(&last.holders) {
                if holder.is_none() {
                    holder.clone_from(before);
                }
            }
        }
        let mut events = Vec::new();
        for cable in &mut self.cables {
            if cable.arrived.is_none() && now.endpoints_of(&cable.serial) >= 2 {
                cable.arrived = Some(at);
                events.push(Event::Arrived { serial: cable.serial.clone(), after: at.saturating_duration_since(cable.plugged) });
            }
        }
        // Who really held each role last time.
        let had: [Option<String>; ROLES] = std::array::from_fn(|slot| {
            let last = self.last.as_ref()?.holders[slot].as_ref()?;
            self.real_holder(slot, last)
        });
        for (slot, had) in had.iter().enumerate() {
            let bit = 1u8 << slot;
            let holder = now.holders[slot].as_ref();
            let last = self.last.as_ref().and_then(|last| last.holders[slot].clone());
            // Windows gave the role to a cable that is arriving: it goes back
            // where it was, and nobody lost it for good.
            let to_arriving = match holder.map(|holder| &holder.kind) {
                Some(Kind::Cable(serial)) => self.cables.iter().any(|cable| cable.serial.eq_ignore_ascii_case(serial) && cable.arriving(at)),
                Some(Kind::CableNotYet) => self.cables.iter().any(|cable| cable.arriving(at)),
                _ => false,
            };
            let mut given = false;
            for cable in &mut self.cables {
                let arriving = cable.arriving(at);
                let holds = match holder.map(|holder| &holder.kind) {
                    Some(Kind::Cable(serial)) => serial.eq_ignore_ascii_case(&cable.serial),
                    // Some cable still being plugged in: one that is.
                    Some(Kind::CableNotYet) => arriving && cable.arrived.is_none(),
                    _ => false,
                };
                if !holds {
                    cable.fell &= !bit;
                    cable.fell_from[slot] = None;
                    // Taken from it by plugging it in again: given back once
                    // it is there.
                    if cable.arrived.is_some()
                        && let Some(own) = cable.owed[slot].take_if(|own| now.is_live(own))
                    {
                        events.push(Event::GiveBack { serial: cable.serial.clone(), slot, to: own, returned: true });
                        continue;
                    }
                    // Not while it arrives: a role the user gave it may come
                    // back only once its endpoints are all there. Unless the
                    // user is choosing just then, and takes from it what it
                    // holds. Nor while nobody has it.
                    let taken_by_hand = now.choosing
                        && cable.handed_out(at)
                        && last.as_ref().is_some_and(|last| last.is_cable(&cable.serial) && now.is_live(&last.id));
                    if cable.keep & bit != 0
                        && (!arriving || taken_by_hand)
                        && !to_arriving
                        && let Some(holder) = holder
                    {
                        cable.keep &= !bit;
                        events.push(Event::Dropped { serial: cable.serial.clone(), slot, to: holder.id.clone() });
                    }
                    continue;
                }
                if cable.keep & bit != 0 {
                    cable.owed[slot] = None;
                    continue;
                }
                // Whether the device that held it a moment ago is there still.
                let taken_from = last.as_ref().filter(|previous| Some(&previous.id) != holder.map(|holder| &holder.id) && now.is_live(&previous.id));
                if arriving
                    && now.choosing
                    && cable.handed_out(at)
                    && let Some(previous) = taken_from
                {
                    cable.keep |= bit;
                    events.push(Event::Recorded { serial: cable.serial.clone(), slot, from: previous.id.clone() });
                    continue;
                }
                if arriving {
                    match &cable.before[slot] {
                        Some(previous) if now.is_live(previous) => {
                            if !given {
                                given = true;
                                events.push(Event::GiveBack { serial: cable.serial.clone(), slot, to: previous.clone(), returned: false });
                                cable.given_back = Some(at);
                                if let Some(stand_in) = StandIn::of(&cable.serial, self.gone[slot].as_ref(), previous) {
                                    self.stand_ins[slot] = Some(stand_in);
                                }
                                if cable.replugged && !cable.taken_again_said {
                                    cable.taken_again_said = true;
                                    events.push(Event::TakenAgain { serial: cable.serial.clone() });
                                }
                            }
                        }
                        previous => {
                            if cable.fell & bit == 0 {
                                cable.fell |= bit;
                                cable.fell_from[slot] = previous.clone();
                                events.push(Event::Fell { serial: cable.serial.clone(), slot, from: previous.clone() });
                            }
                        }
                    }
                    continue;
                }
                if cable.fell & bit != 0 {
                    if let Some(previous) = &cable.fell_from[slot]
                        && now.is_live(previous)
                        && !given
                    {
                        given = true;
                        events.push(Event::GiveBack { serial: cable.serial.clone(), slot, to: previous.clone(), returned: true });
                        if let Some(stand_in) = StandIn::of(&cable.serial, self.gone[slot].as_ref(), previous) {
                            self.stand_ins[slot] = Some(stand_in);
                        }
                    }
                    continue;
                }
                // Settled, and holding a role it has not got on record.
                match &last {
                    Some(previous) if taken_from.is_some() => {
                        cable.keep |= bit;
                        events.push(Event::Recorded { serial: cable.serial.clone(), slot, from: previous.id.clone() });
                    }
                    Some(previous) if Some(&previous.id) != holder.map(|holder| &holder.id) => {
                        // Whom a cable that held it last time had it from.
                        let from = had.clone();
                        cable.fell |= bit;
                        cable.fell_from[slot] = from.clone();
                        events.push(Event::Fell { serial: cable.serial.clone(), slot, from });
                    }
                    // Nothing tells how it got the role: never taken for
                    // the user's choice.
                    _ => {
                        cable.fell |= bit;
                        cable.fell_from[slot] = None;
                        events.push(Event::Fell { serial: cable.serial.clone(), slot, from: None });
                    }
                }
            }
        }
        // Whom each role would go back to, were it given to a cable that is
        // arriving: whoever really holds it now.
        let held: [Option<String>; ROLES] = std::array::from_fn(|slot| {
            let holder = now.holders[slot].as_ref().filter(|holder| holder.kind != Kind::CableNotYet)?;
            self.real_holder(slot, holder).filter(|id| now.is_live(id))
        });
        for (slot, held) in held.iter().enumerate() {
            let Some(held) = held else { continue };
            if had[slot].as_ref() != Some(held) {
                // Windows puts another in the place of one that is gone. What
                // is taken from one that is there still, the user has taken:
                // from a cable too that had it from a device now gone.
                let left = self.last.as_ref().and_then(|last| last.holders[slot].as_ref()).is_some_and(|last| !now.is_live(&last.id));
                match &had[slot] {
                    Some(had) if left && !now.is_live(had) => _ = self.gone[slot].get_or_insert_with(|| had.clone()),
                    // Chosen by the user, or given back by Windows.
                    _ => self.gone[slot] = None,
                }
            }
            // Until it is seen to be with another: the one it is given to,
            // or one the user has chosen.
            self.stand_ins[slot].take_if(|stand_in| *held != stand_in.given_to || stand_in.tries == TRIES);
            if let Some(stand_in) = &mut self.stand_ins[slot] {
                if !now.is_live(&stand_in.gone) {
                    // Not here, or gone again before it was given up: as
                    // many times when it is back.
                    (stand_in.tries, stand_in.tried) = (0, None);
                } else if stand_in.tried.is_none_or(|tried| at.saturating_duration_since(tried) >= SLOW) {
                    stand_in.tries += 1;
                    stand_in.tried = Some(at);
                    events.push(Event::GiveBack { serial: stand_in.serial.clone(), slot, to: stand_in.gone.clone(), returned: true });
                }
            }
            // Here again, it is not missed any more, whether or not Windows
            // gave it its role back: the next cable is not to do so.
            self.gone[slot].take_if(|gone| now.is_live(gone));
        }
        for cable in &mut self.cables {
            if !cable.arriving(at) {
                cable.settled_seen = true;
                continue;
            }
            for (slot, held) in held.iter().enumerate() {
                let its_own = now.holders[slot].as_ref().is_some_and(|holder| holder.is_cable(&cable.serial));
                if held.is_some() && !its_own {
                    cable.before[slot].clone_from(held);
                }
            }
        }
        self.last = Some(now);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "LMXAAAAAAAAAAAA";
    const B: &str = "LMXBBBBBBBBBBBB";

    fn device(id: &str) -> Endpoint {
        Endpoint { id: id.into(), name: id.into(), kind: Kind::Device, hardware: String::new() }
    }

    fn cable(id: &str, serial: &str) -> Endpoint {
        Endpoint { id: id.into(), name: id.into(), kind: Kind::Cable(serial.into()), hardware: String::new() }
    }

    /// A computer with speakers and a microphone, and whichever of the
    /// cables `cables` are there (both endpoints each); every role on the
    /// speakers or the microphone unless `holders` says otherwise.
    struct Pc {
        live: Vec<Endpoint>,
        holders: [Option<Endpoint>; ROLES],
    }

    impl Pc {
        fn new() -> Self {
            let mut pc = Self { live: vec![device("speakers"), device("mic")], holders: Default::default() };
            for slot in 0..ROLES {
                pc.holders[slot] = Some(device(if slot < 3 { "speakers" } else { "mic" }));
            }
            pc
        }

        fn with_cable(mut self, serial: &str) -> Self {
            self.live.push(cable(&format!("{serial}-play"), serial));
            self.live.push(cable(&format!("{serial}-rec"), serial));
            self
        }

        fn without(mut self, id: &str) -> Self {
            self.live.retain(|endpoint| endpoint.id != id);
            self
        }

        fn with(mut self, endpoint: Endpoint) -> Self {
            self.live.push(endpoint);
            self
        }

        /// Role `slot` held by endpoint `id`, which is live.
        fn role(mut self, slot: usize, id: &str) -> Self {
            self.holders[slot] = self.live.iter().find(|endpoint| endpoint.id == id).cloned();
            assert!(self.holders[slot].is_some(), "{id} is not here");
            self
        }

        /// Every role the cable `serial` can hold on it, as Windows does
        /// for a device it meets for the first time.
        fn all_to(self, serial: &str) -> Self {
            let (play, rec) = (format!("{serial}-play"), format!("{serial}-rec"));
            (0..ROLES).fold(self, |pc, slot| if slot < 3 { pc.role(slot, &play) } else { pc.role(slot, &rec) })
        }

        fn snap(&self) -> Snapshot {
            Snapshot { holders: self.holders.clone(), live: self.live.clone(), ..Snapshot::default() }
        }

        /// The same with Windows' sound settings the window in front.
        fn snap_choosing(&self) -> Snapshot {
            Snapshot { choosing: true, ..self.snap() }
        }
    }

    fn gives(events: &[Event]) -> Vec<(usize, &str)> {
        events.iter().filter_map(|event| if let Event::GiveBack { slot, to, .. } = event { Some((*slot, to.as_str())) } else { None }).collect()
    }

    fn all_back(to_play: &str, to_rec: &str) -> Vec<(usize, String)> {
        (0..ROLES).map(|slot| (slot, if slot < 3 { to_play } else { to_rec }.to_owned())).collect()
    }

    fn owned(given: Vec<(usize, &str)>) -> Vec<(usize, String)> {
        given.into_iter().map(|(slot, to)| (slot, to.to_owned())).collect()
    }

    #[test]
    fn a_cable_arriving_quickly_gives_back_what_windows_gave_it() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        let events = keeper.step(Pc::new().with_cable(A).all_to(A).snap(), t0 + Duration::from_millis(800));
        assert!(matches!(events[0], Event::Arrived { ref serial, after } if serial == A && after == Duration::from_millis(800)));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        assert!(keeper.keep_of(A) == Some(0));
    }

    #[test]
    fn a_cable_arriving_minutes_late_is_still_guarded() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        // Windows installs the driver: nothing for minutes, looked at all along.
        for second in 1..200 {
            let at = t0 + Duration::from_secs(second);
            assert!(keeper.step(Pc::new().snap(), at).is_empty());
            assert!(keeper.next_look(at).is_some());
        }
        // Then the endpoints come, and Windows hands them everything.
        let at = t0 + Duration::from_secs(200);
        let events = keeper.step(Pc::new().with_cable(A).all_to(A).snap(), at);
        assert!(matches!(events[0], Event::Arrived { after, .. } if after == Duration::from_secs(200)));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        // And once more half a minute later (it does that): still given back.
        let events = keeper.step(Pc::new().with_cable(A).role(0, &format!("{A}-play")).snap(), at + Duration::from_secs(30));
        assert_eq!(gives(&events), [(0, "speakers")]);
        assert_eq!(keeper.keep_of(A), Some(0));
    }

    #[test]
    fn a_role_goes_back_to_whoever_had_it_last_while_the_cable_was_on_its_way() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        // The speakers are the default when the cable is plugged in; while
        // Windows installs its driver the user puts on a headset.
        let headset = || Pc::new().with(device("headset"));
        let on_headset = |pc: Pc| [0, 1, 2].into_iter().fold(pc, |pc, slot| pc.role(slot, "headset"));
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        assert!(keeper.step(headset().snap(), at(20)).is_empty());
        assert!(keeper.step(on_headset(headset()).snap(), at(40)).is_empty());
        let events = keeper.step(headset().with_cable(A).all_to(A).snap(), at(120));
        assert_eq!(owned(gives(&events)), all_back("headset", "mic"));
        // It is taken off and Windows goes back to the speakers; the cable,
        // given the role later in its first minute, hands it to them.
        assert!(gives(&keeper.step(on_headset(headset().with_cable(A)).snap(), at(121))).is_empty());
        assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(130))).is_empty());
        let play = format!("{A}-play");
        assert_eq!(gives(&keeper.step(Pc::new().with_cable(A).role(0, &play).snap(), at(140))), [(0, "speakers")]);

        // The headset was the default, and is gone before the cable comes.
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &on_headset(headset()).snap(), t0);
        assert!(keeper.step(on_headset(headset()).snap(), at(20)).is_empty());
        assert!(keeper.step(Pc::new().snap(), at(40)).is_empty());
        let events = keeper.step(Pc::new().with_cable(A).all_to(A).snap(), at(120));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        assert!(!events.iter().any(|event| matches!(event, Event::Fell { .. })));
    }

    /// The headset is the default when a cable is plugged in, and is gone
    /// before it comes: Windows chooses the speakers, the cable takes the
    /// roles, and the speakers are given them.
    fn speakers_stand_in_for_a_headset(t0: Instant) -> Keeper {
        let at = |second| t0 + Duration::from_secs(second);
        let headset = [0, 1, 2].into_iter().fold(Pc::new().with(device("headset")), |pc, slot| pc.role(slot, "headset"));
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &headset.snap(), t0);
        assert!(keeper.step(headset.snap(), at(1)).is_empty());
        assert!(keeper.step(Pc::new().snap(), at(2)).is_empty());
        let events = keeper.step(Pc::new().with_cable(A).all_to(A).snap(), at(4));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(5))).is_empty());
        keeper
    }

    #[test]
    fn a_headset_gone_while_a_cable_came_has_its_roles_back_when_it_returns() {
        let t0 = Instant::now();
        let back = || Pc::new().with_cable(A).with(device("headset"));
        // In the cable's first minute, and long after it.
        for second in [20, 4000] {
            let mut keeper = speakers_stand_in_for_a_headset(t0);
            let at = |later: u64| t0 + Duration::from_secs(second + later);
            assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(0))).is_empty());
            let events = keeper.step(back().snap(), at(1));
            assert_eq!(gives(&events), [(0, "headset"), (1, "headset"), (2, "headset")]);
            // Once it has them, what the user does with them is the user's.
            let has_them = [0, 1, 2].into_iter().fold(back(), |pc, slot| pc.role(slot, "headset"));
            assert!(gives(&keeper.step(has_them.snap(), at(2))).is_empty());
            assert!(gives(&keeper.step(back().snap(), at(3))).is_empty());
        }
    }

    #[test]
    fn a_role_windows_refuses_a_headset_just_back_is_given_again_but_not_for_ever() {
        let t0 = Instant::now();
        let mut keeper = speakers_stand_in_for_a_headset(t0);
        let back = Pc::new().with_cable(A).with(device("headset"));
        let given = |second| gives(&keeper.step(back.snap(), t0 + Duration::from_secs(second))).len();
        assert_eq!((20..26).map(given).collect::<Vec<_>>(), [3, 3, 3, 0, 0, 0]);
        // Looked at much oftener, a cable having just come or Windows telling
        // of one change after another, it is given no oftener.
        let mut keeper = speakers_stand_in_for_a_headset(t0);
        let given = |look: &u32| !gives(&keeper.step(back.snap(), t0 + Duration::from_secs(20) + QUICK * *look)).is_empty();
        assert_eq!((0..100).filter(given).collect::<Vec<_>>(), [0, 20, 40]);
    }

    #[test]
    fn a_role_still_to_be_given_to_a_headset_just_back_has_windows_looked_at_again() {
        let t0 = Instant::now();
        let back = Pc::new().with_cable(A).with(device("headset"));
        let off = Pc::new().with_cable(A);
        let at = |second: u64| t0 + Duration::from_secs(4000 + second);
        // Plugged in again, as is due, and long settled: no look is due for
        // the cable itself.
        let settled = || {
            let mut keeper = speakers_stand_in_for_a_headset(t0);
            keeper.replugging(A, t0 + Duration::from_secs(6));
            keeper.step(off.snap(), t0 + Duration::from_secs(7));
            keeper.step(off.snap(), at(0));
            assert_eq!(keeper.next_look(at(0)), None);
            keeper
        };
        let mut keeper = settled();
        for second in 1..=3 {
            assert_eq!(gives(&keeper.step(back.snap(), at(second))).len(), 3);
            assert_eq!(keeper.next_look(at(second)), Some(SLOW));
        }
        assert!(gives(&keeper.step(back.snap(), at(4))).is_empty());
        assert_eq!(keeper.next_look(at(4)), None);
        // Gone again after the first try: not looked for, and once more back
        // it is given its roles as at first.
        let mut keeper = settled();
        keeper.step(back.snap(), at(1));
        assert!(gives(&keeper.step(off.snap(), at(2))).is_empty());
        assert_eq!(keeper.next_look(at(2)), None);
        let given = |second| gives(&keeper.step(back.snap(), at(second))).len();
        assert_eq!((3..8).map(given).collect::<Vec<_>>(), [3, 3, 3, 0, 0]);
    }

    #[test]
    fn speakers_picked_by_hand_while_the_headset_was_off_keep_the_roles() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let play = format!("{A}-play");
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &on(Pc::new(), "headset").snap(), t0);
        for second in [1, 100] {
            keeper.step(on(Pc::new().with_cable(A), "headset").snap(), at(second));
        }
        // The headset goes off and Windows falls back to the cable: nothing
        // is heard, and the user picks the speakers.
        let fallen = [0, 1, 2].into_iter().fold(Pc::new().with_cable(A), |pc, slot| pc.role(slot, &play));
        assert!(gives(&keeper.step(fallen.snap(), at(300))).is_empty());
        assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(310))).is_empty());
        // Another cable comes and takes everything: the speakers have it
        // back, and keep it when the headset is on again.
        keeper.plugging(B, 0, &Pc::new().with_cable(A).snap(), at(400));
        let both = || Pc::new().with_cable(A).with_cable(B);
        assert_eq!(owned(gives(&keeper.step(both().all_to(B).snap(), at(402)))), all_back("speakers", "mic"));
        assert!(gives(&keeper.step(both().snap(), at(403))).is_empty());
        assert!(gives(&keeper.step(both().with(device("headset")).snap(), at(600))).is_empty());
    }

    #[test]
    fn what_the_user_chose_while_there_was_no_cable_stands() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &on(Pc::new(), "headset").snap(), t0);
        keeper.step(on(Pc::new().with_cable(A), "headset").snap(), at(1));
        // The headset goes off and the speakers have its roles. Then the
        // cable is switched off, and nobody looks any more: the headset may
        // well have been on again, and the speakers chosen all the same.
        keeper.step(Pc::new().with_cable(A).snap(), at(300));
        keeper.forget(A, at(310));
        keeper.plugging(B, 0, &Pc::new().snap(), at(4000));
        let events = keeper.step(Pc::new().with_cable(B).all_to(B).snap(), at(4002));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        assert!(gives(&keeper.step(Pc::new().with_cable(B).snap(), at(4003))).is_empty());
        assert!(gives(&keeper.step(Pc::new().with_cable(B).with(device("headset")).snap(), at(4100))).is_empty());
    }

    /// The computer with one more device, `id`, that has every playback role.
    fn on(pc: Pc, id: &str) -> Pc {
        [0, 1, 2].into_iter().fold(pc.with(device(id)), |pc, slot| pc.role(slot, id))
    }

    #[test]
    fn a_headset_back_without_its_roles_is_not_given_them_by_the_next_cable() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &on(Pc::new(), "headset").snap(), t0);
        keeper.step(on(Pc::new().with_cable(A), "headset").snap(), at(1));
        // Off, and the speakers chosen meanwhile, by hand or by a program:
        // back, it is left without the roles, and so it is for an hour.
        keeper.step(Pc::new().with_cable(A).snap(), at(300));
        let back = || Pc::new().with_cable(A).with(device("headset"));
        assert!(gives(&keeper.step(back().snap(), at(400))).is_empty());
        // Another cable comes and takes everything: the speakers get it back.
        keeper.plugging(B, 0, &back().snap(), at(4000));
        let events = keeper.step(back().with_cable(B).all_to(B).snap(), at(4002));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        assert!(gives(&keeper.step(back().with_cable(B).snap(), at(4003))).is_empty());
    }

    #[test]
    fn a_headset_is_remembered_while_the_only_cable_is_renamed() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        // Its new name makes the cable new to Windows: another serial.
        let renamed = |back_already: bool| {
            let mut keeper = Keeper::default();
            keeper.plugging(A, 0, &on(Pc::new(), "headset").snap(), t0);
            keeper.step(on(Pc::new().with_cable(A), "headset").snap(), at(1));
            keeper.step(Pc::new().with_cable(A).snap(), at(300));
            keeper.forget(A, at(590));
            let before = if back_already { Pc::new().with(device("headset")) } else { Pc::new() };
            keeper.plugging(B, 0, &before.snap(), at(600));
            keeper
        };
        let mut keeper = renamed(false);
        let events = keeper.step(Pc::new().with_cable(B).all_to(B).snap(), at(602));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        assert!(gives(&keeper.step(Pc::new().with_cable(B).snap(), at(603))).is_empty());
        let events = keeper.step(Pc::new().with_cable(B).with(device("headset")).snap(), at(900));
        assert_eq!(gives(&events), [(0, "headset"), (1, "headset"), (2, "headset")]);
        // Back before the cable is plugged in, and without its roles: that
        // is how things stood, and how they stay.
        let mut keeper = renamed(true);
        let back = || Pc::new().with_cable(B).with(device("headset"));
        assert_eq!(owned(gives(&keeper.step(back().all_to(B).snap(), at(602)))), all_back("speakers", "mic"));
        assert!(gives(&keeper.step(back().snap(), at(603))).is_empty());
    }

    #[test]
    fn a_headset_has_its_roles_back_also_when_its_stand_in_was_away_for_a_while() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let play = format!("{A}-play");
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &on(Pc::new(), "headset").snap(), t0);
        keeper.step(on(Pc::new().with_cable(A), "headset").snap(), at(1));
        keeper.step(Pc::new().with_cable(A).snap(), at(300));
        // The speakers go too (a monitor asleep): only the cable is left.
        let alone = [0, 1, 2].into_iter().fold(Pc::new().with_cable(A).without("speakers"), |pc, slot| pc.role(slot, &play));
        assert!(gives(&keeper.step(alone.snap(), at(400))).is_empty());
        // They are back, and given what they had; then the headset is.
        let speakers = [0, 1, 2].into_iter().fold(Pc::new().with_cable(A), |pc, slot| pc.role(slot, &play));
        assert_eq!(gives(&keeper.step(speakers.snap(), at(500))), [(0, "speakers"), (1, "speakers"), (2, "speakers")]);
        assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(501))).is_empty());
        let events = keeper.step(Pc::new().with_cable(A).with(device("headset")).snap(), at(600));
        assert_eq!(gives(&events), [(0, "headset"), (1, "headset"), (2, "headset")]);
    }

    #[test]
    fn a_device_chosen_while_the_headset_was_gone_keeps_the_roles() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let mut keeper = speakers_stand_in_for_a_headset(t0);
        let on_monitor = |pc: Pc| [0, 1, 2].into_iter().fold(pc.with(device("monitor")), |pc, slot| pc.role(slot, "monitor"));
        assert!(gives(&keeper.step(on_monitor(Pc::new().with_cable(A)).snap(), at(30))).is_empty());
        assert!(gives(&keeper.step(on_monitor(Pc::new().with_cable(A).with(device("headset"))).snap(), at(40))).is_empty());
        // Nor is anything given where the cable took nothing: Windows gives
        // the headset its roles back by itself.
        let headset = || [0, 1, 2].into_iter().fold(Pc::new().with(device("headset")), |pc, slot| pc.role(slot, "headset"));
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &headset().snap(), t0);
        assert!(gives(&keeper.step(Pc::new().snap(), at(2))).is_empty());
        assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(4))).is_empty());
        assert!(gives(&keeper.step(headset().with_cable(A).snap(), at(20))).is_empty());
    }

    #[test]
    fn a_role_the_user_gave_another_cable_meanwhile_goes_back_to_that_cable() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        let both = || Pc::new().with_cable(A);
        let play = format!("{A}-play");
        assert!(gives(&keeper.step(both().snap(), at(1))).is_empty());
        assert!(gives(&keeper.step(both().snap(), at(70))).is_empty());
        // The second cable's driver takes its time; the user makes the first
        // one the default meanwhile, and that stays so.
        keeper.plugging(B, 0, &both().snap(), at(100));
        let events = keeper.step(both().role(0, &play).role(1, &play).snap(), at(130));
        assert_eq!(events.iter().filter(|event| matches!(event, Event::Recorded { serial, .. } if serial == A)).count(), 2);
        let events = keeper.step(both().with_cable(B).all_to(B).snap(), at(200));
        assert_eq!(gives(&events), [(0, &*play), (1, &*play), (2, "speakers"), (3, "mic"), (4, "mic"), (5, "mic")]);
        assert!(!events.iter().any(|event| matches!(event, Event::Dropped { .. })));
        assert_eq!((keeper.keep_of(A), keeper.keep_of(B)), (Some(0b11), Some(0)));
    }

    #[test]
    fn a_look_that_saw_nothing_before_plugging_in_is_made_good_by_the_next() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Snapshot::default(), t0);
        assert!(keeper.step(Pc::new().snap(), t0 + Duration::from_millis(200)).is_empty());
        let events = keeper.step(Pc::new().with_cable(A).all_to(A).snap(), t0 + Duration::from_millis(900));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
    }

    #[test]
    fn a_role_the_user_takes_from_a_cable_in_its_first_minute_is_let_go_of() {
        let t0 = Instant::now();
        let at = |second| t0 + Duration::from_secs(second);
        let play = format!("{A}-play");
        let its_own = || Pc::new().with_cable(A).role(0, &play).role(1, &play);
        let start = || {
            let mut keeper = Keeper::default();
            keeper.plugging(A, 0b11, &Pc::new().snap(), t0);
            assert!(gives(&keeper.step(its_own().snap(), at(1))).is_empty());
            assert!(gives(&keeper.step(its_own().snap(), at(10))).is_empty());
            keeper
        };
        // In the sound settings: the user's doing.
        let mut keeper = start();
        let events = keeper.step(Pc::new().with_cable(A).snap_choosing(), at(20));
        assert_eq!(events.iter().filter(|event| matches!(event, Event::Dropped { to, .. } if to == "speakers")).count(), 2);
        assert_eq!(keeper.keep_of(A), Some(0));
        // With another window in front it may be Windows', and is waited
        // with until the cable has settled.
        let mut keeper = start();
        assert!(keeper.step(Pc::new().with_cable(A).snap(), at(20)).is_empty());
        assert_eq!(keeper.keep_of(A), Some(0b11));
        // Not yet given what is its own, it has nothing to be taken from it.
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0b11, &Pc::new().snap(), t0);
        assert!(gives(&keeper.step(Pc::new().with_cable(A).snap(), at(1))).is_empty());
        assert!(keeper.step(Pc::new().with_cable(A).snap_choosing(), at(20)).is_empty());
        assert_eq!(keeper.keep_of(A), Some(0b11));
        // Nor is it the user's doing when another cable comes and Windows
        // gives that one everything while the sound settings are open.
        let mut keeper = start();
        keeper.plugging(B, 0, &its_own().snap(), at(15));
        let events = keeper.step(its_own().with_cable(B).all_to(B).snap_choosing(), at(20));
        assert_eq!(&gives(&events)[..2], [(0, &*play), (1, &*play)]);
        assert_eq!(keeper.keep_of(A), Some(0b11));
    }

    #[test]
    fn a_cable_not_named_yet_is_known_as_the_one_arriving() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        let unnamed = Endpoint { id: "new-play".into(), name: "new".into(), kind: Kind::CableNotYet, hardware: String::new() };
        let events = keeper.step(Pc::new().with(unnamed).role(0, "new-play").snap(), t0 + Duration::from_millis(300));
        assert_eq!(gives(&events), [(0, "speakers")]);
    }

    #[test]
    fn the_user_making_a_settled_cable_the_default_is_recorded() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        let pc = Pc::new().with_cable(A);
        keeper.step(pc.snap(), t0 + Duration::from_secs(1));
        let settled = t0 + Duration::from_secs(1) + SETTLE;
        assert!(keeper.step(pc.snap(), settled).is_empty());
        assert_eq!(keeper.next_look(settled), None);
        // In the sound settings: the cable's microphone for calls.
        let rec = format!("{A}-rec");
        let events = keeper.step(Pc::new().with_cable(A).role(5, &rec).snap(), settled + Duration::from_secs(5));
        assert_eq!(events, [Event::Recorded { serial: A.into(), slot: 5, from: "mic".into() }]);
        assert_eq!(keeper.keep_of(A), Some(1 << 5));
        // Taken away again in the same settings: forgotten.
        let events = keeper.step(Pc::new().with_cable(A).snap(), settled + Duration::from_secs(9));
        assert_eq!(events, [Event::Dropped { serial: A.into(), slot: 5, to: "mic".into() }]);
        assert_eq!(keeper.keep_of(A), Some(0));
    }

    #[test]
    fn a_cable_chosen_in_the_sound_settings_in_its_first_minute_stays_chosen() {
        let t0 = Instant::now();
        let play = format!("{A}-play");
        let chosen = || Pc::new().with_cable(A).role(0, &play).role(1, &play);
        let after = |seconds: u64| {
            let mut keeper = Keeper::default();
            keeper.plugging(A, 0, &Pc::new().snap(), t0);
            keeper.step(Pc::new().with_cable(A).snap(), t0);
            (keeper, t0 + Duration::from_secs(seconds))
        };
        // Windows hands its roles out in the first seconds, whatever is open.
        let (mut keeper, at) = after(1);
        assert_eq!(gives(&keeper.step(chosen().snap_choosing(), at)), [(0, "speakers"), (1, "speakers")]);
        assert_eq!(keeper.keep_of(A), Some(0));
        // Later in the minute it is the user, if the settings are in front.
        let (mut keeper, at) = after(20);
        let events = keeper.step(chosen().snap_choosing(), at);
        assert_eq!(events, [0, 1].map(|slot| Event::Recorded { serial: A.into(), slot, from: "speakers".into() }));
        assert_eq!(keeper.keep_of(A), Some(0b11));
        assert!(keeper.replug_due(at + Duration::from_secs(5)).is_empty());
        // And nothing more happens to it, the settings closed.
        assert!(keeper.step(chosen().snap(), at + Duration::from_secs(1)).is_empty());
        assert!(keeper.step(chosen().snap(), at + SETTLE).is_empty());
        // Without them it is taken to be Windows, as ever.
        let (mut keeper, at) = after(20);
        assert_eq!(gives(&keeper.step(chosen().snap(), at)), [(0, "speakers"), (1, "speakers")]);
        // Nor is it a choice when the default was unplugged just then.
        let (mut keeper, at) = after(20);
        let events = keeper.step(chosen().without("speakers").role(2, &play).snap_choosing(), at);
        assert!(events.iter().all(|event| matches!(event, Event::Fell { .. })), "{events:?}");
        assert_eq!(keeper.keep_of(A), Some(0));
    }

    #[test]
    fn a_role_nobody_holds_for_a_moment_is_not_let_go_of() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        let play = format!("{A}-play");
        let held = || Pc::new().with_cable(A).role(0, &play);
        keeper.plugging(A, 1, &Pc::new().snap(), t0);
        keeper.step(held().snap(), t0 + Duration::from_secs(1));
        let settled = t0 + Duration::from_secs(2) + SETTLE;
        assert!(keeper.step(held().snap(), settled).is_empty());
        // The audio service starts again: no devices, nobody the default.
        for n in 1..4 {
            assert!(keeper.step(Snapshot::default(), settled + Duration::from_secs(n)).is_empty());
        }
        assert!(keeper.step(held().snap(), settled + Duration::from_secs(4)).is_empty());
        assert_eq!(keeper.keep_of(A), Some(1));
        // Given to another device, it is let go of as before.
        let events = keeper.step(Pc::new().with_cable(A).snap(), settled + Duration::from_secs(5));
        assert_eq!(events, [Event::Dropped { serial: A.into(), slot: 0, to: "speakers".into() }]);
    }

    #[test]
    fn a_cable_with_one_side_switched_off_in_windows_arrives_and_settles() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        let rec = format!("{A}-rec");
        let half = |pc: Pc| Snapshot { off: vec![cable(&rec, A)], ..pc.without(&rec).snap() };
        let events = keeper.step(half(Pc::new().with_cable(A)), t0 + Duration::from_secs(1));
        assert!(matches!(&events[..], [Event::Arrived { .. }]));
        assert!(keeper.has_arrived(A));
        // Settled, it can be made the default like any other.
        let settled = t0 + Duration::from_secs(1) + SETTLE;
        assert!(keeper.step(half(Pc::new().with_cable(A)), settled).is_empty());
        let events = keeper.step(half(Pc::new().with_cable(A).role(0, &format!("{A}-play"))), settled + Duration::from_secs(1));
        assert_eq!(events, [Event::Recorded { serial: A.into(), slot: 0, from: "speakers".into() }]);
    }

    #[test]
    fn a_role_the_cable_gets_because_the_default_was_unplugged_is_not_the_users() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        let pc = || Pc::new().with(device("headset")).role(0, "headset").role(1, "headset").role(2, "headset");
        keeper.plugging(A, 0, &pc().snap(), t0);
        keeper.step(pc().with_cable(A).snap(), t0 + Duration::from_secs(1));
        let settled = t0 + Duration::from_secs(2) + SETTLE;
        keeper.step(pc().with_cable(A).snap(), settled);
        // The headset is unplugged; Windows picks the cable to play on.
        let play = format!("{A}-play");
        let gone = || Pc::new().with_cable(A).role(0, &play).role(1, &play).role(2, "speakers");
        let events = keeper.step(gone().snap(), settled + Duration::from_secs(1));
        assert_eq!(
            events,
            [0, 1].map(|slot| Event::Fell { serial: A.into(), slot, from: Some("headset".into()) })
        );
        assert_eq!(keeper.keep_of(A), Some(0));
        // Nothing to do while it is away.
        assert!(keeper.step(gone().snap(), settled + Duration::from_secs(2)).is_empty());
        // It is back: it gets its roles again.
        let back = gone().with(device("headset"));
        let events = keeper.step(back.snap(), settled + Duration::from_secs(3));
        assert_eq!(gives(&events), [(0, "headset"), (1, "headset")]);
        assert!(events.iter().all(|event| matches!(event, Event::GiveBack { returned: true, .. })));
        assert_eq!(keeper.keep_of(A), Some(0));
    }

    #[test]
    fn a_default_unplugged_while_the_cable_arrives_is_waited_for() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        let before = Pc::new().with(device("headset")).role(0, "headset");
        keeper.plugging(A, 0, &before.snap(), t0);
        let play = format!("{A}-play");
        let events = keeper.step(Pc::new().with_cable(A).role(0, &play).snap(), t0 + Duration::from_secs(1));
        assert!(events.contains(&Event::Fell { serial: A.into(), slot: 0, from: Some("headset".into()) }));
        assert!(gives(&events).is_empty());
        let events = keeper.step(Pc::new().with_cable(A).with(device("headset")).role(0, &play).snap(), t0 + Duration::from_secs(90));
        assert_eq!(gives(&events), [(0, "headset")]);
    }

    #[test]
    fn with_nothing_of_that_kind_there_the_cable_is_left_with_it_and_not_recorded() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        // No microphone at all on this computer.
        let mut bare = Pc::new().without("mic");
        for slot in 3..ROLES {
            bare.holders[slot] = None;
        }
        keeper.plugging(A, 0, &bare.snap(), t0);
        let rec = format!("{A}-rec");
        let mut with = Pc { live: bare.live.clone(), holders: bare.holders.clone() }.with_cable(A);
        for slot in 3..ROLES {
            with = with.role(slot, &rec);
        }
        let events = keeper.step(with.snap(), t0 + Duration::from_secs(1));
        assert!(gives(&events).is_empty());
        assert_eq!(events.iter().filter(|event| matches!(event, Event::Fell { from: None, .. })).count(), 3);
        keeper.step(with.snap(), t0 + Duration::from_secs(2) + SETTLE);
        assert_eq!(keeper.keep_of(A), Some(0));
    }

    #[test]
    fn two_cables_one_after_the_other_never_give_a_role_to_each_other() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        // A is slow: its plugging in is over before its endpoints come.
        keeper.step(Pc::new().snap(), t0 + Duration::from_secs(10));
        // B is plugged in; just then A arrives and takes everything.
        let a_has_all = Pc::new().with_cable(A).all_to(A);
        keeper.plugging(B, 0, &a_has_all.snap(), t0 + Duration::from_secs(11));
        let events = keeper.step(a_has_all.with_cable(B).snap(), t0 + Duration::from_secs(11));
        // Back to the speakers and the microphone, not to A.
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
        // B arrives and takes everything again: the same.
        let b_has_all = Pc::new().with_cable(A).with_cable(B).all_to(B);
        let events = keeper.step(b_has_all.snap(), t0 + Duration::from_secs(12));
        assert_eq!(owned(gives(&events)), all_back("speakers", "mic"));
    }

    #[test]
    fn a_role_kept_across_a_restart_stays_and_is_what_the_next_cable_gives_back_to() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        // The user made A the default playback device last time.
        keeper.plugging(A, 0b11, &Pc::new().snap(), t0);
        let play = format!("{A}-play");
        let a_back = Pc::new().with_cable(A).role(0, &play).role(1, &play);
        let events = keeper.step(a_back.snap(), t0 + Duration::from_secs(1));
        assert!(gives(&events).is_empty());
        let settled = t0 + Duration::from_secs(2) + SETTLE;
        assert!(keeper.step(a_back.snap(), settled).is_empty());
        assert_eq!(keeper.keep_of(A), Some(0b11));
        // B arrives and Windows gives it A's role: it goes back to A.
        keeper.plugging(B, 0, &a_back.snap(), settled);
        let b_play = format!("{B}-play");
        let b_took = a_back.with_cable(B).role(0, &b_play);
        let events = keeper.step(b_took.snap(), settled + Duration::from_secs(1));
        assert_eq!(gives(&events), [(0, play.as_str())]);
        assert_eq!(keeper.keep_of(A), Some(0b11));
    }

    #[test]
    fn a_kept_role_not_back_once_settled_is_let_go_of_but_not_while_arriving() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 1, &Pc::new().snap(), t0);
        // Not there yet: nothing is let go of.
        assert!(keeper.step(Pc::new().snap(), t0 + Duration::from_secs(30)).is_empty());
        keeper.step(Pc::new().with_cable(A).snap(), t0 + Duration::from_secs(31));
        assert_eq!(keeper.keep_of(A), Some(1));
        let at = t0 + Duration::from_secs(31) + SETTLE;
        // Looked at once more when it settles.
        assert!(keeper.next_look(at - Duration::from_secs(1)).is_some());
        let events = keeper.step(Pc::new().with_cable(A).snap(), at);
        assert_eq!(events, [Event::Dropped { serial: A.into(), slot: 0, to: "speakers".into() }]);
        assert_eq!(keeper.next_look(at), None);
    }

    #[test]
    fn a_role_moving_between_two_settled_cables_by_hand_is_recorded() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        let (a_play, b_play) = (format!("{A}-play"), format!("{B}-play"));
        let both = || Pc::new().with_cable(A).with_cable(B);
        keeper.plugging(A, 1, &Pc::new().snap(), t0);
        keeper.plugging(B, 0, &Pc::new().with_cable(A).role(0, &a_play).snap(), t0);
        keeper.step(both().role(0, &a_play).snap(), t0 + Duration::from_secs(1));
        keeper.step(both().role(0, &a_play).snap(), t0 + Duration::from_secs(2) + SETTLE);
        let events = keeper.step(both().role(0, &b_play).snap(), t0 + Duration::from_secs(3) + SETTLE);
        assert!(events.contains(&Event::Recorded { serial: B.into(), slot: 0, from: a_play.clone() }));
        assert!(events.contains(&Event::Dropped { serial: A.into(), slot: 0, to: b_play.clone() }));
    }

    #[test]
    fn a_settled_cable_left_with_a_role_when_another_cable_goes_does_not_record_it() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        let (a_play, b_play) = (format!("{A}-play"), format!("{B}-play"));
        // A plays by the user's choice; B is there too.
        keeper.plugging(A, 1, &Pc::new().snap(), t0);
        keeper.plugging(B, 0, &Pc::new().with_cable(A).role(0, &a_play).snap(), t0);
        let both = || Pc::new().with_cable(A).with_cable(B);
        keeper.step(both().role(0, &a_play).snap(), t0 + Duration::from_secs(1));
        keeper.step(both().role(0, &a_play).snap(), t0 + Duration::from_secs(2) + SETTLE);
        // A is switched off; Windows moves its role to B.
        keeper.forget(A, t0 + Duration::from_secs(3) + SETTLE);
        let events = keeper.step(Pc::new().with_cable(B).role(0, &b_play).snap(), t0 + Duration::from_secs(3) + SETTLE);
        assert!(matches!(&events[..], [Event::Fell { slot: 0, .. }]));
        assert_eq!(keeper.keep_of(B), Some(0));
    }

    #[test]
    fn a_cable_windows_made_a_default_is_plugged_in_again_once() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        let at = t0 + Duration::from_millis(800);
        keeper.step(Pc::new().with_cable(A).all_to(A).snap(), at);
        // Not while the roles are still being given back.
        assert!(keeper.replug_due(at).is_empty());
        let settled = Pc::new().with_cable(A);
        keeper.step(settled.snap(), at + Duration::from_millis(500));
        assert!(keeper.replug_due(at + Duration::from_millis(500)).is_empty());
        assert!(keeper.next_look(at + Duration::from_millis(500)).is_some());
        let due = at + REPLUG_AFTER;
        assert_eq!(keeper.replug_due(due), [A]);
        // Plugged in again: Windows knows it now and hands it nothing.
        keeper.replugging(A, due);
        assert!(keeper.replug_due(due).is_empty());
        assert!(keeper.step(Pc::new().snap(), due + Duration::from_millis(100)).is_empty());
        let events = keeper.step(settled.snap(), due + Duration::from_secs(1));
        assert!(matches!(&events[..], [Event::Arrived { .. }]));
        assert!(keeper.is_arriving(A, due + Duration::from_secs(1)));
        assert!(keeper.replug_due(due + Duration::from_secs(30)).is_empty());
        // Watched as before after it.
        let events = keeper.step(Pc::new().with_cable(A).role(0, &format!("{A}-play")).snap(), due + Duration::from_secs(20));
        assert!(events.contains(&Event::TakenAgain { serial: A.into() }));
        assert_eq!(gives(&events), [(0, "speakers")]);
    }

    #[test]
    fn a_second_arrival_given_roles_again_is_said_once_and_never_plugged_in_a_third_time() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        keeper.step(Pc::new().with_cable(A).all_to(A).snap(), t0 + Duration::from_secs(1));
        keeper.replugging(A, t0 + Duration::from_secs(3));
        let first = keeper_step_all(&mut keeper, t0 + Duration::from_millis(4000));
        assert_eq!(first.iter().filter(|event| matches!(event, Event::TakenAgain { .. })).count(), 1);
        assert_eq!(gives(&first).len(), ROLES);
        let second = keeper_step_all(&mut keeper, t0 + Duration::from_millis(4200));
        assert!(!second.iter().any(|event| matches!(event, Event::TakenAgain { .. })));
        assert!(keeper.replug_due(t0 + Duration::from_secs(30)).is_empty());
    }

    #[test]
    fn a_cable_plugged_in_again_gets_back_the_roles_the_user_had_given_it() {
        let t0 = Instant::now();
        let mut keeper = Keeper::default();
        // Renamed, the user's default for playback is new to Windows, which
        // hands it everything.
        keeper.plugging(A, 0b11, &Pc::new().snap(), t0);
        let at = t0 + Duration::from_secs(1);
        let events = keeper.step(Pc::new().with_cable(A).all_to(A).snap(), at);
        assert_eq!(gives(&events), [(2, "speakers"), (3, "mic"), (4, "mic"), (5, "mic")]);
        let play = format!("{A}-play");
        let kept = Pc::new().with_cable(A).role(0, &play).role(1, &play);
        keeper.step(kept.snap(), at + Duration::from_millis(500));
        let due = at + REPLUG_AFTER;
        assert_eq!(keeper.replug_due(due), [A]);
        // Out, and Windows gives its roles to the speakers.
        keeper.replugging(A, due);
        assert!(keeper.step(Pc::new().snap(), due + Duration::from_millis(100)).is_empty());
        keeper.replugging(A, due + Duration::from_millis(200));
        // Back, and Windows hands it nothing: it gets them from here, once.
        let back = due + Duration::from_secs(2);
        let events = keeper.step(Pc::new().with_cable(A).snap(), back);
        assert_eq!(gives(&events), [(0, play.as_str()), (1, play.as_str())]);
        assert!(keeper.step(kept.snap(), back + Duration::from_millis(50)).is_empty());
        assert!(keeper.step(kept.snap(), back + SETTLE).is_empty());
        assert_eq!(keeper.keep_of(A), Some(0b11));
        // The user taking it away after that is not argued with.
        let events = keeper.step(Pc::new().with_cable(A).snap(), back + SETTLE + Duration::from_secs(1));
        assert!(gives(&events).is_empty() && events.len() == 2, "{events:?}");
    }

    fn keeper_step_all(keeper: &mut Keeper, at: Instant) -> Vec<Event> {
        keeper.step(Pc::new().with_cable(A).all_to(A).snap(), at)
    }

    #[test]
    fn a_cable_windows_knows_or_one_given_only_its_own_roles_is_not_plugged_in_again() {
        let t0 = Instant::now();
        // Known to Windows: back with no role moved.
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0, &Pc::new().snap(), t0);
        keeper.step(Pc::new().with_cable(A).snap(), t0 + Duration::from_secs(1));
        assert!(keeper.replug_due(t0 + Duration::from_secs(5)).is_empty());
        // The user's own default: the roles it gets are its own.
        let mut keeper = Keeper::default();
        keeper.plugging(A, 0b11, &Pc::new().snap(), t0);
        let play = format!("{A}-play");
        keeper.step(Pc::new().with_cable(A).role(0, &play).role(1, &play).snap(), t0 + Duration::from_secs(1));
        assert!(keeper.replug_due(t0 + Duration::from_secs(5)).is_empty());
    }

    #[test]
    fn roles_are_named_in_words() {
        assert_eq!(roles_in_words(0), "none");
        assert_eq!(roles_in_words(4), "default communications playback device");
        assert_eq!(roles_in_words(0b1001), "default playback device, default recording device");
    }
}
