//! Runs backups on background threads, and describes how things stand.

use std::collections::BTreeSet;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender as Tx};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::bring::{self, Bringer, Brought, Item, Kind};
use crate::config::{computer_name, Config, Drive, Peer, Role};
use crate::drive;
use crate::find::{self, Answer, Found};
use crate::proto::{Ask, Reply};
use crate::receiver::{self, Event};
use crate::secure::{self, Link, Wants};
use crate::sender::{answer, hello, odd, Folder, Progress, Sender, Stop, To, Upheaval, Welcome};
use crate::vault::{Places, Vault};
use crate::{now_ms, KEEP_DAYS};

/// A backup runs this often while the laptop is around...
const EVERY: Duration = Duration::from_secs(30 * 60);
/// ...and is tried again this soon after one that was cut short.
const AGAIN: Duration = Duration::from_secs(2 * 60);
/// How often the desktop looks for the laptop.
const LOOK: Duration = Duration::from_secs(30);

/// Days without a copy on the USB drive before Spare asks for it.
const DRIVE_DAYS: i64 = 14;

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Wrong codes before a new one is shown.
const GUESSES: u32 = 3;

/// Everything the window shows.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub config: Config,
    /// The desktop's view: the laptop is on the network now.
    pub around: bool,
    /// Laptops found while pairing.
    pub found: Vec<Found>,
    /// The code the laptop shows, while it's waiting to be paired.
    pub code: Option<String>,
    pub progress: Option<Progress>,
    /// The laptop is taking a backup: files so far.
    pub taking: Option<u64>,
    pub upheaval: Option<Upheaval>,
    /// The progress, or the upheaval, is the USB drive's, not the laptop's.
    pub on_drive: bool,
    /// The USB drive is plugged in, and this is where.
    pub drive_at: Option<PathBuf>,
    /// Why the last copy to it didn't finish.
    pub drive_trouble: Option<String>,
    /// Why the last try didn't finish.
    pub trouble: Option<String>,
    /// Free space on the laptop, as last heard.
    pub laptop_free: Option<u64>,
    /// The laptop is sending files back: how many so far.
    pub giving: Option<u64>,
    /// Files worked on at the laptop, yet to go to the main computer.
    pub to_take_home: usize,
    /// Files that couldn't be brought back, and why.
    pub not_brought: Vec<String>,
    /// Pairing: under way, or what went wrong.
    pub pairing: Option<Result<(), String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Health {
    Good,
    Busy,
    /// Not urgent.
    Notice,
    /// Needs someone.
    Bad,
}

/// How things stand, in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub health: Health,
    pub headline: String,
    pub detail: String,
}

enum Kick {
    /// Back up as soon as the laptop's found.
    Now,
    /// Something changed; look again.
    Look,
    /// A USB drive has been chosen: see to it, and don't wait for the laptop.
    Drive,
    Quit,
}

struct Shared {
    snap: Mutex<Snapshot>,
    dir: PathBuf,
    places: Places,
    port: u16,
    quit: AtomicBool,
    /// Stops the backup under way.
    cancel: AtomicBool,
    approved: Mutex<Option<Upheaval>>,
    approved_drive: Mutex<Option<Upheaval>>,
    /// The laptop's files may have changed: count what's to take home.
    recount: AtomicBool,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn snap(&self) -> MutexGuard<'_, Snapshot> {
        self.snap.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change<R>(&self, f: impl FnOnce(&mut Snapshot) -> R) -> R {
        let r = f(&mut self.snap());
        (self.wake)();
        r
    }

    /// Changes the settings and saves them.
    fn settle<R>(&self, f: impl FnOnce(&mut Config) -> R) -> R {
        self.change(|s| {
            let r = f(&mut s.config);
            if let Err(e) = s.config.save(&self.dir) {
                s.trouble = Some(format!("Spare couldn't save its settings: {e}"));
            }
            r
        })
    }

    fn quitting(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }
}

pub struct Engine {
    s: Arc<Shared>,
    kick: Mutex<Option<Tx<Kick>>>,
}

impl Engine {
    /// Loads the settings and gets to work if they're complete. `wake` is
    /// called whenever the snapshot changes.
    pub fn start(
        dir: PathBuf,
        places: Places,
        port: u16,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> io::Result<Engine> {
        let config = Config::load(&dir)?;
        let role = config.role;
        let e = Engine {
            s: Arc::new(Shared {
                snap: Mutex::new(Snapshot {
                    config,
                    ..Default::default()
                }),
                dir,
                places,
                port,
                quit: AtomicBool::new(false),
                cancel: AtomicBool::new(false),
                approved: Mutex::new(None),
                approved_drive: Mutex::new(None),
                recount: AtomicBool::new(true),
                wake,
            }),
            kick: Mutex::new(None),
        };
        if let Some(r) = role {
            e.work(r);
        }
        Ok(e)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.s.snap().clone()
    }

    pub fn places(&self) -> &Places {
        &self.s.places
    }

    pub fn choose(&self, role: Role) {
        self.s.settle(|c| c.role = Some(role));
        self.work(role);
    }

    /// Chooses, leaving the work to the copy that's about to take over.
    pub fn choose_only(&self, role: Role) {
        self.s.settle(|c| c.role = Some(role));
    }

    /// The firewall has been seen to: start listening.
    pub fn let_in(&self) {
        self.s.settle(|c| c.let_in = true);
    }

    /// Forgets everything about this computer's part in Spare. No files are
    /// touched.
    pub fn forget_all(&self) {
        self.stop();
        self.s.settle(|c| *c = Config::default());
    }

    pub fn note_installed(&self, version: &str) {
        self.s.settle(|c| c.installed = Some(version.into()));
    }

    fn work(&self, role: Role) {
        let mut kick = self.kick.lock().unwrap();
        if kick.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        *kick = Some(tx);
        let s = self.s.clone();
        std::thread::spawn(move || match role {
            Role::Main => main_loop(&s, &rx),
            Role::Laptop => laptop_loop(&s),
        });
    }

    fn kick(&self, k: Kick) {
        if let Some(t) = &*self.kick.lock().unwrap() {
            let _ = t.send(k);
        }
    }

    pub fn back_up_now(&self) {
        self.s.change(|s| {
            s.upheaval = None;
            s.trouble = None;
        });
        self.kick(Kick::Now);
    }

    /// Says yes to an upheaval.
    pub fn approve(&self) {
        let (u, drive) = {
            let s = self.s.snap();
            (s.upheaval, s.on_drive)
        };
        // A yes covers the other copy as well if it's there now, as it has
        // the same changes coming. Otherwise it's asked about by itself.
        let there = self.s.snap().drive_at.is_some();
        if !drive {
            *self.s.approved.lock().unwrap() = u;
        }
        if there {
            *self.s.approved_drive.lock().unwrap() = u;
        }
        self.back_up_now();
    }

    /// Says yes to bringing back what's on offer. It's done as soon as the
    /// laptop is there.
    pub fn bring_back(&self) {
        self.s.change(|s| s.not_brought.clear());
        self.s.settle(|c| {
            let mut o = std::mem::take(&mut c.report.offer);
            c.bring.append(&mut o);
        });
        self.back_up_now();
    }

    /// Says no: those versions stay on the laptop, and aren't offered again.
    pub fn leave_there(&self) {
        self.s.settle(|c| {
            let mut o = std::mem::take(&mut c.report.offer);
            c.leave.append(&mut o);
        });
        self.kick(Kick::Now);
    }

    /// Puts everything the laptop holds on this computer.
    pub fn restore(&self) {
        let places = self.s.places.clone();
        self.s.settle(|c| {
            c.folders = std::mem::take(&mut c.holding)
                .into_iter()
                .filter_map(|(place, _, _)| {
                    let path = places.resolve(&place).ok()?;
                    // Not there yet on a new computer, perhaps.
                    let _ = std::fs::create_dir_all(&path);
                    Some(Folder { place, path })
                })
                .collect();
            c.restoring = true;
        });
        self.back_up_now();
    }

    /// Stops waiting for files that won't come back.
    pub fn enough(&self) {
        // What didn't come is to stay on the laptop, not be taken as deleted,
        // so both of these change at once.
        self.s.settle(|c| {
            c.restoring = false;
            c.afresh = true;
        });
        self.s.change(|s| s.not_brought.clear());
        self.back_up_now();
    }

    /// Starts afresh with a laptop that holds another computer's files. They
    /// stay on it.
    pub fn start_afresh(&self) {
        self.s.settle(|c| {
            c.holding.clear();
            c.afresh = true;
        });
    }

    pub fn set_folders(&self, folders: Vec<Folder>) {
        self.s.cancel.store(true, Ordering::Relaxed);
        self.s.settle(|c| c.folders = folders);
        self.back_up_now();
    }

    /// Keeps a copy on this USB drive too, from now on.
    pub fn use_drive(&self, d: &drive::Found) -> io::Result<()> {
        let owner = secure::id_of(&self.s.snap().config.public);
        let mark = drive::take(d, &owner)?;
        self.stop_drive();
        self.s.settle(|c| {
            c.drive = Some(Drive {
                mark,
                name: d.name.clone(),
                since: now_ms(),
                ..Default::default()
            })
        });
        self.s.change(|s| {
            s.drive_at = Some(d.folder());
            s.drive_trouble = None;
        });
        self.kick(Kick::Drive);
        Ok(())
    }

    /// Stops a copy to the USB drive that's under way. One to the laptop
    /// carries on.
    fn stop_drive(&self) {
        self.s.change(|s| {
            if s.on_drive {
                self.s.cancel.store(true, Ordering::Relaxed);
                s.upheaval = None;
            }
        });
    }

    /// Stops copying to the USB drive. What's on it stays.
    pub fn leave_drive(&self) {
        self.stop_drive();
        self.s.settle(|c| c.drive = None);
        self.s.change(|s| {
            s.drive_at = None;
            s.drive_trouble = None;
        });
        self.kick(Kick::Look);
    }

    /// Pairs with the laptop at `addr` (`address` or `address:port`).
    pub fn pair(&self, addr: String, code: String) {
        self.s.change(|s| s.pairing = Some(Ok(())));
        let s = self.s.clone();
        let kick = self.kick.lock().unwrap().clone();
        std::thread::spawn(move || {
            let r = pair(&s, &addr, &code);
            s.change(|snap| snap.pairing = r.err().map(Err));
            if let Some(k) = kick {
                let _ = k.send(Kick::Look);
            }
        });
    }

    /// Forgets the other computer, to pair again. No files are touched.
    pub fn unpair(&self) {
        self.s.cancel.store(true, Ordering::Relaxed);
        self.s.settle(|c| c.peer = None);
        self.s.change(|s| {
            s.around = false;
            s.found.clear();
            if s.config.role == Some(Role::Laptop) {
                s.code = Some(secure::new_code());
            }
        });
        self.kick(Kick::Look);
    }

    pub fn stop(&self) {
        self.s.quit.store(true, Ordering::Relaxed);
        self.s.cancel.store(true, Ordering::Relaxed);
        self.kick(Kick::Quit);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn connect(addr: &str, port: u16) -> io::Result<TcpStream> {
    let addr = addr.trim();
    let addrs: Vec<SocketAddr> = match addr.to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => (addr, port).to_socket_addrs()?.collect(),
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no such address");
    for a in addrs {
        match TcpStream::connect_timeout(&a, Duration::from_secs(4)) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

// ---------------------------------------------------------------- desktop

fn pair(s: &Shared, addr: &str, code: &str) -> Result<(), String> {
    let keys = s.snap().config.keys();
    let cant = |_| {
        "The laptop didn't answer. Is Spare open on it, and did you let it through when Windows asked?"
            .to_string()
    };
    let sock = connect(addr, s.port).map_err(cant)?;
    let at = sock.peer_addr().map(|a| a.to_string()).ok();
    let mut link = secure::pair_as_desktop(sock, code, &keys).map_err(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied {
            "That code isn't right. Check the laptop: it may be showing a new one.".to_string()
        } else {
            cant(e)
        }
    })?;
    let w = hello(&mut link, &computer_name()).map_err(|e| said(&e))?;
    // A new main computer, and a laptop with files from before?
    let holding = if s.snap().config.last.is_none() {
        link.send(&Ask::Holding).map_err(|e| said(&e.into()))?;
        match answer(&mut link).map_err(|e| said(&e.into()))? {
            Reply::Holding(h) if h.iter().any(|(_, n, _)| *n > 0) => h,
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let peer = Peer {
        name: w.name,
        key: link.peer().to_vec(),
        addr: at,
    };
    s.settle(|c| {
        c.peer = Some(peer);
        c.holding = holding;
    });
    s.change(|snap| {
        snap.laptop_free = Some(w.free);
        snap.around = true;
        snap.found.clear();
    });
    Ok(())
}

/// Why a backup stopped, for the window.
fn said(e: &Stop) -> String {
    match e {
        Stop::Lost(_) => "The connection to the laptop dropped. Spare will try again.".into(),
        Stop::Cancelled => String::new(),
        Stop::Upheaval(_) => String::new(),
        Stop::Version { laptop_is_newer } => {
            let which = if *laptop_is_newer {
                "this computer"
            } else {
                "the laptop"
            };
            format!("The two computers have different versions of Spare. Please update {which}.")
        }
    }
}

/// When the laptop, or the USB drive, is next to be seen to.
#[derive(Default)]
struct Turn {
    /// `None` is straight away.
    next: Option<Instant>,
    /// Asked for by hand.
    wanted: bool,
}

impl Turn {
    fn is_due(&self) -> bool {
        self.wanted || self.next.is_none_or(|t| Instant::now() >= t)
    }

    fn after(&mut self, wait: Duration) {
        self.next = Some(Instant::now() + wait);
    }
}

fn main_loop(s: &Shared, rx: &mpsc::Receiver<Kick>) {
    let (mut laptop, mut usb) = (Turn::default(), Turn::default());
    let mut wait = Duration::ZERO;
    loop {
        match rx.recv_timeout(wait) {
            Ok(Kick::Now) => (laptop.wanted, usb.wanted) = (true, true),
            Ok(Kick::Drive) => usb.wanted = true,
            Ok(Kick::Look) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Kick::Quit) | Err(RecvTimeoutError::Disconnected) => return,
        }
        if s.quitting() {
            return;
        }
        let Some(peer) = s.snap().config.peer.clone() else {
            // Pairing: keep the list of laptops fresh.
            let found = find::look(s.port, Duration::from_millis(1200)).unwrap_or_default();
            s.change(|snap| snap.found = found);
            wait = Duration::from_secs(1);
            continue;
        };
        wait = LOOK;
        see_to_laptop(s, &peer, &mut laptop);
        if s.quitting() {
            return;
        }
        see_to_drive(s, &mut usb);
    }
}

/// Backs up to the laptop, if it's there and it's time.
fn see_to_laptop(s: &Shared, peer: &Peer, turn: &mut Turn) {
    let (folders, paused, was_around) = {
        let snap = s.snap();
        (
            snap.config.folders.clone(),
            snap.upheaval.is_some(),
            snap.around,
        )
    };
    let id = secure::id_of(&peer.key);
    let seen = find::look(s.port, Duration::from_millis(1500))
        .unwrap_or_default()
        .into_iter()
        .find(|f| f.id == id);
    if seen.as_ref().is_some_and(|f| f.pairing) {
        s.change(|snap| {
            snap.around = true;
            snap.trouble = Some(
                "The laptop has been set up afresh and needs pairing again. Open Settings and choose Pair again.".into(),
            );
        });
        return;
    }
    let mut at = seen.map(|f| f.addr.to_string());
    let due = turn.is_due() || (at.is_some() && !was_around);
    if at.is_none() && due {
        // Some networks don't pass calls on: knock where it last was.
        at = peer.addr.clone().filter(|a| connect(a, s.port).is_ok());
    }
    s.change(|snap| snap.around = at.is_some());
    let Some(at) = at else { return };
    if !due || paused || folders.is_empty() {
        return;
    }
    if peer.addr.as_ref() != Some(&at) {
        s.settle(|c| {
            if let Some(p) = &mut c.peer {
                p.addr = Some(at.clone());
            }
        });
    }

    s.cancel.store(false, Ordering::Relaxed);
    s.change(|snap| snap.on_drive = false);
    turn.wanted = false;
    let awake = Awake::new();
    let r = back_up(s, &at, peer, &folders);
    drop(awake);
    match r {
        Ok(done) => {
            turn.after(if done { EVERY } else { AGAIN });
            *s.approved.lock().unwrap() = None;
        }
        Err(Stop::Upheaval(u)) => {
            turn.after(EVERY);
            s.change(|snap| snap.upheaval = Some(u));
        }
        Err(Stop::Cancelled) => turn.after(Duration::ZERO),
        Err(e) => {
            turn.after(AGAIN);
            s.change(|snap| snap.trouble = Some(said(&e)));
        }
    }
    s.change(|snap| snap.progress = None);
}

/// Backs up to the USB drive, if it's plugged in and it's time. The laptop
/// needn't be there.
fn see_to_drive(s: &Shared, turn: &mut Turn) {
    let Some(d) = s.snap().config.drive.clone() else {
        return;
    };
    let found = drive::find(&s.places, &d.mark.id);
    let (folders, held_up, was_there) = s.change(|snap| {
        let c = &snap.config;
        let was = snap.drive_at.is_some();
        // A computer still getting its files back has nothing to copy yet,
        // and a big change waits for its answer.
        let held_up = snap.upheaval.is_some() || c.restoring || !c.holding.is_empty();
        let folders = c.folders.clone();
        // It may have been swapped for another meanwhile.
        if c.drive.as_ref().is_some_and(|x| x.mark == d.mark) {
            snap.drive_at = found.as_ref().map(|f| f.folder());
        }
        (folders, held_up, was)
    });
    let Some(found) = found else {
        // A yes given while it was there doesn't wait for its return.
        *s.approved_drive.lock().unwrap() = None;
        return;
    };
    if !(turn.is_due() || !was_there) || held_up || folders.is_empty() {
        return;
    }

    s.cancel.store(false, Ordering::Relaxed);
    s.change(|snap| snap.on_drive = true);
    turn.wanted = false;
    let awake = Awake::new();
    let approved = *s.approved_drive.lock().unwrap();
    let r = drive::back_up(&found, &folders, &s.cancel, approved, &mut |p| {
        s.change(|snap| snap.progress = Some(p))
    });
    drop(awake);
    let mine = |c: &Config| c.drive.as_ref().is_some_and(|x| x.mark == d.mark);
    match r {
        Ok(report) => {
            turn.after(EVERY);
            *s.approved_drive.lock().unwrap() = None;
            s.settle(|c| {
                if let Some(x) = c.drive.as_mut().filter(|x| x.mark == d.mark) {
                    x.last = Some(now_ms());
                    x.name = found.name.clone();
                    x.report = report;
                }
            });
            s.change(|snap| snap.drive_trouble = None);
        }
        Err(Stop::Upheaval(u)) => {
            turn.after(EVERY);
            s.change(|snap| {
                if mine(&snap.config) {
                    snap.upheaval = Some(u);
                }
            });
        }
        Err(Stop::Cancelled) => turn.after(Duration::ZERO),
        Err(e) => {
            turn.after(AGAIN);
            let gone = matches!(&e, Stop::Lost(e) if e.kind() == io::ErrorKind::NotFound);
            s.change(|snap| {
                if !mine(&snap.config) {
                    return;
                }
                if gone {
                    snap.drive_at = None;
                }
                snap.drive_trouble = Some(if gone {
                    "It was unplugged before the copy finished. Plug it in again and Spare carries on."
                        .into()
                } else {
                    "Spare couldn't copy to it, and will try again. If this stays, ask for help from the family member who suggested Spare."
                        .into()
                });
            });
        }
    }
    s.change(|snap| snap.progress = None);
}

/// One visit to the laptop. `Ok(false)` means there's more to do soon.
fn back_up(s: &Shared, at: &str, peer: &Peer, folders: &[Folder]) -> Result<bool, Stop> {
    let c = s.snap().config.clone();
    let sock = connect(at, s.port)?;
    let mut link = secure::talk_as_desktop(sock, &c.keys(), &peer.key)?;
    let Welcome { name, free } = hello(&mut link, &computer_name())?;
    s.change(|snap| {
        snap.laptop_free = Some(free);
        snap.trouble = None;
    });
    let mut progress = |p| s.change(|snap| snap.progress = Some(p));
    let mut bring = |link: &mut Link, items: Vec<Item>| -> Result<Brought, Stop> {
        let b = Bringer {
            link,
            cancel: &s.cancel,
            progress: &mut progress,
            kept: s.places.kept(),
        }
        .run(folders, items)?;
        if b.came > 0 {
            s.settle(|c| {
                // Several goes in a row count as one.
                let before = c.brought.filter(|(t, _)| now_ms() - t < 10 * 60_000);
                c.brought = Some((now_ms(), b.came + before.map_or(0, |(_, n)| n)));
            });
        }
        let why = b.failed.iter().map(|(i, why)| format!("{}: {why}", i.path));
        let why: Vec<String> = why.collect();
        s.change(|snap| snap.not_brought.extend(why));
        Ok(b)
    };

    if c.afresh {
        link.send(&Ask::Forget)?;
        match answer(&mut link)? {
            Reply::Done => s.settle(|c| c.afresh = false),
            r => return odd(r),
        }
    }
    if c.restoring {
        s.change(|snap| snap.not_brought.clear());
        let items = bring::missing(&mut link, folders)?;
        if !bring(&mut link, items)?.failed.is_empty() {
            return Ok(false);
        }
        s.settle(|c| c.restoring = false);
    }
    if !c.leave.is_empty() {
        bring::leave(&mut link, &c.leave)?;
        s.settle(|c| c.leave.clear());
    }
    let mut later = Vec::new();
    let mut soon = false;
    if !c.bring.is_empty() {
        s.change(|snap| snap.not_brought.clear());
        soon = c.bring.iter().any(|i| i.kind == Kind::Both);
        later = bring(&mut link, c.bring.clone())?.later;
        s.settle(|c| c.bring.clear());
    }

    let mut report = Sender {
        link: &mut link,
        to: To::Laptop,
        cancel: &s.cancel,
        progress: &mut |p| s.change(|snap| snap.progress = Some(p)),
        approved: *s.approved.lock().unwrap(),
    }
    .run(folders)?;

    // Files wanted back that had changed here too: the backup has just set
    // the laptop's versions aside, so now they can come.
    let (now, offer) = std::mem::take(&mut report.offer)
        .into_iter()
        .partition::<Vec<Item>, _>(|i| {
            later.iter().any(|l| l.place == i.place && l.path == i.path)
        });
    report.offer = offer;
    if !now.is_empty() {
        soon = true;
        bring(&mut link, now)?;
    }
    s.settle(|c| {
        finished(c);
        c.report = report;
        if let Some(p) = &mut c.peer {
            p.name = name;
        }
    });
    Ok(!soon)
}

/// Notes a backup that ran to its end.
fn finished(c: &mut Config) {
    c.last = Some(now_ms());
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if c.days.last() != Some(&today) {
        c.days.push(today);
    }
    let extra = c.days.len().saturating_sub(KEEP_DAYS as usize);
    c.days.drain(..extra);
}

// ---------------------------------------------------------------- laptop

fn laptop_loop(s: &Arc<Shared>) {
    while !s.snap().config.may_listen() {
        if s.quitting() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    s.change(|snap| {
        if snap.config.peer.is_none() {
            snap.code = Some(secure::new_code());
        }
    });
    let vault = loop {
        if s.quitting() {
            return;
        }
        match Vault::open(s.places.clone(), s.dir.join("record.jsonl")) {
            Ok(v) => break Arc::new(Mutex::new(v)),
            Err(e) => {
                s.change(|snap| {
                    snap.trouble = Some(format!("Spare couldn't open its records: {e}"))
                });
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    };
    let (tcp, udp) = loop {
        if s.quitting() {
            return;
        }
        let at = (std::net::Ipv4Addr::UNSPECIFIED, s.port);
        match TcpListener::bind(at).and_then(|t| Ok((t, UdpSocket::bind(at)?))) {
            Ok(b) => break b,
            Err(e) => {
                s.change(|snap| {
                    snap.trouble = Some(format!("Spare can't use the network yet: {e}"))
                });
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    };
    s.change(|snap| snap.trouble = None);

    let s2 = s.clone();
    std::thread::spawn(move || {
        find::answer(
            &udp,
            &|| {
                let snap = s2.snap();
                Some(Answer {
                    spare: 1,
                    id: secure::id_of(&snap.config.public),
                    name: computer_name(),
                    port: s2.port,
                    pairing: snap.code.is_some(),
                })
            },
            &|| s2.quitting(),
        );
    });

    let (s2, v2) = (s.clone(), vault.clone());
    std::thread::spawn(move || {
        let mut last = Instant::now();
        while !s2.quitting() {
            std::thread::sleep(Duration::from_millis(500));
            let asked = s2.recount.swap(false, Ordering::Relaxed);
            if !asked && last.elapsed() < Duration::from_secs(300) {
                continue;
            }
            last = Instant::now();
            // While a backup is running it can wait.
            if let Ok(mut v) = v2.try_lock() {
                let n = v.to_take_home();
                s2.change(|snap| snap.to_take_home = n);
            }
        }
    });

    let wrong = Arc::new(Mutex::new(0u32));
    if tcp.set_nonblocking(true).is_err() {
        return;
    }
    while !s.quitting() {
        match tcp.accept() {
            Ok((sock, _)) => {
                let (s, vault, wrong) = (s.clone(), vault.clone(), wrong.clone());
                std::thread::spawn(move || {
                    let _ = take_call(&s, sock, &vault, &wrong);
                });
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn take_call(
    s: &Shared,
    mut sock: TcpStream,
    vault: &Mutex<Vault>,
    wrong: &Mutex<u32>,
) -> io::Result<()> {
    let keys = s.snap().config.keys();
    let mut link = match secure::greet(&mut sock)? {
        Wants::Pair => {
            // One at a time, so guesses can't be made side by side.
            let mut wrong = wrong.lock().unwrap_or_else(|e| e.into_inner());
            let Some(code) = s.snap().code.clone() else {
                return Ok(());
            };
            let link = secure::pair_as_laptop(sock, &code, &keys).inspect_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    *wrong += 1;
                    if *wrong >= GUESSES {
                        *wrong = 0;
                        s.change(|snap| snap.code = Some(secure::new_code()));
                    }
                }
            })?;
            let key = link.peer().to_vec();
            s.settle(|c| {
                c.peer = Some(Peer {
                    name: "your main computer".into(),
                    key,
                    addr: None,
                })
            });
            s.change(|snap| snap.code = None);
            link
        }
        Wants::Talk => {
            let Some(peer) = s.snap().config.peer.clone() else {
                return Ok(());
            };
            secure::talk_as_laptop(sock, &keys, &peer.key)?
        }
    };
    // A new call from the desktop means an older one has died; it lets go of
    // the vault when its silence runs out.
    let mut v = vault.lock().unwrap_or_else(|e| e.into_inner());
    let _awake = Awake::new();
    let (mut n, mut sent) = (0u64, 0u64);
    let r = receiver::serve(&mut link, &mut v, &computer_name(), &mut |e| match e {
        Event::Started { name } => {
            if s.snap()
                .config
                .peer
                .as_ref()
                .is_some_and(|p| p.name != name)
            {
                s.settle(|c| {
                    if let Some(p) = &mut c.peer {
                        p.name = name;
                    }
                });
            }
        }
        Event::Copied { .. } => {
            n += 1;
            s.change(|snap| snap.taking = Some(n));
        }
        Event::Sent => {
            sent += 1;
            s.change(|snap| snap.giving = Some(sent));
        }
        Event::Finished {
            files,
            bytes,
            complete: _,
        } => s.settle(|c| {
            finished(c);
            c.report.files = files;
            c.report.bytes = bytes;
        }),
    });
    s.change(|snap| {
        snap.taking = None;
        snap.giving = None;
    });
    s.recount.store(true, Ordering::Relaxed);
    r
}

/// Keeps the computer from going to sleep while it's held.
struct Awake;

impl Awake {
    fn new() -> Awake {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::*;
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        Awake
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::*;
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

// ---------------------------------------------------------------- words

/// "10 minutes ago"
pub fn ago(then: i64, now: i64) -> String {
    let m = (now - then).max(0) / 60_000;
    let n = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match m {
        0..=1 => "just now".into(),
        2..=59 => n(m, "minute"),
        60..=1439 => n(m / 60, "hour"),
        1440..=2879 => "yesterday".into(),
        _ => n(m / 1440, "day"),
    }
}

/// "2.4 GB"
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..=999_999 => format!("{:.0} KB", (b / 1e3).ceil()),
        1_000_000..=999_999_999 => format!("{:.0} MB", b / 1e6),
        1_000_000_000..=99_999_999_999 => format!("{:.1} GB", b / 1e9),
        _ => format!("{:.0} GB", b / 1e9),
    }
}

/// "12,345"
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn files(n: u64) -> String {
    format!("{} file{}", count(n), if n == 1 { "" } else { "s" })
}

impl Snapshot {
    fn peer_name(&self) -> &str {
        self.config
            .peer
            .as_ref()
            .map_or("the laptop", |p| p.name.as_str())
    }

    pub fn standing(&self, now: i64) -> Standing {
        let s = |health, headline: &str, detail: String| Standing {
            health,
            headline: headline.into(),
            detail,
        };
        match self.config.role {
            None => s(Health::Notice, "Spare isn't set up yet", String::new()),
            Some(Role::Main) => self.main_standing(now, &s),
            Some(Role::Laptop) => self.laptop_standing(now, &s),
        }
    }

    fn main_standing(&self, now: i64, s: &dyn Fn(Health, &str, String) -> Standing) -> Standing {
        let c = &self.config;
        if c.peer.is_none() || c.folders.is_empty() {
            return s(Health::Notice, "Spare isn't set up yet", String::new());
        }
        if let Some(u) = &self.upheaval {
            let mut what = Vec::new();
            if u.deleted > 0 {
                what.push(format!("{} deleted", files(u.deleted as u64)));
            }
            if u.changed > 0 {
                what.push(format!("{} changed", files(u.changed as u64)));
            }
            return s(
                Health::Bad,
                "Paused: is this right?",
                format!(
                    "A lot has changed on this computer since the last backup: {}. The copies on the {} are safe and haven't been touched.",
                    what.join(" and "),
                    if self.on_drive { "USB drive" } else { "laptop" }
                ),
            );
        }
        match &self.progress {
            Some(Progress::Checking(f)) => {
                return s(
                    Health::Busy,
                    "Checking for changes",
                    format!("Looking in {f}"),
                )
            }
            Some(Progress::Copying {
                files: n,
                of_files,
                bytes,
                of_bytes,
                ..
            }) => {
                return s(
                    Health::Busy,
                    if self.on_drive {
                        "Copying to the USB drive"
                    } else {
                        "Backing up"
                    },
                    format!(
                        "{} of {} · {} of {}",
                        count(*n),
                        files(*of_files),
                        size(*bytes),
                        size(*of_bytes)
                    ),
                )
            }
            Some(Progress::Bringing {
                files: n,
                of_files,
                bytes,
                of_bytes,
                ..
            }) => {
                return s(
                    Health::Busy,
                    if c.restoring {
                        "Putting your files back"
                    } else {
                        "Bringing files back"
                    },
                    format!(
                        "{} of {} · {} of {}",
                        count(*n),
                        files(*of_files),
                        size(*bytes),
                        size(*of_bytes)
                    ),
                )
            }
            None => {}
        }
        let name = self.peer_name();
        if c.restoring {
            let n = self.not_brought.len() as u64;
            return match (n, &self.trouble, self.around) {
                (0, None, true) => s(
                    Health::Busy,
                    "About to put your files back",
                    format!("Connecting to {name}"),
                ),
                (0, t, _) => s(
                    Health::Notice,
                    "Your files aren't all back yet",
                    t.clone().unwrap_or_else(|| {
                        format!("Turn on {name} and connect it to the same network. It carries on by itself.")
                    }),
                ),
                _ => s(
                    Health::Notice,
                    "Your files aren't all back yet",
                    format!("{} couldn't be put back. Spare keeps trying, and backups wait until it's done.", files(n)),
                ),
            };
        }
        if !c.bring.is_empty() && self.around && self.trouble.is_none() {
            return s(
                Health::Busy,
                "Bringing files back",
                format!("Connecting to {name}"),
            );
        }
        if !c.bring.is_empty() {
            return s(
                Health::Notice,
                "Turn on the laptop",
                format!(
                    "{} will come back as soon as {name} is on, on the same network.",
                    files(c.bring.len() as u64)
                ),
            );
        }
        let Some(last) = c.last else {
            return match (&self.trouble, self.around) {
                (Some(t), _) => s(Health::Notice, "The first backup isn't done yet", t.clone()),
                (None, true) => s(Health::Busy, "About to start", format!("Connecting to {name}")),
                (None, false) => s(
                    Health::Notice,
                    "Waiting for the laptop",
                    format!("Turn on {name} and connect it to the same network. The backup starts by itself."),
                ),
            };
        };
        let when = ago(last, now);
        let days = (now - last) / DAY;
        if days >= 3 {
            let health = if days >= 14 {
                Health::Bad
            } else {
                Health::Notice
            };
            if let (Some(t), true) = (&self.trouble, self.around) {
                return s(
                    health,
                    "The backup isn't finishing",
                    format!("Last backup {when}. {t}"),
                );
            }
            return s(
                health,
                "Please turn on the laptop",
                format!("Last backup {when}. Leave {name} on for a while, on the same network, and Spare will catch up."),
            );
        }
        let r = &c.report;
        if r.no_room_for > 0 {
            return s(
                Health::Bad,
                "The laptop is full",
                format!(
                    "{} didn't fit. Free some space on {name}, or protect fewer folders.",
                    size(r.no_room_for)
                ),
            );
        }
        if !r.offer.is_empty() {
            let n = r.offer.len() as u64;
            return s(
                Health::Notice,
                &format!("You worked on {} on the laptop", files(n)),
                format!(
                    "Bring {} back to this computer?",
                    if n == 1 { "it" } else { "them" }
                ),
            );
        }
        if !r.problems.is_empty() {
            let n = r.problems.len();
            return s(
                Health::Notice,
                "Almost everything is backed up",
                format!(
                    "Last backup {when}. {n} thing{} couldn't be copied.",
                    if n == 1 { "" } else { "s" }
                ),
            );
        }
        if let Some((headline, detail)) = self.drive_wants(now) {
            return s(Health::Notice, headline, detail);
        }
        let mut d = format!("Last backup {when}, to {name}.");
        if !r.waiting.is_empty() {
            let n = r.waiting.len();
            d.push_str(&format!(
                " {} in use {} next time.",
                files(n as u64),
                if n == 1 { "goes" } else { "go" }
            ));
        }
        s(Health::Good, "Everything is backed up", d)
    }

    /// What the USB drive needs from someone, if anything.
    fn drive_wants(&self, now: i64) -> Option<(&'static str, String)> {
        let d = self.config.drive.as_ref()?;
        let laptop = "The laptop's copy is fine.";
        if let Some(t) = &self.drive_trouble {
            return Some(("The USB drive needs a look", format!("{t} {laptop}")));
        }
        if d.report.no_room_for > 0 {
            return Some((
                "The USB drive is full",
                format!(
                    "{} didn't fit. {laptop} Ask for help from the family member who suggested Spare, to get a bigger drive.",
                    size(d.report.no_room_for)
                ),
            ));
        }
        if !d.report.problems.is_empty() {
            return Some((
                "Almost everything is on the USB drive",
                format!("Some files couldn't be copied to it. {laptop}"),
            ));
        }
        let days = (now - d.last.unwrap_or(d.since)) / DAY;
        (days >= DRIVE_DAYS).then(|| {
            (
                "Please plug in the USB drive",
                format!("It was last brought up to date {days} days ago. {laptop}"),
            )
        })
    }

    /// The USB drive's part, in a line.
    pub fn drive_line(&self, now: i64) -> Option<String> {
        let d = self.config.drive.as_ref()?;
        if let Some(t) = &self.drive_trouble {
            return Some(t.clone());
        }
        let there = self.drive_at.is_some();
        Some(match d.last {
            _ if self.on_drive && self.progress.is_some() => {
                "Copying to it now. Please leave it plugged in.".into()
            }
            None if there => "The first copy starts soon.".into(),
            None => "Plug it in to make the first copy.".into(),
            Some(l) if there => format!("Last brought up to date {}.", ago(l, now)),
            Some(l) => format!(
                "Last brought up to date {}. It isn't plugged in now.",
                ago(l, now)
            ),
        })
    }

    fn laptop_standing(&self, now: i64, s: &dyn Fn(Health, &str, String) -> Standing) -> Standing {
        if let Some(t) = &self.trouble {
            return s(Health::Bad, "Something's wrong", t.clone());
        }
        let c = &self.config;
        if c.peer.is_none() {
            return s(Health::Notice, "Ready to be paired", String::new());
        }
        let name = self.peer_name();
        if let Some(n) = self.taking {
            return s(
                Health::Busy,
                "Taking a backup",
                format!(
                    "{} so far from {name}. Please leave this laptop on.",
                    files(n)
                ),
            );
        }
        if let Some(n) = self.giving {
            return s(
                Health::Busy,
                "Sending files back",
                format!(
                    "{} so far to {name}. Please leave this laptop on.",
                    files(n)
                ),
            );
        }
        match c.last {
            None => s(
                Health::Notice,
                "Waiting for the first backup",
                format!("It starts by itself once folders are chosen on {name}."),
            ),
            Some(l) if (now - l) / DAY >= 14 => s(
                Health::Notice,
                "No backup for a while",
                format!(
                    "Last backup {}. Turn on {name}, on the same network.",
                    ago(l, now)
                ),
            ),
            Some(l) => s(
                Health::Good,
                "The spare copy is up to date",
                format!("Last backup {}, from {name}.", ago(l, now)),
            ),
        }
    }

    /// Too many files on offer to be one person's work away from home.
    pub fn is_a_lot(&self) -> bool {
        let r = &self.config.report;
        let changed = r.offer.iter().filter(|i| i.kind != Kind::New).count() as u64;
        changed >= 40 && changed * 4 >= r.files
    }

    /// The laptop's copy is fresh enough to take away and work on.
    pub fn is_ready_to_travel(&self, now: i64) -> bool {
        self.taking.is_none() && self.config.last.is_some_and(|l| now - l < 2 * 60 * 60_000)
    }

    /// The days a backup ran.
    pub fn days(&self) -> BTreeSet<&str> {
        self.config.days.iter().map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Place;

    #[test]
    fn words() {
        assert_eq!(ago(0, 30_000), "just now");
        assert_eq!(ago(0, 10 * 60_000), "10 minutes ago");
        assert_eq!(ago(0, 60 * 60_000), "1 hour ago");
        assert_eq!(ago(0, 30 * 60 * 60_000), "yesterday");
        assert_eq!(ago(0, 5 * DAY), "5 days ago");
        assert_eq!(size(1200), "2 KB");
        assert_eq!(size(2_440_000_000), "2.4 GB");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(files(1), "1 file");
    }

    #[test]
    fn standing_goes_from_good_to_bad() {
        let mut s = Snapshot::default();
        s.config.role = Some(Role::Main);
        s.config.peer = Some(Peer {
            name: "LAPTOP".into(),
            key: vec![],
            addr: None,
        });
        s.config.folders = vec![Folder {
            place: Place::Documents,
            path: "x".into(),
        }];
        assert_eq!(s.standing(0).headline, "Waiting for the laptop");
        s.config.last = Some(0);
        for (day, h) in [
            (0, Health::Good),
            (2, Health::Good),
            (3, Health::Notice),
            (14, Health::Bad),
        ] {
            assert_eq!(s.standing(day * DAY).health, h, "day {day}");
        }
        s.config.report.problems = vec!["x".into()];
        assert_eq!(s.standing(0).health, Health::Notice);
        s.config.report.no_room_for = 5;
        assert_eq!(s.standing(0).headline, "The laptop is full");
        s.config.report = Default::default();
        s.config.drive = Some(Drive::default());
        assert_eq!(s.standing(DAY).health, Health::Good);
        // The USB drive asks in its turn, once the laptop's copy is fine.
        s.config.last = Some(14 * DAY);
        assert_eq!(
            s.standing(14 * DAY).headline,
            "Please plug in the USB drive"
        );
        assert_eq!(s.standing(17 * DAY).headline, "Please turn on the laptop");
        s.config.last = Some(0);
        s.upheaval = Some(Upheaval {
            changed: 0,
            deleted: 500,
            of: 1000,
        });
        assert!(s.standing(0).detail.contains("500 files deleted."));
    }
}
