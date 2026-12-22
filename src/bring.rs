//! Bringing files back from the laptop to the desktop: work done on it while
//! it was away, or everything, for a new or repaired desktop.
//!
//! Only ever done when the person at the desktop says so. Nothing here is
//! simply overwritten: what a file replaces goes to `Spare kept files/Before
//! bringing back`, and a file changed on both computers comes back beside
//! the desktop's own, as `Letter (from the laptop).doc`.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::proto::{Ask, Held, Place, Reply};
use crate::scan::{self, full, Stat};
use crate::secure::{Link, Message};
use crate::sender::{answer, odd, Folder, Progress, Stop};
use crate::vault::{self, plain, RESERVE};

/// The shelf for what's replaced on the desktop.
pub const SHELF: &str = "Before bringing back";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Changed on the laptop only.
    Changed,
    /// Made on the laptop.
    New,
    /// Changed on both computers.
    Both,
    /// Gone from this computer: a new or repaired one.
    Missing,
}

/// A file that could come back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub place: Place,
    pub path: String,
    /// The laptop's version.
    pub stat: Stat,
    pub kind: Kind,
    /// For [`Kind::Changed`], the desktop's file as it was then.
    pub base: Option<Stat>,
    /// For [`Kind::Both`], where the laptop set its version aside.
    pub aside: Option<String>,
}

/// How it went.
#[derive(Debug, Default)]
pub struct Brought {
    pub came: u64,
    /// This computer's file has changed in the meantime: a backup makes these
    /// [`Kind::Both`], and then they can come.
    pub later: Vec<Item>,
    pub failed: Vec<(Item, String)>,
}

/// What a desktop with nothing of its own yet should fetch.
pub fn missing(link: &mut Link, folders: &[Folder]) -> Result<Vec<Item>, Stop> {
    let mut out = Vec::new();
    for f in folders {
        link.send(&Ask::List(f.place.clone()))?;
        let (files, loose) = match answer(link)? {
            Reply::List { files, loose } => (files, loose),
            Reply::No(why) => {
                return Err(Stop::Lost(io::Error::other(why)));
            }
            r => return odd(r),
        };
        let sent = files
            .into_iter()
            .filter(|e| e.held != Held::Missing)
            .map(|e| {
                let stat = e.worked_on.unwrap_or(Stat {
                    size: e.size,
                    mtime: e.mtime,
                });
                (e.path, stat)
            });
        let made = loose
            .into_iter()
            .filter(|l| l.new)
            .map(|l| (l.path, l.stat));
        for (path, stat) in sent.chain(made) {
            if !full(&f.path, &path).exists() {
                out.push(Item {
                    place: f.place.clone(),
                    path,
                    stat,
                    kind: Kind::Missing,
                    base: None,
                    aside: None,
                });
            }
        }
    }
    // Letters before films, as with backups.
    out.sort_by_key(|i| i.stat.size);
    Ok(out)
}

/// Tells the laptop these versions aren't wanted, so they aren't offered
/// again.
pub fn leave(link: &mut Link, items: &[Item]) -> Result<(), Stop> {
    for i in items {
        link.send(&Ask::Settled {
            place: i.place.clone(),
            path: i.path.clone(),
            aside: i.aside.clone(),
        })?;
        match answer(link)? {
            // One that's gone since needs no settling.
            Reply::Done | Reply::No(_) => {}
            r => return odd(r),
        }
    }
    Ok(())
}

pub struct Bringer<'a> {
    pub link: &'a mut Link,
    pub cancel: &'a AtomicBool,
    pub progress: &'a mut dyn FnMut(Progress),
    /// This computer's `Spare kept files`.
    pub kept: PathBuf,
}

impl Bringer<'_> {
    pub fn run(&mut self, folders: &[Folder], items: Vec<Item>) -> Result<Brought, Stop> {
        let mut out = Brought::default();
        let of_files = items.len() as u64;
        let of_bytes = items.iter().map(|i| i.stat.size).sum();
        let mut bytes = 0;
        for (n, i) in items.into_iter().enumerate() {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
            (self.progress)(Progress::Bringing {
                name: i.path.clone(),
                files: n as u64,
                of_files,
                bytes,
                of_bytes,
            });
            bytes += i.stat.size;
            // A folder that's been taken off the list is no longer Spare's.
            let Some(f) = folders.iter().find(|f| f.place == i.place) else {
                continue;
            };
            match self.one(&f.path, &i)? {
                Ok(true) => out.came += 1,
                Ok(false) if i.kind == Kind::Missing => {}
                Ok(false) => out.later.push(i),
                Err(why) => out.failed.push((i, why)),
            }
        }
        let today = chrono::Local::now().date_naive();
        vault::clear_old(&self.kept.join(SHELF), today);
        Ok(out)
    }

    /// Brings one file. `Ok(false)` means this computer's own has changed, so
    /// it was left.
    fn one(&mut self, root: &Path, i: &Item) -> Result<Result<bool, String>, Stop> {
        // The laptop's word isn't taken for where a file goes.
        if vault::check(&i.path).is_err() {
            return Ok(Err("it has a name Windows can't use".into()));
        }
        if i.kind != Kind::Missing && !root.is_dir() {
            return Ok(Err("its folder can't be found".into()));
        }
        let mut dest = full(root, &i.path);
        if i.kind == Kind::Both {
            dest = vault::free_name(&from_the_laptop(&dest));
        }
        let was = stat(&dest);
        let expected = match i.kind {
            Kind::Changed => i.base,
            _ => None,
        };
        if was != expected {
            return Ok(Ok(false));
        }
        if fs4::available_space(root.ancestors().find(|a| a.is_dir()).unwrap_or(root))
            .is_ok_and(|free| free < i.stat.size.saturating_add(RESERVE))
        {
            return Ok(Err("there isn't room for it on this computer".into()));
        }

        self.link.send(&Ask::Get {
            place: i.place.clone(),
            path: i.path.clone(),
            aside: i.aside.clone(),
        })?;
        let sent = match answer(self.link)? {
            Reply::Got(s) => s,
            Reply::No(why) => return Ok(Err(format!("{why} (on the laptop)"))),
            r => return odd(r),
        };
        let mut part = dest.clone().into_os_string();
        part.push(scan::PART);
        let part = PathBuf::from(part);
        let got = self.receive(&part);
        let placed = match got {
            Ok(Ok(hash)) => place(&part, &dest, was, sent, i, &self.kept).map(|s| (s, hash)),
            Ok(Err(why)) => Err(why),
            Err(e) => {
                let _ = fs::remove_file(&part);
                return Err(e);
            }
        };
        let (now, hash) = match placed {
            Ok(x) => x,
            Err(why) => {
                let _ = fs::remove_file(&part);
                return Ok(Err(why));
            }
        };
        // Both computers now have the same: say so, or it'd be sent again.
        self.link.send(&match &i.aside {
            Some(_) => Ask::Settled {
                place: i.place.clone(),
                path: i.path.clone(),
                aside: i.aside.clone(),
            },
            None => Ask::Adopt {
                place: i.place.clone(),
                path: i.path.clone(),
                size: now.size,
                mtime: now.mtime,
                hash,
            },
        })?;
        match answer(self.link)? {
            Reply::Done | Reply::No(_) => Ok(Ok(true)),
            r => odd(r),
        }
    }

    /// Takes a file's data into `part`. Gives its hash once it's all there.
    fn receive(&mut self, part: &Path) -> Result<Result<String, String>, Stop> {
        let made = part
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|_| File::create(part));
        let mut file = made.map_err(|e| plain(&e));
        let mut hash = Sha256::new();
        loop {
            match self.link.hear::<Reply>()? {
                Message::Data(b) => {
                    // After a failure the rest is let go by.
                    if let Ok(f) = &mut file {
                        hash.update(&b);
                        if let Err(e) = f.write_all(&b) {
                            file = Err(plain(&e));
                        }
                    }
                }
                Message::Text(Reply::Busy) => {}
                Message::Text(Reply::GotEnd(h)) => {
                    let ours = scan::hex(hash.finalize());
                    return Ok(match (file, h) {
                        (Err(why), _) => Err(why),
                        (_, None) => Err("it changed while being copied".into()),
                        (_, Some(h)) if h != ours => Err("it didn't arrive in one piece".into()),
                        // Closed here, so it can be moved into place.
                        (Ok(f), Some(h)) => {
                            drop(f);
                            Ok(h)
                        }
                    });
                }
                Message::Text(r) => return odd(r),
            }
        }
    }
}

/// Puts an arrived file in its place, keeping what was there.
fn place(
    part: &Path,
    dest: &Path,
    was: Option<Stat>,
    sent: Stat,
    i: &Item,
    kept: &Path,
) -> Result<Stat, String> {
    let _ = File::options()
        .write(true)
        .open(part)
        .and_then(|f| f.set_modified(scan::from_ms(sent.mtime)));
    if stat(dest) != was {
        return Err("it was changed on this computer just then".into());
    }
    let mut old = None;
    if was.is_some() {
        let today = chrono::Local::now().date_naive();
        old = vault::keep(&kept.join(SHELF), today, &i.place, &i.path, dest, false)
            .map_err(|e| plain(&e))?;
    }
    if let Err(e) = fs::rename(part, dest) {
        if let Some(o) = old {
            let _ = fs::rename(o, dest);
        }
        return Err(plain(&e));
    }
    stat(dest).ok_or_else(|| "it's gone".into())
}

fn stat(p: &Path) -> Option<Stat> {
    fs::symlink_metadata(p).ok().map(|m| Stat::of(&m))
}

/// `Letter (from the laptop).doc`
fn from_the_laptop(p: &Path) -> PathBuf {
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let name = match p.extension() {
        Some(e) => format!("{stem} (from the laptop).{}", e.to_string_lossy()),
        None => format!("{stem} (from the laptop)"),
    };
    p.with_file_name(name)
}
