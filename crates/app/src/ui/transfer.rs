//! Settings to and from a file (see `share`): its place in the settings
//! window, the window where what goes into a file is chosen, and the window
//! where what comes out of one is.

use std::path::PathBuf;

use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Align2, CornerRadius, CursorIcon, Rect, Sense, Ui, pos2, vec2};
use linemix_engine::{DeviceInfo, Flow};

use super::App;
use super::floating::Window;
use crate::config::Config;
use crate::core::Core;
use crate::i18n::Strings;
use crate::import::{self, FileKind};
use crate::share::{self, Choices, Package, Problem, Selection};
use crate::theme::{self, icon};
use crate::widgets::{self, ButtonKind};

/// What the window that saves a file holds.
#[derive(Default)]
pub(super) struct ExportForm {
    selection: Selection,
    /// How the last save went: where to and what could not be put in, or why not.
    result: Option<Result<(PathBuf, Vec<String>), String>>,
}

/// A file dialog that is open.
pub(super) enum Pending {
    Save(Receiver<Option<PathBuf>>),
    Open(Receiver<Option<PathBuf>>),
    /// A file being read, on a thread of its own: a large one must not hold
    /// up the window or the hotkeys meanwhile.
    Reading(PathBuf, Receiver<Result<Package, Problem>>),
}

/// A file that was opened, and what is to be taken from it.
pub(super) struct Review {
    /// What to call it: its own title, or else the file's name.
    title: String,
    package: Package,
    choices: Choices,
    /// The device whose list of choices is unfolded.
    open_device: Option<usize>,
    done: Option<Done>,
}

/// What loading came to.
struct Done {
    profiles: usize,
    cables: usize,
    presets: usize,
    blocks: usize,
    settings: bool,
    /// Sources and outputs still without a device.
    waiting: usize,
}

impl App {
    /// The part of the settings window that leads to the two windows here.
    pub(super) fn transfer_section(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        ui.add(egui::Label::new(egui::RichText::new(strings.transfer_about).font(theme::text(11.5)).color(theme::col().text_dim)).wrap());
        if widgets::menu_row(ui, icon::SAVE, strings.transfer_save, strings.transfer_save_note, theme::col().text).clicked() {
            self.open_window(Window::Export, core);
        }
        if widgets::menu_row(ui, icon::OPEN_FILE, strings.transfer_open, strings.transfer_open_note, theme::col().text).clicked()
            && self.transfer.is_none()
        {
            self.transfer_problem = None;
            let owner = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
            self.transfer = Some(Pending::Open(import::pick_file(owner, FileKind::Package)));
        }
        if let Some(problem) = &self.transfer_problem {
            ui.add(egui::Label::new(egui::RichText::new(problem).font(theme::text(12.0)).color(theme::col().danger)).wrap());
        }
    }

    pub(super) fn transfer_pending(&self) -> bool {
        self.transfer.is_some()
    }

    /// See whether the file dialog that is open has been answered, and do
    /// what was asked for: write the file, or open the one picked.
    pub(super) fn poll_transfer(&mut self, core: &mut Core, strings: &Strings) {
        if let Some(Pending::Reading(path, read)) = &self.transfer {
            let read = match read.try_recv() {
                Ok(read) => read,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(Problem::Unreadable(String::new())),
            };
            let path = path.clone();
            self.transfer = None;
            self.show_package(path, read, core, strings);
            return;
        }
        let answer = match &self.transfer {
            None | Some(Pending::Reading(..)) => return,
            Some(Pending::Save(answer) | Pending::Open(answer)) => match answer.try_recv() {
                Ok(answer) => answer,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => None,
            },
        };
        let saving = matches!(self.transfer, Some(Pending::Save(_)));
        self.transfer = None;
        let Some(path) = answer else { return };
        if saving {
            let (package, left_out) = share::build(&core.settled(), &self.export.selection, &self.devices);
            self.export.result = Some(match share::write(&path, &package) {
                Ok(()) => Ok((path, left_out)),
                Err(error) => Err(error.to_string()),
            });
        } else {
            self.open_package(path, core, strings);
        }
    }

    /// Open a file somebody saved: show what is in it, in a window of its
    /// own, for the user to choose from. A file that cannot be opened is
    /// said so in the settings window.
    pub(super) fn open_package(&mut self, path: PathBuf, _core: &mut Core, _strings: &Strings) {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let reading = path.clone();
        let spawned = std::thread::Builder::new().name("linemix-read".into()).spawn(move || {
            let _ = sender.send(share::read(&reading));
        });
        if spawned.is_ok() {
            self.transfer = Some(Pending::Reading(path, receiver));
        }
    }

    /// Show what a file that was read holds, or why it could not be.
    fn show_package(&mut self, path: PathBuf, read: Result<Package, Problem>, core: &mut Core, strings: &Strings) {
        let problem = match read {
            Ok(package)
                if package.settings.is_none()
                    && package.profiles.is_empty()
                    && package.cables.is_empty()
                    && package.presets.is_empty()
                    && package.blocks.is_empty() =>
            {
                strings.import_empty.to_owned()
            }
            Ok(package) => {
                let title = if package.title.is_empty() {
                    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
                } else {
                    package.title.clone()
                };
                let choices = Choices::all(&package, &core.config, &self.devices);
                self.review = Some(Review { title, package, choices, open_device: None, done: None });
                self.transfer_problem = None;
                self.open_window(Window::Import, core);
                return;
            }
            Err(Problem::NotOurs) => strings.import_not_ours.to_owned(),
            Err(Problem::Newer) => strings.import_newer.to_owned(),
            Err(Problem::TooLarge) => strings.import_too_large.to_owned(),
            Err(Problem::Unreadable(reason)) => format!("{} {reason}", strings.import_unreadable),
        };
        self.transfer_problem = Some(problem);
        self.open_window(Window::Settings, core);
    }

    /// The window where what goes into a file is chosen.
    pub(super) fn export_window(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        let mut save = false;
        self.body(ui, |app, ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(4, 4)).show(ui, |ui| {
                let config = &core.config;
                if app.pane.fresh {
                    // Everything, to begin with: what is not wanted is unticked.
                    app.export = ExportForm { selection: Selection::all(config), result: None };
                }
                let form = &mut app.export;
                let chosen = &mut form.selection;
                // What has gone since the window was opened is not chosen any more.
                chosen.profiles.retain(|id| config.is_profile(*id));
                chosen.cables.retain(|id| config.cables.iter().any(|c| c.id == *id));
                chosen.presets.retain(|index| *index < config.presets.len());
                chosen.blocks.retain(|id| config.blocks.iter().any(|b| b.id == *id));

                let width = ui.available_width();
                widgets::text_field(ui, ui.scope_id().with("export-name"), &mut chosen.title, strings.export_name, None, width, strings.fx_search_clear);
                ui.add_space(2.0);
                widgets::text_field(ui, ui.scope_id().with("export-about"), &mut chosen.description, strings.export_about, None, width, strings.fx_search_clear);
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(strings.export_what).font(theme::text(13.5)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, strings.export_none, ButtonKind::Normal).clicked() {
                            *chosen = Selection { title: std::mem::take(&mut chosen.title), description: std::mem::take(&mut chosen.description), ..Selection::default() };
                        }
                        if widgets::button(ui, strings.export_all, ButtonKind::Normal).clicked() {
                            let all = Selection::all(config);
                            *chosen = Selection { title: std::mem::take(&mut chosen.title), description: std::mem::take(&mut chosen.description), ..all };
                        }
                    });
                });
                widgets::check_row(ui, &mut chosen.settings, strings.export_settings, strings.export_settings_note);

                let flip = |list: &mut Vec<u64>, id: u64, on: bool| {
                    list.retain(|other| *other != id);
                    if on {
                        list.push(id);
                    }
                };
                widgets::section(ui, strings.export_profiles);
                for profile in &config.profiles {
                    let mut on = chosen.profiles.contains(&profile.id);
                    let note = if profile.id == config.active_profile { strings.profile_live } else { "" };
                    if widgets::check_row(ui, &mut on, &profile.name, note) {
                        flip(&mut chosen.profiles, profile.id, on);
                    }
                }
                if !config.cables.is_empty() {
                    widgets::section(ui, strings.export_cables);
                    for cable in &config.cables {
                        let mut on = chosen.cables.contains(&cable.id);
                        if widgets::check_row(ui, &mut on, &cable.name, "") {
                            chosen.cables.retain(|other| *other != cable.id);
                            if on {
                                chosen.cables.push(cable.id);
                            }
                        }
                    }
                }
                if !config.presets.is_empty() {
                    widgets::section(ui, strings.export_presets);
                    for (index, preset) in config.presets.iter().enumerate() {
                        let mut on = chosen.presets.contains(&index);
                        let note = format!("{}: {}", strings.count_effects, preset.chain.slots.len());
                        if widgets::check_row(ui, &mut on, &preset.name, &note) {
                            chosen.presets.retain(|other| *other != index);
                            if on {
                                chosen.presets.push(index);
                                chosen.presets.sort_unstable();
                            }
                        }
                    }
                }
                if !config.blocks.is_empty() {
                    widgets::section(ui, strings.export_blocks);
                    for block in &config.blocks {
                        let mut on = chosen.blocks.contains(&block.id);
                        let note = format!("{}: {}", strings.count_effects, block.fx.slots.len());
                        if widgets::check_row(ui, &mut on, &block.name, &note) {
                            flip(&mut chosen.blocks, block.id, on);
                        }
                    }
                }
                ui.add_space(4.0);
                widgets::toggle(ui, &mut chosen.files, strings.export_files, strings.export_files_hint);

                ui.add_space(6.0);
                let empty = chosen.is_empty();
                ui.horizontal(|ui| {
                    if widgets::icon_text_button(ui, icon::SAVE, strings.export_go, ButtonKind::Primary).clicked() && !empty {
                        save = true;
                    }
                    if empty {
                        ui.label(egui::RichText::new(strings.export_empty).font(theme::text(12.0)).color(theme::col().text_dim));
                    }
                });

                match &form.result {
                    None => {}
                    Some(Err(reason)) => {
                        let text = format!("{} {reason}", strings.export_failed);
                        ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(12.0)).color(theme::col().danger)).wrap());
                    }
                    Some(Ok((path, left_out))) => {
                        ui.add_space(4.0);
                        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(icon::CHECK).font(theme::icons(12.0)).color(theme::col().control));
                            let text = format!("{}: {name}", strings.export_done);
                            let room = ui.available_width() - 150.0;
                            let galley = widgets::elided(ui, &text, theme::text(12.5), theme::col().text, room.max(60.0));
                            ui.label(galley);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if widgets::button(ui, strings.export_show, ButtonKind::Normal).clicked() {
                                    // Windows' own Explorer, by its full path.
                                    let windows = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
                                    let _ = std::process::Command::new(windows.join("explorer.exe")).arg(format!("/select,{}", path.display())).spawn();
                                }
                            });
                        });
                        if !left_out.is_empty() {
                            let text = format!("{}\n{}", strings.export_left_out, left_out.join("\n"));
                            ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(theme::col().warning)).wrap());
                        }
                    }
                }
            });
        });
        if save && self.transfer.is_none() {
            let config = &core.config;
            let chosen = &self.export.selection;
            // Called after the one thing in it, when it holds just one.
            let only_profile = (chosen.profiles.len() == 1 && chosen.presets.is_empty())
                .then(|| config.profiles.iter().find(|p| p.id == chosen.profiles[0]).map(|p| p.name.clone()))
                .flatten();
            let only_preset = (chosen.presets.len() == 1 && chosen.profiles.is_empty() && !chosen.settings)
                .then(|| config.presets.get(chosen.presets[0]).map(|p| p.name.clone()))
                .flatten();
            let only_block = (chosen.blocks.len() == 1 && chosen.presets.is_empty() && chosen.profiles.is_empty() && !chosen.settings)
                .then(|| config.blocks.iter().find(|b| b.id == chosen.blocks[0]).map(|b| b.name.clone()))
                .flatten();
            let fallback = only_block.or(only_preset).or(only_profile).unwrap_or_else(|| "LineMix".to_owned());
            let owner = self.shared.main_window.load(std::sync::atomic::Ordering::Acquire);
            self.export.result = None;
            self.transfer = Some(Pending::Save(import::pick_save(owner, share::file_name(&chosen.title, &fallback))));
        }
    }

    /// The window where what comes out of a file is chosen.
    pub(super) fn import_window(&mut self, ui: &mut Ui, core: &mut Core, strings: &Strings) {
        let Some(mut review) = self.review.take() else {
            self.pane.close = true;
            return;
        };
        let devices = self.devices.clone();
        let mut load = false;
        let mut close = false;
        self.body(ui, |_, ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(4, 4)).show(ui, |ui| {
                let c = theme::col();
                ui.label(egui::RichText::new(&review.title).font(theme::strong(15.0)));
                if !review.package.description.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(&review.package.description).font(theme::text(12.0)).color(c.text_dim)).wrap());
                }

                if let Some(done) = &review.done {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(icon::CHECK).font(theme::icons(13.0)).color(c.control));
                        ui.label(egui::RichText::new(strings.import_done).font(theme::text(13.5)));
                    });
                    let mut parts = Vec::new();
                    if done.settings {
                        parts.push(strings.export_settings.to_owned());
                    }
                    let counts = [
                        (done.profiles, strings.export_profiles),
                        (done.cables, strings.export_cables),
                        (done.presets, strings.export_presets),
                        (done.blocks, strings.export_blocks),
                    ];
                    for (count, what) in counts {
                        if count > 0 {
                            parts.push(format!("{what}: {count}"));
                        }
                    }
                    ui.add(egui::Label::new(egui::RichText::new(parts.join("  ·  ")).font(theme::text(12.0)).color(c.text_dim)).wrap());
                    if done.waiting > 0 {
                        ui.add_space(4.0);
                        let text = strings.import_waiting.replace("{n}", &done.waiting.to_string());
                        ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(12.5)).color(c.danger)).wrap());
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::button(ui, strings.done, ButtonKind::Primary).clicked() {
                                close = true;
                            }
                        });
                    });
                    return;
                }

                let Review { package, choices, open_device, .. } = &mut review;
                ui.add_space(6.0);
                ui.label(egui::RichText::new(strings.import_what).font(theme::text(13.5)));
                if package.settings.is_some() {
                    widgets::check_row(ui, &mut choices.settings, strings.export_settings, strings.export_settings_note);
                }
                if !package.profiles.is_empty() {
                    widgets::section(ui, strings.export_profiles);
                    for (profile, on) in package.profiles.iter().zip(&mut choices.profiles) {
                        let setup = &profile.setup;
                        let note = format!("{}: {}, {}: {}", strings.count_sources, setup.sources.len(), strings.count_outputs, setup.sinks.len());
                        widgets::check_row(ui, on, &profile.name, &note);
                    }
                }
                if !package.cables.is_empty() {
                    widgets::section(ui, strings.export_cables);
                    for (cable, on) in package.cables.iter().zip(&mut choices.cables) {
                        widgets::check_row(ui, on, &cable.name, "");
                    }
                }
                if !package.presets.is_empty() {
                    widgets::section(ui, strings.export_presets);
                    for (preset, on) in package.presets.iter().zip(&mut choices.presets) {
                        let note = format!("{}: {}", strings.count_effects, preset.chain.slots.len());
                        widgets::check_row(ui, on, &preset.name, &note);
                    }
                }

                if !package.blocks.is_empty() {
                    widgets::section(ui, strings.export_blocks);
                    for (block, on) in package.blocks.iter().zip(&mut choices.blocks) {
                        let note = format!("{}: {}", strings.count_effects, block.fx.slots.len());
                        widgets::check_row(ui, on, &block.name, &note);
                    }
                    ui.add(egui::Label::new(egui::RichText::new(strings.import_blocks_hint).font(theme::text(11.5)).color(c.text_dim)).wrap());
                }

                if choices.profiles.contains(&true) {
                    ui.add_space(4.0);
                    let hint = if choices.replace { strings.import_replace_hint } else { strings.import_join_hint };
                    if widgets::toggle(ui, &mut choices.replace, strings.import_replace, hint) {
                        // One's own setup moved keeps its keys as they were.
                        choices.intercept = choices.replace;
                    }
                }
                // The settings have a key too: the one that saves the last minutes.
                if (choices.profiles.contains(&true) || choices.blocks.contains(&true) || choices.settings) && share::has_keys(package, choices) {
                    let clashes = if choices.replace { 0 } else { share::key_clashes(&core.config, package, choices) };
                    let hint = if clashes > 0 && choices.keys {
                        strings.import_keys_clash.replace("{n}", &clashes.to_string())
                    } else {
                        strings.import_keys_hint.to_owned()
                    };
                    widgets::toggle(ui, &mut choices.keys, strings.import_keys, &hint);
                    let kept = share::keys_to_intercept(package, choices);
                    if choices.keys && !kept.is_empty() {
                        let names: Vec<String> = kept.iter().map(|combo| combo.label(strings.lang)).collect();
                        let hint = strings.import_intercept_hint.replace("{keys}", &names.join(", "));
                        widgets::toggle(ui, &mut choices.intercept, strings.import_intercept, &hint);
                    }
                }

                // ---- Which device here each device of the file is. ----
                let in_use = share::devices_in_use(package, choices);
                if in_use.contains(&true) {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(strings.import_devices).font(theme::text(13.5)));
                    ui.add(egui::Label::new(egui::RichText::new(strings.import_devices_about).font(theme::text(11.5)).color(c.text_dim)).wrap());
                    for index in 0..package.devices.len() {
                        if !in_use[index] {
                            continue;
                        }
                        let note = &package.devices[index];
                        let flow = if note.render { Flow::Render } else { Flow::Capture };
                        let here = choices.devices[index].as_deref().and_then(|id| devices.iter().find(|d| d.id == id && d.flow == flow));
                        let glyph = if note.render { icon::SPEAKERS } else { icon::MICROPHONE };
                        let open = *open_device == Some(index);
                        if device_row(ui, glyph, &note.name, here.map(|d| d.name.as_str()), strings.import_later, open).clicked() {
                            *open_device = (!open).then_some(index);
                        }
                        if open {
                            // A device here stands for one device of the file.
                            let taken = |id: &str| {
                                (0..package.devices.len()).any(|other| {
                                    other != index && in_use[other] && package.devices[other].render == note.render && choices.devices[other].as_deref() == Some(id)
                                })
                            };
                            let candidates: Vec<&DeviceInfo> = devices.iter().filter(|d| d.flow == flow && !taken(&d.id)).collect();
                            let mut picked = None;
                            for device in candidates {
                                let active = choices.devices[index].as_deref() == Some(device.id.as_str());
                                let ink = if active { c.text } else { c.text_dim };
                                if widgets::menu_row(ui, glyph, &device.name, if active { "●" } else { "" }, ink).clicked() {
                                    picked = Some(Some(device.id.clone()));
                                }
                            }
                            let active = choices.devices[index].is_none();
                            if widgets::menu_row(ui, icon::CLOSE, strings.import_later, if active { "●" } else { "" }, if active { c.text } else { c.text_dim }).clicked() {
                                picked = Some(None);
                            }
                            if let Some(picked) = picked {
                                choices.devices[index] = picked;
                                *open_device = None;
                            }
                        }
                    }
                }

                let plugins = share::plugins_to_allow(package, choices, &core.config);
                if !plugins.is_empty() {
                    ui.add_space(6.0);
                    let text = format!("{}\n{}", strings.import_plugins, plugins.join("\n"));
                    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(c.warning)).wrap());
                }
                let absent = share::absent_files(package, choices);
                if !absent.is_empty() {
                    ui.add_space(6.0);
                    let text = format!("{}\n{}", strings.import_absent, absent.join("\n"));
                    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(c.warning)).wrap());
                }

                ui.add_space(8.0);
                let nothing = choices.takes_nothing();
                ui.horizontal(|ui| {
                    if nothing {
                        ui.label(egui::RichText::new(strings.import_nothing).font(theme::text(12.0)).color(c.text_dim));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, strings.import_go, ButtonKind::Primary).clicked() && !nothing {
                            load = true;
                        }
                        if widgets::button(ui, strings.cancel, ButtonKind::Normal).clicked() {
                            close = true;
                        }
                    });
                });
            });
        });

        if load {
            let moved = share::unpack_files(&review.package, &review.choices, &Config::path().with_file_name("files"));
            let applied = share::apply(&core.settled(), &review.package, &review.choices, &moved);
            // Profiles that joined the ones here: the first is shown. Ones
            // that replaced them: the first is live already.
            let replaced = review.choices.replace && applied.profiles > 0;
            let show = if replaced { None } else { applied.first_profile };
            core.take_config(applied.config, show);
            // A device that has turned up since the file was read.
            core.adopt_awaited(&devices);
            self.shared.hotkeys_changed();
            let waiting =
                core.config.sources.iter().filter(|s| s.awaiting.is_some()).count() + core.config.sinks.iter().filter(|s| s.awaiting.is_some()).count();
            review.done = Some(Done {
                profiles: applied.profiles,
                cables: applied.cables,
                presets: applied.presets,
                blocks: applied.blocks,
                settings: applied.settings,
                waiting,
            });
        }
        if close {
            self.pane.close = true;
        } else {
            self.review = Some(review);
        }
    }
}

/// A device of the file and what stands for it here: its name there, and
/// under it the device here, or that there is none yet, in red. A click
/// unfolds the choice.
fn device_row(ui: &mut Ui, glyph: &str, theirs: &str, here: Option<&str>, none: &str, open: bool) -> egui::Response {
    const HEIGHT: f32 = 44.0;
    const TILE: f32 = 30.0;
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let c = theme::col();
    let painter = ui.painter();
    if response.hovered() || open {
        painter.rect_filled(rect, CornerRadius::same(8), c.raised);
    }
    let tile = Rect::from_center_size(pos2(rect.left() + 8.0 + TILE / 2.0, rect.center().y), vec2(TILE, TILE));
    let ink = if here.is_some() { c.text_dim } else { c.danger };
    painter.rect_filled(tile, CornerRadius::same(8), if open { c.raised_hover } else { c.raised });
    painter.text(tile.center(), Align2::CENTER_CENTER, glyph, theme::icons(15.0), ink);
    let fold = if open { icon::UP } else { icon::DOWN };
    painter.text(pos2(rect.right() - 16.0, rect.center().y), Align2::CENTER_CENTER, fold, theme::icons(10.0), c.text_faint);

    let x = tile.right() + 12.0;
    let width = rect.right() - 34.0 - x;
    let name = widgets::elided(ui, theirs, theme::strong(13.0), c.text, width);
    let (text, ink) = match here {
        Some(here) => (format!("→  {here}"), c.text_dim),
        None => (format!("→  {none}"), c.danger),
    };
    let line = widgets::elided(ui, &text, theme::text(11.5), ink, width);
    let top = rect.center().y - (name.size().y + line.size().y) / 2.0;
    let below = top + name.size().y;
    ui.painter().galley(pos2(x, top), name, c.text);
    ui.painter().galley(pos2(x, below), line, ink);
    response
}
