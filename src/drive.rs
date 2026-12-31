//! A USB drive that holds a second copy, beside the laptop's.
//!
//! The drive is looked after just as the laptop is, by a
//! [`Vault`](crate::vault::Vault) in a folder of its own, so nothing there is
//! overwritten or deleted outright either. The two sides of the backup simply
//! both run on this computer. Nothing outside that folder is touched, and
//! nothing ever comes back from the drive by itself.

use std::fs;
use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sender::{hello, Folder, Progress, Report, Sender, Stop, To, Upheaval};
use crate::vault::{Places, Vault};
use crate::{receiver, scan, secure};

/// The folder on the drive that everything goes in.
pub const FOLDER: &str = "Spare backup";
/// Inside that, Spare's own records. No protected folder can have this name.
const OWN: &str = ".spare";

/// Tells one drive from another, as its letter can change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark {
    pub id: String,
    /// The computer whose files it holds.
    pub owner: String,
}

/// A drive that's plugged in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub root: PathBuf,
    pub name: String,
    pub free: u64,
    /// The biggest file it can take.
    pub biggest: u64,
    pub mark: Option<Mark>,
}

impl Found {
    pub fn folder(&self) -> PathBuf {
        self.root.join(FOLDER)
    }
}

fn mark_file(root: &Path) -> PathBuf {
    root.join(FOLDER).join(OWN).join("drive.json")
}

fn read_mark(root: &Path) -> Option<Mark> {
    let m: Mark = serde_json::from_slice(&fs::read(mark_file(root)).ok()?).ok()?;
    (!m.id.is_empty()).then_some(m)
}

/// True for a folder inside a drive's copies, which mustn't be copied again.
pub fn is_inside(dir: &Path) -> bool {
    dir.ancestors()
        .any(|d| d.join(OWN).join("drive.json").is_file())
}

/// The USB drives plugged in now.
pub fn plugged_in(places: &Places) -> Vec<Found> {
    let drives = match &places.pretend_drives {
        Some(d) => pretend(d),
        None => imp::drives(),
    };
    drives
        .into_iter()
        .map(|(root, name, biggest)| Found {
            free: fs4::available_space(&root).unwrap_or(0),
            mark: read_mark(&root),
            root,
            name,
            biggest,
        })
        .collect()
}

/// The drive with this mark, if it's plugged in.
pub fn find(places: &Places, id: &str) -> Option<Found> {
    plugged_in(places)
        .into_iter()
        .find(|f| f.mark.as_ref().is_some_and(|m| m.id == id))
}

/// For trying Spare out: each folder in `dir` is a drive.
fn pretend(dir: &Path) -> Vec<(PathBuf, String, u64)> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (e.path(), name, u64::MAX)
        })
        .collect();
    v.sort();
    v
}

/// Gets a drive ready to hold `owner`'s files, and gives its mark. What's on
/// it already stays. If that's another computer's copy, or an old one of this
/// computer's from before it was set up again, the records start afresh: what
/// that computer had and this one doesn't must not look deleted.
pub fn take(found: &Found, owner: &str) -> io::Result<Mark> {
    if let Some(m) = &found.mark {
        if m.owner == owner {
            return Ok(m.clone());
        }
    }
    let own = found.folder().join(OWN);
    fs::create_dir_all(&own)?;
    imp::hide(&own);
    Vault::on_drive(&found.folder(), found.biggest)?.forget()?;
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).map_err(|e| io::Error::other(e.to_string()))?;
    let mark = Mark {
        id: scan::hex(id),
        owner: owner.into(),
    };
    let tmp = own.join("drive.new");
    fs::write(&tmp, serde_json::to_vec(&mark)?)?;
    fs::File::options().write(true).open(&tmp)?.sync_all()?;
    fs::rename(tmp, mark_file(&found.root))?;
    Ok(mark)
}

/// Where a drive's own records are, inside its folder.
pub(crate) fn record(folder: &Path) -> PathBuf {
    folder.join(OWN).join("record.jsonl")
}

/// Says a drive was pulled out part way.
fn unplugged() -> Stop {
    Stop::Lost(io::Error::new(io::ErrorKind::NotFound, "unplugged"))
}

/// Brings the drive's copies up to date.
pub fn back_up(
    found: &Found,
    folders: &[Folder],
    cancel: &AtomicBool,
    approved: Option<Upheaval>,
    progress: &mut dyn FnMut(Progress),
) -> Result<Report, Stop> {
    let there = || read_mark(&found.root) == found.mark;
    let mut vault = Vault::on_drive(&found.folder(), found.biggest)?;
    // The two sides talk as two computers would, without leaving this one.
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let a = TcpStream::connect(l.local_addr()?)?;
    let (mut b, from) = l.accept()?;
    if from != a.local_addr()? {
        return Err(io::Error::other("someone else called").into());
    }
    let (mine, its) = (secure::new_keys(), secure::new_keys());
    let (my_key, its_key) = (mine.public.clone(), its.public.clone());
    let stop = AtomicBool::new(false);
    let over = AtomicBool::new(false);
    let r = std::thread::scope(|sc| {
        sc.spawn(move || -> io::Result<()> {
            secure::greet(&mut b)?;
            let mut link = secure::talk_as_laptop(b, &its, &my_key)?;
            receiver::serve(&mut link, &mut vault, "", &mut |_| {})
        });
        sc.spawn(|| {
            let mut n = 0u32;
            while !over.load(Ordering::Relaxed) {
                n += 1;
                // Pulled out: no use trying every file that's left.
                if cancel.load(Ordering::Relaxed) || (n.is_multiple_of(20) && !there()) {
                    stop.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let r = secure::talk_as_desktop(a, &mine, &its_key)
            .map_err(Stop::from)
            .and_then(|mut link| {
                hello(&mut link, "")?;
                Sender {
                    link: &mut link,
                    to: To::Drive,
                    cancel: &stop,
                    progress,
                    approved,
                }
                .run(folders)
            });
        over.store(true, Ordering::Relaxed);
        r
    });
    match r {
        Err(Stop::Upheaval(u)) => Err(Stop::Upheaval(u)),
        _ if cancel.load(Ordering::Relaxed) => Err(Stop::Cancelled),
        _ if !there() => Err(unplugged()),
        r => r,
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SetThreadErrorMode, SEM_FAILCRITICALERRORS,
    };
    use windows_sys::Win32::System::Ioctl::*;
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// The biggest file an old-style (FAT32) drive can hold.
    const FAT_LIMIT: u64 = u32::MAX as u64;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn text(w: &[u16]) -> String {
        let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        String::from_utf16_lossy(&w[..n])
    }

    /// Each USB drive's root, name, and the biggest file it takes.
    pub fn drives() -> Vec<(PathBuf, String, u64)> {
        // An empty card reader is no reason for Windows to put up a message.
        let mut before = 0;
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut before) };
        let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let all = unsafe { GetLogicalDrives() };
        let found = (0..26u8)
            .filter(|i| all & (1 << i) != 0)
            .map(|i| format!("{}:", (b'A' + i) as char))
            .filter(|d| !d.eq_ignore_ascii_case(&windows) && is_usb(d))
            .filter_map(|d| {
                let root = format!("{d}\\");
                let (mut label, mut kind) = ([0u16; 261], [0u16; 261]);
                let ok = unsafe {
                    GetVolumeInformationW(
                        wide(&root).as_ptr(),
                        label.as_mut_ptr(),
                        label.len() as u32,
                        null_mut(),
                        null_mut(),
                        null_mut(),
                        kind.as_mut_ptr(),
                        kind.len() as u32,
                    )
                };
                // No card in it, or still locked.
                if ok == 0 {
                    return None;
                }
                let label = text(&label);
                let name = if label.is_empty() {
                    "USB drive"
                } else {
                    &label
                };
                let biggest = if matches!(text(&kind).as_str(), "FAT32" | "FAT") {
                    FAT_LIMIT
                } else {
                    u64::MAX
                };
                Some((PathBuf::from(&root), format!("{name} ({d})"), biggest))
            })
            .collect();
        unsafe { SetThreadErrorMode(before, null_mut()) };
        found
    }

    /// USB sticks call themselves removable. Bigger USB disks call themselves
    /// fixed, so what they're plugged into is asked as well.
    fn is_usb(drive: &str) -> bool {
        match unsafe { GetDriveTypeW(wide(&format!("{drive}\\")).as_ptr()) } {
            DRIVE_REMOVABLE => true,
            DRIVE_FIXED => unsafe {
                let h = CreateFileW(
                    wide(&format!("\\\\.\\{drive}")).as_ptr(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                );
                if h == INVALID_HANDLE_VALUE {
                    return false;
                }
                let ask = STORAGE_PROPERTY_QUERY {
                    PropertyId: StorageDeviceProperty,
                    QueryType: PropertyStandardQuery,
                    AdditionalParameters: [0],
                };
                // Room for the names that follow it; only the start is read.
                let mut out = [0u64; 128];
                let mut n = 0u32;
                let ok = DeviceIoControl(
                    h,
                    IOCTL_STORAGE_QUERY_PROPERTY,
                    (&ask as *const STORAGE_PROPERTY_QUERY).cast(),
                    std::mem::size_of_val(&ask) as u32,
                    out.as_mut_ptr().cast(),
                    std::mem::size_of_val(&out) as u32,
                    &mut n,
                    null_mut(),
                );
                CloseHandle(h);
                let d = &*out.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>();
                ok != 0
                    && n as usize >= std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>()
                    && d.BusType == BusTypeUsb
            },
            _ => false,
        }
    }

    pub fn hide(dir: &Path) {
        let w: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        unsafe { SetFileAttributesW(w.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    pub fn drives() -> Vec<(PathBuf, String, u64)> {
        Vec::new()
    }

    pub fn hide(_: &Path) {}
}
