//! The laptop's side of a backup: answers the desktop and hands files to the
//! [`Vault`](crate::vault::Vault).

use std::fs::File;
use std::io::{self, Read};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::proto::{Ask, Reply, BIG, VERSION};
use crate::scan::{self, Stat};
use crate::secure::{Link, Message, CHUNK};
use crate::vault::{plain, Arriving, Refused, Vault};

/// How often a busy computer says it's still there.
pub const TICK: Duration = Duration::from_secs(5);

/// What happened, for the laptop's window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A file went back to the desktop.
    Sent,
    Started {
        name: String,
    },
    Copied {
        path: String,
    },
    Finished {
        complete: bool,
        files: u64,
        bytes: u64,
    },
}

/// Serves one connection until the desktop hangs up.
pub fn serve(
    link: &mut Link,
    vault: &mut Vault,
    name: &str,
    on: &mut dyn FnMut(Event),
) -> io::Result<()> {
    let mut arriving: Option<Result<Arriving, Refused>> = None;
    loop {
        let ask = match link.hear::<Ask>() {
            Ok(Message::Text(a)) => a,
            Ok(Message::Data(b)) => {
                // Once a file has failed, the rest of it is let go by.
                if let Some(Ok(a)) = &mut arriving {
                    if let Err(e) = a.write(&b) {
                        arriving = Some(Err(e.into()));
                    }
                }
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let reply = match ask {
            Ask::Busy => continue,
            Ask::Put {
                place,
                path,
                size,
                mtime,
            } => {
                let begun = vault.begin(&place, &path, Stat { size, mtime });
                if size >= BIG {
                    let reply = match begun {
                        Ok(a) => {
                            arriving = Some(Ok(a));
                            on(Event::Copied { path });
                            Reply::Done
                        }
                        Err(e) => done(Err(e)),
                    };
                    link.send(&reply)?;
                } else {
                    arriving = Some(begun);
                    on(Event::Copied { path });
                }
                continue;
            }
            Ask::PutEnd(hash) => match (arriving.take(), hash) {
                (Some(Ok(a)), Some(h)) => done(vault.finish(a, &h)),
                (Some(Err(r)), _) => done(Err(r)),
                (_, None) => Reply::No("it changed while being copied".into()),
                (None, _) => return Err(io::Error::other("a file ended that never began")),
            },
            Ask::Hello {
                name: theirs,
                version,
            } => {
                if version != VERSION {
                    link.send(&Reply::Hello {
                        version: VERSION,
                        name: name.into(),
                        free: 0,
                    })?;
                    return Ok(());
                }
                on(Event::Started { name: theirs });
                Reply::Hello {
                    version: VERSION,
                    name: name.into(),
                    free: vault.free(),
                }
            }
            Ask::List(place) => match vault.list(&place, &mut alive(link)) {
                Ok((files, loose)) => Reply::List { files, loose },
                Err(e) => Reply::No(plain(&e)),
            },
            Ask::Hash { place, path } => Reply::Hash(vault.hash(&place, &path, &mut alive(link))),
            Ask::Adopt {
                place,
                path,
                size,
                mtime,
                hash,
            } => done(vault.adopt(&place, &path, Stat { size, mtime }, hash)),
            Ask::Touch { place, path, mtime } => done(vault.touch(&place, &path, mtime)),
            Ask::Delete { place, path } => done(vault.delete(&place, &path)),
            Ask::Holding => Reply::Holding(vault.holding()),
            Ask::Asides => Reply::Asides(vault.asides()),
            Ask::Get { place, path, aside } => {
                match vault.open_version(&place, &path, aside.as_deref()) {
                    Ok((f, stat)) => {
                        link.text(&Reply::Got(stat))?;
                        let hash = send_file(link, f, stat)?;
                        on(Event::Sent);
                        Reply::GotEnd(hash)
                    }
                    Err(e) => Reply::No(plain(&e)),
                }
            }
            Ask::Settled { place, path, aside } => {
                done(vault.settle(&place, &path, aside.as_deref()))
            }
            Ask::Forget => done(vault.forget().map_err(Refused::from)),
            Ask::Finish {
                complete,
                files,
                bytes,
            } => {
                vault.tidy();
                on(Event::Finished {
                    complete,
                    files,
                    bytes,
                });
                Reply::Done
            }
        };
        link.send(&reply)?;
    }
}

/// Sends a file's data. Gives its hash, or `None` if it changed meanwhile.
fn send_file(link: &mut Link, mut f: File, stat: Stat) -> io::Result<Option<String>> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut got = 0u64;
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hash.update(&buf[..n]);
                link.data(&buf[..n])?;
                got += n as u64;
                if got > stat.size {
                    break;
                }
            }
            Err(_) => return Ok(None),
        }
    }
    let same = got == stat.size && f.metadata().is_ok_and(|m| Stat::of(&m) == stat);
    Ok(same.then(|| scan::hex(hash.finalize())))
}

fn done(r: Result<(), Refused>) -> Reply {
    match r {
        Ok(()) => Reply::Done,
        Err(Refused::Full) => Reply::Full,
        Err(Refused::Because(m)) => Reply::No(m),
    }
}

/// Says "still here" now and then during a long job.
fn alive(link: &mut Link) -> impl FnMut() + '_ {
    let mut last = Instant::now();
    move || {
        if last.elapsed() > TICK {
            last = Instant::now();
            // A dead link shows up at the next real message.
            let _ = link.send(&Reply::Busy);
        }
    }
}
