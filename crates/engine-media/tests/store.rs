//! Media store against the test database (skipped without
//! ENGINE_TEST_DATABASE_URL).

use std::io::Cursor;

use engine_db::migrate;
use engine_db::testing::TestDb;
use engine_media::{MediaConfig, MediaError, MediaStore, Upload};
use image::{DynamicImage, ImageFormat};

fn jpeg_with_gps(w: u32, h: u32) -> Vec<u8> {
    let img = DynamicImage::new_rgb8(w, h);
    let mut plain = Vec::new();
    img.write_to(&mut Cursor::new(&mut plain), ImageFormat::Jpeg)
        .unwrap();
    let payload = b"Exif\0\0GPS 51.4778N 0.0015W";
    let len = (payload.len() + 2) as u16;
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&plain[2..]);
    out
}

fn up<'a>(bytes: &'a [u8], filename: &'a str) -> Upload<'a> {
    Upload {
        bytes,
        filename,
        alt: "A test image",
        private: false,
        uploaded_by: None,
        upload_id: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_are_checked_cleaned_resized_and_versioned() {
    let Some(t) = TestDb::create("media_uploads").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = MediaConfig {
        max_mb: 1,
        ..Default::default()
    };
    let store = MediaStore::new(t.db.clone(), cfg, dir.path().join("media"));

    // A photo with location data, under a hostile name.
    let photo = jpeg_with_gps(1400, 700);
    let m = store
        .upload(up(&photo, "../../../etc/Harbour at Dawn.php.jpg"))
        .await
        .unwrap();
    assert_eq!(m.name, "harbour-at-dawn-php");
    assert_eq!(m.ext, "jpg");
    assert_eq!((m.width, m.height), (Some(1400), Some(700)));
    assert_eq!(m.variants, [320, 640, 960, 1280]);
    let url = m.url().unwrap();
    assert_eq!(url, format!("/media/{}/harbour-at-dawn-php.jpg", m.id));
    let on_disk = std::fs::read(store.path(&m)).unwrap();
    assert!(!on_disk.windows(3).any(|w| w == b"GPS"), "EXIF stripped");
    assert!(store.path(&m).starts_with(dir.path().join("media/public")));
    for w in &m.variants {
        let v = store.folder(&m).join(m.variant_file(*w));
        let img = image::open(&v).unwrap();
        assert_eq!(img.width(), *w);
    }
    assert!(m.srcset().unwrap().contains("-320.jpg 320w"));

    // Content decides the type, not the name.
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>";
    let err = store.upload(up(svg, "innocent.png")).await.unwrap_err();
    assert!(
        matches!(err, MediaError::Refused(ref m) if m.contains("SVG")),
        "{err}"
    );
    let html = b"<!doctype html><script>alert(1)</script>";
    assert!(matches!(
        store.upload(up(html, "page.jpg")).await.unwrap_err(),
        MediaError::Refused(_)
    ));
    let exe = b"MZ\x90\x00\x03\x00\x00\x00";
    assert!(matches!(
        store.upload(up(exe, "setup.pdf")).await.unwrap_err(),
        MediaError::Refused(_)
    ));
    // Too large.
    let big = vec![0xFFu8; 2 * 1024 * 1024];
    assert!(matches!(
        store.upload(up(&big, "big.jpg")).await.unwrap_err(),
        MediaError::TooLarge { max_mb: 1 }
    ));
    // A PDF is kept as it is.
    let pdf = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";
    let doc = store.upload(up(pdf, "Price list.PDF")).await.unwrap();
    assert_eq!(
        (doc.ext.as_str(), doc.mime.as_str()),
        ("pdf", "application/pdf")
    );
    assert!(doc.srcset().is_none());
    // Private files have no public URL and live apart.
    let private = store
        .upload(Upload {
            private: true,
            ..up(&photo, "id-card.jpg")
        })
        .await
        .unwrap();
    assert!(private.url().is_none());
    assert!(
        store
            .path(&private)
            .starts_with(dir.path().join("media/private"))
    );
    assert_eq!(store.count(false, Some("image")).await.unwrap(), 1);
    assert_eq!(store.count(false, None).await.unwrap(), 2);
    assert_eq!(store.count(true, None).await.unwrap(), 1);

    // Descriptions are version-checked.
    let m2 = store
        .set_alt(m.id, m.version, "Boats at dawn")
        .await
        .unwrap();
    assert_eq!(m2.version, m.version + 1);
    assert!(matches!(
        store.set_alt(m.id, m.version, "stale").await.unwrap_err(),
        MediaError::Conflict { .. }
    ));
    // Deleting removes the files too.
    assert!(matches!(
        store.delete(m.id, m.version).await.unwrap_err(),
        MediaError::Conflict { .. }
    ));
    store.delete(m.id, m2.version).await.unwrap();
    assert!(!store.folder(&m).exists());
    assert!(store.get(m.id).await.unwrap().is_none());
    t.cleanup().await;
}

type Files = std::collections::BTreeMap<String, (Vec<u8>, String)>;

/// A public storage that keeps files in memory, and can be told to fail.
#[derive(Default)]
struct MemStorage {
    files: std::sync::Mutex<Files>,
    fail: std::sync::atomic::AtomicBool,
}

impl engine_media::PublicStorage for MemStorage {
    fn describe(&self) -> String {
        "memory".into()
    }
    fn put<'a>(
        &'a self,
        rel: &'a str,
        body: &'a [u8],
        mime: &'a str,
    ) -> engine_media::storage::BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) && rel.contains("-320.") {
                anyhow::bail!("storage down");
            }
            self.files
                .lock()
                .unwrap()
                .insert(rel.to_string(), (body.to_vec(), mime.to_string()));
            Ok(())
        })
    }
    fn delete<'a>(
        &'a self,
        rel: &'a str,
    ) -> engine_media::storage::BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            self.files.lock().unwrap().remove(rel);
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn public_files_are_copied_to_public_storage() {
    let Some(t) = TestDb::create("media_public_storage").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mem = std::sync::Arc::new(MemStorage::default());
    let store = MediaStore::new(
        t.db.clone(),
        MediaConfig::default(),
        dir.path().join("media"),
    )
    .with_public_storage(mem.clone());
    let photo = jpeg_with_gps(700, 350);
    let m = store.upload(up(&photo, "Pier.jpg")).await.unwrap();
    let keys: Vec<String> = mem.files.lock().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            format!("{}/pier-320.jpg", m.id),
            format!("{}/pier-640.jpg", m.id),
            format!("{}/pier.jpg", m.id)
        ]
    );
    let original = std::fs::read(store.path(&m)).unwrap();
    assert_eq!(
        mem.files.lock().unwrap()[&format!("{}/pier.jpg", m.id)],
        (original, "image/jpeg".to_string()),
        "the same cleaned bytes as on disk"
    );

    // Private files never leave the disk.
    let p = store
        .upload(Upload {
            private: true,
            ..up(&photo, "secret.jpg")
        })
        .await
        .unwrap();
    assert!(store.path(&p).is_file());
    assert_eq!(mem.files.lock().unwrap().len(), 3);

    // Deleting removes the copies too.
    store.delete(m.id, m.version).await.unwrap();
    assert!(mem.files.lock().unwrap().is_empty());

    // A failing copy fails the upload and leaves nothing behind.
    mem.fail.store(true, std::sync::atomic::Ordering::Relaxed);
    let err = store.upload(up(&photo, "Broken.jpg")).await.unwrap_err();
    assert!(format!("{err:#}").contains("storage"), "{err:?}");
    assert!(mem.files.lock().unwrap().is_empty());
    assert_eq!(store.count(false, None).await.unwrap(), 0);
    t.cleanup().await;
}

/// A scanner that answers what it is told and counts its calls.
#[derive(Debug)]
struct Fake(
    Result<engine_media::Verdict, String>,
    std::sync::atomic::AtomicUsize,
);

impl engine_media::Scanner for Fake {
    fn scan<'a>(
        &'a self,
        _bytes: &'a [u8],
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<engine_media::Verdict, String>> + Send + 'a>,
    > {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let v = self.0.clone();
        Box::pin(async move { v })
    }
}

fn fake(v: Result<engine_media::Verdict, String>) -> std::sync::Arc<Fake> {
    std::sync::Arc::new(Fake(v, Default::default()))
}

#[tokio::test(flavor = "multi_thread")]
async fn visitor_uploads_are_held_until_a_scan_or_a_moderator_clears_them() {
    use engine_media::{Quarantine, Verdict};
    let Some(t) = TestDb::create("media_quarantine").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let base = MediaStore::new(t.db.clone(), MediaConfig::default(), dir.path().join("m"));
    let private = |b: &'static str| Upload {
        bytes: b.as_bytes(),
        filename: "cv.pdf",
        alt: "",
        private: true,
        uploaded_by: None,
        upload_id: None,
    };

    // No scanner: a visitor's file is held for a person; an editor's is not.
    let held = base.upload(private("%PDF-1.4\n%a\n")).await.unwrap();
    assert_eq!(held.quarantine, Some(Quarantine::Unscanned));
    let editor = base.upload(up(b"%PDF-1.4\n%e\n", "e.pdf")).await.unwrap();
    assert_eq!(editor.quarantine, None);
    assert_eq!(base.quarantined_count().await.unwrap(), 1);

    // A moderator releases it, once.
    assert!(base.release(held.id, Some(7)).await.unwrap());
    assert!(!base.release(held.id, Some(7)).await.unwrap());
    assert_eq!(base.get(held.id).await.unwrap().unwrap().quarantine, None);

    // A clean scan clears it at once.
    let clean = fake(Ok(Verdict::Clean));
    let s = base.clone().with_scanner(clean.clone());
    let m = s.upload(private("%PDF-1.4\n%b\n")).await.unwrap();
    assert_eq!((m.quarantine, m.scan_note.as_str()), (None, "clean"));
    assert_eq!(clean.1.load(std::sync::atomic::Ordering::SeqCst), 1);

    // A match refuses it outright: nothing stored, for anyone.
    let bad = base
        .clone()
        .with_scanner(fake(Ok(Verdict::Infected("Eicar".into()))));
    for u in [private("%PDF-1.4\n%c\n"), up(b"%PDF-1.4\n%d\n", "d.pdf")] {
        let e = bad.upload(u).await.unwrap_err();
        assert!(matches!(e, MediaError::Refused(_)), "{e}");
    }
    assert!(!dir.path().join("m/private").read_dir().unwrap().any(|e| {
        let p = e.unwrap().path();
        p.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<i64>()
            .unwrap()
            > m.id
    }));

    // The scanner is down: a visitor's file is held, an editor's refused.
    let down = base
        .clone()
        .with_scanner(fake(Err("clamd: refused".into())));
    let m = down.upload(private("%PDF-1.4\n%f\n")).await.unwrap();
    assert_eq!(m.quarantine, Some(Quarantine::ScanFailed));
    assert_eq!(m.scan_note, "clamd: refused");
    assert!(down.upload(up(b"%PDF-1.4\n%g\n", "g.pdf")).await.is_err());
    let list = base.quarantined(10).await.unwrap();
    assert_eq!(list.iter().map(|m| m.id).collect::<Vec<_>>(), [m.id]);
}

/// A crash between writing a file's folder and committing its row leaves a
/// folder no row owns: the sweep removes it once it is old enough, and
/// never a folder whose row exists.
#[tokio::test(flavor = "multi_thread")]
async fn orphaned_file_folders_are_swept() {
    let Some(t) = TestDb::create("media_orphans").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = MediaStore::new(
        t.db.clone(),
        MediaConfig::default(),
        dir.path().join("media"),
    );
    let photo = jpeg_with_gps(400, 300);
    let kept = store.upload(up(&photo, "kept.jpg")).await.unwrap();
    let orphan = dir
        .path()
        .join("media/public")
        .join((kept.id + 1000).to_string());
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("x.jpg"), b"x").unwrap();
    let private_orphan = dir.path().join("media/private/77777");
    std::fs::create_dir_all(&private_orphan).unwrap();
    // Too young: it may be an upload on its way to its commit.
    let hour = std::time::Duration::from_secs(3600);
    assert_eq!(store.sweep_orphans(hour).await.unwrap(), 0);
    assert!(orphan.exists());
    assert_eq!(
        store
            .sweep_orphans(std::time::Duration::ZERO)
            .await
            .unwrap(),
        2
    );
    assert!(!orphan.exists() && !private_orphan.exists());
    assert!(store.path(&kept).exists());
    t.cleanup().await;
}
