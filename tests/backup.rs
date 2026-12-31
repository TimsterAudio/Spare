//! Whole backups between a pretend desktop and a pretend laptop.

use std::collections::BTreeMap;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use spare_core::bring::{self, Bringer, Brought, Item, Kind};
use spare_core::config::{Config, Peer, Role};
use spare_core::drive;
use spare_core::engine::{Engine, Health};
use spare_core::proto::Place;
use spare_core::secure::Link;
use spare_core::sender::{hello, Folder, Report, Sender, Stop, To, Upheaval};
use spare_core::vault::{Places, Vault};
use spare_core::{receiver, scan, secure};
use tempfile::TempDir;

struct Pair {
    desktop: TempDir,
    laptop: TempDir,
    approved: Option<Upheaval>,
    /// Cuts the connection once the desktop has sent this much.
    cut_after: Option<u64>,
}

impl Pair {
    fn new() -> Pair {
        Pair {
            desktop: TempDir::new().unwrap(),
            laptop: TempDir::new().unwrap(),
            approved: None,
            cut_after: None,
        }
    }

    fn folders(&self) -> Vec<Folder> {
        let p = Places::under(self.desktop.path());
        vec![
            Folder {
                place: Place::Documents,
                path: p.documents,
            },
            Folder {
                place: Place::Home("My photos".into()),
                path: self.desktop.path().join("My photos"),
            },
        ]
    }

    fn run(&self) -> Result<Report, Stop> {
        self.run_with(&self.folders())
    }

    fn run_with(&self, folders: &[Folder]) -> Result<Report, Stop> {
        self.visit(|link| {
            Sender {
                link,
                to: To::Laptop,
                cancel: &AtomicBool::new(false),
                progress: &mut |_| {},
                approved: self.approved,
            }
            .run(folders)
        })
    }

    /// Brings these back from the laptop.
    fn bring(&self, items: Vec<Item>) -> Brought {
        self.visit(|link| {
            Bringer {
                link,
                cancel: &AtomicBool::new(false),
                progress: &mut |_| {},
                kept: self.d("Spare kept files"),
            }
            .run(&self.folders(), items)
        })
        .unwrap()
    }

    /// Connects, and does something.
    fn visit<R>(&self, f: impl FnOnce(&mut Link) -> R) -> R {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut addr = l.local_addr().unwrap();
        if let Some(limit) = self.cut_after {
            let wire = TcpListener::bind("127.0.0.1:0").unwrap();
            let laptop = std::mem::replace(&mut addr, wire.local_addr().unwrap());
            std::thread::spawn(move || {
                let mut a = wire.accept().unwrap().0;
                let mut b = TcpStream::connect(laptop).unwrap();
                let (mut a2, mut b2) = (a.try_clone().unwrap(), b.try_clone().unwrap());
                std::thread::spawn(move || std::io::copy(&mut b2, &mut a2));
                let _ = std::io::copy(&mut std::io::Read::take(&mut a, limit), &mut b);
                let _ = a.shutdown(std::net::Shutdown::Both);
                let _ = b.shutdown(std::net::Shutdown::Both);
            });
        }
        let (dk, lk) = (secure::new_keys(), secure::new_keys());
        let (dpub, lpub) = (dk.public.clone(), lk.public.clone());
        let home = self.laptop.path().to_path_buf();
        let server = std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            secure::greet(&mut s).unwrap();
            let mut link = secure::talk_as_laptop(s, &lk, &dpub).unwrap();
            let mut v = Vault::open(Places::under(&home), home.join("data/record")).unwrap();
            receiver::serve(&mut link, &mut v, "LAPTOP", &mut |_| {})
        });
        let mut link =
            secure::talk_as_desktop(TcpStream::connect(addr).unwrap(), &dk, &lpub).unwrap();
        hello(&mut link, "DESKTOP").unwrap();
        let r = f(&mut link);
        drop(link);
        let _ = server.join().unwrap();
        r
    }

    fn d(&self, rel: &str) -> PathBuf {
        self.desktop.path().join(rel)
    }

    fn l(&self, rel: &str) -> PathBuf {
        self.laptop.path().join(rel)
    }

    /// Asserts that both computers' folders hold the same.
    fn same(&self) {
        for f in ["Documents", "My photos"] {
            assert_eq!(tree(&self.d(f)), tree(&self.l(f)), "{f}");
        }
    }
}

/// Writes a file, saved `age` seconds ago.
fn write(p: PathBuf, body: impl AsRef<[u8]>, age: i64) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, body).unwrap();
    fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(scan::from_ms(spare_core::now_ms() - age * 1000))
        .unwrap();
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let s = scan::scan(root, &[], &mut || {}).unwrap();
    s.files
        .into_keys()
        .map(|p| {
            let b = fs::read(scan::full(root, &p)).unwrap();
            (p, b)
        })
        .collect()
}

fn filled() -> Pair {
    let p = Pair::new();
    write(p.d("Documents/letter.txt"), "Dear bank", 1000);
    write(p.d("Documents/tax/2025/return.pdf"), "numbers", 1000);
    write(p.d("Documents/empty.txt"), "", 1000);
    write(p.d("My photos/Zoë's 80th.jpg"), "cake", 1000);
    // Big enough to need the go-ahead and many messages.
    let film: Vec<u8> = (0..5_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    write(p.d("My photos/film.mp4"), film, 1000);
    p
}

#[test]
fn copies_everything_then_only_changes() {
    let p = filled();
    let r = p.run().unwrap();
    assert_eq!((r.copied, r.files), (5, 5));
    assert!(r.is_complete() && r.waiting.is_empty(), "{r:?}");
    p.same();
    // Times come across too.
    let t = |f: PathBuf| fs::metadata(f).unwrap().modified().unwrap();
    let gap = t(p.d("Documents/letter.txt")).duration_since(t(p.l("Documents/letter.txt")));
    assert!(gap.unwrap() < Duration::from_millis(2));

    assert_eq!(p.run().unwrap().copied, 0);

    write(p.d("Documents/letter.txt"), "Dear bank, again", 500);
    fs::rename(p.d("Documents/tax"), p.d("Documents/old tax")).unwrap();
    fs::remove_file(p.d("My photos/film.mp4")).unwrap();
    let r = p.run().unwrap();
    assert_eq!((r.copied, r.deleted), (2, 2));
    p.same();
    // The film and the first letter are kept.
    let kept = tree(&p.l("Spare kept files/Old versions"));
    let names: Vec<&str> = kept.keys().map(|k| k.split_once('/').unwrap().1).collect();
    assert_eq!(
        names,
        [
            "Documents/letter.txt",
            "Documents/tax/2025/return.pdf",
            "My photos/film.mp4"
        ]
    );
}

#[test]
fn a_file_only_touched_isnt_sent_again() {
    let p = filled();
    p.run().unwrap();
    write(p.d("Documents/letter.txt"), "Dear bank", 10);
    let r = p.run().unwrap();
    assert_eq!((r.copied, r.deleted), (0, 0));
    assert_eq!(p.run().unwrap().copied, 0);
    assert!(!p.l("Spare kept files").exists());
}

#[test]
fn files_already_on_the_laptop_are_matched_or_set_aside() {
    let p = filled();
    write(p.l("Documents/letter.txt"), "Dear bank", 9);
    write(p.l("Documents/tax/2025/return.pdf"), "numbarz", 9);
    write(p.l("Documents/laptop only.txt"), "mine", 9);
    let r = p.run().unwrap();
    assert_eq!(r.copied, 4);
    let kept = tree(&p.l("Spare kept files/Changed on this laptop"));
    assert_eq!(kept.values().collect::<Vec<_>>(), [b"numbarz"]);
    assert_eq!(fs::read(p.l("Documents/laptop only.txt")).unwrap(), b"mine");
    assert_eq!(p.run().unwrap().copied, 0);
}

#[test]
fn work_on_the_laptop_is_left_alone() {
    let p = filled();
    p.run().unwrap();
    write(p.l("Documents/letter.txt"), "typed on the laptop", 5);
    fs::remove_file(p.l("Documents/empty.txt")).unwrap();
    let r = p.run().unwrap();
    // The missing one is put back; the changed one stays, and is offered.
    assert_eq!((r.copied, r.offer.len()), (1, 1));
    assert_eq!(
        fs::read(p.l("Documents/letter.txt")).unwrap(),
        b"typed on the laptop"
    );
    assert!(p.l("Documents/empty.txt").exists());
}

#[test]
fn an_emptied_or_scrambled_folder_stops_and_asks() {
    let mut p = Pair::new();
    for i in 0..60 {
        write(
            p.d(&format!("Documents/{i}.doc")),
            format!("file {i}"),
            1000,
        );
    }
    fs::create_dir_all(p.d("My photos")).unwrap();
    p.run().unwrap();
    let before = tree(&p.l("Documents"));

    // Ransomware: everything scrambled and renamed.
    for i in 0..60 {
        fs::remove_file(p.d(&format!("Documents/{i}.doc"))).unwrap();
        write(p.d(&format!("Documents/{i}.doc.locked")), "gibberish", 1000);
    }
    let Err(Stop::Upheaval(u)) = p.run() else {
        panic!("it should have stopped")
    };
    assert_eq!((u.deleted, u.of), (60, 60));
    assert_eq!(tree(&p.l("Documents")), before);

    // A yes covers it, and the old ones are still kept.
    p.approved = Some(u);
    assert_eq!(p.run().unwrap().deleted, 60);
    assert_eq!(tree(&p.l("Spare kept files/Old versions")).len(), 60);
}

#[test]
fn a_missing_folder_deletes_nothing() {
    let p = filled();
    p.run().unwrap();
    fs::rename(p.d("My photos"), p.d("elsewhere")).unwrap();
    let r = p.run().unwrap();
    assert_eq!(r.deleted, 0);
    assert!(!r.is_complete());
    assert!(r.problems[0].starts_with("My photos: "), "{:?}", r.problems);
    assert_eq!(tree(&p.l("My photos")).len(), 2);
}

#[test]
fn a_file_being_saved_waits_for_next_time() {
    let p = filled();
    write(p.d("Documents/now.txt"), "half a sen", 0);
    let r = p.run().unwrap();
    assert_eq!(r.waiting, ["now.txt"]);
    assert!(r.is_complete());
    write(p.d("Documents/now.txt"), "half a sentence", 60);
    assert_eq!(p.run().unwrap().copied, 1);
    p.same();
}

#[test]
fn taking_a_folder_off_the_list_leaves_its_copy() {
    let p = filled();
    p.run().unwrap();
    let r = p.run_with(&p.folders()[..1]).unwrap();
    assert_eq!(r.deleted, 0);
    assert_eq!(tree(&p.l("My photos")).len(), 2);
}

fn wait(e: &Engine, what: &str, ok: impl Fn(&spare_core::engine::Snapshot) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !ok(&e.snapshot()) {
        assert!(
            Instant::now() < end,
            "waiting for {what}: {:#?}",
            e.snapshot()
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// The two programs as they really run: pair, choose folders, back up.
#[test]
fn two_engines_pair_and_back_up() {
    let p = filled();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let start = |home: &Path| {
        Engine::start(
            home.join("data"),
            Places::under(home),
            port,
            Box::new(|| {}),
        )
        .unwrap()
    };
    let laptop = start(p.laptop.path());
    laptop.choose(Role::Laptop);
    // On Windows it waits for this before it listens.
    laptop.let_in();
    wait(&laptop, "a code", |s| s.code.is_some());
    let code = laptop.snapshot().code.unwrap();

    let desktop = start(p.desktop.path());
    desktop.choose(Role::Main);
    let at = format!("127.0.0.1:{port}");
    std::thread::sleep(Duration::from_millis(300));

    // Three wrong guesses change the code.
    let wrong = if code == "000000" { "111111" } else { "000000" };
    for _ in 0..3 {
        desktop.pair(at.clone(), wrong.into());
        wait(
            &desktop,
            "a refusal",
            |s| matches!(&s.pairing, Some(Err(e)) if e.contains("code")),
        );
    }
    wait(&laptop, "a new code", |s| {
        s.code.as_ref().is_some_and(|c| *c != code)
    });

    desktop.pair(at, laptop.snapshot().code.unwrap());
    wait(&desktop, "pairing", |s| s.config.peer.is_some());
    wait(&laptop, "pairing", |s| {
        s.config.peer.is_some() && s.code.is_none()
    });

    desktop.set_folders(p.folders());
    wait(&desktop, "a backup", |s| s.config.last.is_some());
    let s = desktop.snapshot().standing(spare_core::now_ms());
    assert_eq!(
        (s.health, s.headline.as_str()),
        (Health::Good, "Everything is backed up")
    );
    wait(&laptop, "the end", |s| {
        s.config.last.is_some() && s.taking.is_none()
    });
    p.same();

    // Both remember each other after a restart, and it runs by itself.
    drop((desktop, laptop));
    std::thread::sleep(Duration::from_millis(700));
    write(p.d("Documents/new.txt"), "new", 100);
    let _laptop = start(p.laptop.path());
    std::thread::sleep(Duration::from_millis(300));
    let _desktop = start(p.desktop.path());
    let end = Instant::now() + Duration::from_secs(20);
    while !p.l("Documents/new.txt").exists() {
        assert!(Instant::now() < end, "no backup after a restart");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The laptop goes to sleep halfway through a film, and comes back.
#[test]
fn a_laptop_that_vanishes_midway_catches_up() {
    let mut p = filled();
    p.run().unwrap();
    let film: Vec<u8> = (0..12_000_000u32).map(|i| (i * 13 % 251) as u8).collect();
    let old = fs::read(p.l("My photos/film.mp4")).unwrap();
    write(p.d("My photos/film.mp4"), &film, 900);
    write(p.d("Documents/small.txt"), "small goes first", 900);

    p.cut_after = Some(6_000_000);
    let Err(Stop::Lost(_)) = p.run() else {
        panic!("the wire should have been cut")
    };
    // The small file made it; the old film is whole and nothing's left over.
    assert!(p.l("Documents/small.txt").exists());
    assert_eq!(fs::read(p.l("My photos/film.mp4")).unwrap(), old);
    assert_eq!(fs::read_dir(p.l("My photos")).unwrap().count(), 2);

    p.cut_after = None;
    assert_eq!(p.run().unwrap().copied, 1);
    p.same();
}

/// A weekend away: files changed, made, deleted and changed on both.
#[test]
fn work_from_a_weekend_away_comes_back() {
    let p = filled();
    write(p.l("Documents/laptop's own.txt"), "here before Spare", 5000);
    write(p.d("Documents/both.txt"), "before", 1000);
    write(p.d("Documents/untouched.txt"), "same", 1000);
    assert!(p.run().unwrap().offer.is_empty());

    write(
        p.l("Documents/letter.txt"),
        "Dear bank, from the beach",
        300,
    );
    write(p.l("My photos/Beach/sand.jpg"), "sand", 300);
    write(p.l("Documents/both.txt"), "laptop version", 300);
    fs::remove_file(p.l("Documents/untouched.txt")).unwrap();
    // Home again, he starts on the desktop and forgets the laptop for days.
    write(p.d("Documents/both.txt"), "desktop version", 200);

    let r = p.run().unwrap();
    let mut got: Vec<_> = r.offer.iter().map(|i| (i.kind, i.path.as_str())).collect();
    got.sort_by_key(|g| g.1);
    assert_eq!(
        got,
        [
            (Kind::New, "Beach/sand.jpg"),
            (Kind::Both, "both.txt"),
            (Kind::Changed, "letter.txt"),
        ]
    );
    // Nothing on the desktop has changed by itself, and asking again gives
    // the same answer.
    assert_eq!(fs::read(p.d("Documents/letter.txt")).unwrap(), b"Dear bank");
    assert_eq!(p.run().unwrap().offer, r.offer);

    let b = p.bring(r.offer);
    assert_eq!((b.came, b.later.len(), b.failed.len()), (3, 0, 0), "{b:?}");
    let read = |f: &str| fs::read_to_string(p.d(f)).unwrap();
    assert_eq!(read("Documents/letter.txt"), "Dear bank, from the beach");
    assert_eq!(read("My photos/Beach/sand.jpg"), "sand");
    assert_eq!(read("Documents/both.txt"), "desktop version");
    assert_eq!(
        read("Documents/both (from the laptop).txt"),
        "laptop version"
    );
    assert_eq!(read("Documents/untouched.txt"), "same");
    assert!(!p.d("Documents/laptop's own.txt").exists());
    let kept = tree(&p.d("Spare kept files/Before bringing back"));
    assert_eq!(kept.values().collect::<Vec<_>>(), [b"Dear bank"]);

    // Settled: only the new neighbour goes over, and nothing's offered.
    let r = p.run().unwrap();
    assert_eq!((r.copied, r.deleted, r.offer.len()), (1, 0, 0), "{r:?}");
    fs::remove_file(p.l("Documents/laptop's own.txt")).unwrap();
    p.same();
}

#[test]
fn versions_not_wanted_arent_offered_again() {
    let p = filled();
    write(p.d("Documents/both.txt"), "before", 1000);
    p.run().unwrap();
    write(p.l("Documents/letter.txt"), "scribble", 300);
    write(p.l("Documents/new.txt"), "scrap", 300);
    write(p.l("Documents/both.txt"), "laptop", 300);
    write(p.d("Documents/both.txt"), "desktop", 200);
    let offer = p.run().unwrap().offer;
    assert_eq!(offer.len(), 3);
    p.visit(|l| bring::leave(l, &offer)).unwrap();
    let r = p.run().unwrap();
    assert_eq!((r.offer.len(), r.left_alone), (0, 1));
    assert_eq!(fs::read(p.l("Documents/letter.txt")).unwrap(), b"scribble");
    // Worked on again, it's offered again.
    write(p.l("Documents/letter.txt"), "a proper letter", 100);
    assert_eq!(p.run().unwrap().offer.len(), 1);
}

#[test]
fn a_file_changed_here_since_the_question_isnt_replaced() {
    let p = filled();
    p.run().unwrap();
    write(p.l("Documents/letter.txt"), "laptop", 300);
    let offer = p.run().unwrap().offer;
    write(p.d("Documents/letter.txt"), "just typed", 100);
    let b = p.bring(offer);
    assert_eq!((b.came, b.later.len()), (0, 1));
    assert_eq!(
        fs::read(p.d("Documents/letter.txt")).unwrap(),
        b"just typed"
    );
    // The backup sets the laptop's aside; then it comes alongside.
    let r = p.run().unwrap();
    assert_eq!(r.offer[0].kind, Kind::Both);
    assert_eq!(p.bring(r.offer).came, 1);
    assert!(p.d("Documents/letter (from the laptop).txt").exists());
}

#[test]
fn a_file_deleted_here_but_worked_on_there_is_offered() {
    let p = filled();
    p.run().unwrap();
    write(p.l("Documents/letter.txt"), "still needed", 300);
    fs::remove_file(p.d("Documents/letter.txt")).unwrap();
    p.run().unwrap();
    let r = p.run().unwrap();
    assert_eq!(r.offer.len(), 1);
    assert_eq!(p.bring(r.offer).came, 1);
    assert_eq!(
        fs::read(p.d("Documents/letter.txt")).unwrap(),
        b"still needed"
    );
    assert_eq!(p.run().unwrap().offer.len(), 0);
}

#[test]
fn a_laptop_cant_put_files_outside_the_folders() {
    let p = filled();
    p.run().unwrap();
    let mut i = Item {
        place: Place::Documents,
        path: "../escaped.txt".into(),
        stat: scan::Stat { size: 1, mtime: 0 },
        kind: Kind::New,
        base: None,
        aside: None,
    };
    assert_eq!(p.bring(vec![i.clone()]).failed.len(), 1);
    // Nor can the desktop be talked into reading one that isn't on the list.
    i.path = "x.txt".into();
    i.kind = Kind::Both;
    i.aside = Some("../data/record".into());
    assert_eq!(p.bring(vec![i]).failed.len(), 1);
    assert!(!p.d("escaped.txt").exists());
}

/// A new PC and an old laptop: everything goes back, and nothing on the
/// laptop is taken as deleted.
#[test]
fn a_new_computer_gets_everything_back() {
    let p = filled();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let start = |home: &Path| {
        Engine::start(
            home.join("data"),
            Places::under(home),
            port,
            Box::new(|| {}),
        )
        .unwrap()
    };
    let at = format!("127.0.0.1:{port}");
    let laptop = start(p.laptop.path());
    laptop.choose(Role::Laptop);
    // On Windows it waits for this before it listens.
    laptop.let_in();
    wait(&laptop, "a code", |s| s.code.is_some());
    let old = start(p.desktop.path());
    old.choose(Role::Main);
    std::thread::sleep(Duration::from_millis(300));
    old.pair(at.clone(), laptop.snapshot().code.unwrap());
    wait(&old, "pairing", |s| s.config.peer.is_some());
    assert!(old.snapshot().config.holding.is_empty());
    let desktop = Folder {
        place: Place::Desktop,
        path: p.d("Desktop"),
    };
    fs::create_dir_all(&desktop.path).unwrap();
    let all: Vec<Folder> = p.folders().into_iter().chain([desktop]).collect();
    old.set_folders(all);
    wait(&old, "a backup", |s| s.config.last.is_some());

    // One weekend of work, asked about and brought back by the engine.
    write(p.l("Documents/letter.txt"), "from the beach", 300);
    wait(&laptop, "something to take home", |s| {
        // Counted every few minutes, and after each backup.
        old.back_up_now();
        s.to_take_home == 1
    });
    wait(&old, "the question", |s| s.config.report.offer.len() == 1);
    assert_eq!(
        old.snapshot().standing(spare_core::now_ms()).headline,
        "You worked on 1 file on the laptop"
    );
    old.bring_back();
    wait(&old, "the letter", |s| {
        s.config.brought.is_some_and(|b| b.1 == 1) && s.progress.is_none()
    });
    assert_eq!(
        fs::read(p.d("Documents/letter.txt")).unwrap(),
        b"from the beach"
    );
    wait(&laptop, "nothing left to take", |s| s.to_take_home == 0);

    // The desktop dies.
    drop(old);
    laptop.unpair();
    let new = Pair::new();
    let pc = start(new.desktop.path());
    pc.choose(Role::Main);
    pc.pair(at, laptop.snapshot().code.unwrap());
    wait(&pc, "pairing", |s| s.config.peer.is_some());
    let h = pc.snapshot().config.holding;
    assert_eq!(h.iter().map(|h| h.1).sum::<u64>(), 5, "{h:?}");
    pc.restore();
    wait(&pc, "a backup after", |s| s.config.last.is_some());
    for f in ["Documents", "My photos"] {
        assert_eq!(tree(&new.d(f)), tree(&p.l(f)), "{f}");
    }
    let s = pc.snapshot();
    assert_eq!((s.config.report.deleted, s.config.report.copied), (0, 0));
    // The empty Desktop is still looked after.
    assert_eq!(s.config.folders.len(), 3);
    assert_eq!(s.standing(spare_core::now_ms()).health, Health::Good);
}

/// What the manual tells people to do: copy an old version from the kept
/// files to its usual folder on the laptop, and the desktop offers it.
#[test]
fn a_kept_file_put_back_on_the_laptop_is_offered() {
    let p = filled();
    p.run().unwrap();
    fs::remove_file(p.d("Documents/letter.txt")).unwrap();
    write(p.d("Documents/tax/2025/return.pdf"), "spoilt", 100);
    p.run().unwrap();
    let old = p.l("Spare kept files/Old versions");
    let day = fs::read_dir(&old).unwrap().next().unwrap().unwrap().path();
    for f in ["letter.txt", "tax/2025/return.pdf"] {
        fs::copy(day.join("Documents").join(f), p.l("Documents").join(f)).unwrap();
    }
    let offer = p.run().unwrap().offer;
    assert_eq!(p.bring(offer).came, 2);
    assert_eq!(fs::read(p.d("Documents/letter.txt")).unwrap(), b"Dear bank");
    let tax = p.d("Documents/tax/2025/return.pdf");
    assert_eq!(fs::read(tax).unwrap(), b"numbers");
}

// ---------------------------------------------------------------- USB drive

/// Plugs in a make-believe drive, and gets it ready.
fn plug_in(p: &Pair, name: &str) -> drive::Found {
    let places = Places::under(p.desktop.path());
    let look = || {
        let mut all = drive::plugged_in(&places).into_iter();
        all.find(|f| f.name == name).unwrap()
    };
    fs::create_dir_all(p.d("USB drives").join(name)).unwrap();
    drive::take(&look(), "dad").unwrap();
    look()
}

fn to_drive(p: &Pair, d: &drive::Found) -> Result<Report, Stop> {
    let go = AtomicBool::new(false);
    drive::back_up(d, &p.folders(), &go, p.approved, &mut |_| {})
}

#[test]
fn a_usb_drive_holds_the_same_files() {
    let p = filled();
    let d = plug_in(&p, "Stick");
    write(d.root.join("holiday.txt"), "not Spare's", 1000);
    let r = to_drive(&p, &d).unwrap();
    assert_eq!((r.copied, r.files, r.is_complete()), (5, 5, true));
    let on = |f: &str| d.folder().join(f);
    for f in ["Documents", "My photos"] {
        assert_eq!(tree(&p.d(f)), tree(&on(f)), "{f}");
    }
    assert_eq!(to_drive(&p, &d).unwrap().copied, 0);

    // What's replaced or deleted is kept.
    write(p.d("Documents/letter.txt"), "Dear bank, again", 500);
    fs::remove_file(p.d("My photos/film.mp4")).unwrap();
    let r = to_drive(&p, &d).unwrap();
    assert_eq!((r.copied, r.deleted), (1, 1));
    let kept = tree(&on("Spare kept files/Old versions"));
    let names: Vec<&str> = kept.keys().map(|k| k.split_once('/').unwrap().1).collect();
    assert_eq!(names, ["Documents/letter.txt", "My photos/film.mp4"]);
    // The rest of the drive is left alone.
    assert_eq!(
        fs::read_to_string(d.root.join("holiday.txt")).unwrap(),
        "not Spare's"
    );
}

#[test]
fn a_copy_spoilt_on_the_drive_is_put_right_and_kept() {
    let p = filled();
    let d = plug_in(&p, "Stick");
    to_drive(&p, &d).unwrap();
    let copy = d.folder().join("Documents/letter.txt");
    write(copy.clone(), "scribble", 10);
    write(d.folder().join("Documents/extra.txt"), "extra", 10);
    let r = to_drive(&p, &d).unwrap();
    assert_eq!((r.copied, r.deleted, r.offer.len()), (1, 0, 0));
    assert_eq!(fs::read_to_string(copy).unwrap(), "Dear bank");
    let kept = tree(&d.folder().join("Spare kept files/Changed on this drive"));
    assert_eq!(kept.values().next().unwrap(), b"scribble");
    assert!(d.folder().join("Documents/extra.txt").exists());
    // Nothing came the other way.
    assert!(!p.d("Documents/extra.txt").exists());
}

#[test]
fn a_big_change_stops_the_drive_too() {
    let p = filled();
    let d = plug_in(&p, "Stick");
    to_drive(&p, &d).unwrap();
    for f in ["Documents", "My photos"] {
        fs::remove_dir_all(p.d(f)).unwrap();
        fs::create_dir_all(p.d(f)).unwrap();
    }
    assert!(matches!(to_drive(&p, &d), Err(Stop::Upheaval(_))));
    assert_eq!(tree(&d.folder().join("Documents")).len(), 3);
}

#[test]
fn a_drive_from_an_old_computer_loses_nothing() {
    let old = filled();
    let d = plug_in(&old, "Stick");
    to_drive(&old, &d).unwrap();
    // A new computer, with one letter in common and nothing else.
    let new = Pair::new();
    write(new.d("Documents/letter.txt"), "Dear bank", 1000);
    fs::create_dir_all(new.d("My photos")).unwrap();
    let mark = drive::take(&d, "the new one").unwrap();
    assert_ne!(Some(&mark), d.mark.as_ref());
    let d = drive::Found {
        mark: Some(mark),
        ..d
    };
    let r = to_drive(&new, &d).unwrap();
    assert_eq!((r.copied, r.deleted), (0, 0));
    assert_eq!(tree(&d.folder().join("My photos")).len(), 2);
}

#[test]
fn a_damaged_record_on_the_drive_only_costs_time() {
    let p = filled();
    let d = plug_in(&p, "Stick");
    to_drive(&p, &d).unwrap();
    let rec = d.folder().join(".spare/record.jsonl");
    let mut b = fs::read(&rec).unwrap();
    let n = b.len();
    b[n / 2..].fill(0xff);
    fs::write(&rec, b).unwrap();
    let r = to_drive(&p, &d).unwrap();
    assert_eq!((r.copied, r.deleted, r.is_complete()), (0, 0, true));
    assert!(!d.folder().join("Spare kept files").exists());
}

#[test]
fn a_file_too_big_for_the_drive_is_named() {
    let p = filled();
    let mut d = plug_in(&p, "Stick");
    d.biggest = 1_000_000;
    let r = to_drive(&p, &d).unwrap();
    assert_eq!((r.copied, r.no_room_for), (4, 0));
    assert!(r.problems[0].starts_with("film.mp4"), "{r:?}");
}

/// The desktop's engine by itself, its laptop away.
fn desktop_alone(p: &Pair) -> Engine {
    let dir = p.d("data");
    let mut c = Config::load(&dir).unwrap();
    c.role = Some(Role::Main);
    c.folders = p.folders();
    c.peer = Some(Peer {
        name: "LAPTOP".into(),
        key: secure::new_keys().public,
        addr: None,
    });
    c.save(&dir).unwrap();
    let port = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = port.local_addr().unwrap().port();
    Engine::start(dir, Places::under(p.desktop.path()), port, Box::new(|| {})).unwrap()
}

#[test]
fn the_engine_copies_to_a_drive_without_the_laptop() {
    let p = filled();
    fs::create_dir_all(p.d("USB drives/Stick")).unwrap();
    let e = desktop_alone(&p);
    let found = drive::plugged_in(e.places()).remove(0);
    e.use_drive(&found).unwrap();
    let last = |s: &spare_core::engine::Snapshot| s.config.drive.as_ref().and_then(|d| d.last);
    wait(&e, "the drive", |s| last(s).is_some());
    let copies = found.folder().join("Documents");
    assert_eq!(tree(&copies), tree(&p.d("Documents")));

    // Unplugged, then back under another letter: the same drive.
    fs::rename(p.d("USB drives/Stick"), p.d("elsewhere")).unwrap();
    write(p.d("Documents/new.txt"), "new", 100);
    e.back_up_now();
    wait(&e, "it to go", |s| s.drive_at.is_none());
    fs::create_dir_all(p.d("USB drives/Another")).unwrap();
    fs::rename(p.d("elsewhere"), p.d("USB drives/Z")).unwrap();
    e.back_up_now();
    let copy = p.d("USB drives/Z/Spare backup/Documents/new.txt");
    wait(&e, "the new file", |_| copy.exists());
    // Another drive is never written to unasked.
    assert!(tree(&p.d("USB drives/Another")).is_empty());
}

#[test]
fn a_drive_waits_while_files_are_being_put_back() {
    let p = filled();
    let d = plug_in(&p, "Stick");
    to_drive(&p, &d).unwrap();
    let e = desktop_alone(&p);
    e.restore();
    e.use_drive(&d).unwrap();
    e.set_folders(p.folders());
    wait(&e, "the drive to be seen", |s| s.drive_at.is_some());
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(e.snapshot().config.drive.unwrap().last, None);
}

/// Windows won't move a folder that's in use, so there it can't be pretended.
#[cfg(not(windows))]
#[test]
fn a_drive_pulled_out_midway_carries_on_later() {
    let p = filled();
    let d = plug_in(&p, "Stick");
    let go = AtomicBool::new(false);
    let mut out = false;
    let r = drive::back_up(&d, &p.folders(), &go, None, &mut |x| {
        if matches!(x, spare_core::sender::Progress::Copying { .. }) && !out {
            out = true;
            fs::rename(&d.root, p.d("pocket")).unwrap();
        }
    });
    assert!(
        matches!(&r, Err(Stop::Lost(e)) if e.kind() == std::io::ErrorKind::NotFound),
        "{r:?}"
    );
    // On a real computer nothing's left where the drive was.
    let _ = fs::remove_dir_all(&d.root);
    fs::rename(p.d("pocket"), &d.root).unwrap();
    assert!(to_drive(&p, &d).unwrap().is_complete());
    assert_eq!(tree(&p.d("My photos")), tree(&d.folder().join("My photos")));
}
