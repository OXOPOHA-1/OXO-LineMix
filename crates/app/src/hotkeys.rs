//! What hotkeys do when they go down and up: the mutes and switches they
//! work, and what is being held right now; and which keys LineMix keeps to
//! itself. Kept apart from the running engine and from Windows, so that it
//! can be tried out key by key.

use std::collections::{HashMap, HashSet};

use linemix_engine::Id;

use crate::config::{Block, Config, Hotkey, HotkeyMode, SWITCH_BACK};
use crate::keys::{Combo, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, is_modifier};

/// The state of the keys that matters between presses. Not saved.
#[derive(Debug, Default)]
pub struct Hotkeys {
    /// Things (outside switches) whose hold-type hotkey is held right now.
    held: HashSet<Id>,
    /// Switches being held on one of their members, by switch id.
    holds: HashMap<Id, SwitchHold>,
}

/// A switch while "while held" keys of its members are down.
#[derive(Debug, Default)]
struct SwitchHold {
    /// The members whose keys are down, in the order they went down: the
    /// last one is heard.
    stack: Vec<Id>,
    /// The member heard before the first of those keys went down: the one
    /// to go back to.
    before: Option<Id>,
}

impl Hotkeys {
    /// Whether something is muted right now, its hold-type hotkey counted.
    pub fn muted(&self, id: Id, muted: bool, hotkey: &Option<Hotkey>) -> bool {
        match hotkey.map(|h| h.mode) {
            Some(HotkeyMode::HoldOn) => !self.held.contains(&id),
            Some(HotkeyMode::HoldOff) => self.held.contains(&id),
            _ => muted,
        }
    }

    /// Whether a block's effects are bypassed right now. A block's switch
    /// plays the part of mute for its hotkey: toggle flips it, "hold to pass
    /// audio" keeps the effects on only while the key is held, "hold to
    /// mute" bypasses them only while it is. In a switch the block's key
    /// chooses the block instead, so there only the switch on the card counts.
    pub fn block_bypassed(&self, config: &Config, block: &Block) -> bool {
        if config.switch_of(block.id).is_some() {
            !block.enabled
        } else {
            self.muted(block.id, !block.enabled, &block.hotkey)
        }
    }

    /// What `config` should say once every key is let go: a switch held on a
    /// member by a "while held" key goes back to the member it came from.
    /// `None` when nothing is held, so that the caller need not copy.
    pub fn at_rest(&self, config: &Config) -> Option<Config> {
        if self.holds.is_empty() {
            return None;
        }
        let mut settled = config.clone();
        for (group, hold) in &self.holds {
            if let Some(switch) = settled.switches.iter_mut().find(|switch| switch.id == *group) {
                switch.active = hold.before.filter(|before| switch.members.contains(before)).or(switch.members.first().copied());
            }
        }
        Some(settled)
    }

    /// Whether the hold-type key of `id` is down right now (for a block in
    /// a switch: holding the switch on it).
    pub fn holding(&self, id: Id) -> bool {
        self.held.contains(&id) || self.holds.values().any(|hold| hold.stack.contains(&id))
    }

    /// Forget whatever is held for `id` (it was removed, or its key changed).
    pub fn forget(&mut self, id: Id) {
        self.held.remove(&id);
    }

    /// Let go of every key at once, as if all of them came up: a switch held
    /// on a member goes back to the one it came from, and nothing stays held
    /// (no push-to-talk left open). For when what the keys work is about to
    /// go: another profile becomes live.
    pub fn release_all(&mut self, config: &mut Config) {
        for (group, hold) in self.holds.drain() {
            if let Some(switch) = config.switches.iter_mut().find(|switch| switch.id == group) {
                switch.active = hold.before.filter(|before| switch.members.contains(before)).or(switch.members.first().copied());
            }
        }
        self.held.clear();
    }

    /// Forget the keys held on the members of switch `group`: something
    /// else chose for it, and letting go of them must not undo that.
    pub fn settle_switch(&mut self, group: Id) {
        self.holds.remove(&group);
    }

    /// A key combination went down. Returns `None` if nothing reacted, or
    /// whether what changed is worth saving (holding a key is not). The keys
    /// of profiles are not worked here: switching is `Core::switch_profile`.
    pub fn press(&mut self, config: &mut Config, combo: Combo) -> Option<bool> {
        let answers = config.answering(combo);
        let hits: Vec<(Id, HotkeyMode)> = config
            .bindings()
            // Sounds are played by `Core`, profiles switched there too.
            .filter(|(id, h)| answers(h) && !config.is_profile(*id) && !config.is_pad(*id) && *id != crate::config::REWIND_KEY)
            .map(|(id, h)| (id, h.mode))
            .collect();
        if hits.is_empty() {
            return None;
        }
        let mut persistent = false;
        // Toggles on this key, worked together once the loop is through.
        let mut toggles: Vec<Id> = Vec::new();
        for (id, mode) in hits {
            // The "next" and "previous" keys of a switch.
            let (group, forward) = if id >= SWITCH_BACK { (id - SWITCH_BACK, false) } else { (id, true) };
            if config.switches.iter().any(|g| g.id == group) {
                config.step_switch(group, forward);
                self.settle_switch(group);
                persistent = true;
                continue;
            }
            // A member's own key.
            if let Some(group) = config.switch_of(id).map(|g| (g.id, g.active)) {
                let (group, active) = group;
                if mode == HotkeyMode::HoldOn {
                    let hold = self.holds.entry(group).or_default();
                    if hold.stack.is_empty() {
                        hold.before = active;
                    }
                    hold.stack.retain(|member| *member != id);
                    hold.stack.push(id);
                    config.select(id);
                } else {
                    config.select(id);
                    self.settle_switch(group);
                    persistent = true;
                }
                continue;
            }
            match mode {
                HotkeyMode::Toggle => toggles.push(id),
                HotkeyMode::HoldOn | HotkeyMode::HoldOff => {
                    self.held.insert(id);
                }
            }
        }
        // Several things toggled by one key end up in one state, even if
        // they were out of step: if any of them is on, all go off, else all
        // go on. One alone simply flips.
        if !toggles.is_empty() {
            let any_on = toggles.iter().any(|id| is_on(config, *id));
            for id in toggles {
                set_on(config, id, !any_on);
            }
            persistent = true;
        }
        Some(persistent)
    }

    /// A main key went up, whatever the modifiers are by now. Returns true
    /// if anything changed.
    pub fn release(&mut self, config: &mut Config, key: u16) -> bool {
        let released: Vec<Id> = config
            .bindings()
            .filter(|(id, h)| h.combo.key == key && h.mode != HotkeyMode::Toggle && self.held.contains(id))
            .map(|(id, _)| id)
            .collect();
        let mut changed = !released.is_empty();
        for id in released {
            self.held.remove(&id);
        }

        // Members let go of. A member whose key has meanwhile been taken
        // away, or made a plain select, is let go of by any key: otherwise
        // nothing would ever release it.
        let let_go = |member: &Id| {
            config
                .blocks
                .iter()
                .find(|b| b.id == *member)
                .and_then(|b| b.hotkey)
                .is_none_or(|h| h.combo.key == key || h.mode != HotkeyMode::HoldOn)
        };
        let mut back: Vec<Id> = Vec::new();
        for (group, hold) in &mut self.holds {
            let top = hold.stack.last().copied();
            hold.stack.retain(|member| !let_go(member));
            if hold.stack.last().copied() == top {
                continue;
            }
            changed = true;
            // The key of the one heard came up: back to the last one still
            // held that is still in the switch, else to the one before.
            let members = config.switches.iter().find(|g| g.id == *group).map(|g| g.members.clone()).unwrap_or_default();
            hold.stack.retain(|member| members.contains(member));
            let to = match hold.stack.last() {
                Some(member) => Some(*member),
                None => hold.before.filter(|before| members.contains(before)).or(members.first().copied()),
            };
            back.extend(to);
        }
        self.holds.retain(|_, hold| !hold.stack.is_empty());
        for member in back {
            config.select(member);
        }
        changed
    }
}

/// Whether something a toggle-type key works is "on": a cable, source or
/// output that is not muted, a block whose effects are on.
pub fn is_on(config: &Config, id: Id) -> bool {
    if let Some(link) = config.links.iter().find(|l| l.id == id) {
        !link.muted
    } else if let Some(source) = config.sources.iter().find(|s| s.id == id) {
        !source.muted
    } else if let Some(block) = config.blocks.iter().find(|b| b.id == id) {
        block.enabled
    } else if let Some(effect) = config.effect_with_key(id) {
        effect.enabled
    } else {
        config.sinks.iter().find(|s| s.id == id).is_some_and(|s| !s.muted)
    }
}

/// What a toggle-type key does to something outside a switch: sets its mute
/// (for a block: its effects switch).
fn set_on(config: &mut Config, id: Id, on: bool) {
    if let Some(link) = config.links.iter_mut().find(|l| l.id == id) {
        link.muted = !on;
    } else if let Some(source) = config.sources.iter_mut().find(|s| s.id == id) {
        source.muted = !on;
    } else if let Some(block) = config.blocks.iter_mut().find(|b| b.id == id) {
        block.enabled = on;
    } else if let Some(sink) = config.sinks.iter_mut().find(|s| s.id == id) {
        sink.muted = !on;
    } else {
        config.set_effect_on(id, on);
    }
}

/// Why a key cannot be given to LineMix alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Windows keeps it for itself (Alt+Tab, Alt+Esc, Ctrl+Esc, Win+L,
    /// Ctrl+Alt+Del), or it is a modifier on its own such as Win.
    System,
    /// Caps Lock and Num Lock: swallowed, the light and what the keys type
    /// would no longer agree, and the keypad would change meaning unseen.
    Lock,
    /// The left and right buttons (the mouse would stop working) and the
    /// middle one (LineMix moves cables with it).
    Mouse,
}

/// Whether `combo` may be swallowed, and if not, why.
pub fn refusal(combo: &Combo) -> Option<Refusal> {
    let Combo { key, ctrl, alt, win, .. } = *combo;
    match key {
        _ if is_modifier(key) => Some(Refusal::System),
        0x09 if alt => Some(Refusal::System),
        0x1B if ctrl || alt => Some(Refusal::System),
        0x2E if ctrl && alt => Some(Refusal::System),
        0x4C if win => Some(Refusal::System),
        0x14 | 0x90 => Some(Refusal::Lock),
        VK_LBUTTON | VK_RBUTTON | VK_MBUTTON => Some(Refusal::Mouse),
        _ => None,
    }
}

/// Alt+F4: not taken from the user along with a plain F4 held to talk.
fn closes_windows(combo: &Combo) -> bool {
    combo.key == 0x73 && combo.alt
}

/// The combinations to swallow: those with "intercept" set that may be.
/// Not the key that saves the last minutes while none are kept: it does
/// nothing then, and was held back from every other program all the same.
/// A key held to talk is LineMix's with any modifiers it works with (see
/// `Config::answering`): the program in front would act on it otherwise
/// while the user talks.
pub fn intercepted(config: &Config) -> Vec<Combo> {
    let mut combos: Vec<Combo> = Vec::new();
    for (id, h) in config.bindings().filter(|(_, h)| h.block && refusal(&h.combo).is_none()) {
        if id == crate::config::REWIND_KEY && !config.saves_last_minutes(h.combo) {
            continue;
        }
        combos.push(h.combo);
        if h.mode != HotkeyMode::Toggle {
            combos.extend(h.combo.with_more_modifiers().filter(|more| {
                let answers = config.answering(*more);
                refusal(more).is_none() && !closes_windows(more) && config.bindings().any(|(_, h)| h.block && answers(&h))
            }));
        }
    }
    combos.sort_by_key(|c| c.pack());
    combos.dedup();
    combos
}

/// Input that LineMix injects itself carries this in its extra information,
/// so that it is never swallowed or taken for a hotkey. Fits in 32 bits:
/// Raw Input reports only that much of it.
pub const OURS: usize = 0x4C4D_5800;

/// What the system knows at the moment of a key event. Only asked for when
/// the key could be one to swallow, so that every other key costs nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Moment {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
    /// Windows already counts the key as down: this "press" is the
    /// auto-repeat of one that was let through (it went down before the
    /// combination was complete, or before the hook was there). It and its
    /// release pass, so that no program sees a press without a release.
    pub down_already: bool,
}

/// What to do with a key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Let it through to Windows and the programs.
    Pass,
    /// Swallow it; it is an auto-repeat, nothing to report.
    Swallow,
    /// Swallow it and report this press to the hotkeys.
    Press(Combo),
    /// Swallow it and report the release of this key.
    Release(u16),
}

impl Verdict {
    pub fn swallows(self) -> bool {
        self != Verdict::Pass
    }
}

/// Decides, event by event, which keys and mouse buttons LineMix keeps to
/// itself. A press is swallowed only if its exact combination is one to
/// intercept; then every repeat and the release of that key are swallowed
/// too, whatever the modifiers are by then, and nothing else is: no program
/// ever sees a release without its press, or a press without its release.
/// No allocation and no waiting, so that it can run inside a low-level hook.
pub struct Interceptor {
    blocked: Vec<Combo>,
    /// Keys whose press was swallowed and whose release has not come yet,
    /// by virtual key, the keypad twins of the dedicated keys after them.
    swallowed: [bool; 512],
}

impl Default for Interceptor {
    fn default() -> Self {
        Self { blocked: Vec::new(), swallowed: [false; 512] }
    }
}

impl Interceptor {
    /// Change what is intercepted. Keys being held stay swallowed until
    /// they are let go, so that their release does not leak out alone.
    pub fn set_blocked(&mut self, combos: &[Combo]) {
        self.blocked.clear();
        self.blocked.extend(combos.iter().filter(|c| refusal(c).is_none()));
    }

    /// A key (or mouse button) went down or up. `ours` marks input LineMix
    /// injected itself. `moment` is asked only when the answer matters.
    pub fn event(&mut self, key: u16, numpad: bool, down: bool, ours: bool, moment: impl FnOnce() -> Moment) -> Verdict {
        if ours {
            return Verdict::Pass;
        }
        let slot = (key as usize & 0xFF) | (numpad as usize) << 8;
        if !down {
            if self.swallowed[slot] {
                self.swallowed[slot] = false;
                return Verdict::Release(key);
            }
            return Verdict::Pass;
        }
        if self.swallowed[slot] {
            return Verdict::Swallow;
        }
        if !self.blocked.iter().any(|c| c.key == key && c.numpad == numpad) {
            return Verdict::Pass;
        }
        let now = moment();
        if now.down_already {
            return Verdict::Pass;
        }
        let combo = Combo { key, ctrl: now.ctrl, shift: now.shift, alt: now.alt, win: now.win, numpad };
        if self.blocked.contains(&combo) {
            self.swallowed[slot] = true;
            Verdict::Press(combo)
        } else {
            Verdict::Pass
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u16) -> Combo {
        Combo::plain(vk)
    }

    fn bind(vk: u16, mode: HotkeyMode) -> Option<Hotkey> {
        Some(Hotkey { combo: key(vk), mode, block: false, cue: false })
    }

    #[test]
    fn an_effect_s_own_key_switches_it_on_and_off() {
        let (mut config, _) = switch();
        let slot = linemix_engine::Slot {
            id: 1,
            enabled: true,
            effect: linemix_engine::Effect::Eq(Default::default()),
            key_id: 500,
            key: None,
            key_mode: Default::default(),
        };
        config.blocks.iter_mut().find(|b| b.id == 14).unwrap().fx.slots.push(slot);
        // Recorded like any key; whatever mode it had, it only toggles.
        assert!(config.is_effect_key(500) && config.record(500, key(0x78)));
        assert!(config.bindings().any(|(id, hotkey)| id == 500 && hotkey.combo == key(0x78) && hotkey.mode == HotkeyMode::Toggle));
        let enabled = |config: &Config| config.effect_with_key(500).unwrap().enabled;
        let mut keys = Hotkeys::default();
        assert_eq!(keys.press(&mut config, key(0x78)), Some(true));
        assert!(!enabled(&config));
        keys.release(&mut config, 0x78);
        assert_eq!(keys.press(&mut config, key(0x78)), Some(true));
        assert!(enabled(&config));
        // Made a hold key: the effect sounds only while it is down.
        let hold = Hotkey { combo: key(0x78), mode: HotkeyMode::HoldOn, block: false, cue: false };
        config.set_effect_key(500, Some(hold));
        assert!(config.bindings().any(|(id, hotkey)| id == 500 && hotkey.mode == HotkeyMode::HoldOn));
        let chain = |config: &Config| config.blocks.iter().find(|b| b.id == 14).unwrap().fx.clone();
        let sounding = |config: &Config, keys: &Hotkeys| crate::core::held_effects(&chain(config), keys).slots[0].enabled;
        let mut keys = Hotkeys::default();
        assert!(!sounding(&config, &keys));
        keys.press(&mut config, key(0x78));
        assert!(sounding(&config, &keys));
        keys.release(&mut config, 0x78);
        assert!(!sounding(&config, &keys));
        // A copy of the block does not take the key along.
        let copy = config.duplicate_block(14, "copy").unwrap();
        let copied = config.blocks.iter().find(|b| b.id == copy).unwrap();
        assert!(copied.fx.slots.iter().all(|slot| slot.key.is_none() && slot.key_id == 0));
    }

    /// One source, one output, four blocks (10..=13) in one switch with 10
    /// heard; one more block (14) outside it. Keys: '1'..'4' select the
    /// members, 'A' and 'B' hold 12 and 13, F1/F2 are next/previous.
    fn switch() -> (Config, Id) {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "out"}, "name": "Out"}],
            "blocks": [{"id": 10, "name": "Normal", "source": 1}, {"id": 11, "name": "Clown", "source": 1},
                       {"id": 12, "name": "Emperor", "source": 1}, {"id": 13, "name": "Radio", "source": 1},
                       {"id": 14, "name": "Alone", "source": 1}],
            "links": [{"id": 20, "source": 10, "sink": 2}, {"id": 21, "source": 11, "sink": 2},
                      {"id": 22, "source": 12, "sink": 2}, {"id": 23, "source": 13, "sink": 2},
                      {"id": 24, "source": 14, "sink": 2}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        let group = config.new_switch(10, "Voices".into());
        for block in [11, 12, 13] {
            assert!(config.join_switch(block, group));
        }
        for (block, vk) in [(10, b'1'), (11, b'2'), (12, b'3'), (13, b'4')] {
            config.blocks.iter_mut().find(|b| b.id == block).unwrap().hotkey = bind(vk as u16, HotkeyMode::Toggle);
        }
        let switch = config.switches.iter_mut().find(|g| g.id == group).unwrap();
        switch.next_hotkey = bind(0x70, HotkeyMode::Toggle);
        switch.prev_hotkey = bind(0x71, HotkeyMode::Toggle);
        (config, group)
    }

    fn active(config: &Config, group: Id) -> Option<Id> {
        config.switches.iter().find(|g| g.id == group).unwrap().active
    }

    /// A key event: down or up of a virtual key.
    enum Event {
        Down(u16),
        Up(u16),
    }

    /// Play the events and list who is heard after each.
    fn play(config: &mut Config, keys: &mut Hotkeys, group: Id, events: &[Event]) -> Vec<Id> {
        events
            .iter()
            .map(|event| {
                match event {
                    Event::Down(vk) => {
                        keys.press(config, key(*vk));
                    }
                    Event::Up(vk) => {
                        keys.release(config, *vk);
                    }
                }
                active(config, group).unwrap()
            })
            .collect()
    }

    #[test]
    fn a_member_key_selects_its_block_and_leaves_the_bypass_alone() {
        let (mut config, group) = switch();
        let mut keys = Hotkeys::default();
        assert_eq!(keys.press(&mut config, key(b'3' as u16)), Some(true));
        assert_eq!(active(&config, group), Some(12));
        // Again: it stays (a selection, not a toggle).
        keys.press(&mut config, key(b'3' as u16));
        assert_eq!(active(&config, group), Some(12));
        assert!(config.blocks.iter().all(|b| b.enabled), "the key flipped a block's effects");
        // Letting go changes nothing.
        assert!(!keys.release(&mut config, b'3' as u16));
        assert_eq!(active(&config, group), Some(12));
        // A key nobody has does nothing.
        assert_eq!(keys.press(&mut config, key(b'9' as u16)), None);
    }

    #[test]
    fn what_is_saved_while_a_variant_is_held_is_the_one_to_go_back_to() {
        let (mut config, group) = switch();
        config.blocks.iter_mut().find(|b| b.id == 12).unwrap().hotkey = bind(b'A' as u16, HotkeyMode::HoldOn);
        let mut keys = Hotkeys::default();
        let before = active(&config, group);
        assert!(keys.at_rest(&config).is_none(), "nothing held: no copy needed");
        keys.press(&mut config, key(b'A' as u16));
        assert_eq!(active(&config, group), Some(12));
        let settled = keys.at_rest(&config).expect("a key is held");
        assert_eq!(active(&settled, group), before);
        keys.release(&mut config, b'A' as u16);
        assert!(keys.at_rest(&config).is_none());
    }

    #[test]
    fn next_and_previous_step_round_the_switch() {
        let (mut config, group) = switch();
        let mut keys = Hotkeys::default();
        use Event::*;
        let next = play(&mut config, &mut keys, group, &[Down(0x70), Up(0x70), Down(0x70), Up(0x70), Down(0x70), Down(0x70)]);
        assert_eq!(next, [11, 11, 12, 12, 13, 10]);
        let back = play(&mut config, &mut keys, group, &[Down(0x71), Down(0x71), Down(0x71), Down(0x71), Down(0x71)]);
        assert_eq!(back, [13, 12, 11, 10, 13]);
        // Saved: these are choices, not momentary.
        assert_eq!(keys.press(&mut config, key(0x70)), Some(true));
    }

    #[test]
    fn a_held_member_is_heard_while_held_and_the_one_before_comes_back() {
        let (mut config, group) = switch();
        let hold = |config: &mut Config, block: Id, vk: u8| {
            config.blocks.iter_mut().find(|b| b.id == block).unwrap().hotkey = bind(vk as u16, HotkeyMode::HoldOn);
        };
        hold(&mut config, 12, b'A');
        hold(&mut config, 13, b'B');
        let mut keys = Hotkeys::default();
        let (a, b) = (b'A' as u16, b'B' as u16);
        use Event::*;

        // Hold: heard while held, and back to the one before on release.
        assert_eq!(play(&mut config, &mut keys, group, &[Down(a), Up(a)]), [12, 10]);
        // Holding is momentary: not worth a save.
        assert_eq!(keys.press(&mut config, key(a)), Some(false));
        keys.release(&mut config, a);

        // A select key pressed while holding wins; the release does nothing.
        assert_eq!(play(&mut config, &mut keys, group, &[Down(a), Down(b'2' as u16), Up(a)]), [12, 11, 11]);
        // So does "next".
        assert_eq!(play(&mut config, &mut keys, group, &[Down(a), Down(0x70), Up(a)]), [12, 13, 13]);
        play(&mut config, &mut keys, group, &[Down(b'1' as u16)]);

        // Two holds: the last pressed wins; letting it go falls back to the
        // one still held, then to the one before both.
        assert_eq!(play(&mut config, &mut keys, group, &[Down(a), Down(b), Up(b), Up(a)]), [12, 13, 12, 10]);
        // Letting go of the first while the second is heard changes nothing
        // until the second goes too.
        assert_eq!(play(&mut config, &mut keys, group, &[Down(a), Down(b), Up(a), Up(b)]), [12, 13, 13, 10]);
        // The same key twice (no auto-repeat reaches here, but a second
        // press must not stack): one release brings the one before back.
        assert_eq!(play(&mut config, &mut keys, group, &[Down(a), Down(a), Up(a)]), [12, 12, 10]);

        // The one to go back to was taken out of the switch meanwhile: back
        // to the first member.
        play(&mut config, &mut keys, group, &[Down(b'2' as u16)]);
        keys.press(&mut config, key(a));
        config.leave_switch(11);
        keys.release(&mut config, a);
        assert_eq!(active(&config, group), Some(10));
    }

    #[test]
    fn keys_outside_switches_work_as_before() {
        let (mut config, _) = switch();
        config.links[0].hotkey = bind(0x75, HotkeyMode::Toggle);
        config.sources[0].hotkey = bind(0x76, HotkeyMode::HoldOn);
        config.sinks[0].hotkey = bind(0x77, HotkeyMode::HoldOff);
        config.blocks[4].hotkey = bind(0x78, HotkeyMode::Toggle);
        let mut keys = Hotkeys::default();
        // Toggle: flips and is saved.
        assert_eq!(keys.press(&mut config, key(0x75)), Some(true));
        assert!(config.links[0].muted);
        // Push to talk: heard only while held; push to mute: the reverse.
        let source = config.sources[0].clone();
        let sink = config.sinks[0].clone();
        assert!(keys.muted(source.id, source.muted, &source.hotkey));
        assert_eq!(keys.press(&mut config, key(0x76)), Some(false));
        assert!(!keys.muted(source.id, source.muted, &source.hotkey));
        assert!(keys.release(&mut config, 0x76));
        assert!(keys.muted(source.id, source.muted, &source.hotkey));
        assert!(!keys.muted(sink.id, sink.muted, &sink.hotkey));
        keys.press(&mut config, key(0x77));
        assert!(keys.muted(sink.id, sink.muted, &sink.hotkey));
        keys.release(&mut config, 0x77);
        assert!(!keys.muted(sink.id, sink.muted, &sink.hotkey));
        // A block outside a switch: its key flips its effects.
        keys.press(&mut config, key(0x78));
        assert!(!config.blocks[4].enabled);
        assert!(keys.block_bypassed(&config, &config.blocks[4].clone()));
    }

    #[test]
    fn a_key_held_to_talk_works_whatever_else_is_held() {
        let (mut config, _) = switch();
        config.links[0].hotkey = bind(0x75, HotkeyMode::Toggle);
        config.sources[0].hotkey = bind(0x76, HotkeyMode::HoldOn);
        let source = config.sources[0].clone();
        let silent = |keys: &Hotkeys| keys.muted(source.id, source.muted, &source.hotkey);
        let mut keys = Hotkeys::default();
        for held in [
            Combo { shift: true, ..key(0x76) },
            Combo { ctrl: true, ..key(0x76) },
            Combo { alt: true, win: true, ..key(0x76) },
        ] {
            assert_eq!(keys.press(&mut config, held), Some(false), "{held:?}");
            assert!(!silent(&keys));
            assert!(keys.release(&mut config, 0x76));
            assert!(silent(&keys));
        }
        // One that switches needs its very combination, as before.
        assert_eq!(keys.press(&mut config, Combo { shift: true, ..key(0x75) }), None);
        assert!(!config.links[0].muted);
        // A hotkey of its own on the combination: that one, and only it.
        config.links[0].hotkey = Some(Hotkey { combo: Combo { shift: true, ..key(0x76) }, ..bind(0x76, HotkeyMode::Toggle).unwrap() });
        assert_eq!(keys.press(&mut config, Combo { shift: true, ..key(0x76) }), Some(true));
        assert!(config.links[0].muted && silent(&keys));
        // Two held ones on the key: the one closest to what is held.
        config.links[0].hotkey = Some(Hotkey { combo: Combo { ctrl: true, ..key(0x76) }, ..bind(0x76, HotkeyMode::HoldOn).unwrap() });
        let link = config.links[0].clone();
        keys.press(&mut config, Combo { ctrl: true, shift: true, ..key(0x76) });
        assert!(silent(&keys) && !keys.muted(link.id, link.muted, &link.hotkey));
        // And another key is another key.
        keys.release_all(&mut config);
        assert_eq!(keys.press(&mut config, Combo { shift: true, ..key(0x79) }), None);
    }

    #[test]
    fn a_member_is_bypassed_only_by_its_own_switch_on_the_card() {
        let (mut config, _) = switch();
        let mut keys = Hotkeys::default();
        // A "while held" member key does not leave the member's effects off
        // while it is up, as it would outside a switch.
        config.blocks[2].hotkey = bind(b'A' as u16, HotkeyMode::HoldOn);
        assert!(!keys.block_bypassed(&config, &config.blocks[2].clone()));
        keys.press(&mut config, key(b'A' as u16));
        assert!(!keys.block_bypassed(&config, &config.blocks[2].clone()));
        config.blocks[2].enabled = false;
        assert!(keys.block_bypassed(&config, &config.blocks[2].clone()));
    }

    /// Cable 24, the source, the output and the lone block 14, all on F5.
    fn on_one_key(mode: HotkeyMode) -> Config {
        let (mut config, _) = switch();
        config.links[4].hotkey = bind(0x74, mode);
        config.sources[0].hotkey = bind(0x74, mode);
        config.sinks[0].hotkey = bind(0x74, mode);
        config.blocks[4].hotkey = bind(0x74, mode);
        config
    }

    fn states(config: &Config) -> [bool; 4] {
        [!config.links[4].muted, !config.sources[0].muted, !config.sinks[0].muted, config.blocks[4].enabled]
    }

    #[test]
    fn one_toggle_key_on_several_things_brings_them_into_step() {
        let mut config = on_one_key(HotkeyMode::Toggle);
        let mut keys = Hotkeys::default();
        // All on: one press, all off; the next, all on.
        assert_eq!(keys.press(&mut config, key(0x74)), Some(true));
        assert_eq!(states(&config), [false; 4]);
        keys.press(&mut config, key(0x74));
        assert_eq!(states(&config), [true; 4]);
        // Out of step, with one of them still on: all go off, never "one
        // reacts and the other does not".
        config.links[4].muted = true;
        config.sources[0].muted = true;
        config.blocks[4].enabled = false;
        keys.press(&mut config, key(0x74));
        assert_eq!(states(&config), [false; 4]);
        // All off, however they got there: all go on.
        keys.press(&mut config, key(0x74));
        assert_eq!(states(&config), [true; 4]);
        // A single thing on the key simply flips, as before.
        config.links[4].hotkey = bind(0x75, HotkeyMode::Toggle);
        keys.press(&mut config, key(0x75));
        assert!(config.links[4].muted);
        keys.press(&mut config, key(0x75));
        assert!(!config.links[4].muted);
    }

    #[test]
    fn hold_keys_on_several_things_hold_them_all_together() {
        let mut config = on_one_key(HotkeyMode::HoldOn);
        config.sinks[0].hotkey = bind(0x74, HotkeyMode::HoldOff);
        let mut keys = Hotkeys::default();
        let heard = |config: &Config, keys: &Hotkeys| {
            let (link, source, sink) = (&config.links[4], &config.sources[0], &config.sinks[0]);
            [
                !keys.muted(link.id, link.muted, &link.hotkey),
                !keys.muted(source.id, source.muted, &source.hotkey),
                !keys.muted(sink.id, sink.muted, &sink.hotkey),
                !keys.block_bypassed(config, &config.blocks[4]),
            ]
        };
        assert_eq!(heard(&config, &keys), [false, false, true, false]);
        assert_eq!(keys.press(&mut config, key(0x74)), Some(false));
        assert_eq!(heard(&config, &keys), [true, true, false, true]);
        assert!(keys.release(&mut config, 0x74));
        assert_eq!(heard(&config, &keys), [false, false, true, false]);
    }

    #[test]
    fn different_kinds_of_key_on_one_key_all_act() {
        let (mut config, group) = switch();
        // A member's select key, a toggle on a cable and a push-to-talk on
        // the source, all on '2'.
        config.links[4].hotkey = bind(b'2' as u16, HotkeyMode::Toggle);
        config.sources[0].hotkey = bind(b'2' as u16, HotkeyMode::HoldOn);
        let mut keys = Hotkeys::default();
        let source = config.sources[0].clone();
        assert_eq!(keys.press(&mut config, key(b'2' as u16)), Some(true));
        assert_eq!(active(&config, group), Some(11));
        assert!(config.links[4].muted);
        assert!(!keys.muted(source.id, source.muted, &source.hotkey));
        keys.release(&mut config, b'2' as u16);
        assert!(keys.muted(source.id, source.muted, &source.hotkey));
        assert_eq!(active(&config, group), Some(11));
        // The "next" key of the switch and an output's toggle on one key.
        config.sinks[0].hotkey = bind(0x70, HotkeyMode::Toggle);
        keys.press(&mut config, key(0x70));
        assert_eq!(active(&config, group), Some(12));
        assert!(config.sinks[0].muted);
    }

    // ---- What is swallowed --------------------------------------------

    const F13: u16 = 0x7C;
    const F14: u16 = 0x7D;

    fn plain() -> Moment {
        Moment::default()
    }

    fn ctrl() -> Moment {
        Moment { ctrl: true, ..Default::default() }
    }

    fn untouched() -> Moment {
        panic!("the system was asked about a key that cannot be swallowed")
    }

    fn interceptor(combos: &[Combo]) -> Interceptor {
        let mut interceptor = Interceptor::default();
        interceptor.set_blocked(combos);
        interceptor
    }

    #[test]
    fn only_the_exact_combination_is_swallowed() {
        let ctrl_f14 = Combo { key: F14, ctrl: true, ..Default::default() };
        let mut hook = interceptor(&[key(F13), ctrl_f14]);
        // F13 alone: swallowed and reported; with Ctrl: not ours.
        assert_eq!(hook.event(F13, false, true, false, ctrl), Verdict::Pass);
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(F13, false, true, false, plain), Verdict::Press(key(F13)));
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Release(F13));
        // F14 only with Ctrl.
        assert_eq!(hook.event(F14, false, true, false, plain), Verdict::Pass);
        assert_eq!(hook.event(F14, false, false, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(F14, false, true, false, ctrl), Verdict::Press(ctrl_f14));
        assert_eq!(hook.event(F14, false, false, false, untouched), Verdict::Release(F14));
        // Any other key: passes, and the system is not even asked.
        assert_eq!(hook.event(0x41, false, true, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(0x41, false, false, false, untouched), Verdict::Pass);
    }

    #[test]
    fn downs_and_ups_are_swallowed_in_pairs() {
        let mut hook = interceptor(&[key(F13)]);
        assert!(hook.event(F13, false, true, false, plain).swallows());
        // Auto-repeat: swallowed without a word, whatever is held by now.
        for _ in 0..3 {
            assert_eq!(hook.event(F13, false, true, false, untouched), Verdict::Swallow);
        }
        assert_eq!(hook.event(F13, false, true, false, untouched), Verdict::Swallow);
        // The release, once; another release has nothing to pair with.
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Release(F13));
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Pass);

        // A key that went down before it made the combination (or before the
        // hook was there): Windows counts it as down, so its repeats and its
        // release pass, and the program in front sees a whole key press.
        let held = || Moment { down_already: true, ..Default::default() };
        assert_eq!(hook.event(F13, false, true, false, held), Verdict::Pass);
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Pass);

        // Interception switched off while the key is held: its release is
        // still swallowed, then nothing more.
        assert!(hook.event(F13, false, true, false, plain).swallows());
        hook.set_blocked(&[]);
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Release(F13));
        assert_eq!(hook.event(F13, false, true, false, untouched), Verdict::Pass);
    }

    #[test]
    fn what_linemix_injects_itself_is_never_swallowed() {
        let mut hook = interceptor(&[key(F13)]);
        assert_eq!(hook.event(F13, false, true, true, untouched), Verdict::Pass);
        assert_eq!(hook.event(F13, false, false, true, untouched), Verdict::Pass);
        // Injected by any other program (a mouse utility sending F13) is
        // treated as a real key.
        assert_eq!(hook.event(F13, false, true, false, plain), Verdict::Press(key(F13)));
        // And ours in the middle of a held key does not disturb the pairing.
        assert_eq!(hook.event(F13, false, false, true, untouched), Verdict::Pass);
        assert_eq!(hook.event(F13, false, false, false, untouched), Verdict::Release(F13));
    }

    #[test]
    fn keys_windows_keeps_for_itself_are_refused() {
        let alt_tab = Combo { key: 0x09, alt: true, ..Default::default() };
        let alt_shift_tab = Combo { shift: true, ..alt_tab };
        let ctrl_esc = Combo { key: 0x1B, ctrl: true, ..Default::default() };
        let ctrl_alt_del = Combo { key: 0x2E, ctrl: true, alt: true, ..Default::default() };
        let win_l = Combo { key: 0x4C, win: true, ..Default::default() };
        let win = key(0x5B);
        for combo in [alt_tab, alt_shift_tab, ctrl_esc, ctrl_alt_del, win_l, win] {
            assert_eq!(refusal(&combo), Some(Refusal::System), "{combo:?}");
        }
        assert_eq!(refusal(&key(0x14)), Some(Refusal::Lock));
        assert_eq!(refusal(&key(0x90)), Some(Refusal::Lock));
        // Plain Tab, Esc and Delete, Scroll Lock, Pause, Print Screen and
        // the like are fine.
        for vk in [0x09, 0x1B, 0x2E, 0x91, 0x13, 0x03, 0x2C, 0x2D, 0x24, 0xB3, F13] {
            assert_eq!(refusal(&key(vk)), None, "{vk:02X}");
        }
        // Even if a file asks for them, they pass.
        let mut hook = interceptor(&[alt_tab, ctrl_esc, win, key(0x14)]);
        let alt = || Moment { alt: true, ..Default::default() };
        assert_eq!(hook.event(0x09, false, true, false, alt), Verdict::Pass);
        assert_eq!(hook.event(0x1B, false, true, false, ctrl), Verdict::Pass);
        assert_eq!(hook.event(0x5B, false, true, false, plain), Verdict::Pass);
        assert_eq!(hook.event(0x14, false, true, false, plain), Verdict::Pass);
    }

    #[test]
    fn the_keypad_twin_of_a_key_is_another_key() {
        use crate::keys::physical;
        // What the hook makes of Home and of keypad 7 with Num Lock off.
        let (home, _) = physical(0x24, true, false);
        let (keypad_7, _) = physical(0x24, false, false);
        let mut hook = interceptor(&[key(home)]);
        assert_eq!(hook.event(keypad_7, false, true, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(keypad_7, false, false, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(home, false, true, false, plain), Verdict::Press(key(home)));
        // Keypad 7 going up meanwhile is not taken for Home's release.
        assert_eq!(hook.event(keypad_7, false, false, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(home, false, false, false, untouched), Verdict::Release(home));

        // Keypad 7 kept: with Num Lock on or off it is the same key, and
        // the Home key is not touched.
        let mut hook = interceptor(&[key(keypad_7)]);
        assert_eq!(hook.event(home, false, true, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(physical(0x67, false, false).0, false, true, false, plain), Verdict::Press(key(0x67)));

        // The keypad's Enter and the main one.
        let keypad_enter = Combo { key: 0x0D, numpad: true, ..Default::default() };
        let mut hook = interceptor(&[keypad_enter]);
        assert_eq!(hook.event(0x0D, false, true, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(0x0D, true, true, false, plain), Verdict::Press(keypad_enter));
        assert_eq!(hook.event(0x0D, false, false, false, untouched), Verdict::Pass);
        assert_eq!(hook.event(0x0D, true, false, false, untouched), Verdict::Release(0x0D));

        // And the hotkeys tell them apart the same way.
        let (mut config, _) = switch();
        config.links[4].hotkey = bind(home, HotkeyMode::Toggle);
        let mut keys = Hotkeys::default();
        assert_eq!(keys.press(&mut config, key(keypad_7)), None);
        assert_eq!(keys.press(&mut config, key(home)), Some(true));
    }

    #[test]
    fn side_mouse_buttons_can_be_kept_and_the_others_cannot() {
        assert_eq!(refusal(&key(VK_MBUTTON)), Some(Refusal::Mouse));
        assert_eq!(refusal(&key(VK_LBUTTON)), Some(Refusal::Mouse));
        assert_eq!(refusal(&key(VK_RBUTTON)), Some(Refusal::Mouse));
        let back = key(crate::keys::VK_XBUTTON1);
        let alt_forward = Combo { key: crate::keys::VK_XBUTTON2, alt: true, ..Default::default() };
        let mut hook = interceptor(&[back, alt_forward, key(VK_MBUTTON)]);
        assert_eq!(hook.event(back.key, false, true, false, plain), Verdict::Press(back));
        assert_eq!(hook.event(back.key, false, false, false, untouched), Verdict::Release(back.key));
        // Forward only with Alt.
        assert_eq!(hook.event(alt_forward.key, false, true, false, plain), Verdict::Pass);
        assert_eq!(hook.event(alt_forward.key, false, false, false, untouched), Verdict::Pass);
        let alt = || Moment { alt: true, ..Default::default() };
        assert_eq!(hook.event(alt_forward.key, false, true, false, alt), Verdict::Press(alt_forward));
        // Let go after Alt: still the same press's release.
        assert_eq!(hook.event(alt_forward.key, false, false, false, untouched), Verdict::Release(alt_forward.key));
        // The middle button is refused even if asked for.
        assert_eq!(hook.event(VK_MBUTTON, false, true, false, untouched), Verdict::Pass);
    }

    #[test]
    fn only_allowed_intercepted_keys_are_listed_once() {
        let (mut config, _) = switch();
        let block = |vk| Some(Hotkey { combo: key(vk), mode: HotkeyMode::Toggle, block: true, cue: false });
        config.links[0].hotkey = block(F13);
        config.links[1].hotkey = block(F13);
        config.links[2].hotkey = bind(F14, HotkeyMode::Toggle);
        config.links[3].hotkey = block(0x14);
        assert_eq!(intercepted(&config), [key(F13)]);
    }

    #[test]
    fn a_key_held_to_talk_is_kept_with_whatever_is_held_besides() {
        let (mut config, _) = switch();
        let held = |combo| Some(Hotkey { combo, mode: HotkeyMode::HoldOn, block: true, cue: false });
        config.links[0].hotkey = held(key(F13));
        let kept = intercepted(&config);
        assert_eq!(kept.len(), 16);
        let shift = Combo { shift: true, ..key(F13) };
        assert!(kept.contains(&key(F13)) && kept.contains(&shift));
        // A hotkey of its own on one of them, not kept: that one passes.
        config.links[1].hotkey = Some(Hotkey { combo: shift, ..bind(F13, HotkeyMode::Toggle).unwrap() });
        assert!(!intercepted(&config).contains(&shift));
        // Only with more than its own modifiers, never fewer.
        config.links[1].hotkey = None;
        config.links[0].hotkey = held(shift);
        let kept = intercepted(&config);
        assert!(kept.len() == 8 && kept.iter().all(|combo| combo.shift));
        // What Windows keeps, and Alt+F4, stay as they are.
        config.links[0].hotkey = held(key(0x09));
        assert!(intercepted(&config).iter().all(|combo| !combo.alt));
        config.links[0].hotkey = held(key(0x73));
        assert!(intercepted(&config).iter().all(|combo| !combo.alt));
        // One that switches is kept in its very combination only.
        config.links[0].hotkey = Some(Hotkey { combo: key(F13), mode: HotkeyMode::Toggle, block: true, cue: false });
        assert_eq!(intercepted(&config), [key(F13)]);
    }

    #[test]
    fn the_key_that_saves_the_last_minutes_is_nobodys_while_none_are_kept() {
        // F13 saves the last minutes, kept to LineMix, and mutes a cable.
        let (mut config, _) = switch();
        config.settings.rewind_key = Some(Hotkey { combo: key(F13), mode: HotkeyMode::Toggle, block: true, cue: false });
        config.links[4].hotkey = bind(F13, HotkeyMode::Toggle);
        let muted = |config: &Config| config.links[4].muted;
        // No output's minutes are kept: the key is not the saving's, other
        // programs get it, and the cable answers it.
        assert!(!config.saves_last_minutes(key(F13)));
        assert!(intercepted(&config).is_empty());
        let mut keys = Hotkeys::default();
        assert_eq!(keys.press(&mut config, key(F13)), Some(true));
        assert!(muted(&config));
        // The same with an output named that is no longer there.
        config.settings.rewind_sink = Some(99);
        assert!(!config.saves_last_minutes(key(F13)));
        assert!(intercepted(&config).is_empty());
        // Kept: the key saves (and does nothing else, see `Core::key_down`),
        // and is LineMix's alone as asked.
        config.settings.rewind_sink = Some(2);
        assert!(config.saves_last_minutes(key(F13)) && !config.saves_last_minutes(key(F14)));
        assert_eq!(intercepted(&config), [key(F13)]);
    }
}
