//! The door's WireGuard device, set in the kernel through generic netlink
//! (the interface `wg(8)` itself uses), so adding or revoking an
//! operator's device takes effect at once. `<state>/<interface>.conf` stays
//! the record of truth: [`apply`] makes the kernel match it, never the
//! other way round.
//!
//! The kernel's peers are read first (`WG_CMD_GET_DEVICE`) and only the
//! difference is sent (`WG_CMD_SET_DEVICE`): peers the record no longer
//! has are removed, the record's peers are added or have their allowed
//! address replaced, and a peer that stays keeps its session (a full
//! replace would make every connected device handshake again). Needs
//! `CAP_NET_ADMIN`, which the unit grants the room (D022) and a root shell
//! has.

use std::io::{Read as _, Write as _};

use anyhow::{Context as _, Result, bail};
use socket2::{Domain, Protocol, Socket, Type};

const AF_NETLINK: i32 = 16;
const NETLINK_GENERIC: i32 = 16;
const AF_INET: u16 = 2;

const NLM_F_REQUEST: u16 = 1;
const NLM_F_ACK: u16 = 4;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLA_F_NESTED: u16 = 1 << 15;
const NLA_TYPE_MASK: u16 = !(NLA_F_NESTED | (1 << 14));

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

// include/uapi/linux/wireguard.h
const WG_CMD_GET_DEVICE: u8 = 0;
const WG_CMD_SET_DEVICE: u8 = 1;
const WGDEVICE_A_IFNAME: u16 = 2;
const WGDEVICE_A_PRIVATE_KEY: u16 = 3;
const WGDEVICE_A_LISTEN_PORT: u16 = 6;
const WGDEVICE_A_PEERS: u16 = 8;
const WGPEER_A_PUBLIC_KEY: u16 = 1;
const WGPEER_A_FLAGS: u16 = 3;
const WGPEER_A_ALLOWEDIPS: u16 = 9;
const WGPEER_F_REMOVE_ME: u32 = 1;
const WGPEER_F_REPLACE_ALLOWEDIPS: u32 = 2;
const WGALLOWEDIP_A_FAMILY: u16 = 1;
const WGALLOWEDIP_A_IPADDR: u16 = 2;
const WGALLOWEDIP_A_CIDR_MASK: u16 = 3;

/// Peers per message: about 80 bytes each, well inside one page.
const BATCH: usize = 32;

/// What the kernel should have: the door's key and port, and each
/// device's key with its one address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub interface: String,
    pub private_key: [u8; 32],
    pub port: u16,
    pub peers: Vec<([u8; 32], std::net::Ipv4Addr)>,
}

/// What [`apply`] changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub added: usize,
    pub removed: usize,
    pub kept: usize,
}

impl std::fmt::Display for Applied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} added, {} removed, {} kept",
            self.added, self.removed, self.kept
        )
    }
}

/// Make the kernel's device match `want`.
pub fn apply(want: &Device) -> Result<Applied> {
    let mut nl = Netlink::open()?;
    let family = nl.family()?;
    let have = nl.peers(family, &want.interface)?;
    let mut out = Applied::default();
    let mut entries = Vec::new();
    for k in &have {
        if !want.peers.iter().any(|(p, _)| p == k) {
            entries.push(Entry::Remove(*k));
            out.removed += 1;
        }
    }
    for (k, a) in &want.peers {
        if have.contains(k) {
            out.kept += 1;
        } else {
            out.added += 1;
        }
        entries.push(Entry::Set(*k, *a));
    }
    let mut chunks = entries.chunks(BATCH);
    let first = chunks.next().unwrap_or(&[]);
    nl.call(family, WG_CMD_SET_DEVICE, 0, &set_device(want, true, first))?;
    for c in chunks {
        nl.call(family, WG_CMD_SET_DEVICE, 0, &set_device(want, false, c))?;
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy)]
enum Entry {
    Remove([u8; 32]),
    Set([u8; 32], std::net::Ipv4Addr),
}

// ----- messages ------------------------------------------------------------------------

fn attr(buf: &mut Vec<u8>, kind: u16, payload: &[u8]) {
    buf.extend_from_slice(&((4 + payload.len()) as u16).to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(payload);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// A nested attribute whose body `f` writes.
fn nest(buf: &mut Vec<u8>, kind: u16, f: impl FnOnce(&mut Vec<u8>)) {
    let at = buf.len();
    buf.extend_from_slice(&[0; 4]);
    f(buf);
    let len = (buf.len() - at) as u16;
    buf[at..at + 2].copy_from_slice(&len.to_ne_bytes());
    buf[at + 2..at + 4].copy_from_slice(&(kind | NLA_F_NESTED).to_ne_bytes());
}

fn ifname(buf: &mut Vec<u8>, name: &str) {
    let mut n = name.as_bytes().to_vec();
    n.push(0);
    attr(buf, WGDEVICE_A_IFNAME, &n);
}

/// The attributes of one `WG_CMD_SET_DEVICE`: the device's key and port
/// in the first, then its share of the peers.
fn set_device(d: &Device, first: bool, peers: &[Entry]) -> Vec<u8> {
    let mut b = Vec::with_capacity(64 + peers.len() * 96);
    ifname(&mut b, &d.interface);
    if first {
        attr(&mut b, WGDEVICE_A_PRIVATE_KEY, &d.private_key);
        attr(&mut b, WGDEVICE_A_LISTEN_PORT, &d.port.to_ne_bytes());
    }
    if !peers.is_empty() {
        nest(&mut b, WGDEVICE_A_PEERS, |b| {
            for e in peers {
                nest(b, 0, |b| match e {
                    Entry::Remove(k) => {
                        attr(b, WGPEER_A_PUBLIC_KEY, k);
                        attr(b, WGPEER_A_FLAGS, &WGPEER_F_REMOVE_ME.to_ne_bytes());
                    }
                    Entry::Set(k, a) => {
                        attr(b, WGPEER_A_PUBLIC_KEY, k);
                        attr(
                            b,
                            WGPEER_A_FLAGS,
                            &WGPEER_F_REPLACE_ALLOWEDIPS.to_ne_bytes(),
                        );
                        nest(b, WGPEER_A_ALLOWEDIPS, |b| {
                            nest(b, 0, |b| {
                                attr(b, WGALLOWEDIP_A_FAMILY, &AF_INET.to_ne_bytes());
                                attr(b, WGALLOWEDIP_A_IPADDR, &a.octets());
                                attr(b, WGALLOWEDIP_A_CIDR_MASK, &[32]);
                            })
                        });
                    }
                })
            }
        });
    }
    b
}

/// The attributes in `b`: (type without flags, payload).
fn attrs(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        if b.len() < 4 {
            return None;
        }
        let len = u16::from_ne_bytes([b[0], b[1]]) as usize;
        let kind = u16::from_ne_bytes([b[2], b[3]]) & NLA_TYPE_MASK;
        if len < 4 || len > b.len() {
            return None;
        }
        let payload = &b[4..len];
        b = &b[((len + 3) & !3).min(b.len())..];
        Some((kind, payload))
    })
}

/// The peers' public keys in one `WG_CMD_GET_DEVICE` answer.
fn peer_keys(body: &[u8], into: &mut Vec<[u8; 32]>) {
    for (k, v) in attrs(body) {
        if k != WGDEVICE_A_PEERS {
            continue;
        }
        for (_, peer) in attrs(v) {
            for (pk, pv) in attrs(peer) {
                if pk == WGPEER_A_PUBLIC_KEY
                    && let Ok(key) = <[u8; 32]>::try_from(pv)
                    && !into.contains(&key)
                {
                    into.push(key);
                }
            }
        }
    }
}

// ----- the socket ------------------------------------------------------------------------

struct Netlink {
    sock: Socket,
    seq: u32,
    buf: Vec<u8>,
}

impl Netlink {
    fn open() -> Result<Netlink> {
        let sock = Socket::new(
            Domain::from(AF_NETLINK),
            Type::RAW,
            Some(Protocol::from(NETLINK_GENERIC)),
        )
        .context("opening a netlink socket")?;
        sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        Ok(Netlink {
            sock,
            seq: 0,
            buf: vec![0; 64 * 1024],
        })
    }

    fn send(&mut self, kind: u16, flags: u16, cmd: u8, body: &[u8]) -> Result<u32> {
        self.seq += 1;
        let len = 16 + 4 + body.len();
        let mut m = Vec::with_capacity(len);
        m.extend_from_slice(&(len as u32).to_ne_bytes());
        m.extend_from_slice(&kind.to_ne_bytes());
        m.extend_from_slice(&(flags | NLM_F_REQUEST).to_ne_bytes());
        m.extend_from_slice(&self.seq.to_ne_bytes());
        m.extend_from_slice(&0u32.to_ne_bytes());
        m.extend_from_slice(&[cmd, 1, 0, 0]);
        m.extend_from_slice(body);
        (&self.sock).write_all(&m).context("netlink send")?;
        Ok(self.seq)
    }

    /// Read answers to `seq` until the ack, an error or the end of a
    /// dump; `each` hears every answer's attributes.
    fn answers(&mut self, seq: u32, mut each: impl FnMut(&[u8])) -> Result<()> {
        loop {
            let n = (&self.sock)
                .read(&mut self.buf)
                .context("netlink: no answer from the kernel")?;
            let mut b = &self.buf[..n];
            while b.len() >= 16 {
                let len = u32::from_ne_bytes(b[0..4].try_into().expect("4")) as usize;
                let kind = u16::from_ne_bytes([b[4], b[5]]);
                let mseq = u32::from_ne_bytes(b[8..12].try_into().expect("4"));
                if len < 16 || len > b.len() {
                    bail!("netlink: a malformed answer");
                }
                let payload = &b[16..len];
                b = &b[((len + 3) & !3).min(b.len())..];
                if mseq != seq {
                    continue;
                }
                match kind {
                    NLMSG_ERROR | NLMSG_DONE => {
                        let code = payload
                            .get(..4)
                            .map(|e| i32::from_ne_bytes(e.try_into().expect("4")))
                            .unwrap_or(0);
                        if code < 0 {
                            return Err(std::io::Error::from_raw_os_error(-code).into());
                        }
                        return Ok(());
                    }
                    _ if payload.len() >= 4 => each(&payload[4..]),
                    _ => {}
                }
            }
        }
    }

    fn call(&mut self, family: u16, cmd: u8, flags: u16, body: &[u8]) -> Result<()> {
        let seq = self.send(family, flags | NLM_F_ACK, cmd, body)?;
        self.answers(seq, |_| {}).map_err(explain)
    }

    /// The kernel's id for the `wireguard` family.
    fn family(&mut self) -> Result<u16> {
        let mut b = Vec::new();
        attr(&mut b, CTRL_ATTR_FAMILY_NAME, b"wireguard\0");
        let seq = self.send(GENL_ID_CTRL, NLM_F_ACK, CTRL_CMD_GETFAMILY, &b)?;
        let mut id = None;
        let r = self.answers(seq, |body| {
            for (k, v) in attrs(body) {
                if k == CTRL_ATTR_FAMILY_ID && v.len() >= 2 {
                    id = Some(u16::from_ne_bytes([v[0], v[1]]));
                }
            }
        });
        match (r, id) {
            (_, Some(id)) => Ok(id),
            (Err(e), None) if is_errno(&e, 2) => {
                bail!("WireGuard is not in this kernel (no `wireguard` netlink family)")
            }
            (Err(e), None) => Err(e),
            (Ok(()), None) => bail!("netlink: the kernel named no WireGuard family"),
        }
    }

    /// The public keys of the device's peers now.
    fn peers(&mut self, family: u16, iface: &str) -> Result<Vec<[u8; 32]>> {
        let mut b = Vec::new();
        ifname(&mut b, iface);
        let seq = self.send(family, NLM_F_DUMP, WG_CMD_GET_DEVICE, &b)?;
        let mut keys = Vec::new();
        self.answers(seq, |body| peer_keys(body, &mut keys))
            .map_err(explain)?;
        Ok(keys)
    }
}

fn is_errno(e: &anyhow::Error, n: i32) -> bool {
    e.downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error)
        == Some(n)
}

/// The kernel's errors in the operator's words.
fn explain(e: anyhow::Error) -> anyhow::Error {
    if is_errno(&e, 19) {
        e.context("the WireGuard interface is not up (bring it up with `wg-quick up`)")
    } else if is_errno(&e, 1) {
        e.context(
            "setting WireGuard needs CAP_NET_ADMIN (the room's unit grants it; or run as root)",
        )
    } else {
        e.context("setting the WireGuard device")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Device {
        Device {
            interface: "hwcr0".into(),
            private_key: [7; 32],
            port: 51820,
            peers: vec![
                ([1; 32], "10.77.0.2".parse().unwrap()),
                ([2; 32], "10.77.0.3".parse().unwrap()),
            ],
        }
    }

    /// The message is what the kernel's policy reads: the name, key and
    /// port, then each peer nested with its key, flags and one /32.
    #[test]
    fn set_device_carries_the_record() {
        let d = device();
        let b = set_device(
            &d,
            true,
            &[
                Entry::Remove([9; 32]),
                Entry::Set(d.peers[0].0, d.peers[0].1),
            ],
        );
        let top: Vec<_> = attrs(&b).collect();
        assert_eq!(top[0], (WGDEVICE_A_IFNAME, &b"hwcr0\0"[..]));
        assert_eq!(top[1], (WGDEVICE_A_PRIVATE_KEY, &[7u8; 32][..]));
        assert_eq!(
            top[2],
            (WGDEVICE_A_LISTEN_PORT, &51820u16.to_ne_bytes()[..])
        );
        assert_eq!(top[3].0, WGDEVICE_A_PEERS);
        let peers: Vec<_> = attrs(top[3].1).collect();
        assert_eq!(peers.len(), 2);
        let gone: Vec<_> = attrs(peers[0].1).collect();
        assert_eq!(gone[0], (WGPEER_A_PUBLIC_KEY, &[9u8; 32][..]));
        assert_eq!(gone[1], (WGPEER_A_FLAGS, &1u32.to_ne_bytes()[..]));
        let set: Vec<_> = attrs(peers[1].1).collect();
        assert_eq!(set[1], (WGPEER_A_FLAGS, &2u32.to_ne_bytes()[..]));
        assert_eq!(set[2].0, WGPEER_A_ALLOWEDIPS);
        let ip: Vec<_> = attrs(set[2].1)
            .flat_map(|(_, one)| attrs(one).collect::<Vec<_>>())
            .collect();
        assert_eq!(ip[1], (WGALLOWEDIP_A_IPADDR, &[10u8, 77, 0, 2][..]));
        assert_eq!(ip[2], (WGALLOWEDIP_A_CIDR_MASK, &[32u8][..]));
        // Nested attributes carry the kernel's nested flag.
        let mut n = Vec::new();
        nest(&mut n, WGDEVICE_A_PEERS, |_| {});
        assert_eq!(n, [4, 0, 8, 0x80]);
        // Later batches leave the key and port alone.
        let later: Vec<_> = attrs(&set_device(&d, false, &[])).map(|a| a.0).collect();
        assert_eq!(later, vec![WGDEVICE_A_IFNAME]);
    }

    #[test]
    fn peer_keys_are_read_from_a_dump() {
        let d = device();
        let entries: Vec<_> = d.peers.iter().map(|(k, a)| Entry::Set(*k, *a)).collect();
        let mut keys = Vec::new();
        peer_keys(&set_device(&d, true, &entries), &mut keys);
        assert_eq!(keys, vec![[1; 32], [2; 32]]);
    }

    /// Against the real kernel: either the device is set, or the reason
    /// is one the operator can act on (no WireGuard, no interface, no
    /// CAP_NET_ADMIN). This host's interfaces are never changed: the name
    /// is one no host has.
    #[test]
    fn the_kernel_answers_with_a_reason() {
        let mut d = device();
        d.interface = "hwcr-test-none".into();
        let e = format!("{:#}", apply(&d).unwrap_err());
        assert!(
            e.contains("not in this kernel") || e.contains("not up") || e.contains("CAP_NET_ADMIN"),
            "{e}"
        );
    }

    /// A real round trip, when the caller made a WireGuard interface and
    /// named it in `HWCR_WG_TEST_IFACE` (no host's own: run it in a
    /// network namespace, `unshare -rn`, see docs/control-room.md):
    /// peers are added, one revoked, and the kernel holds exactly the
    /// record each time.
    #[test]
    fn apply_round_trip_in_a_namespace() {
        let Ok(iface) = std::env::var("HWCR_WG_TEST_IFACE") else {
            return;
        };
        let mut d = device();
        d.interface = iface.clone();
        d.peers = (1..=40u8)
            .map(|i| ([i; 32], std::net::Ipv4Addr::new(10, 77, 0, i + 1)))
            .collect();
        let a = apply(&d).unwrap();
        assert_eq!((a.added, a.removed), (40, 0));
        let mut nl = Netlink::open().unwrap();
        let f = nl.family().unwrap();
        assert_eq!(nl.peers(f, &iface).unwrap().len(), 40);
        d.peers.remove(3);
        let a = apply(&d).unwrap();
        assert_eq!(
            a,
            Applied {
                added: 0,
                removed: 1,
                kept: 39
            }
        );
        let have = nl.peers(f, &iface).unwrap();
        assert_eq!(have.len(), 39);
        assert!(!have.contains(&[4; 32]));
        assert_eq!(
            apply(&d).unwrap(),
            Applied {
                added: 0,
                removed: 0,
                kept: 39
            }
        );
    }
}
