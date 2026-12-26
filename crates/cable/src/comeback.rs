//! A device plugged in again takes no "default device" role it did not have.
//!
//! Windows knows a USB device by the port it is in: a microphone moved to
//! another one is new to it, and Windows makes a new device the default. The
//! headphone socket of the microphone then has all the sound, though the
//! user had it on the speakers and touched nothing but the plug.
//!
//! So: when a device that was here and went away is here again, under
//! whatever id, and a role moves to it in the first seconds, the role goes
//! back to the one that had it. Not if the device held that role itself when
//! it went away; not if the user is choosing in Windows' sound settings
//! just then; and a device not seen before is left to Windows, for new
//! headphones are plugged in to be heard.
//!
//! The one it goes back to may itself stand in for a device that went away
//! (a screen with speakers, switched off). Given the role by name, it would
//! keep it for good in Windows' eyes: so the role goes on to that device
//! when it is here again.
//!
//! Nothing here talks to Windows; see `defaults` for that.

use std::time::{Duration, Instant};

use crate::roles::{Endpoint, HANDED_OUT, Kind, ROLES, Snapshot};

/// How long after a device is seen again a role moving to it is taken to be
/// Windows' doing.
const TAKES_WITHIN: Duration = Duration::from_secs(5);
/// A role is given back this many times at the most on one arrival, so as
/// not to fight whatever else gives it away.
const TRIES: u8 = 3;

/// A role to give back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Take {
    pub slot: usize,
    /// The device that has the role and is not to, by its name.
    pub by: String,
    /// The endpoint that had it.
    pub back_to: Endpoint,
}

/// A device that went away, and the roles it held then.
#[derive(Clone, Debug)]
struct Away {
    model: String,
    held: [bool; ROLES],
}

/// An endpoint of a device that is here again.
#[derive(Clone, Debug)]
struct Back {
    id: String,
    held: [bool; ROLES],
    at: Instant,
    tries: [u8; ROLES],
}

/// The devices that come and go, from one look at Windows to the next.
#[derive(Debug, Default)]
pub struct Comebacks {
    last: Option<Snapshot>,
    away: Vec<Away>,
    back: Vec<Back>,
    /// By role: whom the one that has it stands in for.
    missed: [Option<Missed>; ROLES],
}

/// A device that had a role when it went away.
#[derive(Clone, Debug)]
struct Missed {
    who: Endpoint,
    /// The one that has had the role since.
    stand_in: Option<String>,
    /// That one was given it here, by name: Windows will not take it back.
    given: bool,
    tries: u8,
}

impl Comebacks {
    /// Take in how things stand now (`now`, seen at `at`): returns the roles
    /// to give back. `chosen` tells whether the user gave a role (by bit) to
    /// the cable with a serial: only then does it go back to a cable.
    pub fn step(&mut self, now: &Snapshot, at: Instant, chosen: impl Fn(&str, usize) -> bool) -> Vec<Take> {
        let Some(last) = self.last.replace(now.clone()) else { return Vec::new() };
        for gone in last.live.iter().filter(|endpoint| !now.is_live(&endpoint.id)) {
            let Some(model) = model_of(gone) else { continue };
            // Its two endpoints go one after the other: what either held.
            let holds = |slot: usize| last.holders[slot].as_ref().is_some_and(|holder| holder.id == gone.id);
            let index = self.away.iter().position(|away| away.model == model).unwrap_or_else(|| {
                self.away.push(Away { model: model.clone(), held: [false; ROLES] });
                self.away.len() - 1
            });
            for (slot, held) in self.away[index].held.iter_mut().enumerate() {
                *held |= holds(slot);
            }
            self.back.retain(|back| back.id != gone.id);
        }
        self.back.retain(|back| at.saturating_duration_since(back.at) < TAKES_WITHIN);
        for come in now.live.iter().filter(|endpoint| !last.is_live(&endpoint.id)) {
            let Some(model) = model_of(come) else { continue };
            if let Some(away) = self.away.iter().find(|away| away.model == model) {
                self.back.push(Back { id: come.id.clone(), held: away.held, at, tries: [0; ROLES] });
            }
        }
        // Here again and past its first seconds: what it holds the next time
        // it goes is looked at anew.
        let back = &self.back;
        self.away.retain(|away| {
            let mut here = now.live.iter().filter(|endpoint| model_of(endpoint).as_ref() == Some(&away.model)).peekable();
            here.peek().is_none() || here.any(|endpoint| back.iter().any(|back| back.id == endpoint.id))
        });

        let mut takes = Vec::new();
        for slot in 0..ROLES {
            if let Some(take) = self.missed_is_back(slot, &last, now) {
                takes.push(take);
                continue;
            }
            let (Some(holder), Some(before)) = (&now.holders[slot], &last.holders[slot]) else { continue };
            if holder.id == before.id || !now.is_live(&before.id) {
                continue;
            }
            let theirs = match &before.kind {
                Kind::Device => true,
                Kind::Cable(serial) => chosen(serial, slot),
                Kind::CableNotYet => false,
            };
            let Some(back) = self.back.iter_mut().find(|back| back.id == holder.id) else { continue };
            let by_hand = now.choosing && at.saturating_duration_since(back.at) >= HANDED_OUT;
            if theirs && !back.held[slot] && !by_hand && back.tries[slot] < TRIES {
                back.tries[slot] += 1;
                takes.push(Take { slot, by: holder.name.clone(), back_to: before.clone() });
            }
        }
        takes
    }

    /// Follow whom the holder of role `slot` stands in for; the role to give
    /// that one, if it is here again and will not get it from Windows.
    fn missed_is_back(&mut self, slot: usize, last: &Snapshot, now: &Snapshot) -> Option<Take> {
        let holder = now.holders[slot].as_ref();
        if let Some(gone) = last.holders[slot].as_ref().filter(|gone| gone.kind == Kind::Device && !now.is_live(&gone.id)) {
            // A stand-in gone too: the first one is still the one missed.
            let first = self.missed[slot].take().filter(|missed| missed.given && missed.stand_in.as_ref() == Some(&gone.id));
            let who = first.map_or_else(|| gone.clone(), |missed| missed.who);
            self.missed[slot] = Some(Missed { who, stand_in: None, given: false, tries: 0 });
        }
        let missed = self.missed[slot].as_mut()?;
        let holder = holder?;
        if missed.stand_in.is_none() {
            missed.stand_in = Some(holder.id.clone());
        }
        if missed.stand_in.as_ref() != Some(&holder.id) {
            // Another has it: one just back, from which it may be taken yet,
            // or one the user has chosen.
            if !self.back.iter().any(|back| back.id == holder.id) {
                self.missed[slot] = None;
            }
            return None;
        }
        if !now.is_live(&missed.who.id) {
            return None;
        }
        if !missed.given || missed.tries == TRIES {
            self.missed[slot] = None;
            return None;
        }
        missed.tries += 1;
        Some(Take { slot, by: holder.name.clone(), back_to: missed.who.clone() })
    }

    /// The role in `take` has been given back: it is with that endpoint now.
    pub fn given(&mut self, take: &Take) {
        match &mut self.missed[take.slot] {
            Some(missed) if missed.who.id == take.back_to.id => self.missed[take.slot] = None,
            Some(missed) if missed.stand_in.as_ref() == Some(&take.back_to.id) => missed.given = true,
            _ => {}
        }
        if let Some(last) = &mut self.last {
            last.holders[take.slot] = Some(take.back_to.clone());
        }
    }
}

/// What is the same about a USB device in whichever port it is: who made it
/// and which it is. `None` for a cable, and for what is not on USB: that
/// keeps its id.
fn model_of(endpoint: &Endpoint) -> Option<String> {
    if endpoint.kind != Kind::Device {
        return None;
    }
    let mut parts = endpoint.hardware.split('\\');
    if !parts.next()?.eq_ignore_ascii_case("USB") {
        return None;
    }
    let hardware = parts.next()?.to_ascii_uppercase();
    let model: Vec<&str> = hardware.split('&').take(2).collect();
    (model.len() == 2 && model[0].starts_with("VID_") && model[1].starts_with("PID_")).then(|| model.join("&"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(id: &str, hardware: &str) -> Endpoint {
        Endpoint { id: id.into(), name: id.into(), kind: Kind::Device, hardware: hardware.into() }
    }

    fn speakers() -> Endpoint {
        endpoint("speakers", "HDAUDIO\\FUNC_01&VEN_10EC\\5&1")
    }

    /// The microphone and its headphone socket, in port `port`.
    fn mic(port: u8) -> [Endpoint; 2] {
        let hardware = format!("USB\\VID_3142&PID_0031&MI_00\\{port}&abc");
        [endpoint(&format!("socket{port}"), &hardware), endpoint(&format!("mic{port}"), &hardware)]
    }

    fn cable() -> Endpoint {
        Endpoint { kind: Kind::Cable("LMX1".into()), ..endpoint("cable", "USB\\VID_1209&PID_0001&MI_00\\3&1") }
    }

    /// `play` has the playback roles, `rec` the recording ones.
    fn look(play: &Endpoint, rec: Option<&Endpoint>, live: &[&[Endpoint]]) -> Snapshot {
        let mut now = Snapshot { live: live.concat(), ..Snapshot::default() };
        for slot in 0..3 {
            now.holders[slot] = Some(play.clone());
            now.holders[slot + 3] = rec.cloned();
        }
        now
    }

    fn slots(takes: &[Take], to: &str) -> Vec<usize> {
        assert!(takes.iter().all(|take| take.back_to.id == to), "{takes:?}");
        takes.iter().map(|take| take.slot).collect()
    }

    fn secs(seconds: f32) -> Duration {
        Duration::from_secs_f32(seconds)
    }

    #[test]
    fn a_microphone_in_another_port_does_not_take_the_sound_from_the_speakers() {
        let t0 = Instant::now();
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let mut guard = Comebacks::default();
        let any = |_: &str, _: usize| true;
        assert!(guard.step(&look(&s[0], Some(&old[1]), &[&s, &old]), t0, any).is_empty());
        assert!(guard.step(&look(&s[0], None, &[&s]), t0 + secs(5.0), any).is_empty());
        // Back under a new id, with every role: playback goes back; what is
        // recorded from was this microphone before and is again.
        let takes = guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(15.0), any);
        assert_eq!(slots(&takes, "speakers"), [0, 1, 2]);
        takes.iter().for_each(|take| guard.given(take));
        assert!(guard.step(&look(&s[0], Some(&new[1]), &[&s, &new]), t0 + secs(15.2), any).is_empty());
        // Chosen by the user a minute later: his.
        assert!(guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(75.0), any).is_empty());
        // And from then on it is the default that comes back as one.
        assert!(guard.step(&look(&s[0], None, &[&s]), t0 + secs(100.0), any).is_empty());
        assert!(guard.step(&look(&old[0], Some(&old[1]), &[&s, &old]), t0 + secs(110.0), any).is_empty());
    }

    #[test]
    fn both_at_once_or_one_after_the_other_is_the_same() {
        let t0 = Instant::now();
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let any = |_: &str, _: usize| true;
        // Out and in between two looks.
        let mut guard = Comebacks::default();
        guard.step(&look(&s[0], Some(&old[1]), &[&s, &old]), t0, any);
        let takes = guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(1.0), any);
        assert_eq!(slots(&takes, "speakers"), [0, 1, 2]);
        // The socket is seen first and takes the roles a second later.
        let mut guard = Comebacks::default();
        guard.step(&look(&s[0], Some(&old[1]), &[&s, &old]), t0, any);
        guard.step(&look(&s[0], None, &[&s, &old[..1]]), t0 + secs(1.0), any);
        guard.step(&look(&s[0], None, &[&s]), t0 + secs(1.1), any);
        guard.step(&look(&s[0], None, &[&s, &new[..1]]), t0 + secs(9.0), any);
        let takes = guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(10.0), any);
        assert_eq!(slots(&takes, "speakers"), [0, 1, 2]);
    }

    #[test]
    fn a_socket_switched_off_in_windows_is_known_by_its_microphone() {
        // As it was in the old port: only the microphone's side was in use.
        // In another port Windows makes the socket anew, switched on.
        let t0 = Instant::now();
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let any = |_: &str, _: usize| true;
        let mut guard = Comebacks::default();
        guard.step(&look(&s[0], Some(&old[1]), &[&s, &old[1..]]), t0, any);
        guard.step(&look(&s[0], None, &[&s]), t0 + secs(1.0), any);
        let takes = guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(11.0), any);
        assert_eq!(slots(&takes, "speakers"), [0, 1, 2]);
    }

    #[test]
    fn what_was_on_the_device_stays_on_it() {
        let t0 = Instant::now();
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let any = |_: &str, _: usize| true;
        let mut guard = Comebacks::default();
        guard.step(&look(&old[0], Some(&old[1]), &[&s, &old]), t0, any);
        // Windows puts the speakers in its place meanwhile.
        guard.step(&look(&s[0], None, &[&s]), t0 + secs(5.0), any);
        assert!(guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(10.0), any).is_empty());
    }

    /// The sound was on a screen; it and the microphone go to sleep, the
    /// speakers stand in, and the microphone is back first.
    #[test]
    fn a_device_the_speakers_stand_in_for_has_the_sound_again() {
        let t0 = Instant::now();
        let screen = [endpoint("screen", "HDAUDIO\\FUNC_01&VEN_10DE\\5&2")];
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let any = |_: &str, _: usize| true;
        let asleep = |guard: &mut Comebacks| {
            guard.step(&look(&screen[0], None, &[&s, &screen, &old]), t0, any);
            guard.step(&look(&s[0], None, &[&s]), t0 + secs(1.0), any);
        };
        let mut guard = Comebacks::default();
        asleep(&mut guard);
        let takes = guard.step(&look(&new[0], None, &[&s, &new]), t0 + secs(10.0), any);
        assert_eq!(slots(&takes, "speakers"), [0, 1, 2]);
        takes.iter().for_each(|take| guard.given(take));
        assert!(guard.step(&look(&s[0], None, &[&s, &new]), t0 + secs(10.2), any).is_empty());
        let takes = guard.step(&look(&s[0], None, &[&s, &new, &screen]), t0 + secs(13.0), any);
        assert_eq!(slots(&takes, "screen"), [0, 1, 2]);
        takes.iter().for_each(|take| guard.given(take));
        assert!(guard.step(&look(&screen[0], None, &[&s, &new, &screen]), t0 + secs(13.2), any).is_empty());
        // From then on whatever the user chooses stands.
        assert!(guard.step(&look(&s[0], None, &[&s, &new, &screen]), t0 + secs(60.0), any).is_empty());

        // Nothing was given by name: Windows puts it right by itself, and
        // is not helped.
        let mut guard = Comebacks::default();
        asleep(&mut guard);
        assert!(guard.step(&look(&s[0], None, &[&s, &new]), t0 + secs(10.0), any).is_empty());
        assert!(guard.step(&look(&s[0], None, &[&s, &new, &screen]), t0 + secs(13.0), any).is_empty());

        // The user has chosen another meanwhile: the screen is not missed.
        let mut guard = Comebacks::default();
        asleep(&mut guard);
        let takes = guard.step(&look(&new[0], None, &[&s, &new]), t0 + secs(10.0), any);
        takes.iter().for_each(|take| guard.given(take));
        guard.step(&look(&s[0], None, &[&s, &new]), t0 + secs(10.2), any);
        guard.step(&look(&new[0], None, &[&s, &new]), t0 + secs(60.0), any);
        assert!(guard.step(&look(&new[0], None, &[&s, &new, &screen]), t0 + secs(90.0), any).is_empty());
        assert!(guard.step(&look(&s[0], None, &[&s, &new, &screen]), t0 + secs(95.0), any).is_empty());
    }

    #[test]
    fn a_new_device_and_the_user_choosing_are_left_alone() {
        let t0 = Instant::now();
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let any = |_: &str, _: usize| true;
        // Never seen before: new headphones are plugged in to be heard.
        let mut guard = Comebacks::default();
        guard.step(&look(&s[0], None, &[&s]), t0, any);
        assert!(guard.step(&look(&new[0], Some(&new[1]), &[&s, &new]), t0 + secs(1.0), any).is_empty());
        // Chosen in the sound settings, once Windows has done its own.
        let mut guard = Comebacks::default();
        guard.step(&look(&s[0], None, &[&s, &old]), t0, any);
        guard.step(&look(&s[0], None, &[&s]), t0 + secs(1.0), any);
        guard.step(&look(&s[0], None, &[&s, &new]), t0 + secs(2.0), any);
        let chosen = Snapshot { choosing: true, ..look(&new[0], None, &[&s, &new]) };
        assert!(guard.step(&chosen, t0 + secs(5.5), any).is_empty());
    }

    #[test]
    fn it_goes_back_to_a_cable_only_if_the_user_gave_it_that() {
        let t0 = Instant::now();
        let (c, old, new) = ([cable()], mic(1), mic(2));
        for (theirs, expected) in [(true, vec![0, 1, 2]), (false, vec![])] {
            let mut guard = Comebacks::default();
            let chosen = |serial: &str, _: usize| serial == "LMX1" && theirs;
            guard.step(&look(&c[0], None, &[&c, &old]), t0, chosen);
            guard.step(&look(&c[0], None, &[&c]), t0 + secs(1.0), chosen);
            let takes = guard.step(&look(&new[0], None, &[&c, &new]), t0 + secs(2.0), chosen);
            assert_eq!(slots(&takes, "cable"), expected);
        }
    }

    #[test]
    fn it_is_not_fought_over_for_ever() {
        let t0 = Instant::now();
        let (s, old, new) = ([speakers()], mic(1), mic(2));
        let any = |_: &str, _: usize| true;
        let mut guard = Comebacks::default();
        guard.step(&look(&s[0], None, &[&s, &old]), t0, any);
        guard.step(&look(&s[0], None, &[&s]), t0 + secs(1.0), any);
        let mut given = 0;
        for turn in 0..20 {
            let takes = guard.step(&look(&new[0], None, &[&s, &new]), t0 + secs(2.0 + turn as f32 * 0.1), any);
            takes.iter().for_each(|take| guard.given(take));
            given += takes.len();
        }
        assert_eq!(given, 3 * TRIES as usize);
    }
}
