use super::super::{Backup, Config, Entry, Manifest, Target, object, sha_file};
use super::*;

fn key() -> Key {
    Key::parse(&new_key().unwrap()).unwrap()
}

fn keys(write: &Arc<Key>, earlier: &[&Arc<Key>]) -> Keys {
    let mut read = vec![write.clone()];
    read.extend(earlier.iter().map(|k| (*k).clone()));
    Keys {
        write: Some(write.clone()),
        read,
    }
}

fn sealed(k: &Key, name: &str, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    k.seal(name, &mut &body[..], &mut out).unwrap();
    out
}

/// Bytes that differ from chunk to chunk.
fn body(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i / 251 + i) as u8).collect()
}

#[test]
fn every_size_round_trips() {
    let k = Arc::new(key());
    let ks = keys(&k, &[]);
    for n in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 3 * CHUNK + 5] {
        let plain = body(n);
        let s = sealed(&k, "a", &plain);
        let chunks = n.div_ceil(CHUNK).max(1);
        assert_eq!(s.len(), HEAD + n + chunks * TAG, "{n}");
        assert_eq!(ks.open_bytes("a", &s).unwrap().0, plain, "{n}");
    }
    assert_ne!(sealed(&k, "a", b"x"), sealed(&k, "a", b"x"), "a salt each");
}

#[test]
fn changed_cut_moved_or_swapped_does_not_open() {
    let k = Arc::new(key());
    let ks = keys(&k, &[]);
    let s = sealed(&k, "wal/1", &body(3 * CHUNK));
    let bad =
        |what: &str, b: &[u8]| assert!(ks.open_bytes("wal/1", b).is_err(), "{what} was accepted");
    let full = CHUNK + TAG;
    let chunk = |i: usize| s[HEAD + i * full..HEAD + (i + 1) * full].to_vec();
    // A byte of the magic, the key id, the salt, each chunk and each tag.
    for at in [
        0,
        8,
        16,
        47,
        HEAD,
        HEAD + full - 1,
        HEAD + full,
        s.len() - 1,
    ] {
        let mut b = s.clone();
        b[at] ^= 1;
        bad(&format!("a change at {at}"), &b);
    }
    for end in [0, 10, HEAD, HEAD + full, HEAD + 2 * full, s.len() - 1] {
        bad(&format!("a cut at {end}"), &s[..end]);
    }
    let join = |parts: &[usize]| {
        let mut b = s[..HEAD].to_vec();
        parts.iter().for_each(|i| b.extend(chunk(*i)));
        b
    };
    assert_eq!(join(&[0, 1, 2]), s);
    for order in [&[1, 0, 2][..], &[0, 2], &[0, 1, 1, 2], &[2], &[0, 1, 2, 2]] {
        bad(&format!("chunks {order:?}"), &join(order));
    }
    // A chunk of another file under the same key.
    let other = sealed(&k, "wal/1", &body(3 * CHUNK));
    let mut b = s.clone();
    b[HEAD..HEAD + full].copy_from_slice(&other[HEAD..HEAD + full]);
    bad("another file's chunk", &b);
    // The whole file under another name.
    assert!(ks.open_bytes("wal/2", &s).is_err());
}

#[test]
fn names_are_keyed_and_stable() {
    let (a, b) = (key(), key());
    let sha = hex(&Sha256::digest(b"a page"));
    assert_eq!(a.object(&sha), a.object(&sha));
    assert_ne!(a.object(&sha), b.object(&sha));
    assert!(!a.object(&sha).contains(&sha));
    assert!(a.object(&sha).ends_with(SEALED));
}

#[test]
fn a_wrong_or_missing_key_is_named() {
    let (k, other) = (Arc::new(key()), Arc::new(key()));
    let s = sealed(&k, "a", b"x");
    let err = |ks: &Keys| ks.open_bytes("a", &s).unwrap_err().to_string();
    assert!(err(&Keys::default()).contains("no backup key is set"));
    assert!(err(&keys(&other, &[])).contains(&hex(&k.id)));
    assert!(keys(&other, &[&k]).open_bytes("a", &s).is_ok(), "earlier");
}

#[test]
fn keys_come_from_the_environment_a_private_file_or_a_credential() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let texts: Vec<String> = (0..4).map(|_| new_key().unwrap()).collect();
    let id = |t: &str| Key::parse(t).unwrap().id;
    let file = d.path().join("k");
    fs::write(&file, &texts[1]).unwrap();
    fs::write(d.path().join("engine_backup_key"), &texts[2]).unwrap();
    let mode = |m| fs::set_permissions(&file, fs::Permissions::from_mode(m)).unwrap();
    let mut s = Settings {
        encrypt: true,
        key_file: Some(file.clone()),
        previous_key_file: None,
    };
    let none = |_: &str| None;
    for m in [0o600, 0o400, 0o640] {
        mode(m);
        assert_eq!(
            Keys::load_from(&s, &none).unwrap().read[0].id,
            id(&texts[1])
        );
    }
    for m in [0o644, 0o604, 0o660] {
        mode(m);
        let e = format!("{:#}", Keys::load_from(&s, &none).unwrap_err());
        assert!(e.contains("make it a file only its owner"), "{e}");
        assert!(!e.contains(&texts[1]), "the key is never printed");
    }
    mode(0o600);
    let env = |k: &str| (k == KEY_ENV).then(|| texts[0].clone());
    assert_eq!(Keys::load_from(&s, &env).unwrap().read[0].id, id(&texts[0]));
    s.key_file = None;
    let dir = |k: &str| (k == CREDENTIALS_DIR).then(|| d.path().display().to_string());
    assert_eq!(Keys::load_from(&s, &dir).unwrap().read[0].id, id(&texts[2]));
    // On without a key: an error, never plain.
    assert!(Keys::load_from(&s, &none).is_err());
    // Several earlier keys, for reading only.
    let env = |k: &str| match k {
        KEY_ENV => Some(texts[0].clone()),
        PREVIOUS_ENV => Some(format!("{}\n{}\n", texts[1], texts[3])),
        _ => None,
    };
    let k = Keys::load_from(&s, &env).unwrap();
    assert_eq!(k.read.len(), 3);
    assert_eq!(k.write().unwrap().id, id(&texts[0]));
    // Not a key, and the site key.
    let env = |k: &str| (k == KEY_ENV).then(|| "0".repeat(64));
    assert!(Keys::load_from(&s, &env).is_err());
    let env = |k: &str| {
        [KEY_ENV, "ENGINE_SECRET_KEY"]
            .contains(&k)
            .then(|| texts[0].clone())
    };
    assert!(Keys::load_from(&s, &env).is_err());
}

#[test]
fn keys_and_plain_files_stay_out_of_the_target() {
    let to = Store::Folder("/b/target".into());
    let check = |key: &str, staging: &str| {
        let s = Settings {
            encrypt: true,
            key_file: Some(key.into()),
            previous_key_file: None,
        };
        check_places(&s, &to, Path::new(staging), &[Path::new("/s/media")]).is_ok()
    };
    assert!(check("/etc/k", "/s/staging"));
    assert!(!check("/b/target/k", "/s/staging"));
    assert!(!check("/s/media/k", "/s/staging"));
    assert!(!check("/etc/k", "/b/target/staging"));
}

#[test]
fn doctor_warns_of_a_plain_bucket() {
    let plain = doctor_report(&Settings::default(), true);
    assert!(plain.contains("warning: the target is a bucket"), "{plain}");
    let folder = doctor_report(&Settings::default(), false);
    assert!(!folder.contains("bucket"), "{folder}");
}

/// A site's backup to `to`, without a database.
fn backup(dir: &Path, to: &Store, ks: Keys) -> Backup {
    Backup {
        cfg: Config {
            to: to.clone(),
            every: None,
            keep_daily: 7,
            keep_weekly: 4,
            fast_checkpoint: false,
            max_rate: None,
            staging: dir.join("staging"),
            seal: Settings::default(),
        },
        keys: ks,
        site: dir.into(),
        db_url: String::new(),
        users_url: None,
        media: None,
        output: dir.join("public"),
    }
}

/// The list of erased people is sealed like the rest, follows a change of
/// the key at the next prune, and a plain entry is only taken when asked for.
#[cfg(all(feature = "admin", feature = "jobs"))]
async fn erased_people(dir: &Path, to: &Store) {
    let (old, new) = (Arc::new(key()), Arc::new(key()));
    let person = |n: i64| engine_auth::privacy::Erased {
        key: format!("person{n}"),
        account_id: Some(n),
        hashes: vec![],
        erased_at: engine_db::Timestamp::now(),
    };
    let first = backup(dir, to, keys(&old, &[]));
    let who = person(1);
    first.keep_erasure(&who).await.unwrap();
    let rel = format!("erasures/person1.json{SEALED}");
    let stored = to.get_bytes(&rel).await.unwrap().unwrap();
    assert!(stored.starts_with(MAGIC), "stored plain");
    let got = first.erasures(false).await.unwrap();
    assert_eq!((got.len(), &got[0].key), (1, &who.key));

    let none = backup(dir, to, keys(&new, &[]));
    let e = none.erasures(true).await.unwrap_err();
    assert!(format!("{e:#}").contains("another key"), "{e:#}");
    let both = backup(dir, to, keys(&new, &[&old]));
    both.reseal_erasures().await.unwrap();
    assert_eq!(none.erasures(false).await.unwrap().len(), 1);

    backup(dir, to, Keys::default())
        .keep_erasure(&person(2))
        .await
        .unwrap();
    let e = none.erasures(false).await.unwrap_err();
    assert!(format!("{e:#}").contains("--allow-plain"), "{e:#}");
    assert_eq!(none.erasures(true).await.unwrap().len(), 2);
}

const SEG: &str = "000000010000000000000002";

/// What a target must do with sealed files, a folder or a bucket.
async fn target(dir: &Path, to: Store) {
    let (old, new) = (Arc::new(key()), Arc::new(key()));
    let plain = backup(dir, &to, Keys::default());
    let first = backup(dir, &to, keys(&old, &[]));
    let changed = backup(dir, &to, keys(&new, &[&old]));
    let src = dir.join(SEG);
    let out = dir.join("out");
    let write = |b: &[u8]| fs::write(&src, b).unwrap();

    // The same segment again succeeds, also under a new key; another fails.
    write(&body(CHUNK * 2 + 9));
    first.wal_push(&src).await.unwrap();
    first.wal_push(&src).await.unwrap();
    changed.wal_push(&src).await.unwrap();
    write(b"other");
    assert!(first.wal_push(&src).await.is_err());
    assert!(plain.wal_push(&src).await.is_err(), "also turned off");
    assert_eq!(to.list("wal/").await.unwrap(), [format!("{SEG}{SEALED}")]);
    assert!(changed.wal_fetch(SEG, &out, false).await.unwrap());
    assert_eq!(fs::read(&out).unwrap(), body(CHUNK * 2 + 9));
    assert!(
        !changed
            .wal_fetch("00000002.history", &out, false)
            .await
            .unwrap()
    );
    fs::remove_file(&out).unwrap();
    let none = backup(dir, &to, keys(&new, &[]));
    assert!(none.wal_fetch(SEG, &out, false).await.is_err(), "wrong key");
    assert!(!out.exists(), "nothing half-written");

    // A segment from before encryption is only taken when asked for.
    let before = dir.join("000000010000000000000001");
    fs::write(&before, b"plain").unwrap();
    plain.wal_push(&before).await.unwrap();
    let name = "000000010000000000000001";
    assert!(first.wal_fetch(name, &out, false).await.is_err());
    assert!(first.wal_fetch(name, &out, true).await.unwrap());

    // One backup of each kind: plain, the old key, the new key.
    let page = dir.join("page");
    fs::write(&page, b"a page").unwrap();
    let (size, sha) = sha_file(&page).unwrap();
    for (n, b) in [&plain, &first, &changed].into_iter().enumerate() {
        let day = format!("2026-12-{:02}T01:00:00Z", n + 1);
        let m = Manifest {
            format: 1,
            id: format!("202612{:02}T000000Z", n + 1),
            started: day.clone(),
            finished: day,
            start_wal: SEG.into(),
            pg_version: "17".into(),
            databases: Vec::new(),
            dirs: vec![],
            files: vec![Entry {
                part: "public".into(),
                path: "index.html".into(),
                size,
                sha256: sha.clone(),
            }],
            key: b.keys.write().cloned(),
        };
        let json = serde_json::to_vec(&m).unwrap();
        let name = m.object(&sha);
        match &m.key {
            None => {
                to.put_file(&name, &page, &sha, false).await.unwrap();
                to.put_bytes(&m.name(), &json).await.unwrap();
            }
            Some(k) => {
                let staging = dir.join("staging");
                let mut puts = Puts::new(&to, k, &staging);
                puts.put(&name, &page, &sha).await.unwrap();
                puts.finish().unwrap();
                to.put_sealed_bytes(k, &m.name(), &json).await.unwrap();
            }
        }
    }
    assert_eq!(changed.manifests().await.unwrap().len(), 3);
    let restore = async |b: &Backup, to: &str, into: &str, allow: bool| {
        let into = dir.join(into);
        let t = Target::parse(to).unwrap();
        let r = b.restore(t, &into, Path::new("/engine"), allow).await;
        r.map(|_| {
            assert_eq!(fs::read(into.join("public/index.html")).unwrap(), b"a page");
            fs::read_to_string(into.join("db/postgresql.auto.conf")).unwrap()
        })
        .map_err(|e| format!("{e:#}"))
    };
    let conf = restore(&changed, "latest", "r1", false).await.unwrap();
    assert!(conf.contains("backup 20261203T000000Z") && !conf.contains("--allow-plain"));
    restore(&changed, "2026-12-02T12:00:00Z", "r2", false)
        .await
        .unwrap();
    // The plain one from before: when asked for.
    let e = restore(&changed, "2026-12-01T12:00:00Z", "r3", false).await;
    assert!(e.unwrap_err().contains("--allow-plain"));
    let conf = restore(&changed, "2026-12-01T12:00:00Z", "r4", true)
        .await
        .unwrap();
    assert!(conf.contains("wal-fetch --allow-plain") || conf.contains(" --allow-plain %f"));
    // Without the key of the newest backup, an older one never stands in.
    let e = restore(&first, "latest", "r5", true).await.unwrap_err();
    assert!(e.contains("encrypted with another key"), "{e}");
    let e = restore(&plain, "latest", "r6", true).await.unwrap_err();
    assert!(e.contains("no backup key is set"), "{e}");
    assert!(first.prune(false).await.is_err(), "nor is anything removed");

    // Prune drops what no kept backup needs, of every kind.
    let mut p = backup(dir, &to, keys(&new, &[&old]));
    (p.cfg.keep_daily, p.cfg.keep_weekly) = (1, 0);
    p.prune(false).await.unwrap();
    assert_eq!(
        to.list("backups/").await.unwrap(),
        ["20261203T000000Z.json.enc"]
    );
    let kept = new.object(&sha)[OBJECTS.len()..].to_string();
    assert_eq!(to.list(OBJECTS).await.unwrap(), [kept]);
    assert_eq!(to.list("wal/").await.unwrap(), [format!("{SEG}{SEALED}")]);
    restore(&changed, "latest", "r7", false).await.unwrap();

    // A changed object is refused.
    let mut b = to.get_bytes(&new.object(&sha)).await.unwrap().unwrap();
    *b.last_mut().unwrap() ^= 1;
    to.put_bytes(&new.object(&sha), &b).await.unwrap();
    let e = restore(&changed, "latest", "r8", false).await.unwrap_err();
    assert!(e.contains("does not open"), "{e}");
    assert!(!dir.join("r8/public/index.html").exists());
    assert_ne!(new.object(&sha), object(&sha));

    #[cfg(all(feature = "admin", feature = "jobs"))]
    erased_people(dir, &to).await;

    let left = |d: PathBuf| fs::read_dir(d).map(|d| d.count()).unwrap_or(0);
    assert_eq!(left(dir.join("staging/.tmp")), 0, "temporary files");
}

#[tokio::test]
async fn a_folder_target_holds_sealed_files() {
    let d = tempfile::tempdir().unwrap();
    target(d.path(), Store::Folder(d.path().join("t"))).await;
}

/// Needs ENGINE_TEST_S3_ENDPOINT (MinIO); skipped otherwise.
#[cfg(feature = "s3")]
#[tokio::test]
async fn a_bucket_target_holds_sealed_files() {
    use engine_s3::creds::{AwsCredentials, CredentialSource, Credentials};
    let Ok(endpoint) = std::env::var("ENGINE_TEST_S3_ENDPOINT") else {
        return;
    };
    let var = |k: &str, or: &str| std::env::var(k).unwrap_or(or.into());
    let mut r = [0u8; 6];
    getrandom::getrandom(&mut r).unwrap();
    let t: toml::Table = toml::from_str(&format!(
        "target = 's3'\nbucket = 'backup-seal-{}'\nprefix = 'p/'\nendpoint = '{endpoint}'\n\
         region = 'us-east-1'\ncredentials = 'env'",
        hex(&r)
    ))
    .unwrap();
    let d = tempfile::tempdir().unwrap();
    let cfg = engine_s3::S3Config::from_site(Some(&t), d.path()).unwrap();
    let creds = Credentials::new(CredentialSource::Env, false)
        .unwrap()
        .with_aws(AwsCredentials::new(
            &var("ENGINE_TEST_S3_ACCESS_KEY_ID", "wrought-test"),
            &var("ENGINE_TEST_S3_SECRET_ACCESS_KEY", "wrought-test-secret"),
            None,
        ));
    let s = engine_s3::S3::with_credentials(cfg, creds).unwrap();
    s.bucket.create().await.unwrap();
    target(d.path(), Store::Bucket(s.clone())).await;
    // Above IN_MEMORY: through a sealed temporary file and a multipart upload.
    let (k, big) = (Arc::new(key()), d.path().join("big"));
    fs::write(&big, body(IN_MEMORY as usize + 7)).unwrap();
    let (size, sha) = sha_file(&big).unwrap();
    let (to, staging) = (Store::Bucket(s.clone()), d.path().join("staging"));
    let (name, out) = (k.object(&sha), d.path().join("big.out"));
    let mut puts = Puts::new(&to, &k, &staging);
    puts.put(&name, &big, &sha).await.unwrap();
    puts.finish().unwrap();
    let got = to.get_sealed(&keys(&k, &[]), &name, &out).await.unwrap();
    assert_eq!(got, Some((size, sha)));
    assert_eq!(fs::read_dir(staging.join(".tmp")).unwrap().count(), 0);
    for o in s.bucket.list("").await.unwrap() {
        s.bucket.delete(&o.key).await.unwrap();
    }
    s.bucket.destroy().await.unwrap();
}
