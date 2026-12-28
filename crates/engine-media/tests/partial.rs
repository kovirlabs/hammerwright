//! Uploads that arrive in parts, against the test database (skipped without
//! ENGINE_TEST_DATABASE_URL). Over HTTP: engine-cli's tests/media_parts.rs.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes};
use engine_db::migrate;
use engine_db::testing::TestDb;
use engine_media::partial::{EMPTY_EXPIRES, EXPIRES, PER_ACCOUNT, PER_SITE};
use engine_media::{MediaConfig, MediaError, MediaStore, PartialError, Scanner, Verdict};

/// A PDF of `n` bytes, no two stretches alike.
fn pdf(n: usize) -> Vec<u8> {
    let mut v = b"%PDF-1.4\n".to_vec();
    let mut i = 0u32;
    while v.len() < n {
        v.extend_from_slice(&i.wrapping_mul(2_654_435_761).to_le_bytes());
        i += 1;
    }
    v.truncate(n);
    v
}

struct Site {
    t: TestDb,
    dir: tempfile::TempDir,
    store: MediaStore,
}

async fn site(name: &str) -> Option<Site> {
    let t = TestDb::create(name).await?;
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = MediaConfig {
        max_mb: 1,
        ..Default::default()
    };
    let store = MediaStore::new(t.db.clone(), cfg, dir.path().join("media"));
    Some(Site { t, dir, store })
}

impl Site {
    fn partial(&self) -> PathBuf {
        self.dir.path().join("media/partial")
    }
    fn open(&self) -> usize {
        std::fs::read_dir(self.partial())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().is_dir())
            .count()
    }
}

fn age(upload: &Path, by: Duration) {
    std::fs::File::options()
        .write(true)
        .open(upload.join("part"))
        .unwrap()
        .set_modified(SystemTime::now() - by)
        .unwrap();
}

/// A body from a channel: it can stall, or break off with an error.
struct Feed(tokio::sync::mpsc::UnboundedReceiver<std::io::Result<Bytes>>);

impl futures_core::Stream for Feed {
    type Item = std::io::Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn feed() -> (
    tokio::sync::mpsc::UnboundedSender<std::io::Result<Bytes>>,
    Body,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (tx, Body::from_stream(Feed(rx)))
}

/// The details of a file described as `alt`.
fn said(alt: &str) -> engine_media::Details {
    engine_media::Details {
        alt: alt.into(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parts_become_one_file_and_only_when_finished() {
    let Some(s) = site("media_parts").await else {
        return;
    };
    let p = s.store.partials();
    let file = pdf(400_000);
    let (id, at) = p.create(1, "Minutes.pdf", 400_000).await.unwrap();
    assert_eq!((at.offset, at.length), (0, 400_000));
    // Private, without closing the media folder it was made in (Caddy may
    // serve `public/` as another user).
    let mode = |p: &Path| std::fs::metadata(p).unwrap().mode() & 0o777;
    let plain = s.dir.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    assert_eq!(mode(&s.dir.path().join("media")), mode(&plain));
    assert_eq!(mode(&s.partial()), 0o700);
    assert_eq!(mode(&s.partial().join(&id).join("part")), 0o600);

    // A connection that breaks off: what arrived stays, small as it is.
    let (tx, body) = feed();
    tx.send(Ok(Bytes::copy_from_slice(&file[..150_000])))
        .unwrap();
    tx.send(Ok(Bytes::copy_from_slice(&file[150_000..150_007])))
        .unwrap();
    tx.send(Err(std::io::Error::other("cut"))).unwrap();
    let at = p.append(1, &id, 0, None, body).await.unwrap();
    assert_eq!(at.offset, 150_007);

    // The retry of a request whose answer was lost, and a gap.
    for wrong in [0, 150_006, 150_008, 400_000, u64::MAX] {
        let e = p
            .append(1, &id, wrong, None, Body::from("xxxx"))
            .await
            .unwrap_err();
        assert!(
            matches!(e, PartialError::WrongOffset { offset: 150_007 }),
            "{e}"
        );
    }
    // Not complete: not finished, nothing in the library.
    let e = p.finish(1, &id, &said("")).await.unwrap_err();
    assert!(
        matches!(
            e,
            PartialError::Incomplete {
                offset: 150_007,
                ..
            }
        ),
        "{e}"
    );
    // More than announced: refused unread when its length is known, and
    // else before the surplus is written.
    for announced in [Some(250_000), None] {
        let long = Body::from(vec![0u8; 250_000]);
        let e = p.append(1, &id, 150_007, announced, long).await;
        assert!(matches!(e, Err(PartialError::TooLong { .. })), "{e:?}");
    }
    assert_eq!(p.progress(1, &id).await.unwrap().offset, 150_007);
    assert_eq!(s.store.count(false, None).await.unwrap(), 0);

    // Somebody else's: the answer for an unknown one, to everything.
    let unknown = "0".repeat(32);
    for (who, id) in [(2, id.as_str()), (1, &unknown), (1, "../public"), (1, "")] {
        assert!(matches!(
            p.progress(who, id).await,
            Err(PartialError::NotFound)
        ));
        assert!(matches!(
            p.append(who, id, 150_007, None, Body::from("x")).await,
            Err(PartialError::NotFound)
        ));
        assert!(matches!(
            p.finish(who, id, &said("")).await,
            Err(PartialError::NotFound)
        ));
        assert!(matches!(
            p.cancel(who, id).await,
            Err(PartialError::NotFound)
        ));
    }

    // A new process knows nothing but the folder.
    let again = MediaStore::new(
        s.t.db.clone(),
        s.store.config().clone(),
        s.dir.path().join("media"),
    )
    .partials();
    again.sweep().await.unwrap();
    let rest = Body::from(file[150_007..].to_vec());
    let at = again.append(1, &id, 150_007, None, rest).await.unwrap();
    assert_eq!(at.offset, 400_000);

    // An alt text too long keeps the parts; two finishes at once and a
    // third later give one file.
    let e = p.finish(1, &id, &said(&"a".repeat(501))).await.unwrap_err();
    assert!(
        matches!(e, PartialError::Media(MediaError::Invalid(_))),
        "{e}"
    );
    let minutes = said("Minutes");
    let (a, b) = tokio::join!(p.finish(1, &id, &minutes), p.finish(1, &id, &minutes));
    assert!(a.is_ok() || b.is_ok(), "{a:?} {b:?}");
    for r in [&a, &b] {
        assert!(matches!(r, Ok(_) | Err(PartialError::Busy)), "{r:?}");
    }
    let m = p.finish(1, &id, &said("")).await.unwrap();
    assert_eq!((m.alt.as_str(), m.uploaded_by), ("Minutes", Some(1)));
    assert_eq!(s.store.count(false, None).await.unwrap(), 1);
    assert_eq!(std::fs::read(s.store.path(&m)).unwrap(), file);
    assert!(!s.partial().join(&id).join("part").exists());
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_appends_never_mix() {
    let Some(s) = site("media_parts_parallel").await else {
        return;
    };
    let p = s.store.partials();
    let file = Arc::new(pdf(900_000));
    let (id, _) = p.create(1, "a.pdf", 900_000).await.unwrap();
    // Eight clients, each sending the rest from wherever it is told, in
    // pieces that end at different places.
    let mut all = Vec::new();
    for n in 0..8usize {
        let (p, id, file) = (p.clone(), id.clone(), file.clone());
        all.push(tokio::spawn(async move {
            let mut at = 0u64;
            while at < 900_000 {
                let (tx, body) = feed();
                for c in file[at as usize..].chunks(7_001 + n * 3_331) {
                    tx.send(Ok(Bytes::copy_from_slice(c))).unwrap();
                }
                drop(tx);
                at = match p.append(1, &id, at, None, body).await {
                    Ok(now) => now.offset,
                    Err(PartialError::WrongOffset { offset }) => offset,
                    Err(e) => panic!("{e}"),
                };
            }
        }));
    }
    for t in all {
        t.await.unwrap();
    }
    assert_eq!(
        std::fs::read(s.partial().join(&id).join("part")).unwrap(),
        *file
    );

    // A dead connection that still holds its request does not lock the
    // upload: the new one goes on, the old one is refused when it wakes.
    let (id, _) = p.create(1, "b.pdf", 900_000).await.unwrap();
    let (old, body) = feed();
    old.send(Ok(Bytes::copy_from_slice(&file[..200_000])))
        .unwrap();
    let stalled = tokio::spawn({
        let (p, id) = (p.clone(), id.clone());
        async move { p.append(1, &id, 0, None, body).await }
    });
    let mut at = 0;
    for _ in 0..200 {
        at = p.progress(1, &id).await.unwrap().offset;
        if at == 200_000 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(at, 200_000);
    let next = Body::from(file[200_000..500_000].to_vec());
    let now = p.append(1, &id, at, None, next).await.unwrap();
    assert_eq!(now.offset, 500_000);
    old.send(Ok(Bytes::from(vec![0u8; 200_000]))).unwrap();
    let late = stalled.await.unwrap();
    assert!(
        matches!(late, Err(PartialError::WrongOffset { offset: 500_000 })),
        "{late:?}"
    );
    let part = std::fs::read(s.partial().join(&id).join("part")).unwrap();
    assert_eq!(part, file[..500_000]);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_or_endless_append_ends_and_keeps_its_bytes() {
    let Some(s) = site("media_parts_stall").await else {
        return;
    };
    let file = pdf(1000);
    // Nothing more comes.
    let p = s
        .store
        .partials()
        .with_times(Duration::from_millis(100), Duration::from_secs(60));
    let (id, _) = p.create(1, "a.pdf", 1000).await.unwrap();
    let (tx, body) = feed();
    tx.send(Ok(Bytes::copy_from_slice(&file[..10]))).unwrap();
    let at = p.append(1, &id, 0, None, body).await.unwrap();
    assert_eq!(at.offset, 10);
    // A byte now and then, for ever.
    let p = p.with_times(Duration::from_secs(60), Duration::from_millis(300));
    let (tx2, body) = feed();
    let drip = tokio::spawn(async move {
        while tx2.send(Ok(Bytes::from_static(b"x"))).is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let at = p.append(1, &id, 10, None, body).await.unwrap();
    assert!(at.offset > 10 && at.offset < 1000, "{at:?}");
    drip.await.unwrap();
    drop(tx);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_expiry_and_refusals() {
    let Some(s) = site("media_parts_limits").await else {
        return;
    };
    let p = s.store.partials();
    let e = p.create(1, "a.pdf", 1024 * 1024 + 1).await.unwrap_err();
    assert!(
        matches!(e, PartialError::Media(MediaError::TooLarge { max_mb: 1 })),
        "{e}"
    );
    assert!(matches!(
        p.create(1, "a.pdf", 0).await,
        Err(PartialError::Invalid(_))
    ));

    // Per account, also when asked for at once.
    let mut all = Vec::new();
    for _ in 0..PER_ACCOUNT + 5 {
        let p = p.clone();
        all.push(tokio::spawn(
            async move { p.create(1, "a.pdf", 1000).await },
        ));
    }
    let mut ids = Vec::new();
    for t in all {
        match t.await.unwrap() {
            Ok((id, _)) => ids.push(id),
            Err(e) => assert!(matches!(e, PartialError::TooMany), "{e}"),
        }
    }
    assert_eq!(ids.len(), PER_ACCOUNT);
    // Another account is not affected; a cancelled one makes room, and so
    // does the longest idle one once it was left for an hour.
    p.create(2, "a.pdf", 1000).await.unwrap();
    p.cancel(1, &ids[0]).await.unwrap();
    p.create(1, "a.pdf", 1000).await.unwrap();
    for id in &ids[1..3] {
        p.append(1, id, 0, None, Body::from("%PDF-")).await.unwrap();
    }
    age(&s.partial().join(&ids[1]), Duration::from_secs(3700));
    age(&s.partial().join(&ids[2]), Duration::from_secs(3500));
    p.create(1, "a.pdf", 1000).await.unwrap();
    assert!(matches!(
        p.progress(1, &ids[1]).await,
        Err(PartialError::NotFound)
    ));
    assert!(p.progress(1, &ids[2]).await.is_ok());
    assert!(matches!(
        p.create(1, "a.pdf", 1000).await,
        Err(PartialError::TooMany)
    ));

    // Expired: gone for its owner at once, and from the disk at the next
    // sweep (the first thing a restarted engine does). An empty one sooner.
    age(&s.partial().join(&ids[2]), EXPIRES);
    age(&s.partial().join(&ids[3]), EMPTY_EXPIRES);
    for id in &ids[2..4] {
        assert!(matches!(
            p.progress(1, id).await,
            Err(PartialError::NotFound)
        ));
        assert!(matches!(
            p.append(1, id, 5, None, Body::from("x")).await,
            Err(PartialError::NotFound)
        ));
        assert!(s.partial().join(id).exists());
    }
    // Cut off while it was made.
    std::fs::create_dir(s.partial().join("f".repeat(32))).unwrap();
    let before = s.open();
    assert_eq!(p.sweep().await.unwrap(), before - 3);
    assert_eq!(s.open(), before - 3);

    // Per site.
    let mut owner = 100;
    while s.open() < PER_SITE {
        p.create(owner, "a.pdf", 10).await.unwrap();
        owner += 1;
    }
    assert!(matches!(
        p.create(owner, "a.pdf", 10).await,
        Err(PartialError::TooMany)
    ));
    s.t.cleanup().await;
}

#[derive(Debug)]
struct Fake(Result<Verdict, String>);

impl Scanner for Fake {
    fn scan<'a>(
        &'a self,
        _: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Verdict, String>> + Send + 'a>> {
        let r = self.0.clone();
        Box::pin(async move { r })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn finishing_goes_through_every_check() {
    let Some(s) = site("media_parts_checks").await else {
        return;
    };
    let start = async |store: &MediaStore, data: &[u8]| {
        let p = store.partials();
        let (id, _) = p.create(1, "photo.png", data.len() as u64).await.unwrap();
        p.append(1, &id, 0, None, Body::from(data.to_vec()))
            .await
            .unwrap();
        id
    };
    // The content decides, and a refused file is not kept.
    let p = s.store.partials();
    let id = start(&s.store, b"<svg xmlns='http://www.w3.org/2000/svg'/>").await;
    let e = p.finish(1, &id, &said("")).await.unwrap_err();
    assert!(
        matches!(e, PartialError::Media(MediaError::Refused(_))),
        "{e}"
    );
    assert!(!s.partial().join(&id).exists());

    let with = |v| s.store.clone().with_scanner(Arc::new(Fake(v)));
    // No scan now: the parts wait for another try.
    let down = with(Err("no daemon".into()));
    let id = start(&down, &pdf(500)).await;
    let e = down.partials().finish(1, &id, &said("")).await.unwrap_err();
    assert!(
        matches!(e, PartialError::Media(MediaError::Later(_))),
        "{e}"
    );
    let infected = with(Ok(Verdict::Infected("Eicar".into())));
    let m = with(Ok(Verdict::Clean))
        .partials()
        .finish(1, &id, &said(""))
        .await
        .unwrap();
    assert_eq!(m.scan_note, "clean");
    let id = start(&infected, &pdf(500)).await;
    let e = infected
        .partials()
        .finish(1, &id, &said(""))
        .await
        .unwrap_err();
    assert!(
        matches!(e, PartialError::Media(MediaError::Refused(_))),
        "{e}"
    );
    assert!(!s.partial().join(&id).exists());
    assert_eq!(s.store.count(false, None).await.unwrap(), 1);
    s.t.cleanup().await;
}

/// A crash between the library's commit and the upload's `done` note: the
/// finish asked again returns the file already stored, never a second one.
#[tokio::test(flavor = "multi_thread")]
async fn a_finish_repeated_after_a_lost_done_note_adds_the_file_once() {
    let Some(s) = site("media_parts_once").await else {
        return;
    };
    let p = s.store.partials();
    let file = pdf(20_000);
    let (id, _) = p.create(1, "Minutes.pdf", 20_000).await.unwrap();
    let at = p
        .append(1, &id, 0, None, Body::from(file.clone()))
        .await
        .unwrap();
    assert_eq!(at.offset, 20_000);
    // What the first finish committed before the crash: the row, with the
    // upload's id, and no `done` note beside the parts.
    let upload_id = format!("1:{id}");
    let first = s
        .store
        .upload(engine_media::Upload {
            bytes: &file,
            filename: "Minutes.pdf",
            alt: "",
            private: false,
            uploaded_by: Some(1),
            upload_id: Some(&upload_id),
        })
        .await
        .unwrap();
    assert!(!s.partial().join(&id).join("done").exists());
    let again = p.finish(1, &id, &said("")).await.unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(s.store.count(false, None).await.unwrap(), 1);
    // And now noted: a third ask is answered from the note.
    assert!(s.partial().join(&id).join("done").exists());
    assert_eq!(p.finish(1, &id, &said("")).await.unwrap().id, first.id);
    assert_eq!(s.store.count(false, None).await.unwrap(), 1);
    s.t.cleanup().await;
}
