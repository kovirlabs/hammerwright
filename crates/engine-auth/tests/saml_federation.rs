//! Federations' metadata in the database (skipped without
//! ENGINE_TEST_DATABASE_URL), from a pretend federation on this machine: an
//! aggregate and an MDQ service, their refreshes, and the last good copy
//! when a refresh fails, until it ends.

#![cfg(all(feature = "saml", feature = "roles", feature = "softkey"))]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use engine_auth::saml::feeds::Known;
use engine_auth::saml::testidp::{Member, TestIdp, aggregate};
use engine_auth::{Auth, AuthConfig, notify::MemoryNotifier};
use engine_db::testing::{TestDb, exec_sql, query_i64};
use engine_db::{Db, Timestamp};

/// What is at each path; anything else is a 404.
type Pages = Arc<Mutex<HashMap<String, String>>>;

fn server() -> (String, Pages) {
    let pages = Pages::default();
    let at = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", at.local_addr().unwrap());
    let served = pages.clone();
    std::thread::spawn(move || {
        for mut s in at.incoming().flatten() {
            let mut buf = [0; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = head.split(' ').nth(1).unwrap_or("");
            let page = served.lock().unwrap().get(path).cloned();
            let (status, body) = page.map_or(("404 Not Found", String::new()), |b| ("200 OK", b));
            let length = body.len();
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
        }
    });
    (base, pages)
}

fn auth(db: &TestDb, settings: &str) -> Auth {
    let t: toml::Table = toml::from_str(settings).unwrap();
    Auth::new(
        db.pools(),
        AuthConfig::from_site(Some(&t)).unwrap(),
        "Test",
        "http://localhost",
        Arc::new(MemoryNotifier::default()),
    )
}

async fn known(a: &Auth, id: &str) -> Known {
    a.saml_entity(&a.saml_federations()[0], id).await.unwrap()
}

async fn keys_of(a: &Auth, id: &str) -> usize {
    match known(a, id).await {
        Known::Usable(p) => p.keys.len(),
        _ => 0,
    }
}

async fn count(db: &Db) -> i64 {
    query_i64(db, "SELECT count(*) FROM engine_saml_entities")
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_good_copy_counts_until_it_ends() {
    let Some(t) = TestDb::create("saml_federation").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let db = t.users().clone();
    let (fed, idp, next) = (TestIdp::new(), TestIdp::new(), TestIdp::new());
    let (base, pages) = server();
    let put = |path: &str, xml: String| {
        pages.lock().unwrap().insert(path.into(), xml);
    };
    let nowhere = Path::new("/nonexistent");
    let settings = |place: &str, cert: &TestIdp, allow: &str| {
        format!(
            "[[saml_federation]]\nname = \"fed\"\nlabel = \"Fed\"\n{place}\n{allow}\n\
             signing_certificates = [\"{}\"]\n",
            cert.certificate()
        )
    };
    let place = format!("metadata_url = \"{base}/all.xml\"");
    let by = "registration_authorities = [\"https://federation.example\"]";
    let a = auth(&t, &settings(&place, &fed, by));
    let until = Timestamp::now().plus_minutes(60);
    let mut one = Member::new("a.example", "University A", &idp);
    let two = Member::new("b.example", "University B", &idp);
    let all = |members: &[&Member], until| {
        let inner: String = members.iter().map(|m| m.listed()).collect();
        fed.sign_metadata(&aggregate(&inner, until))
    };

    // Nothing yet: the server asks for it as it starts.
    assert_eq!(a.saml_unfetched().await.unwrap(), ["fed"]);
    let e = a.saml_refresh("fed", nowhere).await.unwrap_err();
    assert!(format!("{e:#}").contains("404"), "{e:#}");
    put("/all.xml", all(&[&one, &two], until));
    a.saml_refresh("fed", nowhere).await.unwrap();
    assert!(a.saml_unfetched().await.unwrap().is_empty());
    assert_eq!(count(&db).await, 2);
    assert_eq!(keys_of(&a, &one.entity_id).await, 1);

    // Its key rolls over: old and new, then new alone.
    one.certificates.push(next.certificate());
    put("/all.xml", all(&[&one, &two], until));
    a.saml_refresh("fed", nowhere).await.unwrap();
    assert_eq!(keys_of(&a, &one.entity_id).await, 2);
    one.certificates.remove(0);
    put("/all.xml", all(&[&one, &two], until));
    a.saml_refresh("fed", nowhere).await.unwrap();
    assert_eq!(keys_of(&a, &one.entity_id).await, 1);

    // Bad documents change nothing.
    let good = all(&[&one, &two], until);
    let evil = TestIdp::new();
    for (bad, why) in [
        (
            good.replace("University A", "University X"),
            "changed after",
        ),
        (
            evil.sign_metadata(&aggregate(&one.listed(), until)),
            "configured certificates",
        ),
        (all(&[&one], Timestamp::now().minus_minutes(1)), "expired"),
        (good[..good.len() / 2].to_string(), "not well-formed"),
        (all(&[], until), "none of the identity providers"),
    ] {
        put("/all.xml", bad);
        let e = a.saml_refresh("fed", nowhere).await.unwrap_err();
        assert!(format!("{e:#}").contains(why), "{why}: {e:#}");
        assert_eq!(count(&db).await, 2, "{why}");
    }
    // Who left the federation is gone.
    put("/all.xml", all(&[&one], until));
    a.saml_refresh("fed", nowhere).await.unwrap();
    assert!(matches!(known(&a, &two.entity_id).await, Known::No));
    assert_eq!(count(&db).await, 1);

    // The copy ends: nobody signs in through it, and the log can say why.
    let back = "UPDATE engine_saml_entities SET expires_at = now() - interval '1 minute'";
    exec_sql(&db, back).await.unwrap();
    match known(&a, &one.entity_id).await {
        Known::Expired(why) => assert!(why.contains("engine jobs list"), "{why}"),
        k => panic!("{k:?}"),
    }
    assert_eq!(a.saml_unfetched().await.unwrap(), ["fed"]);
    a.saml_refresh("fed", nowhere).await.unwrap();
    assert_eq!(keys_of(&a, &one.entity_id).await, 1);

    // A copy counts under the settings it was checked with only.
    let b = auth(&t, &settings(&place, &evil, by));
    assert!(matches!(known(&b, &one.entity_id).await, Known::No));
    assert_eq!(b.saml_unfetched().await.unwrap(), ["fed"]);

    // From a file beside site.toml.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fed.xml"), all(&[&two], until)).unwrap();
    let c = auth(&t, &settings("metadata_file = \"fed.xml\"", &fed, by));
    c.saml_refresh("fed", dir.path()).await.unwrap();
    assert_eq!(keys_of(&c, &two.entity_id).await, 1);
    assert_eq!(count(&db).await, 1);

    // One at a time: what came is kept, what failed is told and tried again.
    let allow = format!("entities = [\"{}\", \"{}\"]", one.entity_id, two.entity_id);
    let d = auth(
        &t,
        &settings(&format!("mdq_url = \"{base}/\""), &fed, &allow),
    );
    let path = |m: &Member| {
        let id = engine_core::web::url_encode(&m.entity_id);
        format!("/entities/{}", id.replace('/', "%2F"))
    };
    put(&path(&one), one.answer(&fed, until));
    // Another's metadata in its place.
    put(&path(&two), one.answer(&fed, until));
    let e = d.saml_refresh("fed", nowhere).await.unwrap_err();
    assert!(format!("{e:#}").contains("1 of 2"), "{e:#}");
    assert_eq!(keys_of(&d, &one.entity_id).await, 1);
    assert!(matches!(known(&d, &two.entity_id).await, Known::No));
    put(&path(&two), two.answer(&fed, until));
    d.saml_refresh("fed", nowhere).await.unwrap();
    assert_eq!(keys_of(&d, &two.entity_id).await, 1);
    // Gone from the service: the copy lasts until it ends.
    pages.lock().unwrap().clear();
    assert!(d.saml_refresh("fed", nowhere).await.is_err());
    assert_eq!(keys_of(&d, &one.entity_id).await, 1);
    t.cleanup().await;
}
