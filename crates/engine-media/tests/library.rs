//! The asset library against the test database (skipped without
//! ENGINE_TEST_DATABASE_URL): details, crops around the focal point,
//! expired rights and the usage index.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use engine_db::testing::TestDb;
use engine_db::{Timestamp, migrate};
use engine_media::process::Ratio;
use engine_media::storage::BoxFuture;
use engine_media::usage::{self, Layout, TypeLayout};
use engine_media::{
    Details, ImageData, Media, MediaConfig, MediaError, MediaStore, PublicStorage, Rights, Upload,
};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use serde_json::json;
use tower::ServiceExt;

/// Red on the left half, blue on the right.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let img = RgbImage::from_fn(w, h, |x, _| {
        Rgb(if x < w / 2 { [255, 0, 0] } else { [0, 0, 255] })
    });
    let mut out = Vec::new();
    DynamicImage::from(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

async fn add(store: &MediaStore, name: &str) -> Media {
    store
        .upload(Upload {
            bytes: &picture(1000, 500),
            filename: name,
            alt: "Two colours",
            private: false,
            uploaded_by: None,
            upload_id: None,
        })
        .await
        .unwrap()
}

/// `YYYY-MM-DD`, `days` from today.
fn day(days: i64) -> Option<String> {
    let t = Timestamp::now().plus_seconds(days * 86_400);
    Some(t.iso()[..10].to_string())
}

/// The bucket, as the paths it holds.
#[derive(Default)]
struct Bucket(Mutex<BTreeSet<String>>);

impl Bucket {
    fn files(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().cloned().collect()
    }
}

impl PublicStorage for Bucket {
    fn describe(&self) -> String {
        "a test bucket".into()
    }
    fn put<'a>(
        &'a self,
        rel: &'a str,
        _body: &'a [u8],
        _mime: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(rel.to_string());
            Ok(())
        })
    }
    fn delete<'a>(&'a self, rel: &'a str) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().remove(rel);
            Ok(())
        })
    }
}

fn store(t: &TestDb, dir: &Path, withdraw_expired: bool, bucket: &Arc<Bucket>) -> MediaStore {
    let cfg = MediaConfig {
        withdraw_expired,
        ..Default::default()
    };
    MediaStore::new(t.db.clone(), cfg, dir.join("media")).with_public_storage(bucket.clone())
}

async fn status(store: &MediaStore, url: &str) -> StatusCode {
    engine_media::web::router(store.clone())
        .oneshot(Request::get(url).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test(flavor = "multi_thread")]
async fn details_and_crops_around_the_focal_point() {
    let Some(t) = TestDb::create("media_library_crops").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let bucket = Arc::new(Bucket::default());
    let store = store(&t, dir.path(), false, &bucket);
    let m = add(&store, "two.png").await;

    let details = Details {
        title: " Two colours ".into(),
        caption: "Red and blue".into(),
        credit: "A. Painter".into(),
        rights_note: "Licensed for the web".into(),
        rights_expires: day(400),
        keywords: "red, blue".into(),
        focal: Some((0.1, 0.5)),
        ..Details::of(&m)
    };
    let m = store.set_details(m.id, m.version, &details).await.unwrap();
    assert_eq!(m.title, "Two colours");
    assert_eq!(m.alt, "Two colours");
    assert_eq!(m.rights_expires, day(400));
    assert_eq!(m.rights(), Rights::Fine);
    assert_eq!(m.focal(), Some((0.1, 0.5)));
    // Read at an older version: refused, like the description alone.
    assert!(matches!(
        store.set_details(m.id, m.version - 1, &details).await,
        Err(MediaError::Conflict { .. })
    ));
    // Changing the description alone keeps the rest.
    let m = store.set_alt(m.id, m.version, "Halves").await.unwrap();
    assert_eq!(
        (m.alt.as_str(), m.credit.as_str()),
        ("Halves", "A. Painter")
    );
    let shown = serde_json::to_value(ImageData::of(&m).unwrap()).unwrap();
    assert_eq!(shown["credit"], "A. Painter");
    assert!(!shown.to_string().contains("Licensed"), "editors only");

    // The left edge is kept in view, in every copy.
    let square = Ratio::parse("1:1").unwrap();
    let left = store.crop(&m, square).await.unwrap().unwrap();
    assert_eq!(left.sizes, [(320, 320), (500, 500)]);
    let file = m.crop_file(&left.ratio, &left.focal, 320);
    assert_eq!(file, "two-1x1-010050-320.png");
    let img = image::open(store.folder(&m).join(&file)).unwrap().to_rgb8();
    assert_eq!(img.get_pixel(300, 160).0, [255, 0, 0]);
    let url = format!("/media/{}/{file}", m.id);
    assert_eq!(status(&store, &url).await, StatusCode::OK);
    assert!(bucket.files().contains(&format!("{}/{file}", m.id)));
    // Asked again: the same files, not made anew; no new version.
    assert_eq!(store.crop(&m, square).await.unwrap().unwrap(), left);
    assert_eq!(store.get(m.id).await.unwrap().unwrap().version, m.version);

    // A moved point makes new files under new names; the old ones stay for
    // pages already published, for a day.
    let moved = Details {
        focal: Some((0.9, 0.5)),
        ..Details::of(&m)
    };
    let m = store.set_details(m.id, m.version, &moved).await.unwrap();
    let right = store.crop(&m, square).await.unwrap().unwrap();
    let new = m.crop_file(&right.ratio, &right.focal, 320);
    let img = image::open(store.folder(&m).join(&new)).unwrap().to_rgb8();
    assert_eq!(img.get_pixel(20, 160).0, [0, 0, 255]);
    assert_eq!(store.sweep_crops().await.unwrap(), 0);
    assert_eq!(status(&store, &url).await, StatusCode::OK);
    engine_db::query("UPDATE engine_media SET updated_at = now() - interval '2 days'")
        .execute(&t.db)
        .await
        .unwrap();
    assert_eq!(store.sweep_crops().await.unwrap(), 1);
    assert_eq!(status(&store, &url).await, StatusCode::NOT_FOUND);
    assert!(store.folder(&m).join(&new).exists());

    // Deleting takes the crops along, from the bucket too.
    store.delete(m.id, m.version).await.unwrap();
    assert_eq!(bucket.files(), Vec::<String>::new());
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_files_are_listed_and_withdrawn_only_when_asked() {
    let Some(t) = TestDb::create("media_library_rights").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let bucket = Arc::new(Bucket::default());
    let lax = store(&t, dir.path(), false, &bucket);
    let mut ids = Vec::new();
    for (name, until) in [
        ("old.png", day(-1)),
        ("today.png", day(0)),
        ("soon.png", day(30)),
        ("later.png", day(31)),
        ("free.png", None),
    ] {
        let m = add(&lax, name).await;
        let d = Details {
            rights_expires: until,
            ..Details::of(&m)
        };
        ids.push(lax.set_details(m.id, m.version, &d).await.unwrap().id);
    }
    let list = lax.expiring(10, 0).await.unwrap();
    let got: Vec<(i64, Rights)> = list.iter().map(|m| (m.id, m.rights())).collect();
    // The last day itself is still allowed.
    assert_eq!(
        got,
        [
            (ids[0], Rights::Expired),
            (ids[1], Rights::Soon),
            (ids[2], Rights::Soon)
        ]
    );
    assert_eq!(lax.expiring_count().await.unwrap(), 3);

    // By default an expired file is only marked.
    let old = list[0].clone();
    let square = Ratio::parse("1:1").unwrap();
    let crop = lax.crop(&old, square).await.unwrap().unwrap();
    let urls = [
        old.url().unwrap(),
        old.variant_url(320).unwrap(),
        format!(
            "/media/{}/{}",
            old.id,
            old.crop_file(&crop.ratio, &crop.focal, 320)
        ),
    ];
    let before = bucket.files();
    assert_eq!(lax.apply_rights().await.unwrap(), 0);
    assert_eq!(status(&lax, &urls[0]).await, StatusCode::OK);

    // With the setting on it is gone from the site, the bucket and the
    // templates; nothing else is.
    let strict = store(&t, dir.path(), true, &bucket);
    assert_eq!(strict.apply_rights().await.unwrap(), 1);
    assert_eq!(strict.apply_rights().await.unwrap(), 0, "once");
    for u in &urls {
        assert_eq!(status(&strict, u).await, StatusCode::GONE, "{u}");
    }
    let gone = strict.get(old.id).await.unwrap().unwrap();
    assert!(gone.withdrawn_at.is_some() && gone.url().is_none());
    assert!(ImageData::of(&gone).is_none());
    assert!(strict.crop(&gone, square).await.unwrap().is_none());
    assert!(
        !bucket
            .files()
            .iter()
            .any(|f| f.starts_with(&format!("{}/", old.id)))
    );
    let today = strict.get(ids[1]).await.unwrap().unwrap();
    assert_eq!(status(&strict, &today.url().unwrap()).await, StatusCode::OK);
    // Editors can still open it, and the orphan sweep leaves it alone.
    strict
        .sweep_orphans(std::time::Duration::ZERO)
        .await
        .unwrap();
    assert!(!strict.read(&gone).await.unwrap().is_empty());

    // A renewed licence puts it back at once.
    let renew = Details {
        rights_expires: day(100),
        ..Details::of(&gone)
    };
    let back = strict
        .set_details(gone.id, gone.version, &renew)
        .await
        .unwrap();
    assert!(back.withdrawn_at.is_none());
    for u in &urls {
        assert_eq!(status(&strict, u).await, StatusCode::OK, "{u}");
    }
    assert_eq!(bucket.files(), before);

    // So does turning the setting off.
    let end = Details {
        rights_expires: day(-5),
        ..Details::of(&back)
    };
    let gone = strict
        .set_details(back.id, back.version, &end)
        .await
        .unwrap();
    assert!(gone.withdrawn_at.is_some());
    assert_eq!(lax.apply_rights().await.unwrap(), 1);
    assert_eq!(status(&lax, &urls[0]).await, StatusCode::OK);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_usage_index_follows_the_items() {
    let Some(t) = TestDb::create("media_library_usage").await else {
        return;
    };
    migrate::apply(&t.db, &engine_media::migrations())
        .await
        .unwrap();
    engine_db::sql::raw(
        &t.db,
        "CREATE TABLE content_post (id bigserial PRIMARY KEY, cover bigint, body text);
         INSERT INTO content_post (cover, body) VALUES (7, 'none'), (null, '![](/media/7/a.jpg)');",
    )
    .await
    .unwrap();
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    let mut layout = Layout {
        types: BTreeMap::from([(
            "post".to_string(),
            TypeLayout {
                table: "content_post".into(),
                media: set(&["cover"]),
                text: set(&["body"]),
            },
        )]),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let base = MediaStore::new(t.db.clone(), MediaConfig::default(), dir.path().into());
    let store = base.clone().with_usage(layout.clone());
    let used = async |s: &MediaStore, id| -> Vec<(i64, String)> {
        let v = s.used_by(id).await.unwrap();
        v.into_iter().map(|u| (u.item_id, u.fields)).collect()
    };

    // Built once from what is there already.
    assert_eq!(store.ensure_usage().await.unwrap(), Some(2));
    assert_eq!(store.ensure_usage().await.unwrap(), None);
    assert_eq!(
        used(&store, 7).await,
        [(2, "body".into()), (1, "cover".into())]
    );

    // Then every save brings its item up to date, in its transaction.
    let one = json!({"cover": 7, "body": "none"});
    let two = json!({"cover": 8, "body": "/media/8/x.jpg"});
    let (one, two) = (one.as_object().unwrap(), two.as_object().unwrap());
    let mut tx = t.db.begin().await.unwrap();
    usage::record(&layout, &mut tx, "post", 1, Some(one), Some(two))
        .await
        .unwrap();
    drop(tx);
    assert_eq!(used(&store, 8).await, [], "rolled back with the save");
    let mut tx = t.db.begin().await.unwrap();
    usage::record(&layout, &mut tx, "post", 1, Some(one), Some(two))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(used(&store, 7).await, [(2, "body".into())]);
    assert_eq!(used(&store, 8).await, [(1, "body, cover".into())]);
    let mut tx = t.db.begin().await.unwrap();
    usage::record(&layout, &mut tx, "post", 1, Some(two), None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(used(&store, 8).await, []);

    // A save under way holds a rebuild back until it commits, so the
    // rebuild sees its item and nothing is lost or doubled.
    let mut tx = t.db.begin().await.unwrap();
    engine_db::query("INSERT INTO content_post (cover) VALUES (9)")
        .execute(&mut tx)
        .await
        .unwrap();
    let nine = json!({"cover": 9});
    usage::record(&layout, &mut tx, "post", 3, None, nine.as_object())
        .await
        .unwrap();
    let rebuild = tokio::spawn({
        let store = store.clone();
        async move { store.rebuild_usage().await.unwrap() }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!rebuild.is_finished(), "waits for the save");
    tx.commit().await.unwrap();
    assert_eq!(rebuild.await.unwrap(), 3);
    assert_eq!(used(&store, 9).await, [(3, "cover".into())]);

    // Changed content types: built again.
    layout.types.get_mut("post").unwrap().text.clear();
    let store = base.with_usage(layout);
    assert_eq!(store.ensure_usage().await.unwrap(), Some(2));
    assert_eq!(used(&store, 7).await, [(1, "cover".into())]);
    t.cleanup().await;
}
