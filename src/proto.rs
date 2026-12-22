//! What the two computers say to each other once connected.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

/// A file this big waits for the laptop's go-ahead before it's sent.
pub const BIG: u64 = 1024 * 1024;

/// A protected folder, named so the laptop can put it in its own matching
/// place rather than at the desktop's path.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Place {
    Desktop,
    Documents,
    Pictures,
    Music,
    Videos,
    Downloads,
    /// A folder inside the user's own, by its path from there.
    Home(String),
    /// A folder from anywhere else (another drive), by a name of its own.
    Elsewhere(String),
}

impl Place {
    /// What people call it.
    pub fn label(&self) -> String {
        match self {
            Place::Desktop => "Desktop".into(),
            Place::Documents => "Documents".into(),
            Place::Pictures => "Pictures".into(),
            Place::Music => "Music".into(),
            Place::Videos => "Videos".into(),
            Place::Downloads => "Downloads".into(),
            Place::Home(p) | Place::Elsewhere(p) => {
                p.rsplit('/').next().unwrap_or(p).to_string()
            }
        }
    }

    /// A unique key for the laptop's records.
    pub fn key(&self) -> String {
        match self {
            Place::Home(p) => format!("home/{p}"),
            Place::Elsewhere(p) => format!("elsewhere/{p}"),
            p => p.label(),
        }
    }
}

/// How the laptop's copy of a file compares with what it was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Held {
    Same,
    /// Someone changed it on the laptop.
    Changed,
    /// It's gone from the laptop.
    Missing,
}

/// A file the laptop was sent, as it was on the desktop then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub hash: String,
    pub held: Held,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Ask {
    Hello {
        version: u32,
        name: String,
    },
    /// What do you hold for this folder?
    List(Place),
    /// The hash of a file that was on the laptop already.
    Hash {
        place: Place,
        path: String,
    },
    /// That file is the same as the desktop's: count it as sent.
    Adopt {
        place: Place,
        path: String,
        size: u64,
        mtime: i64,
        hash: String,
    },
    /// Same contents, new time.
    Touch {
        place: Place,
        path: String,
        mtime: i64,
    },
    /// A file; its data follows, then `PutEnd`. A [`BIG`] one is answered
    /// first, and only sent if the answer is `Done`.
    Put {
        place: Place,
        path: String,
        size: u64,
        mtime: i64,
    },
    /// The file's hash, or `None` if it changed while being read.
    PutEnd(Option<String>),
    Delete {
        place: Place,
        path: String,
    },
    /// The backup is over.
    Finish {
        complete: bool,
        files: u64,
        bytes: u64,
    },
    /// Still here, just busy. Needs no answer.
    Busy,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Hello { version: u32, name: String, free: u64 },
    List {
        files: Vec<Entry>,
        /// Files in the folder that didn't come from the desktop: path, size.
        loose: Vec<(String, u64)>,
    },
    Hash(Option<String>),
    Done,
    /// This one file couldn't be done, and why.
    No(String),
    /// No room for it.
    Full,
    Busy,
}
