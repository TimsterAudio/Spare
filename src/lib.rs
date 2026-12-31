//! Spare's core: everything that doesn't need a window.
//!
//! The same program runs on both computers. The **desktop** ([`sender`])
//! looks for the **laptop** ([`receiver`]) on the local network ([`find`]),
//! connects over an encrypted link ([`secure`]) and copies what changed. The
//! copy goes one way, except when the person at the desktop asks for work
//! done on the laptop to be brought back ([`bring`]). What the laptop holds, and the old versions it keeps, are
//! in [`vault`]. A USB drive can hold a second copy, kept the same way
//! ([`drive`]). [`engine`] runs it all on background threads and gives the
//! window a [`engine::Snapshot`] to draw.

pub mod bring;
pub mod config;
pub mod drive;
pub mod engine;
pub mod find;
pub mod proto;
pub mod receiver;
pub mod scan;
pub mod secure;
pub mod sender;
pub mod vault;

/// The port the laptop listens on, for both finding (UDP) and copying (TCP).
pub const PORT: u16 = 47625;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Days a replaced or deleted file is kept on the laptop.
pub const KEEP_DAYS: i64 = 60;
