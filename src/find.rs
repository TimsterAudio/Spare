//! Finding the laptop on the local network.
//!
//! The desktop calls out to everyone (a UDP broadcast) and Spare on the
//! laptop answers with its name. Only the laptop needs letting through
//! Windows' firewall: answers to a call are let in by themselves.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const CALL: &[u8] = b"SPARE1 who's there?";

/// A laptop that answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub addr: SocketAddr,
    /// It's showing a code, ready to be paired.
    pub pairing: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Answer {
    pub spare: u32,
    pub id: String,
    pub name: String,
    pub port: u16,
    pub pairing: bool,
}

/// This computer's addresses on local networks.
pub fn own_addresses() -> Vec<Ipv4Addr> {
    let useful = |ip| match ip {
        IpAddr::V4(a) if !a.is_loopback() && !a.is_link_local() && !a.is_unspecified() => Some(a),
        _ => None,
    };
    let all: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| useful(i.ip()))
        .collect();
    if !all.is_empty() {
        return all;
    }
    // Ask which address would be used to reach the outside. Connecting a UDP
    // socket sends nothing.
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
            s.local_addr()
        })
        .ok()
        .and_then(|a| useful(a.ip()))
        .into_iter()
        .collect()
}

/// Calls out and gathers answers for `wait`.
pub fn look(port: u16, wait: Duration) -> io::Result<Vec<Found>> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.set_broadcast(true)?;
    let mut to = vec![Ipv4Addr::BROADCAST];
    // Windows sends a plain broadcast out of one network only, so each
    // network is called by its own address too.
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(a) = i.addr {
            to.extend(a.broadcast);
        }
    }
    if std::env::var_os("SPARE_HOME").is_some() {
        to.push(Ipv4Addr::LOCALHOST);
    }
    for a in to {
        let _ = s.send_to(CALL, (a, port));
    }
    let end = Instant::now() + wait;
    let mut found = BTreeMap::new();
    let mut b = [0u8; 1500];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(found.into_values().collect());
        }
        s.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        // Errors here are timeouts, or Windows passing on that some computer
        // wasn't listening.
        let Ok((n, from)) = s.recv_from(&mut b) else {
            continue;
        };
        if let Ok(a) = serde_json::from_slice::<Answer>(&b[..n]) {
            found.entry(a.id.clone()).or_insert(Found {
                id: a.id,
                name: a.name.chars().take(40).collect(),
                addr: SocketAddr::new(from.ip(), a.port),
                pairing: a.pairing,
            });
        }
    }
}

/// Answers calls until `stop` says so.
pub fn answer(s: &UdpSocket, reply: &dyn Fn() -> Option<Answer>, stop: &dyn Fn() -> bool) {
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut b = [0u8; 256];
    while !stop() {
        let Ok((n, from)) = s.recv_from(&mut b) else {
            continue;
        };
        if &b[..n] == CALL {
            if let Some(a) = reply() {
                let _ = s.send_to(&serde_json::to_vec(&a).unwrap_or_default(), from);
            }
        }
    }
}
