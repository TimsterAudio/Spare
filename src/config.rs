//! What Spare remembers on each computer.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bring::Item;
use crate::drive::Mark;
use crate::proto::Place;
use crate::secure;
use crate::sender::{Folder, Report};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// The computer whose files are protected.
    Main,
    /// The computer that keeps the spare copy.
    Laptop,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub key: Vec<u8>,
    /// Where it was last found (`address:port`).
    #[serde(default)]
    pub addr: Option<String>,
}

/// The USB drive that holds a copy too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drive {
    pub mark: Mark,
    pub name: String,
    /// When it was chosen, and last brought up to date (ms since 1970).
    pub since: i64,
    pub last: Option<i64>,
    pub report: Report,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub role: Option<Role>,
    pub private: Vec<u8>,
    pub public: Vec<u8>,
    pub peer: Option<Peer>,
    pub folders: Vec<Folder>,
    /// When a backup last ran to its end (ms since 1970).
    pub last: Option<i64>,
    /// How it went.
    pub report: Report,
    /// Files to bring back from the laptop, once it's there.
    pub bring: Vec<Item>,
    /// Files not wanted back, for the laptop to be told of.
    pub leave: Vec<Item>,
    /// When files last came back, and how many.
    pub brought: Option<(i64, u64)>,
    /// What the laptop held already when a new main computer was paired with
    /// it: each place, its files and bytes.
    pub holding: Vec<(Place, u64, u64)>,
    /// Everything is being put back on this computer. No backup runs until
    /// it's done, or what's still missing would look deleted.
    pub restoring: bool,
    /// The laptop is to forget what it was sent before.
    pub afresh: bool,
    /// The days a backup ran, `YYYY-MM-DD`, newest last.
    pub days: Vec<String>,
    /// A second copy, on a USB drive.
    pub drive: Option<Drive>,
    /// The version of the program that's been installed.
    pub installed: Option<String>,
    /// Windows' firewall has been asked to let Spare through (the laptop).
    pub let_in: bool,
}

/// Where Spare keeps its own files.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("SPARE_HOME") {
        Some(h) => Path::new(&h).join("Spare data"),
        None => dirs::data_local_dir().unwrap_or_default().join("Spare"),
    }
}

impl Config {
    /// Loads the settings, making this computer's keys the first time.
    pub fn load(dir: &Path) -> io::Result<Config> {
        let file = dir.join("spare.json");
        let mut c: Config = match std::fs::read(&file) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(c) => c,
                Err(_) => {
                    // Damaged: keep it to look at, and start again.
                    let _ = std::fs::rename(&file, dir.join("spare-damaged.json"));
                    Config::default()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e),
        };
        if c.private.is_empty() {
            let k = secure::new_keys();
            c.private = k.private;
            c.public = k.public;
            c.save(dir)?;
        }
        Ok(c)
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("spare.json.new");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, dir.join("spare.json"))
    }

    /// The laptop can listen without Windows asking about it in its own way.
    pub fn may_listen(&self) -> bool {
        self.let_in || !cfg!(windows) || std::env::var_os("SPARE_HOME").is_some()
    }

    pub fn keys(&self) -> secure::Keys {
        secure::Keys {
            private: self.private.clone(),
            public: self.public.clone(),
        }
    }
}

/// This computer's name, as people know it.
pub fn computer_name() -> String {
    if let Ok(n) = std::env::var("SPARE_NAME") {
        return n;
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "This computer".into())
}
