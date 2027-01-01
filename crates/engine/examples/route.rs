//! Command-line harness for the engine.
//!
//! ```text
//! route devices
//! route apps
//! route run <seconds> <source>=<sink> [<source>=<sink> ...] [fx=<effects>] [listen=<what>@<device>]
//! ```
//!
//! A source is `mic:<name>`, `loop:<name>` or `app:<name>`; a sink is part of
//! a render device name. Names match case-insensitively by substring. End a
//! route with `!` to mute it.
//!
//! `fx=denoise,gate,compressor,multiband,leveller,echo,limiter` puts those
//! effects, with their default settings, on the first source. `branch=<effects>` makes a
//! processed copy of the first source instead, and the routes that end in `~`
//! start from that copy; `quiet` is an effect that turns down by 12 dB.
//! `plugin=<file>` adds a VST2 or VST3 plugin to the first source's effects, and
//! `editor` opens its window. `listen=link@<device>` plays a copy
//! of the first route on a device; `source` and `sink` listen to its ends.

use std::time::{Duration, Instant};

use linemix_engine::{
    BranchSpec, ChannelMode, Effect, Engine, EqSpec, Flow, GraphSpec, Levels, LinkSpec, ListenSpec, ListenTarget,
    SinkKind, SinkSpec, Slot, SourceKind, SourceSpec, apps, list_devices,
};

/// Prints what the engine logs, so that problems show up in the terminal.
struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        eprintln!("{}: {}", record.level(), record.args());
    }

    fn flush(&self) {}
}

fn main() {
    let _ = log::set_logger(&Stderr);
    log::set_max_level(log::LevelFilter::Info);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("devices") => devices(),
        Some("apps") => {
            for app in apps::list_audio_apps() {
                println!("{} {:<32} {}", if app.playing { "*" } else { " " }, app.name, app.exe_path);
            }
        }
        Some("run") if args.len() >= 3 => run(args[1].parse().expect("seconds"), &args[2..]),
        _ => eprintln!("usage: route devices | apps | run <seconds> <source>=<sink>..."),
    }
}

fn devices() {
    for device in list_devices().expect("list devices") {
        println!(
            "{:<8} {} {:<44} {:?}  {}",
            format!("{:?}", device.flow),
            if device.is_default { "*" } else { " " },
            device.name,
            device.form,
            device.id
        );
    }
}

fn find_device(flow: Flow, needle: &str) -> String {
    let needle = needle.to_lowercase();
    list_devices()
        .expect("list devices")
        .into_iter()
        .find(|d| d.flow == flow && d.name.to_lowercase().contains(&needle))
        .unwrap_or_else(|| panic!("no {flow:?} device matching '{needle}'"))
        .id
}

fn run(seconds: u64, routes: &[String]) {
    let mut graph = GraphSpec::default();
    let mut next_id = 1u64;
    let mut names: Vec<(u64, String)> = Vec::new();
    let mut id = |name: &str, names: &mut Vec<(u64, String)>| {
        let id = next_id;
        next_id += 1;
        names.push((id, name.to_string()));
        id
    };

    let parse_effects = |list: &str| -> Vec<Slot> {
        list.split(',')
            .enumerate()
            .map(|(index, name)| {
                let effect = match name {
                    "denoise" => Effect::Denoise(Default::default()),
                    "gate" => Effect::Gate(Default::default()),
                    "compressor" => Effect::Compressor(Default::default()),
                    "limiter" => Effect::Limiter(Default::default()),
                    "multiband" => Effect::Multiband(Default::default()),
                    "leveller" => Effect::Leveller(Default::default()),
                    "echo" => Effect::Echo(Default::default()),
                    "quiet" => Effect::Eq(EqSpec { enabled: true, preamp_db: -12.0, ..EqSpec::default() }),
                    other => panic!("unknown effect '{other}'"),
                };
                Slot { id: index as u64 + 1, enabled: true, effect, key_id: 0, key: None, key_mode: Default::default() }
            })
            .collect()
    };
    const BRANCH: u64 = 1_000_000;
    let mut effects: Vec<Slot> = Vec::new();
    let mut branch: Option<Vec<Slot>> = None;
    let mut listen: Option<(String, String)> = None;
    let mut show_editor = false;
    for route in routes {
        if let Some(list) = route.strip_prefix("fx=") {
            effects = parse_effects(list);
            continue;
        }
        if let Some(path) = route.strip_prefix("plugin=") {
            let spec = linemix_engine::PluginSpec { instance: 1, path: path.to_owned(), ..Default::default() };
            effects.push(Slot { id: 900, enabled: true, effect: Effect::Plugin(spec), key_id: 0, key: None, key_mode: Default::default() });
            continue;
        }
        if route == "editor" {
            show_editor = true;
            continue;
        }
        if let Some(list) = route.strip_prefix("branch=") {
            branch = Some(parse_effects(list));
            continue;
        }
        if let Some(spec) = route.strip_prefix("listen=") {
            let (what, device) = spec.split_once('@').expect("listen is <source|link|sink>@<device>");
            listen = Some((what.to_owned(), device.to_owned()));
            continue;
        }
        // A trailing '!' mutes the cable: streams open, meters run, nothing is heard.
        let (route, muted) = match route.strip_suffix('!') {
            Some(rest) => (rest, true),
            None => (route.as_str(), false),
        };
        // A trailing '~' starts the cable from the processed copy.
        let (route, through_branch) = match route.strip_suffix('~') {
            Some(rest) => (rest, true),
            None => (route, false),
        };
        let (source, sink) = route.split_once('=').expect("route is <source>=<sink>");
        let (kind, name) = source.split_once(':').expect("source is <kind>:<name>");
        let kind = match kind {
            "mic" => SourceKind::Device { endpoint: find_device(Flow::Capture, name) },
            "loop" => SourceKind::Loopback { endpoint: find_device(Flow::Render, name) },
            "app" => {
                let needle = name.to_lowercase();
                let app = apps::list_audio_apps()
                    .into_iter()
                    .find(|a| a.name.to_lowercase().contains(&needle) || a.exe_path.to_lowercase().contains(&needle))
                    .unwrap_or_else(|| panic!("no audio application matching '{name}'"));
                SourceKind::App { exe_path: app.exe_path }
            }
            other => panic!("unknown source kind '{other}'"),
        };
        let source_id = match graph.sources.iter().find(|s| s.kind == kind) {
            Some(existing) => existing.id,
            None => {
                let source_id = id(source, &mut names);
                graph.sources.push(SourceSpec {
                    id: source_id,
                    kind,
                    gain: 1.0,
                    muted: false,
                    channels: ChannelMode::Stereo,
                    pair: 0,
                    fx: Default::default(),
                    branches: Vec::new(),
                });
                source_id
            }
        };
        let kind = SinkKind::Device { endpoint: find_device(Flow::Render, sink) };
        let sink_id = match graph.sinks.iter().find(|s| s.kind == kind) {
            Some(existing) => existing.id,
            None => {
                let sink_id = id(sink, &mut names);
                graph.sinks.push(SinkSpec { id: sink_id, kind, gain: 1.0, muted: false, fx: Default::default(), sleeps_with: None, prompt: false, folded: false });
                sink_id
            }
        };
        let link_id = id(route, &mut names);
        graph.links.push(LinkSpec {
            id: link_id,
            source: source_id,
            sink: sink_id,
            gain: 1.0,
            muted,
            fx: Default::default(),
            branch: through_branch.then_some(BRANCH),
        });
    }

    if let Some(source) = graph.sources.first_mut() {
        source.fx.slots = effects;
        if let Some(slots) = branch {
            source.branches.push(BranchSpec { id: BRANCH, fx: linemix_engine::ChainSpec::from_slots(slots) });
        }
    }
    if let Some((what, device)) = &listen {
        let link = graph.links.first().expect("a route to listen to");
        let target = match what.as_str() {
            "source" => ListenTarget::Source(link.source),
            "link" => ListenTarget::Link(link.id),
            "sink" => ListenTarget::Sink(link.sink),
            other => panic!("cannot listen to '{other}'"),
        };
        graph.listen = Some(ListenSpec { target, endpoint: Some(find_device(Flow::Render, device)), gain: 1.0 });
    }

    let has_plugin = graph.sources.first().is_some_and(|s| s.fx.slots.iter().any(|slot| matches!(slot.effect, Effect::Plugin(_))));
    if has_plugin {
        linemix_engine::plugin::set_listener(|event| match event {
            linemix_engine::PluginEvent::State { state, .. } => eprintln!("plugin settings changed ({} characters)", state.len()),
            other => eprintln!("plugin: {other:?} -> {:?}", linemix_engine::plugin::status(1)),
        });
    }
    let engine = Engine::new(|event| eprintln!("event: {event:?}"));
    engine.apply(&graph);

    let name = |id: u64| names.iter().find(|(i, _)| *i == id).map(|(_, n)| n.as_str()).unwrap_or("?");
    let db = |level: f32| if level > 0.0 { format!("{:6.1} dB", 20.0 * level.log10()) } else { "   -inf   ".into() };
    let started = Instant::now();
    let mut levels = Levels::default();
    let mut editor_shown = false;
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(500));
        if show_editor && !editor_shown && linemix_engine::plugin::status(1).is_some() {
            linemix_engine::plugin::show_editor(1);
            editor_shown = true;
        }
        engine.read_levels(&mut levels);
        let status = engine.status();
        let mut line = String::new();
        for source in &graph.sources {
            line += &format!("[{} {:?} {}] ", name(source.id), status.get(&source.id), db(levels.sources[&source.id]));
        }
        for link in &graph.links {
            line += &format!("({} {}) ", name(link.id), db(levels.links[&link.id]));
        }
        for sink in &graph.sinks {
            line += &format!("[{} {:?} {}] ", name(sink.id), status.get(&sink.id), db(levels.sinks[&sink.id]));
        }
        if graph.listen.is_some() {
            line += &format!("listen {:?} ", engine.listen_status());
        }
        if let Some(source) = graph.sources.first().filter(|source| !source.fx.slots.is_empty()) {
            let mut reduction = Vec::new();
            engine.read_reduction(source.id, &mut reduction);
            let shown: Vec<String> = reduction.iter().take(source.fx.slots.len()).map(|db| format!("{db:.1}")).collect();
            line += &format!("fx -[{}] dB", shown.join(" "));
        }
        println!("{line}");
    }
}
