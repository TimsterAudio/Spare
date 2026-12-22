//! Listing and hashing files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Suffix of a file still arriving on the laptop.
pub const PART: &str = ".spare-part";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stat {
    pub size: u64,
    pub mtime: i64,
}

impl Stat {
    pub fn of(m: &Metadata) -> Stat {
        Stat {
            size: m.len(),
            mtime: m.modified().map(to_ms).unwrap_or(0),
        }
    }
}

pub fn to_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}

pub fn from_ms(ms: i64) -> SystemTime {
    if ms >= 0 {
        UNIX_EPOCH + Duration::from_millis(ms as u64)
    } else {
        UNIX_EPOCH - Duration::from_millis(ms.unsigned_abs())
    }
}

/// How paths are matched: Windows sees `Letter.doc` and `letter.doc` as one.
pub fn fold(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

pub fn full(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split('/'));
    p
}

/// Files that are Windows' or a program's own housekeeping, not anyone's work.
fn is_junk(name: &str) -> bool {
    let n = name.to_lowercase();
    matches!(
        n.as_str(),
        "spare.lnk"
            | "desktop.ini"
            | "thumbs.db"
            | ".ds_store"
            | "$recycle.bin"
            | "system volume information"
    ) || n.starts_with("~$")
        || n.starts_with(".~lock.")
        || n.ends_with(PART)
}

/// A OneDrive file that isn't on this computer: reading it would download it.
#[cfg(windows)]
fn is_online_only(m: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    m.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(windows))]
fn is_online_only(_: &Metadata) -> bool {
    false
}

/// What's in a folder.
#[derive(Debug, Default)]
pub struct Scan {
    pub files: BTreeMap<String, Stat>,
    /// Files only in OneDrive's cloud, left alone.
    pub online_only: BTreeSet<String>,
    /// Folders (`path/`) and files that couldn't be read. What's in them is
    /// unknown, so nothing under them counts as deleted.
    pub unread: Vec<String>,
}

impl Scan {
    /// True if `path` is really gone, not just unseen this time.
    pub fn knows(&self, path: &str) -> bool {
        !self.online_only.contains(path)
            && !self.unread.iter().any(|u| {
                let u = u.trim_end_matches('/');
                path.strip_prefix(u)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
    }
}

/// Lists the files under `root`. Links and junctions aren't followed. `skip`
/// is left out whole. Fails only if `root` itself can't be read.
pub fn scan(root: &Path, skip: &[PathBuf], tick: &mut dyn FnMut()) -> io::Result<Scan> {
    let mut out = Scan::default();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        tick();
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if prefix.is_empty() => return Err(e),
            Err(_) => {
                out.unread.push(prefix);
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                if prefix.is_empty() {
                    return Err(io::Error::other("the folder couldn't be listed"));
                }
                out.unread.push(prefix.clone());
                break;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if is_junk(name) {
                continue;
            }
            let rel = format!("{prefix}{name}");
            // Not followed, so a link shows up as a link.
            let Ok(m) = entry.metadata() else {
                out.unread.push(rel);
                continue;
            };
            if m.is_dir() {
                if !skip.contains(&entry.path()) {
                    stack.push((entry.path(), format!("{rel}/")));
                }
            } else if m.is_file() {
                if is_online_only(&m) {
                    out.online_only.insert(rel);
                } else {
                    out.files.insert(rel, Stat::of(&m));
                }
            }
        }
    }
    Ok(out)
}

pub fn hex(h: impl AsRef<[u8]>) -> String {
    h.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_file(path: &Path, tick: &mut dyn FnMut()) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut b = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            return Ok(hex(h.finalize()));
        }
        h.update(&b[..n]);
        tick();
    }
}
