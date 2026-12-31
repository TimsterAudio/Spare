//! The desktop's side of a backup: works out what changed and sends it.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bring::{Item, Kind as Made};
use crate::proto::{Ask, Entry, Held, Loose, Place, Reply, BIG, VERSION};
use crate::receiver::TICK;
use crate::scan::{self, fold, full, Stat};
use crate::secure::{Link, Message, CHUNK};
use crate::vault::plain;

/// Files in flight before waiting to hear about them.
const AHEAD: usize = 32;
/// A file saved this recently may still be being written.
const SETTLE_MS: i64 = 3000;

/// A folder to protect: where it is here, and its place on the laptop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub place: Place,
    pub path: PathBuf,
}

/// More changed or vanished than looks like a person's doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upheaval {
    pub changed: usize,
    pub deleted: usize,
    /// Of this many files on the laptop.
    pub of: usize,
}

impl Upheaval {
    /// True if the numbers call for asking first. A handful of files is
    /// always fine; so is a small share of a big collection.
    fn is_worrying(&self) -> bool {
        let n = self.changed + self.deleted;
        (n >= 40 && n * 4 >= self.of) || (self.deleted >= 5 && self.deleted == self.of) || n >= 5000
    }

    /// True if saying yes to `self` covers `now` too: about the same, as a
    /// few more files may have changed since.
    fn covers(&self, now: &Upheaval) -> bool {
        let near = |ok: usize, n: usize| n <= ok + ok / 5 + 10;
        near(self.changed, now.changed) && near(self.deleted, now.deleted)
    }
}

/// How a backup went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    /// Everything protected, copied now or before.
    pub files: u64,
    pub bytes: u64,
    pub copied: u64,
    pub copied_bytes: u64,
    pub deleted: u64,
    /// Open in a program, or being saved just then: they go next time.
    pub waiting: Vec<String>,
    /// Changed on the laptop and not here, and settled to stay so.
    pub left_alone: u64,
    /// Only in OneDrive's cloud, not on this computer.
    pub online_only: u64,
    /// What went wrong, in words.
    pub problems: Vec<String>,
    /// Bytes that didn't fit on the laptop.
    pub no_room_for: u64,
    /// Files made or changed on the laptop, waiting for a word on whether to
    /// bring them back.
    pub offer: Vec<Item>,
}

impl Report {
    pub fn is_complete(&self) -> bool {
        self.problems.is_empty() && self.no_room_for == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Looking for changes in a folder.
    Checking(String),
    Copying {
        name: String,
        files: u64,
        of_files: u64,
        bytes: u64,
        of_bytes: u64,
    },
    /// Files coming back from the laptop.
    Bringing {
        name: String,
        files: u64,
        of_files: u64,
        bytes: u64,
        of_bytes: u64,
    },
}

#[derive(Debug)]
pub enum Stop {
    /// The connection went, or was never good.
    Lost(io::Error),
    /// Asked to stop.
    Cancelled,
    /// Too much changed at once: ask the person.
    Upheaval(Upheaval),
    /// The laptop has a different version of Spare.
    Version { laptop_is_newer: bool },
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Stop::Lost(e)
    }
}

/// What the laptop says on connecting.
#[derive(Clone, Debug)]
pub struct Welcome {
    pub name: String,
    pub free: u64,
}

pub(crate) fn answer(link: &mut Link) -> io::Result<Reply> {
    loop {
        match link.hear::<Reply>()? {
            Message::Text(Reply::Busy) => {}
            Message::Text(r) => return Ok(r),
            Message::Data(_) => return Err(io::Error::other("an answer that makes no sense")),
        }
    }
}

pub(crate) fn odd<T>(_: Reply) -> Result<T, Stop> {
    Err(Stop::Lost(io::Error::other(
        "an answer that makes no sense",
    )))
}

pub fn hello(link: &mut Link, name: &str) -> Result<Welcome, Stop> {
    link.send(&Ask::Hello {
        version: VERSION,
        name: name.into(),
    })?;
    match answer(link)? {
        Reply::Hello {
            version,
            name,
            free,
        } if version == VERSION => Ok(Welcome { name, free }),
        Reply::Hello { version, .. } => Err(Stop::Version {
            laptop_is_newer: version > VERSION,
        }),
        r => odd(r),
    }
}

struct Job {
    place: Place,
    root: PathBuf,
    path: String,
    stat: Stat,
    kind: Kind,
}

enum Kind {
    /// Send it. With a hash, only if its contents really differ from that.
    Send { unless: Option<String> },
    /// It's on the laptop already, by the look of it: compare first.
    Compare,
}

/// Work done on the laptop's say-so later.
struct Sent {
    path: String,
    stat: Stat,
}

/// What the copies are going to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    /// Someone may work on the files there, so theirs are left and offered.
    Laptop,
    /// Only a copy: anything that differs is put right (and kept).
    Drive,
}

impl To {
    fn name(self) -> &'static str {
        match self {
            To::Laptop => "on the laptop",
            To::Drive => "on the USB drive",
        }
    }
}

pub struct Sender<'a> {
    pub link: &'a mut Link,
    pub to: To,
    pub cancel: &'a AtomicBool,
    pub progress: &'a mut dyn FnMut(Progress),
    /// An upheaval the person said yes to.
    pub approved: Option<Upheaval>,
}

impl Sender<'_> {
    fn check_cancel(&self) -> Result<(), Stop> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(Stop::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Runs one backup of `folders`, after [`hello`].
    pub fn run(&mut self, folders: &[Folder]) -> Result<Report, Stop> {
        let on = self.to.name();
        let mut report = Report::default();
        let mut jobs = Vec::new();
        let mut deletes = Vec::new();
        let mut up = Upheaval::default();
        // Folders inside other chosen folders are covered once, by their own.
        let skip: Vec<PathBuf> = folders.iter().map(|f| f.path.clone()).collect();

        for f in folders {
            self.check_cancel()?;
            let label = f.place.label();
            (self.progress)(Progress::Checking(label.clone()));
            let here = match scan::scan(&f.path, &skip, &mut alive(self.link)) {
                Ok(s) => s,
                Err(_) => {
                    // A missing folder is never taken as "delete it all".
                    report
                        .problems
                        .push(format!("{label}: the folder can't be found or opened"));
                    continue;
                }
            };
            self.link.send(&Ask::List(f.place.clone()))?;
            let (files, loose) = match answer(self.link)? {
                Reply::List { files, loose } => (files, loose),
                Reply::No(why) => {
                    report.problems.push(format!("{label}: {why} ({on})"));
                    continue;
                }
                r => return odd(r),
            };
            report.online_only += here.online_only.len() as u64;
            for u in &here.unread {
                report.problems.push(format!(
                    "{label}: {} can't be opened",
                    u.trim_end_matches('/')
                ));
            }
            up.of += files.len();
            let mut there: HashMap<String, Entry> =
                files.into_iter().map(|e| (fold(&e.path), e)).collect();
            let mut loose: HashMap<String, Loose> =
                loose.into_iter().map(|l| (fold(&l.path), l)).collect();

            for (path, stat) in &here.files {
                report.files += 1;
                report.bytes += stat.size;
                let kind = match there.remove(&fold(path)) {
                    Some(e) => {
                        let same = e.size == stat.size && e.mtime == stat.mtime;
                        match e.held {
                            Held::Same if same => continue,
                            Held::Changed if same && self.to == To::Laptop => {
                                match e.worked_on {
                                    Some(now) => report.offer.push(Item {
                                        place: f.place.clone(),
                                        path: path.clone(),
                                        stat: now,
                                        kind: Made::Changed,
                                        base: Some(*stat),
                                        aside: None,
                                    }),
                                    None => report.left_alone += 1,
                                }
                                continue;
                            }
                            Held::Changed if same => Kind::Send { unless: None },
                            Held::Missing => Kind::Send { unless: None },
                            held => {
                                up.changed += 1;
                                Kind::Send {
                                    unless: (held == Held::Same && e.size == stat.size)
                                        .then_some(e.hash),
                                }
                            }
                        }
                    }
                    None if loose
                        .remove(&fold(path))
                        .is_some_and(|l| l.stat.size == stat.size) =>
                    {
                        Kind::Compare
                    }
                    None => Kind::Send { unless: None },
                };
                if (0..SETTLE_MS).contains(&(crate::now_ms() - stat.mtime)) {
                    report.waiting.push(path.clone());
                    continue;
                }
                jobs.push(Job {
                    place: f.place.clone(),
                    root: f.path.clone(),
                    path: path.clone(),
                    stat: *stat,
                    kind,
                });
            }
            loose.retain(|_, l| self.to == To::Laptop && l.new && here.knows(&l.path));
            for l in loose.into_values() {
                report.offer.push(Item {
                    place: f.place.clone(),
                    path: l.path,
                    stat: l.stat,
                    kind: Made::New,
                    base: None,
                    aside: None,
                });
            }
            for e in there.into_values() {
                if here.knows(&e.path) {
                    up.deleted += 1;
                    deletes.push((f.place.clone(), e.path));
                }
            }
        }

        if up.is_worrying() && !self.approved.is_some_and(|a| a.covers(&up)) {
            return Err(Stop::Upheaval(up));
        }

        for (place, path) in deletes {
            self.check_cancel()?;
            self.link.send(&Ask::Delete {
                place,
                path: path.clone(),
            })?;
            match answer(self.link)? {
                Reply::Done => report.deleted += 1,
                Reply::No(why) => report.problems.push(format!("{path}: {why} ({on})")),
                r => return odd(r),
            }
        }

        // Small files first: years of letters are safe before the first film.
        jobs.sort_by_key(|j| j.stat.size);
        self.copy(jobs, &mut report)?;

        if self.to == To::Laptop {
            self.link.send(&Ask::Asides)?;
            match answer(self.link)? {
                Reply::Asides(a) => report.offer.extend(
                    a.into_iter()
                        .filter(|a| folders.iter().any(|f| f.place == a.place))
                        .map(|a| Item {
                            place: a.place,
                            path: a.path,
                            stat: a.stat,
                            kind: Made::Both,
                            base: None,
                            aside: Some(a.at),
                        }),
                ),
                r => return odd(r),
            }
        }

        self.link.send(&Ask::Finish {
            complete: report.is_complete(),
            files: report.files,
            bytes: report.bytes,
        })?;
        match answer(self.link)? {
            Reply::Done => Ok(report),
            r => odd(r),
        }
    }

    fn copy(&mut self, jobs: Vec<Job>, report: &mut Report) -> Result<(), Stop> {
        let on = self.to.name();
        let of_files = jobs.len() as u64;
        let of_bytes: u64 = jobs.iter().map(|j| j.stat.size).sum();
        let (mut files, mut bytes) = (0u64, 0u64);
        let mut flying: VecDeque<Sent> = VecDeque::new();
        let mut last_shown: Option<Instant> = None;
        for job in jobs {
            self.check_cancel()?;
            if last_shown.is_none_or(|t| t.elapsed().as_millis() > 100) {
                last_shown = Some(Instant::now());
                (self.progress)(Progress::Copying {
                    name: job.path.clone(),
                    files,
                    of_files,
                    bytes,
                    of_bytes,
                });
            }
            files += 1;
            let file = full(&job.root, &job.path);
            // The laptop has run out: everything left is at least as big.
            if report.no_room_for > 0 {
                report.no_room_for += job.stat.size;
                continue;
            }
            let compare_with = match &job.kind {
                Kind::Send { unless } => unless.clone(),
                Kind::Compare => {
                    self.land(&mut flying, 0, report)?;
                    self.link.send(&Ask::Hash {
                        place: job.place.clone(),
                        path: job.path.clone(),
                    })?;
                    match answer(self.link)? {
                        Reply::Hash(h) => h,
                        r => return odd(r),
                    }
                }
            };
            if let Some(theirs) = compare_with {
                let ours = match scan::hash_file(&file, &mut alive(self.link)) {
                    Ok(h) => h,
                    Err(e) => {
                        unreadable(report, &job.path, &e);
                        continue;
                    }
                };
                if ours == theirs {
                    self.land(&mut flying, 0, report)?;
                    let (place, path) = (job.place, job.path.clone());
                    let Stat { size, mtime } = job.stat;
                    self.link.send(&match job.kind {
                        Kind::Compare => Ask::Adopt {
                            place,
                            path,
                            size,
                            mtime,
                            hash: ours,
                        },
                        Kind::Send { .. } => Ask::Touch { place, path, mtime },
                    })?;
                    bytes += size;
                    match answer(self.link)? {
                        Reply::Done => {}
                        Reply::No(why) => {
                            report.problems.push(format!("{}: {why}", job.path));
                        }
                        r => return odd(r),
                    }
                    continue;
                }
            }

            // Opened before the laptop is told, so a locked file costs nothing.
            let mut f = match File::open(&file) {
                Ok(f) => f,
                Err(e) => {
                    unreadable(report, &job.path, &e);
                    continue;
                }
            };
            self.link.text(&Ask::Put {
                place: job.place.clone(),
                path: job.path.clone(),
                size: job.stat.size,
                mtime: job.stat.mtime,
            })?;
            if job.stat.size >= BIG {
                self.land(&mut flying, 0, report)?;
                self.link.flush()?;
                match answer(self.link)? {
                    Reply::Done => {}
                    Reply::Full => {
                        report.no_room_for += job.stat.size;
                        continue;
                    }
                    Reply::No(why) => {
                        report.problems.push(format!("{}: {why} ({on})", job.path));
                        continue;
                    }
                    r => return odd(r),
                }
            }
            let mut hash = Sha256::new();
            let mut buf = vec![0u8; CHUNK];
            let mut got = 0u64;
            let mut good = true;
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        hash.update(&buf[..n]);
                        got += n as u64;
                        bytes += n as u64;
                        self.link.data(&buf[..n])?;
                        // Still growing, such as a recording: leave it for now.
                        if got > job.stat.size {
                            break;
                        }
                    }
                    Err(_) => {
                        good = false;
                        break;
                    }
                }
                if last_shown.is_none_or(|t| t.elapsed().as_millis() > 100) {
                    last_shown = Some(Instant::now());
                    (self.progress)(Progress::Copying {
                        name: job.path.clone(),
                        files,
                        of_files,
                        bytes,
                        of_bytes,
                    });
                    self.check_cancel()?;
                }
            }
            good &= f.metadata().is_ok_and(|m| Stat::of(&m) == job.stat) && got == job.stat.size;
            self.link
                .text(&Ask::PutEnd(good.then(|| scan::hex(hash.finalize()))))?;
            flying.push_back(Sent {
                path: job.path,
                stat: if good {
                    job.stat
                } else {
                    Stat { size: 0, mtime: -1 }
                },
            });
            let limit = if job.stat.size >= BIG { 0 } else { AHEAD };
            self.land(&mut flying, limit, report)?;
        }
        self.land(&mut flying, 0, report)
    }

    /// Hears back about files sent, until no more than `limit` are unheard of.
    fn land(
        &mut self,
        flying: &mut VecDeque<Sent>,
        limit: usize,
        report: &mut Report,
    ) -> Result<(), Stop> {
        if flying.len() <= limit {
            return Ok(());
        }
        let on = self.to.name();
        self.link.flush()?;
        while flying.len() > limit / 2 {
            let Some(s) = flying.pop_front() else { break };
            match answer(self.link)? {
                Reply::Done => {
                    report.copied += 1;
                    report.copied_bytes += s.stat.size;
                }
                Reply::No(_) if s.stat.mtime == -1 => report.waiting.push(s.path),
                Reply::No(why) => report.problems.push(format!("{}: {why} ({on})", s.path)),
                Reply::Full => report.no_room_for += s.stat.size.max(1),
                r => return odd(r),
            }
        }
        Ok(())
    }
}

/// A file that can't be read right now: open elsewhere is normal, and it
/// goes next time.
fn unreadable(report: &mut Report, path: &str, e: &io::Error) {
    let locked = cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33));
    match e.kind() {
        // Deleted since the folder was listed.
        io::ErrorKind::NotFound => {}
        _ if locked => report.waiting.push(path.into()),
        _ => report.problems.push(format!("{path}: {}", plain(e))),
    }
}

fn alive(link: &mut Link) -> impl FnMut() + '_ {
    let mut last = Instant::now();
    move || {
        if last.elapsed() > TICK {
            last = Instant::now();
            let _ = link.send(&Ask::Busy);
        }
    }
}
