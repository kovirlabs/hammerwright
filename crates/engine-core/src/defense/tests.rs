use super::crawler::{self, Checker, Resolve, Verdict};
use super::*;

#[test]
fn probes_are_classified_by_what_they_look_for() {
    let cases = [
        ("/wp-login.php", Some(Probe::WordPress)),
        ("/blog/wp-admin/install.php", Some(Probe::WordPress)),
        ("/wp-content/plugins/x/readme.txt", Some(Probe::WordPress)),
        ("/xmlrpc.php", Some(Probe::WordPress)),
        ("/wp-config.php.bak", Some(Probe::WordPress)),
        ("/phpMyAdmin/index.php", Some(Probe::DbAdmin)),
        ("/phpmyadmin4.8/", Some(Probe::DbAdmin)),
        ("/.git/config", Some(Probe::Vcs)),
        ("/app/.svn/entries", Some(Probe::Vcs)),
        ("/.env", Some(Probe::Secrets)),
        ("/api/.env.production", Some(Probe::Secrets)),
        ("/.aws/credentials", Some(Probe::Secrets)),
        ("/index.php", Some(Probe::Php)),
        ("/index.php/admin/login", Some(Probe::Php)),
        ("/shell.PHP5", Some(Probe::Php)),
        ("/default.aspx", Some(Probe::Asp)),
        ("/login.jsp", Some(Probe::Jsp)),
        ("/struts/save.action", Some(Probe::Jsp)),
        ("/cgi-bin/luci", Some(Probe::Cgi)),
        ("/test.cgi", Some(Probe::Cgi)),
    ];
    for (path, want) in cases {
        assert_eq!(probe(path), want, "{path}");
    }
}

#[test]
fn ordinary_paths_are_never_probes() {
    for path in [
        "/",
        "/blog/wp-vs-static-sites/",
        "/blog/wordpress-migration/",
        "/docs/php/",
        "/docs/env/",
        "/pl/",
        "/files/report.pdf",
        "/feed.xml",
        "/.well-known/security.txt",
        "/admin/",
        "/blog/how-to.do-less/",
        "/blog/what-is-adminer-like/",
        "/%2Eenv",
    ] {
        assert_eq!(probe(path), None, "{path}");
    }
}

fn site() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("public");
    std::fs::create_dir_all(root.join("blog")).unwrap();
    std::fs::write(root.join("about.html"), "about").unwrap();
    std::fs::create_dir_all(root.join(".engine-keys")).unwrap();
    let reflex = d.path().join("reflex");
    std::fs::create_dir_all(&reflex).unwrap();
    (d, root)
}

#[test]
fn misses_are_typos_strays_or_impossible() {
    let (_d, root) = site();
    let d = Defense::new(&Config::default(), &root, None);
    assert_eq!(d.classify("/blog/helo-world/"), Miss::Typo);
    assert_eq!(d.classify("/about/team/"), Miss::Typo);
    assert_eq!(d.classify("/admin/nope"), Miss::Typo);
    assert_eq!(d.classify("/shop/"), Miss::Stray);
    assert_eq!(d.classify("/.engine-keys/x"), Miss::Stray);
    assert_eq!(d.classify("/blog/x.php"), Miss::Impossible(Probe::Php));
}

#[test]
fn a_site_that_has_a_class_never_bans_for_it() {
    let (_d, root) = site();
    let cfg = Config {
        allow: vec!["php".into()],
        ..Config::default()
    };
    cfg.validate().unwrap();
    let d = Defense::new(&cfg, &root, None);
    assert_eq!(d.classify("/blog/x.php"), Miss::Typo);
    assert_eq!(
        d.classify("/wp-login.php"),
        Miss::Impossible(Probe::WordPress)
    );
    let off = Defense::new(
        &Config {
            closed_world: false,
            ..Config::default()
        },
        &root,
        None,
    );
    assert_eq!(off.impossible("/wp-login.php"), None);
    let bad = Config {
        allow: vec!["perl".into()],
        ..Config::default()
    };
    assert!(bad.validate().unwrap_err().contains("perl"));
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn bans_are_short_double_on_repeat_and_are_capped() {
    let (dir, _root) = site();
    let r = Reflex::new(
        Some(dir.path().join("reflex")),
        Duration::from_secs(15 * 60),
        Duration::from_secs(60 * 60),
    );
    let a = ip("203.0.113.7");
    let t0 = Instant::now();
    let marker = dir.path().join("reflex/203.0.113.7");
    assert_eq!(r.ban_at(a, a, t0), Some(Duration::from_secs(15 * 60)));
    assert!(marker.is_file());
    // Banned already: nothing new.
    assert_eq!(r.ban_at(a, a, t0 + Duration::from_secs(60)), None);
    // The ban ends: the sweep removes the marker.
    let t1 = t0 + Duration::from_secs(16 * 60);
    r.sweep_at(t1);
    assert!(!marker.exists());
    // Caught again within a day: doubled, then capped.
    assert_eq!(r.ban_at(a, a, t1), Some(Duration::from_secs(30 * 60)));
    let t2 = t1 + Duration::from_secs(31 * 60);
    assert_eq!(r.ban_at(a, a, t2), Some(Duration::from_secs(60 * 60)));
    let t3 = t2 + Duration::from_secs(61 * 60);
    assert_eq!(r.ban_at(a, a, t3), Some(Duration::from_secs(60 * 60)));
    // A day without a strike: back to the first length.
    let t4 = t3 + STRIKE_MEMORY + Duration::from_secs(1);
    assert_eq!(r.ban_at(a, a, t4), Some(Duration::from_secs(15 * 60)));
    assert_eq!(r.bans.load(Ordering::Relaxed), 5);
}

#[test]
fn an_ipv6_prefix_is_one_client_with_a_marker_per_address() {
    let (dir, _root) = site();
    let r = Reflex::new(
        Some(dir.path().join("reflex")),
        Duration::from_secs(60),
        Duration::from_secs(60),
    );
    let key = ip("2001:db8:1:2::");
    let t0 = Instant::now();
    assert!(r.ban_at(ip("2001:db8:1:2::a"), key, t0).is_some());
    assert!(r.ban_at(ip("2001:db8:1:2::b"), key, t0).is_none());
    assert!(dir.path().join("reflex/2001:db8:1:2::a").is_file());
    assert!(dir.path().join("reflex/2001:db8:1:2::b").is_file());
    std::fs::write(dir.path().join("reflex/README"), "kept").unwrap();
    r.clear();
    assert!(!dir.path().join("reflex/2001:db8:1:2::a").exists());
    assert!(dir.path().join("reflex/README").exists());
    assert!(!r.is_banned(key));
}

fn request(path: &str, peer: &str, xff: Option<&str>) -> Request {
    let mut b = axum::http::Request::builder().uri(path);
    if let Some(x) = xff {
        b = b.header("x-forwarded-for", x);
    }
    let mut req = b.body(axum::body::Body::empty()).unwrap();
    let peer: SocketAddr = format!("{peer}:4000").parse().unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    req
}

#[test]
fn a_probe_bans_the_client_but_never_this_machine_or_the_front_door() {
    let (dir, root) = site();
    let d = Defense::new(&Config::default(), &root, Some(dir.path().join("reflex")));
    // No trusted proxy: Caddy's own address is the client, never banned.
    assert_eq!(
        d.miss(&request("/.env", "127.0.0.1", Some("198.51.100.4"))),
        Miss::Impossible(Probe::Secrets)
    );
    assert_eq!(d.counts().bans, 0);
    d.set_trust(Trust {
        proxies: vec![crate::control::Net::parse("127.0.0.0/8").unwrap()],
        ..Trust::default()
    });
    d.miss(&request("/.env", "127.0.0.1", Some("198.51.100.4")));
    assert!(dir.path().join("reflex/198.51.100.4").is_file());
    // A typo bans nobody.
    d.miss(&request("/blog/nope/", "127.0.0.1", Some("198.51.100.5")));
    let c = d.counts();
    assert_eq!((c.probes, c.typos, c.bans), (2, 1, 1));
}

struct Fake {
    ptr: Option<&'static str>,
    back: Vec<IpAddr>,
}

impl Resolve for Fake {
    fn reverse(&self, _ip: IpAddr) -> Option<String> {
        self.ptr.map(str::to_string)
    }
    fn forward(&self, _host: &str) -> Vec<IpAddr> {
        self.back.clone()
    }
}

#[test]
fn crawler_claims_need_forward_confirmed_reverse_dns() {
    let g = crawler::claimed(
        "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
    )
    .unwrap();
    assert_eq!(g.name, "Googlebot");
    assert!(crawler::claimed("Mozilla/5.0 (X11; Linux x86_64) Firefox/140.0").is_none());
    let a = ip("66.249.66.1");
    let fake = |ptr, back: &[IpAddr]| Fake {
        ptr,
        back: back.to_vec(),
    };
    assert!(crawler::confirm(
        &fake(Some("crawl-66-249-66-1.googlebot.com."), &[a]),
        g,
        a
    ));
    // The name resolves elsewhere: someone else's PTR record.
    assert!(!crawler::confirm(
        &fake(Some("crawl-66-249-66-1.googlebot.com"), &[ip("192.0.2.1")]),
        g,
        a
    ));
    // Not under the domain, only ending like it.
    assert!(!crawler::confirm(
        &fake(Some("evilgooglebot.com"), &[a]),
        g,
        a
    ));
    assert!(!crawler::confirm(
        &fake(Some("googlebot.com.example.net"), &[a]),
        g,
        a
    ));
    assert!(!crawler::confirm(&fake(None, &[a]), g, a));
}

#[tokio::test]
async fn crawler_verdicts_are_cached_and_failures_only_flagged() {
    let g = crawler::claimed("Googlebot/2.1").unwrap();
    let c = Checker::new(Arc::new(Fake {
        ptr: Some("scanner.example.net"),
        back: vec![],
    }));
    let a = ip("192.0.2.9");
    assert_eq!(c.verdict(a), None);
    c.look_up(g, a);
    for _ in 0..200 {
        if c.verdict(a) != Some(Verdict::Pending) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(c.verdict(a), Some(Verdict::Failed));
    assert_eq!(c.counts(), (0, 1));
    // Cached: no second lookup is started for a known address.
    c.look_up(g, a);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(c.counts(), (0, 1));
}
