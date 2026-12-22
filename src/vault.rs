//! What the laptop holds: the copies in their usual folders, a record of
//! what was sent, and the files kept back from being lost.
//!
//! Nothing is ever simply overwritten or deleted. A file that is replaced or
//! deleted goes to `Spare kept files/Old versions/<date>` for
//! [`KEEP_DAYS`](crate::KEEP_DAYS) days. A file that someone changed *on the
//! laptop* goes to `Spare kept files/Changed on this laptop`, and stays.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::proto::{Entry, Held, Place};
use crate::scan::{self, fold, full, Stat};
use crate::KEEP_DAYS;

/// Room always left free on the laptop.
pub const RESERVE: u64 = 2 * 1024 * 1024 * 1024;

pub const KEPT: &str = "Spare kept files";
const OLD: &str = "Old versions";
const CHANGED: &str = "Changed on this laptop";

/// Where this computer keeps each kind of folder.
#[derive(Clone, Debug)]
pub struct Places {
    pub home: PathBuf,
    pub desktop: PathBuf,
    pub documents: PathBuf,
    pub pictures: PathBuf,
    pub music: PathBuf,
    pub videos: PathBuf,
    pub downloads: PathBuf,
}

impl Places {
    /// This computer's own, or a make-believe set under `SPARE_HOME` for
    /// trying Spare out.
    pub fn here() -> Places {
        if let Some(h) = std::env::var_os("SPARE_HOME") {
            return Places::under(Path::new(&h));
        }
        let home = dirs::home_dir().unwrap_or_default();
        let or = |d: Option<PathBuf>, name: &str| d.unwrap_or_else(|| home.join(name));
        Places {
            desktop: or(dirs::desktop_dir(), "Desktop"),
            documents: or(dirs::document_dir(), "Documents"),
            pictures: or(dirs::picture_dir(), "Pictures"),
            music: or(dirs::audio_dir(), "Music"),
            videos: or(dirs::video_dir(), "Videos"),
            downloads: or(dirs::download_dir(), "Downloads"),
            home,
        }
    }

    pub fn under(home: &Path) -> Places {
        Places {
            home: home.into(),
            desktop: home.join("Desktop"),
            documents: home.join("Documents"),
            pictures: home.join("Pictures"),
            music: home.join("Music"),
            videos: home.join("Videos"),
            downloads: home.join("Downloads"),
        }
    }

    pub fn kept(&self) -> PathBuf {
        self.home.join(KEPT)
    }

    /// The folder for `place` on this computer. Refuses names that would
    /// lead outside the user's own folders or into programs' settings.
    pub fn resolve(&self, place: &Place) -> io::Result<PathBuf> {
        Ok(match place {
            Place::Desktop => self.desktop.clone(),
            Place::Documents => self.documents.clone(),
            Place::Pictures => self.pictures.clone(),
            Place::Music => self.music.clone(),
            Place::Videos => self.videos.clone(),
            Place::Downloads => self.downloads.clone(),
            Place::Home(p) | Place::Elsewhere(p) => {
                check(p)?;
                let first = p.split('/').next().unwrap_or("").to_lowercase();
                if first == "appdata" || first.starts_with('.') || first == KEPT.to_lowercase() {
                    return Err(io::Error::other("that folder can't be used"));
                }
                full(&self.home, p)
            }
        })
    }
}

/// Refuses a path that isn't a plain one inside its folder.
pub fn check(rel: &str) -> io::Result<()> {
    let ok = !rel.is_empty()
        && rel.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && !p
                    .chars()
                    .any(|c| matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c < ' ')
        });
    if ok {
        Ok(())
    } else {
        Err(io::Error::other("a name Windows can't use"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Sent {
    size: u64,
    /// The desktop's time for the file.
    mtime: i64,
    hash: String,
    /// The laptop copy's own time, as the disk stored it.
    here: i64,
}

/// One line of the record: a file sent, or forgotten.
#[derive(Serialize, Deserialize)]
struct Line {
    k: String,
    p: String,
    s: Option<Sent>,
}

/// The files sent for each place, by folded path. Every change is appended
/// to a file at once, so stopping suddenly loses nothing; the file is
/// tidied when it's next opened.
struct Record {
    file: PathBuf,
    out: Option<File>,
    places: HashMap<String, BTreeMap<String, (String, Sent)>>,
}

impl Record {
    fn open(file: PathBuf) -> io::Result<Record> {
        let mut places: HashMap<String, BTreeMap<String, (String, Sent)>> = HashMap::new();
        match File::open(&file) {
            Ok(f) => {
                for line in BufReader::new(f).lines() {
                    // A half-written last line is skipped: its file is then
                    // found and matched up by its contents.
                    let Ok(l) = serde_json::from_str::<Line>(&line?) else {
                        continue;
                    };
                    let m = places.entry(l.k).or_default();
                    match l.s {
                        Some(s) => {
                            m.insert(fold(&l.p), (l.p, s));
                        }
                        None => {
                            m.remove(&fold(&l.p));
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(d) = file.parent() {
            fs::create_dir_all(d)?;
        }
        let tmp = file.with_extension("new");
        let mut w = io::BufWriter::new(File::create(&tmp)?);
        for (k, m) in &places {
            for (p, s) in m.values() {
                write_line(&mut w, k, p, Some(s))?;
            }
        }
        w.flush()?;
        drop(w);
        fs::rename(&tmp, &file)?;
        let out = fs::OpenOptions::new().append(true).open(&file)?;
        Ok(Record {
            file,
            out: Some(out),
            places,
        })
    }

    fn get(&self, key: &str, path: &str) -> Option<&Sent> {
        Some(&self.places.get(key)?.get(&fold(path))?.1)
    }

    fn set(&mut self, key: &str, path: &str, s: Option<Sent>) -> io::Result<()> {
        if self.out.is_none() {
            self.out = Some(fs::OpenOptions::new().append(true).open(&self.file)?);
        }
        let mut line = Vec::new();
        write_line(&mut line, key, path, s.as_ref())?;
        self.out.as_mut().unwrap().write_all(&line)?;
        let m = self.places.entry(key.to_string()).or_default();
        match s {
            Some(s) => {
                m.insert(fold(path), (path.to_string(), s));
            }
            None => {
                m.remove(&fold(path));
            }
        }
        Ok(())
    }
}

fn write_line(w: &mut impl Write, k: &str, p: &str, s: Option<&Sent>) -> io::Result<()> {
    let l = Line {
        k: k.into(),
        p: p.into(),
        s: s.cloned(),
    };
    serde_json::to_writer(&mut *w, &l)?;
    w.write_all(b"\n")
}

/// Why a file wasn't stored.
#[derive(Debug)]
pub enum Refused {
    Full,
    Because(String),
}

impl From<io::Error> for Refused {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::StorageFull {
            Refused::Full
        } else {
            Refused::Because(plain(&e))
        }
    }
}

/// An error in words that help.
pub fn plain(e: &io::Error) -> String {
    match (e.kind(), e.raw_os_error()) {
        // Sharing and lock violations on Windows.
        (_, Some(32 | 33)) if cfg!(windows) => "it's open in a program".into(),
        (io::ErrorKind::PermissionDenied, _) => "Windows wouldn't allow it".into(),
        (io::ErrorKind::NotFound, _) => "it's gone".into(),
        _ => e.to_string(),
    }
}

/// A file on its way in, written beside its final place.
pub struct Arriving {
    place: Place,
    path: String,
    stat: Stat,
    part: PathBuf,
    file: Option<File>,
    hash: Sha256,
    got: u64,
}

impl Arriving {
    pub fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.hash.update(b);
        self.got += b.len() as u64;
        match &mut self.file {
            Some(f) => f.write_all(b),
            None => Err(io::Error::other("not open")),
        }
    }
}

impl Drop for Arriving {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = fs::remove_file(&self.part);
        }
    }
}

pub struct Vault {
    places: Places,
    record: Record,
    today: fn() -> NaiveDate,
}

/// Files sent, and the others in the folder (path, size).
pub type Listing = (Vec<Entry>, Vec<(String, u64)>);

type Tick<'a> = &'a mut dyn FnMut();

impl Vault {
    pub fn open(places: Places, record: PathBuf) -> io::Result<Vault> {
        Ok(Vault {
            places,
            record: Record::open(record)?,
            today: || Local::now().date_naive(),
        })
    }

    pub fn free(&self) -> u64 {
        fs4::available_space(&self.places.home).unwrap_or(u64::MAX)
    }

    /// Everything held for a place, and what else is in its folder.
    pub fn list(&mut self, place: &Place, tick: Tick) -> io::Result<Listing> {
        let root = self.places.resolve(place)?;
        fs::create_dir_all(&root)?;
        let found = scan::scan(&root, &[self.places.kept()], tick)?;
        let mut found: HashMap<String, (String, Stat)> = found
            .files
            .into_iter()
            .map(|(p, s)| (fold(&p), (p, s)))
            .collect();
        let key = place.key();
        let sent: Vec<(String, Sent)> = self
            .record
            .places
            .get(&key)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        let mut out = Vec::with_capacity(sent.len());
        for (path, mut s) in sent {
            let held = match found.remove(&fold(&path)) {
                None if full(&root, &path).exists() => Held::Changed,
                None => Held::Missing,
                Some((_, st)) if st.size == s.size && st.mtime == s.here => Held::Same,
                // Only its time moved: look inside before calling it changed.
                Some((_, st))
                    if st.size == s.size
                        && scan::hash_file(&full(&root, &path), tick).ok().as_ref()
                            == Some(&s.hash) =>
                {
                    s.here = st.mtime;
                    self.record.set(&key, &path, Some(s.clone()))?;
                    Held::Same
                }
                Some(_) => Held::Changed,
            };
            out.push(Entry {
                path,
                size: s.size,
                mtime: s.mtime,
                hash: s.hash,
                held,
            });
        }
        let loose = found.into_values().map(|(p, s)| (p, s.size)).collect();
        Ok((out, loose))
    }

    pub fn hash(&self, place: &Place, path: &str, tick: Tick) -> Option<String> {
        check(path).ok()?;
        let root = self.places.resolve(place).ok()?;
        scan::hash_file(&full(&root, path), tick).ok()
    }

    /// Counts a file that was here already as sent.
    pub fn adopt(
        &mut self,
        place: &Place,
        path: &str,
        from: Stat,
        hash: String,
    ) -> Result<(), Refused> {
        check(path)?;
        let m = fs::metadata(full(&self.places.resolve(place)?, path))?;
        if m.len() != from.size {
            return Err(Refused::Because("it changed on the laptop".into()));
        }
        let s = Sent {
            size: from.size,
            mtime: from.mtime,
            hash,
            here: Stat::of(&m).mtime,
        };
        Ok(self.record.set(&place.key(), path, Some(s))?)
    }

    pub fn touch(&mut self, place: &Place, path: &str, mtime: i64) -> Result<(), Refused> {
        check(path)?;
        let key = place.key();
        let Some(mut s) = self.record.get(&key, path).cloned() else {
            return Err(Refused::Because("it isn't on the laptop".into()));
        };
        let file = full(&self.places.resolve(place)?, path);
        let _ = set_mtime(&file, mtime);
        s.mtime = mtime;
        s.here = Stat::of(&fs::metadata(&file)?).mtime;
        Ok(self.record.set(&key, path, Some(s))?)
    }

    /// Starts receiving a file, making room by dropping the oldest kept
    /// versions if need be.
    pub fn begin(&mut self, place: &Place, path: &str, stat: Stat) -> Result<Arriving, Refused> {
        check(path)?;
        while self.free() < stat.size.saturating_add(RESERVE) {
            if !self.drop_oldest_day() {
                return Err(Refused::Full);
            }
        }
        let dest = full(&self.places.resolve(place)?, path);
        if let Some(d) = dest.parent() {
            fs::create_dir_all(d)?;
        }
        let mut part = dest.into_os_string();
        part.push(scan::PART);
        let part = PathBuf::from(part);
        Ok(Arriving {
            place: place.clone(),
            path: path.into(),
            stat,
            file: Some(File::create(&part)?),
            part,
            hash: Sha256::new(),
            got: 0,
        })
    }

    /// Puts a received file in its place, first setting aside what it
    /// replaces.
    pub fn finish(&mut self, mut a: Arriving, hash: &str) -> Result<(), Refused> {
        let got = scan::hex(a.hash.clone().finalize());
        if got != hash || a.got != a.stat.size {
            return Err(Refused::Because("it didn't arrive in one piece".into()));
        }
        let key = a.place.key();
        let root = self.places.resolve(&a.place)?;
        let dest = full(&root, &a.path);
        if let Some(f) = &a.file {
            let _ = f.set_modified(scan::from_ms(a.stat.mtime));
            // Forcing every small file to disk one by one takes minutes on a
            // first backup; big ones are worth it.
            if a.stat.size > 4 * 1024 * 1024 {
                f.sync_all()?;
            }
        }
        if let Ok(m) = fs::symlink_metadata(&dest) {
            if m.is_dir() {
                return Err(Refused::Because("there's a folder with that name".into()));
            }
            let ours = self.is_ours(&key, &a.path, &dest, &m);
            self.set_aside(
                &a.place,
                &a.path,
                &dest,
                if ours {
                    Why::Replaced
                } else {
                    Why::ChangedHere
                },
            )?;
        }
        a.file = None;
        if let Err(e) = fs::rename(&a.part, &dest) {
            let _ = fs::remove_file(&a.part);
            return Err(e.into());
        }
        let here = Stat::of(&fs::metadata(&dest)?).mtime;
        let s = Sent {
            size: a.stat.size,
            mtime: a.stat.mtime,
            hash: got,
            here,
        };
        Ok(self.record.set(&key, &a.path, Some(s))?)
    }

    /// Takes away a file deleted on the desktop. One that was changed on the
    /// laptop stays where it is.
    pub fn delete(&mut self, place: &Place, path: &str) -> Result<(), Refused> {
        check(path)?;
        let key = place.key();
        let root = self.places.resolve(place)?;
        let file = full(&root, path);
        if let Ok(m) = fs::symlink_metadata(&file) {
            if m.is_file() && self.is_ours(&key, path, &file, &m) {
                self.set_aside(place, path, &file, Why::Deleted)?;
                // Folders left empty go too.
                let mut dir = file.parent();
                while let Some(d) = dir.filter(|d| *d != root && d.starts_with(&root)) {
                    if fs::remove_dir(d).is_err() {
                        break;
                    }
                    dir = d.parent();
                }
            }
        }
        Ok(self.record.set(&key, path, None)?)
    }

    /// True if the file is still as the desktop sent it.
    fn is_ours(&self, key: &str, path: &str, file: &Path, m: &fs::Metadata) -> bool {
        let Some(s) = self.record.get(key, path) else {
            return false;
        };
        let st = Stat::of(m);
        st.size == s.size
            && (st.mtime == s.here
                || scan::hash_file(file, &mut || {}).ok().as_ref() == Some(&s.hash))
    }

    fn set_aside(&self, place: &Place, path: &str, file: &Path, why: Why) -> io::Result<()> {
        let day = (self.today)().format("%Y-%m-%d").to_string();
        let kept = self.places.kept();
        let base = match why {
            Why::ChangedHere => kept.join(CHANGED),
            _ => kept.join(OLD),
        }
        .join(day);
        let base = match place {
            Place::Home(p) | Place::Elsewhere(p) => full(&base, p),
            p => base.join(p.label()),
        };
        let first = full(&base, path);
        // A file saved over and over is kept once a day, as it was first
        // thing; deleted files and the laptop's own are always kept.
        if why == Why::Replaced && first.exists() {
            return fs::remove_file(file).or_else(|_| {
                make_writable(file);
                fs::remove_file(file)
            });
        }
        let mut to = first.clone();
        let mut n = 2;
        while to.exists() {
            to = numbered(&first, n);
            n += 1;
        }
        if let Some(d) = to.parent() {
            fs::create_dir_all(d)?;
        }
        match fs::rename(file, &to) {
            // The kept files are on another drive from this folder.
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                fs::copy(file, &to)?;
                fs::remove_file(file)
            }
            r => r,
        }
    }

    fn old_days(&self) -> Vec<(NaiveDate, PathBuf)> {
        let Ok(entries) = fs::read_dir(self.places.kept().join(OLD)) else {
            return Vec::new();
        };
        let mut days: Vec<_> = entries
            .flatten()
            .filter_map(|e| {
                let d = NaiveDate::parse_from_str(e.file_name().to_str()?, "%Y-%m-%d").ok()?;
                Some((d, e.path()))
            })
            .collect();
        days.sort();
        days
    }

    fn drop_oldest_day(&self) -> bool {
        match self.old_days().first() {
            Some((_, p)) => remove_tree(p),
            None => false,
        }
    }

    /// Clears old versions past their time.
    pub fn tidy(&self) {
        let limit = (self.today)() - chrono::Duration::days(KEEP_DAYS);
        for (d, p) in self.old_days() {
            if d < limit {
                remove_tree(&p);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    Replaced,
    Deleted,
    ChangedHere,
}

/// `report (2).doc`
fn numbered(p: &Path, n: u32) -> PathBuf {
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let name = match p.extension() {
        Some(e) => format!("{stem} ({n}).{}", e.to_string_lossy()),
        None => format!("{stem} ({n})"),
    };
    p.with_file_name(name)
}

fn set_mtime(p: &Path, ms: i64) -> io::Result<()> {
    File::options()
        .write(true)
        .open(p)?
        .set_modified(scan::from_ms(ms))
}

#[allow(clippy::permissions_set_readonly_false)]
fn make_writable(p: &Path) {
    if let Ok(m) = fs::metadata(p) {
        let mut perm = m.permissions();
        perm.set_readonly(false);
        let _ = fs::set_permissions(p, perm);
    }
}

/// Removes a day's kept files; read-only ones as well.
fn remove_tree(p: &Path) -> bool {
    if fs::remove_dir_all(p).is_ok() {
        return true;
    }
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => make_writable(&e.path()),
                _ => {}
            }
        }
    }
    fs::remove_dir_all(p).is_ok()
}

/// Copies `r` into an arriving file. For tests and small files.
pub fn pour(a: &mut Arriving, mut r: impl Read) -> io::Result<()> {
    let mut b = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut b)?;
        if n == 0 {
            return Ok(());
        }
        a.write(&b[..n])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn vault() -> (TempDir, Vault) {
        let t = TempDir::new().unwrap();
        let v = Vault::open(Places::under(t.path()), t.path().join("data/record.jsonl")).unwrap();
        (t, v)
    }

    fn send(v: &mut Vault, path: &str, body: &str, mtime: i64) {
        let st = Stat {
            size: body.len() as u64,
            mtime,
        };
        let mut a = v.begin(&Place::Documents, path, st).unwrap();
        pour(&mut a, body.as_bytes()).unwrap();
        v.finish(a, &scan::hex(Sha256::digest(body))).unwrap();
    }

    fn held(v: &mut Vault) -> Vec<(String, Held)> {
        let (l, _) = v.list(&Place::Documents, &mut || {}).unwrap();
        l.into_iter().map(|e| (e.path, e.held)).collect()
    }

    #[test]
    fn keeps_what_it_replaces_and_deletes() {
        let (t, mut v) = vault();
        let day = || NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        v.today = day;
        send(&mut v, "a/letter.txt", "one", 1000);
        send(&mut v, "a/letter.txt", "two", 2000);
        send(&mut v, "a/letter.txt", "three", 3000);
        let old = t
            .path()
            .join("Spare kept files/Old versions/2026-12-22/Documents/a");
        // Kept once a day, as it was first thing.
        assert_eq!(fs::read_to_string(old.join("letter.txt")).unwrap(), "one");
        assert_eq!(fs::read_dir(&old).unwrap().count(), 1);

        v.delete(&Place::Documents, "a/letter.txt").unwrap();
        assert_eq!(
            fs::read_to_string(old.join("letter (2).txt")).unwrap(),
            "three"
        );
        assert!(!t.path().join("Documents/a").exists());
        assert!(t.path().join("Documents").exists());
        assert!(held(&mut v).is_empty());

        v.today = || NaiveDate::from_ymd_opt(2027, 2, 20).unwrap();
        v.tidy();
        assert!(old.exists());
        v.today = || NaiveDate::from_ymd_opt(2027, 2, 21).unwrap();
        v.tidy();
        assert!(!old.exists());
    }

    #[test]
    fn work_done_on_the_laptop_is_never_lost() {
        let (t, mut v) = vault();
        send(&mut v, "x.txt", "sent", 1000);
        send(&mut v, "y.txt", "sent", 1000);
        assert_eq!(held(&mut v)[0].1, Held::Same);
        for f in ["x.txt", "y.txt"] {
            fs::write(t.path().join("Documents").join(f), "laptop work").unwrap();
        }
        assert_eq!(held(&mut v)[0].1, Held::Changed);
        send(&mut v, "x.txt", "newer from desktop", 2000);
        v.delete(&Place::Documents, "y.txt").unwrap();
        // Replaced: set aside. Deleted on the desktop: left alone.
        let mut kept = Vec::new();
        let mut stack = vec![t.path().join("Spare kept files/Changed on this laptop")];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() {
                    stack.push(e.path())
                } else {
                    kept.push(fs::read_to_string(e.path()).unwrap())
                }
            }
        }
        assert_eq!(kept, ["laptop work"]);
        assert_eq!(
            fs::read_to_string(t.path().join("Documents/y.txt")).unwrap(),
            "laptop work"
        );
    }

    #[test]
    fn the_record_survives_reopening_and_a_torn_line() {
        let (t, mut v) = vault();
        send(&mut v, "a.txt", "a", 1000);
        send(&mut v, "b.txt", "b", 1000);
        v.delete(&Place::Documents, "a.txt").unwrap();
        drop(v);
        let rec = t.path().join("data/record.jsonl");
        let mut f = fs::OpenOptions::new().append(true).open(&rec).unwrap();
        f.write_all(b"{\"k\":\"Docu").unwrap();
        drop(f);
        let mut v = Vault::open(Places::under(t.path()), rec).unwrap();
        assert_eq!(held(&mut v), [("b.txt".to_string(), Held::Same)]);
        fs::remove_file(t.path().join("Documents/b.txt")).unwrap();
        assert_eq!(held(&mut v)[0].1, Held::Missing);
    }

    #[test]
    fn refuses_to_leave_its_folders() {
        let (_t, mut v) = vault();
        let st = Stat { size: 1, mtime: 0 };
        for p in [
            "../x",
            "a/../../x",
            "/etc/x",
            "C:/x",
            "a\\b",
            "",
            "a//b",
            "x\0",
        ] {
            assert!(v.begin(&Place::Documents, p, st).is_err(), "{p}");
        }
        for p in ["AppData/Roaming/x", "../x", "Spare kept files"] {
            assert!(v.begin(&Place::Home(p.into()), "f", st).is_err(), "{p}");
        }
    }

    #[test]
    fn a_damaged_file_changes_nothing() {
        let (t, mut v) = vault();
        send(&mut v, "a.txt", "good", 1000);
        let mut a = v
            .begin(&Place::Documents, "a.txt", Stat { size: 3, mtime: 2 })
            .unwrap();
        pour(&mut a, &b"bad"[..]).unwrap();
        assert!(v.finish(a, "not its hash").is_err());
        let d = t.path().join("Documents");
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "good");
        assert_eq!(fs::read_dir(d).unwrap().count(), 1);
    }
}
