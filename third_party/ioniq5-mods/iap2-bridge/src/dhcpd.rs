//! Minimal DHCPv4 server for the CarPlay access point - the head unit ships none (no udhcpd, no
//! dnsmasq) and the owner AP only sets a static address. Hands out .100-.199 of the interface's /24,
//! subnet mask and lease time only: no router and no DNS, so the phone keeps the car's Wi-Fi as a
//! local-only link and stays on cellular for the internet. Replies are broadcast on the interface.

use std::collections::HashMap;
use std::net::{Ipv4Addr, UdpSocket};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use crate::log;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const LEASE_SECS: u32 = 86400;
const LEASE_TTL: Duration = Duration::from_secs(LEASE_SECS as u64);
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const DECLINE: u8 = 4;
const ACK: u8 = 5;
const NAK: u8 = 6;
const RELEASE: u8 = 7;
const INFORM: u8 = 8;

struct Req {
    xid: [u8; 4],
    flags: [u8; 2],
    ciaddr: Ipv4Addr,
    chaddr: [u8; 16],
    kind: u8,
    requested: Option<Ipv4Addr>,
    server_id: Option<Ipv4Addr>,
}

fn parse(p: &[u8]) -> Option<Req> {
    if p.len() < 240 || p[0] != 1 || p[236..240] != MAGIC {
        return None;
    }
    let ip = |b: &[u8]| Ipv4Addr::new(b[0], b[1], b[2], b[3]);
    let mut r = Req {
        xid: p[4..8].try_into().ok()?,
        flags: p[10..12].try_into().ok()?,
        ciaddr: ip(&p[12..16]),
        chaddr: p[28..44].try_into().ok()?,
        kind: 0,
        requested: None,
        server_id: None,
    };
    let mut i = 240;
    while i < p.len() {
        let code = p[i];
        if code == 255 {
            break;
        }
        if code == 0 {
            i += 1;
            continue;
        }
        let len = *p.get(i + 1)? as usize;
        let v = p.get(i + 2..i + 2 + len)?;
        match (code, len) {
            (53, 1) => r.kind = v[0],
            (50, 4) => r.requested = Some(ip(v)),
            (54, 4) => r.server_id = Some(ip(v)),
            _ => {}
        }
        i += 2 + len;
    }
    (r.kind != 0).then_some(r)
}

fn reply(r: &Req, kind: u8, yiaddr: Ipv4Addr, server: Ipv4Addr, mask: Ipv4Addr) -> Vec<u8> {
    let mut p = vec![0u8; 240];
    p[0] = 2; // BOOTREPLY
    p[1] = 1; // ethernet
    p[2] = 6;
    p[4..8].copy_from_slice(&r.xid);
    p[10..12].copy_from_slice(&r.flags);
    if kind == ACK && r.kind == INFORM {
        p[12..16].copy_from_slice(&r.ciaddr.octets());
    }
    p[16..20].copy_from_slice(&yiaddr.octets());
    p[28..44].copy_from_slice(&r.chaddr);
    p[236..240].copy_from_slice(&MAGIC);
    p.extend_from_slice(&[53, 1, kind]);
    p.extend_from_slice(&[54, 4]);
    p.extend_from_slice(&server.octets());
    if kind != NAK {
        if r.kind != INFORM {
            p.extend_from_slice(&[51, 4]);
            p.extend_from_slice(&LEASE_SECS.to_be_bytes());
        }
        p.extend_from_slice(&[1, 4]);
        p.extend_from_slice(&mask.octets());
    }
    p.push(255);
    p.resize(p.len().max(300), 0); // BOOTP minimum, some clients drop shorter replies
    p
}

fn mac(c: &[u8; 16]) -> String {
    c[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

struct LeaseTable {
    pool: Vec<Ipv4Addr>,
    leases: HashMap<[u8; 16], (Ipv4Addr, Instant)>,
}

impl LeaseTable {
    fn new(pool: Vec<Ipv4Addr>) -> Self {
        Self { pool, leases: HashMap::new() }
    }

    fn expire(&mut self, now: Instant) {
        self.leases.retain(|_, (_, granted)| now.saturating_duration_since(*granted) < LEASE_TTL);
    }

    fn allocate(&mut self, chaddr: [u8; 16], want: Option<Ipv4Addr>, now: Instant) -> Option<Ipv4Addr> {
        self.expire(now);
        if let Some((ip, granted)) = self.leases.get_mut(&chaddr) {
            *granted = now;
            return Some(*ip);
        }
        let is_taken = |leases: &HashMap<[u8; 16], (Ipv4Addr, Instant)>, a: &Ipv4Addr| {
            leases.values().any(|(ip, _)| ip == a)
        };
        let ip = want
            .filter(|w| self.pool.contains(w) && !is_taken(&self.leases, w))
            .or_else(|| self.pool.iter().find(|a| !is_taken(&self.leases, a)).copied())
            .or_else(|| {
                let oldest = self
                    .leases
                    .iter()
                    .min_by_key(|(_, (_, ts))| *ts)
                    .map(|(k, (ip, _))| (*k, *ip))?;
                self.leases.remove(&oldest.0);
                Some(oldest.1)
            })?;
        self.leases.insert(chaddr, (ip, now));
        Some(ip)
    }

    fn remove(&mut self, chaddr: &[u8; 16]) {
        self.leases.remove(chaddr);
    }
}

/// Serve `iface` (which must already carry `server`/`prefix`) until killed.
pub fn serve(iface: &str, server: Ipv4Addr, prefix: u8) -> Result<(), String> {
    let mask = Ipv4Addr::from(u32::MAX.checked_shl(32 - prefix as u32).unwrap_or(0));
    let net = u32::from(server) & u32::from(mask);
    let pool: Vec<Ipv4Addr> = (100..200u32)
        .map(|h| Ipv4Addr::from(net | h))
        .filter(|a| *a != server && (u32::from(*a) & u32::from(mask)) == net)
        .collect();
    if pool.is_empty() {
        return Err(format!("no pool in {server}/{prefix}"));
    }

    let sock = UdpSocket::bind("0.0.0.0:67").map_err(|e| format!("bind :67: {e}"))?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    {
        let name = std::ffi::CString::new(iface).map_err(|e| e.to_string())?;
        let rc = unsafe {
            libc::setsockopt(sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE,
                             name.as_ptr().cast(), name.as_bytes_with_nul().len() as libc::socklen_t)
        };
        if rc != 0 {
            return Err(format!("SO_BINDTODEVICE {iface}: {}", std::io::Error::last_os_error()));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = iface;
    log!("dhcpd on {iface}: server {server}/{prefix}, pool {}-{}, no router/DNS", pool[0], pool[pool.len() - 1]);

    let mut table = LeaseTable::new(pool);
    let mut buf = [0u8; 1500];
    loop {
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) => {
                log!("dhcpd recv: {e}");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let Some(r) = parse(&buf[..n]) else { continue };
        let who = mac(&r.chaddr);
        let now = Instant::now();
        let out = match r.kind {
            DISCOVER => match table.allocate(r.chaddr, r.requested, now) {
                Some(a) => {
                    log!("dhcpd DISCOVER from {who} -> OFFER {a}");
                    Some(reply(&r, OFFER, a, server, mask))
                }
                None => {
                    log!("dhcpd DISCOVER from {who}: pool exhausted");
                    None
                }
            },
            REQUEST => {
                if r.server_id.is_some_and(|s| s != server) {
                    log!("dhcpd REQUEST from {who} is for server {:?} - dropping our offer", r.server_id);
                    table.remove(&r.chaddr);
                    None
                } else {
                    let want = r.requested.or((!r.ciaddr.is_unspecified()).then_some(r.ciaddr));
                    match (table.allocate(r.chaddr, want, now), want) {
                        (Some(a), Some(w)) if a == w => {
                            log!("dhcpd REQUEST from {who} for {w} -> ACK");
                            Some(reply(&r, ACK, a, server, mask))
                        }
                        (Some(a), None) => {
                            log!("dhcpd REQUEST from {who} (no address) -> ACK {a}");
                            Some(reply(&r, ACK, a, server, mask))
                        }
                        (got, want) => {
                            log!("dhcpd REQUEST from {who} for {want:?} (ours {got:?}) -> NAK");
                            Some(reply(&r, NAK, Ipv4Addr::UNSPECIFIED, server, mask))
                        }
                    }
                }
            }
            INFORM => {
                log!("dhcpd INFORM from {who} ({})", r.ciaddr);
                Some(reply(&r, ACK, Ipv4Addr::UNSPECIFIED, server, mask))
            }
            RELEASE | DECLINE => {
                log!("dhcpd {} from {who}", if r.kind == RELEASE { "RELEASE" } else { "DECLINE" });
                table.remove(&r.chaddr);
                None
            }
            k => {
                log!("dhcpd message type {k} from {who} ({from}) ignored");
                None
            }
        };
        if let Some(p) = out {
            if let Err(e) = sock.send_to(&p, "255.255.255.255:68") {
                log!("dhcpd send: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(b: u8) -> [u8; 16] {
        let mut a = [0u8; 16];
        a[0] = b;
        a
    }

    #[test]
    fn lease_table_expires_after_24h_and_evicts_oldest_when_full() {
        let pool = vec![Ipv4Addr::new(10, 42, 0, 100), Ipv4Addr::new(10, 42, 0, 101)];
        let mut t = LeaseTable::new(pool.clone());
        let t0 = Instant::now();
        assert_eq!(t.allocate(ch(1), None, t0), Some(pool[0]));
        assert_eq!(t.allocate(ch(2), None, t0 + Duration::from_secs(10)), Some(pool[1]));
        // Pool full: client 3 evicts oldest (client 1, pool[0])
        assert_eq!(t.allocate(ch(3), None, t0 + Duration::from_secs(20)), Some(pool[0]));
        assert_eq!(t.leases.len(), 2);
        // After 24 h + 1 s, leases expire and pool[0] is cleanly reassigned
        let t_later = t0 + LEASE_TTL + Duration::from_secs(30);
        assert_eq!(t.allocate(ch(4), None, t_later), Some(pool[0]));
        assert_eq!(t.leases.len(), 1);
    }
}
