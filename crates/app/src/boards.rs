//! The soundboards of the running lines: whom each one's sounds reach, and
//! what a click or a key asks of a sound.
//!
//! The sounds go into the line they sit on, for everyone the line goes to.
//! The user hears them apart from the line, on the listening device
//! (`linemix_engine::PadMonitor`): the line carries the user's own voice as
//! well, which nobody wants back in their ears. Where the line itself is
//! heard on that device already, they are not played twice.

use std::collections::{HashMap, HashSet};

use linemix_engine::fx::{ChainSpec, Effect, PadAction, PadMode, SoundboardSpec};
use linemix_engine::{BoardId, GraphSpec, Id, ListenTarget, SinkKind, SourceKind};

use crate::config::Config;
use crate::hotkeys::Hotkeys;

/// Where the sound of a line gets to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// To some output.
    Out,
    /// To none that is not muted: the line, its source or the output is, or
    /// another block of its switch is the one heard.
    Muted,
    /// The outputs it goes to sleep: no program records from their cables.
    Asleep,
    /// Its source or its outputs are not there (a program not running, a
    /// microphone pulled out), and it stands still.
    Still,
    /// It is connected to nothing.
    Nowhere,
}

/// What a soundboard plays: sound, how far through (0 to 1), whether paused.
pub type Playing = Vec<(u64, f32, bool)>;

/// How a soundboard stands in the running lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// It is switched on, and so are the effects it is among.
    pub on: bool,
    pub reach: Reach,
    /// The user hears the line itself: listens in on it, or it goes to the
    /// device listened on.
    pub heard_in_line: bool,
    /// Its block waits in a switch for its turn: its keys play nothing, so
    /// that one two members of the switch share plays the one whose turn it
    /// is.
    pub waits: bool,
    /// Its sounds are meant for the others, that is, for the line.
    pub others: bool,
}

impl Standing {
    /// Its sounds go down the line now, and out of it.
    fn carries(self) -> bool {
        self.on && self.others && self.reach == Reach::Out
    }
}

/// What there is to know of the running lines besides the settings.
pub struct Lines<'a> {
    pub graph: &'a GraphSpec,
    /// The device the user listens on.
    pub hearing: Option<&'a str>,
    /// The endpoints of LineMix's own cables, both ways, with the cable's
    /// number: what goes into one comes back wherever it is a source.
    pub cables: &'a HashMap<String, u32>,
    pub state: &'a LinesState,
}

/// What nothing tells of when it changes: how the lines run now.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LinesState {
    /// Sources and outputs that are not there: their lines stand still.
    pub gone: HashSet<Id>,
    /// Outputs that sleep, and chains inside cables nobody records from.
    pub asleep: HashSet<Id>,
    /// Listening in is refused, or has no line or no device.
    pub not_listening: bool,
}

/// Where the sound of the chain of `owner` gets to, and whether the user
/// hears it there. `seen` are the sources gone through on the way here.
fn reach(lines: &Lines, owner: Id, seen: &mut Vec<Id>) -> (Reach, bool) {
    let graph = lines.graph;
    let state = lines.state;
    if owner >= crate::core::CABLE_FX {
        // Inside a cable: whoever records from it hears it.
        let reach = if state.asleep.contains(&owner) { Reach::Asleep } else { Reach::Out };
        return (reach, heard_through(lines, None, Some((owner - crate::core::CABLE_FX) as u32), seen));
    }
    let sink_of = |id: Id| graph.sinks.iter().find(|sink| sink.id == id);
    let source_open = |id: Id| graph.sources.iter().any(|source| source.id == id && !source.muted);
    let runs = |source: Option<Id>, sink: Id| {
        if state.gone.contains(&sink) || source.is_some_and(|source| state.gone.contains(&source)) {
            Reach::Still
        } else if state.asleep.contains(&sink) {
            Reach::Asleep
        } else {
            Reach::Out
        }
    };
    // The lines the sound goes down, and the outputs it comes to through
    // those that let it.
    let links: Vec<_> = graph.links.iter().filter(|link| link.id == owner || link.source == owner || link.branch == Some(owner)).collect();
    let open = |link: &linemix_engine::LinkSpec| !link.muted && source_open(link.source);
    let into: Vec<(Id, Reach)> = match sink_of(owner) {
        Some(sink) => vec![(sink.id, runs(None, sink.id))],
        None => links.iter().filter(|link| open(link)).map(|link| (link.sink, runs(Some(link.source), link.sink))).collect(),
    };
    let outputs: Vec<_> = into.iter().filter_map(|(id, runs)| Some((sink_of(*id)?, *runs))).filter(|(sink, _)| !sink.muted).collect();
    let reach = if outputs.is_empty() {
        if links.is_empty() && into.is_empty() { Reach::Nowhere } else { Reach::Muted }
    } else {
        let any = |reach: Reach| outputs.iter().any(|(_, runs)| *runs == reach);
        [Reach::Out, Reach::Asleep].into_iter().find(|reach| any(*reach)).unwrap_or(Reach::Still)
    };
    let heard_there = outputs.iter().filter(|(_, runs)| *runs == Reach::Out).any(|(sink, _)| {
        let SinkKind::Device { endpoint } = &sink.kind;
        lines.hearing == Some(endpoint.as_str()) || heard_through(lines, Some(endpoint), lines.cables.get(endpoint).copied(), seen)
    });
    let listened = graph.listen.as_ref().is_some_and(|listen| match listen.target {
        ListenTarget::Source(id) => id == owner,
        ListenTarget::Branch(id) => id == owner || graph.sources.iter().any(|source| source.id == owner && source.branches.iter().any(|branch| branch.id == id)),
        ListenTarget::Link(id) => links.iter().any(|link| link.id == id),
        ListenTarget::Sink(id) => into.iter().any(|(sink, runs)| *sink == id && *runs == Reach::Out),
    });
    (reach, heard_there || (listened && !state.not_listening && lines.hearing.is_some()))
}

/// Whether the user hears what is played on `endpoint` or goes into cable
/// `cable`: some source takes it from there, and is heard.
fn heard_through(lines: &Lines, endpoint: Option<&str>, cable: Option<u32>, seen: &mut Vec<Id>) -> bool {
    lines.graph.sources.iter().any(|source| {
        let from = match &source.kind {
            SourceKind::Device { endpoint: from } => cable.is_some() && lines.cables.get(from).copied() == cable,
            SourceKind::Loopback { endpoint: from } => endpoint == Some(from.as_str()) || (cable.is_some() && lines.cables.get(from).copied() == cable),
            _ => false,
        };
        if !from || seen.contains(&source.id) {
            return false;
        }
        seen.push(source.id);
        reach(lines, source.id, seen).1
    })
}

/// Whether what the device the user listens on plays is taken into some
/// line: the sounds played to the user would go to the others from there,
/// even those meant for the user alone. Listening in is refused for the
/// same.
pub fn feeds_back(lines: &Lines) -> bool {
    let graph = lines.graph;
    graph.sources.iter().any(|source| {
        let SourceKind::Loopback { endpoint } = &source.kind else { return false };
        let heard = |id: Id| graph.sinks.iter().any(|sink| sink.id == id && !sink.muted);
        lines.hearing == Some(endpoint.as_str()) && !source.muted && graph.links.iter().any(|link| link.source == source.id && !link.muted && heard(link.sink))
    })
}

/// Every soundboard in the running chains, with how it stands.
pub fn standings(config: &Config, keys: &Hotkeys, lines: &Lines) -> HashMap<BoardId, Standing> {
    let mut found = HashMap::new();
    for (owner, chain) in config.live_chains() {
        if !chain.slots.iter().any(|slot| matches!(slot.effect, Effect::Soundboard(_))) {
            continue;
        }
        let bypassed = config.blocks.iter().find(|block| block.id == owner).is_some_and(|block| keys.block_bypassed(config, block));
        let (reach, heard_in_line) = reach(lines, owner, &mut Vec::new());
        let waits = config.block_silenced(owner);
        for (slot, now) in chain.slots.iter().zip(&crate::core::held_effects(chain, keys).slots) {
            if let Effect::Soundboard(spec) = &slot.effect {
                found.insert((owner, slot.id), Standing { on: now.enabled && !bypassed, reach, heard_in_line, waits, others: spec.hearers.others() });
            }
        }
    }
    found
}

/// The soundboards the user hears apart from their lines.
pub fn heard_apart(config: &Config, standings: &HashMap<BoardId, Standing>) -> Vec<(BoardId, SoundboardSpec)> {
    let heard = |board: BoardId, spec: &SoundboardSpec| {
        let Some(standing) = standings.get(&board) else { return false };
        // What is kept out of the line is not heard in it either.
        standing.on && spec.hearers.me() && !(spec.hearers.others() && standing.heard_in_line)
    };
    let boards = config.live_chains().flat_map(|(owner, chain): (Id, &ChainSpec)| {
        chain.slots.iter().filter_map(move |slot| match &slot.effect {
            Effect::Soundboard(spec) => Some(((owner, slot.id), spec)),
            _ => None,
        })
    });
    boards.filter(|(board, spec)| heard(*board, spec)).map(|(board, spec)| (board, spec.clone())).collect()
}

/// Which boards the user is to go on hearing apart from where their lines
/// are, and which lines are to go on from where the user hears them, now
/// that `before` has become `now`. `was_heard` and `heard` are those heard
/// apart before and from now on.
pub fn moves(before: &HashMap<BoardId, Standing>, now: &HashMap<BoardId, Standing>, was_heard: &HashSet<BoardId>, heard: &HashSet<BoardId>) -> (Vec<BoardId>, Vec<BoardId>) {
    let was = |board: &BoardId| before.get(board).copied();
    // Only a line that did run is where its sounds really are: what one at
    // rest played last is over.
    let ran = |standing: Standing| standing.carries() || (standing.on && standing.others && standing.heard_in_line);
    let to_user = heard.iter().filter(|board| !was_heard.contains(*board) && was(board).is_some_and(ran)).copied().collect();
    let to_line = now.iter().filter(|(board, standing)| {
        let Some(was) = was(board).filter(|_| was_heard.contains(*board) && standing.carries()) else { return false };
        // A line begins from silence as it is let through again. Listening
        // in on a cable's own effects runs them once more, from silence too.
        !was.carries() || (standing.heard_in_line && !was.heard_in_line)
    });
    (to_user, to_line.map(|(board, _)| *board).collect())
}

/// A sound as it plays now, in the line or to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Now {
    Silent,
    Playing,
    Paused,
}

impl Now {
    /// Sound `pad` among what is `playing` (sound, how far, paused).
    pub fn of(playing: &[(u64, f32, bool)], pad: u64) -> Self {
        let mut of_pad = playing.iter().filter(|(id, _, _)| *id == pad).peekable();
        match (of_pad.peek().is_some(), of_pad.any(|(_, _, paused)| !paused)) {
            (false, _) => Now::Silent,
            (true, true) => Now::Playing,
            (true, false) => Now::Paused,
        }
    }
}

/// What the key of a sound of way `mode` asks when it goes down. Said
/// outright where it depends on what the sound does now: the line and the
/// user's own hearing of it would otherwise each decide for themselves, and
/// one that is a moment ahead stop where the other starts.
pub fn key_asks(mode: PadMode, now: Now) -> PadAction {
    match (mode, now) {
        (PadMode::Restart | PadMode::Overlap | PadMode::Hold, _) => PadAction::Press,
        (PadMode::Toggle, Now::Silent) => PadAction::Start,
        (PadMode::Toggle, _) => PadAction::Stop,
        (PadMode::Pause, Now::Silent) => PadAction::Start,
        (PadMode::Pause, Now::Playing) => PadAction::Pause,
        (PadMode::Pause, Now::Paused) => PadAction::Resume,
    }
}

/// What a click on a sound asks, whatever its way: play, and stop.
pub fn click_asks(now: Now) -> PadAction {
    match now {
        Now::Silent => PadAction::Start,
        Now::Playing => PadAction::Stop,
        Now::Paused => PadAction::Resume,
    }
}

/// Have another player go on with what one is `playing`, from where it is:
/// `ask` it for each sound, one played over itself once.
pub fn join(playing: &[(u64, f32, bool)], ask: impl Fn(u64, PadAction)) {
    for (index, (pad, progress, paused)) in playing.iter().enumerate() {
        if playing[index + 1..].iter().any(|(later, _, _)| later == pad) {
            continue;
        }
        ask(*pad, PadAction::StartAt((progress.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16));
        if *paused {
            ask(*pad, PadAction::Pause);
        }
    }
}

/// What the line and the user's own hearing play, as one: a sound played in
/// both is told of as the line has it.
pub fn together(line: Vec<(u64, f32, bool)>, own: Vec<(u64, f32, bool)>) -> Vec<(u64, f32, bool)> {
    let mut all = line;
    let of_line = all.len();
    for sound in own {
        if !all[..of_line].iter().any(|(pad, _, _)| *pad == sound.0) {
            all.push(sound);
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use linemix_engine::fx::{Pad, PadHearers, Slot};

    const BOARD: BoardId = (10, 5);

    /// A microphone (1) into a block with a soundboard (10), into a cable
    /// (2); the microphone goes to the headphones (3) by itself.
    fn config(hearers: PadHearers) -> Config {
        let text = r#"{
            "sources": [{"id": 1, "kind": {"type": "device", "endpoint": "mic"}, "name": "Mic"}],
            "sinks": [{"id": 2, "kind": {"type": "device", "endpoint": "cable"}, "name": "Cable"},
                      {"id": 3, "kind": {"type": "device", "endpoint": "headphones"}, "name": "Headphones"}],
            "blocks": [{"id": 10, "name": "Sounds", "source": 1}],
            "links": [{"id": 20, "source": 10, "sink": 2}, {"id": 21, "source": 1, "sink": 3}]
        }"#;
        let mut config: Config = serde_json::from_str(text).unwrap();
        config.repair();
        let pad = Pad { id: 100, name: "Horn".into(), path: r"C:\x.mp3".into(), ..Pad::default() };
        let effect = Effect::Soundboard(SoundboardSpec { pads: vec![pad], hearers, ..SoundboardSpec::default() });
        config.blocks[0].fx = ChainSpec::from_slots(vec![Slot { id: 5, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() }]);
        config
    }

    fn all(config: &Config, listen: Option<ListenTarget>) -> HashMap<BoardId, Standing> {
        let keys = Hotkeys::default();
        let graph = crate::core::graph_spec(config, &keys, listen);
        standings(config, &keys, &Lines { graph: &graph, hearing: Some("headphones"), cables: &HashMap::new(), state: &LinesState::default() })
    }

    fn stands(config: &Config, listen: Option<ListenTarget>) -> Standing {
        all(config, listen)[&BOARD]
    }

    fn apart(config: &Config, listen: Option<ListenTarget>) -> bool {
        heard_apart(config, &all(config, listen)).iter().any(|(board, _)| *board == BOARD)
    }

    #[test]
    fn the_user_hears_the_sounds_apart_from_a_line_that_goes_elsewhere() {
        let mut config = config(PadHearers::Everyone);
        assert_eq!(stands(&config, None), Standing { on: true, reach: Reach::Out, heard_in_line: false, waits: false, others: true });
        assert!(apart(&config, None));
        // Kept to the others, nothing; to the user alone, always.
        for (hearers, heard) in [(PadHearers::Others, false), (PadHearers::Me, true)] {
            let config = self::config(hearers);
            assert_eq!(apart(&config, None), heard);
        }
        // Into the user's own headphones too: heard there, not twice.
        config.links.push(serde_json::from_str(r#"{"id": 22, "source": 10, "sink": 3}"#).unwrap());
        assert!(stands(&config, None).heard_in_line);
        assert!(!apart(&config, None));
        // That line muted, they are played apart again.
        config.links.last_mut().unwrap().muted = true;
        assert!(apart(&config, None));
    }

    #[test]
    fn a_line_listened_in_on_carries_the_sounds_already() {
        let config = config(PadHearers::Everyone);
        for (target, heard) in [
            (ListenTarget::Branch(10), true),
            (ListenTarget::Link(20), true),
            (ListenTarget::Sink(2), true),
            // Before the block, and beside it.
            (ListenTarget::Source(1), false),
            (ListenTarget::Link(21), false),
            (ListenTarget::Sink(3), false),
        ] {
            assert_eq!(stands(&config, Some(target)).heard_in_line, heard, "{target:?}");
            assert_eq!(apart(&config, Some(target)), !heard, "{target:?}");
        }
        // For the user alone they are in no line, whichever is listened to.
        assert!(apart(&self::config(PadHearers::Me), Some(ListenTarget::Branch(10))));
    }

    #[test]
    fn a_line_that_stands_still_or_is_not_let_listen_in_on_does_not_carry_them() {
        let keys = Hotkeys::default();
        let mut config = config(PadHearers::Everyone);
        config.links.push(serde_json::from_str(r#"{"id": 22, "source": 10, "sink": 3}"#).unwrap());
        let graph = crate::core::graph_spec(&config, &keys, Some(ListenTarget::Link(20)));
        let cables = HashMap::new();
        let of = |hearing, state: LinesState| {
            let standing = standings(&config, &keys, &Lines { graph: &graph, hearing: Some(hearing), cables: &cables, state: &state })[&BOARD];
            (standing.reach, standing.heard_in_line)
        };
        let gone = |ids: &[Id]| LinesState { gone: ids.iter().copied().collect(), ..LinesState::default() };
        let refused = LinesState { not_listening: true, ..LinesState::default() };
        assert_eq!(of("headphones", refused.clone()), (Reach::Out, true), "by the headphones themselves");
        assert_eq!(of("headphones", LinesState { not_listening: true, ..gone(&[1]) }), (Reach::Still, false));
        assert_eq!(of("speakers", refused), (Reach::Out, false));
        assert_eq!(of("speakers", LinesState::default()), (Reach::Out, true));
        // The outputs gone, one after another; or asleep.
        assert_eq!(of("headphones", gone(&[2])).0, Reach::Out);
        assert_eq!(of("headphones", gone(&[2, 3])).0, Reach::Still);
        assert_eq!(of("headphones", LinesState { asleep: HashSet::from([2]), ..gone(&[3]) }).0, Reach::Asleep);
        // Listened to where it comes out, with nothing to come there.
        let graph = crate::core::graph_spec(&config, &keys, Some(ListenTarget::Sink(2)));
        for (state, heard) in [(LinesState::default(), true), (gone(&[1]), false), (gone(&[2]), false)] {
            let lines = Lines { graph: &graph, hearing: Some("speakers"), cables: &cables, state: &state };
            assert_eq!(standings(&config, &keys, &lines)[&BOARD].heard_in_line, heard);
        }
    }

    #[test]
    fn a_line_taken_back_from_where_it_is_played_is_followed_there() {
        let mut config = config(PadHearers::Everyone);
        config.sinks[0].kind = SinkKind::Device { endpoint: "speakers".into() };
        config.sources.push(serde_json::from_str(r#"{"id": 4, "kind": {"type": "loopback", "endpoint": "speakers"}, "name": "All"}"#).unwrap());
        assert!(!stands(&config, None).heard_in_line);
        // Muted, it is listened in on all the same.
        config.sources.last_mut().unwrap().muted = true;
        assert!(stands(&config, Some(ListenTarget::Source(4))).heard_in_line);
        config.sources.last_mut().unwrap().muted = false;
        config.links.push(serde_json::from_str(r#"{"id": 23, "source": 4, "sink": 3}"#).unwrap());
        assert!(stands(&config, None).heard_in_line);
    }

    #[test]
    fn sounds_go_on_where_they_are_heard_next() {
        let out = Standing { on: true, reach: Reach::Out, heard_in_line: false, waits: false, others: true };
        let muted = Standing { reach: Reach::Muted, ..out };
        let heard_in = Standing { heard_in_line: true, ..out };
        let (apart, not) = (true, false);
        // Before, heard apart then; now, heard apart now: on to the user, on into the line.
        for (before, was, now, is, to_user, to_line) in [
            (out, not, out, apart, true, false),
            (heard_in, not, muted, apart, true, false),
            (muted, apart, out, apart, false, true),
            // Heard in the line itself from now on: it must not fall silent.
            (muted, apart, heard_in, not, false, true),
            (Standing { reach: Reach::Asleep, ..out }, apart, out, apart, false, true),
            (Standing { others: false, ..out }, apart, out, apart, false, true),
            (out, apart, heard_in, not, false, true),
            (out, apart, out, apart, false, false),
            (out, apart, muted, apart, false, false),
            // What a line at rest or a board switched off played last is over.
            (muted, not, out, apart, false, false),
            (Standing { on: false, ..out }, not, out, apart, false, false),
        ] {
            let one = |yes: bool| if yes { HashSet::from([BOARD]) } else { HashSet::new() };
            let moved = moves(&HashMap::from([(BOARD, before)]), &HashMap::from([(BOARD, now)]), &one(was), &one(is));
            assert_eq!((!moved.0.is_empty(), !moved.1.is_empty()), (to_user, to_line), "{before:?} {was} {now:?} {is}");
        }
        // Not known before: nothing of it can be playing.
        assert_eq!(moves(&HashMap::new(), &HashMap::from([(BOARD, out)]), &HashSet::new(), &HashSet::from([BOARD])), (vec![], vec![]));
    }

    #[test]
    fn a_line_that_comes_back_through_a_cable_is_followed_there() {
        let keys = Hotkeys::default();
        let mut config = config(PadHearers::Everyone);
        config.sources.push(serde_json::from_str(r#"{"id": 4, "kind": {"type": "device", "endpoint": "cable out"}, "name": "Cable"}"#).unwrap());
        config.links.push(serde_json::from_str(r#"{"id": 23, "source": 4, "sink": 3}"#).unwrap());
        // And round into itself: it is gone round once.
        config.links.push(serde_json::from_str(r#"{"id": 24, "source": 4, "sink": 2}"#).unwrap());
        let cables = HashMap::from([("cable".to_owned(), 9), ("cable out".to_owned(), 9)]);
        let heard = |config: &Config| {
            let graph = crate::core::graph_spec(config, &keys, None);
            let lines = Lines { graph: &graph, hearing: Some("headphones"), cables: &cables, state: &LinesState::default() };
            let inside = reach(&lines, crate::core::CABLE_FX + 9, &mut Vec::new());
            assert_eq!(inside.0, Reach::Out);
            (standings(config, &keys, &lines)[&BOARD].heard_in_line, inside.1)
        };
        assert_eq!(heard(&config), (true, true));
        config.links.retain(|link| link.id != 23);
        assert_eq!(heard(&config), (false, false));
    }

    #[test]
    fn what_the_headphones_play_taken_into_a_line_is_noticed() {
        let mut config = config(PadHearers::Me);
        config.sources.push(serde_json::from_str(r#"{"id": 4, "kind": {"type": "loopback", "endpoint": "headphones"}, "name": "All"}"#).unwrap());
        let feeds = |config: &Config| {
            let graph = crate::core::graph_spec(config, &Hotkeys::default(), None);
            feeds_back(&Lines { graph: &graph, hearing: Some("headphones"), cables: &HashMap::new(), state: &LinesState::default() })
        };
        assert!(!feeds(&config));
        config.links.push(serde_json::from_str(r#"{"id": 23, "source": 4, "sink": 2}"#).unwrap());
        assert!(feeds(&config));
        config.links.last_mut().unwrap().muted = true;
        assert!(!feeds(&config));
    }

    #[test]
    fn a_board_waiting_in_a_switch_is_told_of() {
        let mut config = config(PadHearers::Everyone);
        let mut other = config.blocks[0].clone();
        other.id = 11;
        config.blocks.push(other);
        config.switches.push(serde_json::from_str(r#"{"id": 30, "name": "One", "members": [10, 11], "active": 11}"#).unwrap());
        let all = all(&config, None);
        assert_eq!((all[&(10, 5)].waits, all[&(11, 5)].waits), (true, false));
        // A click in its window plays it to the user all the same.
        assert_eq!(heard_apart(&config, &all).len(), 2);
    }

    #[test]
    fn where_a_line_gets_to_is_told() {
        let base = config(PadHearers::Everyone);
        let with = |change: &dyn Fn(&mut Config)| {
            let mut config = base.clone();
            change(&mut config);
            stands(&config, None)
        };
        assert_eq!(with(&|c| c.links.retain(|link| link.id != 20)).reach, Reach::Nowhere);
        assert_eq!(with(&|c| c.links[0].muted = true).reach, Reach::Muted);
        assert_eq!(with(&|c| c.sinks[0].muted = true).reach, Reach::Muted);
        assert_eq!(with(&|c| c.sources[0].muted = true).reach, Reach::Muted);
        // Plugged into nothing it runs on silence, and gets there still.
        assert_eq!(with(&|c| c.blocks[0].source = None).reach, Reach::Out);
        // Switched off, itself or with all the block's effects.
        assert!(!with(&|c| c.blocks[0].fx.slots[0].enabled = false).on);
        assert!(!with(&|c| c.blocks[0].enabled = false).on);
        let mut off = base.clone();
        off.blocks[0].enabled = false;
        assert!(!apart(&off, None));
    }

    #[test]
    fn a_board_on_a_source_an_output_and_a_line_is_followed_the_same_way() {
        let base = config(PadHearers::Everyone);
        let board = base.blocks[0].fx.clone();
        let stands = |config: &Config, owner: Id, listen| all(config, listen)[&(owner, 5)];
        let mut config = base.clone();
        config.sources[0].fx = board.clone();
        // The microphone goes to the headphones too.
        assert_eq!(stands(&config, 1, None), Standing { on: true, reach: Reach::Out, heard_in_line: true, waits: false, others: true });
        config.links[1].muted = true;
        assert!(!stands(&config, 1, None).heard_in_line);
        assert!(stands(&config, 1, Some(ListenTarget::Branch(10))).heard_in_line);
        let mut config = base.clone();
        config.sinks[0].fx = board.clone();
        config.sinks[1].fx = board.clone();
        assert!(!stands(&config, 2, None).heard_in_line);
        assert!(stands(&config, 3, None).heard_in_line);
        config.links[0].fx = board;
        assert_eq!(stands(&config, 20, None), Standing { on: true, reach: Reach::Out, heard_in_line: false, waits: false, others: true });
        config.links[0].muted = true;
        assert_eq!(stands(&config, 20, None).reach, Reach::Muted);
    }

    #[test]
    fn a_click_plays_and_stops_and_a_key_does_what_its_way_says() {
        let playing = [(1, 0.5, false), (2, 0.5, true), (3, 0.9, true), (3, 0.1, false)];
        assert_eq!([1, 2, 3, 4].map(|pad| Now::of(&playing, pad)), [Now::Playing, Now::Paused, Now::Playing, Now::Silent]);
        assert_eq!([Now::Silent, Now::Playing, Now::Paused].map(click_asks), [PadAction::Start, PadAction::Stop, PadAction::Resume]);
        assert_eq!([Now::Silent, Now::Playing, Now::Paused].map(|now| key_asks(PadMode::Toggle, now)), [PadAction::Start, PadAction::Stop, PadAction::Stop]);
        assert_eq!([Now::Silent, Now::Playing, Now::Paused].map(|now| key_asks(PadMode::Pause, now)), [PadAction::Start, PadAction::Pause, PadAction::Resume]);
        for mode in [PadMode::Restart, PadMode::Overlap, PadMode::Hold] {
            assert_eq!(key_asks(mode, Now::Playing), PadAction::Press);
        }
    }

    #[test]
    fn another_player_goes_on_with_each_sound_once() {
        let asked = std::cell::RefCell::new(Vec::new());
        join(&[(1, 0.9, false), (2, 0.5, true), (1, 0.0, false)], |pad, action| asked.borrow_mut().push((pad, action)));
        assert_eq!(asked.into_inner(), [(2, PadAction::StartAt(32767)), (2, PadAction::Pause), (1, PadAction::StartAt(0))]);
    }

    #[test]
    fn a_sound_played_twice_is_told_of_once() {
        let line = vec![(1, 0.5, false), (1, 0.2, false)];
        let own = vec![(1, 0.45, false), (2, 0.1, true), (2, 0.3, false)];
        assert_eq!(together(line, own), [(1, 0.5, false), (1, 0.2, false), (2, 0.1, true), (2, 0.3, false)]);
    }
}
