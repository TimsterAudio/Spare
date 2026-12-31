//! What the laptop holds: the copies in their usual folders, a record of
//! what was sent, and the files kept back from being lost.
//!
//! Nothing is ever simply overwritten or deleted. A file that is replaced or
//! deleted goes to `Spare kept files/Old versions/<date>` for
//! [`KEEP_DAYS`](crate::KEEP_DAYS) days. A file that someone changed *on the
//! laptop* goes to `Spare kept files/Changed on this laptop`, and stays.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::proto::{Aside, Entry, Held, Loose, Place};
use crate::scan::{self, fold, full, Stat};
use crate::KEEP_DAYS;

/// Room always left free on the laptop.
pub const RESERVE: u64 = 2 * 1024 * 1024 * 1024;
/// Room left on a USB drive, which has nothing else to do.
const DRIVE_RESERVE: u64 = 100 * 1024 * 1024;
/// On a USB drive, a big file is forced out this often as it arrives, so the
/// wait at its end is never long enough to look like a fault.
const DRIVE_FLUSH: u64 = 32 * 1024 * 1024;

pub const KEPT: &str = "Spare kept files";
const OLD: &str = "Old versions";
const CHANGED: &str = "Changed on this laptop";
const CHANGED_ON_DRIVE: &str = "Changed on this drive";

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
    /// For trying Spare out: a folder whose folders stand for USB drives.
    pub pretend_drives: Option<PathBuf>,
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
            pretend_drives: None,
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
            pretend_drives: Some(home.join("USB drives")),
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
    /// A version made on the laptop that's been settled: brought back
    /// another way, or not wanted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<Stat>,
}

/// One line of the record: a file sent, or forgotten.
#[derive(Serialize, Deserialize)]
struct Line {
    k: String,
    p: String,
    s: Option<Sent>,
    /// Something else to note, in place of a file sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x: Option<Note>,
}

#[derive(Clone, Serialize, Deserialize)]
enum Note {
    /// This place has had its first backup begun.
    Seen(Place),
    /// This file was the laptop's own all along.
    Own,
    Aside(Aside),
    /// The version set aside here has been dealt with.
    AsideSettled,
}

/// The files sent for each place, by folded path. Every change is appended
/// to a file at once, so stopping suddenly loses nothing; the file is
/// tidied when it's next opened.
struct Record {
    file: PathBuf,
    out: Option<File>,
    places: HashMap<String, BTreeMap<String, (String, Sent)>>,
    seen: BTreeMap<String, Place>,
    /// The laptop's own files, by place and folded path.
    own: HashMap<String, HashSet<String>>,
    asides: BTreeMap<String, Aside>,
}

impl Record {
    /// Reads the record. It's tidied each time if `always`, or only when
    /// there's a good deal to clear, to spare a USB drive the writing.
    fn open(file: PathBuf, always: bool) -> io::Result<Record> {
        let mut r = Record {
            file,
            out: None,
            places: HashMap::new(),
            seen: BTreeMap::new(),
            own: HashMap::new(),
            asides: BTreeMap::new(),
        };
        let (mut lines, mut whole) = (0, false);
        match File::open(&r.file) {
            Ok(f) => {
                let mut f = BufReader::new(f);
                let mut line = Vec::new();
                whole = true;
                while f.read_until(b'\n', &mut line)? > 0 {
                    // A half-written or damaged line is skipped: its file is
                    // then found and matched up by its contents.
                    match serde_json::from_slice::<Line>(&line) {
                        Ok(l) => r.take(l),
                        Err(_) => whole = false,
                    }
                    lines += 1;
                    whole &= line.ends_with(b"\n");
                    line.clear();
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if always || !whole || lines > 2 * r.len() + 1000 {
            r.tidy()?;
        }
        Ok(r)
    }

    fn len(&self) -> usize {
        self.places.values().map(BTreeMap::len).sum::<usize>()
            + self.own.values().map(HashSet::len).sum::<usize>()
            + self.asides.len()
            + self.seen.len()
    }

    /// Writes everything afresh, without the history.
    fn tidy(&mut self) -> io::Result<()> {
        self.out = None;
        if let Some(d) = self.file.parent() {
            fs::create_dir_all(d)?;
        }
        let tmp = self.file.with_extension("new");
        let mut w = io::BufWriter::new(File::create(&tmp)?);
        let mut put = |k: &str, p: &str, s: Option<&Sent>, x: Option<Note>| {
            write_line(
                &mut w,
                &Line {
                    k: k.into(),
                    p: p.into(),
                    s: s.cloned(),
                    x,
                },
            )
        };
        for (k, p) in &self.seen {
            put(k, "", None, Some(Note::Seen(p.clone())))?;
        }
        for (k, own) in &self.own {
            for p in own {
                put(k, p, None, Some(Note::Own))?;
            }
        }
        for a in self.asides.values() {
            put(&a.place.key(), &a.at, None, Some(Note::Aside(a.clone())))?;
        }
        for (k, m) in &self.places {
            for (p, s) in m.values() {
                put(k, p, Some(s), None)?;
            }
        }
        w.flush()?;
        w.get_ref().sync_all()?;
        drop(w);
        fs::rename(&tmp, &self.file)?;
        self.out = Some(fs::OpenOptions::new().append(true).open(&self.file)?);
        Ok(())
    }

    fn take(&mut self, l: Line) {
        match (l.x, l.s) {
            (Some(Note::Seen(p)), _) => {
                self.seen.insert(l.k, p);
            }
            (Some(Note::Own), _) => {
                self.own.entry(l.k).or_default().insert(fold(&l.p));
            }
            (Some(Note::Aside(a)), _) => {
                self.asides.insert(l.p, a);
            }
            (Some(Note::AsideSettled), _) => {
                self.asides.remove(&l.p);
            }
            (None, Some(s)) => {
                let f = fold(&l.p);
                if let Some(o) = self.own.get_mut(&l.k) {
                    o.remove(&f);
                }
                self.places.entry(l.k).or_default().insert(f, (l.p, s));
            }
            (None, None) => {
                if let Some(m) = self.places.get_mut(&l.k) {
                    m.remove(&fold(&l.p));
                }
            }
        }
    }

    fn add(&mut self, l: Line) -> io::Result<()> {
        if self.out.is_none() {
            self.out = Some(fs::OpenOptions::new().append(true).open(&self.file)?);
        }
        let mut line = Vec::new();
        write_line(&mut line, &l)?;
        self.out.as_mut().unwrap().write_all(&line)?;
        self.take(l);
        Ok(())
    }

    fn note(&mut self, key: &str, path: &str, x: Note) -> io::Result<()> {
        self.add(Line {
            k: key.into(),
            p: path.into(),
            s: None,
            x: Some(x),
        })
    }

    fn is_own(&self, key: &str, path: &str) -> bool {
        self.own.get(key).is_some_and(|o| o.contains(&fold(path)))
    }

    fn get(&self, key: &str, path: &str) -> Option<&Sent> {
        Some(&self.places.get(key)?.get(&fold(path))?.1)
    }

    fn set(&mut self, key: &str, path: &str, s: Option<Sent>) -> io::Result<()> {
        self.add(Line {
            k: key.into(),
            p: path.into(),
            s,
            x: None,
        })
    }
}

fn write_line(w: &mut impl Write, l: &Line) -> io::Result<()> {
    serde_json::to_writer(&mut *w, l)?;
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
    /// Force it to the disk each time this much has arrived.
    flush_every: Option<u64>,
    flushed: u64,
}

impl Arriving {
    pub fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.hash.update(b);
        self.got += b.len() as u64;
        let Some(f) = &mut self.file else {
            return Err(io::Error::other("not open"));
        };
        f.write_all(b)?;
        if self
            .flush_every
            .is_some_and(|n| self.got - self.flushed >= n)
        {
            self.flushed = self.got;
            f.sync_data()?;
        }
        Ok(())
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
    /// It's on a USB drive, which can be pulled out at any moment.
    drive: bool,
    /// The biggest file that can be held.
    biggest: u64,
}

/// Files sent, and the others in the folder.
pub type Listing = (Vec<Entry>, Vec<Loose>);

type Tick<'a> = &'a mut dyn FnMut();

impl Vault {
    pub fn open(places: Places, record: PathBuf) -> io::Result<Vault> {
        Ok(Vault {
            places,
            record: Record::open(record, true)?,
            today: || Local::now().date_naive(),
            drive: false,
            biggest: u64::MAX,
        })
    }

    /// The one in `folder` on a USB drive.
    pub fn on_drive(folder: &Path, biggest: u64) -> io::Result<Vault> {
        Ok(Vault {
            places: Places::under(folder),
            record: Record::open(crate::drive::record(folder), false)?,
            today: || Local::now().date_naive(),
            drive: true,
            biggest,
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
            let there = found.remove(&fold(&path));
            let now = there.as_ref().map(|t| t.1);
            let held = match there {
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
                worked_on: now.filter(|n| held == Held::Changed && s.settled != Some(*n)),
            });
        }
        if !self.record.seen.contains_key(&key) {
            // The first time: what's here now was the laptop's all along.
            for (p, _) in found.values() {
                self.record.note(&key, p, Note::Own)?;
            }
            self.record.note(&key, "", Note::Seen(place.clone()))?;
        }
        let loose = found
            .into_values()
            .map(|(path, stat)| Loose {
                new: !self.record.is_own(&key, &path),
                path,
                stat,
            })
            .collect();
        Ok((out, loose))
    }

    /// Each place backed up here, with its files and bytes; empty ones too,
    /// so a new desktop goes on protecting them.
    pub fn holding(&self) -> Vec<(Place, u64, u64)> {
        self.record
            .seen
            .iter()
            .map(|(k, place)| {
                let m = self.record.places.get(k);
                let sizes = m.into_iter().flat_map(|m| m.values()).map(|(_, s)| s.size);
                (place.clone(), sizes.clone().count() as u64, sizes.sum())
            })
            .collect()
    }

    pub fn asides(&self) -> Vec<Aside> {
        let kept = self.places.kept();
        self.record
            .asides
            .values()
            .filter(|a| full(&kept, &a.at).is_file())
            .cloned()
            .collect()
    }

    /// How many files were made or changed on this laptop and are yet to go
    /// to the desktop.
    pub fn to_take_home(&mut self) -> usize {
        let places: Vec<Place> = self.record.seen.values().cloned().collect();
        let mut n = self.asides().len();
        for p in places {
            if let Ok((files, loose)) = self.list(&p, &mut || {}) {
                n += files.iter().filter(|e| e.worked_on.is_some()).count();
                n += loose.iter().filter(|l| l.new).count();
            }
        }
        n
    }

    /// Opens the laptop's version of a file, to send to the desktop.
    pub fn open_version(
        &self,
        place: &Place,
        path: &str,
        aside: Option<&str>,
    ) -> io::Result<(File, Stat)> {
        let file = match aside {
            // Only what's on the list, so a path can't be made up.
            Some(at) if self.record.asides.contains_key(at) => full(&self.places.kept(), at),
            Some(_) => return Err(io::ErrorKind::NotFound.into()),
            None => {
                check(path)?;
                full(&self.places.resolve(place)?, path)
            }
        };
        let f = File::open(file)?;
        let m = f.metadata()?;
        if !m.is_file() {
            return Err(io::Error::other("it isn't a file"));
        }
        Ok((f, Stat::of(&m)))
    }

    /// Stops offering a version made on the laptop.
    pub fn settle(
        &mut self,
        place: &Place,
        path: &str,
        aside: Option<&str>,
    ) -> Result<(), Refused> {
        let key = place.key();
        if let Some(at) = aside {
            return Ok(self.record.note(&key, at, Note::AsideSettled)?);
        }
        check(path)?;
        let now = fs::metadata(full(&self.places.resolve(place)?, path))?;
        match self.record.get(&key, path).cloned() {
            Some(mut s) => {
                s.settled = Some(Stat::of(&now));
                Ok(self.record.set(&key, path, Some(s))?)
            }
            None => Ok(self.record.note(&key, path, Note::Own)?),
        }
    }

    /// Forgets what was sent, for a desktop starting afresh. The files stay,
    /// as the laptop's own.
    pub fn forget(&mut self) -> io::Result<()> {
        self.record.places.clear();
        self.record.seen.clear();
        self.record.own.clear();
        self.record.asides.clear();
        self.record.tidy()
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
            settled: None,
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
        if stat.size > self.biggest {
            return Err(Refused::Because(
                "this drive can't take files over 4 GB".into(),
            ));
        }
        let reserve = if self.drive { DRIVE_RESERVE } else { RESERVE };
        while self.free() < stat.size.saturating_add(reserve) {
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
            flush_every: self.drive.then_some(DRIVE_FLUSH),
            flushed: 0,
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
            // first backup; big ones are worth it. On a USB drive they all
            // are: one pulled out too soon could leave a file that looks
            // whole and isn't.
            if self.drive || a.stat.size > 4 * 1024 * 1024 {
                f.sync_all()?;
            }
        }
        if let Ok(m) = fs::symlink_metadata(&dest) {
            if m.is_dir() {
                return Err(Refused::Because("there's a folder with that name".into()));
            }
            let ours = self.is_ours(&key, &a.path, &dest, &m);
            let why = if ours {
                Why::Replaced
            } else {
                Why::ChangedHere
            };
            let to = self.set_aside(&a.place, &a.path, &dest, why)?;
            // Work done on the laptop is remembered, to be offered to the
            // desktop.
            let stat = Stat::of(&m);
            let settled = self
                .record
                .get(&key, &a.path)
                .is_some_and(|s| s.settled == Some(stat));
            if !ours && !settled && !self.record.is_own(&key, &a.path) {
                let kept = self.places.kept();
                if let Some(at) = to.and_then(|t| relative(&kept, &t)) {
                    let aside = Aside {
                        place: a.place.clone(),
                        path: a.path.clone(),
                        at: at.clone(),
                        stat,
                    };
                    self.record.note(&key, &at, Note::Aside(aside))?;
                }
            }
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
            settled: None,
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

    fn set_aside(
        &self,
        place: &Place,
        path: &str,
        file: &Path,
        why: Why,
    ) -> io::Result<Option<PathBuf>> {
        let shelf = match why {
            Why::ChangedHere if self.drive => CHANGED_ON_DRIVE,
            Why::ChangedHere => CHANGED,
            _ => OLD,
        };
        let shelf = self.places.kept().join(shelf);
        // A file saved over and over is kept once a day, as it was first
        // thing; deleted files and the laptop's own are always kept.
        keep(
            &shelf,
            (self.today)(),
            place,
            path,
            file,
            why == Why::Replaced,
        )
    }

    fn drop_oldest_day(&self) -> bool {
        match days(&self.places.kept().join(OLD)).first() {
            Some((_, p)) => remove_tree(p),
            None => false,
        }
    }

    /// Clears old versions past their time.
    pub fn tidy(&self) {
        clear_old(&self.places.kept().join(OLD), (self.today)());
    }
}

/// Moves `file` onto a shelf of the kept files, under the day and its
/// folder. With `once`, a second version in a day is let go instead. Says
/// where it went.
pub fn keep(
    shelf: &Path,
    day: NaiveDate,
    place: &Place,
    path: &str,
    file: &Path,
    once: bool,
) -> io::Result<Option<PathBuf>> {
    let base = shelf.join(day.format("%Y-%m-%d").to_string());
    let base = match place {
        Place::Home(p) | Place::Elsewhere(p) => full(&base, p),
        p => base.join(p.label()),
    };
    let first = full(&base, path);
    if once && first.exists() {
        fs::remove_file(file).or_else(|_| {
            make_writable(file);
            fs::remove_file(file)
        })?;
        return Ok(None);
    }
    let to = free_name(&first);
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    match fs::rename(file, &to) {
        // The kept files are on another drive from this folder.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            fs::copy(file, &to)?;
            fs::remove_file(file)?;
        }
        r => r?,
    }
    Ok(Some(to))
}

/// The days on a shelf, oldest first.
fn days(shelf: &Path) -> Vec<(NaiveDate, PathBuf)> {
    let Ok(entries) = fs::read_dir(shelf) else {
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

/// Clears days past their time from a shelf.
pub fn clear_old(shelf: &Path, today: NaiveDate) {
    let limit = today - chrono::Duration::days(KEEP_DAYS);
    for (d, p) in days(shelf) {
        if d < limit {
            remove_tree(&p);
        }
    }
}

/// `p`, or `p (2)` and so on if that's taken.
pub fn free_name(p: &Path) -> PathBuf {
    let mut to = p.to_path_buf();
    let mut n = 2;
    while to.exists() {
        to = numbered(p, n);
        n += 1;
    }
    to
}

/// `file`'s path from `root`, with `/` between its parts.
fn relative(root: &Path, file: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = file
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect();
    Some(parts?.join("/"))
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
