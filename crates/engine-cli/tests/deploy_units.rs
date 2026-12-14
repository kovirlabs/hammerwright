//! The systemd units of a many-site host (`deploy/systemd`) keep sites
//! apart (DECISIONS.md, "Many sites on one host"): a user per site, the
//! other sites' folders and secrets hidden, other users' processes hidden,
//! the owner login of the database only in the migrate unit, and every site
//! unit, but nothing of the host's own, in the slice with the hard limits.

fn unit(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/systemd")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .collect()
}

#[test]
fn each_site_runs_apart_from_the_others() {
    for name in [
        "hammerwright-site@.service",
        "hammerwright-migrate@.service",
    ] {
        let text = unit(name);
        let l = lines(&text);
        for want in [
            "User=hammerwright-%i",
            "Group=hammerwright-%i",
            "TemporaryFileSystem=/srv/hammerwright:ro",
            "BindPaths=/srv/hammerwright/%i",
            "InaccessiblePaths=-/etc/hammerwright/sites",
            "ProtectProc=invisible",
            "NoNewPrivileges=yes",
            "ProtectSystem=strict",
            "TemporaryFileSystem=/tmp:mode=1777,size=64M /var/tmp:mode=1777,size=64M",
            "EnvironmentFile=/etc/hammerwright/sites/%i.env",
        ] {
            assert!(l.contains(&want), "{name} lacks {want}");
        }
        // Every path a site may write is its own.
        for w in l.iter().filter(|x| x.starts_with("ReadWritePaths=")) {
            assert_eq!(*w, "ReadWritePaths=/srv/hammerwright/%i", "{name}");
        }
    }
}

#[test]
fn only_the_migrate_unit_has_the_owner_login() {
    let owner_env = "EnvironmentFile=/etc/hammerwright/sites/%i.owner.env";
    assert!(lines(&unit("hammerwright-migrate@.service")).contains(&owner_env));
    let serve = unit("hammerwright-site@.service");
    assert!(!serve.contains(".owner.env"));
    assert!(!serve.contains("ENGINE_DATABASE_OWNER_URL"));
}

/// The control room's files must be writable when the sites' filesystem is
/// full, so they can't be in the site's folder (D033).
#[test]
fn the_control_rooms_state_is_outside_the_sites_folder() {
    let text = unit("hammerwright-site@.service");
    let l = lines(&text);
    let state = l
        .iter()
        .find_map(|x| x.strip_prefix("StateDirectory="))
        .expect("a StateDirectory=");
    let root = engine_core::host::control_state_root();
    assert_eq!(
        std::path::Path::new("/var/lib").join(state),
        root.join("%i")
    );
    assert!(!root.starts_with("/srv"));
    assert!(l.contains(&"StateDirectoryMode=0750"));
}

/// Every template service is a site's (one instance per site); a service
/// without an instance is the host's own (the control room) and must keep
/// running when the slice is full.
#[test]
fn every_site_unit_and_no_host_unit_is_in_the_sites_slice() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/systemd");
    let mut sites = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        if !name.ends_with(".service") {
            continue;
        }
        let text = unit(&name);
        let slices: Vec<&str> = lines(&text)
            .into_iter()
            .filter(|l| l.starts_with("Slice="))
            .collect();
        if name.contains("@.") {
            assert_eq!(slices, ["Slice=hammerwright-sites.slice"], "{name}");
            sites.push(name);
        } else {
            assert!(
                slices.iter().all(|s| *s == "Slice=system.slice"),
                "{name}: {slices:?}"
            );
        }
    }
    sites.sort();
    assert_eq!(
        sites,
        [
            "hammerwright-migrate@.service",
            "hammerwright-pg@.service",
            "hammerwright-site@.service",
            "hammerwright-wake@.service",
        ]
    );
}

#[test]
fn the_slice_is_limited_even_before_its_drop_in() {
    let text = unit("hammerwright-sites.slice");
    let l = lines(&text);
    assert!(l.contains(&"[Slice]"));
    for key in ["MemoryMax=", "TasksMax="] {
        assert!(
            l.iter().any(|x| x.starts_with(key) && x.ends_with('%')),
            "{key}"
        );
    }
    // Or the memory limit only moves the load to the host's swap.
    assert!(l.contains(&"MemorySwapMax=0"));
}

/// Below the slice's limit even before `engine host slice --write`, so a
/// runaway site is killed inside its own unit (D042).
#[test]
fn every_site_unit_has_a_memory_ceiling_below_the_slice() {
    let percent = |text: &str| -> u64 {
        lines(text)
            .iter()
            .find_map(|l| l.strip_prefix("MemoryMax=")?.strip_suffix('%'))
            .expect("MemoryMax= in percent")
            .parse()
            .unwrap()
    };
    let slice = percent(&unit("hammerwright-sites.slice"));
    for name in engine_core::host::SITE_UNITS {
        let text = unit(&format!("{name}.service"));
        // Percent of the machine, as the slice's: three quarters of it.
        assert_eq!(percent(&text) * 100, slice * 75, "{name}");
        assert!(lines(&text).contains(&"MemorySwapMax=0"), "{name}");
    }
    // Killed as a whole; PostgreSQL recovers from a killed backend itself.
    for (name, policy) in [
        ("hammerwright-site@.service", "OOMPolicy=kill"),
        ("hammerwright-migrate@.service", "OOMPolicy=kill"),
        ("hammerwright-pg@.service", "OOMPolicy=continue"),
    ] {
        assert!(lines(&unit(name)).contains(&policy), "{name}");
    }
    // No named shared memory left behind by a site's own user. Not for the
    // databases: they all run as `postgres`.
    for name in [
        "hammerwright-site@.service",
        "hammerwright-migrate@.service",
    ] {
        assert!(lines(&unit(name)).contains(&"RemoveIPC=yes"), "{name}");
    }
    assert!(!unit("hammerwright-pg@.service").contains("RemoveIPC"));
}

/// D022: the control room runs as its own user, never root, with only the
/// WireGuard and kernel-log capabilities, reloads its certificate on
/// `systemctl reload`, and keeps its watchdog, restart and OOM shield.
#[test]
fn the_control_room_is_not_root() {
    let text = unit("hammerwright-control-room.service");
    let l = lines(&text);
    for want in [
        "User=hammerwright-control",
        "Group=hammerwright-control",
        "AmbientCapabilities=CAP_NET_ADMIN CAP_SYSLOG",
        "ExecReload=/bin/kill -HUP $MAINPID",
        "WatchdogSec=10",
        "Restart=always",
        "OOMScoreAdjust=-1000",
        "ProtectSystem=strict",
    ] {
        assert!(l.contains(&want), "missing {want}");
    }
    assert!(!l.iter().any(|x| x.starts_with("User=root")));
    assert!(
        !l.iter()
            .any(|x| x.starts_with("AmbientCapabilities=") && x.contains("CAP_SYS_ADMIN"))
    );
    // The scan reads /dev/kmsg: the kernel's logs must stay visible.
    assert!(!l.contains(&"ProtectKernelLogs=yes"));
}

#[test]
fn the_supervisor_is_not_root_and_may_only_set_site_properties() {
    let text = unit("hammerwright-supervisor.service");
    let l = lines(&text);
    for want in [
        "ExecStart=/usr/local/bin/engine host supervise",
        // A static system user (made by `engine host supervisor-user`),
        // not a dynamic one, which the classic dbus-daemon refuses.
        "User=hammerwright-supervisor",
        "Group=hammerwright-supervisor",
        "Slice=system.slice",
        "NoNewPrivileges=yes",
        "CapabilityBoundingSet=",
        // What DynamicUser= used to imply.
        "ProtectSystem=strict",
        "ProtectHome=yes",
        "PrivateTmp=yes",
        "RestrictSUIDSGID=yes",
        "RemoveIPC=yes",
        "ProtectControlGroups=yes",
        "RestrictAddressFamilies=AF_UNIX",
        "RuntimeDirectory=hammerwright-supervisor",
    ] {
        assert!(l.contains(&want), "missing {want}");
    }
    assert!(!l.iter().any(|x| x.starts_with("User=root")));
    assert!(!l.iter().any(|x| x.starts_with("DynamicUser=")));
    assert!(!l.iter().any(|x| x.starts_with("SupplementaryGroups=")));
    assert!(!l.iter().any(|x| x.starts_with("AmbientCapabilities=")));
    // The one polkit rule: set-property, on a site's engine unit, for it.
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/polkit/50-hammerwright-supervisor.rules");
    let rule = std::fs::read_to_string(p).unwrap();
    assert_eq!(rule.matches("polkit.Result.YES").count(), 1);
    assert_eq!(rule.matches("subject.user").count(), 1);
    assert!(!rule.contains("subject.isInGroup"));
    for want in [
        "subject.user == \"hammerwright-supervisor\"",
        "action.lookup(\"verb\") == \"set-property\"",
        "/^hammerwright-site@[A-Za-z0-9_-]+\\.service$/",
    ] {
        assert!(rule.contains(want), "missing {want}");
    }
    // And no sudo: the room's sudoers list is not widened for it (D022).
    assert!(!l.iter().any(|x| x.contains("sudo")));
}

#[test]
fn a_site_sees_only_its_own_share_from_the_supervisor() {
    let site = unit("hammerwright-site@.service");
    let l = lines(&site);
    assert!(l.contains(
        &"BindReadOnlyPaths=-/run/hammerwright-supervisor/sites/%i:/run/hammerwright-share"
    ));
    assert!(l.contains(&"InaccessiblePaths=-/run/hammerwright-supervisor"));
    // Read-write nowhere near it.
    assert!(
        !l.iter()
            .any(|x| x.starts_with("ReadWritePaths=") && x.contains("/run/"))
    );
    // Its folders survive the supervisor's restarts, for the running sites'
    // binds.
    let sup = unit("hammerwright-supervisor.service");
    assert!(lines(&sup).contains(&"RuntimeDirectoryPreserve=yes"));
}
