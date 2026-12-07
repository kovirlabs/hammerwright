//! The systemd units of a many-site host (`deploy/systemd`) keep sites
//! apart (DECISIONS.md, "Many sites on one host"): a user per site, the
//! other sites' folders and secrets hidden, other users' processes hidden,
//! and the owner login of the database only in the migrate unit.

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
