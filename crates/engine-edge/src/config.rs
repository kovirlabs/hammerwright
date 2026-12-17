//! `edge.toml`: the listener, the trust rule, the upstream engine nodes and
//! the ordered rules. Every rule says what happens when it cannot decide
//! (`fail = "open"` or `"closed"`); a rule without it is refused, so the
//! edge never starts on a guess.

use std::net::SocketAddr;

use serde::Deserialize;

use crate::net::Net;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: Listen,
    #[serde(default)]
    pub forwarded: Forwarded,
    pub upstream: Upstream,
    /// Other edge doors of the same cell that share the rate-limit counts.
    pub cluster: Option<Cluster>,
    #[serde(default, rename = "rule")]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    pub addr: SocketAddr,
    /// A client must send its whole request head within this time.
    #[serde(default = "d_header_read_timeout_ms")]
    pub header_read_timeout_ms: u64,
    /// Rate-limit buckets kept in memory before the store reports full.
    #[serde(default = "d_counters")]
    pub counters: usize,
    /// Where `/_edge/status` is served: a loopback address only. None: no
    /// status listener.
    pub status: Option<SocketAddr>,
}

/// Rate-limit counts shared with the cell's other doors: each door counts
/// locally and sends what it let through to every peer each `interval_ms`,
/// over UDP, signed with the key in `key_file`. No consensus: a door adds
/// what its peers report to its own buckets.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cluster {
    /// This door's UDP address, as its peers list it.
    pub bind: SocketAddr,
    /// The other doors' `bind` addresses.
    pub peers: Vec<SocketAddr>,
    /// The shared HMAC key (at least 32 bytes), readable by its owner only
    /// (mode 0600 or tighter; checked at start).
    pub key_file: std::path::PathBuf,
    #[serde(default = "d_interval_ms")]
    pub interval_ms: u64,
    /// A peer not heard from for this long is lost: rate rules with
    /// `fail = "closed"` then allow their limit divided by the doors.
    #[serde(default = "d_peer_timeout_ms")]
    pub peer_timeout_ms: u64,
    /// A message sent longer ago than this (by the sender's clock) is
    /// stale and dropped.
    #[serde(default = "d_max_age_ms")]
    pub max_age_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forwarded {
    /// Proxies in front of the edge (Caddy doing TLS) whose
    /// `X-Forwarded-For` is believed. Empty: the peer is the client.
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    #[serde(default = "d_hops")]
    pub hops: usize,
    #[serde(default = "d_ipv6_prefix")]
    pub ipv6_prefix: u8,
}

impl Default for Forwarded {
    fn default() -> Self {
        Forwarded {
            trusted_proxies: Vec::new(),
            hops: d_hops(),
            ipv6_prefix: d_ipv6_prefix(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// Engine nodes, `host:port`, taken in turn.
    pub nodes: Vec<SocketAddr>,
    /// Polled on every node; a node answering anything but 2xx gets no
    /// traffic until it answers 2xx again.
    #[serde(default = "d_health_path")]
    pub health_path: String,
    /// Asked when the health check fails, to tell a node that is up but
    /// not ready (draining, say) from one that is down. Never routes.
    #[serde(default = "d_alive_path")]
    pub alive_path: String,
    #[serde(default = "d_health_interval_ms")]
    pub health_interval_ms: u64,
    #[serde(default = "d_health_timeout_ms")]
    pub health_timeout_ms: u64,
    /// Failed requests in a row (refused connection, 502-504 from the
    /// node, a timeout without a request body) before a node is ejected...
    #[serde(default = "d_eject_after")]
    pub eject_after: u32,
    /// ...for this long.
    #[serde(default = "d_eject_ms")]
    pub eject_ms: u64,
    #[serde(default = "d_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    /// Until the node's response head arrives (a stream then runs on).
    #[serde(default = "d_response_timeout_ms")]
    pub response_timeout_ms: u64,
}

/// What a rule does when it cannot decide (the counters are full, the
/// client's address cannot be read, a path cannot be decoded).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fail {
    /// Let the request on.
    Open,
    /// Refuse it.
    Closed,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rule {
    Limits(LimitsRule),
    Sanity(SanityRule),
    Ip(IpRule),
    RateIp(RateIpRule),
    RateKey(RateKeyRule),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsRule {
    pub fail: Option<Fail>,
    /// Open connections; one more is closed at once, before it is read.
    #[serde(default = "d_max_connections")]
    pub max_connections: usize,
    /// The request head's size (at least 8192: the HTTP parser's floor).
    #[serde(default = "d_max_header_bytes")]
    pub max_header_bytes: usize,
    #[serde(default = "d_max_headers")]
    pub max_headers: usize,
    #[serde(default = "d_max_uri_bytes")]
    pub max_uri_bytes: usize,
    #[serde(default = "d_max_body_bytes")]
    pub max_body_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SanityRule {
    pub fail: Option<Fail>,
    #[serde(default = "d_methods")]
    pub methods: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpRule {
    pub fail: Option<Fail>,
    /// When not empty, only these networks pass.
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateIpRule {
    pub fail: Option<Fail>,
    pub per_second: f64,
    pub burst: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateKeyRule {
    pub fail: Option<Fail>,
    /// The request header naming the key (`x-api-key`); requests without
    /// it skip this rule.
    pub header: String,
    pub per_second: f64,
    pub burst: u32,
}

impl Rule {
    pub fn kind(&self) -> &'static str {
        match self {
            Rule::Limits(_) => "limits",
            Rule::Sanity(_) => "sanity",
            Rule::Ip(_) => "ip",
            Rule::RateIp(_) => "rate_ip",
            Rule::RateKey(_) => "rate_key",
        }
    }

    /// Where the rule runs: cheapest first. Rules must be listed in this
    /// order.
    pub fn rank(&self) -> u8 {
        match self {
            Rule::Limits(_) => 0,
            Rule::Sanity(_) => 1,
            Rule::Ip(_) => 2,
            Rule::RateIp(_) => 3,
            Rule::RateKey(_) => 4,
        }
    }

    /// A rate rule's bucket shape.
    pub fn rate(&self) -> Option<crate::counter::Limit> {
        match self {
            Rule::RateIp(RateIpRule {
                per_second, burst, ..
            })
            | Rule::RateKey(RateKeyRule {
                per_second, burst, ..
            }) => Some(crate::counter::Limit {
                per_second: *per_second,
                burst: *burst,
            }),
            _ => None,
        }
    }

    pub fn fail(&self) -> Option<Fail> {
        match self {
            Rule::Limits(r) => r.fail,
            Rule::Sanity(r) => r.fail,
            Rule::Ip(r) => r.fail,
            Rule::RateIp(r) => r.fail,
            Rule::RateKey(r) => r.fail,
        }
    }
}

/// The stage order, cheapest first, as the error message names it.
pub const ORDER: &str = "limits, sanity, ip, rate_ip, rate_key";

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        c.validate()?;
        Ok(c)
    }

    /// Everything `--check-config` checks beyond the file's shape.
    pub fn validate(&self) -> Result<(), String> {
        if self.upstream.nodes.is_empty() {
            return Err("[upstream] nodes is empty: name at least one engine node".into());
        }
        if !self.upstream.health_path.starts_with('/') {
            return Err("[upstream] health_path must start with /".into());
        }
        if !self.upstream.alive_path.starts_with('/') {
            return Err("[upstream] alive_path must start with /".into());
        }
        for (k, v) in [
            ("health_interval_ms", self.upstream.health_interval_ms),
            ("health_timeout_ms", self.upstream.health_timeout_ms),
            ("connect_timeout_ms", self.upstream.connect_timeout_ms),
            ("response_timeout_ms", self.upstream.response_timeout_ms),
        ] {
            if v == 0 {
                return Err(format!("[upstream] {k} must be above 0"));
            }
        }
        if self.upstream.eject_after == 0 {
            return Err("[upstream] eject_after must be at least 1".into());
        }
        if self.listen.counters == 0 {
            return Err("[listen] counters must be above 0".into());
        }
        if let Some(a) = self.listen.status
            && !a.ip().is_loopback()
        {
            return Err(format!(
                "[listen] status must be a loopback address (127.0.0.1 or ::1), not {a}"
            ));
        }
        if let Some(c) = &self.cluster {
            if c.peers.is_empty() {
                return Err("[cluster] peers is empty: list the other doors".into());
            }
            if c.peers.contains(&c.bind) {
                return Err("[cluster] peers must not list this door's own bind".into());
            }
            let mut seen = std::collections::HashSet::new();
            if !c.peers.iter().all(|p| seen.insert(p)) {
                return Err("[cluster] peers lists a door twice".into());
            }
            if c.interval_ms == 0 {
                return Err("[cluster] interval_ms must be above 0".into());
            }
            if c.peer_timeout_ms <= c.interval_ms {
                return Err("[cluster] peer_timeout_ms must be above interval_ms".into());
            }
            if c.max_age_ms < c.interval_ms {
                return Err("[cluster] max_age_ms must be at least interval_ms".into());
            }
        }
        for p in &self.forwarded.trusted_proxies {
            p.parse::<Net>()
                .map_err(|e| format!("[forwarded] trusted_proxies: {e}"))?;
        }
        if self.forwarded.ipv6_prefix > 128 {
            return Err("[forwarded] ipv6_prefix must be 0 to 128".into());
        }
        if !self.forwarded.trusted_proxies.is_empty() && self.forwarded.hops == 0 {
            return Err("[forwarded] hops must be at least 1 when proxies are trusted".into());
        }
        let mut rank = 0;
        let mut limits = 0;
        for (i, r) in self.rules.iter().enumerate() {
            let n = i + 1;
            let kind = r.kind();
            if r.fail().is_none() {
                return Err(format!(
                    "rule {n} ({kind}) has no fail mode: add fail = \"open\" or fail = \"closed\""
                ));
            }
            if r.rank() < rank {
                return Err(format!(
                    "rule {n} ({kind}) is out of order: rules run cheapest first ({ORDER})"
                ));
            }
            rank = r.rank();
            match r {
                Rule::Limits(l) => {
                    limits += 1;
                    if limits > 1 {
                        return Err(format!("rule {n} (limits): only one limits rule"));
                    }
                    if l.max_header_bytes < 8192 {
                        return Err(format!(
                            "rule {n} (limits): max_header_bytes must be at least 8192"
                        ));
                    }
                    if l.max_connections == 0 || l.max_headers == 0 || l.max_uri_bytes == 0 {
                        return Err(format!("rule {n} (limits): limits must be above 0"));
                    }
                }
                Rule::Sanity(s) => {
                    if s.methods.is_empty() {
                        return Err(format!("rule {n} (sanity): methods is empty"));
                    }
                    for m in &s.methods {
                        hyper::Method::from_bytes(m.as_bytes())
                            .map_err(|_| format!("rule {n} (sanity): {m:?} is not a method"))?;
                    }
                }
                Rule::Ip(ip) => {
                    for a in ip.allow.iter().chain(&ip.deny) {
                        a.parse::<Net>()
                            .map_err(|e| format!("rule {n} (ip): {e}"))?;
                    }
                }
                Rule::RateIp(RateIpRule {
                    per_second, burst, ..
                })
                | Rule::RateKey(RateKeyRule {
                    per_second, burst, ..
                }) => {
                    if !(per_second.is_finite() && *per_second > 0.0) || *burst == 0 {
                        return Err(format!(
                            "rule {n} ({kind}): per_second and burst must be above 0"
                        ));
                    }
                    if let Rule::RateKey(k) = r {
                        hyper::header::HeaderName::from_bytes(k.header.as_bytes()).map_err(
                            |_| format!("rule {n} (rate_key): {:?} is not a header name", k.header),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn d_interval_ms() -> u64 {
    100
}
fn d_peer_timeout_ms() -> u64 {
    1_000
}
fn d_max_age_ms() -> u64 {
    5_000
}
fn d_header_read_timeout_ms() -> u64 {
    10_000
}
fn d_counters() -> usize {
    1 << 20
}
fn d_hops() -> usize {
    1
}
fn d_ipv6_prefix() -> u8 {
    64
}
fn d_health_path() -> String {
    "/_engine/ready".into()
}
fn d_alive_path() -> String {
    "/_engine/alive".into()
}
fn d_health_interval_ms() -> u64 {
    2_000
}
fn d_health_timeout_ms() -> u64 {
    1_000
}
fn d_eject_after() -> u32 {
    3
}
fn d_eject_ms() -> u64 {
    10_000
}
fn d_connect_timeout_ms() -> u64 {
    1_000
}
fn d_response_timeout_ms() -> u64 {
    30_000
}
fn d_max_connections() -> usize {
    4096
}
fn d_max_header_bytes() -> usize {
    16 * 1024
}
fn d_max_headers() -> usize {
    100
}
fn d_max_uri_bytes() -> usize {
    8 * 1024
}
fn d_max_body_bytes() -> u64 {
    64 * 1024 * 1024
}
fn d_methods() -> Vec<String> {
    ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]
        .map(String::from)
        .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str =
        "[listen]\naddr = \"127.0.0.1:0\"\n[upstream]\nnodes = [\"127.0.0.1:3000\"]\n";

    #[test]
    fn the_shipped_example_is_valid() {
        let text = include_str!("../../../deploy/edge.toml");
        let c = Config::parse(text).unwrap();
        assert_eq!(c.upstream.health_path, "/_engine/ready");
        assert_eq!(c.upstream.alive_path, "/_engine/alive");
        assert!(c.rules.iter().all(|r| r.fail().is_some()));
    }

    #[test]
    fn a_rule_without_a_fail_mode_is_refused() {
        let e = Config::parse(&format!(
            "{HEAD}[[rule]]\nkind = \"rate_ip\"\nper_second = 5\nburst = 10\n"
        ))
        .unwrap_err();
        assert!(e.contains("rule 1 (rate_ip) has no fail mode"), "{e}");
        let e = Config::parse(&format!(
            "{HEAD}[[rule]]\nkind = \"ip\"\nfail = \"maybe\"\n"
        ))
        .unwrap_err();
        assert!(e.contains("maybe"), "{e}");
    }

    #[test]
    fn rules_must_run_cheapest_first() {
        let e = Config::parse(&format!(
            "{HEAD}[[rule]]\nkind = \"rate_ip\"\nfail = \"open\"\nper_second = 5\nburst = 10\n\
             [[rule]]\nkind = \"sanity\"\nfail = \"closed\"\n"
        ))
        .unwrap_err();
        assert!(e.contains("rule 2 (sanity) is out of order"), "{e}");
    }

    #[test]
    fn bad_values_are_refused() {
        for (extra, want) in [
            (
                "[[rule]]\nkind = \"limits\"\nfail = \"closed\"\nmax_header_bytes = 100\n",
                "8192",
            ),
            (
                "[[rule]]\nkind = \"ip\"\nfail = \"closed\"\ndeny = [\"10.0.0.0/40\"]\n",
                "prefix",
            ),
            (
                "[[rule]]\nkind = \"sanity\"\nfail = \"closed\"\nmethods = [\"G T\"]\n",
                "not a method",
            ),
            (
                "[[rule]]\nkind = \"rate_key\"\nfail = \"open\"\nheader = \"x key\"\nper_second = 1\nburst = 1\n",
                "header name",
            ),
            (
                "[[rule]]\nkind = \"rate_ip\"\nfail = \"open\"\nper_second = 0\nburst = 1\n",
                "above 0",
            ),
            (
                "[[rule]]\nkind = \"limits\"\nfail = \"open\"\nbogus = 1\n",
                "bogus",
            ),
        ] {
            let e = Config::parse(&format!("{HEAD}{extra}")).unwrap_err();
            assert!(e.contains(want), "{extra}: {e}");
        }
        let e = Config::parse("[listen]\naddr = \"127.0.0.1:0\"\n[upstream]\nnodes = []\n")
            .unwrap_err();
        assert!(e.contains("nodes is empty"), "{e}");
    }

    #[test]
    fn the_status_listener_and_the_cluster_are_checked() {
        let up = "[upstream]\nnodes = [\"127.0.0.1:1\"]\n";
        let e = Config::parse(&format!(
            "[listen]\naddr = \"127.0.0.1:0\"\nstatus = \"0.0.0.0:9180\"\n{up}"
        ))
        .unwrap_err();
        assert!(e.contains("loopback"), "{e}");
        let ok = format!("[listen]\naddr = \"127.0.0.1:0\"\nstatus = \"[::1]:9180\"\n{up}");
        assert!(Config::parse(&ok).is_ok());
        let cluster = |body: &str| {
            Config::parse(&format!(
                "[listen]\naddr = \"127.0.0.1:0\"\n{up}[cluster]\nbind = \"10.0.0.1:9190\"\nkey_file = \"k\"\n{body}"
            ))
        };
        for (body, want) in [
            ("peers = []", "peers is empty"),
            ("peers = [\"10.0.0.1:9190\"]", "own bind"),
            ("peers = [\"10.0.0.2:9190\", \"10.0.0.2:9190\"]", "twice"),
            (
                "peers = [\"10.0.0.2:9190\"]\ninterval_ms = 0",
                "interval_ms",
            ),
            (
                "peers = [\"10.0.0.2:9190\"]\npeer_timeout_ms = 50",
                "peer_timeout_ms",
            ),
        ] {
            let e = cluster(body).unwrap_err();
            assert!(e.contains(want), "{body}: {e}");
        }
        assert!(cluster("peers = [\"10.0.0.2:9190\"]").is_ok());
    }
}
