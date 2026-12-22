//! What the two computers say to each other once connected.

use serde::{Deserialize, Serialize};

use crate::scan::Stat;

pub const VERSION: u32 = 2;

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
            Place::Home(p) | Place::Elsewhere(p) => p.rsplit('/').next().unwrap_or(p).to_string(),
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
    /// The laptop's own version, if it was changed there and nobody has said
    /// what to do about it yet.
    pub worked_on: Option<Stat>,
}

/// A file on the laptop that didn't come from the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loose {
    pub path: String,
    pub stat: Stat,
    /// Made since this folder's first backup, not there all along.
    pub new: bool,
}

/// The laptop's version of a file changed on both computers, set aside when
/// the desktop's took its place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aside {
    pub place: Place,
    pub path: String,
    /// Where it is, inside the laptop's kept files.
    pub at: String,
    pub stat: Stat,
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
    /// What is held altogether? For a new or repaired desktop.
    Holding,
    /// Send me your version of a file: the one in its place, or one set
    /// aside.
    Get {
        place: Place,
        path: String,
        aside: Option<String>,
    },
    /// Don't offer this version again: it's been brought back, or isn't
    /// wanted.
    Settled {
        place: Place,
        path: String,
        aside: Option<String>,
    },
    /// Which versions are set aside and not settled?
    Asides,
    /// Start the records afresh. Files stay where they are.
    Forget,
    /// Still here, just busy. Needs no answer.
    Busy,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Hello {
        version: u32,
        name: String,
        free: u64,
    },
    List {
        files: Vec<Entry>,
        loose: Vec<Loose>,
    },
    /// Each place, with its files and bytes.
    Holding(Vec<(Place, u64, u64)>),
    /// A file asked for; its data follows, then `GotEnd`.
    Got(Stat),
    /// Its hash, or `None` if it changed on the way.
    GotEnd(Option<String>),
    Asides(Vec<Aside>),
    Hash(Option<String>),
    Done,
    /// This one file couldn't be done, and why.
    No(String),
    /// No room for it.
    Full,
    Busy,
}
