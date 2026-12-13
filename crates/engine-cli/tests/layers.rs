//! What each layer a request passes through costs, in microseconds, against
//! the limits in `bench/layer-budget.toml` (DECISIONS.md, "Per-layer speed
//! budget"). A layer's price is the request with it less the request
//! without it, or a direct call of it; nothing in the engine is timed or
//! switched off for this. Two whole signed-in requests are timed as well:
//! what the listed layers don't explain of them is the gap, so a layer
//! nobody listed shows up there.
//!
//! The comparison of the ledger with [`LAYERS`] runs in the normal suite.
//! The timing test is `#[ignore]`d: `scripts/check-layers.sh` runs it
//! alone, in a release build, pinned to one CPU. Needs `--all-features`
//! and ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app", feature = "organisations"))]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use engine_auth::{Auth, AuthConfig, Session, User};
use engine_cli::App;
use engine_cli::app::Context;
use engine_cli::testing::TestApp;
use engine_cli::testing::internals::{Rendered, RequestMode, language_layer, page_response};
use engine_core::compartments::{self, Compartment};
use engine_core::control::{Gate, Net, Trust};
use engine_core::defense::{self, Defense};
use engine_core::door::Door;
use engine_core::serve::{self, ServeConfig};
use engine_core::usercontent::UserContent;
use engine_core::web::FormData;
use engine_core::{dev, fragments};
use engine_db::testing::TestDb;
use minijinja::Value;
use serde::Deserialize;
use tower::ServiceExt as _;

/// Every layer, outermost first. The ledger must list exactly these.
const LAYERS: [&str; 14] = [
    "user-content-origin",
    "admin-door",
    "rate-limit",
    "attack-check",
    "client-address",
    "cache-safety",
    "language",
    "compartment",
    "session",
    "access-check",
    "csrf",
    "organisation-scope",
    "render",
    "response-headers",
];
/// The whole requests.
const REQUESTS: [&str; 2] = ["page", "form"];

const PUBLIC: &str = "localhost:4400";
const ADMIN: &str = "http://admin.localhost:4400";
const FILES: &str = "http://files.example.net";
const VISITOR: &str = "203.0.113.7";
const ORGANISATIONS: i64 = 200;

// ----- the ledger --------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    machines: BTreeMap<String, String>,
    layer: Vec<Layer>,
    request: Vec<Whole>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layer {
    name: String,
    protects: String,
    median_us: f64,
    limit_us: f64,
    date: String,
    machine: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Whole {
    name: String,
    what: String,
    /// The layers it passes, each once.
    layers: Vec<String>,
    median_us: f64,
    limit_us: f64,
    /// The most that `layers` may leave unexplained.
    gap_median_us: f64,
    gap_limit_us: f64,
    date: String,
    machine: String,
}

fn ledger() -> Ledger {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/layer-budget.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn same_names<'a>(
    what: &str,
    ledger: impl Iterator<Item = &'a str>,
    harness: impl Iterator<Item = &'a str>,
) {
    let listed: Vec<&str> = ledger.collect();
    let ledger: BTreeSet<&str> = listed.iter().copied().collect();
    assert_eq!(
        ledger.len(),
        listed.len(),
        "a {what} is in the ledger twice"
    );
    let harness: BTreeSet<&str> = harness.collect();
    assert!(
        ledger == harness,
        "bench/layer-budget.toml and crates/engine-cli/tests/layers.rs list different {what}s: \
         only in the ledger {:?}, only in the harness {:?}",
        ledger.difference(&harness).collect::<Vec<_>>(),
        harness.difference(&ledger).collect::<Vec<_>>(),
    );
}

fn check_ledger(l: &Ledger) {
    same_names(
        "layer",
        l.layer.iter().map(|x| x.name.as_str()),
        LAYERS.into_iter(),
    );
    same_names(
        "request",
        l.request.iter().map(|x| x.name.as_str()),
        REQUESTS.into_iter(),
    );
    for x in &l.layer {
        assert!(!x.protects.is_empty(), "{}: what it protects", x.name);
        assert!(x.limit_us > x.median_us, "{}: no headroom", x.name);
        assert!(l.machines.contains_key(&x.machine), "{}: machine", x.name);
        assert_eq!(x.date.len(), 10, "{}: date", x.name);
    }
    for x in &l.request {
        assert!(!x.what.is_empty(), "{}: what it is", x.name);
        assert!(x.limit_us > x.median_us, "{}: no headroom", x.name);
        assert!(x.gap_limit_us > x.gap_median_us, "{}: no headroom", x.name);
        assert!(l.machines.contains_key(&x.machine), "{}: machine", x.name);
        assert_eq!(x.date.len(), 10, "{}: date", x.name);
        let unique: BTreeSet<&String> = x.layers.iter().collect();
        assert_eq!(unique.len(), x.layers.len(), "{}: a layer twice", x.name);
        for n in &x.layers {
            assert!(LAYERS.contains(&n.as_str()), "{}: no layer {n}", x.name);
        }
    }
}

#[test]
fn the_ledger_and_the_harness_list_the_same_layers() {
    check_ledger(&ledger());
}

// ----- measuring ---------------------------------------------------------------

fn median(v: &mut [f64]) -> f64 {
    assert!(!v.is_empty());
    v.sort_by(f64::total_cmp);
    let n = v.len();
    (v[(n - 1) / 2] + v[n / 2]) / 2.0
}

fn us(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

/// Batches and calls in one for what needs no database: one call is too
/// short for the clock.
const BATCHES: usize = 150;
const BATCH: usize = 100;
/// Single calls of what asks the database.
const CALLS: usize = 400;

/// The median of `BATCHES` differences between a batch with and one
/// without, next to each other in time, the order alternating.
async fn difference<A, B>(mut with: impl FnMut() -> A, mut without: impl FnMut() -> B) -> f64
where
    A: Future<Output = Duration>,
    B: Future<Output = Duration>,
{
    with().await;
    without().await;
    let mut d = Vec::with_capacity(BATCHES);
    for i in 0..BATCHES {
        let (a, b);
        if i % 2 == 0 {
            a = with().await;
            b = without().await;
        } else {
            b = without().await;
            a = with().await;
        }
        d.push((us(a) - us(b)) / BATCH as f64);
    }
    median(&mut d)
}

/// The visitor's headers, as the front door passes them on.
fn headers(cookies: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in [
        (header::HOST, PUBLIC),
        (
            header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
        ),
        (
            header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        ),
        (header::ACCEPT_LANGUAGE, "en-GB,en;q=0.5"),
        (header::COOKIE, cookies),
    ] {
        h.insert(k, HeaderValue::from_str(v).unwrap());
    }
    h.insert("x-forwarded-for", HeaderValue::from_static(VISITOR));
    h
}

fn request(method: &str, path: &str, headers: &HeaderMap, body: String) -> Request {
    let mut r = Request::new(Body::from(body));
    *r.method_mut() = method.parse().unwrap();
    *r.uri_mut() = path.parse().unwrap();
    *r.headers_mut() = headers.clone();
    r.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 49152))));
    r
}

/// A batch of requests to `path` into `r`.
async fn batch(r: &Router, path: &str, h: &HeaderMap) -> Duration {
    let reqs: Vec<Request> = (0..BATCH)
        .map(|_| request("GET", path, h, String::new()))
        .collect();
    let t = Instant::now();
    for q in reqs {
        let resp = r.clone().oneshot(q).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        std::hint::black_box(resp);
    }
    t.elapsed()
}

async fn layer(with: &Router, without: &Router, path: &str, h: &HeaderMap) -> f64 {
    difference(|| batch(with, path, h), || batch(without, path, h)).await
}

/// The answer behind the layers under test: ready at once.
fn ready() -> Response {
    "ok".into_response()
}

/// The routers that differ by one layer each.
struct Stack {
    bare: Router,
    base: Router,
    user_content: Router,
    door: Router,
    client: Router,
    gate: Router,
    gate_attack: Router,
    plain: Router,
    language: Router,
    compartment: Router,
    /// The visitor's headers with a valid "under attack" pass.
    pass: HeaderMap,
}

fn trust() -> Trust {
    Trust {
        proxies: vec![Net::parse("127.0.0.0/8").unwrap()],
        ..Trust::default()
    }
}

/// The levers a busy site has on: a rate limit nobody here reaches, and
/// blocked networks.
fn levers(g: &Gate) {
    g.set_rate(1_000_000);
    g.set_blocks(
        (0..32)
            .map(|i| Net::parse(&format!("198.51.{i}.0/24")).unwrap())
            .collect(),
    );
}

impl Stack {
    fn new(app: &TestApp, root: &Path, cookies: &str) -> Stack {
        let cfg = || ServeConfig {
            root: root.to_path_buf(),
            on_request: Some(Arc::new(|_| Box::pin(async { Some(ready()) }))),
            ..ServeConfig::default()
        };
        let router = |c: ServeConfig| serve::router(c).unwrap();
        let defense = Defense::new(&defense::Config::default(), root, None);
        defense.set_trust(trust());
        let gate = || {
            let g = Gate::new([7; 32], true, trust());
            levers(&g);
            g
        };
        let attack = gate();
        attack.set_challenge(true);
        let until = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + engine_core::control::PASS_SECONDS;
        let pass = format!(
            "{cookies}; {}={}",
            attack.pass_cookie(),
            attack.pass_for(VISITOR.parse().unwrap(), until)
        );
        let plain = Router::new().route("/x/", any(|| async { ready() }));
        Stack {
            bare: Router::new().fallback(|| async { ready() }),
            base: router(cfg()),
            user_content: router(ServeConfig {
                user_content: UserContent::new(FILES, Router::new()).map(Arc::new),
                ..cfg()
            }),
            door: router(ServeConfig {
                door: Door::new(&format!("http://{PUBLIC}"), ADMIN, [7; 32], true, true),
                ..cfg()
            }),
            client: router(ServeConfig {
                defense: Some(defense),
                ..cfg()
            }),
            gate: router(ServeConfig {
                gate: Some(gate()),
                ..cfg()
            }),
            gate_attack: router(ServeConfig {
                gate: Some(attack),
                ..cfg()
            }),
            language: language_layer(plain.clone(), app.renderer().i18n().clone()),
            compartment: compartments::guard(plain.clone(), app.compartments(), Compartment::App),
            plain,
            pass: headers(&pass),
        }
    }
}

/// Organisations and members on a database of their own, reached as the
/// request role: there the row policies filter (the test server's owner
/// is never filtered).
struct Organisations {
    db: TestDb,
    auth: Auth,
    member: User,
}

impl Organisations {
    async fn new() -> Option<Organisations> {
        let mut db = TestDb::create("layer_orgs").await?;
        engine_db::migrate::apply(&db.db, &engine_auth::migrations())
            .await
            .unwrap();
        engine_db::sql::raw(
            &db.db,
            &format!(
                "INSERT INTO engine_users (email, name, password_hash, created_at, updated_at)
                     SELECT 'm' || g || '@example.org', '', '', now(), now()
                     FROM generate_series(1, 1000) g;
                 INSERT INTO engine_organisations (name, created_at, updated_at)
                     SELECT 'Org ' || g, now(), now() FROM generate_series(1, {ORGANISATIONS}) g;
                 INSERT INTO engine_org_members (org_id, user_id, role, joined_at)
                     SELECT o.id, u.id, 'member', now()
                     FROM engine_organisations o JOIN engine_users u
                       ON u.id % 10 = o.id % 10 OR u.id = 1;
                 ANALYZE;"
            ),
        )
        .await
        .unwrap();
        let role = db.request_role().await.unwrap();
        let auth = Auth::new(
            role,
            AuthConfig::default(),
            "Layers",
            "http://localhost",
            Arc::new(engine_auth::notify::MemoryNotifier::default()),
        );
        let member = auth.user(1).await.unwrap().unwrap();
        Some(Organisations { db, auth, member })
    }
}

struct Bench {
    app: TestApp,
    stack: Stack,
    orgs: Organisations,
    headers: HeaderMap,
    session: Session,
    ctx: Value,
    html: String,
    form: String,
    form_path: String,
    org: i64,
}

async fn render(app: &TestApp, ctx: &Value) -> (Duration, String) {
    let (r, db, ctx) = (app.renderer(), app.db().clone(), ctx.clone());
    let t = Instant::now();
    let (html, _) = tokio::task::spawn_blocking(dev::carry(move || {
        db.pinned(|| {
            let route = r.resolve_path("/me/").unwrap().expect("the account page");
            fragments::track(|| r.render_with(&route, &ctx))
        })
    }))
    .await
    .unwrap();
    (t.elapsed(), html.unwrap().0)
}

/// A site's own handler for members of an organisation: every check the
/// engine offers one.
async fn member_form(
    State(cx): State<Context>,
    axum::extract::Path(org): axum::extract::Path<i64>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = cx.session(&headers).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !engine_auth::web::csrf_ok(&s, &headers, &form) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok((tx, role)) = cx.auth().in_organisation(org, &s.user).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if tx.commit().await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    role.into_response()
}

impl Bench {
    /// One round: the price of every layer and of the whole requests.
    async fn round(&self, requests: &[Whole]) -> Round {
        let (s, h) = (&self.stack, &self.headers);
        let mut p = vec![
            (
                "user-content-origin",
                layer(&s.user_content, &s.base, "/x/", h).await,
            ),
            ("admin-door", layer(&s.door, &s.base, "/x/", h).await),
            ("rate-limit", layer(&s.gate, &s.base, "/x/", h).await),
            (
                "attack-check",
                layer(&s.gate_attack, &s.gate, "/x/", &s.pass).await,
            ),
            ("client-address", layer(&s.client, &s.base, "/x/", h).await),
            ("cache-safety", layer(&s.base, &s.bare, "/x/", h).await),
            ("language", layer(&s.language, &s.plain, "/x/", h).await),
            (
                "compartment",
                layer(&s.compartment, &s.plain, "/x/", h).await,
            ),
        ];

        let form = FormData(vec![
            ("name".into(), "Someone".into()),
            ("_csrf".into(), self.session.csrf.clone()),
        ]);
        let mut origin = h.clone();
        origin.extend(same_origin());
        let mut csrf = Vec::new();
        for _ in 0..BATCHES {
            let t = Instant::now();
            for _ in 0..BATCH {
                assert!(engine_auth::web::csrf_ok(
                    std::hint::black_box(&self.session),
                    std::hint::black_box(&origin),
                    std::hint::black_box(&form),
                ));
            }
            csrf.push(us(t.elapsed()) / BATCH as f64);
        }
        p.push(("csrf", median(&mut csrf)));

        let pages = || -> Vec<String> { vec![self.html.clone(); BATCH] };
        p.push((
            "response-headers",
            difference(
                || async {
                    let all: Vec<Rendered> = pages()
                        .into_iter()
                        .map(|html| Rendered {
                            html,
                            stats: Default::default(),
                            set_cookie: None,
                            personal: true,
                            etag: None,
                            keys: None,
                            clear_flash: None,
                        })
                        .collect();
                    let t = Instant::now();
                    for x in all {
                        std::hint::black_box(page_response(StatusCode::OK, x, true));
                    }
                    t.elapsed()
                },
                || async {
                    let all = pages();
                    let t = Instant::now();
                    for html in all {
                        std::hint::black_box((StatusCode::OK, html).into_response());
                    }
                    t.elapsed()
                },
            )
            .await,
        ));

        let mut posted = origin.clone();
        posted.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let mut calls = Vec::with_capacity(CALLS);
        for i in 0..CALLS {
            calls.push(self.calls(i, &posted).await);
        }
        for name in ["session", "access-check", "organisation-scope", "render"] {
            p.push((name, median_of(&calls, |c| c[name])));
        }
        let wholes = requests
            .iter()
            .map(|r| {
                // The layers that ask the database are taken off call by
                // call, the others by their price.
                let name = r.name.as_str();
                let fixed: f64 = p
                    .iter()
                    .filter(|(n, _)| !calls[0].contains_key(n) && r.layers.iter().any(|l| l == n))
                    .map(|(_, v)| v)
                    .sum();
                let gap = median_of(&calls, |c| {
                    let asked = r.layers.iter().filter_map(|l| match l.as_str() {
                        "organisation-scope" => c.get("own-scope"),
                        l => c.get(l),
                    });
                    c[name] - asked.sum::<f64>()
                });
                (median_of(&calls, |c| c[name]), gap - fixed)
            })
            .collect();
        Round { layers: p, wholes }
    }

    /// What asks the database, one call of each next to the others: the
    /// database's speed drifts by more than some layers cost, so a whole
    /// request is compared with the layers timed beside it.
    async fn calls(&self, i: usize, posted: &HeaderMap) -> Calls {
        let auth = self.app.context().auth();
        let mut c = Calls::new();

        // Reading the session asks for the account's access too: what is
        // left is the session and the account.
        let t = Instant::now();
        let got = auth.signed_in(&self.headers).await;
        let all = us(t.elapsed());
        assert!(got.is_some());
        let t = Instant::now();
        let a = auth.access(&self.session.user).await.unwrap();
        std::hint::black_box(a.can_use_admin());
        let access = us(t.elapsed());
        c.insert("session", all - access);
        c.insert("access-check", access);

        // As the request role, where the row policies filter: the price.
        let org = 1 + i as i64 % ORGANISATIONS;
        let (took, role) = scope(&self.orgs.auth, org, &self.orgs.member).await;
        assert_eq!(role, "member");
        c.insert("organisation-scope", took);
        // On the test server's own database, whose owner is not filtered:
        // what the form below spends on it.
        let (took, _) = scope(auth, self.org, &self.session.user).await;
        c.insert("own-scope", took);

        c.insert("render", us(render(&self.app, &self.ctx).await.0));
        let page = request("GET", "/me/", &self.headers, String::new());
        c.insert("page", self.whole(page).await);
        let form = request("POST", &self.form_path, posted, self.form.clone());
        c.insert("form", self.whole(form).await);
        c
    }

    async fn whole(&self, q: Request) -> f64 {
        let r = self.app.router();
        let t = Instant::now();
        let resp = r.oneshot(q).await.unwrap();
        let took = us(t.elapsed());
        assert_eq!(resp.status(), StatusCode::OK);
        took
    }
}

/// Microseconds by name, of one call each.
type Calls = BTreeMap<&'static str, f64>;

fn median_of(calls: &[Calls], f: impl Fn(&Calls) -> f64) -> f64 {
    median(&mut calls.iter().map(f).collect::<Vec<_>>())
}

struct Round {
    layers: Vec<(&'static str, f64)>,
    /// Each whole request, and what its layers leave of it.
    wholes: Vec<(f64, f64)>,
}

async fn scope(auth: &Auth, org: i64, user: &User) -> (f64, String) {
    let t = Instant::now();
    let (tx, role) = auth.in_organisation(org, user).await.unwrap();
    tx.commit().await.unwrap();
    (us(t.elapsed()), role)
}

fn same_origin() -> [(header::HeaderName, HeaderValue); 2] {
    [
        (
            header::ORIGIN,
            HeaderValue::from_str(&format!("http://{PUBLIC}")).unwrap(),
        ),
        (
            header::HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static("same-origin"),
        ),
    ]
}

/// small-app with every layer of the request path on.
fn site(dir: &Path) -> PathBuf {
    let site = dir.join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    let toml = site.join("site.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    for (from, to) in [
        (
            "\n[auth]\n",
            format!("\n[auth]\nadmin_url = \"{ADMIN}\"\ndoor = true\n"),
        ),
        (
            "\n[media]\n",
            format!("\n[media]\nuser_content_url = \"{FILES}\"\n"),
        ),
    ] {
        assert!(std::fs::read_to_string(&toml).unwrap().contains(from));
        let now = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, now.replacen(from, &to, 1)).unwrap();
    }
    assert!(!text.contains("[control]") && !text.contains("[auth.organisations]"));
    let now = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(
        &toml,
        format!("{now}\n[auth.organisations]\n\n[control]\ntrusted_proxies = [\"127.0.0.1\"]\n"),
    )
    .unwrap();
    site
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if ["public", ".engine", "data"].iter().any(|s| name == *s) {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

async fn bench(dir: &Path) -> Option<Bench> {
    App::new()
        .route("/layers/{org}/", post(member_form))
        .install()
        .unwrap();
    let orgs = Organisations::new().await?;
    let app = TestApp::new(site(dir)).start().await?;
    levers(app.control().expect("the control room").gate());
    let client = app.client();
    let user = client.login_as(&[]).await;
    let auth = app.context().auth().clone();
    let name = auth.config().session_cookie();
    let token = client.cookie(name).expect("signed in");
    let cookies = format!("{name}={token}");
    let h = headers(&cookies);
    let session = auth.signed_in(&h).await.expect("a session");
    let org = auth.create_organisation(&user, "Forge").await.unwrap();
    engine_db::sql::raw(
        app.db(),
        &format!(
            "INSERT INTO engine_form_submissions (form, data, user_id)
                 SELECT 'support', jsonb_build_object('topic',
                     (ARRAY['Billing', 'Bug', 'Question'])[1 + g % 3],
                     'priority', 'Normal', 'message', 'Request ' || g), {}
                 FROM generate_series(1, 10) g;
             ANALYZE;",
            user.id
        ),
    )
    .await
    .unwrap();
    let ctx = RequestMode::context(
        Some(&session),
        &session.csrf,
        "/me/",
        None,
        Value::UNDEFINED,
    );
    let html = render(&app, &ctx).await.1;
    assert!(html.contains("Signed in as") && html.contains("Request 10"));
    // The page the router sends is the page `render` is timed with.
    let sent = app
        .router()
        .oneshot(request("GET", "/me/", &h, String::new()))
        .await
        .unwrap();
    assert_eq!(sent.headers()[header::CACHE_CONTROL], serve::PRIVATE);
    let sent = axum::body::to_bytes(sent.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(sent == html.as_bytes(), "another page than the one timed");
    Some(Bench {
        stack: Stack::new(&app, dir, &cookies),
        form: format!("name=Someone&_csrf={}", session.csrf),
        form_path: format!("/layers/{}/", org.id),
        org: org.id,
        app,
        orgs,
        headers: h,
        session,
        ctx,
        html,
    })
}

/// A number from the environment; unset or empty is `default` (an unset
/// repository variable is empty in CI).
fn setting(name: &str, default: f64) -> f64 {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse()
            .ok()
            .filter(|x: &f64| x.is_finite() && *x > 0.0)
            .unwrap_or_else(|| panic!("{name}: not a number above zero: {v}")),
        _ => default,
    }
}

/// The limit of a line: its own variable, else the ledger's times the
/// scale.
fn limit(name: &str, ledger: f64, scale: f64) -> f64 {
    let var = name.to_ascii_uppercase().replace('-', "_");
    setting(&format!("HAMMERWRIGHT_LAYERS_LIMIT_{var}"), ledger * scale)
}

#[derive(Default)]
struct Table {
    over: Vec<String>,
}

impl Table {
    fn line(&mut self, name: &str, runs: &mut [f64], ledger: f64, limit: f64) {
        let m = median(runs);
        let ok = m <= limit;
        println!(
            "  {name:<20} {:>9.2} {m:>9.2} {:>9.2} {ledger:>9.2} {limit:>9.2}   {}",
            runs[0],
            runs[runs.len() - 1],
            if ok { "ok" } else { "ABOVE THE LIMIT" }
        );
        if !ok {
            self.over.push(name.to_string());
        }
    }
}

#[test]
#[ignore = "timing: run by scripts/check-layers.sh"]
fn every_layer_stays_within_its_limit() {
    let ledger = ledger();
    check_ledger(&ledger);
    if cfg!(debug_assertions) {
        panic!("the limits are for a release build: scripts/check-layers.sh");
    }
    // SAFETY: before any other thread of this test starts.
    unsafe { std::env::set_var("ENGINE_SECRET_KEY", "layer budget key, not a secret, 0123") };
    let rounds = setting("HAMMERWRIGHT_LAYERS_RUNS", 5.0) as usize;
    let scale = setting("HAMMERWRIGHT_LAYERS_SCALE", 1.0);
    // As `engine serve` on one CPU.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let Ledger { layer, request, .. } = ledger;
    // In a task: on a worker's thread, like a request.
    let (done, request) = rt.block_on(async move {
        tokio::spawn(async move {
            let b = bench(&root)
                .await
                .expect("ENGINE_TEST_DATABASE_URL: the prices need PostgreSQL");
            // Warm: statements prepared, templates loaded, caches filled.
            b.round(&request).await;
            let mut all = Vec::new();
            for _ in 0..rounds {
                all.push(b.round(&request).await);
            }
            let Bench { app, orgs, .. } = b;
            orgs.auth.db().close().await;
            orgs.db.cleanup().await;
            drop(app);
            (all, request)
        })
        .await
        .unwrap()
    });

    for r in &done {
        same_names(
            "measured layer",
            layer.iter().map(|x| x.name.as_str()),
            r.layers.iter().map(|(n, _)| *n),
        );
    }
    let mut t = Table::default();
    println!(
        "Microseconds, {rounds} runs (release build, warm, PostgreSQL), limits x{scale}:\n  {:<20} \
         {:>9} {:>9} {:>9} {:>9} {:>9}",
        "layer", "lowest", "median", "highest", "ledger", "limit"
    );
    for x in &layer {
        let mut runs: Vec<f64> = done
            .iter()
            .flat_map(|r| {
                r.layers
                    .iter()
                    .filter(|(n, _)| *n == x.name)
                    .map(|(_, v)| *v)
            })
            .collect();
        let limit = limit(&x.name, x.limit_us, scale);
        t.line(&x.name, &mut runs, x.median_us, limit);
    }
    println!("Whole signed-in requests, and what the layers above leave unexplained:");
    for (i, x) in request.iter().enumerate() {
        let mut whole: Vec<f64> = done.iter().map(|r| r.wholes[i].0).collect();
        let mut gap: Vec<f64> = done.iter().map(|r| r.wholes[i].1).collect();
        let name = format!("{}-request", x.name);
        t.line(
            &name,
            &mut whole,
            x.median_us,
            limit(&name, x.limit_us, scale),
        );
        let name = format!("{}-gap", x.name);
        t.line(
            &name,
            &mut gap,
            x.gap_median_us,
            limit(&name, x.gap_limit_us, scale),
        );
        println!(
            "  {:<20} {:.1} % explained by {} layers",
            "",
            100.0 * (1.0 - median(&mut gap) / median(&mut whole)),
            x.layers.len()
        );
    }
    assert!(t.over.is_empty(), "above the limit: {}", t.over.join(", "));
}
