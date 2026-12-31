//! The window: which screen to show, and living by the clock.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, TextureHandle, ViewportCommand};
use spare_core::config::Role;
use spare_core::drive;
use spare_core::engine::{Engine, Health, Snapshot, Standing};
use spare_core::now_ms;
use spare_core::sender::Folder;

use crate::screens::{picture, Picture};
use crate::tray::{self, Click, Tray};
use crate::{theme, windows};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Folders,
    Settings,
    Drive,
}

/// Sizes of folders, counted in the background: files and bytes.
pub type Sizes = Arc<Mutex<HashMap<PathBuf, Option<(u64, u64)>>>>;

/// Something that needs a second click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sure {
    Pair,
    Leave,
    /// Bringing back a suspicious number of files.
    Bring,
    /// Not putting an old computer's files on this one.
    Afresh,
    /// Not copying to the USB drive any more.
    Drive,
}

pub struct App {
    pub engine: Arc<Engine>,
    pub page: Page,
    /// The code being typed, and where the laptop is if typed by hand.
    pub code: String,
    pub address: String,
    pub by_hand: bool,
    pub code_tried: bool,
    /// The folders being chosen.
    pub chosen: Option<Vec<(Folder, bool)>>,
    pub chosen_note: Option<String>,
    pub sizes: Sizes,
    /// The USB drives plugged in, looked for while they're on show.
    pub drives: Arc<Mutex<Option<Vec<drive::Found>>>>,
    pub looked: Option<Instant>,
    pub drive_note: Option<String>,
    pub sure: Option<Sure>,
    pub asking: Option<Receiver<Result<(), String>>>,
    pub asked: Option<String>,
    pub problem: Option<String>,
    pub pictures: [TextureHandle; 3],
    marks: HashMap<Health, TextureHandle>,
    tray: Option<Tray>,
    tray_role: Option<Role>,
    clicks: Arc<Mutex<Vec<Click>>>,
    signals: Arc<Mutex<Option<String>>>,
    hide_first: bool,
    leaving: bool,
    /// When the window last came up by itself about trouble.
    raised: Option<Instant>,
    /// Which files are on offer is being shown.
    pub show_offer: bool,
    /// How many files were on offer when the window last came up about it.
    offered: usize,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext,
        engine: Arc<Engine>,
        dir: PathBuf,
        quiet: bool,
    ) -> App {
        let ctx = &cc.egui_ctx;
        theme::install(ctx);
        // Always the light chart paper: the easiest to read.
        ctx.set_theme(egui::ThemePreference::Light);
        let clicks = Arc::new(Mutex::new(Vec::new()));
        let signals = Arc::new(Mutex::new(None));
        // Another copy of Spare leaves word in a file.
        let (c, s) = (ctx.clone(), signals.clone());
        std::thread::spawn(move || {
            let f = dir.join(crate::SIGNAL);
            loop {
                std::thread::sleep(Duration::from_millis(400));
                if let Ok(what) = std::fs::read_to_string(&f) {
                    if !what.is_empty() && std::fs::remove_file(&f).is_ok() {
                        *s.lock().unwrap() = Some(what);
                        c.request_repaint();
                    }
                }
            }
        });
        let load = |name: &str, px: Vec<u8>, w: usize| {
            ctx.load_texture(
                name,
                egui::ColorImage::from_rgba_unmultiplied([w, w], &px),
                egui::TextureOptions::LINEAR,
            )
        };
        App {
            pictures: [
                load("desktop", picture(Picture::Desktop), 144),
                load("laptop", picture(Picture::Laptop), 144),
                load("usb", picture(Picture::Drive), 144),
            ],
            marks: [Health::Good, Health::Busy, Health::Notice, Health::Bad]
                .into_iter()
                .map(|h| (h, load("mark", tray::icon(h, 192), 192)))
                .collect(),
            engine,
            page: Page::Home,
            code: String::new(),
            address: String::new(),
            by_hand: false,
            code_tried: false,
            chosen: None,
            chosen_note: None,
            sizes: Default::default(),
            drives: Default::default(),
            looked: None,
            drive_note: None,
            sure: None,
            asking: None,
            asked: None,
            problem: None,
            tray: None,
            tray_role: None,
            clicks,
            signals,
            hide_first: quiet,
            leaving: false,
            raised: None,
            show_offer: false,
            offered: 0,
        }
    }

    pub fn mark(&self, h: Health) -> &TextureHandle {
        &self.marks[&h]
    }

    /// Sets this computer's part, and moves in. On Windows the copy at home
    /// then takes over from this one.
    pub fn choose(&mut self, ctx: &egui::Context, role: Role) {
        if windows::home().is_none() {
            self.engine.choose(role);
            return;
        }
        self.engine.choose_only(role);
        let moved = windows::move_in().map(|_| self.engine.note_installed(crate::VERSION));
        if windows::at_home() {
            self.engine.choose(role);
        } else {
            match moved.and_then(|_| windows::go_home(false)) {
                Ok(()) => self.leave(ctx),
                Err(e) => {
                    // It still works from where it is, until it's closed.
                    self.problem = Some(format!("Spare couldn't settle in on this computer: {e}"));
                    self.engine.choose(role);
                }
            }
        }
    }

    pub fn leave(&mut self, ctx: &egui::Context) {
        self.leaving = true;
        self.engine.stop();
        ctx.send_viewport_cmd(ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn show(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn tend_tray(&mut self, ctx: &egui::Context, s: &Snapshot, now: &Standing) {
        if s.config.role.is_some() && self.tray_role != s.config.role {
            self.tray_role = s.config.role;
            self.tray = None;
            let (c, clicks) = (ctx.clone(), self.clicks.clone());
            self.tray = Tray::start(s.config.role == Some(Role::Main), move |k| {
                clicks.lock().unwrap().push(k);
                c.request_repaint();
            });
        }
        if let Some(t) = &mut self.tray {
            t.show(
                now.health,
                &format!("Spare: {}\n{}", now.headline, now.detail),
            );
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let s = self.engine.snapshot();
        let now = s.standing(now_ms());
        self.tend_tray(ctx, &s, &now);

        let clicks = std::mem::take(&mut *self.clicks.lock().unwrap());
        for k in clicks {
            match k {
                Click::Open => self.show(ctx),
                Click::BackUp => self.engine.back_up_now(),
                Click::Quit => self.leave(ctx),
            }
        }
        let signal = self.signals.lock().unwrap().take();
        match signal.as_deref() {
            Some("show") => self.show(ctx),
            Some("quit") => self.leave(ctx),
            _ => {}
        }

        if std::mem::take(&mut self.hide_first) && self.tray.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        // Closing the window leaves Spare working by the clock.
        if ctx.input(|i| i.viewport().close_requested()) && !self.leaving && self.tray.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.page = Page::Home;
        }
        // Trouble brings the window up, once a day at most.
        if now.health != Health::Bad {
            self.raised = None;
        } else if self
            .raised
            .is_none_or(|t| t.elapsed() > Duration::from_secs(24 * 3600))
        {
            self.raised = Some(Instant::now());
            self.show(ctx);
        }
        // Work waiting on the laptop is asked about as soon as it's found.
        let n = s.config.report.offer.len();
        if n > self.offered && s.progress.is_none() {
            self.show(ctx);
        }
        if s.progress.is_none() {
            self.offered = n;
        }
        // "10 minutes ago" moves on by itself.
        ctx.request_repaint_after(Duration::from_secs(20));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let s = self.engine.snapshot();
        self.draw(ui, &s);
    }
}
