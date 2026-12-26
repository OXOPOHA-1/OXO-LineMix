//! Everything that is remembered between runs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use linemix_engine::fx::{Pad, PadKey};
use linemix_engine::{ChainSpec, ChannelMode, DEFAULT_LATENCY_MS, Effect, EqSpec, Id, SinkKind, Slot, SlotKeyMode, SourceKind};
use serde::{Deserialize, Serialize};

use crate::keys::Combo;

/// What a hotkey does to the thing it is attached to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyMode {
    /// Each press switches between on and muted.
    #[default]
    Toggle,
    /// Passes audio only while the key is held (push-to-talk).
    HoldOn,
    /// Muted only while the key is held (push-to-mute, "cough button").
    HoldOff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub combo: Combo,
    #[serde(default)]
    pub mode: HotkeyMode,
    /// The key belongs to LineMix alone: Windows and other programs do not
    /// get it (see `hotkeys::Interceptor`). It is a property of the key, so
    /// every hotkey on the same combination carries the same value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub block: bool,
    /// A short sound answers the key on the listening device: one for on,
    /// another for off (see `Settings::cue_style`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cue: bool,
}

/// The device a source or output was made for on another computer, for one
/// that came in a file and found no device here (see `share`). Its card says
/// so and offers a choice; a device by this name is taken as soon as one
/// appears (a cable being plugged in, a headset being connected).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Awaited {
    /// Full name, e.g. "Speakers (Realtek(R) Audio)".
    pub name: String,
    /// Adapter part, e.g. "Realtek(R) Audio"; a virtual cable's own name.
    #[serde(default)]
    pub adapter: String,
    /// The piece of hardware, as `DeviceInfo::hardware`: what tells two
    /// devices of the same name apart. Empty when not known (one from a
    /// file made on another computer).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hardware: String,
    /// When it was last seen, another device of the same name was there
    /// too (two microphones of one model): then one of that name found
    /// alone on other hardware may be the other one, and is not taken for
    /// this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub twins: bool,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

/// How the sound of a program taken as a source is taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramSound {
    /// What Windows hands over of it, with no delay and nothing changed for
    /// the user, as LineMix has always taken programs. What a program plays
    /// as a call (the voices in it) is not in it.
    #[default]
    Usual,
    /// All of it, through an output of its own (see `own_output`): the
    /// program plays into LineMix, which plays it on to the user, some
    /// 0.06 s later (measured on the author's machine).
    Whole,
    /// All of it, and not played on to the user: heard only where the
    /// lines take it.
    WholeUnheard,
}

impl ProgramSound {
    fn is_usual(&self) -> bool {
        *self == Self::Usual
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: Id,
    pub kind: SourceKind,
    /// Name shown on the card. Starts as the device or program name.
    pub name: String,
    /// Set while the device is still to be found here; see `Awaited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting: Option<Awaited>,
    /// What its device is called, as last seen here. Windows gives a device
    /// a new id now and then (an update reinstalling the sound drivers, a
    /// driver updated, a USB device in another port), and the old one is
    /// gone for good: the device is then found again by this name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<Awaited>,
    /// While its device is not here, use another instead (`fallback_to`);
    /// back to its own as soon as it returns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
    /// The endpoint to fall back to; `None`, or one that is not here
    /// either, is the one Windows has as default for that direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_to: Option<String>,
    #[serde(default = "unity")]
    pub gain: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub channels: ChannelMode,
    /// Which pair of the device's inputs to take (0: the first two).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pair: u8,
    #[serde(default)]
    pub hotkey: Option<Hotkey>,
    /// How a program's sound is taken: see [`ProgramSound`].
    #[serde(default, skip_serializing_if = "ProgramSound::is_usual")]
    pub sound: ProgramSound,
    /// The effect chain.
    #[serde(default)]
    pub fx: ChainSpec,
    /// Where the single equaliser of earlier versions was kept. Read so that
    /// old files keep their sound; moved into `fx` on load, never written.
    #[serde(default, rename = "eq", skip_serializing)]
    pub legacy_eq: EqSpec,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sink {
    pub id: Id,
    pub kind: SinkKind,
    pub name: String,
    /// Set while the device is still to be found here; see `Awaited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting: Option<Awaited>,
    /// What its device is called, as last seen here. Windows gives a device
    /// a new id now and then (an update reinstalling the sound drivers, a
    /// driver updated, a USB device in another port), and the old one is
    /// gone for good: the device is then found again by this name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<Awaited>,
    /// While its device is not here, use another instead (`fallback_to`);
    /// back to its own as soon as it returns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
    /// The endpoint to fall back to; `None`, or one that is not here
    /// either, is the one Windows has as default for that direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_to: Option<String>,
    #[serde(default = "unity")]
    pub gain: f32,
    #[serde(default)]
    pub muted: bool,
    /// Index into the cable colour palette.
    #[serde(default)]
    pub color: usize,
    #[serde(default)]
    pub hotkey: Option<Hotkey>,
    /// The effect chain.
    #[serde(default)]
    pub fx: ChainSpec,
    /// Where the single equaliser of earlier versions was kept. Read so that
    /// old files keep their sound; moved into `fx` on load, never written.
    #[serde(default, rename = "eq", skip_serializing)]
    pub legacy_eq: EqSpec,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Link {
    pub id: Id,
    pub source: Id,
    pub sink: Id,
    #[serde(default = "unity")]
    pub gain: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub hotkey: Option<Hotkey>,
    /// The effect chain.
    #[serde(default)]
    pub fx: ChainSpec,
    /// Where the single equaliser of earlier versions was kept. Read so that
    /// old files keep their sound; moved into `fx` on load, never written.
    #[serde(default, rename = "eq", skip_serializing)]
    pub legacy_eq: EqSpec,
}

/// Sample format of a virtual cable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CableQuality {
    /// 48 kHz, 16-bit.
    #[default]
    Standard,
    /// 48 kHz, 24-bit.
    High,
    /// 96 kHz, 24-bit.
    Studio,
    /// 192 kHz, 24-bit.
    Ultra,
}

impl From<CableQuality> for linemix_cable::Quality {
    fn from(quality: CableQuality) -> Self {
        match quality {
            CableQuality::Standard => linemix_cable::Quality::Standard,
            CableQuality::High => linemix_cable::Quality::High,
            CableQuality::Studio => linemix_cable::Quality::Studio,
            CableQuality::Ultra => linemix_cable::Quality::Ultra,
        }
    }
}

/// A virtual cable: a playback device and a recording device that Windows
/// sees while the cable is switched on, joined inside LineMix.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cable {
    /// Small stable number; Windows recognises the cable by it.
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub quality: CableQuality,
    /// Plugged into Windows (visible to every program).
    #[serde(default)]
    pub enabled: bool,
    /// Which Windows "default device" roles the user has given this cable
    /// in Windows, on this computer, one bit per role (see
    /// `linemix_cable::roles`). A cable never takes a default role by
    /// itself; this records the ones the user gave it so they survive a
    /// restart. Never carried to another computer by a file (`share`).
    #[serde(default)]
    pub default_roles: u8,
    /// Effects applied inside the cable to everything that passes through
    /// it, whichever program plays into it.
    #[serde(default)]
    pub fx: ChainSpec,
}

/// Whose an endpoint is, as far as telling LineMix's own cables apart goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// A device of the cable of this number, or one it had before it was
    /// renamed (a renamed cable is a new device to Windows).
    Cable(u32),
    /// A device that is here and is none of the cables: a real one, or
    /// another maker's virtual cable.
    Other,
    /// Not here now (unplugged, its cable switched off, the devices not told
    /// yet): only what was noted of it tells.
    Unknown,
}

/// The endpoint a source takes its sound from, if it takes it from a device.
fn source_endpoint(kind: &SourceKind) -> Option<&str> {
    match kind {
        SourceKind::Device { endpoint } | SourceKind::Loopback { endpoint } => Some(endpoint),
        SourceKind::App { .. } | SourceKind::Silence | SourceKind::Inlet { .. } => None,
    }
}

/// What a new cable is called, before its number.
pub const NEW_CABLE: &str = "LineMix Cable";

/// Whether a source or an output on `endpoint`, whose device was last seen
/// as `seen`, is `cable`: by what Windows says of the endpoint (`owner`),
/// and, while that says nothing, by the name the device had then, which for
/// a cable is the cable's own.
fn is_of_cable(endpoint: &str, seen: Option<&Awaited>, cable: &Cable, owner: &dyn Fn(&str) -> Owner) -> bool {
    match owner(endpoint) {
        Owner::Cable(id) => id == cable.id,
        Owner::Other => false,
        Owner::Unknown => seen.is_some_and(|seen| !seen.adapter.is_empty() && crate::share::plain_name(&seen.adapter) == crate::share::plain_name(&cable.name)),
    }
}

/// A processing block: it takes one source, runs it through its effects
/// once, and any number of cables lead on from it. The source itself, and
/// the cables that leave it directly, stay untouched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub id: Id,
    pub name: String,
    /// The source feeding this block, once one is connected.
    #[serde(default)]
    pub source: Option<Id>,
    /// Whether the block's effects are on. Switched off, the block bypasses
    /// them: the sound still goes on through its cables, untouched. The
    /// effects keep their state and their settings, so switching back on is
    /// instant.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// A key that flips the bypass; see `HotkeyMode` for the push modes.
    #[serde(default)]
    pub hotkey: Option<Hotkey>,
    #[serde(default)]
    pub fx: ChainSpec,
}

impl Block {
    /// The chain as the engine should run it: the very same slots (so their
    /// ids, and with them the running effects, are kept) with every one
    /// switched off while the block is bypassed.
    pub fn chain_for_engine(&self, bypassed: bool) -> ChainSpec {
        let mut chain = self.fx.clone();
        if bypassed {
            for slot in &mut chain.slots {
                slot.enabled = false;
            }
        }
        chain
    }
}

/// A switch: several blocks of which exactly one is heard at a time, like
/// the scene buttons of a hardware mixer ("normal voice", "radio voice",
/// …, all into the same output). The others are silent: their cables are
/// muted and their effects rest. Choosing one switches the one before off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SwitchGroup {
    pub id: Id,
    pub name: String,
    /// The blocks in it, in the order they stand in the middle column.
    #[serde(default)]
    pub members: Vec<Id>,
    /// The one that is heard; `None` only while the switch is empty.
    #[serde(default)]
    pub active: Option<Id>,
    /// A key that moves on to the next member, round and round.
    #[serde(default)]
    pub next_hotkey: Option<Hotkey>,
    /// A key that goes back to the member before.
    #[serde(default)]
    pub prev_hotkey: Option<Hotkey>,
}

/// Hotkey targets from here up are the "previous" keys of switches: this
/// plus the switch's id. A switch's own id is its "next" key. (Cable effect
/// chains use `1 << 40` up; sources, outputs, blocks, cables and switches
/// count up from 1 and never get near either.)
pub const SWITCH_BACK: Id = 1 << 41;

/// What the key that saves the last minutes is known by among the hotkeys.
pub const REWIND_KEY: Id = 1 << 42;

/// The most minutes the last minutes may be.
pub const MAX_REWIND_MINUTES: u32 = 10;

impl Config {
    /// The switch `block` belongs to.
    pub fn switch_of(&self, block: Id) -> Option<&SwitchGroup> {
        self.switches.iter().find(|group| group.members.contains(&block))
    }

    /// Whether `block` is a member of a switch that has another member
    /// selected: such a block is not heard at all.
    pub fn block_silenced(&self, block: Id) -> bool {
        self.switch_of(block).is_some_and(|group| group.active != Some(block))
    }

    /// Take `block` out of whatever switch it is in. If it was the one
    /// heard, the next one (in column order, round) takes over; a switch
    /// left empty is removed.
    pub fn leave_switch(&mut self, block: Id) {
        let Some(group) = self.switches.iter_mut().find(|group| group.members.contains(&block)) else { return };
        let index = group.members.iter().position(|member| *member == block).unwrap_or(0);
        group.members.remove(index);
        if group.active == Some(block) {
            group.active = if group.members.is_empty() { None } else { Some(group.members[index % group.members.len()]) };
        }
        self.switches.retain(|group| !group.members.is_empty());
    }

    /// Make a new switch holding `block` (taken out of any other), with
    /// `block` the one heard. Returns the switch's id.
    pub fn new_switch(&mut self, block: Id, name: String) -> Id {
        self.leave_switch(block);
        let id = self.allocate_id();
        self.switches.push(SwitchGroup {
            id,
            name,
            members: vec![block],
            active: Some(block),
            next_hotkey: None,
            prev_hotkey: None,
        });
        self.fit_member_hotkey(block);
        id
    }

    /// Put `block` into the switch `group` (out of any other). It joins
    /// silent, unless the switch had nobody to hear. Returns false if
    /// there is no such switch or no such block.
    pub fn join_switch(&mut self, block: Id, group: Id) -> bool {
        if !self.blocks.iter().any(|b| b.id == block) || !self.switches.iter().any(|g| g.id == group) {
            return false;
        }
        if self.switch_of(block).is_some_and(|current| current.id == group) {
            return true;
        }
        self.leave_switch(block);
        // Leaving may have removed an empty switch, but never this one: it
        // did not hold the block.
        if let Some(target) = self.switches.iter_mut().find(|g| g.id == group) {
            target.members.push(block);
            target.active.get_or_insert(block);
        }
        self.fit_member_hotkey(block);
        self.sync_switches();
        true
    }

    /// A member's key selects ("press") or holds ("while held"); the "mute
    /// while held" mode has no meaning there and becomes a plain select.
    fn fit_member_hotkey(&mut self, block: Id) {
        if let Some(hotkey) = self.blocks.iter_mut().find(|b| b.id == block).and_then(|b| b.hotkey.as_mut())
            && hotkey.mode == HotkeyMode::HoldOff
        {
            hotkey.mode = HotkeyMode::Toggle;
        }
    }

    /// Make `block` the one heard in its switch. Returns false if it is in none.
    pub fn select(&mut self, block: Id) -> bool {
        match self.switches.iter_mut().find(|group| group.members.contains(&block)) {
            Some(group) => {
                group.active = Some(block);
                true
            }
            None => false,
        }
    }

    /// Move the switch `group` on to its next member (`forward`) or back to
    /// the one before, going round at the ends. Returns the member now heard.
    pub fn step_switch(&mut self, group: Id, forward: bool) -> Option<Id> {
        let group = self.switches.iter_mut().find(|g| g.id == group)?;
        let count = group.members.len();
        if count == 0 {
            return None;
        }
        let at = group.active.and_then(|active| group.members.iter().position(|m| *m == active));
        let next = match (at, forward) {
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
            (None, _) => 0,
        };
        group.active = Some(group.members[next]);
        group.active
    }

    /// Bring every switch in line with the blocks: members in the order the
    /// blocks stand in the column, none that no longer exists, none in two
    /// switches, one of them heard, no empty switch. Run after anything that
    /// adds, removes or moves blocks (`Core::commit` does).
    pub fn sync_switches(&mut self) {
        let order: Vec<Id> = self.blocks.iter().map(|b| b.id).collect();
        let mut taken = std::collections::HashSet::new();
        for group in &mut self.switches {
            group.members.retain(|member| order.contains(member) && taken.insert(*member));
            group.members.sort_by_key(|member| order.iter().position(|id| id == member));
            if group.active.is_none_or(|active| !group.members.contains(&active)) {
                group.active = group.members.first().copied();
            }
        }
        self.switches.retain(|group| !group.members.is_empty());
    }

    /// Every hotkey that is live, with the id it works on: cables, sources,
    /// blocks, outputs, and the "next" (switch id) and "previous"
    /// (`SWITCH_BACK` + switch id) keys of switches, all of the live
    /// profile, and the key of every profile (its id), which switches to it
    /// whichever profile is live. The keys of the other profiles wait with
    /// their setups and do nothing.
    pub fn bindings(&self) -> impl Iterator<Item = (Id, Hotkey)> + '_ {
        self.links
            .iter()
            .filter_map(|l| l.hotkey.map(|h| (l.id, h)))
            .chain(self.sources.iter().filter_map(|s| s.hotkey.map(|h| (s.id, h))))
            .chain(self.blocks.iter().filter_map(|b| b.hotkey.map(|h| (b.id, h))))
            .chain(self.sinks.iter().filter_map(|s| s.hotkey.map(|h| (s.id, h))))
            .chain(self.switches.iter().filter_map(|g| g.next_hotkey.map(|h| (g.id, h))))
            .chain(self.switches.iter().filter_map(|g| g.prev_hotkey.map(|h| (SWITCH_BACK + g.id, h))))
            .chain(self.profiles.iter().filter_map(|p| p.hotkey.map(|h| (p.id, h))))
            .chain(self.settings.rewind_key.map(|h| (REWIND_KEY, h)))
            .chain(self.live_pads().filter_map(|(_, _, pad)| pad.key.map(|key| (pad.id, pad_hotkey(key)))))
            .chain(self.live_chains().flat_map(|(_, chain)| {
                chain.slots.iter().filter(|slot| slot.key_id != 0).filter_map(|slot| {
                    slot.key.map(|key| (slot.key_id, Hotkey { mode: effect_mode(slot.key_mode), ..pad_hotkey(key) }))
                })
            }))
    }

    /// Which hotkeys `combo` works, now that it went down. A key that acts
    /// once needs its exact combination. One held to talk (or to mute)
    /// works whatever else is held with it: with Shift down in a game, or a
    /// capital letter just being typed, the voice would otherwise not go out
    /// at all, and nothing would say so. Unless that very combination, or
    /// one closer to it, is a hotkey of its own.
    pub fn answering(&self, combo: Combo) -> impl Fn(&Hotkey) -> bool + use<> {
        let held = |h: &Hotkey| h.mode != HotkeyMode::Toggle && h.combo.is_within(&combo);
        // (The key that saves the last minutes is nobody's while none are kept.)
        let exact = self.bindings().any(|(id, h)| h.combo == combo && (id != REWIND_KEY || self.saves_last_minutes(combo)));
        let closest = self.bindings().filter(|(_, h)| held(h)).map(|(_, h)| h.combo.modifiers()).max();
        move |h| h.combo == combo || !exact && h.mode != HotkeyMode::Toggle && h.combo.is_within(&combo) && Some(h.combo.modifiers()) == closest
    }

    /// The effect chains that are running, with the id each goes by: those
    /// of the live profile and those of the virtual cables.
    pub fn live_chains(&self) -> impl Iterator<Item = (Id, &ChainSpec)> {
        self.sources
            .iter()
            .map(|s| (s.id, &s.fx))
            .chain(self.sinks.iter().map(|s| (s.id, &s.fx)))
            .chain(self.links.iter().map(|l| (l.id, &l.fx)))
            .chain(self.blocks.iter().map(|b| (b.id, &b.fx)))
            .chain(self.cables.iter().map(|c| (crate::core::CABLE_FX + c.id as Id, &c.fx)))
    }

    /// Every sound of every soundboard that is switched on and running, with
    /// the chain (its id) and the slot it is in. A soundboard in an effects
    /// preset, or in a profile that is not live, has no keys working.
    pub fn live_pads(&self) -> impl Iterator<Item = (Id, u64, &Pad)> {
        self.live_chains().flat_map(|(owner, chain)| {
            chain.slots.iter().filter(|slot| slot.enabled).flat_map(move |slot| {
                let pads = match &slot.effect {
                    Effect::Soundboard(spec) => spec.pads.as_slice(),
                    _ => &[],
                };
                pads.iter().map(move |pad| (owner, slot.id, pad))
            })
        })
    }

    /// The effect in a running chain whose on/off key is known by `id`.
    pub fn effect_with_key(&self, id: Id) -> Option<&Slot> {
        if id == 0 {
            return None;
        }
        self.live_chains().flat_map(|(_, chain)| chain.slots.iter()).find(|slot| slot.key_id == id)
    }

    fn effect_with_key_mut(&mut self, id: Id) -> Option<&mut Slot> {
        if id == 0 {
            return None;
        }
        let chains = self
            .sources
            .iter_mut()
            .map(|s| &mut s.fx)
            .chain(self.sinks.iter_mut().map(|s| &mut s.fx))
            .chain(self.links.iter_mut().map(|l| &mut l.fx))
            .chain(self.blocks.iter_mut().map(|b| &mut b.fx))
            .chain(self.cables.iter_mut().map(|c| &mut c.fx));
        chains.flat_map(|chain| chain.slots.iter_mut()).find(|slot| slot.key_id == id)
    }

    /// Whether `id` names the on/off key of an effect (assigned or not yet).
    pub fn is_effect_key(&self, id: Id) -> bool {
        self.effect_with_key(id).is_some()
    }

    /// Give the effect known by `id` the on/off key `hotkey` (or none).
    pub fn set_effect_key(&mut self, id: Id, hotkey: Option<Hotkey>) {
        if let Some(slot) = self.effect_with_key_mut(id) {
            slot.key = hotkey.map(pad_key);
            if let Some(hotkey) = hotkey {
                slot.key_mode = match hotkey.mode {
                    HotkeyMode::Toggle => SlotKeyMode::Toggle,
                    HotkeyMode::HoldOn => SlotKeyMode::HoldOn,
                    HotkeyMode::HoldOff => SlotKeyMode::HoldOff,
                };
            }
        }
    }

    /// Switch the effect known by `id` on or off.
    pub fn set_effect_on(&mut self, id: Id, on: bool) {
        if let Some(slot) = self.effect_with_key_mut(id) {
            slot.enabled = on;
        }
    }

    /// Whether `id` is a sound of a running soundboard.
    pub fn is_pad(&self, id: Id) -> bool {
        self.live_pads().any(|(_, _, pad)| pad.id == id)
    }

    /// Work on every sound there is in the running chains (a sound copied
    /// into two places keeps its id, and its key works both).
    pub fn live_pads_mut(&mut self, mut visit: impl FnMut(&mut Pad)) {
        let chains = self
            .sources
            .iter_mut()
            .map(|s| &mut s.fx)
            .chain(self.sinks.iter_mut().map(|s| &mut s.fx))
            .chain(self.links.iter_mut().map(|l| &mut l.fx))
            .chain(self.blocks.iter_mut().map(|b| &mut b.fx))
            .chain(self.cables.iter_mut().map(|c| &mut c.fx));
        for chain in chains {
            for slot in &mut chain.slots {
                if let Effect::Soundboard(spec) = &mut slot.effect {
                    spec.pads.iter_mut().for_each(&mut visit);
                }
            }
        }
    }

    /// Give sound `id` the key `hotkey` (or none).
    pub fn set_pad_key(&mut self, id: Id, hotkey: Option<Hotkey>) {
        self.live_pads_mut(|pad| {
            if pad.id == id {
                pad.key = hotkey.map(pad_key);
            }
        });
    }

    /// The switch whose "next" (its id) or "previous" (`SWITCH_BACK` + its
    /// id) key `id` names, and whether it is the "previous" one.
    pub fn switch_of_key(&self, id: Id) -> Option<(&SwitchGroup, bool)> {
        let back = id >= SWITCH_BACK;
        let group = if back { id - SWITCH_BACK } else { id };
        self.switches.iter().find(|g| g.id == group).map(|g| (g, back))
    }

    /// Where the hotkey of `id` is kept (see `bindings` for what ids mean).
    pub fn hotkey_slot(&mut self, id: Id) -> Option<&mut Option<Hotkey>> {
        if id == REWIND_KEY {
            return Some(&mut self.settings.rewind_key);
        }
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.id == id) {
            return Some(&mut profile.hotkey);
        }
        if let Some(link) = self.links.iter_mut().find(|l| l.id == id) {
            return Some(&mut link.hotkey);
        }
        if let Some(source) = self.sources.iter_mut().find(|s| s.id == id) {
            return Some(&mut source.hotkey);
        }
        if let Some(block) = self.blocks.iter_mut().find(|b| b.id == id) {
            return Some(&mut block.hotkey);
        }
        if id >= SWITCH_BACK {
            return self.switches.iter_mut().find(|g| g.id == id - SWITCH_BACK).map(|g| &mut g.prev_hotkey);
        }
        if let Some(group) = self.switches.iter_mut().find(|g| g.id == id) {
            return Some(&mut group.next_hotkey);
        }
        self.sinks.iter_mut().find(|s| s.id == id).map(|s| &mut s.hotkey)
    }

    /// Every hotkey there is, to change.
    fn hotkeys_mut(&mut self) -> impl Iterator<Item = &mut Hotkey> {
        self.links
            .iter_mut()
            .filter_map(|l| l.hotkey.as_mut())
            .chain(self.sources.iter_mut().filter_map(|s| s.hotkey.as_mut()))
            .chain(self.blocks.iter_mut().filter_map(|b| b.hotkey.as_mut()))
            .chain(self.sinks.iter_mut().filter_map(|s| s.hotkey.as_mut()))
            .chain(self.switches.iter_mut().flat_map(|g| [g.next_hotkey.as_mut(), g.prev_hotkey.as_mut()]).flatten())
            .chain(self.profiles.iter_mut().filter_map(|p| p.hotkey.as_mut()))
            // The key that saves the last minutes was left out once, and
            // could then not be given back to other programs, nor taken
            // from them, by its own switch.
            .chain(self.settings.rewind_key.as_mut())
    }

    /// Whether `combo` is given to LineMix alone by any hotkey on it.
    pub fn intercepts(&self, combo: Combo) -> bool {
        self.bindings().any(|(_, h)| h.combo == combo && h.block)
    }

    /// Give `combo` to LineMix alone, or give it back, for every hotkey on
    /// it: one key cannot be both swallowed and let through.
    pub fn set_intercept(&mut self, combo: Combo, on: bool) {
        for hotkey in self.hotkeys_mut().filter(|h| h.combo == combo) {
            hotkey.block = on;
        }
        self.live_pads_mut(|pad| {
            if let Some(key) = &mut pad.key
                && pad_hotkey(*key).combo == combo
            {
                key.block = on;
            }
        });
        let chains = self
            .sources
            .iter_mut()
            .map(|s| &mut s.fx)
            .chain(self.sinks.iter_mut().map(|s| &mut s.fx))
            .chain(self.links.iter_mut().map(|l| &mut l.fx))
            .chain(self.blocks.iter_mut().map(|b| &mut b.fx))
            .chain(self.cables.iter_mut().map(|c| &mut c.fx));
        for slot in chains.flat_map(|chain| chain.slots.iter_mut()) {
            if let Some(key) = &mut slot.key
                && pad_hotkey(*key).combo == combo
            {
                key.block = on;
            }
        }
    }

    /// The other hotkeys on the same combination as that of `id`.
    pub fn sharing_key(&self, id: Id) -> Vec<Id> {
        let Some(combo) = self.bindings().find(|(target, _)| *target == id).map(|(_, h)| h.combo) else { return Vec::new() };
        self.bindings().filter(|(target, h)| *target != id && h.combo == combo).map(|(target, _)| target).collect()
    }

    /// The output whose last minutes are kept: the one the settings name,
    /// while the live profile has it.
    pub fn rewind_output(&self) -> Option<Id> {
        self.settings.rewind_sink.filter(|id| self.sinks.iter().any(|sink| sink.id == *id))
    }

    /// Whether `combo` is the key that saves the last minutes, and there
    /// are any being kept. With the output set to "off", or gone, the key
    /// is not the saving's: it took the press all the same once, did
    /// nothing with it, and whatever else was on the key never worked,
    /// while the window showed no key to take away.
    pub fn saves_last_minutes(&self, combo: Combo) -> bool {
        self.rewind_output().is_some() && self.settings.rewind_key.is_some_and(|key| key.combo == combo)
    }

    /// A key was recorded for `target`. Esc alone cancels (returns false).
    /// Nothing is taken from other hotkeys on the same key: one key may work
    /// several things at once. The new key keeps the mode the old one had,
    /// as far as it means anything there (the keys of a switch only press; a
    /// member's key selects or holds), and is LineMix's alone if the old key
    /// was or the key already is.
    pub fn record(&mut self, target: Id, combo: Combo) -> bool {
        let plain_escape = combo.key == 0x1B && !(combo.ctrl || combo.shift || combo.alt || combo.win);
        if plain_escape {
            return false;
        }
        // A profile's key only ever switches to it: a press, like the keys of a switch.
        // The key that saves the last minutes does that once a press, too.
        let switch_key = self.switch_of_key(target).is_some() || self.is_profile(target) || target == REWIND_KEY;
        let member = self.switch_of(target).is_some();
        let intercepted = self.intercepts(combo);
        // A sound's key: how the sound answers it is the sound's own choice.
        if self.is_pad(target) {
            let old = self.live_pads().find(|(_, _, pad)| pad.id == target).and_then(|(_, _, pad)| pad.key);
            let block = intercepted || old.is_some_and(|key| key.block);
            self.set_pad_key(target, Some(Hotkey { combo, mode: HotkeyMode::Toggle, block, cue: false }));
            if block {
                self.set_intercept(combo, true);
            }
            return true;
        }
        // An effect's key keeps what it did.
        if self.is_effect_key(target) {
            let slot = self.effect_with_key(target);
            let (old, mode) = (slot.and_then(|slot| slot.key), slot.map_or(SlotKeyMode::Toggle, |slot| slot.key_mode));
            let block = intercepted || old.is_some_and(|key| key.block);
            self.set_effect_key(target, Some(Hotkey { combo, mode: effect_mode(mode), block, cue: false }));
            if block {
                self.set_intercept(combo, true);
            }
            return true;
        }
        let Some(slot) = self.hotkey_slot(target) else { return false };
        let old = *slot;
        let mode = match old.map(|h| h.mode).unwrap_or_default() {
            _ if switch_key => HotkeyMode::Toggle,
            HotkeyMode::HoldOff if member => HotkeyMode::Toggle,
            mode => mode,
        };
        let block = intercepted || old.is_some_and(|h| h.block);
        *slot = Some(Hotkey { combo, mode, block, cue: old.is_some_and(|h| h.cue) });
        // Whatever else is on this key now goes along.
        if block {
            self.set_intercept(combo, true);
        }
        true
    }
}

/// What an effect's key does, as the hotkeys see it.
pub fn effect_mode(mode: SlotKeyMode) -> HotkeyMode {
    match mode {
        SlotKeyMode::Toggle => HotkeyMode::Toggle,
        SlotKeyMode::HoldOn => HotkeyMode::HoldOn,
        SlotKeyMode::HoldOff => HotkeyMode::HoldOff,
    }
}

/// A sound's key as the hotkeys see it: pressed, like a toggle (how the
/// sound answers is its own `PadMode`).
pub fn pad_hotkey(key: PadKey) -> Hotkey {
    let combo = Combo { key: key.key, ctrl: key.ctrl, shift: key.shift, alt: key.alt, win: key.win, numpad: key.numpad };
    Hotkey { combo, mode: HotkeyMode::Toggle, block: key.block, cue: false }
}

/// A hotkey as a sound keeps it.
pub fn pad_key(hotkey: Hotkey) -> PadKey {
    let combo = hotkey.combo;
    PadKey { key: combo.key, ctrl: combo.ctrl, shift: combo.shift, alt: combo.alt, win: combo.win, numpad: combo.numpad, block: hotkey.block }
}

/// Which cables a click on a connection dot takes away.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cut {
    /// Cables (links) to remove.
    pub links: Vec<Id>,
    /// Blocks to unplug from their source.
    pub unplug: Vec<Id>,
}

impl Config {
    /// What attaches at the dot of `id`. A source's dot holds its cables to
    /// outputs and its feed into blocks; an output's dot holds every cable
    /// into it; a block has two dots, `input_side` choosing the one a source
    /// plugs into over the one cables leave from.
    pub fn cut_at(&self, id: Id, input_side: bool) -> Cut {
        let mut cut = Cut::default();
        for attachment in self.attachments(id, input_side) {
            match attachment.what {
                Attached::Link(link) => cut.links.push(link),
                Attached::Feed(block) => cut.unplug.push(block),
            }
        }
        cut
    }

    /// Everything attached at that dot, one entry per cable, each with the
    /// node at its other end (so that a menu can name it).
    pub fn attachments(&self, id: Id, input_side: bool) -> Vec<Attachment> {
        let link = |l: &Link, other: Id, outgoing: bool| Attachment { what: Attached::Link(l.id), other, outgoing };
        if self.sources.iter().any(|s| s.id == id) {
            let cables = self.links.iter().filter(|l| l.source == id).map(|l| link(l, l.sink, true));
            let feeds = self
                .blocks
                .iter()
                .filter(|b| b.source == Some(id))
                .map(|b| Attachment { what: Attached::Feed(b.id), other: b.id, outgoing: true });
            cables.chain(feeds).collect()
        } else if self.sinks.iter().any(|s| s.id == id) {
            self.links.iter().filter(|l| l.sink == id).map(|l| link(l, l.source, false)).collect()
        } else if let Some(block) = self.blocks.iter().find(|b| b.id == id) {
            if !input_side {
                self.links.iter().filter(|l| l.source == id).map(|l| link(l, l.sink, true)).collect()
            } else {
                block.source.map(|other| Attachment { what: Attached::Feed(id), other, outgoing: false }).into_iter().collect()
            }
        } else {
            Vec::new()
        }
    }
}

/// What a connection dot holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attached {
    /// A cable.
    Link(Id),
    /// The plug that feeds the given block from its source.
    Feed(Id),
}

/// One cable at a dot, and where it leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub what: Attached,
    /// The node at the other end.
    pub other: Id,
    /// Whether the other end is further downstream (towards the outputs).
    pub outgoing: bool,
}

impl Attached {
    /// The number that tells which was made later: ids only ever count up.
    /// A feed has no number of its own (when it was plugged in is not
    /// kept), so it counts as new as the block it feeds.
    pub fn age_key(self) -> Id {
        match self {
            Self::Link(id) | Self::Feed(id) => id,
        }
    }
}

/// The attachments of a dot, newest first.
pub fn newest_first(mut attachments: Vec<Attachment>) -> Vec<Attachment> {
    attachments.sort_by_key(|a| std::cmp::Reverse(a.what.age_key()));
    attachments
}

/// Which of the cables of a dot a middle-button drag takes, given the list
/// (newest first) and the entry hovered, if any: the hovered one, else the
/// newest.
pub fn grabbed_cable(newest_first: &[Attachment], hovered: Option<usize>) -> Option<Attachment> {
    newest_first.get(hovered.unwrap_or(0)).or(newest_first.first()).copied()
}

/// A cable end that has been taken off its dot to be put on another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moving {
    pub what: Attached,
    /// Whether the loose end is the one on the source side (a source's or
    /// block's output dot, or the plug of a feed at its source) rather than
    /// the one on the output side.
    pub upstream: bool,
}

/// How a cable end that was carried somewhere ends up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dropped {
    /// Let go over empty space: pulled out, the cable is gone.
    Unplug,
    /// Let go over a node that can take it: plugged in there.
    Plug(Id),
    /// Let go over a node that refuses it: stays where it was.
    Back,
}

impl Attachment {
    /// Taking this cable off the dot it was found at.
    pub fn moving(&self) -> Moving {
        // A dot whose cable leads on downstream is where the upstream end is.
        Moving { what: self.what, upstream: self.outgoing }
    }
}

impl Config {
    /// Whether the loose end `moving` may be put on the node `target`. It
    /// refuses what `Core::connect` refuses: the same source into the same
    /// output twice, a cable that does not start at a source or block or
    /// does not end at an output, a block fed from anything but a source. A
    /// drop where the cable already was changes nothing, so it is refused too.
    pub fn can_take(&self, moving: Moving, target: Id) -> bool {
        let is_source = |id: Id| self.sources.iter().any(|s| s.id == id);
        let is_block = |id: Id| self.blocks.iter().any(|b| b.id == id);
        match moving.what {
            Attached::Link(id) => {
                let Some(link) = self.links.iter().find(|l| l.id == id) else { return false };
                let (source, sink) = if moving.upstream { (target, link.sink) } else { (link.source, target) };
                (source, sink) != (link.source, link.sink)
                    && (is_source(source) || is_block(source))
                    && self.sinks.iter().any(|s| s.id == sink)
                    && !self.links.iter().any(|l| l.id != id && l.source == source && l.sink == sink)
            }
            Attached::Feed(block) => {
                let Some(fed) = self.blocks.iter().find(|b| b.id == block) else { return false };
                if moving.upstream {
                    is_source(target) && fed.source != Some(target)
                } else {
                    fed.source.is_some() && is_block(target) && target != block
                }
            }
        }
    }

    /// What letting go of the loose end over `target` (a node's card, or
    /// `None` for empty space) amounts to.
    pub fn dropped_on(&self, moving: Moving, target: Option<Id>) -> Dropped {
        match target {
            None => Dropped::Unplug,
            Some(node) if self.can_take(moving, node) => Dropped::Plug(node),
            Some(_) => Dropped::Back,
        }
    }

    /// Put the loose end on `target`. The cable is the same one, moved: it
    /// keeps its volume, mute, hotkey and effects. Returns false, changing
    /// nothing, if `can_take` refuses.
    pub fn move_end(&mut self, moving: Moving, target: Id) -> bool {
        if !self.can_take(moving, target) {
            return false;
        }
        match moving.what {
            Attached::Link(id) => {
                if let Some(link) = self.links.iter_mut().find(|l| l.id == id) {
                    if moving.upstream {
                        link.source = target;
                    } else {
                        link.sink = target;
                    }
                }
            }
            Attached::Feed(block) => {
                if moving.upstream {
                    if let Some(fed) = self.blocks.iter_mut().find(|b| b.id == block) {
                        fed.source = Some(target);
                    }
                } else {
                    let source = self.blocks.iter_mut().find(|b| b.id == block).and_then(|b| b.source.take());
                    if let Some(other) = self.blocks.iter_mut().find(|b| b.id == target) {
                        other.source = source;
                    }
                }
            }
        }
        true
    }
}

/// A named set of effects that can be put on any line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FxPreset {
    pub name: String,
    pub chain: ChainSpec,
}

/// Most presets that are kept.
pub const MAX_PRESETS: usize = 64;

/// Most cables that can exist at once.
pub const MAX_CABLES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Ru,
    En,
    Uk,
}

pub use linemix_look::theme::Theme;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None` follows the Windows display language.
    pub language: Option<Language>,
    /// Closing the window keeps routing in the background.
    pub close_to_tray: bool,
    /// Start with Windows, hidden in the tray.
    pub autostart: bool,
    pub latency_ms: u32,
    /// Render endpoint used for listening in; `None` follows the Windows
    /// default device.
    pub listen_device: Option<String>,
    /// Linear gain of what is listened to.
    pub listen_gain: f32,
    pub theme: Theme,
    /// Accent colour as red, green, blue; `None` is the standard one.
    pub accent: Option<[u8; 3]>,
    /// Show hints: what a control does when the pointer rests on it, and
    /// the guidance for a first connection. Someone who knows the program
    /// can switch them off.
    pub hints: bool,
    /// How large the interface is drawn, on top of the scale Windows gives
    /// the screen: 1 is as Windows has it. `None` adapts to the screen
    /// (`auto_scale`).
    pub ui_scale: Option<f32>,
    /// The sounds keys with a sound make, how loud (linear), and the files
    /// for on and off when they are one's own.
    pub cue_style: linemix_engine::CueStyle,
    pub cue_gain: f32,
    pub cue_on_file: Option<String>,
    pub cue_off_file: Option<String>,
    /// Outputs into LineMix's own cables go on while no program records
    /// from the cable; normally they sleep then, and wake the moment one does.
    pub keep_cables_awake: bool,
    /// Quitting leaves LineMix's cables in Windows (programs keep them, and
    /// sound passes through each with its effects); everything else sleeps
    /// until LineMix is started again.
    pub cables_stay: bool,
    /// Ask GitHub once a day whether a newer LineMix is out.
    pub check_updates: bool,
    /// Take microphones as the device gives them, past the effects Windows
    /// puts on them (Voice Clarity and the like), where they allow it.
    pub raw_microphones: bool,
    /// The output whose last minutes are kept, to be saved by a key; `None`
    /// keeps none.
    pub rewind_sink: Option<Id>,
    /// How many minutes are kept.
    pub rewind_minutes: u32,
    /// The key that saves them.
    pub rewind_key: Option<Hotkey>,
    /// Microphones and other sources go on while everything they feed
    /// sleeps; normally they sleep too, and their first sound comes a moment
    /// after a cable wakes.
    pub keep_sources_awake: bool,
}

/// How many configs have been made ready to write (see `Config::encode`).
static ENCODED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The number of the newest config on the disk. Held while one is written,
/// so that two writes never meet over the same temporary file.
static WRITTEN: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

/// Whether the newest config made ready to write is on the disk. One that is
/// being written just now is waited for.
pub fn all_written() -> bool {
    *WRITTEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) >= ENCODED.load(std::sync::atomic::Ordering::Relaxed)
}

/// A config made ready to write: it can be written on another thread, so
/// that the window never waits for the disk.
pub struct Encoded {
    number: u64,
    text: String,
}

impl Encoded {
    /// Write atomically: a crash or power cut leaves either the old or the
    /// new file, never half of one. A config older than the one on the disk
    /// is not written.
    pub fn write(&self) -> std::io::Result<()> {
        let mut written = WRITTEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *written >= self.number {
            return Ok(());
        }
        let path = Config::path();
        let Some(dir) = path.parent() else { return Err(std::io::Error::other("no config directory")) };
        std::fs::create_dir_all(dir)?;
        // The profile folder can be a junction onto another drive. A rename
        // has to name both files on the drive they really are on, or Windows
        // refuses it as a move between disks; so resolve the folder first.
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let path = dir.join("config.json");
        let temp = dir.join("config.json.tmp");
        {
            // On the disk before it takes the old file's place: after a
            // power cut the new name must not stand for an empty file.
            use std::io::Write;
            let mut file = std::fs::File::create(&temp)?;
            file.write_all(self.text.as_bytes())?;
            file.sync_all()?;
        }
        if let Err(error) = std::fs::rename(&temp, &path) {
            // Last resort on an unusual file system: a plain overwrite is
            // better than not saving at all.
            log::warn!("atomic save failed ({error}); writing in place");
            std::fs::write(&path, &self.text)?;
            let _ = std::fs::remove_file(&temp);
        }
        *written = self.number;
        Ok(())
    }
}

/// The loudest the hotkey sounds can be made, linear (+6 dB).
pub const CUE_GAIN_MAX: f32 = 2.0;

/// The sizes the interface can be drawn at, as offered in the settings.
pub const UI_SCALES: [f32; 6] = [0.8, 0.9, 1.0, 1.15, 1.3, 1.5];

/// `scale` held to what the settings offer; anything else read from a file
/// (or not a number at all) is as Windows has it.
pub fn clamp_scale(scale: f32) -> f32 {
    if scale.is_finite() { scale.clamp(UI_SCALES[0], UI_SCALES[UI_SCALES.len() - 1]) } else { 1.0 }
}

/// The size the interface adapts to by itself on a screen `height` points
/// tall, as Windows scales it. Windows' own scale is kept as it is wherever
/// it already gives room to spare; a large screen left at 100% (2K, 4K)
/// would show everything small, so there it is drawn a little larger.
/// Never smaller: that would undo a scale the user chose in Windows.
pub fn auto_scale(height: f32) -> f32 {
    if height >= 1800.0 {
        1.3
    } else if height >= 1300.0 {
        1.15
    } else {
        1.0
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: None,
            close_to_tray: true,
            autostart: false,
            latency_ms: DEFAULT_LATENCY_MS,
            listen_device: None,
            listen_gain: 1.0,
            theme: Theme::default(),
            accent: None,
            hints: true,
            ui_scale: None,
            cue_style: Default::default(),
            cue_gain: 1.0,
            cue_on_file: None,
            cue_off_file: None,
            keep_cables_awake: false,
            cables_stay: false,
            check_updates: true,
            raw_microphones: false,
            rewind_sink: None,
            rewind_minutes: 2,
            rewind_key: None,
            keep_sources_awake: false,
        }
    }
}

/// The version of the settings file: raised when what a saved value means
/// changes, so that older files are carried over (see `Config::parse`).
/// 2: autotune's strength (1.0.4).
pub const VERSION: u32 = 2;

/// Autotune's strength as saved by 1.0.3 was the share of the way to the
/// note, 0 to 1; since 1.0.4 that share is reached at
/// [`linemix_engine::fx::TUNE_FULL_PULL`] and more is harder. A chain from
/// before is given the strength that sounds as it did.
pub(crate) fn autotune_as_before(chain: &mut ChainSpec) {
    for slot in &mut chain.slots {
        if let linemix_engine::Effect::Voice(spec) = &mut slot.effect {
            spec.tune = spec.tune.clamp(0.0, 1.0) * linemix_engine::fx::TUNE_FULL_PULL;
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Next unused id; ids are shared by sources, sinks and links.
    pub next_id: Id,
    pub sources: Vec<Source>,
    pub sinks: Vec<Sink>,
    /// Processing blocks. A link's `source` may name one of these.
    pub blocks: Vec<Block>,
    pub links: Vec<Link>,
    pub cables: Vec<Cable>,
    /// Effect chains saved under a name.
    pub presets: Vec<FxPreset>,
    /// Switches between blocks; see `SwitchGroup`.
    pub switches: Vec<SwitchGroup>,
    pub settings: Settings,
    /// Every profile, the live one included; see `Profile`. Sources,
    /// outputs, blocks, cables between them and switches above are those of
    /// the live one. Everything else in this file is shared by all.
    pub profiles: Vec<Profile>,
    /// The id of the live profile.
    pub active_profile: Id,
    /// Where each of the application's own windows (the effects of a line,
    /// an effect, a switch, the cables, the settings) was last, as the
    /// screen position of its top left corner in pixels, by what it shows:
    /// `fx:<id>`, `effect:<id>:<slot>`, `switch:<block>`, `cables`,
    /// `settings`. Shared by every profile, like the windows themselves.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub windows: BTreeMap<String, [i32; 2]>,
    /// When GitHub last answered whether a newer LineMix is out, in seconds
    /// since 1970 (`crate::update`): the next question waits a day from
    /// then, however often the program is started in between. Something
    /// this copy of the program did, not a setting: it stays out of files
    /// made for another computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_asked: Option<u64>,
    /// The settings file was there but could not be read: this run never
    /// writes it, so that nothing the user had is lost. Not saved.
    #[serde(skip)]
    pub frozen: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: VERSION,
            next_id: 1,
            sources: Vec::new(),
            sinks: Vec::new(),
            blocks: Vec::new(),
            links: Vec::new(),
            cables: Vec::new(),
            presets: Vec::new(),
            switches: Vec::new(),
            settings: Settings::default(),
            profiles: Vec::new(),
            active_profile: 0,
            windows: BTreeMap::new(),
            update_asked: None,
            frozen: false,
        }
    }
}

/// A complete routing setup under a name: what to hear, through which
/// effects, where to, and the keys that work it. One profile is live at a
/// time; its setup is in the fields of `Config` itself, so that everything
/// else works on it as if there were no profiles. The others wait in
/// `setup`, costing nothing: none of their streams, effects or plugins run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub id: Id,
    pub name: String,
    /// Switches to this profile from anywhere. Live whichever profile is.
    #[serde(default)]
    pub hotkey: Option<Hotkey>,
    /// What the profile holds while another one is live; `None` for the
    /// live one, whose setup is in `Config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
}

/// The parts of the configuration that belong to one profile.
///
/// Ids are unique within a setup. Across profiles an id means the same
/// thing in every profile that has it: a source or output is the same
/// device, and a block, cable or switch that came over in a copy is the
/// same one. Switching between two profiles then leaves whatever they share
/// running (streams, feeds, branches) and only applies what differs.
/// Anything made later, in one profile, takes a fresh id from the shared
/// counter, so two unrelated things never share one.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    pub sources: Vec<Source>,
    pub sinks: Vec<Sink>,
    pub blocks: Vec<Block>,
    pub links: Vec<Link>,
    pub switches: Vec<SwitchGroup>,
}

impl Setup {
    /// Its effect chains, each with the id of what it belongs to.
    pub(crate) fn chains(&self) -> impl Iterator<Item = (Id, &ChainSpec)> {
        self.sources
            .iter()
            .map(|s| (s.id, &s.fx))
            .chain(self.sinks.iter().map(|s| (s.id, &s.fx)))
            .chain(self.blocks.iter().map(|b| (b.id, &b.fx)))
            .chain(self.links.iter().map(|l| (l.id, &l.fx)))
    }

    pub(crate) fn chains_mut(&mut self) -> impl Iterator<Item = &mut ChainSpec> {
        self.sources
            .iter_mut()
            .map(|s| &mut s.fx)
            .chain(self.sinks.iter_mut().map(|s| &mut s.fx))
            .chain(self.links.iter_mut().map(|l| &mut l.fx))
            .chain(self.blocks.iter_mut().map(|b| &mut b.fx))
    }
}

impl Config {
    /// Exchange the live setup with `setup`.
    pub(crate) fn swap_setup(&mut self, setup: &mut Setup) {
        std::mem::swap(&mut self.sources, &mut setup.sources);
        std::mem::swap(&mut self.sinks, &mut setup.sinks);
        std::mem::swap(&mut self.blocks, &mut setup.blocks);
        std::mem::swap(&mut self.links, &mut setup.links);
        std::mem::swap(&mut self.switches, &mut setup.switches);
    }

    /// A copy of the setup of profile `id`, live or not.
    pub(crate) fn setup_of(&self, id: Id) -> Option<Setup> {
        if id == self.active_profile {
            return Some(self.live_setup());
        }
        self.profiles.iter().find(|p| p.id == id).map(|p| p.setup.clone().unwrap_or_default())
    }

    /// Run `visit` on every setup there is, the live one first.
    pub(crate) fn each_setup_mut(&mut self, mut visit: impl FnMut(&mut Setup)) {
        let mut live = Setup::default();
        self.swap_setup(&mut live);
        visit(&mut live);
        self.swap_setup(&mut live);
        for setup in self.profiles.iter_mut().filter_map(|p| p.setup.as_mut()) {
            visit(setup);
        }
    }

    /// A copy of the live setup.
    pub(crate) fn live_setup(&self) -> Setup {
        Setup {
            sources: self.sources.clone(),
            sinks: self.sinks.clone(),
            blocks: self.blocks.clone(),
            links: self.links.clone(),
            switches: self.switches.clone(),
        }
    }

    pub fn is_profile(&self, id: Id) -> bool {
        self.profiles.iter().any(|p| p.id == id)
    }

    /// The live profile.
    pub fn active(&self) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == self.active_profile)
    }

    /// Give a file from before profiles its one profile, holding everything,
    /// and bring the profiles in line: ids that are their own, one of them
    /// live with its setup in the fields of `Config`, the others with theirs.
    pub fn ensure_profiles(&mut self) {
        // A profile's id is what its key works on: it must be nobody else's.
        // One that is taken (a hand-edited file) gets a new one.
        let live = self.live_setup();
        let mut seen: std::collections::HashSet<Id> = std::iter::once(&live)
            .chain(self.stored_setups())
            .flat_map(|s| {
                let nodes = s.sources.iter().map(|x| x.id).chain(s.sinks.iter().map(|x| x.id));
                nodes.chain(s.blocks.iter().map(|b| b.id)).chain(s.links.iter().map(|l| l.id)).chain(s.switches.iter().map(|g| g.id))
            })
            .collect();
        for index in 0..self.profiles.len() {
            let id = self.profiles[index].id;
            if id == 0 || id >= crate::core::CABLE_FX || !seen.insert(id) {
                let fresh = self.allocate_id();
                seen.insert(fresh);
                if self.active_profile == id && !self.profiles[..index].iter().any(|p| p.id == id) {
                    self.active_profile = fresh;
                }
                self.profiles[index].id = fresh;
            }
        }
        if self.profiles.is_empty() {
            let id = self.allocate_id();
            let name = crate::i18n::strings(self.settings.language).profile_first.to_owned();
            self.profiles.push(Profile { id, name, hotkey: None, setup: None });
            self.active_profile = id;
        }
        if !self.is_profile(self.active_profile) {
            self.active_profile = self.profiles[0].id;
        }
        let active = self.active_profile;
        let live_is_empty = self.sources.is_empty() && self.sinks.is_empty() && self.blocks.is_empty() && self.links.is_empty();
        for profile in &mut self.profiles {
            if profile.id == active {
                // A setup kept for the live profile is only taken where the
                // live fields have nothing (a hand-edited file).
                if let Some(mut kept) = profile.setup.take()
                    && live_is_empty
                {
                    std::mem::swap(&mut self.sources, &mut kept.sources);
                    std::mem::swap(&mut self.sinks, &mut kept.sinks);
                    std::mem::swap(&mut self.blocks, &mut kept.blocks);
                    std::mem::swap(&mut self.links, &mut kept.links);
                    std::mem::swap(&mut self.switches, &mut kept.switches);
                }
            } else {
                profile.setup.get_or_insert_with(Setup::default);
            }
        }
    }

    /// Make `id` the live profile: the live setup goes into its profile,
    /// the setup of `id` comes out of its own. Returns false, changing
    /// nothing, if `id` is live already or no profile. The caller lets go
    /// of held keys first and gives the engine the result (`Core` does both).
    pub fn switch_profile(&mut self, id: Id) -> bool {
        if id == self.active_profile || !self.is_profile(id) {
            return false;
        }
        let mut incoming = self.profiles.iter_mut().find(|p| p.id == id).and_then(|p| p.setup.take()).unwrap_or_default();
        self.swap_setup(&mut incoming);
        let outgoing = incoming;
        let active = self.active_profile;
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.id == active) {
            profile.setup = Some(outgoing);
        }
        self.active_profile = id;
        true
    }

    /// Add a profile with `setup`, after the live one, not live. Returns its id.
    fn add_profile(&mut self, name: String, setup: Setup) -> Id {
        let id = self.allocate_id();
        let at = self.profiles.iter().position(|p| p.id == self.active_profile).map_or(self.profiles.len(), |i| i + 1);
        self.profiles.insert(at, Profile { id, name, hotkey: None, setup: Some(setup) });
        id
    }

    /// Add an empty profile. Returns its id.
    pub fn new_profile(&mut self, name: String) -> Id {
        self.add_profile(name, Setup::default())
    }

    /// Add a copy of profile `from` (the live one or another), under `name`,
    /// not live. Everything in it keeps its id: sources, outputs, blocks,
    /// cables and switches are the same things in both profiles, so that
    /// switching between the two keeps every stream, feed and branch they
    /// share and only applies what differs. Every plugin in it is a new
    /// instance, so that two profiles never share one. Keys are copied too,
    /// except the profile's own key, which stays with one profile. Returns the
    /// copy's id, or `None` if there is no `from`.
    pub fn copy_profile(&mut self, from: Id, name: String) -> Option<Id> {
        let original = if from == self.active_profile {
            self.live_setup()
        } else {
            self.profiles.iter().find(|p| p.id == from)?.setup.clone().unwrap_or_default()
        };
        let copy = self.with_own_plugins(original);
        Some(self.add_profile(name, copy))
    }

    /// `setup` with a new instance for every plugin in it.
    pub(crate) fn with_own_plugins(&mut self, mut setup: Setup) -> Setup {
        // The same instance in two places stays one instance in the copy.
        let mut instances = std::collections::HashMap::new();
        let mut next = self.next_id;
        for chain in setup.chains_mut() {
            for slot in &mut chain.slots {
                if let Effect::Plugin(spec) = &mut slot.effect {
                    spec.instance = *instances.entry(spec.instance).or_insert_with(|| {
                        next += 1;
                        next - 1
                    });
                }
            }
        }
        self.next_id = next;
        setup
    }

    /// Delete profile `id`. The live one first hands over to its neighbour
    /// (the next, or else the one before). The last profile cannot go.
    /// Returns false, changing nothing, if it cannot.
    pub fn delete_profile(&mut self, id: Id) -> bool {
        let Some(index) = self.profiles.iter().position(|p| p.id == id) else { return false };
        if self.profiles.len() < 2 {
            return false;
        }
        if id == self.active_profile {
            let neighbour = self.profiles.get(index + 1).unwrap_or_else(|| &self.profiles[index - 1]).id;
            self.switch_profile(neighbour);
        }
        self.profiles.retain(|p| p.id != id);
        true
    }

    /// Rename profile `id`. A blank name is refused.
    pub fn rename_profile(&mut self, id: Id, name: &str) -> bool {
        let name = name.trim();
        match self.profiles.iter_mut().find(|p| p.id == id) {
            Some(profile) if !name.is_empty() => {
                profile.name = name.to_owned();
                true
            }
            _ => false,
        }
    }

    /// The LineMix cable that source or output `id` of the live profile is
    /// (its device is one of the cable's, see `is_of_cable`), if it is one.
    pub fn cable_of_line(&self, id: Id, owner: &dyn Fn(&str) -> Owner) -> Option<u32> {
        let (endpoint, seen) = if let Some(source) = self.sources.iter().find(|s| s.id == id) {
            (source_endpoint(&source.kind)?, source.known.as_ref().or(source.awaiting.as_ref()))
        } else {
            let sink = self.sinks.iter().find(|s| s.id == id)?;
            let SinkKind::Device { endpoint } = &sink.kind;
            (endpoint.as_str(), sink.known.as_ref().or(sink.awaiting.as_ref()))
        };
        self.cables.iter().find(|cable| is_of_cable(endpoint, seen, cable, owner)).map(|cable| cable.id)
    }

    /// Whether another cable than `id` is called `name`: lines of a cable
    /// that is switched off are known by its name (see [`is_of_cable`]), so
    /// no two are to have the same.
    fn cable_name_taken(&self, id: u32, name: &str) -> bool {
        let plain = crate::share::plain_name;
        self.cables.iter().any(|cable| cable.id != id && plain(&cable.name) == plain(name))
    }

    /// `name` for cable `id`, with a number after it if another cable is
    /// called that already.
    fn free_cable_name(&self, id: u32, name: &str) -> String {
        if !self.cable_name_taken(id, name) {
            return name.to_owned();
        }
        (2..).map(|number| format!("{name} {number}")).find(|name| !self.cable_name_taken(id, name)).unwrap_or_else(|| name.to_owned())
    }

    /// What cable `id` is called when it is made: with its own number, or
    /// the next that no cable was given for a name.
    pub fn new_cable_name(&self, id: u32) -> String {
        (id..).map(|number| format!("{NEW_CABLE} {number}")).find(|name| !self.cable_name_taken(id, name)).unwrap_or_else(|| NEW_CABLE.to_owned())
    }

    /// Call cable `id` `name`. One cable has one name: it is what Windows
    /// shows the cable as once it is plugged in again, and what every source
    /// and output of it, in every profile, is called here. What they noted
    /// of its device is made the new name too: to Windows the renamed cable
    /// is a new device, and they find it again by that (see
    /// `share::follow_devices`). Lines of any other device are not touched.
    /// Returns false, changing nothing, for a blank name, a cable that is
    /// not there, or the name it has.
    pub fn rename_cable(&mut self, id: u32, name: &str, owner: &dyn Fn(&str) -> Owner) -> bool {
        let Some(cable) = self.cables.iter().find(|c| c.id == id).cloned() else { return false };
        let name = name.trim();
        // The name it has stays as it is, though another cable may have the
        // same (from before no two could): a field left as it was is no
        // reason to plug a cable in again.
        if name.is_empty() || name == cable.name {
            return false;
        }
        let name = &*self.free_cable_name(id, name);
        // With its number: "Voice" typed for the cable that is "Voice 2".
        if name == cable.name {
            return false;
        }
        let renamed = |seen: &mut Option<Awaited>| {
            if let Some(seen) = seen {
                seen.name = match seen.name.strip_suffix(&format!(" ({})", seen.adapter)) {
                    Some(what) => format!("{what} ({name})"),
                    None => name.to_owned(),
                };
                seen.adapter = name.to_owned();
                // The hardware path holds the serial number, and that goes
                // with the old name.
                seen.hardware.clear();
            }
        };
        self.each_setup_mut(|setup| {
            for source in &mut setup.sources {
                let Some(endpoint) = source_endpoint(&source.kind) else { continue };
                if is_of_cable(endpoint, source.known.as_ref().or(source.awaiting.as_ref()), &cable, owner) {
                    source.name = name.to_owned();
                    renamed(&mut source.known);
                    renamed(&mut source.awaiting);
                }
            }
            for sink in &mut setup.sinks {
                let SinkKind::Device { endpoint } = &sink.kind;
                if is_of_cable(endpoint, sink.known.as_ref().or(sink.awaiting.as_ref()), &cable, owner) {
                    sink.name = name.to_owned();
                    renamed(&mut sink.known);
                    renamed(&mut sink.awaiting);
                }
            }
        });
        if let Some(cable) = self.cables.iter_mut().find(|c| c.id == id) {
            cable.name = name.to_owned();
        }
        true
    }

    /// Every source and output of the live setup that was last seen as one
    /// of the cables is called what the cable is, unless the user called it
    /// something else: a setting written before a cable's name and its
    /// lines' names were kept as one may hold such a name, and it stays
    /// until the line or the cable is renamed. Windows is not touched.
    fn name_lines_after_cables(&mut self) {
        let unknown = |_: &str| Owner::Unknown;
        // A name nobody typed: the one Windows shows the device by, or one
        // a cable is born with, left from before the cable was renamed.
        let given_by_itself = |name: &str, seen: Option<&Awaited>| {
            seen.is_some_and(|seen| name == seen.adapter || name == seen.name)
                || name.strip_prefix(NEW_CABLE).is_some_and(|number| number.trim_start().parse::<u32>().is_ok())
        };
        for source in &mut self.sources {
            let Some(endpoint) = source_endpoint(&source.kind) else { continue };
            let seen = source.known.as_ref().or(source.awaiting.as_ref());
            if let Some(cable) = self.cables.iter().find(|cable| is_of_cable(endpoint, seen, cable, &unknown))
                && given_by_itself(&source.name, seen)
            {
                source.name.clone_from(&cable.name);
            }
        }
        for sink in &mut self.sinks {
            let SinkKind::Device { endpoint } = &sink.kind;
            let seen = sink.known.as_ref().or(sink.awaiting.as_ref());
            if let Some(cable) = self.cables.iter().find(|cable| is_of_cable(endpoint, seen, cable, &unknown))
                && given_by_itself(&sink.name, seen)
            {
                sink.name.clone_from(&cable.name);
            }
        }
    }

    /// The profile a press of `combo` switches to: of those whose key it is,
    /// the first after the live one, round the list, so that one key on
    /// several profiles steps through them. `None` if it is no profile's
    /// key, or only the live one's.
    pub fn profile_for_key(&self, combo: Combo) -> Option<Id> {
        let count = self.profiles.len();
        let at = self.profiles.iter().position(|p| p.id == self.active_profile).unwrap_or(0);
        (1..count)
            .map(|step| &self.profiles[(at + step) % count])
            .find(|p| p.hotkey.is_some_and(|h| h.combo == combo))
            .map(|p| p.id)
    }

    /// The id the source of `kind` has in another profile, so that the same
    /// device keeps one id (and with it its open stream) in every profile.
    pub fn source_id_elsewhere(&self, kind: &SourceKind) -> Option<Id> {
        let id = self.stored_setups().flat_map(|s| &s.sources).find(|s| &s.kind == kind)?.id;
        (!self.id_in_use(id)).then_some(id)
    }

    /// The id the output of `kind` has in another profile; see `source_id_elsewhere`.
    pub fn sink_id_elsewhere(&self, kind: &SinkKind) -> Option<Id> {
        let id = self.stored_setups().flat_map(|s| &s.sinks).find(|s| &s.kind == kind)?.id;
        (!self.id_in_use(id)).then_some(id)
    }

    /// Whether anything in the live setup has `id`.
    fn id_in_use(&self, id: Id) -> bool {
        self.sources.iter().any(|s| s.id == id)
            || self.sinks.iter().any(|s| s.id == id)
            || self.blocks.iter().any(|b| b.id == id)
            || self.links.iter().any(|l| l.id == id)
            || self.switches.iter().any(|g| g.id == id)
            || self.is_profile(id)
    }

    /// The setups of the profiles that are not live.
    pub(crate) fn stored_setups(&self) -> impl Iterator<Item = &Setup> {
        self.profiles.iter().filter_map(|p| p.setup.as_ref())
    }

    /// Every effect chain of the profiles that are not live.
    pub fn stored_chains_mut(&mut self) -> impl Iterator<Item = &mut ChainSpec> {
        self.profiles.iter_mut().filter_map(|p| p.setup.as_mut()).flat_map(|s| s.chains_mut())
    }

    /// Every effect chain there is, in every profile and in the virtual
    /// cables, with the id its window goes by.
    fn all_chains(&self) -> impl Iterator<Item = (Id, &ChainSpec)> {
        let live = self.sources.iter().map(|s| (s.id, &s.fx))
            .chain(self.sinks.iter().map(|s| (s.id, &s.fx)))
            .chain(self.blocks.iter().map(|b| (b.id, &b.fx)))
            .chain(self.links.iter().map(|l| (l.id, &l.fx)));
        let cables = self.cables.iter().map(|c| (crate::core::CABLE_FX + c.id as Id, &c.fx));
        live.chain(self.stored_setups().flat_map(Setup::chains)).chain(cables)
    }

    /// Forget where the windows were that were about something now gone
    /// from every profile, so that `windows` does not grow for ever.
    pub fn forget_lost_places(&mut self) {
        let lost: Vec<String> = self.windows.keys().filter(|place| !self.place_in_use(place)).cloned().collect();
        for place in lost {
            self.windows.remove(&place);
        }
    }

    /// Whether what a window's place is named by (see `windows`) still exists.
    fn place_in_use(&self, place: &str) -> bool {
        let mut parts = place.split(':');
        let kind = parts.next();
        let mut number = || parts.next().and_then(|part| part.parse::<Id>().ok());
        match kind {
            Some("fx") => number().is_some_and(|id| self.all_chains().any(|(owner, _)| owner == id)),
            Some("effect") => match (number(), number()) {
                (Some(id), Some(slot)) => self.all_chains().any(|(owner, chain)| owner == id && chain.slots.iter().any(|s| s.id == slot)),
                _ => false,
            },
            Some("switch") => number().is_some_and(|id| {
                let stored = self.stored_setups().flat_map(|s| s.blocks.iter());
                self.blocks.iter().chain(stored).any(|block| block.id == id)
            }),
            _ => true,
        }
    }
}

fn unity() -> f32 {
    1.0
}

fn yes() -> bool {
    true
}

/// Make every gate and compressor in `chain` that follows a source not in
/// `sources` follow its own line again.
fn clear_keys(chain: &mut ChainSpec, sources: &[Id]) {
    for slot in &mut chain.slots {
        let key = match &mut slot.effect {
            Effect::Gate(spec) => &mut spec.key,
            Effect::Compressor(spec) => &mut spec.key,
            _ => continue,
        };
        if key.is_some_and(|id| !sources.contains(&id)) {
            *key = None;
        }
    }
}

/// Turn the equaliser of an earlier version into the first effect of a chain.
fn adopt_legacy_eq(chain: &mut ChainSpec, legacy: &mut EqSpec) {
    let eq = std::mem::take(legacy);
    if eq == EqSpec::default() {
        return;
    }
    let slot = Slot { id: chain.free_id(), enabled: eq.enabled, effect: Effect::Eq(EqSpec { enabled: true, ..eq }), key_id: 0, key: None, key_mode: Default::default() };
    chain.slots.insert(0, slot);
}

impl Config {
    pub fn path() -> PathBuf {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join("OXO").join("LineMix").join("config.json")
    }

    /// Load the saved configuration. A missing file gives the defaults; a
    /// damaged one is set aside (never silently overwritten) and also gives
    /// the defaults.
    pub fn load() -> Self {
        let path = Self::path();
        // Another program (an antivirus, a sync client) may hold the file
        // for a moment: try again before giving up on it.
        let mut read = std::fs::read(&path);
        for _ in 0..10 {
            match &read {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    read = std::fs::read(&path);
                }
                _ => break,
            }
        }
        let mut config = match read {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                // There, but not to be read. Never overwrite what cannot be
                // read: this run keeps its settings to itself.
                log::error!("config cannot be read ({error}); running without saving");
                Self { frozen: true, ..Self::default() }
            }
            Ok(bytes) => Self::parse(&bytes).unwrap_or_else(|error| {
                // Damaged: put aside under a name of its own, so that a
                // second damaged file never replaces the first.
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
                let aside = path.with_file_name(format!("config.broken-{stamp}.json"));
                log::error!("config is damaged ({error}); kept as {} and starting fresh", aside.display());
                match std::fs::rename(&path, &aside) {
                    Ok(()) => Self::default(),
                    Err(error) => {
                        log::error!("could not put the damaged config aside ({error}); running without saving");
                        Self { frozen: true, ..Self::default() }
                    }
                }
            }),
        };
        // Also gives a fresh start its first profile.
        config.repair();
        config
    }

    /// Write the config now, atomically (see `Encoded::write`).
    #[cfg(test)]
    pub fn save(&self) -> std::io::Result<()> {
        match self.encode()? {
            Some(encoded) => encoded.write(),
            None => Ok(()),
        }
    }

    /// The config as it is to be written, numbered so that an older one
    /// never overwrites a newer one; `None` for a config that is not to be
    /// saved (one read from a file that could not be read).
    pub fn encode(&self) -> std::io::Result<Option<Encoded>> {
        if self.frozen {
            return Ok(None);
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let number = ENCODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        Ok(Some(Encoded { number, text }))
    }

    /// Every effect chain there is, whatever it sits on.
    pub fn chains_mut(&mut self) -> impl Iterator<Item = &mut ChainSpec> {
        self.sources
            .iter_mut()
            .map(|s| &mut s.fx)
            .chain(self.sinks.iter_mut().map(|s| &mut s.fx))
            .chain(self.links.iter_mut().map(|l| &mut l.fx))
            .chain(self.blocks.iter_mut().map(|b| &mut b.fx))
            .chain(self.cables.iter_mut().map(|c| &mut c.fx))
            .chain(self.presets.iter_mut().map(|p| &mut p.chain))
    }

    /// Make every gate and compressor that follows a source which does not
    /// exist follow its own line again. Left alone, such an effect stays
    /// keyed to nothing, and so stays silent or open, until somebody happens
    /// to open its window and the window tidies it up.
    ///
    /// The chains of the live profile follow its own sources. Those shared by
    /// every profile (in cables and presets) may follow a source of any
    /// profile: switching profiles must not take their key away for good.
    pub fn clear_stale_keys(&mut self) {
        self.clear_stale_setup_keys();
        let anywhere: Vec<Id> = self.sources.iter().chain(self.stored_setups().flat_map(|s| &s.sources)).map(|s| s.id).collect();
        let shared = self.cables.iter_mut().map(|c| &mut c.fx).chain(self.presets.iter_mut().map(|p| &mut p.chain));
        for chain in shared {
            clear_keys(chain, &anywhere);
        }
    }

    /// `clear_stale_keys` for the chains of the live setup only.
    fn clear_stale_setup_keys(&mut self) {
        let sources: Vec<Id> = self.sources.iter().map(|s| s.id).collect();
        let chains = self
            .sources
            .iter_mut()
            .map(|s| &mut s.fx)
            .chain(self.sinks.iter_mut().map(|s| &mut s.fx))
            .chain(self.links.iter_mut().map(|l| &mut l.fx))
            .chain(self.blocks.iter_mut().map(|b| &mut b.fx));
        for chain in chains {
            clear_keys(chain, &sources);
        }
    }

    /// Drop anything inconsistent a hand-edited file might contain, in every
    /// profile, and give a file from before profiles its one profile.
    pub(crate) fn repair(&mut self) {
        let mut highest = self.repair_setup();
        for index in 0..self.profiles.len() {
            if let Some(mut setup) = self.profiles[index].setup.take() {
                self.swap_setup(&mut setup);
                highest = highest.max(self.repair_setup());
                self.swap_setup(&mut setup);
                self.profiles[index].setup = Some(setup);
            }
        }
        let profiles = self.profiles.iter().map(|p| p.id).max().unwrap_or(0);
        self.next_id = self.next_id.max(highest.max(profiles).saturating_add(1));
        if self.next_id >= crate::core::CABLE_FX {
            // Only a file written by hand gets here: numbering starts over
            // above what is in use.
            self.next_id = highest.max(profiles).min(crate::core::CABLE_FX / 2) + 1;
        }
        self.ensure_profiles();

        let mut cable_ids = std::collections::HashSet::new();
        self.cables.retain(|c| c.id != 0 && cable_ids.insert(c.id));
        self.cables.truncate(MAX_CABLES);
        self.presets.retain(|preset| !preset.name.trim().is_empty());
        self.presets.truncate(MAX_PRESETS);
        self.clear_stale_keys();
        if !self.settings.listen_gain.is_finite() {
            self.settings.listen_gain = 1.0;
        }
        self.settings.ui_scale = self.settings.ui_scale.map(clamp_scale);
        self.settings.cue_gain = if self.settings.cue_gain.is_finite() { self.settings.cue_gain.clamp(0.0, CUE_GAIN_MAX) } else { 1.0 };
    }

    /// `repair` for the live setup. Returns the highest id in it.
    fn repair_setup(&mut self) -> Id {
        // Ids from `core::CABLE_FX` up name other things (the effects of a
        // cable, the "previous" key of a switch, a block's silence): an id
        // up there in a file is not kept.
        let mut seen = std::collections::HashSet::new();
        let own = |id: Id| id != 0 && id < crate::core::CABLE_FX;
        self.sources.retain(|s| own(s.id) && seen.insert(s.id));
        self.sinks.retain(|s| own(s.id) && seen.insert(s.id));
        self.blocks.retain(|b| own(b.id) && seen.insert(b.id));
        let real_sources: Vec<Id> = self.sources.iter().map(|s| s.id).collect();
        for block in &mut self.blocks {
            block.source = block.source.filter(|source| real_sources.contains(source));
        }
        // A cable starts at a source or at a block.
        let sources: Vec<Id> = real_sources.iter().copied().chain(self.blocks.iter().map(|b| b.id)).collect();
        let sinks: Vec<Id> = self.sinks.iter().map(|s| s.id).collect();
        let mut pairs = std::collections::HashSet::new();
        self.links.retain(|l| {
            own(l.id)
                && seen.insert(l.id)
                && sources.contains(&l.source)
                && sinks.contains(&l.sink)
                && pairs.insert((l.source, l.sink))
        });
        self.switches.retain(|group| own(group.id) && seen.insert(group.id));
        self.sync_switches();
        let highest = seen.into_iter().max().unwrap_or(0);

        let mut no_legacy: Vec<EqSpec> = vec![EqSpec::default(); self.blocks.len()];
        let chains = self
            .blocks
            .iter_mut()
            .zip(&mut no_legacy)
            .map(|(b, legacy)| (&mut b.fx, legacy))
            .chain(self.sources.iter_mut().map(|s| (&mut s.fx, &mut s.legacy_eq)))
            .chain(self.sinks.iter_mut().map(|s| (&mut s.fx, &mut s.legacy_eq)))
            .chain(self.links.iter_mut().map(|l| (&mut l.fx, &mut l.legacy_eq)));
        for (chain, legacy) in chains {
            adopt_legacy_eq(chain, legacy);
            // Inside a chain the slot's switch is the only switch.
            let mut ids = std::collections::HashSet::new();
            chain.slots.retain(|slot| ids.insert(slot.id));
            chain.slots.truncate(linemix_engine::fx::MAX_EFFECTS);
            for slot in &mut chain.slots {
                if let Effect::Eq(eq) = &mut slot.effect {
                    eq.enabled = true;
                }
            }
        }
        self.clear_stale_setup_keys();
        self.name_lines_after_cables();
        highest
    }

    /// A copy of block `id` beside it: its effects with their settings and
    /// the source it hangs on, under a name of its own. Not its cables, so
    /// that nothing is heard twice until the copy is plugged in somewhere;
    /// not its key, which stays the original's. Returns the copy's id.
    pub fn duplicate_block(&mut self, id: Id, copy_word: &str) -> Option<Id> {
        let index = self.blocks.iter().position(|b| b.id == id)?;
        let mut copy = self.blocks[index].clone();
        copy.id = self.allocate_id();
        copy.hotkey = None;
        // Every plugin runs as a copy of its own; every sound of a soundboard
        // is a sound of its own, without a key (one press is not to play
        // two of the same sound).
        for slot in &mut copy.fx.slots {
            slot.key_id = 0;
            slot.key = None;
            match &mut slot.effect {
                linemix_engine::Effect::Plugin(spec) => spec.instance = self.allocate_id(),
                linemix_engine::Effect::Soundboard(spec) => {
                    for pad in &mut spec.pads {
                        pad.id = self.allocate_id();
                        pad.key = None;
                    }
                }
                _ => {}
            }
        }
        let base = format!("{} ({copy_word})", self.blocks[index].name.trim());
        let taken: Vec<String> = self.blocks.iter().map(|b| b.name.clone()).collect();
        copy.name = (1..)
            .map(|number| if number == 1 { base.clone() } else { format!("{base} {number}") })
            .find(|name| !taken.contains(name))
            .unwrap_or(base);
        let new = copy.id;
        self.blocks.insert(index + 1, copy);
        Some(new)
    }

    /// A config as saved. A file saved again by hand in Notepad or by a
    /// script may start with a byte-order mark; it is the same file.
    pub(crate) fn parse(bytes: &[u8]) -> serde_json::Result<Config> {
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let mut config: Config = serde_json::from_slice(bytes)?;
        if config.version < VERSION {
            // Settings saved by 1.0.3 or before: what they mean is kept.
            // (The builds between 1.0.3 and 1.0.4, which wrote version 1
            // too, are told by a setting only they have.)
            #[derive(Deserialize)]
            struct Head {
                #[serde(default)]
                settings: Option<serde_json::Value>,
            }
            let newer_build = serde_json::from_slice::<Head>(bytes).ok().and_then(|head| head.settings).is_some_and(|settings| settings.get("check_updates").is_some());
            if !newer_build {
                config.chains_mut().for_each(autotune_as_before);
                config.stored_chains_mut().for_each(autotune_as_before);
            }
            config.version = VERSION;
        }
        Ok(config)
    }

    pub fn allocate_id(&mut self) -> Id {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use linemix_engine::fx::{CompressorSpec, GateSpec};

    #[test]
    fn autotune_saved_by_an_older_version_sounds_as_it_did() {
        let voice = |tune: f32| serde_json::json!({ "slots": [{ "id": 1, "enabled": true, "effect": { "type": "voice", "tune": tune } }] });
        let tune_of = |config: &Config| match &config.blocks[0].fx.slots[0].effect {
            linemix_engine::Effect::Voice(spec) => spec.tune,
            _ => unreachable!(),
        };
        let file = |version: u32, settings: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({ "version": version, "settings": settings, "blocks": [{ "id": 7, "name": "Голос", "fx": voice(1.0) }] })).unwrap()
        };
        // 1.0.3: full strength was the whole way at the speed set, which is
        // 30% now.
        let old = Config::parse(&file(1, serde_json::json!({ "language": "ru" }))).unwrap();
        assert!((tune_of(&old) - 0.3).abs() < 1e-6, "{}", tune_of(&old));
        assert_eq!(old.version, VERSION);
        // Read again once saved: left alone.
        let again = Config::parse(&serde_json::to_vec(&old).unwrap()).unwrap();
        assert!((tune_of(&again) - 0.3).abs() < 1e-6);
        // A build between the two versions already meant the new strength.
        let between = Config::parse(&file(1, serde_json::json!({ "language": "ru", "check_updates": true }))).unwrap();
        assert_eq!(tune_of(&between), 1.0);
        let new = Config::parse(&file(VERSION, serde_json::json!({ "check_updates": true }))).unwrap();
        assert_eq!(tune_of(&new), 1.0);
    }

    #[test]
    fn when_github_last_answered_is_kept_and_a_file_without_it_reads_as_never() {
        let from_before = Config::parse(&serde_json::to_vec(&serde_json::json!({ "version": 1, "settings": { "language": "ru" } })).unwrap()).unwrap();
        assert_eq!(from_before.update_asked, None);
        assert!(!serde_json::to_string(&from_before).unwrap().contains("update_asked"), "nothing is written of what never was");
        let config = Config { update_asked: Some(1_800_000_000), ..Config::default() };
        let again = Config::parse(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert_eq!(again.update_asked, Some(1_800_000_000));
    }

    #[test]
    fn saves_over_an_existing_file_and_loads_back() {
        let dir = std::env::temp_dir().join(format!("linemix-test-{}", std::process::id()));
        // Safe: this is the only test that touches the environment.
        unsafe { std::env::set_var("APPDATA", &dir) };

        let mut config = Config::default();
        config.cables.push(Cable {
            id: 1,
            name: "Стрим".into(),
            quality: CableQuality::Studio,
            enabled: true,
            default_roles: 0,
            fx: Default::default(),
        });
        config.save().expect("first save");
        config.settings.latency_ms = 40;
        config.save().expect("save over the existing file");

        let loaded = Config::load();
        assert_eq!(loaded.cables, config.cables);
        assert_eq!(loaded.settings.latency_ms, 40);
        assert!(!Config::path().with_extension("json.tmp").exists(), "temporary file left behind");

        // Made ready to write and not written is not saved: on its way out
        // the program looks at this last.
        assert!(all_written());
        config.settings.latency_ms = 60;
        let ready = config.encode().unwrap().expect("to be saved");
        assert!(!all_written());
        ready.write().expect("save what was made ready");
        assert!(all_written());
        assert_eq!(Config::load().settings.latency_ms, 60);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_equaliser_from_an_earlier_version_becomes_the_first_effect() {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic",
                         "eq": {"enabled": true, "preamp_db": -3.0, "bands": [{"freq": 100.0, "gain_db": 4.0}]}}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "out"}, "name": "Out",
                       "eq": {"enabled": false, "preamp_db": 2.0}}],
            "links": [{"id": 3, "source": 1, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        let source = &config.sources[0].fx.slots;
        assert_eq!(source.len(), 1);
        assert!(source[0].enabled);
        assert!(matches!(&source[0].effect, Effect::Eq(eq) if eq.preamp_db == -3.0 && eq.bands.len() == 1));
        // Switched off before, switched off now, settings kept.
        let sink = &config.sinks[0].fx.slots;
        assert!(!sink[0].enabled);
        assert!(matches!(&sink[0].effect, Effect::Eq(eq) if eq.preamp_db == 2.0 && eq.enabled));
        assert!(config.links[0].fx.slots.is_empty());
        // And it is written in the new form only.
        let saved = serde_json::to_string(&config).unwrap();
        assert!(!saved.contains("\"eq\":{\"enabled"), "{saved}");
        let again: Config = serde_json::from_str(&saved).unwrap();
        assert_eq!(again.sources[0].fx, config.sources[0].fx);
    }

    #[test]
    fn effects_keyed_to_a_source_that_is_gone_follow_their_own_line_again() {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "out"}, "name": "Out"}],
            "links": [{"id": 3, "source": 1, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        let keyed = |key: Id| {
            let gate = GateSpec { key: Some(key), ..GateSpec::default() };
            let compressor = CompressorSpec { key: Some(key), ..CompressorSpec::default() };
            ChainSpec::from_slots(vec![
                Slot { id: 1, enabled: true, effect: Effect::Gate(gate), key_id: 0, key: None, key_mode: Default::default() },
                Slot { id: 2, enabled: true, effect: Effect::Compressor(compressor), key_id: 0, key: None, key_mode: Default::default() },
            ])
        };
        // Some follow the source that exists, some one that does not, on
        // every kind of line and in the presets.
        config.sources[0].fx = keyed(77);
        config.sinks[0].fx = keyed(1);
        config.links[0].fx = keyed(78);
        config.presets.push(FxPreset { name: "ducking".into(), chain: keyed(79) });
        config.clear_stale_keys();
        let keys = |chain: &ChainSpec| -> Vec<Option<Id>> {
            chain
                .slots
                .iter()
                .map(|slot| match &slot.effect {
                    Effect::Gate(spec) => spec.key,
                    Effect::Compressor(spec) => spec.key,
                    _ => unreachable!(),
                })
                .collect()
        };
        assert_eq!(keys(&config.sources[0].fx), [None, None]);
        assert_eq!(keys(&config.sinks[0].fx), [Some(1), Some(1)]);
        assert_eq!(keys(&config.links[0].fx), [None, None]);
        assert_eq!(keys(&config.presets[0].chain), [None, None]);
        // Loading does the same.
        let mut again = config.clone();
        again.sinks[0].fx = keyed(55);
        again.repair();
        assert_eq!(keys(&again.sinks[0].fx), [None, None]);
    }

    #[test]
    fn window_places_are_shared_by_profiles_and_forgotten_with_what_they_were_about() {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic",
                         "fx": {"slots": [{"id": 4, "enabled": true, "effect": {"type": "gate"}}]}}],
            "blocks": [{"id": 5, "name": "Voice"}],
            "cables": [{"id": 2, "name": "Stream", "fx": {"slots": [{"id": 1, "enabled": true, "effect": {"type": "limiter"}}]}}],
            "profiles": [{"id": 10, "name": "One"},
                         {"id": 11, "name": "Two", "setup": {"sinks": [{"id": 7, "kind": {"type": "device", "endpoint": "out"}, "name": "Out"}]}}],
            "active_profile": 10,
            "windows": {"settings": [100, 200], "cables": [-1500, 40], "fx:1": [1, 2], "effect:1:4": [3, 4], "effect:1:9": [5, 6],
                        "fx:7": [7, 8], "fx:99": [9, 10], "switch:5": [11, 12], "switch:6": [13, 14],
                        "effect:1099511627778:1": [15, 16], "fx:1099511627779": [17, 18], "nonsense:x": [0, 0]}
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.forget_lost_places();
        let kept: Vec<&str> = config.windows.keys().map(String::as_str).collect();
        // A line of the profile that is not live keeps its place; the
        // effect and line that exist nowhere, the block that is not one and
        // the cable that is not there lose theirs. What is not about
        // anything in particular stays.
        assert_eq!(
            kept,
            ["cables", "effect:1099511627778:1", "effect:1:4", "fx:1", "fx:7", "nonsense:x", "settings", "switch:5"]
        );
        assert_eq!(config.windows["cables"], [-1500, 40]);
        // Written where every profile reads it, and read back the same.
        let again: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.windows, config.windows);
        // A file without any says nothing about them.
        assert!(!serde_json::to_string(&Config::default()).unwrap().contains("windows"));
    }

    #[test]
    fn blocks_keep_their_cables_and_lose_only_what_no_longer_exists() {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "out"}, "name": "Out"}],
            "blocks": [{"id": 3, "name": "Voice", "source": 1},
                       {"id": 4, "name": "Orphan", "source": 99, "enabled": false}],
            "links": [{"id": 5, "source": 3, "sink": 2}, {"id": 6, "source": 1, "sink": 2},
                      {"id": 7, "source": 98, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        // Switched on unless saved otherwise; a source that is gone is unplugged.
        assert!(config.blocks[0].enabled && config.blocks[0].source == Some(1));
        assert!(!config.blocks[1].enabled && config.blocks[1].source.is_none());
        // The same source reaches the same output directly and through a
        // block; both cables stay. The one from nowhere goes.
        let cables: Vec<Id> = config.links.iter().map(|link| link.id).collect();
        assert_eq!(cables, [5, 6]);
        // 8 went to the one profile a file from before profiles is given.
        assert_eq!(config.next_id, 9);
    }

    /// Two sources, two outputs, one block fed by source 1.
    fn wired() -> Config {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "a"}, "name": "A"},
                        {"id": 2, "kind": {"type": "device", "endpoint": "b"}, "name": "B"}],
            "sinks": [{"id": 3, "kind": {"type": "device", "endpoint": "x"}, "name": "X"},
                      {"id": 4, "kind": {"type": "device", "endpoint": "y"}, "name": "Y"}],
            "blocks": [{"id": 5, "name": "Voice", "source": 1}],
            "links": [{"id": 6, "source": 1, "sink": 3}, {"id": 7, "source": 1, "sink": 4},
                      {"id": 8, "source": 2, "sink": 3}, {"id": 9, "source": 5, "sink": 3}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        config
    }

    #[test]
    fn the_interface_grows_by_itself_only_on_large_screens() {
        // Full HD, or a laptop Windows scales to 125%: as Windows has it.
        assert_eq!(auto_scale(1080.0), 1.0);
        assert_eq!(auto_scale(864.0), 1.0);
        // 2K at 100%, 4K at 150%: a little larger; 4K at 100%: larger still.
        assert_eq!(auto_scale(1440.0), 1.15);
        assert_eq!(auto_scale(2160.0), 1.3);
        // A size from a file is held to the ones offered.
        assert_eq!(clamp_scale(9.0), 1.5);
        assert_eq!(clamp_scale(f32::NAN), 1.0);
    }

    #[test]
    fn a_right_click_on_a_dot_takes_away_what_is_attached_there() {
        let config = wired();
        // A source: its cables to outputs and its feed into the block.
        assert_eq!(config.cut_at(1, false), Cut { links: vec![6, 7], unplug: vec![5] });
        assert_eq!(config.cut_at(2, false), Cut { links: vec![8], unplug: vec![] });
        // An output: every cable into it, wherever from.
        assert_eq!(config.cut_at(3, false), Cut { links: vec![6, 8, 9], unplug: vec![] });
        // A block: the feed on the input dot, the cables on the output dot.
        assert_eq!(config.cut_at(5, true), Cut { links: vec![], unplug: vec![5] });
        assert_eq!(config.cut_at(5, false), Cut { links: vec![9], unplug: vec![] });
        // Nothing to unplug from a block that has no source; unknown ids do nothing.
        let mut loose = config.clone();
        loose.blocks[0].source = None;
        assert_eq!(loose.cut_at(5, true), Cut::default());
        assert_eq!(config.cut_at(99, true), Cut::default());
    }

    #[test]
    fn what_is_at_a_dot_is_listed_with_the_other_ends() {
        let config = wired();
        let seen = |id, input| -> Vec<(Attached, Id, bool)> {
            config.attachments(id, input).iter().map(|a| (a.what, a.other, a.outgoing)).collect()
        };
        // Source 2 has one cable, to output 3.
        assert_eq!(seen(2, false), [(Attached::Link(8), 3, true)]);
        // Source 1: two cables and a feed, each leading where it should.
        assert_eq!(seen(1, false), [(Attached::Link(6), 3, true), (Attached::Link(7), 4, true), (Attached::Feed(5), 5, true)]);
        // An output's dot lists where its cables come from, upstream.
        assert_eq!(seen(3, false), [(Attached::Link(6), 1, false), (Attached::Link(8), 2, false), (Attached::Link(9), 5, false)]);
        // A block's input has its source; an output with one cable lists it; an unknown id has nothing.
        assert_eq!(seen(5, true), [(Attached::Feed(5), 1, false)]);
        assert_eq!(seen(4, false), [(Attached::Link(7), 1, false)]);
        assert!(seen(99, false).is_empty());
    }

    #[test]
    fn a_middle_drag_takes_the_hovered_cable_or_else_the_newest() {
        let config = wired();
        // One cable: that one, hovered or not.
        let one = newest_first(config.attachments(2, false));
        assert_eq!(grabbed_cable(&one, None).map(|a| a.what), Some(Attached::Link(8)));
        assert_eq!(grabbed_cable(&one, Some(0)).map(|a| a.what), Some(Attached::Link(8)));
        // Several: newest (highest id) first; a feed counts by its block's id.
        let list = newest_first(config.attachments(1, false));
        let order: Vec<Attached> = list.iter().map(|a| a.what).collect();
        assert_eq!(order, [Attached::Link(7), Attached::Link(6), Attached::Feed(5)]);
        assert_eq!(grabbed_cable(&list, None).map(|a| a.what), Some(Attached::Link(7)));
        assert_eq!(grabbed_cable(&list, Some(1)).map(|a| a.what), Some(Attached::Link(6)));
        assert_eq!(grabbed_cable(&list, Some(2)).map(|a| a.what), Some(Attached::Feed(5)));
        assert_eq!(grabbed_cable(&list, Some(9)).map(|a| a.what), Some(Attached::Link(7)));
        assert_eq!(grabbed_cable(&[], None), None);
        // Which end comes loose: the one at the dot it was taken from.
        assert!(list[0].moving().upstream);
        assert!(!newest_first(config.attachments(3, false))[0].moving().upstream);
    }

    #[test]
    fn a_loose_cable_end_is_taken_only_where_connecting_would_be_allowed() {
        let mut config = wired();
        config.blocks.push(Block { id: 10, name: "Other".into(), source: None, enabled: true, hotkey: None, fx: Default::default() });
        let link = |id, upstream| Moving { what: Attached::Link(id), upstream };
        // Output end of 1 -> 3: output 4 already has a cable from 1; 3 is where it is.
        assert!(!config.can_take(link(6, false), 4));
        assert!(!config.can_take(link(6, false), 3));
        // ...a source or a block is no place for an output end.
        assert!(!config.can_take(link(6, false), 2));
        assert!(!config.can_take(link(6, false), 5));
        // 2 -> 3 may go to output 4, and its source end to a block, but not to 1 or 5, which
        // already reach output 3.
        assert!(config.can_take(link(8, false), 4));
        assert!(!config.can_take(link(8, true), 1));
        assert!(!config.can_take(link(8, true), 5));
        assert!(config.can_take(link(8, true), 10));
        // An output cannot start a cable.
        assert!(!config.can_take(link(7, true), 4));
        assert!(config.can_take(link(7, true), 2));
        // A feed: its source end goes to another source only; its block end to another block only.
        let feed = |upstream| Moving { what: Attached::Feed(5), upstream };
        assert!(config.can_take(feed(true), 2));
        assert!(!config.can_take(feed(true), 1));
        assert!(!config.can_take(feed(true), 10));
        assert!(config.can_take(feed(false), 10));
        assert!(!config.can_take(feed(false), 5));
        assert!(!config.can_take(feed(false), 3));
        // A cable that is gone cannot be moved.
        assert!(!config.can_take(link(77, true), 2));
    }

    #[test]
    fn letting_go_of_a_carried_end_plugs_it_in_unplugs_it_or_puts_it_back() {
        let config = wired();
        let moving = Moving { what: Attached::Link(8), upstream: false };
        // Over empty space: pulled out.
        assert_eq!(config.dropped_on(moving, None), Dropped::Unplug);
        // Over an output that can take it: plugged in there.
        assert_eq!(config.dropped_on(moving, Some(4)), Dropped::Plug(4));
        // Over one that refuses (a source, or where it already was): put back.
        assert_eq!(config.dropped_on(moving, Some(1)), Dropped::Back);
        assert_eq!(config.dropped_on(moving, Some(3)), Dropped::Back);
    }

    #[test]
    fn a_moved_cable_is_the_same_cable() {
        let mut config = wired();
        {
            let link = config.links.iter_mut().find(|l| l.id == 8).unwrap();
            link.gain = 0.5;
            link.muted = true;
            link.hotkey = Some(Hotkey { combo: Combo::plain(0x70), mode: HotkeyMode::HoldOn, block: true, cue: false });
            link.fx = ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Gate(GateSpec::default()), key_id: 0, key: None, key_mode: Default::default() }]);
        }
        let before = config.links.iter().find(|l| l.id == 8).unwrap().clone();
        let count = config.links.len();
        // Refused: nothing changes.
        assert!(!config.move_end(Moving { what: Attached::Link(8), upstream: true }, 1));
        assert_eq!(config.links.iter().find(|l| l.id == 8).unwrap().source, 2);
        // Allowed: its output end moves from 3 to 4.
        assert!(config.move_end(Moving { what: Attached::Link(8), upstream: false }, 4));
        let after = config.links.iter().find(|l| l.id == 8).unwrap();
        assert_eq!((after.source, after.sink), (2, 4));
        assert_eq!((after.gain, after.muted, after.hotkey, &after.fx), (before.gain, before.muted, before.hotkey, &before.fx));
        assert_eq!(config.links.len(), count);
        // A feed moves from one block to another.
        config.blocks.push(Block { id: 10, name: "Other".into(), source: None, enabled: true, hotkey: None, fx: Default::default() });
        assert!(config.move_end(Moving { what: Attached::Feed(5), upstream: false }, 10));
        assert_eq!((config.blocks[0].source, config.blocks[1].source), (None, Some(1)));
    }

    #[test]
    fn a_bypassed_block_runs_the_same_slots_switched_off() {
        let mut config = wired();
        let slot = |id, enabled| Slot { id, enabled, effect: Effect::Gate(GateSpec::default()), key_id: 0, key: None, key_mode: Default::default() };
        config.blocks[0].fx = ChainSpec::from_slots(vec![slot(10, true), slot(11, false), slot(12, true)]);
        let block = &config.blocks[0];
        // On: exactly as set.
        assert_eq!(block.chain_for_engine(false), block.fx);
        // Bypassed: nothing runs, but the slots and their ids are all still there.
        let bypassed = block.chain_for_engine(true);
        assert_eq!(bypassed.slots.iter().map(|s| s.id).collect::<Vec<_>>(), [10, 11, 12]);
        assert!(bypassed.slots.iter().all(|s| !s.enabled));
        // The block's own settings are untouched.
        assert!(block.fx.slots[0].enabled);
    }

    #[test]
    fn a_block_without_a_hotkey_in_an_old_file_has_none() {
        let config = wired();
        assert!(config.blocks[0].hotkey.is_none());
    }

    #[test]
    fn a_hotkey_from_before_interception_is_let_through() {
        let hotkey: Hotkey = serde_json::from_str(r#"{"combo": {"key": 44}, "mode": "hold_on"}"#).unwrap();
        assert!(!hotkey.block);
        // And "let through" is not written at all, so old versions read it.
        assert!(!serde_json::to_string(&hotkey).unwrap().contains("block"));
    }

    #[test]
    fn a_config_saved_again_with_a_byte_order_mark_is_still_read() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(serde_json::to_string(&wired()).unwrap().as_bytes());
        let config = Config::parse(&bytes).unwrap();
        assert_eq!((config.sources.len(), config.blocks[0].name.as_str()), (2, "Voice"));
    }

    #[test]
    fn a_duplicated_block_keeps_its_effects_and_source_but_not_its_cables_or_key() {
        let mut config = wired();
        config.blocks[0].fx.slots.push(Slot { id: 1, effect: Effect::Eq(EqSpec::default()), enabled: true, key_id: 0, key: None, key_mode: Default::default() });
        config.blocks[0].hotkey = Some(Hotkey { combo: Combo::plain(0x70), mode: HotkeyMode::Toggle, block: false, cue: true });
        let copy = config.duplicate_block(5, "copy").unwrap();
        let again = config.duplicate_block(5, "copy").unwrap();
        let names: Vec<&str> = config.blocks.iter().map(|b| b.name.as_str()).collect();
        // Each copy right after the original, under a name of its own.
        assert_eq!(names, ["Voice", "Voice (copy) 2", "Voice (copy)"]);
        let made = config.blocks.iter().find(|b| b.id == copy).unwrap();
        assert_eq!((made.source, made.hotkey, &made.fx), (Some(1), None, &config.blocks[0].fx));
        assert!(config.links.iter().all(|l| l.source != copy && l.source != again), "no cable comes along");
        assert!(copy != again && copy != 5 && config.duplicate_block(99, "copy").is_none());
    }

    #[test]
    fn a_key_sound_is_kept_when_the_key_is_recorded_again_and_not_written_when_off() {
        let mut config = wired();
        assert!(config.record(6, Combo::plain(0x7C)));
        config.links.iter_mut().find(|l| l.id == 6).unwrap().hotkey.as_mut().unwrap().cue = true;
        assert!(config.record(6, Combo::plain(0x7D)));
        let hotkey = config.links.iter().find(|l| l.id == 6).unwrap().hotkey.unwrap();
        assert!(hotkey.cue && hotkey.combo == Combo::plain(0x7D));
        let silent = Hotkey { cue: false, ..hotkey };
        assert!(!serde_json::to_string(&silent).unwrap().contains("cue"));
        assert!(serde_json::from_str::<Hotkey>(&serde_json::to_string(&hotkey).unwrap()).unwrap().cue);
    }

    #[test]
    fn recording_a_key_shares_it_and_interception_belongs_to_the_key() {
        let mut config = wired();
        let f13 = Combo::plain(0x7C);
        // Two cables get the same key; neither takes it from the other.
        assert!(config.record(6, f13));
        assert!(config.record(7, f13));
        assert_eq!(config.sharing_key(6), [7]);
        assert_eq!(config.sharing_key(7), [6]);
        assert!(config.sharing_key(8).is_empty());
        // Intercepting is for the key: both get it, and a third thing given
        // the key later gets it too.
        config.set_intercept(f13, true);
        assert!(config.bindings().filter(|(_, h)| h.combo == f13).all(|(_, h)| h.block));
        assert!(config.record(8, f13));
        assert!(config.links.iter().find(|l| l.id == 8).unwrap().hotkey.unwrap().block);
        // Esc alone cancels and leaves the old key.
        assert!(!config.record(8, Combo::plain(0x1B)));
        assert_eq!(config.links.iter().find(|l| l.id == 8).unwrap().hotkey.unwrap().combo, f13);
        // Moving one cable to another key carries its interception along,
        // which the new key's other users then share.
        let f14 = Combo::plain(0x7D);
        assert!(config.record(3, f14));
        assert!(config.record(8, f14));
        assert!(config.intercepts(f14) && config.intercepts(f13));
        config.set_intercept(f14, false);
        assert!(!config.intercepts(f14) && config.intercepts(f13));
    }

    #[test]
    fn the_key_that_saves_the_last_minutes_is_kept_to_linemix_or_given_back_like_any_key() {
        let mut config = wired();
        let f15 = Combo::plain(0x7E);
        assert!(config.record(REWIND_KEY, f15));
        assert!(!config.intercepts(f15));
        config.set_intercept(f15, true);
        assert!(config.settings.rewind_key.unwrap().block && config.intercepts(f15));
        config.set_intercept(f15, false);
        assert!(!config.settings.rewind_key.unwrap().block && !config.intercepts(f15));
    }

    /// `wired` plus blocks 10, 11, 12 (in that order in the column).
    fn with_blocks() -> Config {
        let mut config = wired();
        for (id, name) in [(10, "A"), (11, "B"), (12, "C")] {
            config.blocks.push(Block { id, name: name.into(), source: Some(1), enabled: true, hotkey: None, fx: Default::default() });
        }
        // The profile `wired` was given 10, which these blocks take: like a
        // hand-edited file, the profile is given another id.
        config.repair();
        config.next_id = 20;
        config
    }

    fn the_switch(config: &Config) -> &SwitchGroup {
        assert_eq!(config.switches.len(), 1);
        &config.switches[0]
    }

    #[test]
    fn a_file_from_before_switches_loads_without_any() {
        let config = wired();
        assert!(config.switches.is_empty());
        assert!(!config.block_silenced(5));
        // And the new field is written and read back.
        let mut config = with_blocks();
        config.new_switch(10, "Voices".into());
        let again: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.switches, config.switches);
    }

    #[test]
    fn a_switch_made_from_a_block_holds_it_and_hears_it() {
        let mut config = with_blocks();
        config.blocks[2].hotkey = Some(Hotkey { combo: Combo::plain(0x31), mode: HotkeyMode::HoldOff, block: false, cue: false });
        let id = config.new_switch(11, "Переключатель 1".into());
        assert_eq!(id, 20, "a switch takes a fresh id");
        let group = the_switch(&config);
        assert_eq!((group.name.as_str(), &group.members[..], group.active), ("Переключатель 1", &[11][..], Some(11)));
        // Its key keeps working, as a select: "mute while held" means nothing there.
        assert_eq!(config.blocks[2].hotkey.unwrap().mode, HotkeyMode::Toggle);
        assert!(!config.block_silenced(11));
        // A second switch from the same block moves it there; the empty first one goes.
        let other = config.new_switch(11, "Other".into());
        assert_eq!(the_switch(&config).id, other);
    }

    #[test]
    fn joining_and_leaving_keep_exactly_one_member_heard() {
        let mut config = with_blocks();
        let group = config.new_switch(10, "Voices".into());
        // Joining: silent, the one heard stays heard.
        assert!(config.join_switch(11, group));
        assert!(config.join_switch(12, group));
        assert_eq!(the_switch(&config).members, [10, 11, 12]);
        assert_eq!(the_switch(&config).active, Some(10));
        assert!(config.block_silenced(11) && config.block_silenced(12) && !config.block_silenced(10));
        // No such switch or block: nothing happens.
        assert!(!config.join_switch(12, 999) && !config.join_switch(999, group));
        // Selecting.
        assert!(config.select(11));
        assert!(config.block_silenced(10) && !config.block_silenced(11));
        assert!(!config.select(5), "a block outside every switch cannot be selected");
        // The one heard leaves: the next one takes over.
        config.leave_switch(11);
        assert_eq!(the_switch(&config).members, [10, 12]);
        assert_eq!(the_switch(&config).active, Some(12));
        assert!(!config.block_silenced(11), "out of the switch, it is a block like any other");
        // The last one heard leaves: round to the first.
        config.leave_switch(12);
        assert_eq!(the_switch(&config).active, Some(10));
        // One that is not heard leaves: nothing else changes.
        config.join_switch(11, group);
        config.leave_switch(11);
        assert_eq!(the_switch(&config).active, Some(10));
        // The last member leaves: the empty switch is gone.
        config.leave_switch(10);
        assert!(config.switches.is_empty());
        // Leaving when in none is harmless.
        config.leave_switch(10);
    }

    #[test]
    fn members_follow_the_order_of_the_column() {
        let mut config = with_blocks();
        let group = config.new_switch(12, "Voices".into());
        config.join_switch(10, group);
        config.join_switch(11, group);
        assert_eq!(the_switch(&config).members, [10, 11, 12]);
        // Moving cards in the column moves them in the switch.
        config.blocks.swap(1, 3);
        config.sync_switches();
        assert_eq!(the_switch(&config).members, [12, 11, 10]);
        // A block that is gone is no member; the one heard is kept.
        config.blocks.retain(|b| b.id != 10);
        config.sync_switches();
        assert_eq!(the_switch(&config).members, [12, 11]);
        assert_eq!(the_switch(&config).active, Some(12));
        // Stepping follows the same order, round at both ends.
        assert_eq!(config.step_switch(group, true), Some(11));
        assert_eq!(config.step_switch(group, true), Some(12));
        assert_eq!(config.step_switch(group, false), Some(11));
        assert_eq!(config.step_switch(group, false), Some(12));
        assert_eq!(config.step_switch(999, true), None);
    }

    #[test]
    fn a_hand_edited_file_gets_consistent_switches() {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "blocks": [{"id": 3, "name": "A", "source": 1}, {"id": 4, "name": "B", "source": 1}],
            "switches": [{"id": 7, "name": "One", "members": [4, 3, 99], "active": 99},
                         {"id": 8, "name": "Two", "members": [3]},
                         {"id": 9, "name": "Empty"},
                         {"id": 3, "name": "Clash", "members": [4]}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        // The unknown member goes, the order is the column's, someone is
        // heard; a block is in one switch only; empty ones and ones whose id
        // is taken go.
        assert_eq!(the_switch(&config).id, 7);
        assert_eq!(the_switch(&config).members, [3, 4]);
        assert_eq!(the_switch(&config).active, Some(3));
        assert!(config.next_id > 9);
    }

    // ---- Profiles -----------------------------------------------------

    fn plugin(instance: u64) -> Slot {
        let spec = linemix_engine::PluginSpec { instance, path: "x.vst3".into(), name: "X".into(), state: "s".into(), blocked: false, at_48k: false };
        Slot { id: instance, enabled: true, effect: Effect::Plugin(spec), key_id: 0, key: None, key_mode: Default::default() }
    }

    fn plugin_instances(chains: Vec<&ChainSpec>) -> Vec<u64> {
        chains
            .into_iter()
            .flat_map(|chain| &chain.slots)
            .filter_map(|slot| match &slot.effect {
                Effect::Plugin(spec) => Some(spec.instance),
                _ => None,
            })
            .collect()
    }

    /// `with_blocks` with a switch of blocks 10 and 11 (keys on it and on
    /// cable 6), and plugins on the microphone and on block 10.
    fn routed() -> Config {
        let mut config = with_blocks();
        config.links.push(Link { id: 19, source: 10, sink: 4, gain: 1.0, muted: false, hotkey: None, fx: Default::default(), legacy_eq: Default::default() });
        let group = config.new_switch(10, "Voices".into());
        config.join_switch(11, group);
        config.switches[0].next_hotkey = Some(Hotkey { combo: Combo::plain(0x70), mode: HotkeyMode::Toggle, block: false, cue: false });
        config.links[0].hotkey = Some(Hotkey { combo: Combo::plain(0x75), mode: HotkeyMode::Toggle, block: false, cue: false });
        config.sources[0].fx = ChainSpec::from_slots(vec![plugin(30)]);
        config.blocks.iter_mut().find(|b| b.id == 10).unwrap().fx = ChainSpec::from_slots(vec![plugin(31)]);
        config.next_id = 40;
        config
    }

    #[test]
    fn a_file_from_before_profiles_becomes_one_profile_holding_everything() {
        let text = r#"{
            "settings": {"language": "ru"},
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "out"}, "name": "Out"}],
            "links": [{"id": 3, "source": 1, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        assert_eq!(config.profiles.len(), 1);
        let profile = &config.profiles[0];
        assert_eq!((profile.name.as_str(), profile.id, config.active_profile), ("Профиль 1", 4, 4));
        assert!(profile.setup.is_none() && profile.hotkey.is_none(), "the live profile's setup is the file's own");
        assert_eq!((config.sources.len(), config.sinks.len(), config.links.len()), (1, 1, 1));
        // Repairing again changes nothing; written and read back, it is the same.
        config.repair();
        assert_eq!(config.profiles.len(), 1);
        let again: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.active_profile, 4);
        assert_eq!(again.profiles[0].name, "Профиль 1");
        // In English, and on a fresh start.
        let mut english: Config = serde_json::from_str(r#"{"settings": {"language": "en"}}"#).unwrap();
        english.repair();
        assert_eq!(english.profiles[0].name, "Profile 1");
    }

    #[test]
    fn switching_keeps_the_live_setup_and_brings_out_the_other() {
        let mut config = routed();
        let first = config.active_profile;
        let before = serde_json::to_string(&config.live_setup()).unwrap();
        let second = config.new_profile("Игры".into());
        // Made, not switched to.
        assert_eq!(config.active_profile, first);
        assert!(config.switch_profile(second));
        assert_eq!(config.active_profile, second);
        assert!(config.sources.is_empty() && config.sinks.is_empty() && config.blocks.is_empty());
        assert!(config.links.is_empty() && config.switches.is_empty());
        assert!(config.active().unwrap().setup.is_none());
        let kept = config.profiles.iter().find(|p| p.id == first).unwrap().setup.as_ref().unwrap();
        assert_eq!(serde_json::to_string(kept).unwrap(), before);
        // What is done in the second stays there.
        config.sources.push(Source {
            id: 90,
            kind: SourceKind::Device { endpoint: "game".into() },
            name: "Game".into(),
            fallback: false,
            fallback_to: None,
            gain: 1.0,
            muted: false,
            channels: Default::default(),
            pair: 0,
            hotkey: None,
            fx: Default::default(),
            sound: Default::default(),
            legacy_eq: Default::default(),
            awaiting: None,
            known: None,
        });
        assert!(config.switch_profile(first));
        assert_eq!(serde_json::to_string(&config.live_setup()).unwrap(), before);
        let other = config.profiles.iter().find(|p| p.id == second).unwrap().setup.as_ref().unwrap();
        assert_eq!(other.sources.len(), 1);
        // Switching to the live one or to nothing changes nothing.
        assert!(!config.switch_profile(first));
        assert!(!config.switch_profile(12345));
        assert_eq!(serde_json::to_string(&config.live_setup()).unwrap(), before);
        // And it survives a save and a load.
        let mut again: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        again.repair();
        assert!(again.switch_profile(second));
        assert_eq!(again.sources[0].name, "Game");
    }

    #[test]
    fn switching_leaves_what_all_profiles_share_alone() {
        let mut config = routed();
        config.cables.push(Cable { id: 1, name: "Стрим".into(), quality: CableQuality::Studio, enabled: true, default_roles: 3, fx: ChainSpec::from_slots(vec![plugin(32)]) });
        config.presets.push(FxPreset { name: "voice".into(), chain: ChainSpec::from_slots(vec![plugin(33)]) });
        config.settings.latency_ms = 40;
        config.settings.language = Some(Language::En);
        config.settings.accent = Some([1, 2, 3]);
        config.settings.listen_device = Some("phones".into());
        let shared = |config: &Config| {
            (config.cables.clone(), config.presets.clone(), serde_json::to_string(&config.settings).unwrap())
        };
        let before = shared(&config);
        let second = config.new_profile("B".into());
        let copy = config.copy_profile(config.active_profile, "C".into()).unwrap();
        config.switch_profile(second);
        assert_eq!(shared(&config), before);
        config.switch_profile(copy);
        assert_eq!(shared(&config), before);
    }

    /// Every id in a setup, and what it is.
    fn ids_of(setup: &Setup) -> Vec<(Id, String)> {
        let what = |kind: &str, id: Id, name: &str| (id, format!("{kind} {name}"));
        setup
            .sources
            .iter()
            .map(|s| what("source", s.id, &s.name))
            .chain(setup.sinks.iter().map(|s| what("sink", s.id, &s.name)))
            .chain(setup.blocks.iter().map(|b| what("block", b.id, &b.name)))
            .chain(setup.links.iter().map(|l| what("link", l.id, &format!("{}>{}", l.source, l.sink))))
            .chain(setup.switches.iter().map(|g| what("switch", g.id, &g.name)))
            .collect()
    }

    #[test]
    fn an_id_means_one_thing_in_every_profile_and_one_in_each() {
        let mut config = routed();
        let first = config.active_profile;
        let empty = config.new_profile("B".into());
        let copy = config.copy_profile(first, "C".into()).unwrap();
        // Things made later, in one profile, take fresh ids.
        config.switch_profile(empty);
        let id = config.allocate_id();
        config.blocks.push(Block { id, name: "B-only".into(), source: None, enabled: true, hotkey: None, fx: Default::default() });
        // A copy of a profile that is not live.
        let copy_of_copy = config.copy_profile(copy, "D".into()).unwrap();
        config.switch_profile(copy);
        let id = config.allocate_id();
        config.blocks.push(Block { id, name: "C-only".into(), source: None, enabled: true, hotkey: None, fx: Default::default() });

        let live = config.live_setup();
        let setups: Vec<&Setup> = std::iter::once(&live).chain(config.stored_setups()).collect();
        let mut meaning: std::collections::HashMap<Id, String> = std::collections::HashMap::new();
        for setup in &setups {
            let ids = ids_of(setup);
            // Unique within a profile.
            let mut own: Vec<Id> = ids.iter().map(|(id, _)| *id).collect();
            own.sort_unstable();
            own.dedup();
            assert_eq!(own.len(), ids.len(), "an id is used twice in one profile: {ids:?}");
            // The same thing wherever it appears.
            for (id, what) in ids {
                assert_eq!(meaning.entry(id).or_insert_with(|| what.clone()), &what, "id {id} means two things");
                assert!(id < config.next_id);
            }
        }
        // Profiles' own ids are nobody else's.
        assert!(config.profiles.iter().all(|p| !meaning.contains_key(&p.id)));
        assert!(meaning.values().filter(|what| what.starts_with("block B-only") || what.starts_with("block C-only")).count() == 2);
        // Plugin instances are the exception: two profiles never share one.
        let mut instances: Vec<u64> = config.stored_chains_mut().map(|c| &*c).flat_map(|c| plugin_instances(vec![c])).collect();
        instances.extend(config.chains_mut().map(|c| &*c).flat_map(|c| plugin_instances(vec![c])));
        let total = instances.len();
        assert_eq!(total, 6, "three profiles with two plugins each");
        instances.sort_unstable();
        instances.dedup();
        assert_eq!(instances.len(), total);
        // A source and an output are the same device everywhere, with one id.
        let d = config.profiles.iter().find(|p| p.id == copy_of_copy).unwrap().setup.as_ref().unwrap();
        assert_eq!(d.sources.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(d.sinks.iter().map(|s| s.id).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn a_copy_is_the_same_routing_with_the_same_ids_and_plugins_of_its_own() {
        let mut config = routed();
        config.blocks.iter_mut().find(|b| b.id == 11).unwrap().fx = ChainSpec::from_slots(vec![plugin(31)]);
        let first = config.active_profile;
        config.profiles[0].hotkey = Some(Hotkey { combo: Combo::plain(0x7C), mode: HotkeyMode::Toggle, block: false, cue: false });
        let original = config.live_setup();
        let copy = config.copy_profile(first, "Копия".into()).unwrap();
        assert!(config.profiles.iter().find(|p| p.id == copy).unwrap().hotkey.is_none(), "the profile's own key is not copied");
        config.switch_profile(copy);
        // Everything is the same thing with the same id: devices, blocks,
        // cables and switches, keys included.
        let without_plugins = |setup: &Setup| {
            let mut setup = setup.clone();
            for chain in setup.chains_mut() {
                chain.slots.retain(|slot| !matches!(slot.effect, Effect::Plugin(_)));
            }
            serde_json::to_string(&setup).unwrap()
        };
        assert_eq!(without_plugins(&config.live_setup()), without_plugins(&original));
        assert_eq!(config.switches[0].next_hotkey, original.switches[0].next_hotkey);
        assert_eq!(config.links[0].hotkey, original.links[0].hotkey);
        // Plugins: new instances, settings kept; one instance in two places
        // stays one instance.
        let old_instances = plugin_instances(original.sources.iter().map(|s| &s.fx).chain(original.blocks.iter().map(|b| &b.fx)).collect());
        let new_instances = plugin_instances(config.sources.iter().map(|s| &s.fx).chain(config.blocks.iter().map(|b| &b.fx)).collect());
        assert_eq!(old_instances, [30, 31, 31]);
        assert!(new_instances.iter().all(|i| !old_instances.contains(i)));
        assert_eq!(new_instances[1], new_instances[2]);
        assert_ne!(new_instances[0], new_instances[1]);
        assert!(matches!(&config.sources[0].fx.slots[0].effect, Effect::Plugin(spec) if spec.state == "s"));
        // The original is untouched.
        config.switch_profile(first);
        assert_eq!(serde_json::to_string(&config.live_setup()).unwrap(), serde_json::to_string(&original).unwrap());
    }

    #[test]
    fn deleting_the_live_profile_switches_to_another_first_and_the_last_stays() {
        let mut config = routed();
        let first = config.active_profile;
        let second = config.new_profile("B".into());
        let third = config.new_profile("C".into());
        // Made after the live one: first, C, B.
        assert_eq!(config.profiles.iter().map(|p| p.id).collect::<Vec<_>>(), [first, third, second]);
        config.switch_profile(third);
        config.sources.clear();
        // The live one goes: the next one takes over, with its own setup.
        assert!(config.delete_profile(third));
        assert_eq!(config.active_profile, second);
        assert!(config.sources.is_empty() && config.active().unwrap().setup.is_none());
        // The last in the list goes while live: the one before takes over.
        assert!(config.delete_profile(second));
        assert_eq!(config.active_profile, first);
        assert_eq!(config.sources.len(), 2, "the first profile's setup is back");
        // One left: it stays.
        assert!(!config.delete_profile(first));
        assert_eq!(config.profiles.len(), 1);
        // Deleting one that is not live changes nothing live.
        let other = config.new_profile("D".into());
        assert!(config.delete_profile(other));
        assert_eq!((config.active_profile, config.sources.len()), (first, 2));
        assert!(!config.delete_profile(9999));
    }

    #[test]
    fn a_profile_key_switches_round_the_profiles_that_have_it() {
        let mut config = routed();
        let first = config.active_profile;
        let second = config.new_profile("B".into());
        let third = config.new_profile("C".into());
        let key = |vk| Some(Hotkey { combo: Combo::plain(vk), mode: HotkeyMode::Toggle, block: false, cue: false });
        let (f13, f14) = (Combo::plain(0x7C), Combo::plain(0x7D));
        config.profiles.iter_mut().find(|p| p.id == first).unwrap().hotkey = key(0x7C);
        config.profiles.iter_mut().find(|p| p.id == second).unwrap().hotkey = key(0x7D);
        config.profiles.iter_mut().find(|p| p.id == third).unwrap().hotkey = key(0x7D);
        // The live one's own key switches to nothing; a key nobody has neither.
        assert_eq!(config.profile_for_key(f13), None);
        assert_eq!(config.profile_for_key(Combo::plain(0x41)), None);
        // One key on two profiles steps round them (list order: first, C, B).
        assert_eq!(config.profile_for_key(f14), Some(third));
        config.switch_profile(third);
        assert_eq!(config.profile_for_key(f14), Some(second));
        config.switch_profile(second);
        assert_eq!(config.profile_for_key(f14), Some(third));
        assert_eq!(config.profile_for_key(f13), Some(first));
        // Recording a profile's key makes it a press, whatever it was.
        assert!(config.record(first, Combo::plain(0x7E)));
        assert_eq!(config.profiles.iter().find(|p| p.id == first).unwrap().hotkey.unwrap().mode, HotkeyMode::Toggle);
    }

    #[test]
    fn profile_keys_stay_live_and_the_others_follow_the_live_profile() {
        let mut config = routed();
        let first = config.active_profile;
        let second = config.new_profile("B".into());
        config.profiles.iter_mut().find(|p| p.id == second).unwrap().hotkey =
            Some(Hotkey { combo: Combo::plain(0x7D), mode: HotkeyMode::Toggle, block: true, cue: false });
        let live_keys = |config: &Config| {
            let mut keys: Vec<Id> = config.bindings().map(|(id, _)| id).collect();
            keys.sort_unstable();
            keys
        };
        // The first profile's own keys (a cable and a switch's "next"), and the second's profile key.
        assert_eq!(live_keys(&config), [6, 20, second]);
        // Intercepting goes by what is live too.
        assert_eq!(crate::hotkeys::intercepted(&config), [Combo::plain(0x7D)]);
        config.switch_profile(second);
        assert_eq!(live_keys(&config), [second]);
        config.switch_profile(first);
        assert_eq!(live_keys(&config), [6, 20, second]);
        // A key of the profile that is not live is not found, nor changed.
        config.switch_profile(second);
        assert!(config.hotkey_slot(6).is_none());
        config.set_intercept(Combo::plain(0x75), true);
        config.switch_profile(first);
        assert!(!config.links[0].hotkey.unwrap().block);
    }

    #[test]
    fn a_device_keeps_its_id_in_every_profile() {
        let mut config = routed();
        let mic = config.sources[0].kind.clone();
        let out = config.sinks[0].kind.clone();
        let second = config.new_profile("B".into());
        // Live, it is found where it is; elsewhere only another profile has it.
        assert_eq!(config.source_id_elsewhere(&mic), None);
        config.switch_profile(second);
        assert_eq!(config.source_id_elsewhere(&mic), Some(1));
        assert_eq!(config.sink_id_elsewhere(&out), Some(3));
        assert_eq!(config.source_id_elsewhere(&SourceKind::Device { endpoint: "new".into() }), None);
    }

    #[test]
    fn effects_shared_by_all_profiles_keep_a_key_to_a_source_of_any_profile() {
        let mut config = routed();
        let gate = |key| ChainSpec::from_slots(vec![Slot { id: 1, enabled: true, effect: Effect::Gate(GateSpec { key: Some(key), ..GateSpec::default() }), key_id: 0, key: None, key_mode: Default::default() }]);
        config.cables.push(Cable { id: 1, name: "C".into(), quality: CableQuality::Standard, enabled: false, default_roles: 0, fx: gate(1) });
        let second = config.new_profile("B".into());
        config.switch_profile(second);
        // The microphone is in the other profile only: the cable's gate still follows it.
        config.clear_stale_keys();
        config.repair();
        assert!(matches!(&config.cables[0].fx.slots[0].effect, Effect::Gate(spec) if spec.key == Some(1)));
    }

    /// Cable 1 "Stream", played into by output 3 and taken from by source
    /// 1; source 2 and output 4 are a microphone and speakers.
    fn on_a_cable() -> Config {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "stream-out"}, "name": "Stream",
                         "known": {"name": "Microphone (Stream)", "adapter": "Stream", "hardware": "USB\\VID_1209&PID_0001\\LMX1"}},
                        {"id": 2, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic",
                         "known": {"name": "Microphone (Realtek)", "adapter": "Realtek"}}],
            "sinks": [{"id": 3, "kind": {"type": "device", "endpoint": "stream-in"}, "name": "Stream",
                       "known": {"name": "Speakers (Stream)", "adapter": "Stream"}},
                      {"id": 4, "kind": {"type": "device", "endpoint": "speakers"}, "name": "Desk",
                       "known": {"name": "Speakers (Realtek)", "adapter": "Realtek"}}],
            "links": [{"id": 5, "source": 2, "sink": 3}, {"id": 6, "source": 1, "sink": 4}],
            "cables": [{"id": 1, "name": "Stream", "enabled": true}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        config
    }

    /// What Windows says of the endpoints of `on_a_cable`.
    fn windows_says(endpoint: &str) -> Owner {
        match endpoint {
            "stream-in" | "stream-out" => Owner::Cable(1),
            "mic" | "speakers" => Owner::Other,
            _ => Owner::Unknown,
        }
    }

    #[test]
    fn a_cable_renamed_from_its_output_is_renamed_everywhere_and_in_windows() {
        let mut config = on_a_cable();
        // The output that plays into the cable is the cable.
        assert_eq!(config.cable_of_line(3, &windows_says), Some(1));
        assert_eq!(config.cable_of_line(1, &windows_says), Some(1));
        // Its other side in another profile too.
        let second = config.new_profile("B".into());
        config.switch_profile(second);
        config.sinks.push(Sink { id: 30, ..on_a_cable().sinks[0].clone() });
        config.switch_profile(config.profiles[0].id);

        assert!(config.rename_cable(1, "  Voice ", &windows_says));
        // The name Windows is given: the cable's own (see `cables::spec_of`).
        assert_eq!(config.cables[0].name, "Voice");
        let name = |config: &Config, id: Id| config.sources.iter().map(|s| (s.id, &s.name)).chain(config.sinks.iter().map(|s| (s.id, &s.name))).find(|(i, _)| *i == id).map(|(_, n)| n.clone());
        assert_eq!(name(&config, 1).as_deref(), Some("Voice"));
        assert_eq!(name(&config, 3).as_deref(), Some("Voice"));
        // What the lines noted of the device is the new device's name: by it
        // they find the cable again under its new ids.
        let known = config.sinks[0].known.clone().unwrap();
        assert_eq!((known.name.as_str(), known.adapter.as_str()), ("Speakers (Voice)", "Voice"));
        let known = config.sources[0].known.clone().unwrap();
        assert_eq!((known.name.as_str(), known.adapter.as_str(), known.hardware.as_str()), ("Microphone (Voice)", "Voice", ""));
        config.switch_profile(second);
        assert_eq!(config.sinks.iter().find(|s| s.id == 30).map(|s| s.name.as_str()), Some("Voice"));
        config.switch_profile(config.profiles[0].id);
        // The microphone and the speakers are as they were.
        assert_eq!(name(&config, 2).as_deref(), Some("Mic"));
        assert_eq!(name(&config, 4).as_deref(), Some("Desk"));
        assert_eq!(config.sinks[1].known.as_ref().map(|k| k.adapter.as_str()), Some("Realtek"));
        // Nothing to do for a blank name or the same one.
        assert!(!config.rename_cable(1, " ", &windows_says));
        assert!(!config.rename_cable(1, "Voice", &windows_says));
    }

    #[test]
    fn a_cable_given_the_name_of_another_gets_a_number_after_it() {
        let mut config = on_a_cable();
        let first = config.cables[0].name.clone();
        config.cables.push(Cable { id: 2, name: "Second".into(), ..config.cables[0].clone() });
        config.cables.push(Cable { id: 3, name: format!("{first} 2"), ..config.cables[0].clone() });
        let away = |_: &str| Owner::Unknown;
        assert!(config.rename_cable(2, &first, &away));
        assert_eq!(config.cables.iter().map(|cable| cable.name.clone()).collect::<Vec<_>>(), [first.clone(), format!("{first} 3"), format!("{first} 2")]);
        // The first one's lines are still the first one's.
        assert_eq!((config.cable_of_line(1, &away), config.cable_of_line(3, &away)), (Some(1), Some(1)));
        assert_eq!(config.sinks[0].known.as_ref().map(|known| known.adapter.clone()), Some(first.clone()));
        // The same name typed once more changes nothing.
        assert!(!config.rename_cable(2, &first, &away));
        // Its own name in other letters is not another cable's.
        assert!(config.rename_cable(1, &first.to_uppercase(), &away));
        assert_eq!(config.cables[0].name, first.to_uppercase());
    }

    #[test]
    fn two_cables_of_one_name_keep_it_until_one_is_renamed() {
        // From a version that let two have the same name.
        let mut config = on_a_cable();
        let first = config.cables[0].name.clone();
        config.cables.push(Cable { id: 2, ..config.cables[0].clone() });
        let away = |_: &str| Owner::Unknown;
        // The field with the name clicked into and left as it was.
        assert!(!config.rename_cable(1, &first, &away) && !config.rename_cable(2, &format!(" {first} "), &away));
        assert!(config.cables.iter().all(|cable| cable.name == first));
        assert!(config.rename_cable(2, "Second", &away));
        // And taken again, it has a number, as any other.
        assert!(config.rename_cable(2, &first, &away));
        assert_eq!(config.cables[1].name, format!("{first} 2"));
    }

    #[test]
    fn a_new_cable_has_a_name_no_other_was_given() {
        let mut config = on_a_cable();
        let any = config.cables[0].clone();
        let cable = |id, name: &str| Cable { id, name: name.into(), ..any.clone() };
        config.cables = vec![cable(1, "Voice")];
        assert_eq!(config.new_cable_name(2), "LineMix Cable 2");
        config.cables = vec![cable(1, "LineMix Cable 2"), cable(3, "linemix cable 4")];
        assert_eq!((config.new_cable_name(2), config.new_cable_name(5)), ("LineMix Cable 3".to_owned(), "LineMix Cable 5".to_owned()));
    }

    #[test]
    fn a_line_of_any_other_device_is_no_cable_and_renames_none() {
        let mut config = on_a_cable();
        assert_eq!(config.cable_of_line(2, &windows_says), None);
        assert_eq!(config.cable_of_line(4, &windows_says), None);
        // Another maker's cable here that happens to be called as ours is
        // still not ours: what Windows says of its endpoint decides.
        config.sinks[1].known = Some(Awaited { name: "Speakers (Stream)".into(), adapter: "Stream".into(), hardware: String::new(), twins: false });
        assert_eq!(config.cable_of_line(4, &windows_says), None);
        assert!(config.rename_cable(1, "Voice", &windows_says));
        assert_eq!(config.sinks[1].name, "Desk");
        assert_eq!(config.sinks[1].known.as_ref().map(|k| k.adapter.as_str()), Some("Stream"));
    }

    #[test]
    fn a_line_of_a_cable_switched_off_is_known_by_the_name_its_device_had() {
        let mut config = on_a_cable();
        let away = |_: &str| Owner::Unknown;
        assert_eq!(config.cable_of_line(3, &away), Some(1));
        assert_eq!(config.cable_of_line(4, &away), None);
        assert!(config.rename_cable(1, "Voice", &away));
        assert_eq!((config.sinks[0].name.as_str(), config.sinks[1].name.as_str()), ("Voice", "Desk"));
        // Renamed again, it is still known by the name noted the first time.
        assert_eq!(config.cable_of_line(3, &away), Some(1));
    }

    #[test]
    fn a_name_typed_for_a_cables_line_before_they_had_one_name_is_kept() {
        let load = |names: [&str; 3]| {
            let mut config = on_a_cable();
            config.sources[0].name = names[0].into();
            config.sources[0].known.as_mut().unwrap().adapter = "2- Stream".into();
            config.sinks[0].name = names[1].into();
            config.sinks[1].name = names[2].into();
            let cables = config.cables.clone();
            let mut loaded: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
            loaded.repair();
            assert_eq!(loaded.cables, cables);
            loaded
        };
        // The user's own words stay, whatever the cable is called in
        // Windows; a device's line keeps its name as ever.
        let mut loaded = load(["Guests", "My stream", "My speakers"]);
        assert_eq!([&loaded.sources[0].name, &loaded.sinks[0].name, &loaded.sinks[1].name], ["Guests", "My stream", "My speakers"]);
        // Until one of them is renamed: then it is one name.
        assert!(loaded.rename_cable(1, "Show", &windows_says));
        assert_eq!([&loaded.sources[0].name, &loaded.sinks[0].name, &loaded.sinks[1].name], ["Show", "Show", "My speakers"]);
        // A name the program or Windows gave follows the cable's: the one a
        // cable is born with, and the device's, a number of Windows' own
        // before it.
        let loaded = load(["2- Stream", "LineMix Cable 3", "LineMix Cable 4"]);
        assert_eq!([&loaded.sources[0].name, &loaded.sinks[0].name, &loaded.sinks[1].name], ["Stream", "Stream", "LineMix Cable 4"]);
        // Words after it are the user's.
        assert_eq!(load(["Stream", "LineMix Cable for guests", ""]).sinks[0].name, "LineMix Cable for guests");
    }
}
