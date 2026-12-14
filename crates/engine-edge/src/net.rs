//! Addresses: networks for the IP rules and the trust rule that names the
//! client behind a proxy in front of the edge.
//!
//! [`Trust::client`] is the same rule as the engine's
//! `engine_core::control::Trust::client` (DECISIONS.md, "Who the client
//! is"). The edge does not link engine-core, so the rule is repeated here;
//! the two must stay the same.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use hyper::HeaderMap;

/// An address with a prefix length (`10.0.0.0/8`, `2001:db8::/32`; a bare
/// address is its own /32 or /128).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        match (self.addr, ip) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                mask(ip, self.prefix) == self.addr
            }
            _ => false,
        }
    }
}

impl FromStr for Net {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr = canonical(
            a.trim()
                .parse::<IpAddr>()
                .map_err(|_| format!("{s:?} is not an address or network"))?,
        );
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            None => max,
            Some(p) => p
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("{s:?} has a bad prefix length"))?,
        };
        Ok(Net {
            addr: mask(addr, prefix),
            prefix,
        })
    }
}

/// IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) as IPv4.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => ip,
        },
        v4 => v4,
    }
}

/// `ip` with everything after the first `prefix` bits cleared.
pub fn mask(ip: IpAddr, prefix: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let bits = u32::from(v4);
            let m = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix.min(32))
            };
            IpAddr::V4(Ipv4Addr::from(bits & m))
        }
        IpAddr::V6(v6) => {
            let bits = u128::from(v6);
            let m = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix.min(128))
            };
            IpAddr::V6(Ipv6Addr::from(bits & m))
        }
    }
}

/// Who the client is when a proxy (Caddy doing TLS, for now) sits in front
/// of the edge.
#[derive(Debug, Clone, Default)]
pub struct Trust {
    /// Peers whose `X-Forwarded-For` is believed. Empty: never.
    pub proxies: Vec<Net>,
    /// How many trusted proxies append to `X-Forwarded-For`.
    pub hops: usize,
    /// IPv6 clients are counted by this prefix for the rate limits.
    pub ipv6_prefix: u8,
}

impl Trust {
    /// The client's address: the peer, unless the peer is a trusted proxy,
    /// then the entry `hops` places from the right of every
    /// `X-Forwarded-For` line joined in order. A malformed or short header
    /// gives the peer, never a value the client chose.
    pub fn client(&self, headers: &HeaderMap, peer: IpAddr) -> IpAddr {
        let peer = canonical(peer);
        if !self.is_proxy(peer) {
            return peer;
        }
        // Only the rightmost `hops` entries are parsed: what the client
        // wrote to their left can neither be taken nor force a fallback.
        let mut entries: Vec<&str> = Vec::new();
        for v in headers.get_all("x-forwarded-for") {
            let Ok(v) = v.to_str() else {
                return peer;
            };
            entries.extend(v.split(',').map(str::trim));
        }
        if entries.len() < self.hops {
            return peer;
        }
        let mine = &entries[entries.len() - self.hops..];
        let mut first = None;
        for e in mine {
            match e.parse::<IpAddr>() {
                Ok(ip) => {
                    first.get_or_insert(canonical(ip));
                }
                Err(_) => return peer,
            }
        }
        first.unwrap_or(peer)
    }

    pub fn is_proxy(&self, peer: IpAddr) -> bool {
        self.hops > 0 && self.proxies.iter().any(|n| n.contains(peer))
    }

    /// The rate limits' key for `ip`: IPv6 masked to `ipv6_prefix`.
    pub fn key(&self, ip: IpAddr) -> IpAddr {
        match canonical(ip) {
            IpAddr::V6(_) => mask(ip, self.ipv6_prefix.min(128)),
            v4 => v4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn nets_parse_and_contain() {
        let n: Net = "10.1.2.3/8".parse().unwrap();
        assert!(n.contains(ip("10.200.0.1")));
        assert!(!n.contains(ip("11.0.0.1")));
        assert!(n.contains(ip("::ffff:10.0.0.9")));
        let one: Net = "192.0.2.7".parse().unwrap();
        assert!(one.contains(ip("192.0.2.7")) && !one.contains(ip("192.0.2.8")));
        let v6: Net = "2001:db8::/32".parse().unwrap();
        assert!(v6.contains(ip("2001:db8:1::5")) && !v6.contains(ip("10.0.0.1")));
        assert!("10.0.0.0/33".parse::<Net>().is_err());
        assert!("nope".parse::<Net>().is_err());
    }

    #[test]
    fn forwarded_for_is_believed_only_from_a_trusted_proxy() {
        let trust = Trust {
            proxies: vec!["127.0.0.0/8".parse().unwrap()],
            hops: 1,
            ipv6_prefix: 64,
        };
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", HeaderValue::from_static("6.6.6.6"));
        h.append(
            "x-forwarded-for",
            HeaderValue::from_static("1.1.1.1, 203.0.113.5"),
        );
        // From the proxy: the rightmost entry, across lines.
        assert_eq!(trust.client(&h, ip("127.0.0.1")), ip("203.0.113.5"));
        // From anyone else: the peer.
        assert_eq!(trust.client(&h, ip("198.51.100.1")), ip("198.51.100.1"));
        // Malformed rightmost entry: the peer.
        let mut bad = HeaderMap::new();
        bad.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4, junk"));
        assert_eq!(trust.client(&bad, ip("127.0.0.1")), ip("127.0.0.1"));
        // IPv6 keys are masked.
        assert_eq!(trust.key(ip("2001:db8:1:2:3::9")), ip("2001:db8:1:2::"));
    }
}
