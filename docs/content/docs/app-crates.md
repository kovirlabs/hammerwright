+++
title = "App crates"
description = "A site as its own Rust crate: HTTP handlers, named SQL queries for templates, jobs, lifecycle hooks, migrations and commands registered on the engine, in one binary."
weight = 21
+++

Most sites need no Rust: templates, content types, forms and the admin
cover them, and the stock `engine` binary runs them. When a site needs code
of its own (an endpoint, a query no template function makes, background
work, a reaction to a publish), it becomes a Rust crate: its `main.rs`
registers that code on an `App` and runs it. The result is the site's own
binary: the whole `engine` command line (`new`, `dev`, `build`, `serve`,
`doctor`, `migrate`...) plus the site's additions. Compile-time crates are
the plugin model; there are no runtime plugins.

The stock `engine` binary is the empty app:

```rust
fn main() -> std::process::ExitCode {
    engine_cli::App::new().run()
}
```

The example in the repository, `examples/custom-app`, registers one of each
kind and is tested on PostgreSQL with the [test client](/docs/testing/) and
end to end through its binary. `engine generate app` turns a
site into such a crate, and `engine generate handler` and `generate job`
add code to it with tests ([generators](/docs/generators/)); `routes`
lists the handlers next to the site's pages.

## The crate

The site folder is the crate's folder: `site.toml`, `templates/`, `types/`
and `migrations/` sit next to `Cargo.toml` and `src/`.

```toml
[package]
name = "my-site"
edition = "2024"

[dependencies]
# The engine with the features the site uses: a preset or single features.
engine-cli = { version = "0.7", features = ["app"] }
# Only for the extractors you use (same version as the engine's).
axum = { version = "0.8", default-features = false, features = ["json"] }
serde = { version = "1", features = ["derive"] }
```

`engine_cli` re-exports what its API is made of, at the engine's versions:
`axum`, `clap`, `minijinja`, `serde_json`, `tokio`, `anyhow`,
`engine_core`, and with their features `engine_db`, `engine_jobs`,
`engine_mail`, `engine_auth`, `engine_forms` and `engine_publish`.

Build it as usual (`cargo build --release`), and use the binary wherever
the docs say `engine`: `my-site migrate`, `my-site build`, `my-site serve`.
For development, `cargo run -- serve` from the site folder.

## What a site registers

```rust
use axum::routing::post;
use engine_cli::App;

fn main() -> std::process::ExitCode {
    App::new()
        .migration("0001_signups", include_str!("migrations/0001_signups.sql"))
        .route("/signups/", post(add_signup))
        .query(
            "recent_signups",
            "SELECT id, email FROM app_signups ORDER BY id DESC LIMIT $1",
            &["c:signups"],
        )
        .job("signup.welcome", welcome)
        .on_publish(log_publish)
        .command(clap::Command::new("signups"), list_signups)
        .run()
}
```

Everything is registered before the command line is parsed and resolved
once, at startup. A registration the engine refuses (a path under one of
the engine's routes, a reserved job kind, a duplicate name, an invalid tag)
stops the binary with a message before anything runs.

| Method | Needs the feature | What it adds |
| --- | --- | --- |
| `route(path, handler)` | a database feature | an HTTP handler |
| `query(name, sql, tags)` | a database feature | `query(name, ...)` in templates |
| `migration(name, sql)` | a database feature | a migration embedded in the binary |
| `data_migration(name, f)` | a database feature | a data migration in Rust ([Model lifecycle](/docs/model-lifecycle/)) |
| `model(Model)` | a database feature | a table saved through the lifecycle |
| `validate(type, f)` | a database feature | a validator of a content type or model |
| `before(type, actions, f)` | a database feature | a hook before saves, in their transaction |
| `after(type, actions, f)` | a database feature | a hook after saves were committed |
| `after_job(type, actions, kind)` | `jobs` | a job queued in each save's transaction |
| `job(kind, handler)` | `jobs` | a handler on the job queue |
| `on_publish(hook)` | `publish` | a hook after each publish batch |
| `on_form_submitted(hook)` | `forms` | a hook after an accepted form post |
| `live_public(patterns)` | `realtime` | tags anyone may follow live ([Real-time](/docs/realtime/)) |
| `command(clap::Command, run)` | none | a command of the binary |

"A database feature" is any of `content`, `auth`, `forms`, `jobs`,
`media` or `realtime` (the `cms` and `app` presets have them).

### HTTP handlers

`route` takes an [axum](https://docs.rs/axum/0.8) path (`/notes/{id}/`)
and method router (`get(f)`, `post(f).delete(g)`). Handlers use any axum
extractor; `State<Context>` gives them the engine:

| `Context` | |
| --- | --- |
| `db()` | the site's database pool (`engine_db::query(...)`), with the engine's outage handling |
| `session(&headers)` | the signed-in visitor (`auth`) |
| `auth()` | accounts, roles and sessions (`auth`) |
| `render(template, ctx)` | a site template with the site's layout, components and template functions; returns the HTML and the cache tags it recorded |
| `query(name, args)` | a named query's rows as JSON |
| `evict(&tags)` | drop cached fragments and request-page ETags carrying these tags |
| `enqueue(kind, payload)`, `jobs()` | the job queue (`jobs`) |
| `mailer()` | email through the queue, when configured (`mail`) |
| `public_url()`, `site()` | the site's address and folder |

```rust
use axum::{Json, extract::State, http::StatusCode};
use engine_cli::app::{Context, HandlerResult};

async fn add_signup(
    State(cx): State<Context>,
    Json(body): Json<NewSignup>,
) -> HandlerResult<StatusCode> {
    let id: i64 = engine_cli::engine_db::query(
        "INSERT INTO app_signups (email) VALUES ($1) RETURNING id",
    )
    .bind(body.email.as_str())
    .scalar(cx.db())
    .await?;
    cx.enqueue("signup.welcome", serde_json::json!({ "id": id })).await?;
    Ok(StatusCode::CREATED)
}
```

`HandlerResult<T>` lets a handler use `?`: an error is logged with its
cause and answered with a bare `500` (no detail reaches the visitor), or
with `503` and `Retry-After` when the database was unavailable.

`engine serve` mounts the handlers next to the engine's own routes, on the
same router, tried before published files. The paths of the engine's
routes are refused: `/_engine/`, `/admin`, `/account`, `/api/v1/`,
`/media/`. Responses that set no `Cache-Control` get `private, no-store,
no-transform`, like every engine response. A handler that changes data on a `POST` and
trusts the session cookie must check the request's origin
(`engine_core::serve::same_origin`) or a CSRF token, as the engine's forms
do. Behind the front door ([deployment](/docs/deployment/)), a handler's
path is answered by the engine whenever no published file has that path.

Handlers need the site's database: `serve` refuses to start a site that
registers handlers or queries without one. `engine dev` (`cargo run --
dev`) serves them too, with the [dev server's tools](/docs/dev-server/):
a handler's error shows its chain and the request's queries.

### Named queries in templates

`query(name, sql, tags)` registers one `SELECT` (or `WITH ... SELECT`)
under a name. Templates call it with its arguments, bound as `$1`, `$2`...,
and get its rows as maps:

```jinja
{% for s in query("recent_signups", 5) %}
<li>{{ s.email }}</li>
{% endfor %}
```

- Arguments bind with their template type: integers as `bigint`, other
  numbers as `double precision`, strings as `text`, booleans, `none` as a
  text `NULL`, lists and maps as `jsonb`. Cast in the SQL where a column
  needs another type (`$1::int`).
- The rows come back as JSON from PostgreSQL itself (one `to_jsonb` per
  row, one round trip), so any column type works and the query's order is
  kept.
- Every query is prepared against the database when the site starts
  (`build`, `serve`): a misspelt column fails the start, naming the query,
  instead of a page.
- In a whole-site build, a query with the same arguments runs once and is
  reused by every page.
- Handlers run the same queries with `Context::query`.

**Cache tags.** `tags` are the [cache tags](/docs/publishing/) a page that
uses the query depends on, recorded on every call. A published page using
it is re-rendered when one of them changes, and cached fragments carrying
them are dropped. For the site's own tables, the engine's change log does
the work: give the table the change-log trigger, with the name its tags
use,

```sql
CREATE TRIGGER app_signups_changes
    AFTER INSERT OR UPDATE OR DELETE ON app_signups
    FOR EACH ROW EXECUTE FUNCTION engine_record_change('signups');
```

and every change of a row publishes the pages that recorded `c:signups` or
`i:signups:<id>`, whoever wrote it (a handler, a job, `psql`). The
function comes with the `content` feature. For changes outside the change
log, a handler calls `Context::evict` for fragments.

### Jobs

`job(kind, handler)` adds a handler to the engine's PostgreSQL job queue
(`SKIP LOCKED`, retries with backoff, dead jobs kept for the admin, see
[jobs and mail](/docs/jobs-and-mail/)). It runs in `serve`'s workers and
in `jobs work`. Kinds are `[a-z][a-z0-9_.-]*`; `engine.`, `mail.` and
`payments.` belong to the engine.

```rust
use engine_cli::app::JobContext;

async fn welcome(cx: JobContext) -> anyhow::Result<()> {
    let id = cx.job.payload["id"].as_i64().unwrap_or_default();
    // cx.db, cx.jobs, cx.mailer (with `mail`); cx.job.attempt...
    Ok(())
}
```

An `Err` fails the attempt; its message is stored on the job.

### Hooks

Hooks are called from places that exist anyway, so a site without hooks
pays nothing:

- **`on_publish(|cx, report| ...)`** (`publish`): after each publish
  batch that did something, in `serve`. The batch follows the change log:
  content saved in the admin, the API or the command line, and rows of
  tables with the change-log trigger. The report has the changed tags, the
  pages re-rendered (`rendered`) and removed (`deleted`), and the reason.
  Hooks run one batch at a time, in order, beside the publisher (a slow
  hook delays no page); an error is logged.
- **`on_form_submitted(|cx, submission| ...)`** (`forms`): after a form
  post was accepted and stored, and after the engine queued its receipt and
  notification mail; also for a post that waited in the
  [spool](/docs/forms/) while the database was unavailable, when it is
  written. An error is logged and does not change the visitor's answer.
  Delivery is at least once: put slow or retryable work in a job.

Hooks on saves of content items and app models (`validate`, `before`,
`after`, `after_job`), app models and data migrations are described in
[Model lifecycle](/docs/model-lifecycle/).

### Live updates

With `realtime`, `cx.notify(&["c:board"], Some(json!({...})))` sends an
event to every live region and stream following those tags, in every
engine process (`JobContext::notify` from a job); `cx.evict(tags)` tells
them too. `App::live_public(&["c:board", "i:game:*"])` lets anyone follow
those tags on the engine's endpoint; private tags go through a handler that
checks the visitor and returns `cx.live(&tags, &headers, query)`. See
[Real-time](/docs/realtime/).

### Migrations

`migration("0001_create_signups", include_str!(...))` embeds a migration in
the binary, recorded as `app/0001_create_signups`. `migrate` applies the
engine's migrations, then the app's, then the site folder's
(`migrations/postgres/`, written by `types sync` or by hand), in one
history with checksums, as before. Numbers are unique within the app's
migrations, SQL and Rust ones (`data_migration`) alike, and they run in
number order. A `-- migrate:down` part makes one undoable by `migrate
rollback` ([Model lifecycle](/docs/model-lifecycle/#rollback)).

### Factories

`App::factory(name, f)` says how a test makes a valid row of the site's
own table: `f` gets the test's overrides (`cx.get`, `cx.string`,
`cx.int`), a sequence number (`cx.seq()`, 1, 2, 3... per test app) and the
database, and returns the row as JSON. Content types need none (the test
client builds their items from the type files). See
[testing](/docs/testing/#factories).

```rust
.factory("signup", |cx| async move {
    let email = cx.string("email", |n| format!("signup{n}@example.org"));
    let row: serde_json::Value = engine_db::query(
        "INSERT INTO app_signups (email) VALUES ($1) RETURNING to_jsonb(app_signups)",
    )
    .bind(email)
    .scalar(cx.db())
    .await?;
    Ok(row)
})
```

### Commands

`command(clap::Command, run)` adds a command to the binary. It gets a
`--site` argument (default `.`) unless it defines one, and the engine's
command names are refused.

```rust
use engine_cli::app::TaskContext;

fn list_signups(cx: &TaskContext) -> anyhow::Result<()> {
    let c = cx.connect()?; // the site's database, migrations checked
    let n: i64 = c.rt.block_on(
        engine_cli::engine_db::query("SELECT count(*) FROM app_signups").scalar(&c.db),
    )?;
    println!("{n} signup(s)");
    Ok(())
}
```

## A static musl binary's allocator

The engine's release binaries are static musl builds that use mimalloc,
which `engine-cli`'s own `main` sets (DECISIONS.md, "Allocator of the musl
release binaries"). The library crates never set a global allocator, so
your crate's binary does not inherit it: built for a musl target, it gets
musl's own allocator unless you register one. musl's is slow under many
threads and keeps more memory after a burst of requests. glibc builds
need nothing: they keep glibc's, which the engine already tunes.

To use mimalloc too, add it to your binary's crate for musl targets only:

```toml
[target.'cfg(target_env = "musl")'.dependencies]
mimalloc = { version = "0.1", default-features = false }
libmimalloc-sys = { version = "0.1", default-features = false, features = ["extended"] }
```

and set it as the global allocator, telling the engine about it before
anything else in `main`, so its idle trim hands freed memory back and
`engine doctor` names it:

```rust
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    #[cfg(target_env = "musl")]
    engine_core::memory::set_allocator(engine_core::memory::Allocator {
        name: "mimalloc",
        // Hand this thread's free memory back to the system.
        // SAFETY: mimalloc synchronises its shared state.
        collect: || unsafe { libmimalloc_sys::mi_collect(true) },
    });
    engine_cli::App::new()
        // .handler(...), .job(...) and the rest, as above
        .run()
}
```

`engine-cli`'s `src/allocator.rs` also sets a few of mimalloc's defaults
for a small idle server (no transparent huge pages, freed pages returned
after 10 ms); copy them if your binary should keep to the same idle
memory. `MIMALLOC_*` environment variables still override them.

## Speed

Nothing registered is looked up per request beyond what axum's router does
for the engine's own routes: handlers are mounted on the same router at
startup, queries are prepared once and called directly by the template
function, job handlers join the engine's in one table, and hooks are called
only where the engine already has the event (a site without hooks spawns no
task and makes no call). A site that registers nothing is the stock engine.

## The dev loop

The site's templates, content and static files reload while `cargo run --
dev` runs, as for any site. Rust code is compiled into the binary, so a
change to it needs the binary built and started again: `engine dev` says so
when `src/` changes, and `cargo watch -x 'run -- dev'` (from
`cargo install cargo-watch`) does it on every save. A build takes the
seconds of an incremental `cargo build` of the crate; the engine itself is
not rebuilt.

## Testing an app crate

The [test client](/docs/testing/) (`engine_cli::testing`, feature
`testing` in `[dev-dependencies]`) runs the site's whole server in the
test's process on a fresh PostgreSQL database: requests go straight into
the router (no binary, no port), jobs run when the test says, mail is kept
instead of sent, and every response carries the queries its request ran.

```rust
use engine_cli::serde_json::json;
use engine_cli::testing::TestApp;

#[engine_cli::tokio::test(flavor = "multi_thread", crate = "engine_cli::tokio")]
async fn a_signup_is_welcomed() {
    let Some(app) = TestApp::new(env!("CARGO_MANIFEST_DIR"))
        .app(my_site::app())
        .start()
        .await
    else {
        return; // no ENGINE_TEST_DATABASE_URL: skipped
    };
    let r = app.client().post("/signups/").json(&json!({ "email": "ada@example.org" })).await;
    r.assert_status(201).assert_queries_at_most(3);
    let ran = app.run_jobs().await;
    assert!(ran.failed.is_empty(), "{ran:?}");
}
```

`examples/custom-app/tests/test_client.rs` drives the example's handler,
job, named queries, publish hook and factory this way;
`examples/custom-app/tests/custom_app.rs` runs the crate's binary instead
(migrate, build, serve, then HTTP), which is also how
`scripts/check-app-acceptance.sh` checks a generated app end to end.
