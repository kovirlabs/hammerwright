//! Uploads that continue, over HTTP against a real `engine serve` (D005): a
//! cut connection, an engine restart, the refusals, and that nothing is in
//! the library or served before `finish/`. The parts themselves:
//! engine-media's tests/partial.rs; the gate: admin_gate.rs; the storage
//! floor: storage_floor.rs.
//!
//! Needs `--all-features` and ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "admin", feature = "media", feature = "roles"))]

mod common;

use std::io::Write;
use std::net::TcpStream;
use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

const UPLOADS: &str = "/admin/api/media/uploads/";
const LEN: usize = 6_000_000;

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_continues_after_a_cut_and_a_restart() {
    let Some(t) = TestDb::create("media_parts_http").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

struct Editor {
    b: Browser,
    csrf: String,
}

impl Editor {
    fn sign_in(port: u16, email: &str) -> Editor {
        let mut b = Browser::new(port);
        assert_eq!(b.sign_in(email).status, 303);
        let csrf = hidden(&b.get("/admin/media/").body, "_csrf");
        assert!(!csrf.is_empty());
        Editor { b, csrf }
    }
    fn send(&mut self, method: &str, path: &str, h: &[(&str, &str)], body: Option<&[u8]>) -> Resp {
        let mut all = vec![
            ("X-CSRF-Token", self.csrf.as_str()),
            ("Tus-Resumable", "1.0.0"),
        ];
        all.extend_from_slice(h);
        self.b.request_bytes(
            method,
            path,
            body.map(|b| (b.to_vec(), "application/offset+octet-stream".into())),
            &all,
        )
    }
    fn create(&mut self, len: usize) -> Resp {
        let len = len.to_string();
        // `Harbour.png`: the name never decides the type.
        self.send(
            "POST",
            UPLOADS,
            &[
                ("Upload-Length", &len),
                ("Upload-Metadata", "filename SGFyYm91ci5wbmc="),
            ],
            Some(b""),
        )
    }
    fn patch(&mut self, at: &str, offset: usize, body: &[u8]) -> Resp {
        let offset = offset.to_string();
        self.send("PATCH", at, &[("Upload-Offset", &offset)], Some(body))
    }
    fn head(&mut self, at: &str) -> Resp {
        self.send("HEAD", at, &[], None)
    }
    fn finish(&mut self, at: &str) -> Resp {
        self.send(
            "POST",
            &format!("{at}finish/"),
            &[],
            Some(br#"{"alt": "The harbour", "credit": "A. Painter", "rights_expires": "2099-01-31"}"#),
        )
    }
}

fn offset(r: &Resp) -> usize {
    r.header("upload-offset")
        .unwrap_or_else(|| panic!("{r:?}"))
        .parse()
        .unwrap()
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for email in ["ed@example.org", "eve@example.org"] {
        engine(
            db,
            &[
                "user", "create", "--site", s, "--email", email, "--role", "editor",
            ],
            None,
        );
    }
    let mut file = b"%PDF-1.4\n".to_vec();
    let mut i = 0u32;
    while file.len() < LEN {
        file.extend_from_slice(&i.wrapping_mul(2_654_435_761).to_le_bytes());
        i += 1;
    }
    file.truncate(LEN);

    let (server, port) = serve(db, &site, &dir.path().join("one.log"), &[]);
    let mut ed = Editor::sign_in(port, "ed@example.org");
    let r = ed.create(LEN);
    assert_eq!(r.status, 201, "{}", r.body);
    let at = r.location().to_string();
    assert!(at.starts_with(UPLOADS), "{at}");
    assert!(r.header("upload-expires").is_some());

    // The phone loses its connection in the middle of a request.
    let cut = 1_000_003;
    {
        let cookies: Vec<String> = ed.b.jar.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(
            format!(
                "PATCH {at} HTTP/1.1\r\nHost: localhost:{port}\r\nCookie: {}\r\n\
                 X-CSRF-Token: {}\r\nTus-Resumable: 1.0.0\r\nUpload-Offset: 0\r\n\
                 Content-Type: application/offset+octet-stream\r\nContent-Length: {LEN}\r\n\r\n",
                cookies.join("; "),
                ed.csrf
            )
            .as_bytes(),
        )
        .unwrap();
        c.write_all(&file[..cut]).unwrap();
    }
    wait_for("what arrived before the cut", || {
        offset(&ed.head(&at)) == cut
    });

    // The engine restarts; the session and the upload are still there.
    drop(server);
    let (_server, port) = serve(db, &site, &dir.path().join("two.log"), &[]);
    ed.b.port = port;
    let r = ed.head(&at);
    assert_eq!((r.status, offset(&r)), (200, cut));
    assert_eq!(r.header("upload-length"), Some("6000000"));
    assert!(r.header("cache-control").unwrap().contains("no-store"));
    assert!(r.bytes.is_empty());

    // The wrong place, with the right one in the answer.
    let r = ed.patch(&at, 0, &file[..1000]);
    assert_eq!((r.status, offset(&r)), (409, cut), "{}", r.body);
    // Too much, and what is no tus request.
    let r = ed.patch(&at, cut, &file);
    assert_eq!(r.status, 413, "{}", r.body);
    let cut_at = cut.to_string();
    let csrf = ed.csrf.clone();
    let plain = [
        ("X-CSRF-Token", csrf.as_str()),
        ("Upload-Offset", cut_at.as_str()),
    ];
    let r = ed.b.request("PATCH", &at, Some("x".into()), &plain);
    assert_eq!(r.status, 412, "{}", r.body);
    // Too large a file is refused before a byte is sent.
    let r = ed.create(10 * 1024 * 1024 + 1);
    assert_eq!(r.status, 413, "{}", r.body);
    assert!(r.body.contains("too_large"), "{}", r.body);

    // Not finished: not listed, and no path leads to it.
    let id = at.trim_end_matches('/').rsplit('/').next().unwrap();
    assert!(!ed.b.get("/admin/media/").body.contains("harbour"));
    for p in [
        format!("/media/partial/{id}/part"),
        format!("/media/{id}/part"),
        format!("/media/..%2Fpartial%2F{id}/part"),
        format!("/data/media/partial/{id}/part"),
    ] {
        assert_eq!(ed.b.get(&p).status, 404, "{p}");
    }
    assert_eq!(ed.finish(&at).status, 409);

    // Another editor gets the answer for an id that was never given out.
    let mut eve = Editor::sign_in(port, "eve@example.org");
    let never = format!("{UPLOADS}{}/", "0".repeat(32));
    let mut answers = |at: &str| {
        [
            eve.head(at),
            eve.patch(at, cut, b"x"),
            eve.finish(at),
            eve.send("DELETE", at, &[], None),
        ]
        .map(|r| {
            let h: Vec<_> = r.headers.into_iter().filter(|(k, _)| k != "date").collect();
            (r.status, h, r.body)
        })
    };
    let theirs = answers(&at);
    assert!(theirs.iter().all(|a| a.0 == 404), "{theirs:?}");
    assert_eq!(theirs, answers(&never));

    // The rest in one request, far over axum's own 2 MB limit.
    let r = ed.patch(&at, cut, &file[cut..]);
    assert_eq!((r.status, offset(&r)), (204, LEN), "{}", r.body);
    // Details that can't be: refused, and the upload stays for another try.
    let wrong = Some(&br#"{"folder": 77}"#[..]);
    let r = ed.send("POST", &format!("{at}finish/"), &[], wrong);
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(offset(&ed.head(&at)), LEN);
    let r = ed.finish(&at);
    assert_eq!(r.status, 200, "{}", r.body);
    let first: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(first["type"], "application/pdf");
    assert_eq!(first["alt"], "The harbour");
    let page = ed.b.get(first["edit"].as_str().unwrap()).body;
    assert!(page.contains("value=\"A. Painter\"") && page.contains("value=\"2099-01-31\""));
    // The answer was lost: the same file, not a second one.
    let r = ed.finish(&at);
    assert_eq!(
        first,
        serde_json::from_str::<serde_json::Value>(&r.body).unwrap()
    );
    let r = ed.b.get(first["url"].as_str().unwrap());
    assert_eq!(r.status, 200);
    assert!(r.bytes == file, "the file came through whole");

    // A type that is not taken, whatever its name: refused, and gone.
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>";
    let at = ed.create(svg.len()).location().to_string();
    assert_eq!(ed.patch(&at, 0, svg).status, 204);
    let r = ed.finish(&at);
    assert_eq!(r.status, 415, "{}", r.body);
    assert!(r.body.contains("refused"), "{}", r.body);
    assert_eq!(ed.head(&at).status, 404);

    // Given up.
    let at = ed.create(10).location().to_string();
    assert_eq!(ed.send("DELETE", &at, &[], None).status, 204);
    assert_eq!(ed.head(&at).status, 404);
    // One file was stored in all.
    assert_eq!(
        engine(db, &["media", "list", "--site", s], None)
            .lines()
            .filter(|l| l.contains("harbour"))
            .count(),
        1
    );
}
