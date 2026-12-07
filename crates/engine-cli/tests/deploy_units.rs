//! The systemd units of a many-site host (`deploy/systemd`) keep sites
//! apart (DECISIONS.md, "Many sites on one host"): the other sites'
//! folders and secrets hidden, other users' processes hidden, the database
//! URL and site key passed as systemd credentials (never environment), the
//! owner login of the database only in the migrate unit, and a user per
//! site as the kernel's backstop, or one shared user with the drop-in
//! `shared-user.conf`.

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

const UNITS: [&str; 2] = [
    "hammerwright-site@.service",
    "hammerwright-migrate@.service",
];

/// The unit's lines with a drop-in applied, as systemd does: a key the
/// drop-in sets replaces the unit's (for the single-valued keys it sets).
fn with_drop_in(unit_text: &str, drop_in: &str) -> Vec<String> {
    let set: Vec<&str> = lines(drop_in)
        .into_iter()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    let mut out: Vec<String> = lines(unit_text)
        .into_iter()
        .filter(|l| l.split_once('=').is_none_or(|(k, _)| !set.contains(&k)))
        .map(String::from)
        .collect();
    out.extend(
        lines(drop_in)
            .into_iter()
            .filter(|l| l.contains('='))
            .map(String::from),
    );
    out
}

/// What keeps sites apart in either variant.
const APART: [&str; 6] = [
    "TemporaryFileSystem=/srv/hammerwright:ro",
    "BindPaths=/srv/hammerwright/%i",
    "InaccessiblePaths=-/etc/hammerwright/sites",
    "ProtectProc=invisible",
    "NoNewPrivileges=yes",
    "ProtectSystem=strict",
];

#[test]
fn each_site_runs_apart_from_the_others() {
    for name in [
        "hammerwright-site@.service",
        "hammerwright-migrate@.service",
    ] {
        let text = unit(name);
        let l = lines(&text);
        for want in APART.into_iter().chain([
            "User=hammerwright-%i",
            "Group=hammerwright-%i",
            "EnvironmentFile=/etc/hammerwright/sites/%i.env",
        ]) {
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
    let owner = "LoadCredential=database-owner-url:/etc/hammerwright/sites/%i/database-owner-url";
    assert!(lines(&unit("hammerwright-migrate@.service")).contains(&owner));
    let serve = unit("hammerwright-site@.service");
    assert!(!serve.contains("database-owner-url"));
    assert!(!serve.contains("owner.env"));
    assert!(!serve.contains("ENGINE_DATABASE_OWNER_URL"));
}

#[test]
fn secrets_are_credentials_not_environment() {
    for name in UNITS {
        let text = unit(name);
        let l = lines(&text);
        for want in [
            "LoadCredential=database-url:/etc/hammerwright/sites/%i/database-url",
            "LoadCredential=secret-key:/etc/hammerwright/sites/%i/secret-key",
        ] {
            assert!(l.contains(&want), "{name} lacks {want}");
        }
        // Nothing puts a secret in the process environment: no variable
        // named on an Environment= line, and the only environment file is
        // the settings one (the old owner file is gone).
        for x in l.iter().filter(|x| x.starts_with("Environment")) {
            for secret in [
                "ENGINE_DATABASE_URL",
                "ENGINE_DATABASE_OWNER_URL",
                "ENGINE_SECRET_KEY",
                "CREDENTIALS_DIRECTORY",
            ] {
                assert!(!x.contains(secret), "{name}: {x}");
            }
            if x.starts_with("EnvironmentFile=") {
                assert_eq!(
                    *x, "EnvironmentFile=/etc/hammerwright/sites/%i.env",
                    "{name}"
                );
            }
        }
        // PassEnvironment= would hand the manager's variables through.
        assert!(
            !l.iter().any(|x| x.starts_with("PassEnvironment=")),
            "{name}"
        );
    }
}

#[test]
fn the_shared_user_drop_in_changes_the_user_and_nothing_else() {
    let drop_in = unit("shared-user.conf");
    let set: Vec<&str> = lines(&drop_in)
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        set,
        ["[Service]", "User=hammerwright", "Group=hammerwright"]
    );
    for name in UNITS {
        let l = with_drop_in(&unit(name), &drop_in);
        let has = |w: &str| l.iter().any(|x| x == w);
        assert!(
            has("User=hammerwright") && has("Group=hammerwright"),
            "{name}"
        );
        assert!(!has("User=hammerwright-%i"), "{name}");
        for want in APART {
            assert!(has(want), "{name} with the drop-in lacks {want}");
        }
        assert!(
            has("LoadCredential=database-url:/etc/hammerwright/sites/%i/database-url"),
            "{name}"
        );
    }
}

/// The engine reads the database URL from `$CREDENTIALS_DIRECTORY` when
/// the environment has none (what the units give it).
#[cfg(feature = "content")]
#[test]
fn the_engine_reads_the_database_url_from_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    std::fs::create_dir(&site).unwrap();
    std::fs::write(
        site.join("site.toml"),
        "[site]\nname = \"Credentials\"\nbase_url = \"https://example.test\"\n",
    )
    .unwrap();
    let creds = dir.path().join("creds");
    std::fs::create_dir(&creds).unwrap();
    // Port 1: refused at once, so doctor reports it unreachable quickly.
    std::fs::write(
        creds.join("database-url"),
        "postgres://cred_app:s3cret-pass@127.0.0.1:1/from_credential\n",
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_engine"))
        .args(["doctor", "--site"])
        .arg(&site)
        .env_remove("ENGINE_DATABASE_URL")
        .env_remove("ENGINE_DATABASE_OWNER_URL")
        .env_remove("ENGINE_SECRET_KEY")
        .env("CREDENTIALS_DIRECTORY", &creds)
        .env("ENGINE_HOST_CONFIG", dir.path().join("no-host.toml"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("from_credential"), "{text}");
    assert!(!text.contains("s3cret-pass"), "{text}");
}
