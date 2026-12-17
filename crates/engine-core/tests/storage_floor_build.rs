//! A build at the storage floor is refused by the floor before it creates
//! anything, not by the system's ENOSPC part-way (D033). A test binary of
//! its own, with one test: the floor is read once per process from the
//! host file, and here it is set higher than any disk.

use std::path::Path;

use engine_core::builder::{BuildOptions, build_site};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[test]
fn a_build_at_the_floor_is_refused_by_the_floor_and_leaves_nothing() {
    let d = tempfile::tempdir().unwrap();
    let host = d.path().join("host.toml");
    // About 1 EiB kept free: every disk is at the floor.
    std::fs::write(&host, "[reserve]\nstorage = \"1000000000G\"\n").unwrap();
    // SAFETY: the only test in this binary, before any thread reads the
    // environment.
    unsafe { std::env::set_var(engine_core::host::HOST_CONFIG_ENV, &host) };

    let site = d.path().join("site");
    write(&site, "site.toml", "[site]\nname = 'x'\n");
    write(&site, "content/_index.md", "# Hi\n");
    let e = build_site(&site, &BuildOptions::default()).unwrap_err();

    assert!(engine_core::storage::is_full(&e), "{e:#}");
    assert!(format!("{e:#}").contains("storage floor reached"), "{e:#}");
    // Nothing was made: no staging folder, no store, no output.
    let left: Vec<_> = std::fs::read_dir(&site)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("public"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // The floor is asked before the first folder is made: with an output
    // whose parent can't be written to, a build that made its staging
    // folder first would fail on that instead (as it did with ENOSPC on a
    // full disk). Root may write anyway; the refusal is the floor's still.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = d.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let opts = BuildOptions {
            output: Some(locked.join("public")),
            ..BuildOptions::default()
        };
        let e = build_site(&site, &opts).unwrap_err();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(engine_core::storage::is_full(&e), "{e:#}");
        assert!(format!("{e:#}").contains("storage floor reached"), "{e:#}");
        assert_eq!(std::fs::read_dir(&locked).unwrap().count(), 0);
    }
}
