//! The screens. Each asks for one thing at a time.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, Align, Color32, CornerRadius, Layout, Sense, Ui};
use spare_core::bring::{Item, Kind, SHELF};
use spare_core::config::Role;
use spare_core::engine::{ago, count, files, size, Health, Snapshot};
use spare_core::now_ms;
use spare_core::proto::Place;
use spare_core::sender::{Folder, Progress};
use spare_core::vault::{plain, Places, KEPT};
use spare_core::{drive, find, scan, KEEP_DAYS};

use crate::app::{App, Page, Sure};
use crate::theme;
use crate::ui::{bar, button, choice, heading, link, muted, pal, para, sheet, text, tick_row};
use crate::windows;

impl App {
    pub fn draw(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.paper))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let w = ui.available_width().min(760.0);
                        let side = ((ui.available_width() - w) / 2.0).max(0.0) + 32.0;
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(side as i8, 24))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 10.0;
                                self.screen(ui, s);
                            });
                    });
            });
    }

    fn screen(&mut self, ui: &mut Ui, s: &Snapshot) {
        let ready = match s.config.role {
            None => return self.welcome(ui),
            Some(Role::Main) => s.config.peer.is_some() && !s.config.folders.is_empty(),
            Some(Role::Laptop) => s.config.peer.is_some(),
        };
        self.title(ui, ready);
        if let Some(e) = self.problem.clone() {
            notice(ui, &e);
        }
        if self.page == Page::Settings {
            return self.settings(ui, s);
        }
        if self.page == Page::Drive {
            return self.drive(ui, s);
        }
        match s.config.role {
            Some(Role::Main) if s.config.peer.is_none() => self.pair(ui, s),
            Some(Role::Main) if s.config.folders.is_empty() && !s.config.holding.is_empty() => {
                self.put_back(ui, s)
            }
            Some(Role::Main) if s.config.folders.is_empty() || self.page == Page::Folders => {
                self.folders(ui, s)
            }
            Some(Role::Main) => self.main_home(ui, s),
            _ if !s.config.may_listen() => self.permission(ui),
            _ if s.config.peer.is_none() => self.show_code(ui, s),
            _ => self.laptop_home(ui, s),
        }
    }

    fn title(&mut self, ui: &mut Ui, ready: bool) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            tyre(ui, 30.0, p.trace);
            text(ui, "Spare", theme::display(28.0), p.ink);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.page != Page::Home {
                    if button(ui, "Back", false, true) {
                        self.page = if self.page == Page::Drive {
                            Page::Settings
                        } else {
                            Page::Home
                        };
                        self.sure = None;
                        self.chosen = None;
                    }
                } else if ready && button(ui, "Settings", false, true) {
                    self.page = Page::Settings;
                }
            });
        });
        ui.add_space(14.0);
    }

    // ------------------------------------------------------------ setting up

    fn welcome(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            tyre(ui, 44.0, p.trace);
            text(ui, "Spare", theme::display(44.0), p.ink);
        });
        para(
            ui,
            "Spare keeps a second copy of your files on another computer, like a spare tyre: there if you ever need it.",
        );
        ui.add_space(16.0);
        text(ui, "Which computer is this?", theme::display(30.0), p.ink);
        let pics = self.pictures.clone();
        let ctx = ui.ctx().clone();
        if choice(
            ui,
            &pics[0],
            "This is my main computer",
            "The one I use every day. Its files will be copied.",
            128.0,
        ) {
            self.choose(&ctx, Role::Main);
        }
        if choice(
            ui,
            &pics[1],
            "This is the backup laptop",
            "It will hold the spare copy.",
            128.0,
        ) {
            self.choose(&ctx, Role::Laptop);
        }
        ui.add_space(8.0);
        muted(
            ui,
            "Start with the laptop: it gives you a code to type on the main computer.",
        );
    }

    fn permission(&mut self, ui: &mut Ui) {
        heading(ui, "One permission first");
        para(
            ui,
            "So that your main computer can reach this laptop, Windows needs to let Spare through its firewall. Press the button, then choose Yes when Windows asks.",
        );
        muted(
            ui,
            "This is for your own home network only, not the internet.",
        );
        ui.add_space(10.0);
        if let Some(r) = &self.asking {
            if let Ok(r) = r.try_recv() {
                self.asking = None;
                match r {
                    Ok(()) => self.engine.let_in(),
                    Err(e) => self.asked = Some(e),
                }
            }
        }
        if button(ui, "Allow", true, self.asking.is_none()) {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(windows::ask_to_be_let_in());
                ctx.request_repaint();
            });
            self.asking = Some(rx);
        }
        if let Some(e) = self.asked.clone() {
            notice(ui, &e);
            if link(ui, "Carry on without it") {
                self.engine.let_in();
            }
        }
    }

    fn show_code(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        heading(ui, "Type this code on your main computer");
        ui.add_space(6.0);
        sheet(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                match &s.code {
                    Some(c) => {
                        text(
                            ui,
                            format!("{} {}", &c[..3], &c[3..]),
                            theme::display(96.0),
                            p.trace,
                        );
                    }
                    None => muted(ui, "Getting ready…"),
                }
                ui.add_space(10.0);
            });
        });
        ui.add_space(6.0);
        para(
            ui,
            "On the main computer, open Spare and choose \"This is my main computer\". It will find this laptop and ask for the code.",
        );
        if let Some(t) = &s.trouble {
            notice(ui, t);
        }
        let a: Vec<String> = find::own_addresses()
            .iter()
            .map(|a| a.to_string())
            .collect();
        muted(
            ui,
            if a.is_empty() {
                "This laptop isn't connected to a network. Connect it to the same Wi-Fi as the main computer.".into()
            } else {
                format!(
                    "If it can't find the laptop, its address is {}.",
                    a.join(" or ")
                )
            },
        );
    }

    fn pair(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        heading(ui, "Find the laptop");
        let ready: Vec<_> = s.found.iter().filter(|f| f.pairing).collect();
        let to = if self.by_hand {
            (!self.address.trim().is_empty()).then(|| {
                (
                    self.address.trim().to_string(),
                    self.address.trim().to_string(),
                )
            })
        } else {
            ready.first().map(|f| (f.addr.to_string(), f.name.clone()))
        };
        let busy = matches!(s.pairing, Some(Ok(())));
        if self.by_hand {
            para(ui, "Type the address shown on the laptop, under its code.");
            ui.add(
                egui::TextEdit::singleline(&mut self.address)
                    .font(theme::display_medium(26.0))
                    .margin(vec2(12.0, 8.0))
                    .desired_width(260.0),
            );
        } else if to.is_none() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(24.0).color(p.trace));
                para(ui, "Looking for it on your network…");
            });
            sheet(ui, |ui| {
                para(ui, "On the laptop:");
                para(
                    ui,
                    "1.  Connect to the same Wi-Fi or network as this computer.",
                );
                para(ui, "2.  Open Spare.");
                para(ui, "3.  Choose \"This is the backup laptop\".");
            });
        }
        if let Some((addr, name)) = to {
            if !self.by_hand {
                ui.horizontal(|ui| {
                    tyre(ui, 24.0, p.ok);
                    text(ui, format!("Found {name}"), theme::semi(20.0), p.ink);
                });
            }
            ui.add_space(6.0);
            para(ui, "Type the code it's showing:");
            let r = ui.add_enabled(
                !busy,
                egui::TextEdit::singleline(&mut self.code)
                    .font(theme::display(56.0))
                    .text_color(p.trace)
                    .margin(vec2(18.0, 8.0))
                    .char_limit(7)
                    .desired_width(230.0),
            );
            if self.code.is_empty() && ui.memory(|m| m.focused().is_none()) {
                r.request_focus();
            }
            let digits: String = self.code.chars().filter(char::is_ascii_digit).collect();
            if r.changed() {
                self.code_tried = false;
            }
            // The sixth digit is enough; no button to look for.
            if digits.len() == 6 && !busy && !self.code_tried {
                self.code_tried = true;
                self.engine.pair(addr, digits);
            }
            if busy {
                muted(ui, "Connecting…");
            }
        }
        if let Some(Err(e)) = &s.pairing {
            if self.code_tried {
                self.code.clear();
                self.code_tried = false;
            }
            notice(ui, e);
        }
        ui.add_space(10.0);
        let label = if self.by_hand {
            "Look for it instead"
        } else if s.found.iter().any(|f| f.pairing) {
            "Type its address instead"
        } else {
            "It isn't finding the laptop"
        };
        if link(ui, label) {
            self.by_hand = !self.by_hand;
        }
    }

    fn folders(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        let first = s.config.folders.is_empty();
        if self.chosen.is_none() {
            self.chosen = Some(offered(self.engine.places(), &s.config.folders));
            self.chosen_note = None;
        }
        let mut chosen = self.chosen.take().unwrap_or_default();
        heading(ui, "What should be kept safe?");
        para(
            ui,
            "Tick the folders to copy. Everything inside them comes too.",
        );
        sheet(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (f, on) in &mut chosen {
                let sz = self.size_of(ui.ctx(), &f.path);
                let right = match sz {
                    Some((n, b)) if n > 0 => size(b),
                    Some(_) => "empty".into(),
                    None => "counting…".into(),
                };
                if tick_row(
                    ui,
                    *on,
                    &f.place.label(),
                    &f.path.display().to_string(),
                    &right,
                ) {
                    *on = !*on;
                }
            }
        });
        let label = if first { "Start backing up" } else { "Save" };
        let any = chosen.iter().any(|c| c.1);
        let (mut add, mut go) = (false, false);
        ui.horizontal(|ui| {
            add = button(ui, "Add another folder…", false, true);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                go = button(ui, label, true, any);
            });
        });
        if add {
            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                self.chosen_note = None;
                match place_for(self.engine.places(), &d, &chosen) {
                    Ok(f) => chosen.push((f, true)),
                    Err(Some(i)) => chosen[i].1 = true,
                    Err(None) => {
                        self.chosen_note = Some(refusal(self.engine.places(), &d, &chosen))
                    }
                }
            }
        }
        if let Some(n) = &self.chosen_note {
            notice(ui, n);
        }

        let on: Vec<&Folder> = chosen.iter().filter(|c| c.1).map(|c| &c.0).collect();
        let sizes: Vec<_> = on.iter().map(|f| self.size_of(ui.ctx(), &f.path)).collect();
        let total: u64 = sizes.iter().flatten().map(|s| s.1).sum();
        let counted = sizes.iter().all(Option::is_some);
        if let (true, Some(free)) = (first && counted && !on.is_empty(), s.laptop_free) {
            if total > free {
                notice(
                    ui,
                    &format!(
                        "That's {}, but the laptop has {} free. Untick something, or make room on the laptop.",
                        size(total),
                        size(free)
                    ),
                );
            } else {
                text(
                    ui,
                    format!(
                        "That's {}. The laptop has {} free.",
                        size(total),
                        size(free)
                    ),
                    theme::medium(17.0),
                    p.ok,
                );
            }
        }
        if go {
            let f = on.into_iter().cloned().collect();
            self.engine.set_folders(f);
            self.page = Page::Home;
            return;
        }
        if !first {
            muted(
                ui,
                "Unticking a folder stops copying it. The copy already on the laptop stays.",
            );
        }
        self.chosen = Some(chosen);
    }

    fn size_of(&self, ctx: &egui::Context, dir: &Path) -> Option<(u64, u64)> {
        if let Some(s) = self.sizes.lock().unwrap().get(dir) {
            return *s;
        }
        self.sizes.lock().unwrap().insert(dir.into(), None);
        let (sizes, dir, ctx) = (self.sizes.clone(), dir.to_path_buf(), ctx.clone());
        std::thread::spawn(move || {
            let r = scan::scan(&dir, &[], &mut || {})
                .map(|s| (s.files.len() as u64, s.files.values().map(|f| f.size).sum()))
                .unwrap_or((0, 0));
            sizes.lock().unwrap().insert(dir, Some(r));
            ctx.request_repaint();
        });
        None
    }

    // ------------------------------------------------------------ every day

    fn status(&self, ui: &mut Ui, s: &Snapshot) -> Health {
        let p = pal(ui);
        let now = s.standing(now_ms());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 22.0;
            let mark = self.mark(now.health);
            ui.image((mark.id(), vec2(84.0, 84.0)));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                text(ui, now.headline, theme::display(42.0), p.ink);
                text(ui, now.detail, theme::body(18.0), p.ink2);
            });
        });
        now.health
    }

    fn main_home(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        ui.add_space(6.0);
        self.status(ui, s);
        ui.add_space(10.0);
        if s.upheaval.is_some() {
            para(
                ui,
                "If you moved or tidied a lot of files, that's fine: carry on. If you didn't expect this, leave it paused and ask for help from the family member who suggested Spare. Nothing is copied while it's paused.",
            );
            ui.horizontal(|ui| {
                if button(ui, "Yes, carry on", true, true) {
                    self.engine.approve();
                }
                if button(ui, "Check again", false, true) {
                    self.engine.back_up_now();
                }
            });
        } else if let Some(pr) = &s.progress {
            if let Progress::Copying {
                bytes,
                of_bytes,
                files,
                of_files,
                name,
            }
            | Progress::Bringing {
                bytes,
                of_bytes,
                files,
                of_files,
                name,
            } = pr
            {
                let share = if *of_bytes > 0 {
                    *bytes as f32 / *of_bytes as f32
                } else {
                    *files as f32 / (*of_files).max(1) as f32
                };
                bar(ui, share);
                let n = name.rsplit('/').next().unwrap_or(name);
                ui.add(
                    egui::Label::new(egui::RichText::new(n).font(theme::body(15.0)).color(p.ink2))
                        .truncate(),
                );
            }
            muted(ui, "You can carry on using the computer.");
        } else if s.config.restoring && !s.not_brought.is_empty() {
            ui.horizontal(|ui| {
                if button(ui, "Try again", true, true) {
                    self.engine.back_up_now();
                }
                if button(ui, "Carry on without them", false, true) {
                    self.engine.enough();
                }
            });
        } else if !s.config.report.offer.is_empty() {
            self.offer(ui, s);
        } else if button(ui, "Back up now", true, true) {
            self.engine.back_up_now();
        }
        if !s.not_brought.is_empty() {
            sheet(ui, |ui| {
                text(ui, "Not brought back", theme::display(22.0), p.ink);
                short_list(ui, &s.not_brought);
            });
        }
        if let Some((when, n)) = s.config.brought {
            // For a few days, so he can see where things went.
            if now_ms() - when < 3 * 24 * 60 * 60_000 {
                sheet(ui, |ui| {
                    text(
                        ui,
                        format!("{} came back from the laptop", files(n)),
                        theme::display(22.0),
                        p.ink,
                    );
                    muted(
                        ui,
                        format!(
                            "{}. Any older versions they replaced are kept for {KEEP_DAYS} days.",
                            capital(&ago(when, now_ms()))
                        ),
                    );
                    if button(ui, "Show the older versions", false, true) {
                        windows::open_folder(&self.engine.places().kept().join(SHELF));
                    }
                });
            }
        }

        ui.add_space(14.0);
        history(ui, s);

        let r = &s.config.report;
        let names: Vec<String> = s.config.folders.iter().map(|f| f.place.label()).collect();
        sheet(ui, |ui| {
            text(ui, "Kept safe", theme::display(22.0), p.ink);
            para(ui, list(&names));
            if s.config.last.is_some() {
                muted(ui, format!("{}, {}", files(r.files), size(r.bytes)));
            }
            if r.online_only > 0 {
                muted(
                    ui,
                    format!(
                        "{} only in OneDrive, not on this computer, {} left out.",
                        files(r.online_only),
                        if r.online_only == 1 { "is" } else { "are" }
                    ),
                );
            }
            if r.left_alone > 0 {
                muted(
                    ui,
                    format!(
                        "{} changed on the laptop, so left as {} there.",
                        files(r.left_alone),
                        if r.left_alone == 1 {
                            "it is"
                        } else {
                            "they are"
                        }
                    ),
                );
            }
        });
        if let (Some(d), Some(line)) = (&s.config.drive, s.drive_line(now_ms())) {
            sheet(ui, |ui| {
                text(ui, "USB drive", theme::display(22.0), p.ink);
                para(ui, line);
                short_list(ui, &d.report.problems);
            });
        }
        if !r.problems.is_empty() {
            sheet(ui, |ui| {
                text(ui, "Not copied", theme::display(22.0), p.ink);
                short_list(ui, &r.problems);
            });
        }
    }

    /// Choosing the USB drive.
    fn drive(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        heading(ui, "Which USB drive?");
        para(
            ui,
            "The same folders are copied to it whenever it's plugged in. What's on the drive already stays there.",
        );
        if self
            .looked
            .is_none_or(|t| t.elapsed() > Duration::from_secs(2))
        {
            self.looked = Some(Instant::now());
            let (drives, ctx) = (self.drives.clone(), ui.ctx().clone());
            let places = self.engine.places().clone();
            std::thread::spawn(move || {
                let now = drive::plugged_in(&places);
                *drives.lock().unwrap() = Some(now);
                ctx.request_repaint();
            });
        }
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        let drives = self.drives.lock().unwrap().clone().unwrap_or_default();
        if drives.is_empty() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(24.0).color(p.trace));
                para(ui, "Plug the USB drive into this computer…");
            });
        }
        let sizes: Vec<_> = s
            .config
            .folders
            .iter()
            .map(|f| self.size_of(ui.ctx(), &f.path))
            .collect();
        let total: u64 = sizes.iter().flatten().map(|s| s.1).sum();
        let pic = self.pictures[2].clone();
        for d in &drives {
            // One used before has most of the files on it already.
            let small = d.mark.is_none() && total > d.free;
            let about = if small {
                format!(
                    "Too small: your files are {}, and it has {} free.",
                    size(total),
                    size(d.free)
                )
            } else {
                format!("{} free", size(d.free))
            };
            if choice(ui, &pic, &d.name, &about, 104.0) && !small {
                match self.engine.use_drive(d) {
                    Ok(()) => {
                        self.drive_note = None;
                        self.page = Page::Home;
                    }
                    Err(e) => {
                        self.drive_note = Some(format!(
                            "Spare can't write on that drive ({}). Try another one.",
                            plain(&e)
                        ))
                    }
                }
            }
        }
        if let Some(n) = &self.drive_note {
            notice(ui, n);
        }
        muted(
            ui,
            "Anyone who has the drive can open the files on it, so keep it somewhere safe.",
        );
    }

    /// The USB drive's part of the settings.
    fn drive_settings(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        sheet(ui, |ui| {
            text(ui, "USB drive", theme::display(22.0), p.ink);
            let Some(d) = &s.config.drive else {
                para(ui, "Spare can keep another copy on a USB drive.");
                if button(ui, "Use a USB drive", false, true) {
                    self.look_for_drives();
                }
                return;
            };
            para(ui, format!("Copying to {}.", d.name));
            if self.sure == Some(Sure::Drive) {
                para(
                    ui,
                    "Spare will stop copying to it. The files on the drive stay there.",
                );
                ui.horizontal(|ui| {
                    if button(ui, "Yes, stop copying", false, true) {
                        self.engine.leave_drive();
                        self.sure = None;
                    }
                    if button(ui, "Never mind", false, true) {
                        self.sure = None;
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                if let Some(at) = &s.drive_at {
                    if button(ui, "Show the files", false, true) {
                        windows::open_folder(at);
                    }
                }
                if button(ui, "Use another drive", false, true) {
                    self.look_for_drives();
                }
                if button(ui, "Stop using it", false, true) {
                    self.sure = Some(Sure::Drive);
                }
            });
        });
    }

    fn look_for_drives(&mut self) {
        *self.drives.lock().unwrap() = None;
        self.looked = None;
        self.drive_note = None;
        self.sizes.lock().unwrap().clear();
        self.sure = None;
        self.page = Page::Drive;
    }

    /// What to do with the work done on the laptop.
    fn offer(&mut self, ui: &mut Ui, s: &Snapshot) {
        let offer = &s.config.report.offer;
        if s.is_a_lot() {
            notice(
                ui,
                "That's a great many files. If you didn't change that many on the laptop yourself, choose \"Leave them there\" and ask for help from the family member who suggested Spare.",
            );
        }
        if self.sure == Some(Sure::Bring) {
            para(
                ui,
                format!(
                    "Bring back all {} files, even so?",
                    count(offer.len() as u64)
                ),
            );
            ui.horizontal(|ui| {
                if button(ui, "Yes, bring them", false, true) {
                    self.sure = None;
                    self.engine.bring_back();
                }
                if button(ui, "Never mind", false, true) {
                    self.sure = None;
                }
            });
            return;
        }
        let one = offer.len() == 1;
        ui.horizontal(|ui| {
            if button(
                ui,
                if one {
                    "Bring it back"
                } else {
                    "Bring them back"
                },
                true,
                true,
            ) {
                if s.is_a_lot() {
                    self.sure = Some(Sure::Bring);
                } else {
                    self.engine.bring_back();
                }
            }
            if button(
                ui,
                if one {
                    "Leave it there"
                } else {
                    "Leave them there"
                },
                false,
                true,
            ) {
                self.engine.leave_there();
            }
            let label = match (self.show_offer, one) {
                (true, _) => "Hide the list",
                (_, true) => "Show me which",
                _ => "Show me which ones",
            };
            if link(ui, label) {
                self.show_offer = !self.show_offer;
            }
        });
        if self.show_offer {
            sheet(ui, |ui| {
                for i in offer.iter().take(40) {
                    let (name, where_, what) = about(i);
                    text(ui, name, theme::semi(17.0), pal(ui).ink);
                    muted(
                        ui,
                        format!("In {where_}, {}. {what}", ago(i.stat.mtime, now_ms())),
                    );
                }
                if offer.len() > 40 {
                    muted(ui, format!("and {} more", count(offer.len() as u64 - 40)));
                }
            });
        }
    }

    /// A new main computer, and a laptop full of files from the old one.
    fn put_back(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        let h = &s.config.holding;
        let name = s
            .config
            .peer
            .as_ref()
            .map_or("The laptop", |x| x.name.as_str());
        heading(ui, "Put your files on this computer?");
        para(ui, format!("{name} is holding a spare copy already:"));
        sheet(ui, |ui| {
            for (place, n, b) in h.iter().filter(|h| h.1 > 0) {
                ui.horizontal(|ui| {
                    text(ui, place.label(), theme::semi(18.0), p.ink);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        muted(ui, format!("{}, {}", files(*n), size(*b)));
                    });
                });
            }
        });
        if self.sure == Some(Sure::Afresh) {
            para(ui, "You'll choose which of this computer's folders to back up. The files on the laptop stay there, but Spare won't copy them here.");
            ui.horizontal(|ui| {
                if button(ui, "Yes, start afresh", false, true) {
                    self.sure = None;
                    self.engine.start_afresh();
                }
                if button(ui, "Never mind", false, true) {
                    self.sure = None;
                }
            });
            return;
        }
        muted(ui, "Each goes to its usual place. Files already on this computer aren't touched, and backups carry on afterwards.");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if button(ui, "Put my files here", true, true) {
                self.engine.restore();
            }
            if button(ui, "No, start afresh", false, true) {
                self.sure = Some(Sure::Afresh);
            }
        });
    }

    fn laptop_home(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        ui.add_space(6.0);
        self.status(ui, s);
        ui.add_space(14.0);
        self.travel(ui, s);
        history(ui, s);
        sheet(ui, |ui| {
            text(
                ui,
                "If the main computer ever fails",
                theme::display(22.0),
                p.ink,
            );
            para(
                ui,
                "Everything is on this laptop in its usual place: Documents in Documents, Pictures in Pictures. Just open them and carry on.",
            );
            muted(
                ui,
                format!("Deleted and replaced files are kept for {KEEP_DAYS} days as well."),
            );
            ui.add_space(4.0);
            if button(ui, "Show the kept files", false, true) {
                windows::open_folder(&self.engine.places().kept());
            }
        });
        if s.config.last.is_some() {
            let r = &s.config.report;
            muted(ui, format!("Holding {}, {}", files(r.files), size(r.bytes)));
        }
    }

    /// Taking the laptop away, and bringing work home.
    fn travel(&self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        let Some(last) = s.config.last else { return };
        let name = s
            .config
            .peer
            .as_ref()
            .map_or("the main computer", |x| x.name.as_str());
        sheet(ui, |ui| {
            if s.to_take_home > 0 {
                let n = s.to_take_home as u64;
                text(
                    ui,
                    format!("{} to take home", files(n)),
                    theme::display(22.0),
                    p.ink,
                );
                para(ui, format!("You've worked on {} here. When you're home, leave this laptop on for a while and {name} will ask about bringing {} back.", if n == 1 { "it" } else { "them" }, if n == 1 { "it" } else { "them" }));
                return;
            }
            text(ui, "Taking the laptop away?", theme::display(22.0), p.ink);
            let when = ago(last, now_ms());
            if s.is_ready_to_travel(now_ms()) {
                para(
                    ui,
                    format!(
                        "It's ready. Everything up to {} is here.",
                        if when == "just now" { "now" } else { &when }
                    ),
                );
            } else {
                para(ui, format!("Not quite: the last backup was {when}. Turn on {name}, leave both on until this says it's ready, then go."));
            }
        });
    }

    fn settings(&mut self, ui: &mut Ui, s: &Snapshot) {
        let p = pal(ui);
        heading(ui, "Settings");
        let main = s.config.role == Some(Role::Main);
        let peer = s.config.peer.as_ref().map_or("", |x| x.name.as_str());
        if main {
            sheet(ui, |ui| {
                text(ui, "Folders", theme::display(22.0), p.ink);
                let n: Vec<_> = s.config.folders.iter().map(|f| f.place.label()).collect();
                para(ui, list(&n));
                if button(ui, "Choose folders", false, true) {
                    self.chosen = None;
                    self.sizes.lock().unwrap().clear();
                    self.page = Page::Folders;
                }
            });
        }
        if main && !s.config.folders.is_empty() {
            self.drive_settings(ui, s);
        }
        sheet(ui, |ui| {
            let (title, other) = if main {
                ("The laptop", "laptop")
            } else {
                ("The main computer", "computer")
            };
            text(ui, title, theme::display(22.0), p.ink);
            para(ui, format!("Paired with {peer}."));
            if self.sure == Some(Sure::Pair) {
                para(ui, format!("This forgets {peer}, so you can pair with a new {other}. No files are removed from either."));
                ui.horizontal(|ui| {
                    if button(ui, "Yes, pair again", false, true) {
                        self.engine.unpair();
                        self.sure = None;
                        self.page = Page::Home;
                    }
                    if button(ui, "Never mind", false, true) {
                        self.sure = None;
                    }
                });
            } else if button(ui, "Pair again", false, true) {
                self.sure = Some(Sure::Pair);
            }
        });
        sheet(ui, |ui| {
            text(ui, "Stop using Spare", theme::display(22.0), p.ink);
            if self.sure == Some(Sure::Leave) {
                para(ui, "Backups will stop, and Spare won't start with Windows any more. All the files stay where they are.");
                ui.horizontal(|ui| {
                    if button(ui, "Yes, stop", false, true) {
                        windows::move_out();
                        self.engine.forget_all();
                        self.leave(ui.ctx());
                    }
                    if button(ui, "Never mind", false, true) {
                        self.sure = None;
                    }
                });
            } else if button(ui, "Stop…", false, true) {
                self.sure = Some(Sure::Leave);
            }
        });
        muted(ui, format!("Spare {}", crate::VERSION));
    }
}

fn notice(ui: &mut Ui, s: &str) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(theme::mix(p.sheet, p.warn, 0.12))
        .stroke(egui::Stroke::new(1.0, p.warn))
        .corner_radius(CornerRadius::same(theme::RADIUS))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            text(ui, s, theme::medium(17.0), p.ink);
        });
}

/// The last 30 days on a strip of chart paper: a mark for each day a backup
/// ran.
fn history(ui: &mut Ui, s: &Snapshot) {
    let p = pal(ui);
    let done = s.days();
    let today = chrono::Local::now().date_naive();
    sheet(ui, |ui| {
        text(ui, "The last 30 days", theme::display(22.0), p.ink);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
        let step = rect.width() / 30.0;
        for i in 0..30 {
            let day = today - chrono::Duration::days(29 - i);
            let r = egui::Rect::from_min_size(
                rect.min + vec2(i as f32 * step, 0.0),
                vec2(step - 5.0, rect.height()),
            );
            let on = done.contains(day.format("%Y-%m-%d").to_string().as_str());
            let c = if on { p.ok } else { p.grid };
            let r = if on {
                r
            } else {
                r.with_min_y(rect.bottom() - 5.0)
            };
            ui.painter().rect_filled(r, CornerRadius::same(2), c);
        }
        ui.horizontal(|ui| {
            let first = today - chrono::Duration::days(29);
            muted(ui, first.format("%-d %B").to_string());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                muted(ui, "Today");
            });
        });
    });
}

/// A file on offer: its name, where it is, and what happens to it.
fn about(i: &Item) -> (String, String, &'static str) {
    let (dir, name) = i.path.rsplit_once('/').unwrap_or(("", &i.path));
    let place = i.place.label();
    let dir = if dir.is_empty() {
        place
    } else {
        format!("{place} \u{203a} {}", dir.replace('/', " \u{203a} "))
    };
    let what = match i.kind {
        Kind::Changed => "Replaces the one here, which is kept.",
        Kind::New | Kind::Missing => "New.",
        Kind::Both => "Changed here too, so you'll have both.",
    };
    (name.into(), dir, what)
}

fn short_list(ui: &mut Ui, l: &[String]) {
    for x in l.iter().take(6) {
        muted(ui, x);
    }
    if l.len() > 6 {
        muted(ui, format!("and {} more", count(l.len() as u64 - 6)));
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// "Documents, Pictures and Desktop"
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [a @ .., z] => format!("{} and {z}", a.join(", ")),
    }
}

fn tyre(ui: &mut Ui, size: f32, c: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let w = size * 0.17;
    ui.painter()
        .circle_stroke(r.center(), (size - w) / 2.0, egui::Stroke::new(w, c));
    ui.painter().circle_filled(r.center(), size * 0.13, c);
}

/// What a picture shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    Desktop,
    Laptop,
    Drive,
}

/// One of them, in white to be tinted, 144 pixels across.
pub fn picture(of: Picture) -> Vec<u8> {
    const N: usize = 144;
    // Distance outside a rounded box.
    let block = |x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, round: f32| {
        let (cx, cy) = ((l + r) / 2., (t + b) / 2.);
        let dx = (x - cx).abs() - (r - l) / 2. + round;
        let dy = (y - cy).abs() - (b - t) / 2. + round;
        dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - round
    };
    let mut out = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = match of {
                Picture::Laptop => {
                    let screen = (block(x, y, 26., 28., 118., 96., 7.) + 4.).abs() - 4.;
                    screen.min(block(x, y, 8., 101., 136., 112., 5.))
                }
                Picture::Desktop => {
                    let screen = (block(x, y, 12., 20., 132., 100., 7.) + 4.).abs() - 4.;
                    screen
                        .min(block(x, y, 66., 98., 78., 118., 1.))
                        .min(block(x, y, 44., 114., 100., 123., 4.))
                }
                Picture::Drive => {
                    let plug = (block(x, y, 52., 14., 92., 50., 3.) + 4.).abs() - 4.;
                    let body = (block(x, y, 38., 46., 106., 130., 9.) + 4.).abs() - 4.;
                    plug.min(body).min(block(x, y, 66., 62., 78., 82., 5.))
                }
            };
            let a = (0.5 - d).clamp(0., 1.);
            out.extend([255, 255, 255, (a * 255.) as u8]);
        }
    }
    out
}

// ---------------------------------------------------------------- folders

/// The usual folders, then any others already chosen, each ticked or not.
/// The first time, the ones most people care about are ticked.
fn offered(p: &Places, now: &[Folder]) -> Vec<(Folder, bool)> {
    let usual = [
        (Place::Documents, &p.documents, true),
        (Place::Pictures, &p.pictures, true),
        (Place::Desktop, &p.desktop, true),
        (Place::Music, &p.music, false),
        (Place::Videos, &p.videos, false),
        (Place::Downloads, &p.downloads, false),
    ];
    let mut out: Vec<(Folder, bool)> = usual
        .into_iter()
        .filter(|(place, path, _)| path.is_dir() || now.iter().any(|f| f.place == *place))
        .map(|(place, path, first)| {
            let on = if now.is_empty() {
                first
            } else {
                now.iter().any(|f| f.place == place)
            };
            let path = path.clone();
            (Folder { place, path }, on)
        })
        .collect();
    for f in now {
        if !out.iter().any(|(o, _)| o.place == f.place) {
            out.push((f.clone(), true));
        }
    }
    out
}

/// Path parts for comparing, as Windows does: capitals don't matter.
fn parts(p: &Path) -> Vec<String> {
    p.components()
        .map(|c| scan::fold(&c.as_os_str().to_string_lossy()))
        .collect()
}

fn inside(a: &Path, b: &Path) -> bool {
    parts(a).starts_with(&parts(b))
}

/// The place for a folder picked by hand. `Err(Some(i))` means it's the
/// `i`th on the list already; `Err(None)`, that it can't be used.
fn place_for(p: &Places, dir: &Path, now: &[(Folder, bool)]) -> Result<Folder, Option<usize>> {
    if let Some(i) = now.iter().position(|(f, _)| parts(&f.path) == parts(dir)) {
        return Err(Some(i));
    }
    let bad = dir.parent().is_none()
        || inside(&p.home, dir)
        || inside(dir, &p.kept())
        || drive::is_inside(dir)
        || now
            .iter()
            .any(|(f, _)| inside(dir, &f.path) || inside(&f.path, dir));
    if bad {
        return Err(None);
    }
    let name = |p: &Path| {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    };
    let place = if inside(dir, &p.home) {
        let rel: PathBuf = dir.components().skip(p.home.components().count()).collect();
        Place::Home(name(&rel))
    } else {
        // Two folders with one name, from different drives, stay apart.
        let base = dir.file_name().unwrap_or_default().to_string_lossy();
        let taken = |n: &str| {
            now.iter()
                .any(|(f, _)| matches!(&f.place, Place::Elsewhere(x) | Place::Home(x) if x == n))
        };
        let mut n = base.to_string();
        let mut i = 2;
        while taken(&n) {
            n = format!("{base} {i}");
            i += 1;
        }
        Place::Elsewhere(n)
    };
    if p.resolve(&place).is_err() {
        return Err(None);
    }
    Ok(Folder {
        place,
        path: dir.into(),
    })
}

fn refusal(p: &Places, dir: &Path, now: &[(Folder, bool)]) -> String {
    let n = dir.display();
    if let Some((f, _)) = now.iter().find(|(f, _)| inside(dir, &f.path)) {
        return format!(
            "{n} is inside {} already. Tick that instead.",
            f.place.label()
        );
    }
    if dir.parent().is_none() || inside(&p.home, dir) {
        return "That's a whole drive or everything of yours at once. Pick the folders inside it that matter.".into();
    }
    if let Some((f, _)) = now.iter().find(|(f, _)| inside(&f.path, dir)) {
        return format!("{} is inside that folder and on the list by itself. Pick the other folders one by one.", f.place.label());
    }
    if drive::is_inside(dir) {
        return "That's where Spare keeps its copies on the USB drive.".into();
    }
    if inside(dir, &p.kept()) {
        return format!("\"{KEPT}\" is Spare's own folder.");
    }
    "Programs keep their settings there. Copying them to another computer can do harm, so Spare leaves them out.".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_for_picked_folders() {
        let p = Places::under(Path::new("/u/dad"));
        let now = vec![(
            Folder {
                place: Place::Documents,
                path: p.documents.clone(),
            },
            false,
        )];
        let at = |d: &str| place_for(&p, Path::new(d), &now).map(|f| f.place);
        assert_eq!(
            at("/u/dad/Family/Trees"),
            Ok(Place::Home("Family/Trees".into()))
        );
        assert_eq!(at("/mnt/big/Photos"), Ok(Place::Elsewhere("Photos".into())));
        assert_eq!(at("/u/dad/Documents"), Err(Some(0)));
        for bad in [
            "/",
            "/u",
            "/u/dad",
            "/u/dad/Documents/Tax",
            "/u/dad/AppData/Local",
            "/u/dad/Spare kept files",
        ] {
            assert_eq!(at(bad), Err(None), "{bad}");
            assert!(!refusal(&p, Path::new(bad), &now).is_empty());
        }
        let twice = vec![(
            Folder {
                place: Place::Elsewhere("Photos".into()),
                path: "/mnt/a/Photos".into(),
            },
            true,
        )];
        let f = place_for(&p, Path::new("/mnt/b/Photos"), &twice).unwrap();
        assert_eq!(f.place, Place::Elsewhere("Photos 2".into()));
    }

    #[test]
    fn lists_read_well() {
        let l = |n: &[&str]| list(&n.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(l(&["A"]), "A");
        assert_eq!(l(&["A", "B", "C"]), "A, B and C");
    }
}
