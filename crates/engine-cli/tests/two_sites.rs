//! The v0.9 acceptance line "one install serves two client sites in two
//! languages, each taking a payment through a different gateway": the same
//! `engine` binary runs two copies of the `shop` example, each with its own
//! database and process (DECISIONS.md, "Many sites on one host"). Site A is
//! English and takes its payments through the fake provider in Stripe's
//! shape; site B is French, in euros, through the fake in PayPal's shape.
//! Each sells an order and starts, then cancels, a subscription from its
//! account page. Neither site sees the other's orders, subscriptions or
//! webhooks: a delivery signed for one is refused by the other, and the
//! other's checkout pages are not found.
//!
//! Needs `--features app,payments` and ENGINE_TEST_DATABASE_URL (skipped
//! otherwise).

#![cfg(all(feature = "payments", feature = "app"))]

mod common;

use std::path::{Path, PathBuf};

use common::*;
use engine_db::testing::TestDb;

const PW: &str = "ann's password, long enough";

struct Site {
    db: String,
    dir: PathBuf,
}

fn sql_text(db: &str, sql: &str) -> String {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let s = engine_db::testing::query_text(&d, &format!("SELECT ({sql})::text"))
            .await
            .unwrap();
        d.close().await;
        s
    })
}

fn path_of(location: &str) -> String {
    match location.split_once("://") {
        Some((_, rest)) => rest
            .find('/')
            .map(|i| rest[i..].to_string())
            .unwrap_or_default(),
        None => location.to_string(),
    }
}

/// A copy of the shop example in `language`, paying through the fake in
/// `shape`, in `currency`, with a monthly plan.
fn make_site(
    root: &Path,
    name: &str,
    db: &str,
    language: &str,
    shape: &str,
    currency: &str,
) -> Site {
    let dir = root.join(name);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/shop"),
        &dir,
    );
    let toml_path = dir.join("site.toml");
    let t = std::fs::read_to_string(&toml_path)
        .unwrap()
        .replace("language = \"en\"", &format!("language = \"{language}\""))
        .replace("currency = \"GBP\"", &format!("currency = \"{currency}\""))
        .replace(
            "provider = \"fake\"",
            &format!("provider = \"fake\"\nfake_shape = \"{shape}\""),
        );
    let t = format!(
        "{t}\n[payments.plans.member]\nlabel = \"Membership\"\namount = 500\ninterval = \"month\"\n\
         paypal_plan = \"P-TESTPLAN\"\n"
    );
    std::fs::write(&toml_path, t).unwrap();
    let s = dir.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "ann@example.org",
            "--name",
            "Ann",
            "--password-stdin",
        ],
        Some(&format!("{PW}\n")),
    );
    Site {
        db: db.to_string(),
        dir,
    }
}

/// Buy a mug; return the fake checkout path and the order's public id.
fn buy(b: &mut Browser, site: &Site) -> (String, String) {
    assert_eq!(b.sign_in("ann@example.org").status, 303);
    let shop = b.get("/shop/");
    let csrf = hidden(&shop.body, "_csrf");
    let r = b.post(
        "/_engine/shop/cart/",
        &[
            ("_csrf", &csrf),
            ("_page", "/shop/"),
            ("product", "enamel-mug"),
        ],
    );
    assert_eq!(r.status, 303);
    let cart = b.get("/shop/cart/");
    let key = hidden(&cart.body, "_key");
    let r = b.post(
        "/_engine/shop/checkout/",
        &[("_csrf", &csrf), ("_page", "/shop/cart/"), ("_key", &key)],
    );
    let checkout = r.location().to_string();
    assert!(
        checkout.starts_with("/_engine/payments/fake/checkout/"),
        "{checkout}"
    );
    let page = b.get(&checkout);
    let r = b.post(
        &checkout,
        &[("_csrf", &hidden(&page.body, "_csrf")), ("outcome", "pay")],
    );
    let back = path_of(r.location());
    let order = back.rsplit('=').next().unwrap().to_string();
    assert!(order.starts_with("ord_"), "{back}");
    wait_for("the order to be paid", || {
        sql_text(
            &site.db,
            &format!("SELECT status FROM engine_orders WHERE public_id = '{order}'"),
        ) == "paid"
    });
    (checkout, order)
}

/// Subscribe from the account page, pay, then cancel through the
/// server-rendered confirmation.
fn subscribe_and_cancel(b: &mut Browser, site: &Site, lang: &str) -> String {
    let account = b.get("/account/payments/");
    assert_eq!(account.status, 200, "{}", account.body);
    assert!(account.body.contains(&format!("lang=\"{lang}\"")));
    assert!(account.body.contains("Membership"));
    let r = b.post(
        "/_engine/shop/subscribe/",
        &[
            ("_csrf", &hidden(&account.body, "_csrf")),
            ("_key", &hidden(&account.body, "_key")),
            ("plan", "member"),
            ("holder", "me"),
        ],
    );
    assert_eq!(r.status, 303);
    let checkout = r.location().to_string();
    assert!(
        checkout.starts_with("/_engine/payments/fake/checkout/"),
        "{checkout}"
    );
    let page = b.get(&checkout);
    let r = b.post(
        &checkout,
        &[("_csrf", &hidden(&page.body, "_csrf")), ("outcome", "pay")],
    );
    let sub = path_of(r.location())
        .rsplit('=')
        .next()
        .unwrap()
        .to_string();
    assert!(sub.starts_with("sub_"), "{}", r.location());
    let status = |db: &str| {
        sql_text(
            db,
            &format!("SELECT status FROM engine_subscriptions WHERE public_id = '{sub}'"),
        )
    };
    wait_for("the subscription to start", || status(&site.db) == "active");
    let account = b.get("/account/payments/");
    let cancel = format!("/account/payments/me/{sub}/cancel/");
    assert!(account.body.contains(&cancel), "{}", account.body);
    let confirm = b.get(&cancel);
    assert_eq!(confirm.status, 200);
    assert!(
        confirm.body.contains("Cancel this subscription?"),
        "{}",
        confirm.body
    );
    let r = b.post(&cancel, &[("_csrf", &hidden(&confirm.body, "_csrf"))]);
    assert_eq!(r.location(), "/account/payments/?notice=asked");
    wait_for("the subscription to end", || {
        status(&site.db) == "cancelled"
    });
    sub
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sites_two_languages_two_gateways() {
    let Some(a) = TestDb::create("two_sites_a").await else {
        return;
    };
    let Some(b) = TestDb::create("two_sites_b").await else {
        a.cleanup().await;
        return;
    };
    let (ua, ub) = (a.url.clone(), b.url.clone());
    tokio::task::spawn_blocking(move || scenario(&ua, &ub))
        .await
        .unwrap();
    a.cleanup().await;
    b.cleanup().await;
}

fn scenario(db_a: &str, db_b: &str) {
    let root = tempfile::tempdir().unwrap();
    let a = make_site(root.path(), "site-a", db_a, "en", "stripe", "GBP");
    let b = make_site(root.path(), "site-b", db_b, "fr", "paypal", "EUR");
    let fake = [("ENGINE_PAYMENTS_FAKE", "1")];
    let (_sa, pa) = serve(db_a, &a.dir, &root.path().join("a.log"), &fake);
    let (_sb, pb) = serve(db_b, &b.dir, &root.path().join("b.log"), &fake);

    let mut ba = Browser::new(pa);
    let mut bb = Browser::new(pb);
    assert!(ba.get("/shop/").body.contains("£"));
    assert!(bb.get("/shop/").body.contains("€"));
    let (checkout_a, order_a) = buy(&mut ba, &a);
    let (checkout_b, order_b) = buy(&mut bb, &b);
    // Each gateway's own event shape reached each site.
    let ty = |db: &str| {
        sql_text(
            db,
            "SELECT string_agg(DISTINCT provider_type, ',') FROM engine_payment_events",
        )
    };
    assert_eq!(ty(db_a), "checkout.session.completed");
    assert_eq!(ty(db_b), "PAYMENT.CAPTURE.COMPLETED");

    let sub_a = subscribe_and_cancel(&mut ba, &a, "en");
    let sub_b = subscribe_and_cancel(&mut bb, &b, "fr");

    // Containment: neither database holds the other's records.
    for (db, order, sub) in [(db_a, &order_b, &sub_b), (db_b, &order_a, &sub_a)] {
        assert_eq!(
            sql_text(
                db,
                &format!(
                    "SELECT (SELECT count(*) FROM engine_orders WHERE public_id = '{order}') + \
                     (SELECT count(*) FROM engine_subscriptions WHERE public_id = '{sub}')"
                )
            ),
            "0"
        );
        assert_eq!(sql_text(db, "SELECT count(*) FROM engine_orders"), "1");
    }
    // A delivery signed for A is refused by B (and the other way round),
    // and nothing is stored; each site's fake pages know only its own
    // sessions.
    cross(pa, &checkout_a, pb, db_b);
    cross(pb, &checkout_b, pa, db_a);
}

/// Replay a delivery the site on `from` received at the site on `to`.
fn cross(from: u16, from_checkout: &str, to: u16, to_db: &str) {
    let (mut from, mut to) = (Browser::new(from), Browser::new(to));
    let d = from.get(&from_checkout.replace("/checkout/", "/deliveries/"));
    let v: serde_json::Value = serde_json::from_str(&d.body).unwrap();
    let body = v["deliveries"][0]["body"].as_str().unwrap();
    let sig = v["deliveries"][0]["signature"].as_str().unwrap();
    let before = sql_text(to_db, "SELECT count(*) FROM engine_payment_events");
    let r = to.request_bytes(
        "POST",
        "/_engine/payments/webhook/fake/",
        Some((body.as_bytes().to_vec(), "application/json".into())),
        &[("Hammerwright-Signature", sig)],
    );
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(
        sql_text(to_db, "SELECT count(*) FROM engine_payment_events"),
        before
    );
    assert_eq!(to.get(from_checkout).status, 404);
}
