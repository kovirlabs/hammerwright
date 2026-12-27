+++
title = "Testing"
description = "The test client drives a site's whole server in the test's process on a fresh PostgreSQL database: requests, sign-in, forms, jobs, mail, live events and query counts; factories make valid data."
weight = 26
+++

`engine_cli::testing` (the `testing` feature) is for a site crate's tests.
A `TestApp` is the server `engine serve` would run, built in the test's
process: the engine's routes, the site's handlers, request pages, forms,
accounts, the admin and the published files, on a fresh PostgreSQL
database with every migration applied and, if asked, a fixture loaded.
Requests go straight into the router: no binary is started, no port is
opened, and a test takes a fraction of a second after the first build.

```toml
[dev-dependencies]
# Tests only: the site's binary never carries it.
engine-cli = { version = "0.7", features = ["testing"] }
```

`engine generate app` writes this, and the tests the
[generators](/docs/generators/) write use the client.

## A test

```rust
use engine_cli::testing::TestApp;

#[engine_cli::tokio::test(flavor = "multi_thread", crate = "engine_cli::tokio")]
async fn notes_are_published() {
    let Some(app) = TestApp::new(env!("CARGO_MANIFEST_DIR"))
        .app(my_site::app())     // the crate's registrations
        .fixture("default")      // optional: fixtures/default/
        .start()
        .await
    else {
        return; // no ENGINE_TEST_DATABASE_URL: skipped
    };
    let note = app.factory("note").set("title", "Hello").create().await;
    app.publish().await;
    let page = app.client().get("/notes/hello/").await;
    page.assert_status(200)
        .assert_text("h1", "Hello")
        .assert_no_n_plus_one();
}
```

`ENGINE_TEST_DATABASE_URL` names a PostgreSQL server the tests may create
databases on (`scripts/test-postgres.sh` sets it for this repository);
without it `start()` returns `None` and the test is skipped. Each
`TestApp` gets its own database, dropped when the `TestApp` is dropped,
and its own copy of the site folder (built at start, into the copy's
output folder), so tests run in parallel.

In this repository, the engine's own `control` test (the control room's
site half) also needs the features `testing` and `app`; run it with
`scripts/test-postgres.sh -p engine-cli --test control`. To use a server
that is already running, set `HAMMERWRIGHT_PG_URL` for the script; `cargo
test` on its own reads only `ENGINE_TEST_DATABASE_URL`.

### Sharing a database server

Several test runs may use one PostgreSQL server at once (two checkouts,
or a build machine running jobs side by side):

- Every database and role a test makes is named
  `wrought_test_<pid>_…` after the test process, so runs never pick the
  same name. The first test of each test binary drops the leftovers of
  test processes that are no longer running (a crashed or killed run),
  and leaves those of a run that is still going. Runs sharing a server
  should run on one host, so that the process ids mean the same thing.
- `ENGINE_TEST_DB_CONCURRENCY` caps the test databases one test binary
  has at a time (default 6). Each costs about 11 connections at most
  (the test's pools and an `engine` process it starts), so a run needs
  about 70; give the server `max_connections` of about 70 per run that
  may overlap, plus room for anything else on it, or lower the cap.
  This repository's test server (`deploy/compose.postgres.yml`) has 300.
- Turn durability off on a test-only server (`fsync`, `full_page_writes`
  and `synchronous_commit` off; `scripts/test-postgres.sh` does). Each
  test drops its database at the end, and PostgreSQL writes a checkpoint
  for every dropped database; on a busy disk, runs sharing the server
  otherwise wait on each other's checkpoints until connections time out.
- Tests that need a fixed port (a redirect URI registered at a sign-in
  provider) claim it with a lock file in the temporary folder, so two
  runs never start servers on the same one.

## The client

`app.client()` is a browser with its own cookie jar:

- `get`, `post`, `put`, `patch`, `delete`, `request(method, path)`: a request; `.json(&value)`, `.form(&[(k, v)])`, `.body(bytes, type)`, `.header(k, v)`, `.no_redirects()`, then `.await`.
- redirects: followed on the site (at most 10); `303` becomes a `GET`, `307`/`308` repeat the request; `response.redirects()` lists the paths.
- `Origin`: sent on unsafe methods, as a browser does on the site's own pages (`same_origin` checks pass; send another with `.header("origin", ...)` to test a refusal).
- `response.form(selector)`, `form_with(field)`: a form of the page with every field's value (hidden ones included: the CSRF token); `.set(name, value)`, `.submit().await`.
- `login(email, password)`: signs in through `/account/login/`, its form and token; the session cookie stays in the jar.
- `login_as(&["editor"])`: a new account with those roles (`user<n>@example.org`), signed in.
- `live(&["c:note"])`: follows `/_engine/live`; `stream(path)` follows a handler's `Context::live` stream; `.expect("live").await` or `.next(timeout).await`.

Responses carry `status()`, `header(name)`, `text()`, `json()`, `html()`
and the `assert_*` helpers, which print the status and the body when they
fail: `assert_status`, `assert_header`, `assert_contains`,
`assert_not_contains`, `assert_selector`, `assert_count`, `assert_text`.
Selectors are a small subset of CSS: tags, `#id`, `.class`, attribute
tests (`[name]`, `[type=email]`, `^=`, `$=`, `*=`, `~=`), descendant and
child combinators and lists.

### Queries per request

Every response has the queries its request ran (`response.queries()`, the
query log of [`engine dev`](/docs/dev-server/): statement text and call
site, never bound values). `assert_queries_at_most(n)` and
`assert_no_repeated_queries(times)` (`assert_no_n_plus_one()` is
`engine dev`'s threshold, 5) turn "no N+1" into a test.

## Jobs, mail, publishing, live events

- `app.run_jobs().await` runs every due job on the test's task until none
  is left (jobs they queue too) and returns which succeeded and which
  failed. A failed attempt is retried later, as by `serve`'s workers.
- Mail is kept, never sent: `app.mail()` lists what the `mail.send` job
  delivered (subject, recipients, headers, text and HTML), oldest first;
  `app.clear_mail()`.
- `app.publish().await` publishes what changed now (`serve`'s publish
  listener does it within ~50 ms of a change): pages re-rendered, cached
  fragments dropped, live regions told, `on_publish` hooks called.
- `app.context()` is what handlers get (`render`, `enqueue`, `notify`...),
  `app.db()` the database.

## Factories

`app.factory(name)` makes a valid row: `.set(field, value)` for what the
test cares about, then `.create().await` (one) or `.create_many(n).await`.

- **Content types** need nothing registered: required fields (and the
  title) get a value from the type file, with a sequence number where it
  must be unique (`Title 1`, `Title 2`; a slug from it), a relation gets an
  item of its type made by its factory, and the item goes through the same
  store as the admin (validation, revisions, the change log). Items are
  published unless `.draft()`; `.slug(s)` sets the slug. The result is the
  item as JSON (`id`, `slug`, `status`, `fields`).
- **The site's own tables** get a factory with
  [`App::factory`](/docs/app-crates/#factories); a factory of a content
  type's name replaces the built-in one.

Sequences count per test app and factory, so a test's data is the same
every run.

## Not covered

Two-factor sign-in (`login` refuses an account that has it), file uploads
(forms with a file field are posted without the file), and JavaScript:
the client reads HTML; the browser checks (`scripts/check-a11y.sh`,
`scripts/check-phone.sh`, `scripts/check-realtime.sh`) cover pages in a real browser.
