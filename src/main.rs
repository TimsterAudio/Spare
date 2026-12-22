//! Spare: keeps a spare copy of one computer's files on another.
//!
//! The same program runs on both. Set `SPARE_HOME` to a folder to try it out
//! with make-believe Documents, Pictures and so on inside it, and nothing
//! installed.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod screens;
mod theme;
mod tray;
mod ui;
mod windows;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use spare_core::config::{data_dir, Config};
use spare_core::engine::Engine;
use spare_core::vault::Places;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How another copy of Spare is asked to do something.
pub const SIGNAL: &str = "signal";

fn main() -> eframe::Result {
    let has = |a: &str| std::env::args().any(|x| x == a);
    if has(windows::ALLOW) {
        std::process::exit(if windows::let_in() { 0 } else { 1 });
    }
    let quiet = has(windows::QUIET);
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);

    // Once set up, Spare runs from its own place. A download opened later is
    // a new version to move in, or just someone looking for the window.
    if !windows::at_home() {
        let c = Config::load(&dir).unwrap_or_default();
        if c.role.is_some() {
            let newer = c
                .installed
                .as_deref()
                .is_none_or(|v| parts(VERSION) > parts(v));
            if newer {
                tell(&dir, "quit");
                let _lock = lock(&dir, Duration::from_secs(15));
                if windows::move_in().is_ok() {
                    let mut c = c;
                    c.installed = Some(VERSION.into());
                    let _ = c.save(&dir);
                }
            }
            if windows::go_home(false).is_ok() {
                return Ok(());
            }
        }
    }

    let patience = if has(windows::TAKE_OVER) { 20 } else { 0 };
    let Some(_lock) = lock(&dir, Duration::from_secs(patience)) else {
        // Already running, by the clock: bring its window forward.
        if !quiet {
            tell(&dir, "show");
        }
        return Ok(());
    };
    let _ = std::fs::remove_file(dir.join(SIGNAL));

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Spare")
        .with_app_id("spare")
        .with_inner_size([820.0, 700.0])
        .with_min_inner_size([640.0, 520.0]);
    if let Ok(i) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/icon.png")) {
        viewport = viewport.with_icon(i);
    }
    let port = std::env::var("SPARE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(spare_core::PORT);
    eframe::run_native(
        "Spare",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let wake = Box::new(move || ctx.request_repaint());
            let engine = Engine::start(dir.clone(), Places::here(), port, wake)?;
            Ok(Box::new(app::App::new(cc, Arc::new(engine), dir, quiet)))
        }),
    )
}

/// "0.10.2" as numbers, to compare.
fn parts(v: &str) -> Vec<u32> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn tell(dir: &Path, what: &str) {
    let _ = std::fs::write(dir.join(SIGNAL), what);
}

/// Held while Spare runs, so there's only ever one.
fn lock(dir: &Path, patience: Duration) -> Option<std::fs::File> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("running"))
        .ok()?;
    let end = Instant::now() + patience;
    loop {
        if f.try_lock().is_ok() {
            return Some(f);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
