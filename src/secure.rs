//! The encrypted link between the two computers.
//!
//! Pairing: both sides turn the 6-digit code into a shared key with SPAKE2,
//! which gives someone listening in nothing to guess the code from, then swap
//! their permanent keys under it (Noise XX with that key mixed in). A wrong
//! code fails the handshake and counts as one guess. From then on every
//! connection is Noise IK with those permanent keys, so only the paired
//! desktop can talk to the laptop.

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde::{de::DeserializeOwned, Serialize};
use snow::{Builder, HandshakeState, TransportState};
use spake2::{Ed25519Group, Identity, Password, Spake2};

const MAGIC: &[u8; 4] = b"SPR1";
const PAIR: &str = "Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s";
const TALK: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

/// The most data one message carries (Noise allows 65535 with its tag).
pub const CHUNK: usize = 60 * 1024;
/// The largest text message accepted, so a broken peer can't fill memory.
const MAX_TEXT: usize = 256 * 1024 * 1024;

const TEXT: u8 = 0;
const TEXT_MORE: u8 = 1;
const DATA: u8 = 2;

/// Nothing heard for this long means the other computer has gone. Whoever is
/// busy sends a sign of life every few seconds.
pub const SILENCE: Duration = Duration::from_secs(45);

#[derive(Clone)]
pub struct Keys {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn invalid(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m)
}

pub fn new_keys() -> Keys {
    let k = Builder::new(TALK.parse().expect("a known pattern"))
        .generate_keypair()
        .expect("system randomness");
    Keys {
        private: k.private,
        public: k.public,
    }
}

/// A short public name for a computer, from its key.
pub fn id_of(public: &[u8]) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(public);
    h[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Six digits, evenly spread.
pub fn new_code() -> String {
    loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).expect("system randomness");
        let n = u32::from_le_bytes(b);
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

fn put(s: &mut TcpStream, b: &[u8]) -> io::Result<()> {
    s.write_all(&(b.len() as u16).to_be_bytes())?;
    s.write_all(b)
}

fn get(s: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut n = [0u8; 2];
    s.read_exact(&mut n)?;
    let mut b = vec![0u8; u16::from_be_bytes(n) as usize];
    s.read_exact(&mut b)?;
    Ok(b)
}

fn step_out(h: &mut HandshakeState, s: &mut TcpStream) -> io::Result<()> {
    let mut b = vec![0u8; 1024];
    let n = h.write_message(&[], &mut b).map_err(other)?;
    put(s, &b[..n])
}

fn step_in(h: &mut HandshakeState, s: &mut TcpStream) -> io::Result<()> {
    let m = get(s)?;
    let mut b = vec![0u8; 65535];
    h.read_message(&m, &mut b)
        .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "the keys don't match"))?;
    Ok(())
}

fn prepare(s: &TcpStream) -> io::Result<()> {
    // An accepted socket can inherit non-blocking from its listener.
    s.set_nonblocking(false)?;
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(SILENCE))?;
    s.set_write_timeout(Some(SILENCE))
}

/// What a caller wants, from the first bytes of a connection.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Wants {
    Pair,
    Talk,
}

/// Reads a new caller's opening bytes.
pub fn greet(s: &mut TcpStream) -> io::Result<Wants> {
    prepare(s)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut b = [0u8; 5];
    s.read_exact(&mut b)?;
    if &b[..4] != MAGIC {
        return Err(invalid("not Spare"));
    }
    match b[4] {
        b'P' => Ok(Wants::Pair),
        b'T' => Ok(Wants::Talk),
        _ => Err(invalid("not a request this version knows")),
    }
}

/// The desktop's side of pairing. `PermissionDenied` means a wrong code.
pub fn pair_as_desktop(mut s: TcpStream, code: &str, keys: &Keys) -> io::Result<Link> {
    prepare(&s)?;
    s.write_all(MAGIC)?;
    s.write_all(b"P")?;
    let (spake, mine) = Spake2::<Ed25519Group>::start_a(
        &Password::new(code.as_bytes()),
        &Identity::new(b"spare desktop"),
        &Identity::new(b"spare laptop"),
    );
    put(&mut s, &mine)?;
    let theirs = get(&mut s)?;
    let psk = shared(spake.finish(&theirs))?;
    let mut h = Builder::new(PAIR.parse().map_err(other)?)
        .psk(0, &psk)
        .and_then(|b| b.local_private_key(&keys.private))
        .and_then(|b| b.build_initiator())
        .map_err(other)?;
    step_out(&mut h, &mut s)?;
    // The laptop hangs up on a wrong code.
    step_in(&mut h, &mut s)
        .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "that code isn't right"))?;
    step_out(&mut h, &mut s)?;
    Link::new(s, h)
}

/// The laptop's side of pairing. `PermissionDenied` means a wrong code.
pub fn pair_as_laptop(mut s: TcpStream, code: &str, keys: &Keys) -> io::Result<Link> {
    let (spake, mine) = Spake2::<Ed25519Group>::start_b(
        &Password::new(code.as_bytes()),
        &Identity::new(b"spare desktop"),
        &Identity::new(b"spare laptop"),
    );
    let theirs = get(&mut s)?;
    put(&mut s, &mine)?;
    let psk = shared(spake.finish(&theirs))?;
    let mut h = Builder::new(PAIR.parse().map_err(other)?)
        .psk(0, &psk)
        .and_then(|b| b.local_private_key(&keys.private))
        .and_then(|b| b.build_responder())
        .map_err(other)?;
    step_in(&mut h, &mut s)?;
    step_out(&mut h, &mut s)?;
    step_in(&mut h, &mut s)?;
    prepare(&s)?;
    Link::new(s, h)
}

fn shared(k: Result<Vec<u8>, spake2::Error>) -> io::Result<[u8; 32]> {
    k.map_err(|_| invalid("a bad pairing message"))?
        .try_into()
        .map_err(|_| invalid("a bad pairing message"))
}

/// Connects to the laptop whose key is `laptop`.
pub fn talk_as_desktop(mut s: TcpStream, keys: &Keys, laptop: &[u8]) -> io::Result<Link> {
    prepare(&s)?;
    s.write_all(MAGIC)?;
    s.write_all(b"T")?;
    let mut h = Builder::new(TALK.parse().map_err(other)?)
        .local_private_key(&keys.private)
        .and_then(|b| b.remote_public_key(laptop))
        .and_then(|b| b.build_initiator())
        .map_err(other)?;
    step_out(&mut h, &mut s)?;
    step_in(&mut h, &mut s)?;
    Link::new(s, h)
}

/// Answers a caller, who must be the desktop whose key is `desktop`.
pub fn talk_as_laptop(mut s: TcpStream, keys: &Keys, desktop: &[u8]) -> io::Result<Link> {
    let mut h = Builder::new(TALK.parse().map_err(other)?)
        .local_private_key(&keys.private)
        .and_then(|b| b.build_responder())
        .map_err(other)?;
    step_in(&mut h, &mut s)?;
    if h.get_remote_static() != Some(desktop) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a computer this one isn't paired with",
        ));
    }
    step_out(&mut h, &mut s)?;
    prepare(&s)?;
    Link::new(s, h)
}

/// One message.
pub enum Message<T> {
    Text(T),
    Data(Vec<u8>),
}

/// An encrypted connection carrying JSON messages and file data.
pub struct Link {
    r: BufReader<TcpStream>,
    w: BufWriter<TcpStream>,
    t: TransportState,
    sealed: Vec<u8>,
    plain: Vec<u8>,
    peer: Vec<u8>,
}

impl Link {
    fn new(s: TcpStream, h: HandshakeState) -> io::Result<Self> {
        let peer = h
            .get_remote_static()
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        Ok(Self {
            r: BufReader::with_capacity(256 * 1024, s.try_clone()?),
            w: BufWriter::with_capacity(256 * 1024, s),
            t: h.into_transport_mode().map_err(other)?,
            sealed: vec![0; 65535],
            plain: vec![0; 65535],
            peer,
        })
    }

    /// The other computer's permanent key.
    pub fn peer(&self) -> &[u8] {
        &self.peer
    }

    fn put(&mut self, kind: u8, body: &[u8]) -> io::Result<()> {
        self.plain[0] = kind;
        self.plain[1..=body.len()].copy_from_slice(body);
        let n = self
            .t
            .write_message(&self.plain[..=body.len()], &mut self.sealed)
            .map_err(other)?;
        self.w.write_all(&(n as u16).to_be_bytes())?;
        self.w.write_all(&self.sealed[..n])
    }

    /// Queues a message; [`Link::flush`] sends it.
    pub fn text<T: Serialize>(&mut self, m: &T) -> io::Result<()> {
        let b = serde_json::to_vec(m).map_err(other)?;
        let mut parts = b.chunks(CHUNK).peekable();
        while let Some(p) = parts.next() {
            let kind = if parts.peek().is_some() {
                TEXT_MORE
            } else {
                TEXT
            };
            self.put(kind, p)?;
        }
        Ok(())
    }

    /// Queues file data, at most [`CHUNK`] bytes.
    pub fn data(&mut self, b: &[u8]) -> io::Result<()> {
        self.put(DATA, b)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }

    pub fn send<T: Serialize>(&mut self, m: &T) -> io::Result<()> {
        self.text(m)?;
        self.flush()
    }

    pub fn hear<T: DeserializeOwned>(&mut self) -> io::Result<Message<T>> {
        let mut text = Vec::new();
        loop {
            let mut n = [0u8; 2];
            self.r.read_exact(&mut n)?;
            let n = u16::from_be_bytes(n) as usize;
            self.r.read_exact(&mut self.sealed[..n])?;
            let n = self
                .t
                .read_message(&self.sealed[..n], &mut self.plain)
                .map_err(other)?;
            if n == 0 {
                return Err(invalid("an empty message"));
            }
            let body = &self.plain[1..n];
            match self.plain[0] {
                DATA if text.is_empty() => return Ok(Message::Data(body.to_vec())),
                kind @ (TEXT | TEXT_MORE) => {
                    text.extend_from_slice(body);
                    if text.len() > MAX_TEXT {
                        return Err(invalid("a message that's too long"));
                    }
                    if kind == TEXT {
                        return serde_json::from_slice(&text)
                            .map(Message::Text)
                            .map_err(|_| invalid("a message this version doesn't know"));
                    }
                }
                _ => return Err(invalid("a message this version doesn't know")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn ends() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    #[test]
    fn pairs_with_the_right_code_only() {
        for (code, right) in [("123456", true), ("123457", false)] {
            let (a, mut b) = ends();
            let (dk, lk) = (new_keys(), new_keys());
            let lk2 = lk.clone();
            let laptop = std::thread::spawn(move || {
                assert_eq!(greet(&mut b).unwrap(), Wants::Pair);
                pair_as_laptop(b, "123456", &lk2)
            });
            let desktop = pair_as_desktop(a, code, &dk);
            let laptop = laptop.join().unwrap();
            if right {
                assert_eq!(desktop.unwrap().peer(), lk.public);
                assert_eq!(laptop.unwrap().peer(), dk.public);
            } else {
                for e in [desktop.err().unwrap(), laptop.err().unwrap()] {
                    assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
                }
            }
        }
    }

    #[test]
    fn talks_to_the_paired_computer_only() {
        let (dk, lk, stranger) = (new_keys(), new_keys(), new_keys());
        for (caller, welcome) in [(&dk, true), (&stranger, false)] {
            let (a, mut b) = ends();
            let (lk2, dpub) = (lk.clone(), dk.public.clone());
            let laptop = std::thread::spawn(move || {
                greet(&mut b).unwrap();
                let mut l = talk_as_laptop(b, &lk2, &dpub)?;
                // A long message, in several parts, and some data.
                let Message::Text::<String>(m) = l.hear()? else {
                    panic!()
                };
                let Message::Data::<String>(d) = l.hear()? else {
                    panic!()
                };
                l.send(&(m.len(), d.len()))?;
                io::Result::Ok(())
            });
            let link = talk_as_desktop(a, caller, &lk.public);
            if welcome {
                let mut l = link.unwrap();
                l.text(&"x".repeat(200_000)).unwrap();
                l.data(&[7; CHUNK]).unwrap();
                l.flush().unwrap();
                let Message::Text::<(usize, usize)>(r) = l.hear().unwrap() else {
                    panic!()
                };
                assert_eq!(r, (200_000, CHUNK));
                laptop.join().unwrap().unwrap();
            } else {
                assert!(link.is_err());
                assert!(laptop.join().unwrap().is_err());
            }
        }
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..50 {
            let c = new_code();
            assert!(c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
