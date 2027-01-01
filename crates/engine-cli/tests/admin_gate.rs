//! Every admin route goes through the same gate. The routes are read from
//! the admin's router source (so a route added later is covered without
//! touching this test), filled with sample parameters, and each one must
//! refuse: (a) no session, (b) a signed-in member without admin access,
//! and (d) a state-changing request (POST/PUT/PATCH/DELETE, and HEAD, which
//! only the resumable uploads have) without the CSRF token, from
//! an administrator who is otherwise allowed; and (e) every route that
//! keeps the site in trust or holds personal data (Site maintenance
//! included), as a developer (D039).
//! ((c), the retired
//! `require_totp_for_admins`, went with D012: administrators never use
//! TOTP.)
//!
//! Needs the `cms` features (`--all-features`) and ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "admin", feature = "roles"))]

mod common;

use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

const ADMIN_PW: &str = "admin password, long enough";
const MEMBER_PW: &str = "member password, long enough";

/// (method, path) of every route registered in engine-admin, with
/// parameters filled in.
fn admin_routes() -> Vec<(String, String)> {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine-admin/src");
    let mut out = Vec::new();
    // Every source file, in subfolders too (`contrib/`).
    let mut files = Vec::new();
    let mut dirs = vec![src_dir];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    for f in files {
        let text = std::fs::read_to_string(f).unwrap();
        // `.route("/admin/...", get(x).post(y))`, possibly over several lines.
        let mut rest = text.as_str();
        while let Some(i) = rest.find(".route(") {
            rest = &rest[i + 7..];
            let Some(q1) = rest.find('"') else { break };
            let after = &rest[q1 + 1..];
            let Some(q2) = after.find('"') else { break };
            let path = &after[..q2];
            // The handlers up to the next route, or the end of the chain
            // (`;`, or the closing brace of a function returning it).
            let end = [".route(", ";", "\n}"]
                .iter()
                .filter_map(|m| after.find(m))
                .min()
                .unwrap_or(after.len());
            let call = &after[q2..end];
            if !path.starts_with("/admin/") {
                continue;
            }
            let filled = path
                .replace("{ty}", "article")
                .replace("{vocab}", "topics")
                .replace("{field}", "sections")
                .replace("{name}", "editor")
                .split('/')
                .map(|seg| {
                    if seg.starts_with('{') {
                        "1".to_string()
                    } else {
                        seg.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            for (needle, method) in [
                ("get(", "GET"),
                ("head(", "HEAD"),
                ("post(", "POST"),
                ("put(", "PUT"),
                ("patch(", "PATCH"),
                ("delete(", "DELETE"),
            ] {
                if call.contains(needle) {
                    out.push((method.to_string(), filled.clone()));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn send(b: &mut Browser, method: &str, path: &str, csrf: Option<&str>) -> Resp {
    let mut h: Vec<(&str, &str)> = Vec::new();
    if let Some(c) = csrf {
        h.push(("X-CSRF-Token", c));
    }
    match method {
        "GET" | "HEAD" | "DELETE" => b.request(method, path, None, &h),
        // An upload's next bytes: whole but for what the caller leaves out.
        "PATCH" => {
            h.push(("Tus-Resumable", "1.0.0"));
            h.push(("Upload-Offset", "0"));
            b.request_bytes(
                "PATCH",
                path,
                Some((b"x".to_vec(), "application/offset+octet-stream".into())),
                &h,
            )
        }
        "PUT" => {
            h.push(("Content-Type", "application/json"));
            b.request(
                "PUT",
                path,
                Some(r#"{"version": 1, "blocks": []}"#.into()),
                &h,
            )
        }
        _ => {
            let r = b.request("POST", path, Some(String::new()), &h);
            if r.status == 400 || r.status == 415 {
                // A multipart route (uploads) rejects a urlencoded body
                // before its handler runs; send an empty multipart body.
                return b.request_bytes(
                    "POST",
                    path,
                    Some((
                        b"--x--\r\n".to_vec(),
                        "multipart/form-data; boundary=x".into(),
                    )),
                    &h,
                );
            }
            r
        }
    }
}

/// A refusal: a redirect to sign in / enrol, 401 or 403; or 404 for a
/// route this build does not mount (405 when only the static server
/// answers). Never a success.
fn refused(r: &Resp) -> bool {
    matches!(r.status, 303 | 401 | 403 | 404 | 405)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_admin_route_is_gated() {
    let Some(t) = TestDb::create("every_admin_route_is_gated").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn scenario(db: &str) {
    let routes = admin_routes();
    assert!(
        routes.len() > 30 && routes.iter().any(|(_, p)| p.starts_with("/admin/api/")),
        "the router source was read: {routes:?}"
    );
    if cfg!(feature = "visual-editor") {
        for want in [
            ("GET", "/admin/editor/article/1/"),
            ("GET", "/admin/editor/article/1/frame/"),
            ("POST", "/admin/api/items/article/1/preview/"),
            ("PUT", "/admin/api/items/article/1/blocks/"),
        ] {
            assert!(
                routes.iter().any(|(m, p)| m == want.0 && p == want.1),
                "the visual editor's {want:?} is enumerated: {routes:?}"
            );
        }
        assert!(
            !routes
                .iter()
                .any(|(m, p)| m == "GET" && p.ends_with("/blocks/") && p.contains("/api/")),
            "no handler is misread: {routes:?}"
        );
    }
    if cfg!(feature = "media") {
        for want in [
            ("POST", "/admin/api/media/uploads/"),
            ("HEAD", "/admin/api/media/uploads/1/"),
            ("PATCH", "/admin/api/media/uploads/1/"),
            ("DELETE", "/admin/api/media/uploads/1/"),
            ("POST", "/admin/api/media/uploads/1/finish/"),
        ] {
            assert!(
                routes.iter().any(|(m, p)| m == want.0 && p == want.1),
                "the resumable uploads' {want:?} is enumerated: {routes:?}"
            );
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for (email, pw) in [
        ("admin@example.org", ADMIN_PW),
        ("member@example.org", MEMBER_PW),
    ] {
        engine(
            db,
            &[
                "user",
                "create",
                "--site",
                s,
                "--email",
                email,
                "--password-stdin",
            ],
            Some(&format!("{pw}\n")),
        );
    }
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "dev@example.org",
            "--role",
            "developer",
        ],
        None,
    );

    // (a), (b), (d) with the default settings.
    {
        passwords_on(db, &site);
        let (_server, port) = serve(db, &site, &dir.path().join("serve1.log"), &[]);
        let mut anon = Browser::new(port);
        let mut member = Browser::new(port);
        let r = member.login("member@example.org", MEMBER_PW);
        assert_eq!(r.status, 303, "{}\n{}", r.body, _server.log());
        let mut admin = Browser::new(port);
        assert_eq!(admin.sign_in("admin@example.org").status, 303);
        let mut dev = Browser::new(port);
        assert_eq!(dev.sign_in("dev@example.org").status, 303);
        // (e) A developer builds (models, form definitions) but never
        // operates the site or reads personal data (D039).
        // The forms pages only with `forms` (engine-admin's routes are
        // enumerated from its source, so they are listed either way).
        let forms = cfg!(feature = "forms");
        let builds: &[&str] = if forms {
            &["/admin/models/", "/admin/forms/", "/admin/forms/new/"]
        } else {
            &["/admin/models/"]
        };
        for p in builds {
            let r = dev.get(p);
            assert_eq!(r.status, 200, "{p} as a developer: {}", r.body);
        }
        let nav = dev.get("/admin/").body;
        for p in [
            "/admin/jobs/",
            "/admin/webhooks/",
            "/admin/redirects/",
            "/admin/moderation/",
            "/admin/consents/",
            "/admin/users/",
            "/admin/security/",
            "/admin/audit/",
            "/admin/holds/",
            "/admin/maintenance/",
        ] {
            assert!(
                !nav.contains(&format!("href=\"{p}\"")),
                "{p} in a developer's nav"
            );
        }
        let operator_only = |p: &str| {
            if !forms && (p.starts_with("/admin/forms") || p.starts_with("/admin/consents")) {
                return false;
            }
            [
                "/admin/jobs",
                "/admin/webhooks",
                "/admin/redirects",
                "/admin/moderation",
                "/admin/consents",
            ]
            .iter()
            .any(|x| p.starts_with(x))
                || [
                    "/admin/users",
                    "/admin/roles",
                    "/admin/security",
                    "/admin/audit",
                    // Legal holds: admin and super-admin.
                    "/admin/holds",
                    // Site maintenance (D039).
                    "/admin/maintenance",
                ]
                .iter()
                .any(|x| p.starts_with(x))
                || (p.starts_with("/admin/forms/")
                    && (p.contains("/submissions/")
                        || p.ends_with("/export.csv")
                        || p.ends_with("/retention/")))
        };
        // With the CSRF token, so the refusal is the role's, not the form's.
        let token = hidden(&dev.get("/admin/models/").body, "_csrf");
        assert!(!token.is_empty());
        let mut checked = 0;
        for (m, p) in routes.iter().filter(|(_, p)| operator_only(p)) {
            let r = send(&mut dev, m, p, Some(&token));
            assert!(
                matches!(r.status, 403..=405),
                "{m} {p} as a developer: {}",
                r.status
            );
            checked += 1;
        }
        assert!(checked > 10, "developer refusals checked: {checked}");
        if forms {
            // A form's submissions page (its personal data) is refused too.
            let r = dev.get("/admin/forms/contact/");
            assert!(
                matches!(r.status, 403 | 404),
                "submissions as a developer: {}",
                r.status
            );
            // Nor can a developer route submissions to themselves: a form's
            // notify list emails every submission's values, so only someone
            // who may read submissions sets it (D039).
            let new_form = |notify: &str| {
                vec![
                    ("_csrf", token.clone()),
                    ("name", "devform".to_string()),
                    ("title", "Dev form".to_string()),
                    ("store", "true".to_string()),
                    ("notify_to", notify.to_string()),
                    ("_rows", "1".to_string()),
                    ("f0.name", "email".to_string()),
                    ("f0.type", "email".to_string()),
                ]
            };
            let f = new_form("dev@example.org");
            let r = dev.post("/admin/forms/new/", &as_refs(&f));
            assert_eq!(r.status, 422, "a developer set a notify list: {}", r.body);
            let f = new_form("");
            let r = dev.post("/admin/forms/new/", &as_refs(&f));
            assert_eq!(r.status, 303, "a developer's form: {}", r.body);
            let edit = dev.get("/admin/forms/devform/edit/");
            assert_eq!(edit.status, 200, "{}", edit.body);
            let version = hidden(&edit.body, "_version");
            let mut f = new_form("dev@example.org");
            f.push(("_version", version.clone()));
            let r = dev.post("/admin/forms/devform/edit/", &as_refs(&f));
            assert_eq!(
                r.status, 422,
                "a developer changed a notify list: {}",
                r.body
            );
            // An administrator sets it; the developer's later save keeps it.
            let atoken = hidden(&admin.get("/admin/forms/").body, "_csrf");
            let mut f = new_form("office@example.org");
            f[0].1 = atoken;
            f.push(("_version", version));
            let r = admin.post("/admin/forms/devform/edit/", &as_refs(&f));
            assert_eq!(r.status, 303, "an admin's notify list: {}", r.body);
            let edit = dev.get("/admin/forms/devform/edit/");
            let mut f = new_form("office@example.org");
            f.push(("_version", hidden(&edit.body, "_version")));
            let r = dev.post("/admin/forms/devform/edit/", &as_refs(&f));
            assert_eq!(
                r.status, 303,
                "a developer's save, list unchanged: {}",
                r.body
            );
        }
        for (m, p) in &routes {
            let r = send(&mut anon, m, p, None);
            assert!(refused(&r), "{m} {p} without a session: {}", r.status);
            if r.status == 303 {
                assert!(
                    r.location().starts_with("/account/login/"),
                    "{m} {p}: {}",
                    r.location()
                );
            }
            let r = send(&mut member, m, p, None);
            assert!(
                matches!(r.status, 401 | 403 | 404 | 405),
                "{m} {p} as a member without admin rights: {}",
                r.status
            );
            if m != "GET" {
                let r = send(&mut admin, m, p, None);
                assert!(
                    matches!(r.status, 403..=405),
                    "{m} {p} without the CSRF token: {} {}",
                    r.status,
                    r.body
                );
            }
        }
    }
}

fn as_refs<'a>(v: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    v.iter().map(|(k, v)| (*k, v.as_str())).collect()
}
