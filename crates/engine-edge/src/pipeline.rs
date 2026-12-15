//! The pipeline: the configured rules as stages, run in order, cheapest
//! first, before a request is proxied. A stage passes, refuses, or cannot
//! decide; then its `fail` mode decides.

use std::hash::Hasher;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use hyper::header::HeaderName;
use hyper::{HeaderMap, Method, StatusCode, Uri};

use crate::config::{self, Fail, Rule};
use crate::counter::{CounterKey, CounterStore, Limit, Subject, Take};
use crate::net::{Net, Trust};

/// What a stage sees of a request: only the head (the body is the proxy's).
pub struct Head<'a> {
    pub method: &'a Method,
    pub uri: &'a Uri,
    pub headers: &'a HeaderMap,
    /// As [`Trust::client`] named it; `None`: behind a trusted proxy whose
    /// forwarded entry is missing or not an address (the client is unknown,
    /// and the stages that need it fall back to their `fail` mode).
    pub client: Option<IpAddr>,
    pub now: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub retry_after: Option<u32>,
    pub stage: &'static str,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Refuse(Refusal),
    /// The stage could not decide; its fail mode does.
    Unknown(&'static str),
}

pub trait Stage: Send + Sync {
    fn name(&self) -> &'static str;
    /// Declared by every rule; the pipeline applies it to `Unknown`.
    fn fail(&self) -> Fail;
    /// The refusal a closed stage gives when it cannot decide.
    fn closed(&self, reason: &'static str) -> Refusal;
    fn check(&self, head: &Head) -> Verdict;
}

fn refuse(stage: &'static str, status: StatusCode, reason: &'static str) -> Verdict {
    Verdict::Refuse(Refusal {
        status,
        retry_after: None,
        stage,
        reason,
    })
}

/// Connection and head limits. The connection count and the head's raw
/// size are also enforced by the listener before a request exists; this
/// stage checks what the parser hands over.
pub struct Limits {
    pub fail: Fail,
    pub max_connections: usize,
    pub max_header_bytes: usize,
    pub max_headers: usize,
    pub max_uri_bytes: usize,
    pub max_body_bytes: u64,
}

impl Stage for Limits {
    fn name(&self) -> &'static str {
        "limits"
    }
    fn fail(&self) -> Fail {
        self.fail
    }
    fn closed(&self, reason: &'static str) -> Refusal {
        Refusal {
            status: StatusCode::BAD_REQUEST,
            retry_after: None,
            stage: "limits",
            reason,
        }
    }
    fn check(&self, h: &Head) -> Verdict {
        if h.uri.path_and_query().map_or(0, |p| p.as_str().len()) > self.max_uri_bytes {
            return refuse("limits", StatusCode::URI_TOO_LONG, "uri too long");
        }
        if h.headers.len() > self.max_headers {
            return refuse(
                "limits",
                StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
                "too many headers",
            );
        }
        let bytes: usize = h
            .headers
            .iter()
            .map(|(k, v)| k.as_str().len() + v.len() + 4)
            .sum();
        if bytes > self.max_header_bytes {
            return refuse(
                "limits",
                StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
                "headers too large",
            );
        }
        if let Some(cl) = h.headers.get(hyper::header::CONTENT_LENGTH) {
            match cl.to_str().ok().and_then(|s| s.parse::<u64>().ok()) {
                Some(n) if n > self.max_body_bytes => {
                    return refuse("limits", StatusCode::PAYLOAD_TOO_LARGE, "body too large");
                }
                Some(_) => {}
                None => return Verdict::Unknown("unreadable content-length"),
            }
        }
        Verdict::Pass
    }
}

/// Method and path sanity: a listed method, an origin-form path with no
/// dot segments, NUL, backslash or broken percent-encoding.
pub struct Sanity {
    pub fail: Fail,
    pub methods: Vec<Method>,
}

impl Stage for Sanity {
    fn name(&self) -> &'static str {
        "sanity"
    }
    fn fail(&self) -> Fail {
        self.fail
    }
    fn closed(&self, reason: &'static str) -> Refusal {
        Refusal {
            status: StatusCode::BAD_REQUEST,
            retry_after: None,
            stage: "sanity",
            reason,
        }
    }
    fn check(&self, h: &Head) -> Verdict {
        if !self.methods.contains(h.method) {
            return refuse("sanity", StatusCode::METHOD_NOT_ALLOWED, "method");
        }
        if h.uri.scheme().is_some() || h.uri.authority().is_some() {
            return refuse("sanity", StatusCode::BAD_REQUEST, "not origin-form");
        }
        let path = h.uri.path();
        if !path.starts_with('/') {
            return refuse("sanity", StatusCode::BAD_REQUEST, "path");
        }
        match decode(path.as_bytes()) {
            Decoded::Broken => refuse("sanity", StatusCode::BAD_REQUEST, "percent-encoding"),
            Decoded::Bad => refuse("sanity", StatusCode::BAD_REQUEST, "path"),
            Decoded::NotUtf8 => Verdict::Unknown("path is not UTF-8"),
            Decoded::Ok => Verdict::Pass,
        }
    }
}

enum Decoded {
    Ok,
    /// A dot segment, NUL or backslash, raw or encoded.
    Bad,
    Broken,
    NotUtf8,
}

/// Checks the path's segments, decoded. A path without `%` (most) is
/// checked in place, without a copy.
fn decode(raw: &[u8]) -> Decoded {
    if !raw.contains(&b'%') {
        return segments(raw);
    }
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if b == b'%' {
            let (Some(hi), Some(lo)) = (
                raw.get(i + 1).copied().and_then(hex),
                raw.get(i + 2).copied().and_then(hex),
            ) else {
                return Decoded::Broken;
            };
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    match segments(&out) {
        Decoded::Ok if std::str::from_utf8(&out).is_err() => Decoded::NotUtf8,
        d => d,
    }
}

fn segments(path: &[u8]) -> Decoded {
    if path.iter().any(|&b| b == 0 || b == b'\\') {
        return Decoded::Bad;
    }
    if path.split(|&b| b == b'/').any(|s| s == b"." || s == b"..") {
        return Decoded::Bad;
    }
    Decoded::Ok
}

/// Allow and deny lists of networks, on the client [`Trust`] named.
pub struct IpRules {
    pub fail: Fail,
    pub allow: Vec<Net>,
    pub deny: Vec<Net>,
}

impl Stage for IpRules {
    fn name(&self) -> &'static str {
        "ip"
    }
    fn fail(&self) -> Fail {
        self.fail
    }
    fn closed(&self, reason: &'static str) -> Refusal {
        Refusal {
            status: StatusCode::FORBIDDEN,
            retry_after: None,
            stage: "ip",
            reason,
        }
    }
    fn check(&self, h: &Head) -> Verdict {
        let Some(client) = h.client else {
            return Verdict::Unknown("client unknown");
        };
        if self.deny.iter().any(|n| n.contains(client)) {
            return refuse("ip", StatusCode::FORBIDDEN, "denied");
        }
        if !self.allow.is_empty() && !self.allow.iter().any(|n| n.contains(client)) {
            return refuse("ip", StatusCode::FORBIDDEN, "not allowed");
        }
        Verdict::Pass
    }
}

/// What a rate limit counts.
pub enum RateBy {
    /// The client's network (IPv6 masked to the trust rule's prefix).
    Ip(Trust),
    /// A header's value; requests without the header skip the stage.
    Key(HeaderName),
}

/// A token-bucket rate limit, counted in a [`CounterStore`].
pub struct Rate {
    pub fail: Fail,
    pub rule: u16,
    pub by: RateBy,
    pub limit: Limit,
    pub store: Arc<dyn CounterStore>,
    /// SipHash keys for header values ([`crate::cluster::hash_keys`]).
    pub hash_keys: (u64, u64),
}

impl Stage for Rate {
    fn name(&self) -> &'static str {
        match self.by {
            RateBy::Ip(_) => "rate_ip",
            RateBy::Key(_) => "rate_key",
        }
    }
    fn fail(&self) -> Fail {
        self.fail
    }
    fn closed(&self, reason: &'static str) -> Refusal {
        Refusal {
            status: StatusCode::SERVICE_UNAVAILABLE,
            retry_after: Some(1),
            stage: self.name(),
            reason,
        }
    }
    fn check(&self, h: &Head) -> Verdict {
        let subject = match &self.by {
            RateBy::Ip(trust) => {
                let Some(client) = h.client else {
                    return Verdict::Unknown("client unknown");
                };
                Subject::Net(trust.key(client))
            }
            RateBy::Key(name) => {
                let Some(v) = h.headers.get(name) else {
                    return Verdict::Pass;
                };
                let (k0, k1) = self.hash_keys;
                let mut hs = siphasher::sip::SipHasher13::new_with_keys(k0, k1);
                hs.write(v.as_bytes());
                Subject::Key(hs.finish())
            }
        };
        let key = CounterKey {
            rule: self.rule,
            subject,
        };
        match self.store.take(key, self.limit, h.now) {
            Ok(Take::Allowed) => Verdict::Pass,
            Ok(Take::Limited { retry_after }) => Verdict::Refuse(Refusal {
                status: StatusCode::TOO_MANY_REQUESTS,
                retry_after: Some(retry_after),
                stage: self.name(),
                reason: "rate limited",
            }),
            Err(_) => Verdict::Unknown("counter store cannot say"),
        }
    }
}

/// The stages in order.
pub struct Pipeline {
    stages: Vec<Box<dyn Stage>>,
    /// From the limits rule, for the listener and the proxy.
    pub limits: Option<LimitsView>,
}

#[derive(Debug, Clone, Copy)]
pub struct LimitsView {
    pub max_connections: usize,
    pub max_header_bytes: usize,
    pub max_headers: usize,
    pub max_body_bytes: u64,
}

impl Pipeline {
    /// Builds the stages from validated rules ([`config::Config::validate`]).
    pub fn build(
        rules: &[Rule],
        trust: &Trust,
        store: Arc<dyn CounterStore>,
        hash_keys: (u64, u64),
    ) -> Result<Pipeline, String> {
        let mut stages: Vec<Box<dyn Stage>> = Vec::with_capacity(rules.len());
        let mut limits = None;
        for (i, r) in rules.iter().enumerate() {
            let fail = r
                .fail()
                .ok_or_else(|| format!("rule {} ({}) has no fail mode", i + 1, r.kind()))?;
            let rule = u16::try_from(i).map_err(|_| "too many rules".to_string())?;
            let stage: Box<dyn Stage> = match r {
                Rule::Limits(l) => {
                    limits = Some(LimitsView {
                        max_connections: l.max_connections,
                        max_header_bytes: l.max_header_bytes,
                        max_headers: l.max_headers,
                        max_body_bytes: l.max_body_bytes,
                    });
                    Box::new(Limits {
                        fail,
                        max_connections: l.max_connections,
                        max_header_bytes: l.max_header_bytes,
                        max_headers: l.max_headers,
                        max_uri_bytes: l.max_uri_bytes,
                        max_body_bytes: l.max_body_bytes,
                    })
                }
                Rule::Sanity(s) => Box::new(Sanity {
                    fail,
                    methods: s
                        .methods
                        .iter()
                        .map(|m| Method::from_bytes(m.as_bytes()).map_err(|e| e.to_string()))
                        .collect::<Result<_, _>>()?,
                }),
                Rule::Ip(ip) => Box::new(IpRules {
                    fail,
                    allow: parse_nets(&ip.allow)?,
                    deny: parse_nets(&ip.deny)?,
                }),
                Rule::RateIp(config::RateIpRule {
                    per_second, burst, ..
                }) => Box::new(Rate {
                    fail,
                    rule,
                    by: RateBy::Ip(trust.clone()),
                    limit: Limit {
                        per_second: *per_second,
                        burst: *burst,
                    },
                    store: store.clone(),
                    hash_keys,
                }),
                Rule::RateKey(k) => Box::new(Rate {
                    fail,
                    rule,
                    by: RateBy::Key(
                        HeaderName::from_bytes(k.header.as_bytes()).map_err(|e| e.to_string())?,
                    ),
                    limit: Limit {
                        per_second: k.per_second,
                        burst: k.burst,
                    },
                    store: store.clone(),
                    hash_keys,
                }),
            };
            stages.push(stage);
        }
        Ok(Pipeline { stages, limits })
    }

    pub fn from_stages(stages: Vec<Box<dyn Stage>>) -> Pipeline {
        Pipeline {
            stages,
            limits: None,
        }
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.stages.iter().map(|s| s.name()).collect()
    }

    /// Runs every stage in order; the first refusal stops the request, so a
    /// later (dearer) stage never runs, nor spends a token, for it.
    pub fn run(&self, head: &Head) -> Result<(), Refusal> {
        for s in &self.stages {
            match s.check(head) {
                Verdict::Pass => {}
                Verdict::Refuse(r) => return Err(r),
                Verdict::Unknown(reason) => match s.fail() {
                    Fail::Open => {}
                    Fail::Closed => return Err(s.closed(reason)),
                },
            }
        }
        Ok(())
    }
}

fn parse_nets(list: &[String]) -> Result<Vec<Net>, String> {
    list.iter().map(|s| s.parse()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counter::{MemoryStore, StoreError};
    use hyper::header::HeaderValue;

    struct Req {
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        client: Option<IpAddr>,
    }

    fn req(method: &str, uri: &str) -> Req {
        Req {
            method: method.parse().unwrap(),
            uri: uri.parse().unwrap(),
            headers: HeaderMap::new(),
            client: Some("198.51.100.7".parse().unwrap()),
        }
    }

    impl Req {
        fn head(&self) -> Head<'_> {
            Head {
                method: &self.method,
                uri: &self.uri,
                headers: &self.headers,
                client: self.client,
                now: Instant::now(),
            }
        }
    }

    fn limits(fail: Fail) -> Limits {
        Limits {
            fail,
            max_connections: 10,
            max_header_bytes: 200,
            max_headers: 3,
            max_uri_bytes: 30,
            max_body_bytes: 100,
        }
    }

    #[test]
    fn limits_refuse_oversized_heads_and_bodies() {
        let l = limits(Fail::Closed);
        assert_eq!(l.check(&req("GET", "/").head()), Verdict::Pass);
        let long = req("GET", &format!("/{}", "a".repeat(40)));
        assert!(matches!(l.check(&long.head()), Verdict::Refuse(r) if r.status == 414));
        let mut many = req("GET", "/");
        for n in ["a", "b", "c", "d"] {
            many.headers.insert(
                HeaderName::from_bytes(n.as_bytes()).unwrap(),
                HeaderValue::from_static("1"),
            );
        }
        assert!(matches!(l.check(&many.head()), Verdict::Refuse(r) if r.status == 431));
        let mut big = req("GET", "/");
        big.headers
            .insert("x-big", HeaderValue::from_str(&"b".repeat(300)).unwrap());
        assert!(matches!(l.check(&big.head()), Verdict::Refuse(r) if r.status == 431));
        let mut body = req("POST", "/");
        body.headers
            .insert("content-length", HeaderValue::from_static("101"));
        assert!(matches!(l.check(&body.head()), Verdict::Refuse(r) if r.status == 413));
        body.headers
            .insert("content-length", HeaderValue::from_static("x"));
        assert!(matches!(l.check(&body.head()), Verdict::Unknown(_)));
    }

    #[test]
    fn sanity_refuses_odd_methods_and_paths() {
        let s = Sanity {
            fail: Fail::Closed,
            methods: vec![Method::GET, Method::POST],
        };
        assert_eq!(s.check(&req("GET", "/a/b.c?x=..").head()), Verdict::Pass);
        assert_eq!(s.check(&req("GET", "/caf%C3%A9").head()), Verdict::Pass);
        for (m, u, status) in [
            ("DELETE", "/", 405),
            ("GET", "/a/../etc", 400),
            ("GET", "/a/%2e%2E/etc", 400),
            ("GET", "/a/./b", 400),
            ("GET", "/a%00b", 400),
            ("GET", "/a%5cb", 400),
            ("GET", "/a%zz", 400),
            ("GET", "/a%2", 400),
            ("GET", "http://example.com/", 400),
        ] {
            assert!(
                matches!(s.check(&req(m, u).head()), Verdict::Refuse(r) if r.status == status),
                "{m} {u}"
            );
        }
        assert!(matches!(
            s.check(&req("GET", "/%ff").head()),
            Verdict::Unknown(_)
        ));
    }

    #[test]
    fn ip_rules_deny_then_allow() {
        let ip = IpRules {
            fail: Fail::Closed,
            allow: vec!["198.51.100.0/24".parse().unwrap()],
            deny: vec!["198.51.100.66".parse().unwrap()],
        };
        assert_eq!(ip.check(&req("GET", "/").head()), Verdict::Pass);
        let mut r = req("GET", "/");
        r.client = Some("198.51.100.66".parse().unwrap());
        assert!(matches!(ip.check(&r.head()), Verdict::Refuse(x) if x.status == 403));
        r.client = Some("203.0.113.1".parse().unwrap());
        assert!(matches!(ip.check(&r.head()), Verdict::Refuse(x) if x.reason == "not allowed"));
        r.client = None;
        assert!(matches!(ip.check(&r.head()), Verdict::Unknown(_)));
    }

    fn rate(by: RateBy, fail: Fail, store: Arc<dyn CounterStore>) -> Rate {
        Rate {
            fail,
            rule: 0,
            by,
            limit: Limit {
                per_second: 1.0,
                burst: 2,
            },
            store,
            hash_keys: (1, 2),
        }
    }

    #[test]
    fn rate_limits_count_per_network_and_per_key() {
        let store: Arc<dyn CounterStore> = Arc::new(MemoryStore::new(1024));
        let trust = Trust {
            proxies: vec![],
            hops: 1,
            ipv6_prefix: 64,
        };
        let by_ip = rate(RateBy::Ip(trust), Fail::Open, store.clone());
        let mut a = req("GET", "/");
        a.client = Some("2001:db8::1".parse().unwrap());
        let mut b = req("GET", "/");
        b.client = Some("2001:db8::2".parse().unwrap()); // same /64
        assert_eq!(by_ip.check(&a.head()), Verdict::Pass);
        assert_eq!(by_ip.check(&b.head()), Verdict::Pass);
        assert!(matches!(by_ip.check(&a.head()),
            Verdict::Refuse(r) if r.status == 429 && r.retry_after == Some(1)));

        let by_key = rate(
            RateBy::Key(HeaderName::from_static("x-api-key")),
            Fail::Open,
            store,
        );
        let none = req("GET", "/");
        for _ in 0..5 {
            assert_eq!(by_key.check(&none.head()), Verdict::Pass, "no key: skipped");
        }
        let mut k = req("GET", "/");
        k.headers
            .insert("x-api-key", HeaderValue::from_static("k1"));
        assert_eq!(by_key.check(&k.head()), Verdict::Pass);
        assert_eq!(by_key.check(&k.head()), Verdict::Pass);
        assert!(matches!(by_key.check(&k.head()), Verdict::Refuse(r) if r.status == 429));
        k.headers
            .insert("x-api-key", HeaderValue::from_static("k2"));
        assert_eq!(by_key.check(&k.head()), Verdict::Pass);
    }

    /// A store that always fails, as a shared store might when its link is
    /// down.
    struct Broken;
    impl CounterStore for Broken {
        fn take(&self, _: CounterKey, _: Limit, _: Instant) -> Result<Take, StoreError> {
            Err(StoreError::Unavailable("down".into()))
        }
    }

    fn trust() -> Trust {
        Trust {
            proxies: vec![],
            hops: 1,
            ipv6_prefix: 64,
        }
    }

    #[test]
    fn fail_open_lets_through_and_fail_closed_refuses() {
        let r = req("GET", "/");
        let open = Pipeline::from_stages(vec![Box::new(rate(
            RateBy::Ip(trust()),
            Fail::Open,
            Arc::new(Broken),
        ))]);
        assert_eq!(open.run(&r.head()), Ok(()));
        let closed = Pipeline::from_stages(vec![Box::new(rate(
            RateBy::Ip(trust()),
            Fail::Closed,
            Arc::new(Broken),
        ))]);
        let e = closed.run(&r.head()).unwrap_err();
        assert_eq!((e.status.as_u16(), e.stage), (503, "rate_ip"));

        let san = |fail| {
            Pipeline::from_stages(vec![Box::new(Sanity {
                fail,
                methods: vec![Method::GET],
            })])
        };
        let odd = req("GET", "/%ff");
        assert_eq!(san(Fail::Open).run(&odd.head()), Ok(()));
        assert_eq!(san(Fail::Closed).run(&odd.head()).unwrap_err().status, 400);
    }

    #[test]
    fn stages_run_in_order_and_a_refusal_spends_no_later_token() {
        let text = format!(
            "{}{}",
            "[listen]\naddr = \"127.0.0.1:0\"\n[upstream]\nnodes = [\"127.0.0.1:1\"]\n",
            "[[rule]]\nkind = \"limits\"\nfail = \"closed\"\n\
             [[rule]]\nkind = \"sanity\"\nfail = \"closed\"\n\
             [[rule]]\nkind = \"ip\"\nfail = \"closed\"\ndeny = [\"203.0.113.0/24\"]\n\
             [[rule]]\nkind = \"rate_ip\"\nfail = \"open\"\nper_second = 0.001\nburst = 1\n\
             [[rule]]\nkind = \"rate_key\"\nfail = \"open\"\nheader = \"x-api-key\"\nper_second = 1\nburst = 1\n"
        );
        let cfg = config::Config::parse(&text).unwrap();
        let store = Arc::new(MemoryStore::new(1024));
        let p = Pipeline::build(&cfg.rules, &trust(), store.clone(), (1, 2)).unwrap();
        assert_eq!(p.names(), ["limits", "sanity", "ip", "rate_ip", "rate_key"]);
        // Refused by sanity and by ip: the rate limit never runs.
        let mut bad = req("GET", "/../x");
        bad.client = Some("198.51.100.9".parse().unwrap());
        assert_eq!(p.run(&bad.head()).unwrap_err().stage, "sanity");
        let mut denied = req("GET", "/");
        denied.client = Some("203.0.113.4".parse().unwrap());
        assert_eq!(p.run(&denied.head()).unwrap_err().stage, "ip");
        assert!(store.is_empty(), "no token spent on refused requests");
        // The first good request from that client still has its one token.
        bad.uri = "/ok".parse().unwrap();
        assert_eq!(p.run(&bad.head()), Ok(()));
        assert_eq!(p.run(&bad.head()).unwrap_err().stage, "rate_ip");
    }
}
