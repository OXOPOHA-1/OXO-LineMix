//! The installer of OXO LineMix, in the program's own look.
//!
//! Run as it is, it installs: a welcome, the licence, where and which
//! shortcuts, the virtual cable driver (now or later, said plainly what it
//! does), then the work and the end. Run as `uninstall.exe --uninstall`,
//! which is what Windows' list of programs does, it removes LineMix again.
//! The program and the driver travel appended to this file (`payload`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cat;
mod install;
mod payload;
mod text;

use std::path::PathBuf;
use std::sync::Arc;

use crossbeam::Receiver;
use egui::{Align2, Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, ViewportCommand, pos2, vec2};
use linemix_look::theme::{self, icon};
use linemix_look::widgets::{self, ButtonKind};
use linemix_look::{logo, wordmark};

use install::{Driver, DriverOutcome, Plan, Step};
use payload::Carried;
use text::{Lang, Text};

/// The channel the work reports on.
mod crossbeam {
    pub use std::sync::mpsc::{Receiver, channel};
}

const WIDTH: f32 = 760.0;
const HEIGHT: f32 = 560.0;
const HEADER: f32 = 72.0;
const FOOTER: f32 = 72.0;
const MARGIN: f32 = 32.0;

fn main() {
    load_libraries_from_windows_alone();
    let arguments: Vec<String> = std::env::args().collect();
    // LineMix goes into Program Files, so the installer works as
    // administrator: Windows asks once, here, before any window opens.
    // LINEMIX_SETUP_NO_ELEVATE: open without asking, to look at the pages
    // (installing into Program Files then fails, as it should).
    if !elevated() && std::env::var_os("LINEMIX_SETUP_NO_ELEVATE").is_none() {
        relaunch_elevated(&arguments[1..]);
        return;
    }
    let removing = arguments.iter().any(|argument| argument == "--uninstall");
    let exe = std::env::current_exe().unwrap_or_default();
    let carried = if removing { None } else { payload::read(&exe) };

    let icon = egui::IconData { rgba: logo::render_tinted(64, logo::DEFAULT_TINT), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(if removing { "OXO LineMix" } else { "OXO LineMix Setup" })
            .with_inner_size([WIDTH, HEIGHT])
            .with_resizable(false)
            .with_decorations(false)
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    let _ = eframe::run_native(
        "OXO LineMix Setup",
        options,
        Box::new(move |cc| Ok(Box::new(Setup::new(cc, exe, carried, removing)))),
    );
}

#[derive(Clone, PartialEq)]
enum Page {
    Welcome,
    Licence,
    Options,
    Driver,
    Working,
    Done,
    Failed(String),
    /// The installer carries no program.
    Broken,
    // Removing.
    Confirm,
    Removed,
}

/// What the work reports.
enum Report {
    Step(Step),
    Finished(Result<DriverOutcome, String>),
    Removed,
}

struct Setup {
    lang: Lang,
    removing: bool,
    page: Page,
    /// What the installer carries, and the installer without it.
    carried: Option<(Vec<Carried>, Vec<u8>)>,
    /// Where LineMix already is, if it is.
    existing: Option<PathBuf>,
    accepted: bool,
    folder: String,
    desktop: bool,
    start_menu: bool,
    driver_present: bool,
    driver_now: bool,
    restore_point: bool,
    remove_settings: bool,
    launch: bool,
    work: Option<Receiver<Report>>,
    steps_done: Vec<Step>,
    step_now: Option<Step>,
    outcome: Option<DriverOutcome>,
    folder_pick: Option<Receiver<Option<PathBuf>>>,
    wordmark: [egui::TextureHandle; 2],
}

impl Setup {
    fn new(cc: &eframe::CreationContext<'_>, exe: PathBuf, carried: Option<(Vec<Carried>, Vec<u8>)>, removing: bool) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, theme::Theme::Graphite, theme::DEFAULT_ACCENT);
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = cc.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            round_corners(win32.hwnd.get());
        }
        let layer = |name: &str, bits: &[u8]| {
            let image = egui::ColorImage::from_rgba_unmultiplied([wordmark::WIDTH, wordmark::HEIGHT], &wordmark::rgba(bits));
            cc.egui_ctx.load_texture(name, image, egui::TextureOptions::NEAREST)
        };
        let existing = install::installed_folder();
        let folder = if removing {
            exe.parent().map(PathBuf::from).or_else(|| existing.clone()).unwrap_or_default()
        } else {
            existing.clone().unwrap_or_else(install::default_folder)
        };
        let broken = !removing && carried.as_ref().is_none_or(|(files, _)| !files.iter().any(|file| file.name == install::PROGRAM));
        // LINEMIX_SETUP_SHOW_DRIVER_CHOICE: show the driver's choice even where
        // it is installed, to look at that page.
        let driver_present = install::driver_installed() && std::env::var_os("LINEMIX_SETUP_SHOW_DRIVER_CHOICE").is_none();
        Self {
            lang: Lang::of_windows(),
            removing,
            page: if removing {
                Page::Confirm
            } else if broken {
                Page::Broken
            } else {
                Page::Welcome
            },
            carried,
            existing,
            accepted: false,
            folder: folder.display().to_string(),
            desktop: true,
            start_menu: true,
            driver_present,
            driver_now: !driver_present,
            restore_point: false,
            remove_settings: false,
            launch: true,
            work: None,
            steps_done: Vec::new(),
            step_now: None,
            outcome: None,
            folder_pick: None,
            wordmark: [layer("wordmark-white", &wordmark::WHITE), layer("wordmark-colour", &wordmark::COLOUR)],
        }
    }

    fn text(&self) -> &'static Text {
        self.lang.text()
    }

    fn carried(&self, name: &str) -> Option<&[u8]> {
        self.carried.as_ref()?.0.iter().find(|file| file.name == name).map(|file| file.bytes.as_slice())
    }

    /// Start installing on a thread of its own. A LineMix that runs is
    /// asked to leave there too: that waits for it, seconds at the longest,
    /// and asked from here the window stood still for as long.
    fn start_install(&mut self, ctx: &egui::Context) {
        let running = self.text().running.to_owned();
        let broken = self.text().broken.to_owned();
        let plan = Plan {
            folder: PathBuf::from(self.folder.trim()),
            desktop: self.desktop,
            start_menu: self.start_menu,
            driver: if self.driver_present {
                Driver::Present
            } else if self.driver_now {
                Driver::Now { restore_point: self.restore_point }
            } else {
                Driver::Later
            },
        };
        let program = self.carried(install::PROGRAM).unwrap_or_default().to_vec();
        let driver = self.carried(install::DRIVER).map(<[u8]>::to_vec);
        let licence = self.carried(install::DRIVER_LICENCE).map(<[u8]>::to_vec).unwrap_or_default();
        // The installer without what it carries, as it was read at the start.
        let uninstaller = self.carried.as_ref().map(|(_, bare)| bare.clone());
        let (sender, receiver) = crossbeam::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = match uninstaller {
                None => Err(broken),
                Some(_) if install::linemix_running() && !install::ask_linemix_to_leave() => Err(running),
                Some(uninstaller) => {
                    let progress = |step| {
                        let _ = sender.send(Report::Step(step));
                        ctx.request_repaint();
                    };
                    let driver = driver.as_deref().map(|installer| (installer, licence.as_slice()));
                    install::install(&plan, &program, &uninstaller, driver, &progress)
                }
            };
            let _ = sender.send(Report::Finished(result));
            ctx.request_repaint();
        });
        self.work = Some(receiver);
        self.steps_done.clear();
        self.step_now = None;
        self.page = Page::Working;
    }

    fn start_remove(&mut self, ctx: &egui::Context) {
        let running = self.text().running.to_owned();
        let folder = PathBuf::from(&self.folder);
        let settings = self.remove_settings;
        let (sender, receiver) = crossbeam::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let report = if install::linemix_running() && !install::ask_linemix_to_leave() {
                Report::Finished(Err(running))
            } else {
                install::uninstall(&folder, settings);
                Report::Removed
            };
            let _ = sender.send(report);
            ctx.request_repaint();
        });
        self.work = Some(receiver);
        self.page = Page::Working;
    }

    fn poll(&mut self) {
        let Some(work) = &self.work else { return };
        while let Ok(report) = work.try_recv() {
            match report {
                Report::Step(step) => {
                    if let Some(before) = self.step_now.replace(step) {
                        self.steps_done.push(before);
                    }
                }
                Report::Finished(Ok(outcome)) => {
                    if let Some(last) = self.step_now.take() {
                        self.steps_done.push(last);
                    }
                    self.outcome = Some(outcome);
                    self.page = Page::Done;
                }
                Report::Finished(Err(reason)) => self.page = Page::Failed(reason),
                Report::Removed => self.page = Page::Removed,
            }
        }
        if !matches!(self.page, Page::Working) {
            self.work = None;
        }
        if let Some(pick) = &self.folder_pick
            && let Ok(answer) = pick.try_recv()
        {
            if let Some(folder) = answer {
                // A folder of its own inside the one picked, unless it is one already.
                let ends_well = folder.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("OXO LineMix"));
                let folder = if ends_well { folder } else { folder.join("OXO LineMix") };
                self.folder = folder.display().to_string();
            }
            self.folder_pick = None;
        }
    }
}

impl eframe::App for Setup {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Removed: the uninstaller and its folder go once this window is gone.
        if matches!(self.page, Page::Removed) {
            install::remove_leftovers(&PathBuf::from(&self.folder));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.poll();
        let ctx = ui.ctx().clone();
        let full = ui.max_rect();
        let c = theme::col();
        ui.painter().rect_filled(full, CornerRadius::ZERO, c.background);
        ui.painter().rect_stroke(full, CornerRadius::ZERO, Stroke::new(1.0, c.border), StrokeKind::Inside);
        let header = Rect::from_min_size(full.min, vec2(full.width(), HEADER));
        let footer = Rect::from_min_max(pos2(full.left(), full.bottom() - FOOTER), full.max);
        let body = Rect::from_min_max(pos2(full.left() + MARGIN, header.bottom() + 12.0), pos2(full.right() - MARGIN, footer.top() - 4.0));
        self.header(ui, header);
        ui.painter().hline(footer.x_range(), footer.top(), Stroke::new(1.0, c.border));
        let t = self.text();
        let mut next = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            next = self.body(ui);
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(footer.shrink2(vec2(MARGIN - 8.0, 18.0))), |ui| {
            self.footer(ui, t, &mut next);
        });
        if let Some(action) = next {
            self.act(action, &ctx);
        }
        if matches!(self.page, Page::Working) {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
    }
}

/// What a button asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Forward,
    Backward,
    Quit,
    Install,
    Remove,
    Retry,
    Finish,
    PickFolder,
}

impl Setup {
    fn act(&mut self, action: Action, ctx: &egui::Context) {
        // The new page is laid out at once, so that a button now under a
        // pointer that has not moved (Next, Next, Next) answers the next click.
        ctx.request_repaint();
        match action {
            Action::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
            Action::Forward => {
                self.page = match self.page {
                    Page::Welcome => Page::Licence,
                    Page::Licence => Page::Options,
                    Page::Options => Page::Driver,
                    ref other => other.clone(),
                }
            }
            Action::Backward => {
                self.page = match self.page {
                    Page::Licence => Page::Welcome,
                    Page::Options => Page::Licence,
                    Page::Driver => Page::Options,
                    ref other => other.clone(),
                }
            }
            Action::Install => self.start_install(ctx),
            Action::Remove => self.start_remove(ctx),
            Action::Retry => {
                self.page = if self.removing { Page::Confirm } else { Page::Driver };
            }
            Action::Finish => {
                if self.launch && matches!(self.page, Page::Done) {
                    // Through Explorer, so that LineMix runs as the user and not
                    // with the installer's administrator rights.
                    let exe = PathBuf::from(self.folder.trim()).join(install::PROGRAM);
                    let explorer = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("explorer.exe");
                    let _ = std::process::Command::new(explorer).arg(&exe).spawn();
                }
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Action::PickFolder => {
                if self.folder_pick.is_none() {
                    self.folder_pick = Some(pick_folder());
                }
            }
        }
    }

    /// The logo, the steps, the language and the cross; the bar moves the window.
    fn header(&mut self, ui: &mut Ui, rect: Rect) {
        let c = theme::col();
        ui.painter().rect_filled(rect, CornerRadius::ZERO, c.header);
        ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));
        let drag = ui.interact(rect, ui.scope_id().with("drag"), Sense::click_and_drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        // The logo, as the program draws it.
        let size = vec2(wordmark::WIDTH as f32, wordmark::HEIGHT as f32);
        let mark = Rect::from_min_size(pos2(rect.left() + 22.0, rect.center().y - size.y / 2.0), size);
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(self.wordmark[1].id(), mark, whole, c.accent);
        ui.painter().image(self.wordmark[0].id(), mark, whole, c.text);

        // The cross.
        let cross = Rect::from_min_size(pos2(rect.right() - 52.0, rect.top() + 14.0), vec2(40.0, 32.0));
        let response = ui.interact(cross, ui.scope_id().with("cross"), Sense::click());
        let (fill, ink) = if response.hovered() { (c.danger, Color32::WHITE) } else { (Color32::TRANSPARENT, c.text_dim) };
        ui.painter().rect_filled(cross, CornerRadius::same(8), fill);
        ui.painter().text(cross.center(), Align2::CENTER_CENTER, icon::WINDOW_CLOSE, theme::icons(10.5), ink);
        let busy = matches!(self.page, Page::Working);
        if response.clicked() && !busy {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }

        // The language.
        let languages = [(Lang::En, "EN"), (Lang::Ru, "RU"), (Lang::Uk, "UKR")];
        let mut x = cross.left() - 12.0;
        for (lang, label) in languages.iter().rev() {
            let galley = ui.painter().layout_no_wrap(label.to_string(), theme::strong(11.5), c.text);
            let chip = Rect::from_min_size(pos2(x - galley.size().x - 16.0, rect.center().y - 12.0), vec2(galley.size().x + 16.0, 24.0));
            x = chip.left() - 4.0;
            let response = ui.interact(chip, ui.scope_id().with(("lang", *label)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            let chosen = self.lang == *lang;
            let fill = if chosen { c.raised_hover } else if response.hovered() { c.raised } else { Color32::TRANSPARENT };
            ui.painter().rect_filled(chip, CornerRadius::same(6), fill);
            ui.painter().text(chip.center(), Align2::CENTER_CENTER, *label, theme::strong(11.5), if chosen { c.text } else { c.text_faint });
            if response.clicked() {
                self.lang = *lang;
                ui.ctx().send_viewport_cmd(ViewportCommand::Title(self.text().title.to_owned()));
            }
        }

        // Where the installation is: four steps after the welcome.
        if !self.removing {
            let t = self.text();
            let steps = [t.step_licence, t.step_options, t.step_driver, t.step_install];
            let at = match self.page {
                Page::Licence => 0,
                Page::Options => 1,
                Page::Driver => 2,
                Page::Working | Page::Done | Page::Failed(_) => 3,
                _ => usize::MAX,
            };
            let mut x = mark.right() + 36.0;
            for (index, name) in steps.iter().enumerate() {
                let done = at != usize::MAX && index < at;
                let current = index == at;
                let dot = pos2(x + 9.0, rect.center().y);
                let (fill, ink) = if current {
                    (c.control, c.text)
                } else if done {
                    (widgets::lerp_color(c.control, c.header, 0.45), c.text_dim)
                } else {
                    (c.raised, c.text_faint)
                };
                ui.painter().circle_filled(dot, 9.0, fill);
                let mark_ink = if current { theme::on_control() } else { c.text_dim };
                if done {
                    ui.painter().text(dot, Align2::CENTER_CENTER, icon::CHECK, theme::icons(9.0), theme::on_control());
                } else {
                    ui.painter().text(dot, Align2::CENTER_CENTER, (index + 1).to_string(), theme::strong(10.5), mark_ink);
                }
                let label = ui.painter().layout_no_wrap(name.to_string(), if current { theme::strong(12.5) } else { theme::text(12.5) }, ink);
                ui.painter().galley(pos2(dot.x + 15.0, dot.y - label.size().y / 2.0), label.clone(), ink);
                x = dot.x + 15.0 + label.size().x + 18.0;
            }
        }
    }

    /// The page. Returns what a control in it asked for.
    fn body(&mut self, ui: &mut Ui) -> Option<Action> {
        let t = self.text();
        let c = theme::col();
        let mut asked = None;
        match self.page.clone() {
            Page::Welcome => {
                ui.add_space(30.0);
                title(ui, t.welcome);
                ui.add_space(4.0);
                paragraph(ui, t.welcome_body, c.text_dim, 14.0);
                if self.existing.is_some() {
                    ui.add_space(6.0);
                    card(ui, c.control, |ui| paragraph(ui, t.welcome_update, c.text, 13.0));
                }
            }
            Page::Licence => {
                title(ui, t.licence_title);
                paragraph(ui, t.licence_short, c.text_dim, 13.0);
                let height = ui.available_height() - 44.0;
                egui::Frame::new()
                    .fill(c.card)
                    .stroke(Stroke::new(1.0, c.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(height - 24.0).auto_shrink([false, false]).show(ui, |ui| {
                            ui.label(egui::RichText::new(include_str!("../../../LICENSE")).font(egui::FontId::monospace(11.5)).color(c.text_dim));
                        });
                    });
                widgets::check_row(ui, &mut self.accepted, t.licence_accept, "");
            }
            Page::Options => {
                title(ui, t.options_title);
                ui.label(egui::RichText::new(t.folder).font(theme::text(13.0)).color(c.text_dim));
                ui.horizontal(|ui| {
                    let width = ui.available_width() - 130.0;
                    widgets::text_field(ui, ui.scope_id().with("folder"), &mut self.folder, "", Some(icon::FOLDER), width, t.cancel);
                    if widgets::button(ui, t.change, ButtonKind::Normal).clicked() {
                        asked = Some(Action::PickFolder);
                    }
                });
                if !install::usable_folder(&self.folder) {
                    paragraph(ui, t.folder_bad, c.danger, 12.0);
                }
                ui.add_space(10.0);
                widgets::toggle(ui, &mut self.desktop, t.desktop, t.desktop_hint);
                widgets::toggle(ui, &mut self.start_menu, t.start_menu, t.start_menu_hint);
            }
            Page::Driver => {
                title(ui, t.driver_title);
                paragraph(ui, t.driver_body, c.text_dim, 13.0);
                if self.driver_present {
                    ui.add_space(6.0);
                    card(ui, c.control, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(icon::CHECK).font(theme::icons(13.0)).color(c.control));
                            paragraph(ui, t.driver_present, c.text, 13.0);
                        });
                    });
                } else {
                    ui.add_space(2.0);
                    ui.columns(2, |columns| {
                        if choice(&mut columns[0], self.driver_now, t.driver_now, t.driver_now_hint) {
                            self.driver_now = true;
                        }
                        if choice(&mut columns[1], !self.driver_now, t.driver_later, t.driver_later_hint) {
                            self.driver_now = false;
                        }
                    });
                    if self.driver_now {
                        card(ui, c.warning, |ui| {
                            ui.label(egui::RichText::new(t.driver_what).font(theme::strong(13.0)).color(c.text));
                            for line in [t.driver_admin, t.driver_usb, t.driver_restart] {
                                ui.horizontal_top(|ui| {
                                    ui.label(egui::RichText::new("•").font(theme::text(13.0)).color(c.warning));
                                    paragraph(ui, line, c.text_dim, 12.5);
                                });
                            }
                        });
                        widgets::check_row(ui, &mut self.restore_point, t.driver_restore, "");
                        paragraph(ui, t.driver_restore_hint, c.text_faint, 11.5);
                    }
                }
            }
            Page::Working => {
                title(ui, if self.removing { t.removing } else { t.installing });
                ui.add_space(6.0);
                if !self.removing {
                    let mut steps = vec![(Step::Files, t.doing_files), (Step::Shortcuts, t.doing_shortcuts), (Step::Register, t.doing_register)];
                    if self.driver_now && !self.driver_present {
                        steps.push((Step::Driver, t.doing_driver));
                    }
                    let time = ui.input(|i| i.time);
                    for (step, label) in steps {
                        let done = self.steps_done.contains(&step);
                        let now = self.step_now == Some(step);
                        progress_row(ui, label, done, now, time);
                    }
                } else {
                    spinner(ui);
                }
            }
            Page::Done => {
                ui.add_space(24.0);
                title(ui, t.done_title);
                paragraph(ui, t.done_body, c.text_dim, 14.0);
                ui.add_space(6.0);
                match self.outcome {
                    Some(DriverOutcome::Declined) => card(ui, c.warning, |ui| paragraph(ui, t.driver_declined, c.text, 13.0)),
                    Some(DriverOutcome::Failed) => card(ui, c.warning, |ui| paragraph(ui, t.driver_failed, c.text, 13.0)),
                    Some(DriverOutcome::Installed) => card(ui, c.control, |ui| paragraph(ui, t.done_restart, c.text, 13.0)),
                    _ if !self.driver_present => card(ui, c.border, |ui| paragraph(ui, t.done_driver_later, c.text_dim, 13.0)),
                    _ => {}
                }
                ui.add_space(8.0);
                widgets::check_row(ui, &mut self.launch, t.launch, "");
            }
            Page::Failed(reason) => {
                ui.add_space(24.0);
                title(ui, t.failed_title);
                card(ui, c.danger, |ui| paragraph(ui, &reason, c.text, 13.0));
            }
            Page::Broken => {
                ui.add_space(24.0);
                title(ui, t.failed_title);
                card(ui, c.danger, |ui| paragraph(ui, t.broken, c.text, 13.0));
            }
            Page::Confirm => {
                ui.add_space(20.0);
                title(ui, t.remove_title);
                paragraph(ui, t.remove_body, c.text_dim, 14.0);
                ui.add_space(8.0);
                widgets::toggle(ui, &mut self.remove_settings, t.remove_settings, t.remove_settings_hint);
                ui.add_space(4.0);
                card(ui, c.border, |ui| paragraph(ui, t.remove_driver_note, c.text_dim, 12.5));
            }
            Page::Removed => {
                ui.add_space(24.0);
                title(ui, t.removed_title);
                paragraph(ui, t.removed_body, c.text_dim, 14.0);
            }
        }
        asked
    }

    /// The buttons: back at the left, on at the right.
    fn footer(&mut self, ui: &mut Ui, t: &Text, next: &mut Option<Action>) {
        ui.horizontal(|ui| {
            let back = matches!(self.page, Page::Licence | Page::Options | Page::Driver);
            if back && widgets::button(ui, t.back, ButtonKind::Normal).clicked() {
                *next = Some(Action::Backward);
            }
            if !back {
                credit(ui, t);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut primary = |ui: &mut Ui, label: &str, enabled: bool, action: Action| {
                    let response = ui.add_enabled_ui(enabled, |ui| widgets::button(ui, label, ButtonKind::Primary)).inner;
                    if response.clicked() && enabled {
                        *next = Some(action);
                    }
                };
                match self.page {
                    Page::Welcome => primary(ui, t.next, true, Action::Forward),
                    Page::Licence => primary(ui, t.next, self.accepted, Action::Forward),
                    Page::Options => primary(ui, t.next, install::usable_folder(&self.folder), Action::Forward),
                    Page::Driver => primary(ui, t.install, true, Action::Install),
                    Page::Working => {}
                    Page::Done => primary(ui, t.finish, true, Action::Finish),
                    Page::Failed(_) => primary(ui, t.retry, true, Action::Retry),
                    Page::Broken | Page::Removed => primary(ui, t.close, true, Action::Quit),
                    Page::Confirm => {
                        let response = widgets::button(ui, t.remove, ButtonKind::Danger);
                        if response.clicked() {
                            *next = Some(Action::Remove);
                        }
                    }
                }
                let cancel = matches!(self.page, Page::Welcome | Page::Licence | Page::Options | Page::Driver | Page::Confirm | Page::Failed(_));
                if cancel && widgets::button(ui, t.cancel, ButtonKind::Normal).clicked() {
                    *next = Some(Action::Quit);
                }
            });
        });
    }
}

/// The little cat and who made LineMix, where the back button would be.
fn credit(ui: &mut Ui, t: &Text) {
    let c = theme::col();
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
    cat::draw(ui.painter(), rect, widgets::lerp_color(c.background, c.text, 0.5));
    ui.add_space(2.0);
    ui.label(egui::RichText::new(t.made_by).font(theme::text(12.0)).color(c.text_faint));
    ui.label(egui::RichText::new(format!("· {}", env!("CARGO_PKG_VERSION"))).font(theme::text(12.0)).color(widgets::lerp_color(c.background, c.text_faint, 0.6)));
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).font(theme::strong(24.0)).color(theme::col().text));
}

fn paragraph(ui: &mut Ui, text: &str, color: Color32, size: f32) {
    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(size)).color(color)).wrap());
}

/// A rounded panel with a thin edge of `edge`'s colour.
fn card(ui: &mut Ui, edge: Color32, add: impl FnOnce(&mut Ui)) {
    let c = theme::col();
    egui::Frame::new()
        .fill(widgets::lerp_color(c.card, edge, 0.06))
        .stroke(Stroke::new(1.0, widgets::lerp_color(c.border, edge, 0.55)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            add(ui);
        });
}

/// One of two choices, as a card: a round mark, a name, a line under it.
/// Returns true when clicked.
fn choice(ui: &mut Ui, chosen: bool, name: &str, about: &str) -> bool {
    let c = theme::col();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 68.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let fill = if chosen {
        widgets::lerp_color(c.card, c.control, 0.12)
    } else if response.hovered() {
        c.raised
    } else {
        c.card
    };
    let edge = if chosen { c.control } else { c.border };
    ui.painter().rect(rect, CornerRadius::same(12), fill, Stroke::new(if chosen { 1.5 } else { 1.0 }, edge), StrokeKind::Inside);
    let dot = pos2(rect.left() + 24.0, rect.center().y);
    ui.painter().circle_stroke(dot, 9.0, Stroke::new(1.5, if chosen { c.control } else { c.text_faint }));
    if chosen {
        ui.painter().circle_filled(dot, 5.0, c.control);
    }
    let x = rect.left() + 44.0;
    let width = rect.right() - 12.0 - x;
    let top = widgets::elided(ui, name, theme::strong(14.0), c.text, width);
    let under = widgets::elided(ui, about, theme::text(12.0), c.text_dim, width);
    let y = rect.center().y - (top.size().y + under.size().y) / 2.0;
    let below = y + top.size().y;
    ui.painter().galley(pos2(x, y), top, c.text);
    ui.painter().galley(pos2(x, below), under, c.text_dim);
    response.clicked()
}

/// A line of the work: waiting, going on (a turning arc), or done.
fn progress_row(ui: &mut Ui, label: &str, done: bool, now: bool, time: f64) {
    let c = theme::col();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let dot = pos2(rect.left() + 12.0, rect.center().y);
    if done {
        ui.painter().circle_filled(dot, 10.0, c.control);
        ui.painter().text(dot, Align2::CENTER_CENTER, icon::CHECK, theme::icons(10.0), theme::on_control());
    } else if now {
        arc(ui, dot, 9.0, time, c.control);
    } else {
        ui.painter().circle_stroke(dot, 9.0, Stroke::new(1.5, c.raised_hover));
    }
    let ink = if done || now { c.text } else { c.text_faint };
    ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, label, theme::text(14.0), ink);
}

fn spinner(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
    let time = ui.input(|i| i.time);
    arc(ui, rect.center(), 14.0, time, theme::col().control);
}

/// A quarter of a circle, turning.
fn arc(ui: &Ui, centre: Pos2, radius: f32, time: f64, color: Color32) {
    let start = (time * 4.0) as f32;
    let points: Vec<Pos2> = (0..=24)
        .map(|step| {
            let angle = start + step as f32 / 24.0 * std::f32::consts::PI * 1.4;
            centre + vec2(angle.cos(), angle.sin()) * radius
        })
        .collect();
    ui.painter().add(egui::Shape::line(points, Stroke::new(2.5, color)));
}

/// Ask for a folder, on a thread of its own.
fn pick_folder() -> Receiver<Option<PathBuf>> {
    let (sender, receiver) = crossbeam::channel();
    std::thread::spawn(move || {
        let _ = sender.send(unsafe { folder_dialog() });
    });
    receiver
}

unsafe fn folder_dialog() -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(String::from_utf16_lossy(raw.as_wide()));
        CoTaskMemFree(Some(raw.as_ptr() as *const _));
        Some(path)
    }
}

/// The installer works as administrator, and lies where it was downloaded
/// to (an update, in the folder for temporary files), which others may be
/// able to write to: a library lying beside it must not be taken for one
/// of Windows'. Libraries asked for by name from here on are looked for in
/// System32 alone; those the installer is linked to are seen to when it is
/// built (`build.rs`).
fn load_libraries_from_windows_alone() {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        // The window's library lets this variable name another file to be
        // loaded as OpenGL; nobody has a reason to tell the installer so.
        std::env::remove_var("GLUTIN_WGL_OPENGL_DLL");
    }
}

/// Whether this process has administrator rights.
fn elevated() -> bool {
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

/// Start this installer again with administrator rights (Windows asks) and
/// the same arguments. If the user says no, nothing more happens.
fn relaunch_elevated(arguments: &[String]) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    let Ok(exe) = std::env::current_exe() else { return };
    let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let exe = wide(&exe.display().to_string());
    let parameters = arguments.iter().map(|argument| format!("\"{}\"", argument.replace('"', ""))).collect::<Vec<_>>().join(" ");
    let parameters = wide(&parameters);
    unsafe {
        ShellExecuteW(None, w!("runas"), PCWSTR(exe.as_ptr()), PCWSTR(parameters.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn round_corners(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    let preference = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_WINDOW_CORNER_PREFERENCE, &preference as *const _ as *const _, size_of_val(&preference) as u32);
    }
}

/// The test program is built as the installer is (`build.rs`), so what
/// Windows mapped of it says how the installer was linked.
#[cfg(all(test, target_env = "msvc"))]
mod built {
    use windows::Win32::System::LibraryLoader::{FindResourceW, GetModuleHandleW};
    use windows::Win32::UI::WindowsAndMessaging::RT_MANIFEST;
    use windows::core::PCWSTR;

    #[test]
    fn the_libraries_it_is_linked_to_are_looked_for_in_system32_alone() {
        unsafe {
            let image = GetModuleHandleW(None).unwrap().0 as *const u8;
            let number = |at: *const u8| (at as *const u32).read_unaligned() as usize;
            // The header of a 64-bit program: its optional part starts 24
            // bytes in, the table of directories 112 further, and the
            // tenth of them is the load configuration, where the flags
            // for the libraries it depends on are a u16 at 78.
            let header = image.add(number(image.add(0x3C)));
            let load_configuration = number(header.add(24 + 112 + 10 * 8));
            assert_ne!(load_configuration, 0, "no load configuration at all");
            let flags = (image.add(load_configuration + 78) as *const u16).read_unaligned();
            assert_eq!(flags, 0x800, "LOAD_LIBRARY_SEARCH_SYSTEM32");
        }
    }

    #[test]
    fn a_manifest_inside_it_keeps_windows_from_reading_one_beside_it() {
        let manifest = unsafe { FindResourceW(None, PCWSTR(1 as _), RT_MANIFEST) };
        assert!(!manifest.is_invalid());
    }
}
