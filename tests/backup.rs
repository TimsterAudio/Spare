//! Whole backups between a pretend desktop and a pretend laptop.

use std::collections::BTreeMap;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use spare_core::config::Role;
use spare_core::engine::{Engine, Health};
use spare_core::proto::Place;
use spare_core::sender::{hello, Folder, Report, Sender, Stop, Upheaval};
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
        let r = Sender {
            link: &mut link,
            cancel: &AtomicBool::new(false),
            progress: &mut |_| {},
            approved: self.approved,
        }
        .run(folders);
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
    // The missing one is put back; the changed one stays.
    assert_eq!((r.copied, r.left_alone), (1, 1));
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
