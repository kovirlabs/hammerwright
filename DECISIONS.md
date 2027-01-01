# Decisions

A dated log of significant decisions: what was decided, why, and what was
rejected. Newest milestone last. Entries for v0.1 were backfilled from the code
and README at the start of v0.2.

## v0.1 "static" (2026-11-26, backfilled)

### Front matter is TOML between `+++` lines
- **Why:** TOML is already the config language (`site.toml`, type files), so
  one syntax and one parser (`toml`) cover everything; `+++` is the Zola/Hugo
  convention for TOML front matter. Unknown keys are errors so typos surface.
- **Rejected:** YAML `---` (second parser, implicit typing surprises; the
  engine rejects it with a clear message); JSON front matter.

### Build mode reads Markdown files only
- **Why:** answers the spec's open question for v0.1: `build` needs no
  database, so the static preset stays a single binary with no services.
  Database content arrives with the `content` feature.
- **Rejected:** reading the database in build mode from day one (would force a
  DB dependency into the static preset).

### Default listen address 127.0.0.1:4400
- **Why:** localhost-only is the safe default; exposing the server needs an
  explicit `--host` (and prints a warning). 4400 avoids common dev ports
  (3000, 4000, 5173, 8000, 8080).
- **Rejected:** 0.0.0.0 by default; port 3000/8080.

### Atomic output swap for `engine build`
- **Why:** render into `.<output>.staging`, then replace the output folder, so
  a failed build leaves the previous site intact. Only replaces a folder an
  earlier build created (holds `.engine-manifest.json`) or an empty one.
- **Rejected:** writing in place (half-built sites on failure); deleting
  arbitrary existing folders.

### Tag stack: TagBrush 2.0.1 and TagAction 0.2.0 bundled, TagCheck 0.1.3 external
- **Why:** the spec makes the Tag stack the default and says assets ship in the
  binary and are served from the site's origin. TagCheck is a Node.js program,
  so it runs as an external tool (`HAMMERWRIGHT_TAGCHECK`, `tagcheck` on PATH, or
  `npx @kovirlabs/tagcheck@0.1.3`) and is optional: `engine dev` skips it with
  a note when absent.
- **Rejected:** bundling Node/TagCheck; loading assets from a CDN.

### minijinja is the default template engine
- **Why:** answers the spec's open question: templates are editable without
  recompiling, which suits sites and themes edited by non-Rust developers.
- **Rejected:** askama as the default (compiled templates need a rebuild for
  every template edit); it remains a possible opt-in later.

### Crate and binary naming follows the spec's `engine-*` layout
- **Why:** `engine-core`, `engine-cli` and a binary called `engine` match the
  spec's project layout and CLI, so later crates (`engine-db`,
  `engine-content`, ...) slot in by name. The product name (Wrought) is not
  final (spec open question), and crate names stay neutral until it is.
- **Rejected:** `wrought-*` crate names before the name is confirmed.

### Cache tags recorded through a scoped thread-local collector
- **Why:** loaders and template functions call `tags::record` without
  threading a collector through every signature; renders are synchronous
  (minijinja), so a per-thread stack is sound. Tags were written to
  `.engine-manifest.json` but not yet consumed.

### Raw HTML in Markdown passes through in build mode
- **Why:** in build mode the content author is the site developer and is
  trusted (same as other static site generators). Flagged for v0.2: CMS content
  must be sanitised.

## v0.2 "publish" (2026-11-26)

### Feature crates behind marker features; the default build stays DB-free
- **Decision:** `engine-db`, `engine-content`, `engine-publish` are optional
  dependencies of `engine-cli`, switched on by its features `db-postgres`,
  `content`, `publish` (chain: publish → content → a db backend). Each also
  switches on an empty *marker* feature of `engine-core`, so core knows which
  render modes and route kinds exist without depending on the feature crates.
  The workspace's `default-members` are core + cli, so a plain `cargo build`
  / `cargo test` compiles no database code (`cargo tree -p engine-cli` shows
  no sqlx).
- **Why:** the spec's "code that's switched off isn't compiled"; core stays
  the dependency root.
- **Rejected:** core depending on the feature crates behind features (cycles
  and a fatter core); Cargo can't express "content needs *one of* the db
  features", so `engine-db` has a `compile_error!` naming the fix instead.

### `cms` preset = static + db-postgres + content + publish
- **Why:** the spec's cms preset is content, publish, admin, workflow, media;
  this is "as far as its features exist". Postgres is the backend because
  SQLite is v0.5 and publish relies on NOTIFY.

### Core hook: `Renderer` + `SiteExtension`
- **Decision:** builder logic was split into a reusable `Renderer` (renders
  any single route, resolves one URL path) and a `SiteExtension` trait that
  the content crate implements (template functions, expanding pattern routes
  like `/articles/{slug}/`, resolving one path). `RouteSource::Dynamic`
  carries the page value and its tags.
- **Why:** publish and render-on-miss need to render one page at a time and
  resolve a path without expanding every route.

### `Db` is an enum over backends, not a trait object
- **Decision:** `engine_db::Db` has one variant per compiled backend
  (`Postgres(PgPool)` now). Backend-specific SQL lives in `pg` modules
  reached by `match db`. Not `#[non_exhaustive]`, so adding `Sqlite` makes
  every match fail to compile until handled; callers never change.
- **Rejected:** `sqlx::Any` (loses compile-time checking, weak typing);
  `dyn` async traits (boxing everywhere for one or two backends).

### Own migration runner instead of `sqlx::migrate!`
- **Decision:** `engine_migrations(id, checksum)`; engine migrations are
  embedded per feature (`content/0001_base`, `publish/0001_tag_index`), then
  the site's `migrations/postgres/NNNN_name.sql`. One transaction per
  migration, advisory lock per run, checksum mismatch is an error.
- **Why:** sqlx's migrator wants one source; we combine embedded per-feature
  migrations with a site folder chosen at run time in one ordered history.
- **Site migrations live in `migrations/<backend>/`** so SQLite (v0.5) can
  get its own dialect without renaming files.

### Compile-time checked queries where the schema is fixed; dynamic where it is per site
- **Decision:** every query on engine tables (migrations, revisions, terms,
  item terms, tag index, change log, cursor) uses `sqlx::query!` with
  offline data committed in `.sqlx/` (26 queries), so `cargo build` needs no
  database. Queries on `content_<type>` tables are built at run time.
- **Why dynamic:** those tables and columns come from each site's
  `types/*.toml`; they don't exist when the engine is compiled. Safety:
  identifiers are validated (`[a-z][a-z0-9_]{0,39}`, reserved names refused)
  and quoted; every value is a bound parameter.
- **Regenerate:** `scripts/sqlx-prepare.sh` (scratch DB `hammerwright_sqlx`).
- **sqlx 0.8**, not 0.9 (just out; 0.8's API is the one the code targets).
  TLS via rustls (`tls-rustls-ring-webpki`) for managed Postgres.

### Content model: one table per type, generated migrations, snapshot diff
- **Decision:** `types/<name>.toml` with `[[fields]]` (ordered). `engine types
  sync` diffs the types against `migrations/types-snapshot.json` (committed)
  and writes one migration. Field columns are nullable (`required` is
  validated on save, so adding a required field to a table with rows works).
  Field type changes are refused (hand-written migration + `--snapshot-only`);
  drops need `--allow-drop`.
- **Rejected:** a generic JSONB `items` table (spec says the engine generates
  migrations from type files; typed columns are queryable and ordered);
  diffing against the live database (sync should work offline and be
  reviewable in a PR).
- Taxonomy is shared tables (`engine_terms`, `engine_item_terms`); terms are
  created on first use. Vocabulary names share the tag namespace with types,
  so clashes are refused. Blocks are JSONB validated against
  `types/blocks/*.toml`. Singletons (`singleton = true`) are one row (unique
  index on `(true)`) tagged `s:<type>`.

### Optimistic locking and revisions in one transaction
- **Decision:** every content row has `version`; `UPDATE ... WHERE id = $1 AND
  version = $2`, zero rows → `SaveError::Conflict { expected, current }`.
  Create/update/delete write an `engine_revisions` row (full item JSON,
  author, op) in the same transaction; a test forces the revision insert to
  fail and checks the item is unchanged. `engine_terms` also has `version`.
- **CLI default:** `engine content set` uses the version it read just before
  saving unless `--expect-version` is given (CLI is single-shot; the v0.3
  admin must carry the version from the form).

### Slugs are stable and constrained in the database too
- Slugs come from the title on create (accents folded, `-2` suffixes), never
  change on title edits, and have a CHECK constraint
  (`^[a-z0-9]+(-[a-z0-9]+)*$`, ≤ 80), so SQL edits can't put `..`, `/` or
  markup into a published path. A slug change moves the page (old file
  deleted, new one written).

### Sanitise at render time with ammonia
- **Decision:** `markdown` fields are rendered with the core Markdown renderer
  then cleaned with ammonia (allow-list; heading ids kept with a `c-` prefix
  against DOM clobbering; `rel="noopener noreferrer"`). `url` fields accept
  only http(s), mailto, `/path`, `#frag` (checked on save and again on
  render). Plain fields rely on template auto-escaping. Done when rendering,
  so rows edited directly in SQL are still safe.
- Markdown *files* still pass raw HTML (developer-authored, as in v0.1).
- **Rejected:** sanitising only on save (SQL edits bypass it); escaping all
  HTML in Markdown (editors lose links/emphasis from inline HTML).

### Only published items render
- Drafts have no pages and are invisible to `list_items`/`get_item`, including
  related items (an author must be published to appear on an article).
  `get_singleton` ignores status (settings have no draft state). Preview of
  drafts is the v0.3/workflow job.

### Template function names: `list_items`, `get_item`, `get_singleton`, `list_terms`, `render_block`
- **Why:** `items`/`item` collided with component arguments (the built-in
  breadcrumbs used `items or breadcrumbs`, and a global function is truthy);
  the chosen names match core's `get_page` / `section_pages`.

### Change log + NOTIFY as a wake-up (outbox), cursor in the database
- **Decision:** triggers on every content table (and terms, item-terms) insert
  into `engine_changes` and `pg_notify('engine_changes', id)`. The listener
  treats NOTIFY only as a wake-up and reads the log from a cursor
  (`engine_publish_state`), then prunes it. Catch-up at start, after
  reconnects, and every 60 s.
- **Why:** NOTIFY alone loses events while the listener is down; this way
  edits made with `serve` stopped, or in psql, are published later. Triggers
  (not app code) so SQL edits count.
- **Rejected:** app-emitted NOTIFY only; full rebuild on reconnect.
- After a batch the cursor advances even if some pages failed to render
  (errors reported, old files kept); otherwise a broken template would be
  retried forever. `engine rebuild` retries.

### Tag index in the database
- **Decision:** `engine_pages(path, output, sha256)` + `engine_page_tags(tag,
  path)`; written by `engine build` (with the cursor, one transaction) and on
  every publish render. Only `publish` routes are indexed: content changes
  never touch `build` routes.
- **Invalidation:** an item change → `i:<type>:<id>` + `c:<type>` (+ its new
  path if published). So pages listing the type are re-rendered even when the
  edited item isn't on them; finer collection tags are a later optimisation.

### Publish targets: trait now, disk only; S3 deferred
- **Decision:** `PublishTarget { put, delete, exists, finish_batch }`;
  `DiskTarget` writes a hidden temp file and renames it over the old one.
  `finish_batch` gets the changed URL paths (where CDN invalidation goes).
  `[publish] target = "s3"` (and bucket/prefix/endpoint/region) parse and are
  refused with "not in this release".
- **S3 deferred:** doing it properly means an S3 client (aws-sdk-s3 or
  rusty-s3 + HTTP), credentials from machine roles, Content-Type /
  Cache-Control / ETag headers, CDN invalidation APIs, and a MinIO test
  container — not cheap. Planned with media (v0.5) or deployment work.
- **No fsync per file:** the rename gives readers atomicity; an fsync per page
  made an 11-page publish take ~3 s on this disk. After a power loss
  `engine rebuild` regenerates every page from the database.

### Render on miss
- `engine serve` installs a `MissHandler` on the core static server: a GET for
  a missing file whose path resolves to a `publish` route (and a published
  item) is rendered, written and served; anything else gets the 404 page.
  Build routes never render on miss.

### Publisher is synchronous and blocks on the runtime handle
- minijinja renders synchronously and cache tags are collected per thread, so
  template functions call `Handle::block_on` for database queries; the
  publisher runs in `spawn_blocking`. One mutex serialises publish batches
  and miss renders.

### Database URL from `ENGINE_DATABASE_URL`, then `[database] url`
- Keeps credentials out of site folders; the example site has no URL in
  `site.toml`. Passwords are redacted in errors and Debug output.

### Local dev and test infrastructure
- `deploy/compose.postgres.yml`: container `hammerwright-postgres`, Postgres 17,
  127.0.0.1:55432 (5432 is taken by a system Postgres), volume
  `hammerwright-pgdata`, public dev-only credentials.
- Tests needing Postgres use `ENGINE_TEST_DATABASE_URL`; each creates and
  drops its own `wrought_test_*` database and returns early (skips) when the
  variable is unset. `scripts/test-postgres.sh` is the one command.
- `deploy/compose.publish.yml` + `Caddyfile.publish`: Caddy on the host
  network bound to 127.0.0.1:8791, `try_files` then `reverse_proxy` to
  `engine serve`. Mounts the *site* folder, because `engine build` replaces the
  output folder and a bind mount of it would go stale. The hidden-file rule
  is its own `handle` (Caddy orders `handle` before `respond`).

### Not in this milestone
- S3 target (above); SQLite (v0.5); pagination of database listings;
  `engine dev` doesn't run the publish listener (it rebuilds everything on
  file changes); templates/Markdown are read when `engine serve` starts
  (restart after editing them); one publishing process per site.

## v0.3 "admin" (2026-11-26)

### Security finding on v0.2: rendered HTML is a safe *value*, not a `| safe` filter
- **Finding:** `author.html` printed `{{ page.bio | safe }}` and put
  `page.website` in an `href`. Established by test
  (`crates/engine-publish/tests/xss.rs`, real example site, hostile values
  through the store and straight into SQL): both were already safe in v0.2
  (`markdown` fields are rendered and cleaned by ammonia at render time;
  `url` fields are scheme-checked on save and again on render). The audit
  of every `| safe` found a real hole next door: the built-in `page_list`
  component printed `p.summary | safe`, so a database item's plain-text
  `summary` passed to it was inserted raw (stored XSS).
- **Decision:** fix it at the engine level so templates cannot get it wrong
  by default. Engine-made HTML (Markdown `page.content`/`summary`, sanitised
  `markdown` fields and blocks, component and block output) reaches
  templates as minijinja *safe values*; `DynamicPage.page` became a
  `minijinja::Value` so the mark survives. Every `| safe` was removed from
  built-in, example and docs templates, and `engine build` / `serve` warn
  about any `| safe` in a site's templates (comments ignored).
- **Rejected:** keeping `| safe` and documenting it (the review shows how
  easily it lands on the wrong value); escaping in the component only (the
  same mistake would reappear elsewhere); a tainted-string type for all
  database text (large change, minijinja has no native support).

### Feature layout: `auth`, `roles`, `admin`; `cms` gains all three
- `engine-auth` (accounts, sessions, roles behind its `roles` feature) and
  `engine-admin` are optional crates of engine-cli. Features follow the
  spec's table: `auth` needs a db backend (same `compile_error!` as
  `content`), `roles` needs `auth`, `admin` needs `auth` + `content`. `auth`
  also switches on core's `request` marker. Each combination compiles
  (checked: auth, db-postgres+auth+roles, admin without roles, content,
  publish, cms); the default build has no sqlx, argon2 or htmx.
- **`cms` includes `roles`:** the spec lists roles under `app`, but a CMS
  with several editors and the required per-field rights needs them.
  Without `roles` every active account is an administrator (`Access::full`).
- **Rejected:** roles always on with auth (no way to build the simplest
  single-editor site lean).

### Accounts and sessions
- **Argon2id** with the `argon2` crate defaults (19 MiB, t=2, p=1, OWASP);
  hashing runs in `spawn_blocking`. Unknown accounts are checked against a
  dummy hash (same timing). Policy: 12+ characters, no composition rules
  (NIST 800-63B), not the email address.
- **Server-side sessions:** the cookie is a random 256-bit token; the
  database stores only its SHA-256. A copy of `engine_sessions` cannot sign
  anyone in. Absolute lifetime 12 h, idle timeout 120 min (`[auth]`).
  Sign-in always makes a new session (no fixation); password change/reset
  ends other sessions; blocking an account ends all of them.
- **Cookies:** `__Host-hammerwright_session`, `Secure; HttpOnly; SameSite=Lax;
  Path=/`. Lax, not Strict, so following a link into the admin from email
  works; CSRF tokens cover the rest. `[auth] cookie_secure = false` exists
  only for plain-http development off localhost (browsers and curl treat
  `http://localhost` as secure).
- **CSRF:** synchronizer token stored in the session row for signed-in
  forms (`_csrf`, or `X-CSRF-Token`); double-submit cookie
  (`__Host-hammerwright_csrf`, SameSite=Strict) for signed-out forms (sign-in,
  reset). Every POST is also refused when `Origin` names another host.
- **Rate limits in the database** (`engine_auth_events`): 5 failures per
  account and 30 per client address per 15 minutes; then even the right
  password is refused (429). Reset requests: 3 per account, 10 per address
  per hour, silently dropped beyond. In the database so limits survive
  restarts and hold across processes. Client address: the peer, or with
  `[auth] behind_proxy` the last `X-Forwarded-For` hop.
- **Password reset:** single-use token (SHA-256 stored), one hour, claimed
  atomically; the request page answers the same for unknown addresses.
  Delivery goes through the `AccountNotifier` trait; v0.3's `LogNotifier`
  prints the link to stderr. The `mail` feature (v0.4) implements the trait.
  Links use `[auth] public_url`, else `ENGINE_PUBLIC_URL`, else `[site]
  base_url` (never the request's Host header: reset-link poisoning).
- **TOTP:** RFC 6238 (SHA-1, 6 digits, 30 s, ±1 step) implemented with
  `hmac`/`sha1` (already in the tree via sqlx) rather than a TOTP crate;
  each step is accepted once (`totp_last_step`, claimed with a conditional
  UPDATE). Optional for everyone with admin access;
  `require_totp_for_admins` makes it compulsory for administrators. Secrets
  are stored unencrypted (as most apps do); encrypting them with a site key
  is a later hardening step. No QR code: the key and the `otpauth://` link
  are shown (a QR encoder would be a new dependency for a convenience).
- **No default credentials:** `engine user create` makes the first account
  (an administrator when `roles` is on). Without `--password-stdin` the
  account gets an unusable hash and a reset link is printed, so no password
  ever passes through shell history or logs.

### Roles in the database, rights as one JSON document per role
- `engine_roles(name, label, is_admin, grants jsonb, version)`; grants =
  per type (and `*` for every other type) view/create/edit/delete/publish
  plus per-field `write`/`read`/`none`, and site-wide `taxonomy` and
  `users`. A user's rights are the union of their roles (`Access`). A
  type's own entry replaces `*` within a role. In a union, a role that
  cannot write a type contributes at most `read` to its fields, so a
  view-only role never re-opens a field another role restricted.
- Seeded `admin` (is_admin, immutable) and `editor`. The roles migration
  gives every existing account `admin`, so switching `roles` on later does
  not lock anyone out.
- Enforcement is server-side in `forms::parse`: any submitted field the
  user may not write (or any key that is not a field) refuses the whole
  POST with 403, and only submitted fields change. Hidden fields are left
  out of forms, conflict screens and revision views. Only administrators
  grant admin roles or edit administrators' accounts (an account manager
  could otherwise take one over through its email), and the last active
  administrator cannot be removed or blocked (checked in the transaction).
- **Rejected:** roles in `site.toml` (developer-owned file; roles are run by
  the site's owners) and per-field rules in type files (same reason).

### Admin UI
- Server-rendered with minijinja, templates embedded in `engine-admin`
  (layered over `engine-auth`'s layout). Semantic HTML only, TagBrush and
  TagAction served from `/_engine/ui/` so the admin looks right even when a
  site sets `[ui] css = "none"`. Strict CSP (scripts from self, no inline
  script), `X-Frame-Options: DENY`, `Cache-Control: no-store`.
- **htmx 2.0.11, bundled in engine-admin** (`vendor/VENDOR.toml`), not
  4.0 (released 2026-08 with API changes; 2.x is maintained). `hx-boost` on
  the body, search-as-you-type on lists; `htmx-config` turns off eval,
  inline indicator styles and the history cache, and swaps 4xx bodies so
  the conflict page shows. Only admin builds ship it.
- Forms generated from type files; blocks are edited as nested fieldsets
  with add/remove/move buttons that re-render the form server-side (no JS
  needed). Read-only fields have no `name`.
- **Conflict screen (acceptance criterion):** a save with a stale `_version`
  gets 409 with who saved and when (from the revision log), a table of the
  fields where the editor's value and the current value differ (marking
  fields both changed, using the base revision), and the form again with
  the editor's values and the *current* version, so "Save my version" is an
  explicit, still version-checked overwrite. Delete, restore, term, account
  and role saves are version-checked too.
- Revisions: list, view, restore (writes a new version; only fields the
  user may write; slug and status unchanged). Revision `author` is the
  account's email.
- **Not done:** draft preview (spec `workflow`), recent-activity dashboard,
  bulk actions.

### `request` mode, to the extent v0.3 needs it
- `request` routes (and wildcard `/x/*` request routes) are rendered by
  `engine serve` per request, never written by build or publish. The spec
  rule is implemented: a signed-in visitor or a query string renders any
  route per request unless it has `always_static = true`; signed-in
  responses are `private, no-store` with `Vary: Cookie`. `requires =
  "auth"` needs `mode = "request"` (else config error: a published file is
  world-readable) and redirects signed-out visitors to sign-in.
- Anonymous requests without a query string skip resolution unless the path
  could be a request route (cheap check), so files stay fast.
- **No fragment cache** (v0.4). The hook is `request::render`: the renderer
  already returns each render's cache tags for a cache keyed on them.
- Caddy: `deploy/Caddyfile.publish` sends admin/account paths, POSTs,
  session-cookie and query-string requests to the engine.

### Engine paths are reserved
- `/_engine/`, and with the features `/account/{login,logout,reset,totp}/`
  and `/admin/`; site routes using them are config errors. `/account/`
  itself stays free for site pages (the spec's `/account/*` example), and
  matches Ingotyard's CDN rule that sends `/admin/*` and `/account/*` to the
  server.

### v0.2 gaps closed
- **Pagination of database lists:** `[routes.list] type/per_page/order/term`
  makes `/articles/`, `/articles/page/2/`...; `listing` matches Markdown
  sections' so the `pagination` component works. Pages record `c:<type>`;
  `current_paths` adds every current list page for a changed type, so a new
  page is written, and stale ones no longer resolve and are deleted.
- **`engine serve` picks up template and Markdown edits:** a watcher reloads
  the renderer (the publisher's is now swappable) and re-renders every page;
  a broken template keeps the old files and logs the error. `site.toml`,
  `types/` and `migrations/` changes are logged as needing a restart (routes,
  tables and the database schema are fixed for a running server).

### Tests
- `crates/engine-cli/tests/admin.rs` spawns the real binary (`migrate`,
  `seed`, `build`, `user create`, `serve`) against a throwaway database and
  drives it over HTTP with separate cookie jars: the two-editor conflict,
  cookies, CSRF, cross-origin POST, per-field rights with crafted POSTs,
  revisions, pagination, rate limits, password reset, TOTP, request mode.
  It reaches `engine-db`/`engine-auth` as the package's optional
  dependencies, so the default build gets no database dev-dependency.
- A static engine has no `/admin/` or `/account/` routes (tested).

## v0.4 "app" (2026-11-26)

### Flaky database tests: readiness race and an unbounded connection budget
- **Cause found:** on a fresh volume the `postgres` image runs initdb with a
  temporary server that listens only on the Unix socket, then shuts it down
  and starts the real one. The health check (`pg_isready` over the socket)
  reported healthy during that window, so `docker compose up --wait`
  returned while the server was about to restart; anything connecting then
  failed ("the database system is shutting down", seen in the logs of a
  reproduction run), and pools retrying through the restart time out
  together. The volume had been recreated several times on the failing day
  (container create events at 02:53, 03:46, 03:57). The script also ignored
  a failing cleanup `psql` (command substitution in a `for`). Second
  contributor: nothing bounded the suite's connections (24 test threads ×
  a 5-connection pool per test database, plus `engine serve` children),
  against Postgres' default `max_connections = 100` and Docker's 64 MB
  `/dev/shm`; v0.4 adds job workers (LISTEN connections) and more
  multi-process tests, which would have hit that wall.
- **Fix:** the health check runs a real query over TCP (the temporary
  server has no TCP listener); `scripts/lib.sh` additionally waits for
  three consecutive successful queries over TCP before tests start, and
  fails loudly otherwise. Test databases are capped per process
  (`MAX_CONCURRENT = 6`, a semaphore held until cleanup or drop; override
  `ENGINE_TEST_DB_CONCURRENCY`), test pools have 3 connections, spawned
  engines get `ENGINE_DATABASE_MAX_CONNECTIONS` (new, also useful in
  production). The container runs with `max_connections=300` and
  `shm_size: 256mb`. Leftover `wrought_test_<pid>_*` databases are dropped
  only when that pid is gone, so two overlapping runs no longer kill each
  other's databases (a third way to get "everything fails at once").
- **Rejected:** retries around connects (hide the race instead of removing
  it); running tests single-threaded (slow, and hides the budget problem).

### `request` mode: whole pages per request, fragments cached
- **Decision:** a `request` page is rendered on every request (the spec's
  "render on every request"); what is cached are *fragments* a template
  marks with `fragment(template, key=None, per_user=false, **args)`, kept in
  a `moka` cache with their cache tags. Pages are not cached as a whole: a
  request page carries per-visitor data (form tokens, the user), so a page
  cache would need the same scoping rules for every byte; fragments make
  the scope explicit where the developer knows it.
- **No personal data across users, by construction:** a shared fragment is
  rendered *without* `user`, `request` or any CSRF token in its context
  (even a template bug cannot print them), and one copy serves everyone; a
  `per_user=true` fragment gets `user` (minus the token) and is keyed by the
  account id. Fragments are never cached outside request renders (build,
  publish) or in draft previews (`preview` in the context), so a cached
  part never ends up in a file or shows a draft to the public.
- **Eviction:** the publisher now broadcasts every batch's changed tags,
  even when no published page was affected (it used to skip empty batches),
  and `engine serve` evicts fragments carrying any of them: the same change
  log, NOTIFY and tags that drive `publish`. A form submission evicts
  `i:submissions:<user>` (recorded by `my_submissions()`). Template reloads
  start a fresh cache; entries also expire (`[cache] fragment_ttl_seconds`,
  600) and the cache is bounded (`max_mb`, 64). Without `publish` (no change
  feed) fragments only expire.
- Responses say `X-Hammerwright-Fragments: hits=N misses=M`, which makes the
  cache observable from curl and tests. Anonymous request pages are `no-cache,
  private` (they may carry a per-visitor form token).
- **Rejected:** a full-page cache keyed on path + query (wrong for pages
  with forms or anything personal); evicting by polling the database.

### `request` is a feature of its own, switched on by `auth` and `forms`
- engine-core's `request` marker now brings `moka` and the `web` module:
  cookies, origin check, submitted forms, client address, random tokens and
  the signed-out CSRF token (double-submit cookie), moved out of
  engine-auth (which re-exports them) so `forms` works without accounts.
- The App UI components and their helpers (`table_view`, `chart_svg`) are
  compiled with `request` (the spec lists them under "request routes"); the
  Accounts and Forms components come from engine-auth and engine-forms
  through a new `SiteExtension::template_dirs` hook, so a build only
  contains the components of its features. Site templates still override
  any of them. `SiteExtension` gained default methods and an `Extensions`
  combinator; content, accounts and forms extensions are rendered together
  by every command (`build`, `dev`, `serve`, `rebuild`).

### Accounts components and registration
- Login, register, password reset, profile and account menu are components
  that post to the engine's `/account/` routes, so a site shows them in its
  own layout. They need a request route (each visitor's form token); on a
  build/publish page they degrade to links. The account menu is a
  `<details>` disclosure (no JavaScript).
- **Registration** (`/account/register/`) is off unless `[auth]
  registration = "open"`, needs the `roles` feature (without roles every
  account is an administrator, so the config is refused), gives
  `default_roles` (never `admin`), has a honeypot, is limited per address
  (`max_registrations_per_address`, 5/hour) and sends a `welcome` mail. It
  says when an address is taken (account enumeration is inherent to open
  registration; since v0.1 only with `verify_email = false`, see "Uniform
  refusals on account pages"). No email verification yet (noted for later).
- `/account/profile/` lets any signed-in user change name and password.
  Members without admin rights land on the site after sign-in, not on a 403
  in the admin.

### TOTP secrets encrypted at rest, QR codes drawn on the server
- **Decision:** ChaCha20-Poly1305 (`chacha20poly1305`), key derived with
  HMAC-SHA256 from `ENGINE_SECRET_KEY` (32+ characters) or the file named by
  `[auth] secret_key_file`; stored as `v1:` + base64(nonce ‖ ciphertext),
  with the account id as associated data (a secret copied to another row
  does not decrypt). Without a key: turning TOTP on is refused with a
  message saying what to set, `require_totp_for_admins` is a config error,
  and `engine serve` refuses to start while any account has TOTP on. Secrets
  stored by v0.3 are encrypted when the server starts with a key.
- QR codes: the `qrcode` crate renders an inline SVG of the `otpauth://` URI
  in the profile page; the secret never leaves the server.
- **Rejected:** a key in `site.toml` (ends up in the repository); keeping the
  key in the database (a dump would hold both); AES-GCM (equally fine;
  ChaCha20 needs no hardware support for constant time).

### `jobs`: Postgres queue with leases
- `engine_jobs` + `engine_job_schedules`. Claim = one `UPDATE ... WHERE id =
  (SELECT ... FOR UPDATE SKIP LOCKED LIMIT 1)`, only for kinds the worker
  has handlers for. A claimed job has a lease (`locked_until`) renewed by a
  heartbeat; an expired lease means a dead worker and the job is queued
  again (counts as an attempt). Failures back off exponentially with
  jitter until `max_attempts`, then `dead` (kept; `engine jobs retry`).
  Shutdown stops claiming, waits `shutdown_grace_seconds`, then releases
  unfinished jobs without counting the attempt. NOTIFY on insert wakes
  workers; they also poll. Schedules (`[[jobs.schedule]] every = "1h"`) are
  claimed with `SKIP LOCKED` too, so several processes enqueue once.
  `engine.cleanup` (hourly) prunes finished jobs and form events.
- Delivery is at least once (a worker cut off from the database can have its
  job re-run after the lease); documented, handlers should be idempotent.
- Workers run inside `engine serve` (`--no-workers` to turn off) or alone
  (`engine jobs work`). Tests prove two workers never run the same job (300
  jobs, two pools) and that a job whose worker's runtime is torn down
  mid-job is retried and finishes.
- **Rejected:** an external queue (Redis, RabbitMQ: a second service, against
  "Postgres or SQLite only"); a crate such as `apalis` (we need the lease
  and claim semantics spelled out and tested, and few dependencies).

### `mail`: render at enqueue time, send from a job, scrub after delivery
- `Mailer::send` renders `templates/mail/<name>.txt` (blocks `subject` and
  `body`) and an optional `.html` at once (template errors surface in the
  request that caused them) and queues `mail.send`. SMTP via `lettre`
  (rustls, connection pool built lazily inside the runtime). The subject is
  forced onto one line. After delivery the job's payload is replaced with
  `{}`, so reset links do not stay in the database.
- `ENGINE_SMTP_URL` (or `[mail] smtp_url`) and `[mail] from`; without them
  the engine says so at start, account messages go to the log, and queued
  mail waits (jobs fail and retry).
- `AccountNotifier` became asynchronous and generic: a `Message` is a
  template name plus data; `MailNotifier` (engine-mail, `auth` feature of
  the crate) queues them; `LogNotifier` logs them. Password reset, welcome
  and workflow notices all go through it.
- **Rejected:** rendering in the worker (a broken template would only show
  in the dead-job list); sending inline in the request (slow SMTP would slow
  the page; failures would be lost).

### `forms`
- Forms are TOML files (`forms/<name>.toml`, the same shape as admin-made
  forms stored as JSON in `engine_forms`, version-checked); a file wins over
  an admin form of the same name. Built-in `contact` and `newsletter` forms
  back the components when a site has none. Field types: text, email,
  textarea, number, select, radio, checkbox, date, url, tel; server-side
  validation (length, range, choices, shapes); errors come back on the
  same page with values kept and `aria-invalid`.
- **Posting:** `POST /_engine/forms/<name>/`; a refused post re-renders the
  form's page (from `_page`, through request mode, with `form_state`) with
  422/429; a good one redirects to `redirect` or `?sent=<name>`. Forms need
  request pages: `form_view()` refuses to render elsewhere because each
  visitor needs their own token (a published file cannot carry one).
- **Spam guard, no third parties:** honeypot (answered like success, nothing
  stored), time trap (an HMAC-signed stamp of when the form was shown, key
  made once and kept in `engine_keys`; too fast, forged or older than
  `max_age_hours` is refused), rate limit per form and address
  (`engine_form_events`). Every refusal is logged with its reason.
- **Multi-step:** each step posts; earlier answers travel as hidden inputs;
  the last step validates everything again (hidden inputs can be edited).
  No server-side draft storage.
- Receipts and notifications are a hook the CLI implements with `mail`, so
  `forms` does not depend on `mail` (spec: forms needs only `db`).
- Admin (features `admin` + `forms`, the `forms` right): forms list,
  submissions with paging, view, delete, CSV export (formula injection
  defused), and a form builder (fields added, removed and moved with
  server-side buttons, like blocks). File upload waits for `media` (v0.5).

### `workflow`: review state beside the item, not in its table
- An item under review is a draft plus a row in `engine_workflow`; history
  in `engine_workflow_log`. That needs no change to the generated content
  tables (whose `status` CHECK is `draft`/`published`) and no migration of
  existing sites. Editors who may edit but not publish send drafts for
  review; reviewers (publish right) preview, approve (a version-checked
  save of the status) or send back with a note; both sides are notified
  through `AccountNotifier`. `/admin/review/` lists what waits.
- **Preview** renders the draft through the site's own template for its
  type (`ContentSite::preview_page` + `Renderer::render_dynamic`), as a
  request render with `preview = true` (no fragment caching), `noindex`,
  `no-store`, and a banner.
- `cms` now includes `workflow` (the spec's cms preset lists it).

### Presets and features
- `app` = `cms` + `forms`, `jobs`, `mail` (`api` joins in v0.5). `engine new
  --preset app` copies `examples/small-app`. `scripts/check-features.sh`
  compiles every allowed combination with `-D warnings` and checks the
  default build has no sqlx; `sqlx-prepare.sh` runs it so the offline query
  data covers every combination (v0.3's data missed the queries compiled
  only without `roles`).

### Not in this milestone (for v0.5)
- File upload fields in forms (need `media`); email verification for
  registrations; TOTP for non-admin members (the site profile page has
  none); a jobs screen in the admin (`engine jobs list/retry` cover it);
  per-fragment TTLs; cron-style schedules (`every` intervals only).
- SQLite: jobs need `SKIP LOCKED` and NOTIFY, so `jobs`/`mail` stay
  Postgres-only (the spec says so); forms, accounts and workflow use plain
  SQL that SQLite can run but every query is `query!` against Postgres
  today, behind `match Db`.
- The fragment cache is per process; several `engine serve` processes each
  evict from the shared change feed, which is fine, but there is no shared
  cache.

## v0.5 "polish" (2026-11-26)

### Queries: one statement catalogue checked against both backends, instead of `query!`
- **Problem:** v0.2–v0.4 wrote every engine query as `sqlx::query!` against
  Postgres, behind `match Db`. The macro checks one database type per build,
  so SQLite would have meant a second copy of every query, a second offline
  data set and a prepare step running the whole feature matrix twice (the
  Postgres one alone took an hour).
- **Decision:** each crate declares its statements in a `sql` module with
  `engine_db::statements!`: one text that both backends accept (`$1`-style
  parameters work in SQLite too), or `{ postgres, sqlite }` where the
  dialects differ (array parameters: `= ANY($1)` vs `IN (SELECT value FROM
  json_each($1))`; `GREATEST` vs `max`), or `{ postgres }` alone for the
  Postgres-only features (jobs). Queries run through `engine_db::Query`
  with typed `Arg`s and `#[derive(sqlx::FromRow)]` rows; the backend is
  picked at run time by the `Db` or `Tx`. The **catalogue test**
  (`crates/engine-cli/tests/queries.rs`, `scripts/check-queries.sh`)
  prepares every statement (139 now; 121 exist on SQLite) against a fully
  migrated database of each backend and fails on unknown tables or columns,
  syntax and dialect slips, untyped parameters, duplicate names; a second
  test fails if a statement outside jobs has no SQLite text. Column types are
  covered by the whole suite, which runs on both backends.
- **Trade-off against the spec's "compile-time checked queries":** errors
  that `query!` caught at `cargo build` are now caught by a test that runs
  in seconds (~0.3 s on SQLite, ~2 s on Postgres after the build), and
  result-column types are checked when rows decode in tests rather than at
  compile time. In return: one SQL text per statement for two backends, no
  `DATABASE_URL` and no `.sqlx/` for building, and the hour-long prepare
  step is gone (`.sqlx/` and `scripts/sqlx-prepare.sh` removed; sqlx's
  `derive` feature replaces `macros`). The catalogue found three real
  problems on its first run (parameters Postgres could not type in
  `$2 IS NULL`; fixed with `CAST($2 AS TEXT)`, which both accept).
- **Rejected:** `query!` twice (duplicated SQL, two offline data sets, two
  prepare runs); `sqlx::Any` (no timestamps or JSON, weak typing); an ORM or
  query builder (Diesel, SeaORM, sea-query: a large dependency and a second
  language for SQL that is mostly portable already); keeping `query!` for
  Postgres plus runtime queries for SQLite (two code paths to keep in step).

### `Db` is a struct over a pool enum, with a change signal; times are bound
- `engine_db::Db` holds the pool (`Postgres` or `Sqlite`, both may be
  compiled; the URL picks), the database file for SQLite, and a
  `tokio::sync::watch` change signal. `Tx` (`BEGIN IMMEDIATE` on SQLite, so
  a transaction that reads then writes never fails with `SQLITE_BUSY` on
  the lock upgrade) and `Conn` are the other executors.
- `Timestamp` wraps `chrono::DateTime<Utc>`: `timestamptz` on Postgres,
  ISO-8601 text with exactly three fraction digits on SQLite (the same
  format the SQLite migrations' `DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ',
  'now'))` writes), so text order is time order. Statements bind the time
  (`at > $3` with `now - 15 min`) instead of calling `now()`, so one text
  works on both. Public structs keep their `String` times
  (`YYYY-MM-DDTHH:MM:SSZ`), so templates and the admin did not change.
- SQLite connections: WAL, `synchronous = NORMAL`, foreign keys on, 15 s
  busy timeout; relative paths in `sqlite://data/site.db` resolve against
  the site folder; in-memory databases are refused (the engine runs several
  processes on one site).

### SQLite parity
- Every feature the spec gives "needs `db`" runs on SQLite: content,
  publish, auth, roles, admin, workflow, forms, media, search, api. Each has
  a `migrations/sqlite/` twin of its Postgres migration: `INTEGER PRIMARY
  KEY AUTOINCREMENT` (change-log ids must never be reused: the publisher's
  cursor), `GLOB` checks for slugs and names (no regular expressions),
  `json_valid` checks, triggers per event instead of plpgsql functions, a
  `BEFORE INSERT` trigger for singletons.
- `engine types sync` writes one migration per backend from the same
  snapshot; a backend folder with no migrations gets the whole schema
  (sites made before 0.5 gain SQLite migrations on their next sync).
- **Change notification without NOTIFY:** the store signals `Db` after every
  committed write (instant for edits through this server), a `notify` watch
  on the database file and its `-wal` catches other processes (CLI, sqlite3
  shell), and a 2 s poll of `max(id)` vs the cursor covers file systems
  where watching fails. Each is only a wake-up; the change log and cursor
  stay the source of truth, as on Postgres.
- **Jobs and mail stay Postgres-only** (spec). An `app` binary on SQLite runs
  without them (account messages are logged); a site whose configuration
  asks for them (`[jobs]`, `[mail]`, or a form with `[receipt]`/`[notify]`)
  refuses to start with a message naming what asked and why.
- The whole test suite runs on both (`scripts/test-sqlite.sh`,
  `scripts/test-postgres.sh`); `TestDb` takes `ENGINE_TEST_DATABASE_URL=sqlite:`
  (a temporary file per test) and `TestDb::create_postgres` skips jobs/mail
  tests on SQLite.
- **Presets:** `cms` now compiles both backends plus `media` and `search`
  (the spec's cms preset has media); `app` adds `api` (spec). The bundled
  SQLite costs ~1.5 MB of binary.

### `media`
- **Type by content:** magic bytes decide; JPEG, PNG, GIF, WebP and PDF are
  accepted. Markup (SVG, HTML, XML, also UTF-16 and after a BOM or comment)
  is refused with a reason; so is everything else. **SVG is refused, not
  sanitised:** an SVG sanitiser is a large attack surface of its own, and
  raster formats cover the CMS case; a site that needs SVG icons ships them
  in `static/`.
- **Limits:** `max_mb` while reading the multipart body (and the route's
  body limit); `max_megapixels` checked from the header before decoding,
  plus the `image` crate's allocation limit.
- **Names are made by the engine:** `<public|private>/<id>/<slug>.<ext>`,
  slug from the uploaded name, extension from the sniffed type; the public
  route only serves names of that shape (`[a-z0-9-]+\.(jpg|png|gif|webp|pdf)`
  under a numeric id), so traversal has nothing to work with.
- **Metadata:** JPEG/PNG/WebP are decoded and re-encoded (EXIF orientation
  applied first), which drops EXIF/XMP/ICC/comments. GIF keeps its bytes
  (animation; GIF has no EXIF block); PDFs are kept and served as
  attachments. JPEG quality 82; the `image` crate writes WebP lossless only,
  so WebP variants are lossless (bigger; documented).
- **Variants** at upload time (eager), widths `[320, 640, 960, 1280, 1920]`
  below the original; GIF variants are PNG. Lanczos3.
- **Serving:** files live outside the output folder (`[media] dir`, default
  `media/`; the example uses `data/media`), so `engine build`'s atomic swap
  never touches them. `engine serve` answers `/media/` with `nosniff`, a
  `sandbox` CSP, a year of immutable caching and `attachment` for PDFs; the
  docs give the equivalent Caddy block. Private files (form attachments)
  sit in `private/` and are only downloaded through the admin by people who
  may read submissions.
- **Who:** anyone who may create or edit some content type
  (`Access::can_manage_media`), not a new grant: an editor who writes pages
  needs pictures, and existing roles keep working.
- **Content field `media`** (a library number, a select in the admin) and
  `media(id)` in templates; pages record `i:media:<id>`, and with `content`
  a trigger puts media changes in the change log, so a new description or a
  deletion rewrites the pages showing the file. `image` and `gallery`
  components are in core (the spec lists them under `core`) and take either
  `media()` objects or plain `src`/`srcset`.
- **Not done:** S3 storage for media (with the S3 publish target), image
  editing (crop/focus), AVIF output, deduplication.

### Form file uploads
- `type = "file"` fields (`accept = ["image", "pdf"]`, `max_mb`), needing
  `media`. The form posts `multipart/form-data`; files are sniffed first and
  their kind and size go through the normal validation as a marker value
  that only real uploads can create (posted text under a file field's name
  is dropped). Files are stored, privately, only when the whole submission
  is valid; a failing later file deletes the ones already stored. At most
  five files per form; not in multi-step forms (files cannot travel in
  hidden inputs).

### `search`
- **Postgres:** `engine_search` with a generated `tsvector` (title weight A,
  body B) over a `lang regconfig` column, GIN index, `websearch_to_tsquery`,
  `ts_rank`, `ts_headline`. **SQLite:** FTS5 external-content table kept in
  step by triggers, `porter unicode61 remove_diacritics 2`, BM25 with title
  weight 10; visitors' words are quoted (and the last one prefixed) so FTS5
  syntax cannot error or widen a query. Highlights come back between
  `\x01`/`\x02` (control characters are stripped from indexed text), then
  the text is escaped and the markers become `<mark>`, so stored text can
  never inject markup.
- One document per *published* item; drafts never. Fed from the publisher's
  batch reports (the same change feed, so SQL and CLI edits count);
  `engine build` and `engine search reindex` rebuild it; `engine serve`
  builds it when empty. Without `publish` the index is only rebuilt by
  those commands (documented).
- **Pagefind is an external tool, run by `engine build`** when `[search]
  pagefind = true` (like TagCheck: `HAMMERWRIGHT_PAGEFIND`, `pagefind` on PATH,
  or `npx pagefind@1.5.2`). Embedding it would put Pagefind's indexer (and
  its dependency tree) into every engine for one optional step of static
  sites; it ships as a Rust binary through npm, so "install it" is one
  command. The runner lives in the CLI's default build because static sites
  are exactly the ones that need it; it adds no dependency. Pagefind search
  needs JavaScript in the browser (stated in the component).
- **Listings components:** `content_list`, `filtered_list`, `tag_cloud`,
  `related_items` come with `content` (template dir of the content
  extension, new functions `term_counts()` and `related_items()`);
  `search_box`, `search_results` with `search`; `pagefind_search` in core.
  All but the last work without JavaScript; `filtered_list` filters by
  `?term=` on request routes and links to term pages on published ones.

### `api`
- `/api/v1/` JSON for content types. Tokens: `wr_` + 32 random bytes
  (base64url), only the SHA-256 stored, a 10-character prefix shown to tell
  them apart, scopes `read`/`write`/`read:<type>`/`write:<type>`, optional
  expiry, revocation; blocked accounts' tokens stop working. A token acts
  as its account: roles and per-field rights apply, narrowed by scopes.
- **Version checks are mandatory on writes:** `If-Match` (the `ETag`) or
  `"version"`; missing → 428, stale → 409 with `current_version`. Writing a
  field without write access → 403 `field_forbidden` naming the fields,
  nothing saved; hidden fields are left out of reads.
- **One error shape** `{"error": {status, code, message, ...}}` for every
  failure, including unknown API paths (`/api/{*rest}` route, so the site's
  404 page never answers an API client) and bad JSON/queries.
- **Rate limits** in memory per process (fixed one-minute windows): per
  token, and per client address for missing/bad tokens. Simple and enough
  for one process; several processes multiply the budget (documented).
- Cookies are ignored (no CSRF surface) and no CORS headers are sent.
- **Deviation:** the spec says `api` needs `auth`; it needs `auth` and
  `content` here, because it is the JSON API *for content types* and has
  nothing to serve without them.
- Routes are spelled out (`/api/v1/...`) rather than `nest`ed: axum 0.8's
  nest does not match the trailing-slash index.

### Carry-overs from v0.4
- **Email verification:** `[auth] verify_email` (default on) makes
  registered accounts follow an emailed link (single use, 48 h, SHA-256
  stored, `engine_email_verifications`) before they can sign in; signing in
  unverified sends a fresh link (at most three an hour) and says so. The
  migration marks existing accounts verified; administrators and the CLI
  make verified accounts; a password reset also proves the address.
- **TOTP for members** on `/account/profile/` (same code path as the admin
  profile: QR drawn on the server, secret sealed with the site key).
- **Jobs screen** at `/admin/jobs/` (Postgres sites, administrators only):
  counts per status, list with paging (dead first), job details, retry
  (dead jobs) and delete (anything not running). Payloads are not shown
  (queued mail holds whole messages).

### Benchmarks (`bench/`)
- **One command** (`bench/run.sh`): builds the engine (static and app
  presets), generates the same content for everyone (`data/generate.py`,
  seeded: 200 articles of ~400 words with topics, 1000 for build times),
  starts each system with Docker Compose from pinned images, loads the
  content with each system's own tools (engine seed, `wp eval-file`, `drush
  php:script`, Markdown files for Astro), measures, writes
  `bench/results/results.json`, and removes containers and volumes.
- **Equal footing:** every system runs in a container capped at 4 CPUs and
  2 GB (databases 2 CPUs, 1 GB), on its **default configuration**: no
  WordPress page-cache plugin, Drupal with its default internal page cache,
  OPcache as the official images ship it. Hammerwright and Astro's static output
  are served by the *same* Caddy, so the static row compares outputs, not
  servers; Hammerwright's own server is a separate row. Dynamic pages are search
  results with a different word per request (a wrk Lua script) so no page
  cache answers for anyone. The Hammerwright image is Ubuntu (same release as the
  build host, for glibc), not a scratch image: its size is reported but is
  mostly the base.
- **One core per role, pinned** (application, database, tools, load
  generator on cores 6, 7, 8, 9; overridable). Found during the first run:
  the host boots with `isolcpus` on 22 of 24 threads, so the scheduler
  never spreads a container's processes over cores; `cpus: 4` silently
  meant "one core, wherever the process started", sometimes shared with
  its database. Pinning makes the equal treatment explicit; the docs say
  it is a one-core benchmark.
- **Short load runs** (3 s warm-up, 10 s measured, 1 thread, 32
  connections, 30 s timeout so slow responses are measured rather than
  dropped) so other services on the machine are not starved; the
  numbers are indicative, not a capacity test. The docs page states the
  limits of one machine over loopback (no network latency, load generator
  on the same CPUs, small data set, one run).
- **What the first run showed and what changed:** a 1000-article build took
  10–27 s, three times Astro's; 60% of it was the `related_items` query
  (a self-join of `engine_item_terms` with the content table, 2.6 ms per
  page on SQLite). It is now two indexed lookups (terms of the item, then
  items sharing them) with drafts filtered while reading the candidates:
  ~0.5 ms, a 1000-article build 7.2 s → 4.2 s on the host. Rendering is
  still single-threaded; a parallel build is the next lever.
- **Container artefacts fixed for everyone, not tuning:** WordPress's
  WP-Cron calls the site's own URL, which is unreachable from inside its
  container, so due events were retried (with a database write) on every
  view and serialised all requests; the harness runs due events once, as a
  reachable site would. WordPress is marked a local site so application
  passwords (for the REST edit) work over plain HTTP. Drupal's page cache
  is left on (its default) and verified (`X-Drupal-Cache: HIT`).
- **Results (published in docs/content/docs/benchmarks.md):** static
  article page 12,964 req/s from `engine serve`, 3,924 via Caddy (Astro's
  output via the same Caddy 7,144; WordPress 11, Drupal 61); search 289/s
  on SQLite, 161/s on Postgres (WordPress 9, Drupal 10); 1000-article
  build 7.8 s SQLite, 13.7 s Postgres, Astro 6.4 s (Hammerwright loses);
  edit to published 25 ms SQLite, 140 ms Postgres, WordPress 305 ms,
  Drupal 834 ms, Astro 3.1 s; memory 19 MB (SQLite) vs 255 MB (WordPress
  with MariaDB) and 499 MB (Drupal with Postgres).
- **Not equalised, and said so:** HTML weight differs (each system's
  default markup); WordPress and Drupal have no "cold publish" (they render
  on request) and Astro has no server (no dynamic row); edit-to-published
  is an API call plus a poll of the public page for Hammerwright, WordPress
  (REST, application password) and Drupal (JSON:API), and a file edit plus
  `astro build` for Astro.

## v0.6 "completion" (2026-11-26)

The milestone was done in workstreams (merged into one commit); each part
below is one of them.

### Lead: carry-overs, PostgreSQL work, block JSON, askama

#### Test containers renamed to `wrought-test-*`
- **Decision:** every compose file in `deploy/` has a `wrought-test-` project
  and container name (`wrought-test-postgres`, volume `wrought-test-pgdata`,
  `wrought-test-mailpit`, `wrought-test-caddy`, ...). The benchmark keeps
  `wrought-bench-*`.
- **Why:** the owner's Ingotyard (then Bloomery) stack runs as compose project `wrought`
  (`wrought-postgres-1`, `wrought-caddy-1`, volumes `wrought_pgdata`, ...).
  `wrought-postgres` and `wrought-pgdata` were one character away from it, a
  prune or `down` by name could hit the wrong one.
- **Rejected:** keeping the names and relying on care.

#### Flaky Postgres test: the `LISTEN` connections starved the pool
- **Cause:** `sqlx::postgres::PgListener::connect_with(&pool)` takes a
  connection *out of the shared pool* and keeps it for as long as it
  listens. `engine serve` has two listeners for its whole life (the
  publisher and the job workers), so two of the pool's connections were
  never available. The tests run the server with
  `ENGINE_DATABASE_MAX_CONNECTIONS=4`, leaving two for request handlers,
  publish batches (every template function that reads content takes one),
  the search indexer and four job workers (claims, heartbeats, retries of
  mail that has nowhere to go). After a save, the publish batch that
  re-renders the page queues behind them for every one of its queries; on a
  loaded machine (the suite runs many servers at once, and on this host all
  of them share one CPU) a batch could take longer than the test's 15 s
  wait, which is the failure that was seen: the restored revision's page
  was rewritten, but late. Production had the same starvation with the
  default pool of 5 (three left for everything).
- **Fix:** `Db::pg_listener()` gives each listener a one-connection pool of
  its own (same connect options; sqlx reconnects it), so the shared pool is
  whole again. Also: the test helper now prints the tail of the engine's
  log when a test fails (straight to stderr, past the harness's capture),
  so a slow batch and a lost one can be told apart from the output.
- **Rejected:** a longer wait in the test (hides it); a bigger default pool
  (still two connections short, and the cause stays).

#### Parallel `engine build`
- **Decision:** routes render on N threads (`--jobs`, `ENGINE_BUILD_JOBS`,
  default: the CPUs this process may use). Workers take the next route from
  a shared counter; results are put back in route order (manifest and
  sitemap stay identical); the first error stops the others. Plain scoped
  threads, no rayon: the work is one loop.
- **Pinning on `isolcpus` hosts:** the kernel never moves threads between
  isolated CPUs, so on the benchmark host every worker shared the one CPU
  the process started on (verified: four busy processes in a 4-CPU cpuset
  all ran on CPU 6 at 25 % each). `ENGINE_BUILD_PIN_CPUS=1` pins worker *n*
  to the *n*-th allowed CPU (Linux, `sched_setaffinity` through `libc`).
  Off by default: ordinary hosts spread threads by themselves, and pinning
  a short build is not worth surprising anyone.
- **Rejected:** rayon (a dependency for one loop); pinning by default.

#### Whole-site renders read the content once (bulk preload)
- **Decision:** `SiteExtension::begin_bulk`/`end_bulk` bracket `engine build`
  and full rebuilds. The content extension then loads every item of every
  type in one query per type (with their terms) and answers `get_item`,
  `get_singleton` and `related_items` from memory, with the same ranking as
  the SQL (shared terms, ties by newest id, `limit × 4` candidates of any
  status, then published only). Item values (rendered, sanitised Markdown
  and blocks) are made once per item, not once per page that shows it.
  `media()` memoises per file. Pages record exactly the same cache tags.
  Publish batches and request pages still read the database (they need
  current data and render few pages).
- **Why:** profiling the 1000-article build (`perf`, and wall time against
  CPU time) showed it was round trips, not rendering: the same build took
  4.3 s on SQLite and 18.6 s on Postgres on one pinned core, with the CPU
  mostly idle on Postgres. An article page made about 13 queries (author:
  row + terms; related: term ids, candidates, then each candidate's row +
  terms; cover; settings).
- **Also batched:** the tag index after a build is written with three
  statements in total (`unnest` arrays on Postgres, `json_each` on SQLite)
  instead of three per page; `attach_terms` groups term rows by item once
  (it scanned every row for every item).
- **Rejected:** a general query cache (invalidation is the hard part, and
  request pages must see current data); joining author/related into the
  page query (the template decides what a page reads; the extension cannot
  know it in advance).

#### Indexes from `engine types sync`, checked with EXPLAIN
- **Decision:** every non-singleton type gets
  `<table>_published_newest ON (COALESCE(published_at, created_at) DESC, id
  DESC) WHERE status = 'published'` (both backends support partial and
  expression indexes). The snapshot format went to 2; a format-1 snapshot
  still counts as in sync, and the next `types sync` adds the index to
  existing tables. The list filter writes the status as a literal (one of
  two enum words), so Postgres can use the partial index in cached generic
  plans too. Engine migration `content/0002_term_index` replaces the index
  on `engine_item_terms (term_id)` with `(term_id, content_type, item_id)`,
  which answers related-item and term-listing lookups from the index alone.
- **Measured (EXPLAIN (ANALYZE, BUFFERS), 1000 articles, Postgres 17):**
  page 1 of a list went from a sequential scan of the whole table plus a
  sort (1.35 ms, 209 buffers) to an index scan of 10 rows (0.07 ms, 12
  buffers). A deep page (OFFSET 500) still walks the index to the offset
  (0.55 ms, 512 buffers; the sequential plan read 209): OFFSET is cheap at
  this size, and whole-site builds no longer use it (bulk preload).
  Related items: an index-only scan on the new term index, no heap
  fetches, 0.7 ms.
- **Not added:** GIN on JSON fields (no query filters inside JSON); covering
  `INCLUDE` indexes for lists (list pages select whole rows, which templates
  use freely); keyset pagination for list routes (pages are addressed by
  number, `/articles/page/7/`, and the bulk preload removes OFFSET from
  builds); summary tables for tag counts (one query per tag-cloud render,
  not a measured cost).

#### Postgres connection settings
- Each connection keeps up to 512 prepared statements (sqlx's default 100 is
  fewer than the engine's distinct statements), one connection is opened at
  start, and Unix sockets work through the URL (`?host=/run/postgresql`),
  documented as the recommended setup when the engine and Postgres share a
  host. The search page runs its count and its page of hits concurrently.
- `synchronous_commit = off` per transaction (`Db::begin_relaxed`) only for
  job bookkeeping: claim, heartbeat, finish, fail, reap. Never for content,
  revisions, accounts or orders.
- A recommended server tuning profile is in the databases docs, for
  Ingotyard's `postgres` role to apply by RAM (Ingotyard itself is not
  changed here).

#### Block trees as JSON in the admin (for the visual editor)
- **Decision:** `GET /admin/api/items/{type}/{id}/` returns an item's stored
  fields (block trees as saved), version, status and which block fields the
  user may write; `PUT /admin/api/items/{type}/{id}/blocks/{field}/` with
  `{"version", "blocks"}` saves one block field with the session, the CSRF
  token in `X-CSRF-Token`, same-origin, edit and field rights, block
  validation and the version check (409 with `current_version`). Errors use
  the JSON API's shape.
- **Why:** the editor runs inside the admin with the editor's session; the
  token-based `/api/v1/` deliberately ignores cookies (no CSRF surface) and
  should stay that way.

#### `askama`: deferred, with reasons
- **Decision:** no `askama` feature in 0.6. The spec's "askama optional for
  compiled speed" stays open.
- **Why, precisely:**
  1. askama compiles templates into the binary when *the engine* is
     compiled. A site's templates are files in its own folder, read at run
     time by one generic `engine` binary; using askama for them means every
     site compiling its own binary (a site crate depending on the engine
     crates), which contradicts "a single binary" and "editable without
     recompiling" for the default path, and needs a stable library API for
     the engine that does not exist yet.
  2. askama templates take typed Rust structs. Pages here are dynamic:
     fields come from each site's `types/*.toml`, Markdown front matter and
     `[site.extra]`; templates reach them as `minijinja::Value`s. An askama
     path would need generated Rust types per site (a code generator) or a
     dynamic value type, which loses most of askama's speed and checking.
  3. The engine's template contract lives in minijinja: `component()` with
     site overrides, cache-tag recording in template functions, *safe*
     values instead of `| safe`, the fragment cache, `render_block`. An
     askama path would have to re-implement each, or silently not support
     them.
  4. The speed is not where the time goes: the 1000-article Markdown build
     renders 1111 pages in 0.3 s (0.27 ms a page, templates included); the
     database builds were bound by round trips, not rendering (see "bulk
     preload"). A compiled-template path cannot buy much.
- **When to revisit:** once there is a public `engine` library API (the
  plugin-model open question), an `askama` feature can let a site crate
  register compiled templates for named routes behind the same
  `Renderer` interface.
- **Rejected:** compiling the built-in admin/components with askama (it
  would break the "override any component from `templates/components/`"
  rule, and they are not a bottleneck).

#### One admin gate for HTML and JSON (security review finding)
- **Finding (medium, from review):** the first version of the block-tree
  JSON endpoints checked only for a session, skipping what `Admin::require`
  enforces: admin access (`can_use_admin`) and, with
  `require_totp_for_admins`, TOTP enrolment. An administrator who had not
  enrolled could use them. (Per-type and per-field checks were there, so a
  member without rights still got 403.)
- **Fix:** `Admin::gate` is the one gate (session, admin access, TOTP
  enrolment with only `/admin/profile/` open before it), returning the
  session or why not; `require` turns the reason into the HTML answer
  (sign-in redirect, 403 page, enrolment redirect) and the JSON endpoints
  into `401 unauthorized` / `403 forbidden` / `403 totp_required`.
  Per-type, per-field and CSRF checks stay on top in each handler.
- **Audit:** every other admin handler (content, taxonomy, users, roles,
  review/preview, forms builder and submissions, media, jobs, API tokens)
  already went through `require`/`require_post`; no other route in the
  engine reads the session for admin purposes.
- **Test:** `crates/engine-cli/tests/admin_gate.rs` reads every `/admin/`
  route from the admin's router source (so new routes are covered without
  editing the test), fills in parameters, and asserts each refuses no
  session, a member without admin access, a state-changing request without
  the CSRF token, and an administrator without TOTP when it is required.

### CI, supply chain, project files, release tooling

#### One set of CI workflows in `.github/workflows/`
- **Decision:** `ci.yml` and `release.yml` live in `.github/workflows/`,
  with a shared local composite action `.github/actions/rust` (installs
  Rust with rustup when the image has none, restores the cargo cache).
  Actions used are the short names `actions/checkout@v4`,
  `actions/cache@v4`, `actions/setup-node@v4`,
  `actions/upload-artifact@v4`/`download-artifact@v4`. No marketplace
  actions (dtolnay/rust-toolchain, Swatinem/rust-cache), so the workflows
  depend on as little outside the repository as possible.
- **Runner labels:** pull-request jobs use the fixed label `ubuntu-latest`;
  only the host jobs (`host.yml`, no pull-request trigger) and the release
  job take their label from a variable (`HAMMERWRIGHT_DOCKER_RUNNER`,
  `HAMMERWRIGHT_RELEASE_RUNNER`). See "Host-runner jobs in their own workflow" below; this replaced
  a first version where every label was a variable.
- **Why:** one file to keep in step; the runner-specific part is reduced
  to two variables.

#### Test services: the jobs call the scripts, which start the containers
- **Decision:** the Postgres and catalogue jobs run `scripts/test-postgres.sh`
  and `scripts/check-queries.sh` unchanged; the scripts start
  `wrought-test-postgres`, `wrought-test-mailpit` and whatever containers the
  s3/oidc work adds, with `docker compose`, on 127.0.0.1 ports. So the job
  needs a runner with Docker and the compose plugin whose job sees the
  host's loopback: GitHub's `ubuntu-latest`, or a self-hosted runner in
  host mode (capacity 1, since container names and ports are fixed).
  Containers are left running after the job (the scripts reuse them;
  GitHub machines are discarded), because a cleanup step on a host runner
  that is also a development machine would delete the developer's test
  volume.
- **Why:** CI and developers run the same commands; new test services need
  no workflow change.
- **Rejected:** `services:` containers in the workflow (a second
  definition of every service, and the scripts' `docker exec` readiness
  check and cleanup of stale databases would need a CI-only path);
  Docker-in-Docker (privileged runners).

#### Checker versions pinned and cached; audit and deny both run
- `cargo-audit` 0.23.0 and `cargo-deny` 0.22.1 are installed with
  `cargo install --locked --version` into `~/.cargo-tools`, cached by
  version, so a new checker release cannot fail CI by itself. `cargo audit
  --deny warnings` reads `.cargo/audit.toml`; `cargo deny --all-features
  check` reads `deny.toml`. Both run because the spec asks for both and
  they differ slightly (audit reads the whole lock file, deny the resolved
  graph for the listed targets).

#### `deny.toml`
- **Licences:** MIT, Apache-2.0 (also WITH LLVM-exception), BSD-2/3-Clause,
  ISC, Zlib, 0BSD, Unlicense, CC0-1.0, BSL-1.0, Unicode-3.0,
  CDLA-Permissive-2.0 (webpki-roots' certificate data) and MPL-2.0. MPL-2.0
  is the only copyleft one: file-level, used by `cssparser`/`dtoa-short`
  (through ammonia's sanitiser), shipped unmodified with source on
  crates.io, which is compatible with distributing binaries under MIT OR
  Apache-2.0. GPL, LGPL-only and AGPL are not allowed. **Superseded in
  part** (2026-12-07, "Licence and version: AGPL-3.0-or-later with an
  extension exception"): our own engine crates are AGPL-3.0-or-later by
  per-crate exceptions; third-party dependencies keep this list.
- **Bans:** duplicate versions warn (all current duplicates are upstream:
  base64, getrandom, hashbrown, miniz_oxide, syn, winnow, and the RustCrypto
  0.10/0.11 split that sqlx 0.9 brings: sha2, hmac, digest); wildcards are
  errors; `openssl`, `openssl-sys` and `native-tls` are banned (rustls is the
  TLS stack).
- **Sources:** crates.io only; git dependencies are refused.
- **Advisories:** unmaintained crates reported for the whole tree, yanked
  versions are errors.

#### Audit findings and what was done (2026-11-26)
- **RUSTSEC-2026-0459, libsqlite3-sys 0.30.1** (bundled SQLite before 3.54:
  uninitialised memory returned when a database is opened with a crafted
  `-wal` file). Fixed: sqlx 0.8.6 pins libsqlite3-sys `^0.30`, so sqlx went
  to **0.9.1** (allows `<0.41`) and libsqlite3-sys to **0.39.1** (SQLite
  3.54.1). Code changes were small and in one file
  (`crates/engine-db/src/sql.rs`): `SqliteArguments` lost its lifetime;
  query text must be a `SqlSafeStr`, so the catalogue's text is passed
  through one `sql_text()` helper using `AssertSqlSafe` (statement texts
  are constants, content-table SQL is built from validated identifiers and
  bound values, as before); `Executor::describe` is now behind sqlx's
  `offline` feature, so the catalogue check prepares statements with
  `Executor::prepare` instead (the same errors: unknown tables and columns,
  syntax, untyped parameters). Full suite green on SQLite and PostgreSQL.
- **Watch the jobs tests after the sqlx bump.** `engine-jobs/tests/queue.rs`
  is timing-sensitive. On this host (load average 20 to 30 from parallel
  work, two balanced CPUs) it failed twice in eleven runs with sqlx 0.9
  (`PoolTimedOut` in `two_workers_never_run_the_same_job`, a timeout in
  `a_crashed_job_is_retried`; once more in `TestDb::create` connecting) and
  passed 5 of 5 with sqlx 0.8. The sqlx 0.9 changelog shows no pool or
  `PgListener` change that would explain it, and the last five 0.9 runs all
  passed, so it looks like load, but the lead should run the Postgres
  suite on a quiet machine before merging. Fallback if it is real: go back
  to sqlx 0.8.6 and ignore RUSTSEC-2026-0459 with the reason "local attack
  only; the engine opens only its own site database and WAL, which an
  attacker able to write them could replace outright".
- **Minimum Rust raised from 1.85 to 1.94** (`rust-version`): required by
  sqlx 0.9.1 (libsqlite3-sys 0.39 alone needs 1.88). CI uses current
  stable.
- **RUSTSEC-2023-0071, rsa 0.9 (Marvin attack)** was in the lock file
  through sqlx-mysql, which Hammerwright never compiles; it disappeared with
  sqlx 0.9.
- **RUSTSEC-2026-0385, ctutils 0.4.2** (non-constant-time comparisons;
  reached through sqlx-postgres 0.9's hkdf/hmac): updated to 0.4.8.
- **RUSTSEC-2026-0543, chrono unmaintained** (informational, no
  vulnerability): **ignored**, in `.cargo/audit.toml` and `deny.toml`, with
  the reason. chrono is engine-db's `Timestamp` and sqlx's `chrono` feature,
  used across crates; moving to `jiff` or `time` (both supported by sqlx)
  is a change of its own for a later milestone, not a dependency bump.
  Review at every release.
- **For the lead (merge):** other v0.6 branches were written against sqlx
  0.8. Code that goes through `engine_db::Query` and `#[derive(FromRow)]` is
  unaffected; direct `sqlx::query(...)` calls with a non-`'static` string
  need `sqlx::AssertSqlSafe(...)`, and `SqliteArguments<'q>` is now
  `SqliteArguments`. Run `cargo audit` and `cargo deny check` again after
  merging (new crates for s3/oidc/payments bring their own trees).

#### Release signing: SSH signatures, key from a CI secret
- **Decision:** `scripts/release.sh` signs each archive and `SHA256SUMS`
  with `ssh-keygen -Y sign` (namespace and principal `hammerwright-release`),
  verifies its own output against `release/allowed_signers`, and refuses a
  real run when that file lists no key. The private key comes from the
  environment (`HAMMERWRIGHT_SIGNING_KEY`, CI secret `RELEASE_SIGNING_KEY`) and is
  written to a 0600 file in a temporary folder removed on exit. `--dry-run`
  signs with an ed25519 key made in a temporary folder for the run and
  marks the output `DRY-RUN`. No key was generated or committed;
  `release/allowed_signers` holds only instructions for the owner.
- **Why:** verification needs only OpenSSH 8.1+, already on every Linux
  and macOS machine; no extra tool in CI or for users; ed25519 keys are
  small and easy to publish next to the code.
- **Rejected:** minisign (good, but one more tool for every user and for CI
  images); sigstore keyless signing (needs an OIDC identity from the CI
  provider, which ties verification to one CI service); GPG (heavy tooling, key-server trust model, the usual
  source of verification mistakes).
- **Builds:** presets static, cms, app for x86_64 and aarch64 Linux (gnu),
  aarch64 cross-compiled with `gcc-aarch64-linux-gnu` (needed for the
  bundled SQLite and ring's C code). Built on ubuntu-22.04 for an older
  glibc (2.35). Archives are reproducible in form (sorted, fixed owners,
  `SOURCE_DATE_EPOCH` from the last commit, `gzip -n`). musl static
  binaries were not done (would need a musl cross toolchain for the C
  parts); a later option.
- **Publishing is opt-in:** the release workflow keeps the files as a
  workflow artifact; only with the variable `HAMMERWRIGHT_PUBLISH_RELEASE=true`
  does it create a *draft* release. A tag must match the workspace version.

#### Project files
- **SECURITY.md:** latest 0.x supported only (no backports before 1.0);
  private report by email to a placeholder the owner fills in; 5 working
  days to acknowledge, 14 to assess, 90-day publication target. GitHub's
  private vulnerability reporting is not mentioned, so reports stay in one
  channel.
- **CONTRIBUTING.md:** labels `crate: <name>` per crate plus `good first issue` and
  `help wanted`; the project rules (feature discipline, statement
  catalogue, security baseline, components, DECISIONS log, dependencies).
- **No DCO, no CLA** (**superseded** 2026-12-07 by "Licence and version:
  AGPL-3.0-or-later with an extension exception": DCO sign-off on fork pull
  requests, still no CLA): contributions are inbound = outbound under MIT OR
  Apache-2.0 (the Rust project's convention and Apache-2.0 section 5).
  **Rejected:** DCO sign-off (friction for small fixes, little gain for a
  permissive project with one owner); a CLA (would allow relicensing and
  discourages contributors).
- **GOVERNANCE.md:** BDFL now; a maintainer team once at least two other
  people each have ten or more non-trivial merged pull requests over six
  months; the steps and the team's rules (one approval for everyday
  changes, a week of lazy consensus for significant ones, the signing key
  held by at least two maintainers).
- **Architecture doc in the docs site** (`docs/content/docs/architecture.md`,
  weight 50) with a short root `ARCHITECTURE.md` pointer: the docs site is
  built and link-checked with the engine, and readers of the site get it
  too. The planned v0.6 crate names (`engine-s3`, `engine-oidc`,
  `engine-payments`) are listed with a note for the lead to check. Docs
  pages `releases.md` (51) and `project.md` (52) point to the project files.
- **CHANGELOG.md** (Keep a Changelog) backfilled for 0.1–0.5 from the commit
  messages and DECISIONS.md; the 0.6 section lists the milestone's items in
  a block marked for the lead to finalise.

#### Name check (read-only, 2026-11-26; nothing registered or claimed)
- **crates.io `wrought`: taken** (created 2021-01-12, "A Rust implementation
  of the Wrought compiler", github.com/wrought-lang/wrought-rs, last
  version 0.1.2 from 2021-01-15).
- **crates.io `bloomery`: taken** (created 2026-09-30, "A lightweight,
  minimalist build system for Java written in Rust", 20 versions, latest
  2.2.0 on 2026-10-22).
- `wrought-engine`, `wrought-cli` and `kovir-wrought` were free on
  crates.io.
- **Consequence for the open question:** the crate names `wrought` and
  `bloomery` are not available; the engine's crates keep their neutral
  `engine-*` names (v0.1 decision), and a published crate would need
  another name (for example `wrought-engine`, free today). Owner to decide.

#### Security review fixes to CI and release (2026-11-26)
- **Finding (high): the signing key could reach a run that is not a
  release.** `release.yml` also had `workflow_dispatch`, so a manual run on
  any branch received `RELEASE_SIGNING_KEY` and signed whatever that branch
  built. **Fix:** tag pushes only (`workflow_dispatch` removed), the build
  job runs only when `github.ref_type == 'tag'`, the secret is passed only
  on tags and lives in a protected `release` environment (required
  reviewers, `v*` tags only), and `scripts/release.sh` refuses
  a real signing run without `HAMMERWRIGHT_RELEASE_TAG` (`--dry-run` still works
  without key or tag). **Why:** a signature must mean "a maintainer tagged
  this commit", nothing else.
- **Finding (medium): signed artefacts built from a shared cache.** The
  release job restored the `target` cache with loose `restore-keys`, and
  caches can be written by other refs, so a poisoned build cache could end
  up in signed binaries. **Fix:** the setup action got a `cache` input; the
  release job passes `"false"` (no registry or target cache at all),
  removes `target` and `dist` before building, checks out without
  persisted credentials, and builds `--locked`. **Why:** a release build is
  rare enough that a cold build costs little; reproducibility from the lock
  file and the tag is worth more. **Rejected:** a registry-only cache with an
  exact key (registry sources are checksummed by Cargo, so it would be
  safe, but it saves only download time).
- **Finding (medium): fork pull requests on the host runner.** The
  Postgres and catalogue jobs run on `HAMMERWRIGHT_DOCKER_RUNNER`, a host-mode
  runner with the Docker socket, and ran for every `pull_request`, so a fork
  could run arbitrary code on that host. **Fix:** both jobs run only for
  pushes, manual runs, and pull requests whose head is a branch of this
  repository (`github.event.pull_request.head.repo.full_name ==
  github.repository`); fork pull requests get the sandboxed jobs only, and
  a maintainer pushes the branch to the repository to run the rest.
  CONTRIBUTING.md and the releases page say so, and that the host runner
  must never run release builds. **Rejected:** running the database
  services as `services:` containers for forks (see the CI decision above:
  a second definition of every service).

#### Host-runner jobs in their own workflow, without a pull-request trigger
- **Finding (high, on the previous fix):** the `if:` that kept fork pull
  requests away from the Postgres and catalogue jobs lived in `ci.yml`, a
  file the pull request itself can change; and the runner labels were
  variables, so an edited workflow could still land on the self-hosted
  host-mode runner with the Docker socket.
- **Fix:** the Docker/host jobs (PostgreSQL suite with Mailpit and the other
  test services, the catalogue on both backends) moved to
  `.github/workflows/host.yml`, triggered only by pushes to `main` and manual
  runs; it has no `pull_request` or `pull_request_target` trigger. `ci.yml`
  keeps the pull-request trigger and only jobs on the fixed label
  `ubuntu-latest` (the `HAMMERWRIGHT_RUNNER` variable is gone); it gained a
  `queries-sqlite` job, so pull requests still get catalogue coverage on
  SQLite and the full SQLite suite. The a11y job stays in `ci.yml` on the
  assumption that `scripts/check-a11y.sh` needs Node.js but no Docker (lead:
  move it to `host.yml` if that changes). Host jobs check out without
  persisted credentials and use their own cache prefix.
- **What stays the owner's job (outside the repository, documented in
  CONTRIBUTING.md "CI runners" and the releases page):** sandboxed runners
  for `ubuntu-latest` (hosted, or a fresh container or ephemeral VM per job
  with no Docker socket); the host runner registered for this repository
  only, with a label only `host.yml` uses (GitHub: a runner group limited to
  that workflow, public repositories off); maintainer approval for workflow
  runs from fork pull requests; the host runner never used for releases;
  an ephemeral VM per job preferred. A fork can still edit `ci.yml` to ask
  for any label, so only these settings truly enforce the split.
- **Rejected:** PostgreSQL coverage for fork pull requests through
  `services:` containers on hosted runners (the scripts start containers
  with compose and check them with `docker exec`, so it would be a second,
  CI-only path; the SQLite suite and catalogue cover pull requests, and
  `host.yml` runs the PostgreSQL side after merge).

### S3 publish target and CDN invalidation

#### `s3` is a feature of its own, crate `engine-s3`, in the `cms` and `app` presets
- **Decision:** a new crate `engine-s3` (S3 client, SigV4, credentials,
  CDN providers, build sync, the bucket `PublishTarget`) behind the
  `engine-cli` feature `s3 = ["dep:engine-s3", "engine-core/s3"]`. It needs
  no database: a static build with `--features s3` uploads from
  `engine build` (Ingotyard's "static site with no server"). `s3` joins
  `cms` (so `app`), because Ingotyard's images build `--features app` and its
  bucket option must work there. The default `static` build has no HTTP
  client (`check-features.sh` now also fails on `reqwest`/`engine-s3` in
  the default tree).
- **Cost:** reqwest + hyper-util + rustls (ring, webpki roots); hyper and
  tokio were already in. About 1.5 MB on the cms/app binary.
- **Rejected:** S3 only in `app` (the cms preset is the publishing one);
  S3 inside engine-publish (static sites could not use it without the
  database crates).

#### The `PublishTarget` trait moved to engine-core
- **Decision:** `engine_core::target` (behind a non-marker feature
  `targets`, switched on by `publish` and `s3`) holds `PublishTarget`,
  `DiskTarget`, `check_rel` and `TargetKind`/`target_kind()`;
  engine-publish re-exports them, so its API is unchanged. The trait gained
  three defaulted methods: `skip_unchanged()`, `is_current(rel, body)` and
  `render_on_miss()`. `PublishConfig` now only reads `target` and refuses
  bucket settings with `target = "disk"`; engine-s3 parses the rest.
- **Why:** engine-s3 implements the trait without depending on
  engine-publish (sqlx); `targets` is not a marker, so engine-cli's
  dev-dependency on engine-s3 (for the end-to-end test) does not switch on
  the `s3` marker in a default test build.

#### SigV4 by hand (hmac + sha2), not the AWS SDK
- **Decision:** `engine_s3::sigv4` is ~100 lines, sans-IO, checked against
  the AWS test suite's `get-vanilla` vector and the S3 documentation's GET
  Object example, and for real by MinIO in the tests. HTTP is the workspace
  `reqwest` (rustls/ring). XML answers (ListObjectsV2, errors) are read by a
  30-line extractor; we never parse arbitrary XML.
- **Rejected:** `aws-sdk-s3` (hundreds of crates, aws-lc by default, a
  compile-time cost bigger than the rest of the engine, and no use for GCS
  bearer tokens or Cloud CDN); `rusty-s3` (fine, but SigV4 is small and we
  also sign CloudFront requests); `quick-xml` (one more dependency for two
  fixed document shapes).

#### Credentials: environment, then machine roles; never site.toml
- **Decision:** `[publish] credentials = "auto" | "env" | "aws-instance" |
  "gcp-metadata"`. `env`: `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/
  `AWS_SESSION_TOKEN` (or `GOOGLE_OAUTH_ACCESS_TOKEN`). `aws-instance`: ECS
  container credentials if their variables are set, else EC2 IMDSv2
  (token first). `gcp-metadata`: the GCE metadata server's service account
  token, sent as `Authorization: Bearer` to GCS's XML API (its S3 API takes
  OAuth tokens, so GCP needs no HMAC keys at all) and to Cloud CDN. `auto`:
  env if set, else GCP when the endpoint is storage.googleapis.com, else the
  AWS role. Temporary credentials are cached until five minutes before
  expiry. The metadata addresses are fixed (see the security fix below:
  no environment overrides).
- **Safety:** `Secret` prints `<redacted>` in Debug/Display; settings whose
  names look like keys (`secret`, `access_key`, `token`, `password`,
  `hmac`, `key`...) are refused with a message naming the environment
  variables, without echoing the value; `credentials` with an unknown value
  is refused without echoing it (it may be a pasted key); endpoints with a
  user, password, path or query are refused likewise.
- **Rejected:** EKS web identity (`AssumeRoleWithWebIdentity` needs STS
  calls and token files; IMDS/ECS cover Ingotyard's VMs); AWS profiles and
  `~/.aws/credentials` (stored keys on disk, which the Ingotyard spec rules
  out).

#### `engine build`: compare with the bucket's ETags, not a manifest
- **Decision:** render as before into the output folder, then one
  ListObjectsV2 of the prefix; a file whose MD5 equals the object's ETag is
  skipped, others are uploaded (8 at a time, `Content-MD5` sent, the
  returned ETag checked), objects with no file are deleted except under
  `media/`, then the URL paths of everything uploaded or deleted go to the
  CDN in one batch (new media excluded: new ids are never cached; new pages
  included: a CDN may hold a cached 404).
- **Why:** the bucket is the truth; a build repairs objects changed or
  removed by hand, and nothing has to be kept in step with it.
- **Rejected:** a manifest object in the bucket (drifts when the bucket is
  edited; a second source of truth); per-object HEAD (one request per file).
- **Known cost:** objects with non-MD5 ETags (multipart, SSE-KMS) are
  uploaded on every build. Header changes alone (a new `html_max_age`) are
  not detected; documented.

#### Publish mode: skip pages whose bytes did not change
- **Decision:** with a target whose `skip_unchanged()` is true (the bucket),
  the publisher compares the new SHA-256 with `engine_pages.sha256` (new
  statement `PAGE_SHA256`) for publish routes, and asks the target
  (`is_current`, the mirror file) for `build` routes; equal pages are not
  written, not invalidated, and reported in a new `PublishReport.unchanged`
  list. Their tags are still recorded. The disk target keeps writing every
  re-rendered page (unchanged behaviour, and the disk tests rely on it).
- **Effect:** editing an article's body re-renders the listings (tag
  `c:article`) but uploads and invalidates only the article page (checked
  end to end).
- **The output folder stays a mirror:** the bucket target writes the bucket
  first, then the local file, so `engine serve` can still serve the origin,
  `is_current` has something to compare with, and `index_build` hashes
  the same bytes that were uploaded.
- **No render-on-miss** with a bucket (`render_on_miss() = false`; serve
  does not install the miss handler and prints so at start).

#### CDN invalidation behind a trait; CloudFront and Cloud CDN both implemented
- **Decision:** `Cdn` trait with `none`, `log`, `file` (JSON line per batch:
  for scripts, and the recording double of the end-to-end test),
  `cloudfront` (CreateInvalidation, SigV4 `cloudfront`/`us-east-1`) and
  `google` (`urlMaps.invalidateCache`, one call per path, bearer token).
  An in-memory `RecordingCdn` serves the crate tests. `Invalidator`
  expands paths per `index_paths` (`both` default, `directory`, `file`)
  and sends one `/*` above `max_paths` (default 1000).
- **Why both:** each is ~60 lines once SigV4 and the token sources exist;
  Ingotyard's AWS row uses CloudFront and its GCP row (the one written)
  Cloud CDN.
- **Tests:** against a local axum mock server (endpoint override): request
  shape, recomputed signature, IMDSv2 flow with session token, metadata
  token flow. Never a real cloud endpoint. (The mock is reached through
  test-only constructors, see the security fix below.)
- **`index_paths` default `both`:** whether a CDN's cache key is the
  directory URL or the rewritten `index.html` key depends on how the
  rewrite is done; invalidating both is always correct and the doubled
  path count is documented as a cost.

#### Media on S3: disk stays the working copy, public files are copied
- **Decision:** engine-media had no storage abstraction; it gains a minimal
  one, `PublicStorage` (`put`, `delete`), default none. The disk folder
  keeps every file (admin downloads of private files, `/media/` from
  `engine serve`, variants); public files and their copies are also put to
  `<prefix>media/<id>/...` on upload (before the database commit; a failure
  removes what was copied and fails the upload) and deleted with the file
  (and invalidated). Private files never reach the bucket, which a CDN
  serves publicly. `engine build` also uploads public media missing from the
  bucket (for sites switching to S3), and never deletes under `media/`.
- **Rejected:** moving all media storage to the bucket (private files would
  need a second, non-public bucket, and the admin and `/media/` route would
  need an S3 read path; a larger change than v0.6 needs).

#### Test infrastructure: MinIO from the Pigsty community image
- **Decision:** `deploy/compose.minio.yml` (`name: wrought-test-minio`,
  container `wrought-test-minio`, 127.0.0.1:59000, console 59001, data on
  tmpfs, public test credentials), image `pgsty/minio:RELEASE.2026-08-04T00-00-00Z`.
  MinIO Inc. no longer publishes images (`minio/minio` is gone from Docker
  Hub, quay.io needs a login); the Pigsty build is the maintained community
  one. Tests read `ENGINE_TEST_S3_ENDPOINT` (and `_ACCESS_KEY_ID`,
  `_SECRET_ACCESS_KEY`) and skip without it; each creates and destroys its
  own bucket. `scripts/test-postgres.sh` starts MinIO and passes the
  variables; `scripts/test-sqlite.sh` passes them when MinIO answers (it
  stays container-free otherwise).
- **Rejected:** a separate `scripts/test-s3.sh` (one more command to
  remember; the existing scripts already know about containers).

#### Security fix: where credentials may be sent
- **Finding (review, two MEDIUM):** the Google bearer token (a machine
  credential) was sent to whatever URL was configured: the bucket
  `endpoint` (`Auth::Bearer` in `client.rs`) and `[publish.cdn] endpoint`
  (`invalidateCache` in `cdn.rs`). A mistyped or hostile endpoint, or plain
  `http://`, would leak the token. SigV4 requests could likewise go over
  plain HTTP to any host, the CDN endpoint override was settable from
  `site.toml`, the metadata addresses from environment variables, and the
  HTTP clients followed redirects. `is_google()` matched by suffix.
- **Fix:** a new module `engine_s3::endpoint` checks every credential-
  carrying request before it is sent:
  - a bearer token only over HTTPS, default port, to a host *exactly* on an
    allow-list (`storage.googleapis.com` for the bucket,
    `compute.googleapis.com` for Cloud CDN); URLs are parsed (`url`), never
    matched by substring or suffix; URLs with user info are refused;
    anything else must use SigV4;
  - SigV4 only over HTTPS, or plain HTTP to loopback (127.0.0.0/8, `::1`,
    `localhost`) for a local MinIO; checked when `site.toml` is read and
    again per request;
  - the CloudFront API only at `https://cloudfront.amazonaws.com`;
  - `[publish.cdn] endpoint` is gone; the provider tests use
    `CloudFront::with_endpoint_for_tests` / `GoogleCdn::with_endpoint_for_tests`
    and `Credentials::with_metadata_for_tests`, which accept loopback URLs
    only and are not reachable from configuration. The metadata addresses
    (169.254.169.254, `metadata.google.internal`) are fixed; the
    `AWS_EC2_METADATA_SERVICE_ENDPOINT` / `GCE_METADATA_HOST` overrides were
    removed (`AWS_CONTAINER_CREDENTIALS_FULL_URI` stays, with the SDKs'
    HTTPS-or-local check, because ECS sets it);
  - every client that carries credentials (bucket, CDN, metadata) uses
    `redirect::Policy::none()`: a 3xx is an error, never followed;
  - `is_google()` compares the whole endpoint with
    `https://storage.googleapis.com`.
- **Tests:** a bearer token over plain HTTP, look-alike hosts
  (`storage.googleapis.com.evil.test`, another port), user info, non-loopback
  plain-HTTP SigV4 endpoints, test overrides to non-loopback hosts, and a
  307 redirect from the bucket and from the CloudFront API (the redirect
  target receives nothing) are all refused.
- **Why this shape:** the allow-lists are tiny and fixed, so exact matching
  costs nothing; refusing at the last moment before `send` covers every
  path to the network, including ones added later.
- **Rejected:** a site.toml escape hatch (`allow_insecure_endpoint`) for
  private S3 gateways over HTTP (a setting a deployment could flip by
  mistake; put TLS in front of such a gateway instead).

### Single sign-on (oidc)

#### `oidc` is a module of engine-auth behind a feature, not a crate
- **Decision:** `engine-auth/src/oidc/` with an `oidc` feature of engine-auth
  (optional `reqwest` and `ring`), switched on by engine-cli's `oidc` feature
  (`auth` + `engine-auth/oidc` + core's `oidc` marker). The settings
  (`ProviderConfig`, `[[auth.oidc]]` in `AuthConfig`) and `Identity` /
  `Auth::identities` are always compiled, without dependencies: a build
  without the feature refuses `[[auth.oidc]]` with a message naming the
  feature, and the admin lists identities without a feature of its own
  (empty list without `oidc`). Routes exist only with the feature *and* at
  least one provider. Not in any preset: it adds an HTTP client stack and
  is only useful with a provider.
- **Why:** sign-in by provider has to reach into the login page, the profile
  page, sessions, rate limits, registration rules and the Accounts
  components, all inside engine-auth; a separate crate would need hooks into
  each.
- **Rejected:** `engine-oidc` crate (hooks for every page and private
  account functions); a top-level `[oidc]` section (would need a new field
  in core's `SiteConfig`; providers belong with the other `[auth]` rules).

#### Settings in `[[auth.oidc]]`, secret only from `ENGINE_OIDC_<NAME>_CLIENT_SECRET`
- `name` (`[a-z][a-z0-9_]*`, max 32: URLs and the variable), `label`,
  `issuer`, `client_id`, `scopes` (default `openid email profile`; `openid`
  always sent), `public` (PKCE only), `create_accounts`. Two providers may
  not share a name or an issuer (identities are keyed by issuer).
- A confidential provider without its secret, or a public one with a secret
  set, makes `engine serve` refuse to start (not `build`/`check`, which
  never talk to providers). The secret has a redacting `Debug`; provider
  errors never carry codes, tokens or secrets.

#### Authorization code + PKCE (S256), state and nonce in a database row keyed by a cookie
- **Decision:** start is `POST /account/oidc/<name>/start/` with the
  signed-out double-submit CSRF token (no login CSRF via GET). It stores
  `state`, `nonce`, PKCE verifier, purpose (`login`/`link` with the account
  id) and `next` in `engine_oidc_states` under the SHA-256 of a random token
  set as `__Host-hammerwright_oidc` (HttpOnly, Secure, **SameSite=Lax** so it
  comes back on the provider's cross-site redirect, 10 minutes). The
  callback deletes the row as it reads it (`DELETE ... RETURNING`, single
  use even under races, expired rows ignored), compares `state` in constant
  time, checks the provider in the path (per-provider redirect URIs against
  mix-up) and an RFC 9207 `iss` parameter when present. Failures count
  towards the per-address sign-in limit.
- **Rejected:** state in a signed or encrypted cookie only (cannot be made
  single use); one shared callback URL (mix-up between providers);
  `form_post` response mode (needs a cross-site POST, which the Lax cookie
  would not accompany).

#### Redirect to the provider, and `form-action`
- The start POST answers 303 to the provider. Browsers check redirects after
  a form submission against the submitting page's CSP `form-action`, and
  engine pages say `form-action 'self'`; so the login and profile pages add
  the configured issuers' origins to `form-action`. If a provider's
  authorization endpoint is on another origin than its issuer, the start
  answers with a page and a *Continue* link instead (rare; no CSP change
  needed). Site pages using the `login_form` component get no CSP from the
  engine; the docs tell sites with their own CSP to add the issuer origin.
- **Rejected:** always an interstitial page (an extra click/flash for every
  provider); `form-action *` (gives up the protection for every form).

#### Discovery and keys: lazy, cached, refresh on unknown `kid` at most once a minute
- Discovery is fetched on first use (so the site starts when the provider is
  down) and cached an hour; its `issuer` must equal the configured one
  byte for byte; every endpoint must be https, plain http only for
  127.0.0.1, ::1 and localhost (for the local test provider). A provider
  that lists PKCE methods without S256 is refused. The JWKS is cached an
  hour; a token whose key is not in the set triggers one refetch, at most
  once per minute (counted even when the fetch fails). Responses are capped
  at 512 KiB and 10 s, redirects never followed (`reqwest`, workspace
  dependency, rustls with ring).
- Token endpoint authentication: `client_secret_basic` (default when the
  provider does not say), else `client_secret_post`; public clients send
  only `client_id`. `private_key_jwt` not supported.

#### ID token checks with `ring`, no JOSE crate
- **Decision:** a small verifier (`oidc/jwt.rs`) on `ring` 0.17 (already in
  the tree through rustls): RS256/384/512, PS256/384/512, ES256, ES384.
  `none`, `HS*` and anything else refused; `crit` refused; the key must fit
  the algorithm (`kty`, `crv`, the key's `alg` if stated, `use` sig); key
  chosen by `kid`, or without `kid` only when exactly one key fits. Claims:
  `iss` exact, `aud` contains the client id, `azp` required and equal when
  several audiences (and equal whenever present), `exp`/`iat`/`nbf` with 60
  s leeway, `nonce` constant-time equal, `sub` 1-255 characters. Email,
  `email_verified` (bool or the string `"true"`) and name are read from the
  ID token only.
- **Why:** the needed subset is ~200 lines and fully unit tested; `ring`
  avoids a second crypto stack. Tests: RFC 7515 A.2's published RSA key
  (signature vector, plus signing test tokens with it) and ECDSA P-256 keys
  generated by ring, covering bad signatures, alg confusion, `none`/HMAC,
  wrong iss/aud/azp, expiry, nbf, iat, nonce, kid selection.
- **Rejected:** `jsonwebtoken` (pulls its own crypto choices and accepts
  HMAC unless configured carefully), `openidconnect` (large dependency tree,
  its own HTTP client abstraction); fetching UserInfo (an extra request for
  data most providers put in the ID token; documented as a limit).

#### Account rules: identities by (issuer, subject); never sign into an account by email
- **Decision:** `engine_oidc_identities` keyed `UNIQUE (issuer, subject)`,
  plus `UNIQUE (user_id, issuer)` (one identity per provider per account).
  An identity that nobody linked never signs into an existing account, even
  with a verified matching email address: the owner signs in with their
  password and links the provider on `/account/profile/` (`POST
  /account/oidc/<name>/link/` with the session's CSRF token; the callback
  checks the same account is still signed in). Linking refuses an identity
  linked to someone else and a second identity of the same issuer.
- **New accounts** only with `create_accounts` (default: `[auth]
  registration = "open"`; needs `roles`, same reason as registration), only
  for a provider-verified address that no account uses, with
  `default_roles` (never `admin`, already enforced), no password
  (`unusable_hash`), address marked verified, counted against
  `max_registrations_per_address`, `welcome` message sent. A race making the
  same identity twice deletes the loser's account and signs in to the
  winner's.
- **Why:** providers differ in how well they verify addresses (some let
  users type any address), addresses get reassigned, and a provider anyone
  can register at would otherwise be a key to every account. Linking while
  signed in proves control of both sides.
- **Rejected:** auto-linking on verified email with a per-provider "trusted"
  flag (one misconfigured or compromised provider takes over any account,
  including administrators); linking by emailed confirmation (needs mail,
  which SQLite sites do not have).
- Tests: `crates/engine-auth/tests/oidc.rs` (both backends: takeover by
  email in several spellings, admin's address, unverified/missing email,
  creation with default roles, link conflicts, unlink rules, blocked
  accounts, rate limit, single-use and expiring attempts) and the
  end-to-end test below.

#### Unlinking keeps a way in; blocked accounts; sessions; TOTP
- Unlinking is refused when the account has no usable password and no other
  identity of a *configured* provider (identities of removed providers do
  not count). The account row is locked first (`UPDATE ... WHERE id`), so
  two concurrent unlinks cannot both pass the check on Postgres; SQLite's
  `BEGIN IMMEDIATE` serialises anyway.
- Blocked accounts are refused (and their sessions were already deleted);
  the per-account failure limit applies as for passwords.
- Sign-in through a provider ends the browser's existing session and starts
  a new one exactly as password sign-in does (new token, `last_login_at`,
  members without admin rights do not land in `/admin/`).
- **TOTP:** an account with two-factor sign-in on still gets the TOTP step
  after a provider sign-in. The provider replaces the password, not the
  second factor the account owner chose. **Rejected:** trusting the
  provider's MFA (`amr`/`acr` claims are not standardised enough to rely
  on).
- **Changed in v0.1.3 (D056):** this holds for editors, contributors and
  members. A privileged account owes its passkey instead, never TOTP; see
  "A provider's sign-in to a privileged account also needs its passkey".

#### Test provider: Dex v2.44.0 in `deploy/compose.oidc.yml`, started by both test scripts
- `wrought-test-oidc` on 127.0.0.1:59110 (issuer
  `http://127.0.0.1:59110/dex`), in-memory storage, three static users
  (password `password`, Dex's own example hash), a confidential client
  `wrought-test` and a public one `wrought-public`, redirect URIs for
  engines on localhost:59111-59119. The e2e test
  (`crates/engine-cli/tests/oidc.rs`) runs the engine on 59111 (Postgres)
  or 59112 (SQLite), so both suites may run at once, and drives Dex's real
  login form over HTTP. Skipped without `ENGINE_TEST_OIDC_ISSUER`.
- `scripts/lib.sh` gained `start_oidc`; `test-postgres.sh` and
  `test-sqlite.sh` call it (so the SQLite suite now needs Docker for this
  one test; `HAMMERWRIGHT_NO_OIDC=1` skips it).
- **Rejected:** a mock provider written in Rust (would test our reading of
  the spec against itself); Keycloak (500+ MB image, slow start).

#### Credentials only go to checked URLs (security review, after the first merge)
- **Rule (milestone-wide):** a credential is never attached to a
  configurable URL without checks. For OIDC:
  - **https only**, plain http only to this machine (`localhost`,
    127.0.0.0/8, `::1`; widened from 127.0.0.1 alone). Enforced when
    `[[auth.oidc]]` is loaded (the issuer) and again on every request
    (discovery, keys, token endpoint, authorization URL).
  - **Endpoints on the issuer's host:** the discovery document's
    `authorization_endpoint`, `token_endpoint` and `jwks_uri` must be on
    exactly the issuer's host (case-insensitive, any port), unless the
    provider lists other hosts in its new `allowed_hosts` setting (host
    names only). A different name for the same machine (`localhost` for
    `127.0.0.1`) counts as another host.
  - **No user name or password in any URL** (issuer, endpoints), refused
    at load and per request.
  - Each URL is checked as text (`oidc::endpoint_host`/`check_endpoint`,
    always compiled, so config load can use it) and again after `reqwest`
    parsed it (`client::checked_url`), and the request is sent to that
    parsed URL, so the two parsers cannot disagree about the destination
    (backslashes, `%2f@` tricks). The token endpoint is checked
    immediately before the client secret is attached.
  - **Redirects:** the client is built with `redirect::Policy::none()`
    (as before), and a 3xx answer from the token endpoint or any GET is
    now an explicit error, so no credential follows a redirect anywhere.
- Tests (`oidc::tests`, `oidc::client::tests`): an http token endpoint on a
  non-loopback host, a token endpoint on another host, user info in
  issuer/endpoint URLs, URLs that two parsers might read differently, and
  a fake provider (a local TCP server) whose token endpoint answers 307 to
  another host: the exchange fails and the other host receives nothing.
- **Rejected:** comparing whole origins including the port (some providers
  serve the token endpoint on the same host but a different port);
  following same-host redirects (no provider needs it for these
  endpoints, and it would re-send the secret).

#### Not done
- UserInfo endpoint, logout propagation (front/back-channel), `private_key_jwt`,
  `form_post`, per-provider allowed email domains, mapping provider groups
  to roles, setting a first password from the profile page (a reset link
  does it).

### Payments and Commerce

#### `payments` is a feature of its own crate, PostgreSQL only, in no preset
- **Decision:** new crate `engine-payments`, engine-cli feature
  `payments = ["auth", "jobs", ...]` (the spec's dependencies) plus core's
  marker. `jobs` needs Postgres, so payments does too: `Payments::new`
  refuses SQLite with `engine_db::postgres_only("payments")`, and a SQLite
  site with `[payments]` is refused at start (build, dev and serve). Its
  statements are `{ postgres }` only; the catalogue test's second check
  accepts `engine_payments::` next to `engine_jobs::`. Not in `app`: a
  shop is a deliberate choice, and the fake provider and webhook routes
  should not appear in every app build. `check-features.sh` gains
  `payments`, `payments,content`, `payments,admin,db-sqlite` and
  `app,payments`.
- **Rejected:** putting it in `app` (every app binary would carry a
  checkout and a webhook endpoint); a SQLite path without jobs (applying
  events inline in the webhook request would lose the retry and lease
  guarantees the spec asks jobs for).

#### Provider trait, Stripe Checkout Sessions, and a fake provider
- **Decision:** `Provider { name, create_checkout, parse_webhook, as_any }`;
  events are normalised to `paid | failed | expired | cancelled |
  refunded` with amount, currency and order/session/payment ids. The
  shared code (webhook endpoint, replay guard, job, state machine) never
  sees provider formats. **Stripe** (the Ingotyard spec names no provider;
  Stripe is the common default) via Checkout Sessions, form-encoded with
  `price_data` lines from the engine's prices, `client_reference_id` +
  metadata (also on the PaymentIntent, for refunds), `Idempotency-Key:
  checkout-<order>`; keys only from `ENGINE_STRIPE_SECRET_KEY` /
  `ENGINE_STRIPE_WEBHOOK_SECRET`, `Debug` redacted, reqwest errors
  stripped of URLs. Tested against an in-process axum mock on an ephemeral
  127.0.0.1 port and recorded event fixtures; the API address cannot be
  configured at all (see "The secret key only goes to api.stripe.com").
- **Signatures:** one implementation of the Stripe scheme (`t=`, any of
  several `v1=` HMAC-SHA256 over `t.body`, constant-time, tolerance both
  ways, default 300 s); the fake provider uses the same function with its
  own header (`Hammerwright-Signature`).
- **Rejected:** a provider-agnostic crate such as `async-stripe` (a very
  large generated dependency for one endpoint and one webhook parser);
  PayPal or Mollie first (no spec preference; Stripe's scheme is the one
  most others copy).

#### The secret key only goes to `api.stripe.com` (security review rule)
- **Decision:** a credential is never attached to a configurable URL
  without checks. `StripeConfig` has no address field; `Stripe::new` always
  uses `https://api.stripe.com`, and the URL is parsed and checked when the
  provider is built and again before each request: scheme `https`, host
  exactly `api.stripe.com` (so `api.stripe.com.evil.test` and
  `api.stripe.com@evil.test` fail), default port, no user name or
  password, no path, query or fragment. The mock-server override is a
  `#[cfg(test)]` constructor (`Stripe::with_mock`) that additionally
  accepts plain `http` to a loopback address only; neither `site.toml` nor
  any environment variable can reach it, so the adapter's mock tests moved
  from `tests/` into a unit-test module. The client carrying the key uses
  `redirect::Policy::none()`, and a 3xx answer is an error (the key is
  never re-sent elsewhere). The checkout URL Stripe returns, which the
  buyer is sent to, must be `https` (loopback `http` in tests).
- **Outbound callbacks:** payments makes none that carry a signature or
  secret. The fake provider signs its events and hands them to the webhook
  handling in process (no HTTP); success and cancel URLs carry no secret
  and are built from `ENGINE_PUBLIC_URL` / `[site] base_url`.
- **Tests:** refusals for a non-Stripe host, look-alike hosts, `http` to
  Stripe and to non-loopback hosts (also with the test opt-in), user info,
  other ports and paths; a 307 from the mock is not followed (the target
  records no request); an `http` checkout URL is refused.
- **Rejected:** an `ENGINE_STRIPE_API_BASE` variable for staging mocks (a
  deployment variable that redirects the live key is exactly what the rule
  forbids); following redirects only to the same host (no legitimate
  Stripe API call redirects).

#### The fake provider is guarded by an environment variable
- **Decision:** `provider = "fake"` only starts with `ENGINE_PAYMENTS_FAKE=1`
  in the environment; `engine serve` then warns at start and its pages say
  "Test payments". Its routes (`/_engine/payments/fake/checkout/<id>/` and
  `/deliveries/<id>/`) exist only while it is the configured provider. Its
  events are signed and go through `Payments::receive`, the same function
  the HTTP webhook calls (in process, so no loopback HTTP or public URL is
  needed). Deliveries (raw body + header) are kept in memory and listed as
  JSON so a replay can be done by hand. Signing secret random per process
  (`ENGINE_PAYMENTS_FAKE_SECRET` to fix it).
- **Why:** a `site.toml` is committed and deployed; a setting in it alone
  could ship a shop that "accepts" every payment. Production environments
  do not set the variable, so a forgotten `fake` fails loudly at start.
- **Rejected:** guarding on `base_url` being https or non-localhost (staging
  sites are https too, and the check would be guesswork); debug builds
  only (tests and the example run release builds too); delivering the
  fake webhook over loopback HTTP (needs a reachable own address behind
  proxies; the in-process call exercises the same verification).

#### Carts belong to accounts; checkout needs sign-in
- **Decision:** the cart is `engine_cart_lines(user_id, product, quantity)`
  (ids and quantities only, ≤ 50 lines, ≤ 99 each); shop posts from
  visitors who are not signed in redirect to sign-in. Orders belong to the
  account, which is what order history and the spec's `auth` dependency
  need.
- **Why:** no second anonymous cart cookie, no cart merging on sign-in, and
  CSRF is always the session's token. Product pages can stay published:
  anonymous visitors see "Sign in to buy"; signed-in visitors get every
  page per request (existing rule), so the add-to-cart form with their
  token appears without making shop pages `request` routes.
- **Rejected for now:** guest checkout (a cart cookie, an email field and
  order lookup by link): a later step if shops need it.

#### Products: a content type when `content` is compiled in, else a file
- **Decision:** `[payments] product_type = "<type>"` makes a content type
  the catalogue (published items only; integer `price` in minor units,
  title field as name, optional `summary`, `image`, `image_alt`,
  `available`), which gives admin editing, revisions and published product
  pages for free. Without it, `products.toml` (`products_file`) is read at
  start. The catalogue is a trait in `engine-payments`; the content adapter
  lives in engine-cli, so the crate does not depend on `engine-content` and
  `payments` still needs only `auth` + `jobs`. Content listings record
  `c:<type>` / `i:<type>:<id>`, so published grids follow product edits.
  One currency per shop (`[payments] currency`).
- **Rejected:** a payments-owned products table with its own admin
  screens (duplicates content editing); requiring `content` (against the
  spec's dependency list); per-product currencies (multi-currency pricing
  is a pricing policy, not a field).

#### Money is integer minor units end to end
- `i64` minor units in the catalogue, cart, orders (`bigint`), provider
  requests and events; checked multiplication and sums; formatting by ISO
  4217 exponent (JPY 0, GBP 2, KWD 3, a table of the exceptions) with
  symbols for GBP/USD/EUR/JPY and the code otherwise. Order lines copy
  name and price at checkout (`CHECK (amount = unit_amount * quantity)`).

#### Webhooks: verify, store with a unique event id, queue in one transaction
- **Decision:** the endpoint verifies the signature on the raw body first
  (400, nothing stored, reason logged), then inserts the event with
  `ON CONFLICT (provider, event_id) DO NOTHING` and enqueues
  `payments.apply` with `Jobs::enqueue_in` in the same transaction. A
  duplicate is a 200 no-op. Genuine events of other types are acknowledged
  and not stored.
- **Why:** answering fast keeps providers from retrying; storing and
  queuing together means an accepted event is never lost or applied
  without a record; the unique id plus the timestamp tolerance is the
  replay guard.

#### Order state machine applied by the job, with locks and version checks
- **Decision:** `pending → paid | failed | expired | cancelled | flagged`,
  `paid → refunded`; the same state again is a no-op; anything else is
  refused (event kept as `refused` with the reason, logged, order
  untouched). `paid` needs the event's amount and currency to equal the
  order's, otherwise the order becomes `flagged` (needs a person; never
  paid by mistake). Only full refunds change an order. The job locks the
  event row (`FOR UPDATE`), skips events no longer `received` (at-least-once
  delivery), and updates the order with `WHERE version = $read`; a
  conflict rolls back and the job retries. Paying clears the buyer's cart.
- **Rejected:** applying events inside the webhook request (a slow or
  failing database would make the provider retry into a half-applied
  state); `flagged` as a side flag on `pending` (a later correct event
  could then pay an order whose money was already wrong).

#### Checkout idempotency
- The checkout form carries a fresh random key (`shop_cart().checkout_key`);
  `UNIQUE (user_id, idempotency_key)` makes a second post of the same form
  find the same order (and its checkout URL); the provider gets
  `checkout-<order id>` as its idempotency key. A provider error marks the
  pending order `failed` with the reason and sends the buyer back with a
  notice; nothing was charged.

#### Commerce components
- `product_card`, `product_grid`, `cart`, `checkout_summary`,
  `order_history` in `engine-payments/site-templates/components/`, provided
  through `SiteExtension::template_dirs`, overridable by the site. One
  template each, arguments documented at the top of the file (ready for a
  manifest/versioning convention). Semantic HTML only (no classes beyond
  the existing `outline` button style, no colours): tables with captions
  and scoped headers, labelled quantity inputs, `aria-describedby` tying
  buttons to their product, `role="status"`/`role="alert"` regions for
  the post-redirect notices (`?shop=added` etc.), `<data value>` for
  amounts. Functions: `shop_products`, `shop_product`, `shop_cart`,
  `shop_orders`, `shop_order`, `money` (also a filter), global `shop`.
  Personal functions read `user` from the context, so shared fragments
  (which never get `user`) cannot show anyone's cart.

#### Admin orders screen
- Read-only `/admin/orders/` (administrators): counts per state (flagged
  first when any), paging, and an order's lines, buyer, provider ids and
  events with their results. Behind engine-admin's new `payments` feature
  (`engine-admin?/payments`). Refunds are made at the provider; its webhook
  updates the order.

#### Not done
- Guest checkout; partial refunds as a state; shipping, tax and discounts;
  stock levels; emails on payment (the `mail` hook is there: the job could
  send a receipt); other providers; S3-hosted product images (products use
  `image` paths/URLs).

#### Room for donations and bank debits (owner's "Payments and donations")
- **Decision:** v0.6 keeps its scope (provider trait, Stripe, fake
  provider), but the model no longer precludes what the spec's new
  "Payments and donations" section describes: events carry an optional
  order (they already did), and an event that matches no order is stored
  as `unmatched` instead of `refused`, so a later record type (donations,
  which arrive by webhook with no order made first) can claim it; orders
  and events gain `processing` (a bank debit submitted, waiting to settle;
  Stripe's `checkout.session.completed` with `payment_status = unpaid`)
  and `returned` (a bank debit came back after it was submitted or paid).
  Migration `payments/0002_settlement` widens the CHECK constraints.
- **Not built:** donations as a record type, other gateways (PayPal,
  Givebutter, Anedot), subscriptions, tickets (v0.9 in the roadmap).
- **Rejected:** a generic "payment record" table now (its shape depends on
  the donation fields, which are a later milestone's decision).

### Component library

#### The Tag stack covers tabs and the mobile menu: no custom element for them
- **Decision:** checked TagAction 0.2.0's source before writing scripts. It
  already implements the ARIA tabs pattern (`role="tablist"`/`tab`/
  `tabpanel`, roving `tabindex`, arrow keys, Home/End, `hidden="until-found"`
  so find-in-page and `#panel` links select a tab), disclosure dropdowns in
  the header nav (`<li><details>`: Escape, click outside, arrow keys),
  popover menus (arrow keys, close on link), and file inputs (file list,
  thumbnails, drag and drop). TagBrush 2.0.1 styles the phone menu (a
  native `popover` directly in the header's nav: links in the bar on wide
  screens, behind the button on phones) and the tab row. So `tabs`,
  `menu`, `mobile_menu` and `file_upload` emit exactly that markup and ship
  no script.
- **Mobile menu = native popover**, not a `button[aria-expanded]`
  disclosure: it needs no JavaScript at all (open, Escape, light dismiss
  and focus order are native; browsers expose the invoker's expanded
  state), browsers without popover show the links, and it is the pattern
  TagBrush lays out. A TagAction `aria-expanded` dropdown would hide the
  links on wide screens too.
- **Known limit, logged:** without JavaScript the tab buttons do nothing;
  all panels show one after another (TagAction's documented fallback), so
  no content is lost.
- **Rejected:** `<hammerwright-tabs>`/`<hammerwright-menu>` custom elements
  (duplicating TagAction, against "custom elements only for what the Tag
  stack doesn't cover"); a CSS-only `:target` tab hack (breaks history and
  the ARIA pattern).

#### One component script: `video_embed`'s click-to-load player
- **Decision:** the only behaviour the Tag stack lacks is loading a
  third-party player on request. `video_embed` renders a plain `<iframe>`
  (lazy, titled, `youtube-nocookie.com` / Vimeo `dnt=1`) by default, so it
  needs no script; with `consent=true` it renders a link to the video inside
  `<hammerwright-video>`, whose module adds a Play button that swaps in the
  player and focuses it. No request goes to the provider before Play.
- **Rejected:** a facade by default (a link instead of a video without
  JavaScript); embedding any URL unchecked (only `https://` players and
  site-relative video files; IDs are validated).

#### Component assets: content-hashed files, emitted by the template, deduplicated per page
- **Decision:** a manifest names its assets (`script = "x"`, `style = "y"`;
  files `components/x.js`, `y.css` next to the templates, embedded).
  `engine build` writes every compiled component's assets to
  `/_engine/components/<name>-<fnv32>.<ext>` with the other engine assets.
  The template prints them with `{{ component_assets("name") }}` exactly
  when the page needs them (so `video_embed` only with `consent`); after
  rendering a page the engine drops repeated identical tags
  (`components::dedup_assets`, in every render path of `Renderer`). Module
  scripts and stylesheet links, no inline code: strict CSP works.
- **Why emitted inline, not collected into `<head>`:** fragments of request
  pages are cached; a collector would have to store assets with each
  fragment and could lose a script when a cached fragment is reused on a
  page that did not otherwise need it. Inline tags travel with the markup;
  module scripts are deferred anyway and `<link rel=stylesheet>` is valid
  in the body. Dedup is cosmetic (browsers run a module once per URL).
- **Content hash, not the component version, in the name:** several
  components share one stylesheet (`layout`), and a hash changes exactly
  when the bytes change. FNV-1a, so names are stable across Rust versions.
- **Rejected:** one global component stylesheet in `base.html` (every page
  pays for it, and sites with their own `base.html` would lose it); inline
  `<style>`/`style=""` (blocked by a strict CSP; TagBrush's own docs use
  `style="--grid-min-column"`, the `grid` component uses `data-min`).

#### Layout CSS only where TagBrush has nothing
- `grid` and `container` are TagBrush's `.grid` and `.container`; `divider`
  is `<hr>`; `section` uses TagBrush's bands (`data-theme`). A small
  `layout.css` adds `stack`, `columns` ratios, `spacer` sizes, the grid's
  `data-min` and the reading-width container: only TagBrush length
  properties (`--spacing-*`, `--grid-gap`, `--reading-width`), no colours,
  in `@layer hammerwright-components` so a site's CSS wins.

#### Manifests: one TOML per component, embedded, the future block type
- **Decision:** every component (all 52, including the existing ones and
  the feature crates' Listings, Forms, Accounts and App UI) has
  `components/<name>.toml`: `label`, `version`, `group`, `features`,
  `description`, `script`/`style`, `reads` (page context it uses), typed
  `[[args]]` (types aligned with content field types plus `html`, `list`,
  `object`, `page`, `any`; `items`/`fields` for lists), `[editor]` (`icon`,
  `thumbnail`, `layout` rows, `slots`, `hidden`) and an `[example]`. A test
  checks every template has a valid manifest and every example renders.
  Sites may add `templates/components/<name>.toml` for their own
  components. `components::Catalogue` loads them for a build (the feature
  crates' folders it is given, core's last, then the site's).
- **Exposed as data:** `engine components [--json]` (no database needed:
  the CLI lists the compiled feature crates' component folders) and, with
  `admin`, `GET /admin/api/components` / `GET /admin/api/tokens` (signed-in
  users with admin rights; JSON 401/403, never a redirect; computed at
  start). Tokens come with their custom property and kind (`color`, `font`,
  `length`, `number`, `background`) for the editor's guardrails.
- `component(name, args, **kwargs)` now takes a map of arguments too (a
  block, an example); names starting with `_` are partials (`_nav.html`,
  the menu list shared by `menu`, `mobile_menu` and `header`).
- **Rejected:** manifests in Rust code (not editable by theme authors, and
  not the shape a site's own components can use); JSON Schema (heavier,
  and TOML is the project's config language).

#### A block type may name a component
- **Decision:** `types/blocks/<name>.toml` takes `component = "quote"`;
  `render_block` uses `templates/blocks/<name>.html` when the site has one
  and the component otherwise, with the block's fields as arguments.
  `Registry::load` checks the component exists and, for a built-in one the
  site does not override, that every field is one of its arguments. It
  fits cleanly because blocks and component arguments are both flat field
  maps; the admin's block forms are unchanged.
- **Rejected:** deriving the block's fields from the manifest (type files
  stay the single source of content schema and migrations; the visual
  editor milestone can revisit it).

#### Versioning policy
- Each component has its own SemVer version (all 1.0.0 in 0.6): patch for
  fixes keeping structure and arguments, minor for additions that keep
  existing pages the same, major for any change to elements, nesting,
  attributes, ids, arguments or defaults a site may rely on. Majors only in
  a release marked breaking (0.x: a new minor; from 1.0: a new major), each
  with an upgrade note in `docs/content/docs/components.md`, which records
  the 0.5 → 0.6 changes to `header` (now built on `mobile_menu`, visible
  "Menu" text, `aria-label="Main"`).

#### Docs gallery: live core groups, generated static examples for gated groups
- **Decision:** the docs are built by the default static engine. The
  gallery renders every core component live from its manifest example
  (`component_catalogue()`); the Listings, Forms, Accounts, App UI (and
  later Commerce) groups are included from `docs/templates/gallery/<group>.html`,
  generated by `crates/engine-cli/tests/gallery.rs` with the real
  templates and extensions of an all-features build (sample data in place
  of the database, the forms' time-trap stamp scrubbed). The test fails
  when a file is stale (`HAMMERWRIGHT_UPDATE_GALLERY=1` regenerates). Sample
  forms for the examples live in `docs/forms/` (unused by the static
  build).
- **Rejected:** building the docs with an app engine in CI (request-only
  components still could not render in build mode, and the docs would need
  a database); hand-written static examples (they drift from the
  templates).

#### Accessibility tooling: `scripts/check-a11y.sh`
- Builds an `app` engine, copies each site into `target/a11y-work`, builds
  it (SQLite for database sites), runs TagCheck (`engine check`) on the
  output, serves it and runs axe-core 4.14 through Playwright 1.61.1
  (headless Chromium shell, installed into `target/a11y-tools`) on every
  page in light and dark schemes at 1280 and 390 px wide, against WCAG
  2.0/2.1/2.2 A and AA. The cms example's admin is crawled signed in (a
  throwaway account) and its server HTML is also given to TagCheck. Sites
  are lines in `SITES` (`name folder static|db|db+admin`), so starter
  themes are one line each.
- **small-app on SQLite** cannot run `engine serve` (it asks for mail and
  jobs, Postgres-only), so its built pages are checked and its request
  pages are covered through the same components in the gallery.

#### Found by the accessibility run: browsers could not sign in (engine-auth)
- **Finding:** driving the admin with a real browser (Playwright Chromium)
  for axe, every sign-in failed with "Form expired". Engine pages sent
  `Referrer-Policy: no-referrer`; under that policy browsers send
  `Origin: null` with a form POST, and the CSRF origin check
  (`web::same_origin`) refuses a `null` origin. The end-to-end tests use an
  HTTP client that sends no `Origin`, so they never saw it.
- **Decision:** `Referrer-Policy: same-origin` on engine pages: same-origin
  posts carry their real origin, and no address (with a reset token) is
  sent to other sites. The origin check stays strict (`null` refused).
- **Rejected:** accepting `Origin: null` (that is also what sandboxed and
  some cross-site contexts send).

### Benchmark results for 0.6, and why some runs stall
- **Builds (0.5 → 0.6, same day, same machine, one core):** 1000 articles
  on PostgreSQL 14.9 s → 2.3 s typical, SQLite 9.3 s → 1.8 s, Markdown
  files 0.7 s (Astro 6.4–7.4 s). Four cores: 2.1 s, 1.6 s, 0.5 s. Stock
  and tuned PostgreSQL and the Unix socket are within the noise for this
  test (`bench/results/pg-before.json`, `pg-after.json`).
- **Why one run in three took about twice as long:** not the engine. During
  slow runs the build used under 5 % of its core and waited on the disk;
  the host's file system was being resized (`ext4lazyinit`, I/O pressure
  25–50 %, `pg_test_fsync` 61 ms per `fdatasync`). 0.5's build committed
  each search document separately (over a thousand `fsync`s), so it
  stalled more and longer; 0.6 commits a handful of times. The same disk
  made PostgreSQL's edit-to-published about a second in the 0.6 full run
  (140 ms in 0.5's run on a quiet disk); reported as measured.
- **Rejected:** dropping slow runs or re-running until quiet (all runs are
  published, with the reason).

### Ruby on Rails in the benchmark (owner request)
- **Decision:** a fifth target, `wrought-bench-rails`: Ruby 4.0.10 and
  Rails 8.1.4.1 (the current stable releases, 2026-11-26), an application
  made by `rails new --database=postgresql` with the generator's defaults
  except the parts the benchmark does not use (JavaScript/Hotwire, Action
  Mailer/Mailbox/Text/Cable, Active Storage, Kamal/Thruster/CI/RuboCop/
  Brakeman, tests), PostgreSQL 17.12 in its own container, production
  mode (`RAILS_ENV=production`, eager loading, `assets:precompile`), Puma
  with Rails' generated `config/puma.rb` (3 threads, no forked workers:
  the default for one core), Rails' default log level (info). Same CPU and
  memory caps and core pinning as every other application, the same 200
  generated articles (`bench:seed` reads the same JSON file), the same page
  shapes (home with the latest three, a list paginated by ten, article page
  with author, topics and three related articles, topic pages, search).
- **Two configurations, both measured:** (a) plain: every view rendered on
  each request; (b) Rails caching: fragment caching with the standard
  `cache` helper and Russian-doll keys (`updated_at`, `touch: true` on the
  associations) in Rails 8's default cache store, Solid Cache (in
  PostgreSQL), plus `fresh_when` conditional GETs. `actionpack-page_caching`
  (full-page caching) is an extracted gem, no longer part of Rails, and
  Rack::Cache is not in Rails' defaults, so neither is used.
- **Only two changes to the generated production config,** in
  `config/initializers/bench.rb`: `force_ssl` off and the host allow-list
  cleared, because every system runs over plain HTTP on loopback.
- **Search:** PostgreSQL full text, written the way PostgreSQL's docs
  describe (a GIN index on the same `to_tsvector` expression the query
  uses, `websearch_to_tsquery`), not a gem.
- **Not applicable:** the 1000-article cold build (Rails has no static
  build). Edit to published is measured like WordPress and Drupal (a
  token-protected JSON update, then poll the public page): in both
  configurations the change is visible on the next request (the cache
  keys change with `updated_at`), so the number is "time until an edit is
  visible", labelled as such.
- **Also recorded for every server:** cold start (restart the container,
  time until a page answers) and memory idle and under load (sampled while
  the load runs) for Rails; memory after the load runs for all.
- **Rejected:** hand-tuning (more Puma threads or workers, a Redis or
  memory cache store, YJIT flags beyond the Ruby default): the benchmark
  compares systems as a competent developer ships them by default, as
  for WordPress and Drupal.

### For the visual editor (v0.7): what is in place
- **Block trees as JSON with the version check:** `GET
  /admin/api/items/{type}/{id}/` (stored fields, `version`, which block
  fields the user may write, the preview URL) and `PUT
  /admin/api/items/{type}/{id}/blocks/{field}/` with `{"version",
  "blocks"}` (409 with `current_version` on a stale version), behind the
  shared admin gate, CSRF header and per-field rights.
- **Block types = type file + template + editor hints:** every built-in
  component has a manifest (`components/<name>.toml`: version, group,
  required features, typed arguments, `[editor]` icon/slots, an example);
  a site block type can say `component = "<name>"` to render through one;
  the catalogue is `GET /admin/api/components` and `engine components
  --json`.
- **Design tokens as data:** `GET /admin/api/tokens` (the site's
  `[ui.tokens]`, their TagBrush properties and defaults).
- **Draft preview rendered by the engine:** `/admin/content/{type}/{id}/preview/`
  (workflow feature) renders the draft with the site's own templates,
  never cached, `noindex`.
- **Not there yet:** an endpoint that renders one block or a whole draft
  from posted JSON without saving (the editor's live preview will want
  it), per-block ids for click-to-edit mapping, and media picking over
  JSON.

## v0.7 "visual editor" (2026-11-26)

### Svelte 5 for the shell, Tiptap 3 for rich text
- **Decision:** the editor is TypeScript with Svelte 5 (runes) and Tiptap 3
  (ProseMirror) with `@tiptap/markdown`, built by Vite into one ES module
  and one stylesheet.
- **Why Svelte over Lit:** Svelte compiles to plain DOM in the light DOM,
  so the admin's TagBrush styles, focus rings and colour schemes apply
  without restyling inside shadow roots; its compiler checks accessibility
  (`svelte-check --fail-on-warnings` is part of the build and caught a
  focusable iframe); the runtime is small and there is no `eval`, so the
  admin's strict CSP is unchanged. Lit's web components would fit the
  project's custom-element habit, but shadow DOM fights a classless
  stylesheet, and the editor is one page, not a reusable widget.
- **Rich text stores Markdown:** `markdown` fields stay Markdown (the stored
  form every other path renders and sanitises), so Tiptap reads and writes
  Markdown and offers only what Markdown and the sanitiser keep (headings
  2-4, emphasis, code, links, lists, quotes). Markdown it could not keep
  (raw HTML, tables, images, footnotes) opens as Markdown text so nothing
  is lost; every field can switch to text.
- **Packages pinned to releases at least two weeks old** (svelte 5.57.3,
  vite 8.3.8, @tiptap/* 3.33.1, typescript 5.9.3 for svelte-check), exact
  versions with a lock file, installed with `--ignore-scripts`. The bundle
  is about 530 kB (170 kB gzipped), served from the admin's origin as an
  immutable file named by its content hash; only the editor page loads it.
- **Rejected:** Lit (above); a home-made contenteditable (Tiptap is the
  spec's choice and does lists, marks and undo properly); storing HTML from
  Tiptap (a second stored format beside Markdown, and the sanitiser would
  then decide what editors meant).

### The bundle is committed; CI and releases rebuild and compare it
- **Decision:** `scripts/build-editor.sh` builds `editor/` into
  `crates/engine-admin/editor-dist/` (module, stylesheet, the licences of
  every bundled package), which is committed and embedded with
  `include_bytes!`. `--check` rebuilds into a temporary folder and fails if
  it differs (the build is reproducible: verified byte for byte). CI runs it
  in its own job, a "no node" job builds the `cms` engine with Node removed
  from `PATH`, and `scripts/release.sh` runs the check before building (a
  dry run without npm only warns).
- **Why:** the spec wants the editor built at release time and a site never
  to need Node; a clean checkout must build without Node too. Building in
  `build.rs` would make Node a build dependency. Committing the output and
  proving it is the build of the committed sources gives both.
- `build.rs` in engine-admin names the files by an FNV hash of their
  content (`editor-<hash>.mjs`), since `/_engine/ui/` serves immutable
  files; `.mjs` assets are modules only their page loads (not added to
  every admin page like htmx).
- **Rejected:** building in `build.rs` (Node at compile time); downloading
  a prebuilt bundle (network at build time, and a supply-chain step);
  gating the feature on a Node build (a clean checkout of `cms` would fail).

### Live preview: validate like a save, render like a page, show in a frame
- **Decision:** `POST /admin/api/items/{type}/{id}/preview/` takes the
  unsaved block fields, runs them through `Store::validate_changes` (the
  exact validation `update` runs: block types, unknown keys, required
  values, URL schemes, token names, ids), overlays them on the stored item
  and renders it through the same `Preview` renderer as the workflow
  preview (the site's own item template, `request` mode, fragments never
  cached, nothing written). The HTML is kept in memory per user, item and
  editor tab (64 at most, 30 minutes) and shown by `GET
  /admin/editor/{type}/{id}/frame/` in a same-origin iframe; two iframes
  swap when the new page has loaded, keeping the scroll position.
- **Security:** both routes are behind `Admin::gate` (and the route
  enumeration test, which now also asserts they are found); the POST needs
  the CSRF header, the edit right and write access to each field. The
  sanitising is not a second implementation: values are stored-form JSON
  and pass through `item_value` like a published page (Markdown through
  ammonia, everything else escaped; `| safe` stays banned). The server
  fetches nothing for a preview, so no SSRF. The frame has its own CSP:
  `frame-ancestors 'self'`, `script-src 'self'`, `form-action 'none'`,
  `base-uri 'none'`, `object-src 'none'`; `no-store`, `noindex`. Tests post
  `<script>`, `javascript:` links, markup in text, colours that are not
  tokens and bad ids.
- **Why a frame URL, not `srcdoc` or `document.write`:** a navigated frame
  gets the response's own headers (CSP), scripts run as on the real page,
  and relative URLs resolve normally.
- **Block markers:** with `block_markers` in the render context (only the
  editor's frame), `render_block` wraps each block in
  `<!--hammerwright-block:ID-->` comments. Comments, not wrapper elements, so
  the markup and layout are exactly what ships; ids are checked
  (`[A-Za-z0-9_-]{1,40}`) so a comment cannot be closed early. The editor
  marks the elements between the comments for click-to-edit and drag.
- **Rejected:** rendering in the browser (the preview would not be the
  engine's output); replacing `<main>` with fetched HTML (scripts and
  custom elements would not re-run).

### Stable block ids, assigned by the store
- **Decision:** every block in a tree has `id`. `value::validate` keeps a
  valid unique id, and gives a missing, duplicate (a copy) or pre-0.7 one
  the first free `b<n>`: deterministic, so validating twice is a no-op. The
  editor makes random ids for new blocks; the admin form carries ids in a
  hidden input. `id` was already a reserved field name, so no block field
  can clash. A component drawing a block does not get it as its own `id`
  argument (an anchor). Search does not index it.
- **Rejected:** random ids in the store (validation would not be a pure
  function); ids by position (moving a block would change it).

### Design guardrails: `token` fields hold token names
- **Decision:** a new field type `token` with `token = "color" |
  "background" | "font" | "spacing"` (and optional `options` to narrow it).
  Values are names from `engine_core::ui::TOKEN_CHOICES`, checked on every
  save path. Templates print them as `data-color`, `data-background`,
  `data-font` or `data-padding`; `components/tokens.css` (a hashed
  component asset) maps those onto the token custom properties, and
  `render_block` adds it for blocks with token fields (`token_assets()`
  elsewhere). The editor shows swatches with the site's real values, read
  from the preview frame's computed style.
- **Why:** the spec says styling options come only from the design tokens.
  Names in data attributes need no inline style, so the strict CSP holds,
  and the site's `[ui.tokens]` stay the one place values live. Background
  choices are limited to surfaces text stays readable on; `primary` also
  switches text and links to `on_primary`.
- **Rejected:** colour pickers or free CSS values (break designs and need
  inline styles); generated classes per value (a second naming scheme).

### Block types from manifests; editor hints on block files
- **Decision:** a block type file may have `description`, `[editor]` (the
  manifest's hints: icon, thumbnail, layout) and field `default`s; one that
  names a component and has no `[[fields]]` takes them from the manifest
  (arguments a block field can hold; `html`, lists and reserved names left
  out, an error if such an argument is required). The item JSON lists each
  block field's allowed types with fields and merged hints, which is all
  the editor reads: a new block type or component appears without editor
  changes. This revisits the 0.6 decision "type files stay the single
  source": they still are for blocks that list fields.
- The `markdown` filter now passes engine-made safe HTML through: a
  block's Markdown field reaches a component as sanitised HTML, which
  `rich_text` printed as text.

### `visual-editor` in the `cms` preset
- Like `roles`, `search` and `s3` before it, it joins `cms` (and so `app`),
  because release binaries are built from the presets and the spec wants
  the editor in the binary. Off, nothing of it is compiled
  (`scripts/check-features.sh` greps an admin build for the bundle and the
  editor page; that check caught the page's template, which now lives in
  its own folder embedded only with the feature). Size: the release `cms`
  binary is 26,001,008 bytes with the editor and 25,176,688 without
  (+824,320 bytes, 3.3 %: the bundle, its licences and the Rust side). The
  draft renderer (`Preview`) moved to `engine_admin::preview`, compiled
  with `workflow` or `visual-editor`.

### Cold-start test failure: a fixed port in the ephemeral range
- **Found:** reproduced from a cold start (all `wrought-test-*` containers,
  volumes and networks removed, then the SQLite script, then the Postgres
  script, three rounds on a clean export of 0.6): one of six script runs
  failed, the OIDC end-to-end test: `cannot listen on 127.0.0.1:59112:
  Address already in use`. The test must use a port registered at Dex
  (59111 on Postgres, 59112 on SQLite), and those lie inside the kernel's
  ephemeral range (32768-60999 here), from which every outgoing connection
  and every `bind(0)` takes its local port. The suites open thousands of
  connections (to PostgreSQL, to test servers on `free_port()`, to Dex), so
  now and then one held the test's port at the moment it bound. Later runs
  pass for the same reason they usually do: it is a matter of chance.
- **Fix:** the redirect URIs and the test now use 31111-31114 (Postgres)
  and 31115-31119 (SQLite), below the ephemeral range, taking the first
  that is free. **Guard:** `common::fixed_port` refuses (panics on) any
  fixed test port inside `/proc/sys/net/ipv4/ip_local_port_range`, so a
  future fixed port in that range fails every run, not one in fifty.
- **Same race in the check scripts (2026-12-09):** `check-a11y.sh` failed on
  CI when `engine serve` could not bind 59310. Every fixed port a check
  script starts the engine or Caddy on moved from 58xxx/59xxx to 28xxx/29xxx
  (59310 is now 29310); the `HAMMERWRIGHT_*_PORT` overrides are unchanged.
- **Not proven:** the owner's failing run (exit 1 from the Postgres script)
  left no log. Exit 1, not cargo's 101, points at the script's own steps
  (container start); those did not fail in the reproduction. The port race
  is the one cold-start failure found and is fixed; the container ports
  (55432, 51025, 58025, 59000, 59110) are also in the ephemeral range and
  could in principle collide at `compose up`, which fails loudly.
- **Also:** the scripts start every test container through `compose_up`
  (scripts/lib.sh), which on failure prints the container state and logs
  and retries twice, so a slow health check on a cold, loaded machine no
  longer ends the run with a bare exit 1, and a real failure says why.

## v0.8 "small host", first steps (2026-11-26)

### The intermittent build stall: the disk's sync, and a build that waited for it
- **Symptom:** the 1000-article build on PostgreSQL took either about
  2.1–2.8 s or 9.2–11.4 s (two of three runs in the published 0.7 results),
  with nothing in between; SQLite had the same shape.
- **Method:** `engine build --timings` (new) prints the time of every
  phase. The build was run 50 times on a fresh database against the test
  PostgreSQL, with `pg_stat_activity` sampled every 50 ms and, independently
  of PostgreSQL and the engine, a probe writing 8 KiB and `fdatasync`ing it
  every 200 ms on the same file system (`bench/run.sh stall` does the same
  in the benchmark stack).
- **Finding:** 11 of 50 builds stalled, by 7–14 s, and the whole delay was
  in one phase, *search index* (9–10 s instead of 1.9 s); twice also *tag
  index* (7–8 s instead of 0.3 s). During every stall the build's backend
  waited on `LWLock:WALWrite` while PostgreSQL's WAL writer sat in
  `IO:WalSync`, i.e. in `fdatasync` of the WAL. Rewriting the search index
  (1000 documents with their `tsvector` and GIN entries in a logged table)
  produced more WAL than PostgreSQL's WAL buffers hold, so the build had to
  wait for the WAL writer's sync mid-transaction, then again at commit. The
  probe showed the cause of the length: on this machine (a VM; the disk is
  a "QEMU HARDDISK") an 8 KiB `fdatasync` has a median of 9–30 ms but takes
  2–8.6 s dozens of times an hour (56 syncs over 1 s in 20 minutes, max
  8.6 s), and the probe's slow syncs started and ended at the same moments
  as the build's waits (e.g. 22:45:16–22:45:24 in both). Not a timeout,
  not the pool, not the listener: any wait for a sync on this disk can take
  ~7–8 s, and the build waited for several.
- **Fix (engine):** (1) the PostgreSQL search index is an **unlogged
  table** (migration `search/0002_unlogged`): it is derived from the
  content, so it writes no WAL and never waits for a sync; a crash or
  failover empties unlogged tables, so `engine serve` refills it when it
  finds it empty, at start and once a minute (one `EXISTS` lookup), and
  `engine build` rebuilds it anyway. (2) A reindex is one statement with
  arrays and writes only documents that differ, so rebuilding a current
  index writes nothing. (3) The build's tag index commits with
  `synchronous_commit = off` for that one transaction: the pages it
  describes are written without fsync too (DECISIONS, v0.2), and the
  recovery after a crash is the same for both, `engine rebuild`. A build
  now waits for no disk sync at all. (4) The tag index no longer reads
  every page back from disk to hash it: the hash is taken at render time.
  SQLite was left as it was (it is to be removed).
- **Result (same machine, same harness, 30 builds each):** before min 2.76,
  median 2.98, max 16.9 s, 10 of 30 over 5 s (11 of 50 in all); after
  min 1.55, median 1.70, max 3.31 s, none over 5 s (one at 3.3 s, its search
  phase slow by 1.7 s while the disk probe showed 1–5 s syncs: likely the
  page cache throttling writes; not a sync wait). The disk was no quieter
  during the after runs (probe max 7.5 s).
- **Guard:** `postgres_reindex_writes_no_wal_and_skips_unchanged_documents`
  (engine-search) fails if any search relation is logged, if reindexing a
  current index rewrites a row, or if an emptied index is not refilled;
  `bench/run.sh stall` repeats the build and reports stalls; the cold
  builds in `bench/run.sh` now record each run's phases and the disk's sync
  latency beside it.
- **Rejected:** blaming the disk and stopping there (the engine was waiting
  for syncs it did not need); `synchronous_commit = off` for the search
  index alone (the WAL volume still filled the buffers and waited); making
  the tag index unlogged (an emptied tag index silently stops pages being
  re-rendered); dropping slow runs.

### Edit to published on PostgreSQL: ~1 s → ~0.1 s
- **Cause:** not the disk this time. In the example site every article
  page carries `c:article` (its "related articles"), so editing one
  article re-renders every article page: 233 pages for the 200-article
  benchmark site. The batch read the database once per lookup on every page
  (no snapshot outside `engine build`), wrote the edited page wherever it
  fell in path order, and recorded the index with three statements per page
  plus a second commit for the cursor: 1.9 s per batch, and the edited page
  appeared after 1.0–1.7 s (median 1.73 s over 15 edits). 0.5 measured
  140 ms because its per-page commits made each page appear progressively
  and its batch was ordered differently; the work was the same.
- **Fix:** the changed items' own pages are rendered first; a batch of more
  than 16 pages renders the rest from one content snapshot (as the build
  does; publish routes resolve from it too); the index entries and the
  cursor go in one transaction of three array statements. Batch 1.9 s →
  0.33 s; edit to published median 1.73 s → 106 ms (max 186 ms, 15 edits).
  Guard: the publish test checks the edited page is the first rendered.

### Pre-compressed publish output
- **What:** every text file the engine writes (html, css, js, svg, xml,
  feeds, json, txt, ...) of at least 512 bytes gets `.br` and `.gz` copies
  beside it, unless a copy would save under 5 %. Written by the build's
  render threads into the staging folder (so they arrive in the same swap),
  by every publish write, and removed with the file. Caddy serves them with
  `file_server { precompressed br gzip }` (shipped Caddyfiles; `encode` is
  kept only for responses proxied from the engine); `engine serve` serves
  them itself; the bucket target uploads them with `Content-Encoding`.
- **Levels by measurement** (the 1000-article build's 1,125 text files,
  6.3 MB, one core, rust-brotli 8 and flate2/zlib-rs): Brotli q1 38.0 % of
  the original in 86 ms, q4 34.2 % / 241 ms, **q5 32.2 % / 311 ms**, q6
  32.2 % / 374 ms, q7–q9 32.1 % / 0.8–4.3 s, q10 30.5 % / 5.6 s, q11 29.3 %
  / 13.3 s; gzip l1 39.8 % / 71 ms, **l6 35.4 % / 148 ms**, l9 35.4 % /
  151 ms. q5 and l6 are the knees: q11 would save 3 more points for 43
  times the time, on every edit.
- **Cost:** 1000 articles on PostgreSQL, one core, six builds each: total
  median 1.65 s without copies, 2.24 s with them and no previous output,
  1.65 s when the previous build's output is there (unchanged files'
  copies are hard-linked from it, not recompressed); four cores, cold:
  1.49 → 1.52 s (render and write 83 → 234 ms). Still well under Astro's
  6.4 s. Edit to published (200-article site, 15 edits): median 106 →
  109 ms. Sizes: all text 6.01 MB, Brotli copies 2.02 MB (33.7 %), gzip
  2.22 MB (37.0 %); an article page 4,588 → 1,753 bytes (br).
- **Never stale (the invariant):** a copy's bytes are written before its
  file's, and renamed into place before the file; a file that no longer
  gets a copy loses it before the new file goes live; delete removes the
  copies first. So after any complete write no copy is newer than its file
  and none belongs to an older version. `engine serve` additionally serves a
  copy only if it is a regular file (never a symlink) no newer than the
  file, so a write cut short falls back to the file; the next write of the
  file heals it. Copies are never served by their own names (404 in
  `engine serve` and the Caddyfiles). Caddy cannot check freshness; it
  relies on the write order.
- **Unchanged files are not rewritten:** a publish whose bytes equal the
  file on disk (and whose copies are in order) leaves it alone, so its
  modification time, and the ETag Caddy derives from it, stay stable; an
  edit that re-renders 233 pages rewrites only those that changed.
- **Headers:** `engine serve` sends a strong content-derived ETag (128 bits
  of the SHA-256 of the file's bytes; `-br` / `-gz` for a copy, so one per
  encoding), cached per (path, length, mtime, inode) in a map bounded by
  memory (1/1024 of it); `Vary: Accept-Encoding` on text files; `304` for a
  matching `If-None-Match`; `Cache-Control: no-cache` for HTML, feeds,
  sitemaps and other un-hashed documents. Hashed asset URLs, tag-derived
  ETags and surrogate keys are left for later, as asked.
- **Bucket:** `S3Target` and `engine build`'s sync upload both copies for
  every text file (made on the fly where the folder keeps none, as a CDN
  function cannot test whether a copy exists), with the file's type and
  caching and `Content-Encoding`; the buckets page gives a CloudFront
  Function that picks the copy by `Accept-Encoding`.
- **Workers:** the build compresses on its render threads (one per core);
  a publish batch writes the edited page at once and the rest in groups of
  64 on one thread per available CPU (`engine_core::resources`, which reads
  the affinity mask, a cgroup CPU quota and the cgroup memory limit).
- **Rejected:** compressing per request (`encode`), zstd copies (Caddy's
  `precompressed` supports it, browsers mostly do too, but two copies
  already cover every browser and a third costs disk and build time for
  little), a configuration switch (nothing to choose).

### Resource benchmarks (`bench/run.sh`, `bench/resources.py`)
- **Targets and groups:** `--group core` (default: Hammerwright, WordPress,
  Drupal, Astro serving; Hammerwright, Astro, Hugo 0.170.1, Zola 0.22.1
  building), `--group extended` (Rails, Hammerwright on SQLite), `--targets a,b`;
  wall time per target goes into results.json. The expensive measures
  (smallest memory limit, 20 sites on one PostgreSQL) run for Hammerwright,
  WordPress and Drupal only. The core run took 64 minutes up to its last
  step (cold starts, lost to a harness bug that emptied the site database
  after the shared-PostgreSQL step; fixed, not re-run).
- **Accounting:** each target's containers summed from cgroup v2:
  `memory.current` and `anon`, sampled every 100 ms during loads; CPU from
  `cpu.stat` `usage_usec` per 1,000 requests of the standard wrk test. The
  minimum memory limit steps `docker update --memory` down (1 GiB … 8 MiB)
  until the load test errors or the kernel OOM-kills.
- **Page caching for WordPress:** Apache `mod_cache` with a disk store
  (exact directives in `run.py::wp_page_cache`), the host-level page cache
  of a plain Apache host, chosen over a plugin because it needs no
  plugin-specific setup to be reproducible. Drupal's stock install already
  caches pages for anonymous visitors.
- **Hugo and Zola:** the same 1000 Markdown articles, a template of the
  same weight (nav, article, list paginated by 10, topic pages), RSS off,
  no syntax highlighting; cold builds (output removed) on one core, peak
  anonymous memory from the container's cgroup. Neither writes a search or
  tag index or compressed copies; both beat Hammerwright's Markdown build (0.75
  and 0.70 s against 1.27 s, which includes 0.6 s of compression). Neither
  has an incremental `build`: changing one article rebuilds everything.
- **Not done:** Phoenix and Loco targets (asked for; not built this round),
  Rails re-run (moved to `extended`), PostgreSQL edit-to-published under
  the 1 GB container stall (see the stall entry).
- **Also found:** `engine_forms` wrote its stamp key on every open, so each
  build and server start on a new database committed (and waited for) one
  sync: 3.6 s in a stalled bench build. The key is now read first and made
  by `engine migrate`.

### Engine memory budget
- **Measured** (`scripts/check-memory.sh`: release `cms` preset serving
  examples/cms-site on PostgreSQL, after 120 requests of pages, searches
  and the sign-in page): RSS 24,336 KiB, of which anonymous memory 4,120
  KiB; the rest is the binary's own code and data mapped from disk, shared
  with every other engine process on the host. In the benchmark the engine
  container served the load test at a 12 MiB limit; 20 engines on one
  PostgreSQL took 4.7 MiB of memory each.
- **Allocator:** kept glibc's. With 4 MiB of heap at idle there is no
  allocator win worth a dependency; not measured under load this round
  (mimalloc and jemalloc are the candidates if the load-test peak grows).
- **Sizing:** the new `engine_core::resources` (CPUs from the affinity
  mask and cgroup quota, memory from the cgroup limit) sizes the publish
  write pool and the ETag cache (1/1024 of memory); the database pool
  stays at `[database] max_connections` (5), lazily filled. Note from the
  shared-PostgreSQL run: 20 sites hold about 110 connections at idle (the
  pool's first connection plus the publish and job listeners'), so a
  host's PostgreSQL needs `max_connections` above 100 for 20 sites.
- **Guard:** `scripts/check-memory.sh` fails above 28,672 KiB (the
  measurement plus 18 %), run by the `memory-budget` job in host.yml.
  (Superseded below: the gate is now anonymous memory, D024.)
- **g1c over the budget (2026-12-06, medic).** host.yml read 28,180 KiB
  (anon 5,148) at 901c333, 28,472 (anon 5,148) at b634245 and 28,816
  (anon 5,280) at c95977a. The file-backed part moves by about 300 KiB
  between runs with the same anonymous memory; the real growth was the
  anonymous +132 KiB. Cause: g1c took the English catalogue from 901 to
  909 messages, past the 896 that fit a 1,024-bucket table (7/8 load), so
  its map doubled to 2,048 buckets of 88 bytes (+88 KiB), plus the new
  messages. Fix, no behaviour change: the parsed catalogue is compact.
  A plain-text message holds its text once (`Seg::Text` is an `Arc<str>`,
  and `Entry::simple()` hands that out instead of a second copy). The rare
  select expression's parts sit behind pointers, so `Seg` is 40 bytes, not
  72. Attributes are a boxed slice and the line a `u32`, so `Entry` is 48
  bytes, not 72. A unit test holds those sizes. Parsing en.ftl now
  allocates 285 KiB, not 409 KiB (counted with an allocator in a
  throwaway test). On the factory host, three alternating runs each of the
  c95977a binary and the fixed one gave anon 5,696 / 5,604 / 5,536 KiB
  against 5,608 / 5,444 / 5,356 KiB (about −140 KiB). RSS was 30,180 /
  28,992 / 30,120 KiB against 29,716 / 29,900 / 28,732 KiB. On this host
  the file-backed pages run about 2.5 MB above the host.yml runner: 901c333
  also read 31,132 and 31,092 KiB here, and c95977a 30,988 and 31,296 KiB.
  So check-memory.sh can't pass on the factory host at any of these
  commits. The budget was not raised; the next steps are the owner's call.
- **Gate on anonymous memory (2026-12-06, D024 / Q28).** At 4b0899e the
  host.yml runner (run 47670310063) still read RSS 29,248 KiB, anon 5,128
  KiB, against 28,672: the compact catalogues cut anonymous memory, but the
  file-backed part of total RSS (the binary's pages mapped from disk,
  shared between engine processes) moves by hundreds of KiB between runs
  and sits about 2.5 MB higher on the factory host, so a total-RSS gate
  measured the host and kernel, not the engine. The owner chose to gate
  the part the engine controls. `scripts/check-memory.sh` now fails only
  when idle RssAnon (from `/proc/<pid>/status`, same cms preset, warm-up
  and settle) exceeds `HAMMERWRIGHT_MEMORY_ANON_BUDGET_KIB`, default
  **6,144 KiB**; host.yml passes the repository variable of the same name
  when set. Total RSS is still measured and printed against the old 28,672
  KiB figure (`HAMMERWRIGHT_MEMORY_BUDGET_KIB`), with a WARNING line when
  over it, never a failure. The step stays in host.yml and is not
  skippable (D014). Measured at 4b0899e, release build: host.yml runner
  anon 5,128 / RSS 29,248 KiB; factory host anon 5,392 / 5,568 / 5,572 /
  5,432 / 5,436 KiB with RSS 30,816–31,224 KiB. 6,144 KiB leaves about
  10 % over the factory host's highest reading and 20 % over the runner;
  raise it only with a reason recorded here.
- **Measured idle figures (v0.0.9a acceptance, 2026-12-09).** The whole
  v0.9 stack with the licence merged (`v0.9-acceptance`, release build, cms
  preset on PostgreSQL, idle after warm-up), three runs on the factory host:
  anon 5,440 / 5,460 / 5,444 KiB, RSS 31,068 / 30,668 / 30,984 KiB. Anon
  sits about 700 KiB (11 %) under the 6,144 KiB gate, flat against 4b0899e
  (5,392–5,572) although payments, subscriptions, organisations, inbound
  mail and notifications landed since. The host.yml runner last read RSS
  28,412 KiB (run 47849277275, D037); RSS warnings against the 28,672 KiB
  advisory figure are expected there and here, and are not failures.
- **Over the budget again, by growth (2026-12-31, medic).** host.yml read
  6,244 and 6,184 KiB for the static musl binary at b75b9f5. The limit,
  the check and the allocator's settings are unchanged; the engine holds
  less, with the same behaviour:
  - A loaded catalogue is an exactly sized slice sorted by id
    (`fluent::Table`), found by binary search. English, at 1,869 messages,
    had passed the 1,792 that fit 2,048 buckets. Ids and one-line text of
    the engine's catalogues are borrowed from the binary, and plain text
    sits in the entry, not in a list of one piece. A template gets short
    text in place and a longer one from a copy made at its first use, so
    no lookup allocates after that.
  - A server with a publisher no longer loads a second renderer: it was
    never read. One without a publisher loads its own as before.
  - The component catalogue is kept as what it is read from (the binary's
    folders, and the text of the site's manifests as they were at load)
    and parsed again when a gallery page asks for `component_catalogue()`.
    Rendering keeps each component's asset tags and files.
  - `/admin/api/components` and `/admin/api/tokens` keep their JSON as
    text, not as a tree; the block editor reads the catalogue from it once
    per item it opens.
  - Readiness keeps the migrations' ids and checksums, not their SQL.

  `scripts/check-memory.sh PATH` on the factory host (24 CPUs), anonymous
  KiB. Another job was using the machine's disk for part of the last column:

  | | b75b9f5 | catalogue only | all of it |
  |---|---|---|---|
  | musl | 6,972 6,292 6,736 6,628 6,732 6,728 | 6,232 6,080 6,056 6,624 6,168 | 4,632 5,608 5,852 5,680 5,612 5,796 5,436 5,548 5,932 5,952 5,728 |
  | glibc | 6,252 6,008 6,224 6,244 6,212 | not measured | 5,552 5,544 5,564 5,520 5,588 5,596 5,528 5,592 5,604 5,580 |

### Roadmap after v1.0: enterprise gaps as v1.1 to v1.6 (owner, 2026-11-27)
- **Decided by the owner:** v1.0 ships first with no new features beyond
  v0.9; what enterprise platforms provide that the engine and its serving
  stack do not becomes milestones v1.1 (scale-out and high availability),
  v1.2 (editorial at scale), v1.3 (identity, governance, compliance), v1.4
  (personalisation, experiments, insight), v1.5 (hosting platform) and
  v1.6 (ecosystem and support). The spec's roadmap has the contents and an
  acceptance test for each.
- **Order** is the supervisor's judgement of how much each gap blocks a
  growing customer; it can change with demand.
- **Constraint:** the small-host rule applies. Each item is a feature
  toggle or a separate serving-stack component, so a single small install
  gets no heavier.
- **Unchecked:** the v1.5 list was written from comparison with commercial
  hosting platforms, not from an audit of the serving-stack repository.
- **Benchmark targets added by the owner the same day:** Hugo and Zola
  (builds, done), Phoenix and Loco (serving, not yet built). Rails moved
  to an extended group to keep the core run near an hour.

### The stall that remained in the benchmark stack: a sync the index never needed
- **Symptom:** after the unlogged search index, host builds were clean, but
  in the bench stack (PostgreSQL in a 1 GB, one-core container) 5 of 20
  builds still took up to 9.9 s, the delay in the search-index phase. The
  guess then was cgroup write throttling.
- **Method:** `bench/run.sh stall` now records, while each build runs,
  what every PostgreSQL process waits for (`pg_stat_activity` every 50 ms),
  the database container's cgroup (file_dirty, file_writeback, memory and
  I/O pressure, memory.events, io.stat), the host's Dirty/Writeback and the
  PostgreSQL log, and keeps the whole timeline of a stalled run in its
  JSON file; `pg_walinspect` showed which transaction wrote which WAL.
- **Finding:** not throttling. Dirty page cache peaked at 15 MB in the
  container (54 MB on the host), nothing under writeback in any 50 ms
  sample, memory.events all zero (no `high`/`max` hits), no checkpoint
  logged during any build (`log_checkpoints` is on by default in 17), and
  no backend ever waited in `DataFileSync`/`DataFileImmediateSync`. In every stall
  the build's backend sat at `COMMIT` of the search-index transaction in
  `LWLock:WALWrite`, then `IO:WalSync`, while the WAL writer was in
  `IO:WalSync` for the same 5–8 s that the independent `fdatasync` probe
  stalled. The commit waited for a WAL flush although the table is
  unlogged: the transaction had written one WAL record, `PRUNE_ON_ACCESS`
  on `pg_attribute`. A fresh database has dead catalog rows from its
  migrations (`ALTER TABLE ... SET UNLOGGED` rewrites the table), the
  planner prunes them on first access inside the index transaction, and a
  transaction that wrote any WAL commits synchronously. Reproduced outside
  the bench stack too (a plain `postgres:17.12` container: 7.7 s in
  *write documents*, the only WAL in that transaction the catalog prune and
  the commit record). The unlogged table's files were not fsynced at
  create, truncate or checkpoint during the builds; the delay was in no
  other statement.
- **Fix (engine):** every write to the search index (rebuild, one item,
  removal) commits with `synchronous_commit = off` (`Db::begin_relaxed`).
  The index is unlogged, so the commit has nothing durable to wait for;
  whatever WAL PostgreSQL writes on its own behalf in that transaction is
  flushed by the WAL writer moments later. Content saves keep their
  synchronous commits. Not a configuration matter: it would hit any host
  whose disk syncs slowly, capped or not, so no shipped PostgreSQL
  setting changes.
- **Result (`bench/run.sh stall 25 1`, bench stack, same day):** before
  min 1.85, median 2.52, max 9.58 s, 4 of 25 stalled
  (`results/stall-2026-11-27-1c-before.json`); after min 1.86, median
  2.15, max 2.85 s, 0 of 25 (`-after.json`), although the disk was worse
  during the after runs: 9 of the 25 builds overlapped a 4.5–8.6 s sync
  (3 before). Two of the four "before" stalls (4.4 and 6.8 s) were outside
  the engine: its own total was 1.9–2.0 s, the rest was the
  `docker compose exec` around it (not investigated; none in the after
  runs).
- **The disk:** an 8 KiB `fdatasync` on this VM's disk still takes 5–8.6 s
  several times an hour, for an unrelated writer (the probe) as much as
  for PostgreSQL; anything that must wait for a sync (a content save) will
  still see it. The build no longer waits for any.
- **Also seen, not explained:** the search-index phase grows slowly over a
  series of builds on one PostgreSQL server (760 ms on the first, about
  1.2 s on the 25th, before and after the fix alike); each build has a new
  database. Not a stall; left for later.

### Cheaper pre-compression in builds
- **Where the time went** (the 1000-article Markdown build's 1,121 text
  files, 5.4 MB, one isolated core; engine builds with copies switched off
  by a measuring hack, then each encoder alone in a micro-benchmark):
  *render and write* 228 ms without copies, 731 ms with them. Of the
  ~500 ms: Brotli q5 about 275 ms, gzip 6 about 96 ms, writing the 2,240
  copy files about 40 ms, the rest cache effects of interleaving. Within
  rust-brotli, 12 % of the time was clearing its 1 MiB hash table for each
  file (it zeroes the whole table, the C encoder does not).
- **Tried and dropped:** Brotli window 17–22 and one-shot streaming with a
  size hint (no change: 270–276 ms); window ≤ 16, which makes rust-brotli
  pick its H40 hasher (4.3 s, 16 times slower); Brotli q4 (200 ms but
  34.4 % instead of 32.4 % of the original, 6 % more bytes on every
  transfer: a resource saving paid for by every reader, rejected); gzip
  level 4–5 (2–8 ms faster, slightly larger); reusing the zlib-rs state
  (7 ms). A shared dictionary was not wanted.
- **Chosen:** Google's C Brotli through `brotlic` in one shot
  (`BrotliEncoderCompress`, which sizes its tables to the input), and
  libdeflate through `libdeflater` with one compressor per render thread.
  Same levels. Micro-benchmark: Brotli 275 → 208 ms with byte-identical
  output; gzip 96 → 74 ms and 0.6 % smaller. In the engine build:
  *render and write* 731 → 605 ms, total 791 → 663 ms (six builds each,
  one core). Both are C libraries built by `cc` (the tree already builds
  SQLite and ring that way); licences MIT/Apache, cargo-deny clean. The
  Rust decoders stay for reading copies back (bucket targets, tests).
- **Not done: compressing after the swap on a first build.** Copies made
  after the new output is live would race with publishes: a copy of the
  old bytes renamed in after a publish wrote the new file would be served
  by Caddy, which cannot check freshness. Making that safe needs a lock
  between the build's tail and every publish writer; it would also make
  "the build finished" mean less than it says. Kept as it was: copies are
  in the staging folder before the swap.
- **Measuring switch:** `ENGINE_BUILD_PRECOMPRESS=0` makes `engine build`
  write no copies (the next publish of a page writes them again), so the
  benchmark can report the build with copies on and off. Not a site
  setting; the decision against a configuration switch stands.

### Benchmark: Phoenix and Loco
- **What:** two more request-rendering targets in the core serving group,
  built the way the Rails one was: the framework's own generator at a
  pinned current version, the bench's few files copied over it, production
  mode, PostgreSQL 17.12, the same 200 articles, the same page shell and
  stylesheet, the same article / listing / topic / search pages and the
  token-protected title edit.
  - **Phoenix** 1.8.17 on Elixir 1.20.5 / OTP 29 (`mix phx.new
    --database postgres --no-assets --no-live --no-dashboard --no-mailer
    --no-gettext`), Ecto schemas, HEEx templates, an OTP release as the
    "Deploying with Releases" guide makes it (`mix phx.gen.release`,
    `mix phx.digest`, `mix release`, `bin/server`), Bandit, the generated
    config including its pool of 10 connections. `bench/phoenix/`.
  - **Loco** 1.3.1 (loco-rs 1.3.1, SeaORM 2.0.4, Rust 1.100.0; `loco new
    --db postgres --bg async --assets serverside`), Tera views, SQL through
    SeaORM's raw statements, a release build started with `-e production`,
    the generated production config (pool of 10, JSON logs at info).
    Loco's router drops trailing slashes, so its paths are requested
    without them. `bench/loco/`.
- **Search** in both (and Rails) is a `websearch_to_tsquery` match on the
  GIN expression index, newest first, 20 rows; Hammerwright's search page does
  more per request (rank, highlighted snippets, a total count), which the
  docs say beside the numbers.
- **Measured** per app (`run.py::measure_app`, now also used for Rails):
  cold start (stop, start, until the article answers), article, listing and
  search under the standard wrk load, memory of the application and of its
  database separately (cgroup total and anonymous), CPU per 1,000 requests
  of each page, page bytes, page weight in Chromium, edit to published.
  Hammerwright gets the same listing and search figures rendered per request
  (render dial `request`) beside its published-file figures.
- **Checked:** generator documentation read for both (Phoenix releases
  guide, Loco "Your First App"); both apps smoke-tested page by page
  before measuring.

### Benchmark: complete run (2026-11-27)
- **Two runs, each writing its own file:** `--group core` 66 minutes
  (`results/results.json`, wall time per target in `wall_s`; nothing cut,
  it stayed under the 75 minutes allowed), `--group extended` 7 minutes
  (`results/results-extended.json`). `report.py` merges the two for the
  docs; no figure was taken from a log. Cold starts, Rails and per-target
  wall time are in this time.
- **What the run says against Hammerwright** (docs, "Where Hammerwright loses"):
  rendered per request, Loco (1,802 article pages a second) and Phoenix
  (1,005) beat Hammerwright (566); their search answers ten times as many
  requests (Hammerwright's does ranking, snippets and a count, theirs does
  not); Hugo and Zola still build Markdown faster than Hammerwright with its
  compressed copies (0.78 / 0.64 s against 1.14 s; 0.66 s without copies);
  Loco idles in 4.5 MiB against the engine's 31 MiB after load; the
  engine's smallest workable limit was 16 MiB, not 12; SQLite edit to
  published 108 ms against 21 ms in the 0.6 run. The last three are not
  investigated.

### Faster request rendering and search
- **Measured first** (200-article bench site, render dial `request`,
  `engine serve` pinned to one core, PostgreSQL 17.12 in a 1 GB one-core
  container, wrk on a third core, 32 connections; engine CPU from
  `/proc/<pid>/stat`, database CPU from its cgroup; statements from
  `log_min_duration_statement = 0`; `perf` on a build with symbols). Before:
  article 540 requests/s (engine 1.6 ms and database 1.5 ms of CPU per
  page), search 164/s (engine 1.7 ms, database 6.2 ms).
- **Where the time went, article page:** eleven statements, each on a
  connection checked out of the pool and returned, and sqlx checks a
  connection with a round trip on return and (by default) on checkout:
  some 33 round trips a page. `related_items` was 42 % of the engine's
  time: two lookups, then for each related item its row and its terms
  (eight statements), then each item's Markdown rendered and sanitised
  although the component prints only titles. The route table was rebuilt
  for each request (checking template files on disk). Session lookups:
  none for anonymous visitors (no cookie, no query). Templates are
  compiled once; fragments were not used by these pages.
- **Where the time went, search:** `ts_headline` parses and stems each
  hit's text again (0.45 ms per 2.6 KB article on one core: 4.8 of the
  6.2 ms); the total was a second scan on a second connection; the
  ranking read every match's `tsvector` out of TOAST storage (1.6 ms
  against 0.5 ms with it in the row). The bench's words each match about
  198 of the 201 documents, so PostgreSQL rightly scans rather than using
  the GIN index; with a selective word, or a larger table, it uses the
  index (checked with `EXPLAIN`, and in a test with scans switched off).
- **What the others do per request** (bench/loco, bench/phoenix): the
  article is four statements (card, stored HTML body, topics, related as
  one join); search is one statement, newest first, no rank, no snippet,
  no total, 20 rows.
- **Changes** (no feature removed, nothing special-cased):
  - `Db::pinned`: a render's queries share one pooled connection, taken at
    the first query, returned at the end (a thread-local slot that the
    query dispatcher and `Db::acquire` use; transactions and concurrent
    queries take their own). Request renders resolve and render in one
    blocking task inside it.
  - The pool no longer checks each connection on checkout; only one idle
    for 30 s or more is checked first (sqlx still checks on return).
  - `related_items`: two statements (the ranked candidates joined to the
    content table in one; terms) instead of eight.
  - PostgreSQL: an item's terms come with its row (a `json_agg` subquery),
    so reading one item is one statement.
  - Items' template values (rendered, sanitised Markdown) are kept in a
    cache bounded in bytes (1/256 of memory, 1–64 MiB) and reused only
    for an equal item, so they are never stale and need no eviction.
  - The route table is built once per renderer.
  - Request renders at once are limited to the pool's connections (an
    async semaphore): more cannot run, and each waiting one used to hold
    a blocking thread.
  - Search: one statement per page (ranking with a window count over the
    same pass, narrow rows through the sort, the text read by primary key
    for the page's rows only, the query's normalised lexemes), snippets
    cut in the engine (`snippet.rs`, Snowball stemmers via
    `rust-stemmers`, MIT/BSD-3), `ts_headline` kept for custom
    configurations; `tsvector` in the row (`STORAGE MAIN`, migration
    `search/0003_tsv_inline`, which empties the index for the engine to
    refill). The total is exact: ranking already visits every match, so
    the count costs no extra scan, and no cap or estimate is needed.
  - A signed-out visitor's form-token cookie is set only when the page
    carries the token.
- **Checked:** a test compares the engine's marks with `ts_headline`'s
  (`HighlightAll`) for 20 queries over stemmed forms, hyphenated words,
  numbers, addresses and accented words: equal, except negated words
  (`ts_headline` marks them, the engine does not) and phrases (the engine
  marks the words anywhere). `lz4` compression of the `tsvector` was
  measured too: no gain, not used.
- **Result (same rig, release build):** article 540 → 1,496/s (engine 0.47
  ms, database 0.65 ms per page), listing → 1,547/s, search 164 → 1,047/s
  (engine 0.67 ms, database 0.93 ms). The database is now the limit for
  both (one core): search's 0.6 ms of execution is ranking every match
  (~1.3 µs each for ~198 matches), the window count and the sort.
- **Memory after load** (doubt from the last run: the engine container at
  31 MiB after the load tests against 23 MiB RSS in check-memory, and its
  smallest workable limit up from 12 to 16 MiB). check-memory measures a
  fresh process after 120 sequential requests; the bench's engine has
  served the whole sequence (files, search, listing, an edit, 32
  connections at a time). The figure is anonymous memory (29 of the 31
  MiB), and it is not the pool, the caches or the binary: it is freed
  memory the allocator kept. glibc gives each thread that allocates
  concurrently an arena, up to eight per *online* CPU (192 on this 24-CPU
  host, whatever the container's quota); `tokio::fs` file reads and the
  renders spread over up to 43 blocking threads, and their freed memory
  stays in those arenas, fragmented. The first re-run showed it plainly:
  the publish-mode engine at 32.5 MiB anonymous before its search test,
  57.6 at its peak and 50.3 MiB idle after (the same process had also
  published an edit), the smallest workable limit still 16 MiB (at 12 MiB
  the limit is below what it already holds: an OOM kill). Rig, publish
  mode, files then search then listing at 32 connections: 3.7 MiB at
  start, 12 MiB idle after; with arenas capped at 8 (`MALLOC_ARENA_MAX`)
  8.7 MiB; at 2, 11 MiB (contention fragments more). glibc's trim
  threshold and thread-stack cache changed nothing measurable.
- **Memory fix:** `engine_core::memory`: the arenas are capped at eight
  per CPU the process may use (glibc's rule on the right count; set before
  any thread starts), renders at once are limited to the pool's
  connections (above), and `malloc_trim(0)` runs when the server goes
  quiet (checked every 30 s: a quiet interval after a busy one; never
  during a steady load). Rig, same sequence: 14 MiB right after the load,
  6.4 MiB a minute later. Throughput unchanged (files 9,800/s, search
  1,045/s).
- **Benchmark re-runs** (`bench/run.sh --targets`, merged with the new
  `bench/merge.py`; files `rerun-1-wrought-phoenix-loco.json`,
  `rerun-2-wrought.json`): article rendered per request 566 → 1,670 /
  1,360 a second (Loco 1,801, Phoenix 731 in this run, 1,005 before),
  listing 526 → 1,630 / 1,627 (Loco 2,778, Phoenix 1,354), search 167 →
  1,117 / 1,111 (Loco 2,202, Phoenix 1,735); CPU per 1,000 searches 9.9 →
  1.8–2.1 s. The two Hammerwright runs differ only by the memory change; the
  article figure moved 19 % between them, which the rig did not reproduce
  (unexplained run-to-run spread; both are above Phoenix's). Smallest
  workable engine limit 16 → 12 MiB. The second run's binary checked for
  idleness every 30 s; the committed code checks every 10 s (the bench
  samples "idle after" 10 s after the load, before either trims).
- **Their search, for the remaining gap:** Loco (`bench/loco`): one
  statement, `to_tsvector('english', title || summary || body_html)`
  matched with `websearch_to_tsquery` through a GIN expression index,
  `ORDER BY published_at DESC LIMIT 20`, joined to the author; no rank, no
  snippet, no total. Phoenix: the same query through Ecto. Hammerwright ranks
  every match (`ts_rank`), counts them, and cuts a highlighted extract for
  each of the page's hits; on this data each query matches ~198 of 201
  documents, so ranking reads every match's tsvector.
- **Build search-index creep** (760 ms → 1.2 s over 25 builds in the bench
  stack): not reproduced outside it. On one PostgreSQL container, a fresh
  database per build as `bench/run.sh stall` does, 20–25 builds stayed
  flat (770–955 ms, no trend) with the container's data in its own layer,
  in a named volume, and with the stall harness's `pg_stat_activity`
  poller running; WAL stayed at 33 MB and the container at 131 MB.
  In the bench stack it is still there with this change:
  `bench/run.sh stall 25 1` (`results/stall-2026-11-27-1c-v08.json`):
  search index 737 → 1,250 ms, rising steadily build by build; builds min
  1.89, median 2.13, max 8.56 s (one stall, an autovacuum worker and the
  WAL writer waiting on this VM's slow sync). The cause is still unknown:
  it appears only with the engine running in the bench's tool container
  through `docker compose exec`, not with the same engine and PostgreSQL
  image driven from the host. Left for later.

### One pinned toolchain; a lost-keystroke race in the editor
- **CI red on every push, two causes.** (1) The `clippy` job installed
  whatever was stable (1.100.0 by then), whose `result_large_err` fired in
  `engine-payments`; 1.95.0 locally did not. (2) The editor's browser test
  failed at "the preview shows the new rich text, bold included" on
  GitHub's runner, never locally.
- **Toolchain:** `rust-toolchain.toml` pins 1.100.0 (the newest stable
  rustup offered on 2026-11-27) with clippy and rustfmt; the CI action reads
  the version from that file, and rustup uses it locally. Raising it is a
  commit of its own that also fixes what the new lints find. `rust-version`
  (the oldest compiler the crates claim to build with) is unchanged.
- **The lint, properly:** a guard's refusal (the page to send instead of
  going on) is now `Box<Response>` (`engine_admin::Refusal`, and the same in
  the payments and forms guards); the crate-level
  `allow(clippy::result_large_err)` in `engine-admin` is gone. The box is
  allocated only on the refusal path.
- **The editor failure was a product race, not a slow assertion.** CI's
  frame held "Forged in the editor ld": "with bo" lost and no bold. A
  pointer press on a toolbar button moves the focus to the button; Tiptap's
  `focus()` gives it back to the text on the next animation frame. Keys
  typed before that frame went to the button, and the space between "with"
  and "bold" pressed Bold again (off). Reproduced locally by delaying
  animation frames by 150 ms in the page: the old bundle lost "with bol"
  the same way; with the fix nothing is lost. Fix: the toolbar cancels the
  `mousedown` default when the text has the focus, so the focus never
  leaves it (the usual rich-text toolbar behaviour; Tab still reaches
  every button). The test now also waits for the text to have the focus
  and for Bold to be pressed before typing, and accepts
  `HAMMERWRIGHT_E2E_CPU_THROTTLE` (Chromium CPU throttling) to shake out races.
- **Actions:** checkout, setup-node and cache v5, upload-artifact v6,
  download-artifact v7: the first majors that run on Node.js 24 (GitHub
  forces Node 20 actions onto 24 and warns).

### Speed guard
- **What:** `scripts/check-speed.sh`, run by the `speed` job of host.yml
  next to the memory budget. Release `cms` build serving
  examples/cms-site on PostgreSQL (wrought-test-postgres), the engine
  pinned to one CPU with `taskset`, the benchmark's own load tool (wrk in
  the `loadgen` image, as `wrought-bench-speed`, removed after each load)
  on another, 32 connections, 2 s warm-up and 5 s measured for each of: a
  published article file through `engine serve`, the same article
  rendered per request (render dial switched to `request`, engine
  restarted), and search with a different word per request
  (`bench/loadgen/vary.lua`). Any non-2xx response fails it. About 40 s
  after the build.
- **Floors from this script's own runs, not the benchmark's** (five runs on
  the benchmark machine, 2026-11-27, PostgreSQL not pinned): file 6,918–
  7,335 (mean 7,160), render 1,154–1,308 (mean 1,220), search 2,343–2,793
  (mean 2,530). Floors are 62 % of the mean: 4,400, 750 and 1,550. Search
  is faster here than in the benchmark (1,110) because the example has
  four articles, not 200; the guard is for regressions of this setup, not
  a benchmark.
- **Other runners:** GitHub's hosted machines are slower and noisier than
  the benchmark machine; the floors can be set per repository with the
  variables `HAMMERWRIGHT_SPEED_FLOOR_FILE`, `_RENDER` and `_SEARCH` (measured
  on that runner, documented when set). Not yet run on GitHub: unknown
  whether the defaults hold there.

### Limits scaled to the machine; `engine doctor`
- **One module, `engine_core::limits`:** pure sizing functions of the
  detected resources (`engine_core::resources`: the CPUs the process may
  run on after a cgroup quota, and memory after a container limit). No
  "small mode": the same formulas on a 1-CPU, 512 MiB container and a
  64-CPU server; unit tests pin the values at those two and at a 4-CPU,
  8 GiB Pi-class machine (and a 4-CPU, 128 MiB case where memory binds).
- **Formulas** (unset values only; each one can be set):
  - async workers: one per CPU (`[limits] worker_threads`);
  - blocking threads: 16 per CPU, 32 to 512, at most one per 4 MiB
    (`[limits] blocking_threads`). Tokio's default was a flat 512 on every
    machine;
  - database connections, which also bound renders at once: CPUs + 4, 4 to
    32, at most one per 64 MiB (`[database] max_connections`, env
    `ENGINE_DATABASE_MAX_CONNECTIONS`). The old default was a flat 5; one
    CPU still gets 5, so the benchmark's one-core figures keep their pool.
    Ten Pi-class sites sharing one PostgreSQL get 80 connections, under its
    default 100;
  - job workers: one per CPU, 2 to 16 (`[jobs] workers`; was 4);
  - image variants at once: one per CPU and per 256 MiB (a decoded
    photograph can take ~100 MiB), at least 1 (`[limits]
    background_threads`);
  - rendered value cache 1/256 of memory, 1 to 64 MiB (unchanged; `[limits]
    value_cache_mb`); fragment cache 1/64 of memory, 4 to 256 MiB (`[cache]
    max_mb`, was a flat 64 MiB, an eighth of a 512 MiB container); file
    ETag cache 1/1024 of memory at ~200 bytes an entry, at least 4096
    (unchanged; `[limits] etag_cache_entries`); allocator arenas eight per
    CPU (unchanged, set before any thread).
- **Overrides stay where they always were** (`[database]`, `[jobs]`,
  `[cache]`); only values with no home got `[limits]`. Loading a site's
  configuration records them for the parts that size themselves (the
  runtime, the caches); `engine doctor` reports each value, its formula and
  the key that set it.
- **Background work is throttled by priority, not by a smaller pool.** Image
  processing (on upload) runs on its own threads at nice 10, at most
  `background_threads` at once; the threads that compress a bulk publish's
  files run at nice 10 too (one per CPU, as before; a single-page publish
  stays on the caller's thread at normal priority, so edit-to-published is
  unaffected). On an idle machine they still get every CPU; under load the
  kernel gives a serving thread about nine times their share. A fixed delay
  or fewer threads would have slowed them on idle machines too, against
  the small-host rule. Nice is per thread on Linux, and an unprivileged
  process cannot raise it back, so this is only done on threads made for
  the work (never on Tokio's shared blocking threads).
- **Queues:** the job queue is in PostgreSQL; in memory, requests waiting
  to render wait on the connection semaphore (bounded by the pool), and
  caches are bounded in bytes or entries as above. No queue was found that
  grows without a bound; none was added.

### Browser caching: hashed assets and tag ETags
- **The rule (owner, 2026-11-27): "a page refresh should be all that is
  needed" to see an edit, while browsers and CDNs cache as hard as is
  safe.** Two kinds of response, one rule to tell them apart, in one place
  (`engine_core::assets`): a name whose segment just before the extension
  is 8+ lowercase hex characters with a digit and a letter is
  content-hashed and served `public, max-age=31536000, immutable`;
  everything else is `no-cache` with a strong ETag. `engine serve`, the
  bucket target (its old `is_fingerprinted` moved here) and both shipped
  Caddyfiles (the same rule as three CEL `matches`) apply it.
- **Extended, not doubled.** Component scripts and styles were already
  hashed (FNV, 8 hex, sometimes all digits and then not recognised); they
  now use the shared `content_hash` (10 hex of SHA-256, the first window
  with a digit and a letter, so always recognised). TagBrush and TagAction
  had only their version in the name (`tagbrush-2.0.1.min.css`): now
  `tagbrush-2.0.1.min.<hash>.css`, also on the admin's `/_engine/ui/`. The
  token stylesheet was the one engine file under a fixed name
  (`/_engine/theme.css`, served for an hour): now `theme.<hash>.css`.
  Media were already right (a new upload gets a new id; immutable). The
  admin and sign-in assets under `/_engine/ui/` keep their own route, which
  sends `immutable` for every name it knows: names only the binary makes
  (TagBrush and TagAction now content-hashed, htmx by its pinned version,
  checked against `vendor/VENDOR.toml`, the editor bundle by a hash from
  `build.rs`), so a binary with other contents has other names.
- **`asset()` for a site's own files.** `{{ asset('/css/site.css') }}` →
  `/css/site.3f2a9c1d0b.css`; a missing file is a render error. Builds write
  each `static/` file under its own name and, as a hard link with hard-linked
  copies (no disk, no compression), under its hashed name; `[ui] css` or
  `behaviour` given as a site path is linked the same way. Hand-written
  paths keep working (revalidated). Which files exist and which version of
  each is a stat snapshot taken when the renderer loads; a file is read and
  hashed on its first use. Found by the browser test: hashing lazily from
  whatever is on disk let a content publish running on the old renderer
  link the new hash before its file was written (a 404 stylesheet). Now a
  file changed since the load is linked by its plain path until the
  renderer is replaced, and `engine serve` writes the assets of a renderer
  (engine files, component files, `static/` under both names) before any
  page rendered by it, at start and on every reload; `static/` edits now
  trigger a reload, like templates. Old hashed files stay on disk (open
  pages keep their stylesheet); the next `engine build` drops them.
- **`no-cache`, not a short `max-age` + `must-revalidate`.** A 60 s
  `max-age` would save the 304 round trip but break the rule for up to a
  minute: a link click, or the hand-linked stylesheet of a refreshed page,
  would show the old version. The 304 costs a few hundred bytes from an
  ETag the server already holds (files: content hash cached per file
  version; Caddy: mtime and size). Everything not hashed revalidates,
  including `static/` files linked by a plain path, fonts and images a
  stylesheet references (they were `max-age=3600`: an edited logo could
  stay stale for an hour). Pre-compressed files keep one ETag per encoding
  with `Vary: Accept-Encoding`.
- **Request-rendered pages: ETags from the cache tags.** A page that is the
  same for every visitor (signed out, without the visitor's form token)
  gets a strong ETag of its HTML and `no-cache` (was `no-cache, private`),
  `Vary: Cookie`. The fragment cache now also keeps, per path and query, the
  page's ETag with the cache tags its render recorded; they are evicted by
  the same change feed, so a revalidation is answered 304 before any
  rendering or database work while nothing the page read has changed. An
  eviction counter makes a render that overlapped an eviction keep nothing
  (it may have read old data). Search results recorded `c:search`, which no
  change ever evicted (fragments of search results would have stayed for
  their TTL too): the listener now adds `c:search` whenever the search
  index takes a change. Entries are bounded like the file ETag cache and
  live as long as fragments; a template change starts afresh. Without the
  fragment cache (`[cache] fragments = false`) the ETag is still sent and a
  matching request gets a 304, after the render.
- **Never shared when personal.** A layer over every engine response sets
  `private, no-store` on anything that sets a cookie, everything under
  `/admin` and `/account` (except hashed files), and any response that names
  no policy (engine pages, redirects, errors), so a handler that forgets
  cannot leak into a shared cache. Signed-in pages and pages with a
  visitor's form token are `private, no-store` (the latter were
  `no-cache, private`). Caddy sends signed-in visitors, admin and account to
  the engine, so these headers reach the browser unchanged.
- **Verified** by `scripts/check-caching.sh` (CI: `ci.yml` job `caching`
  through `engine serve`; `host.yml` job `caching` also through Caddy in a
  `wrought-test-caching` container): headless Chromium loads an article,
  the script edits its title (`engine content set`) and the stylesheet the
  article links through `asset()`; one normal refresh shows the new title
  in the new colour with only that stylesheet under a new URL and the
  unchanged hashed files from the cache; a second refresh is a 304 for the
  page with no hashed file fetched. The search page (request mode): a
  refresh is a 304; after another title is published one refresh shows
  it; the next is a 304 again. Status is read from the DevTools protocol's
  wire status (a revalidated page is a 200 to the page, 304 on the wire).
  17 checks on each path, plus header checks with curl. Caddy's `encode`
  in front of the engine did not disturb the 304s of request pages.
- **Not done:** cache tags as surrogate keys (`Cache-Tag` /
  `Surrogate-Key`) with purge by tag, and the `s-maxage` +
  `stale-while-revalidate` fallback for CDNs (spec items; not asked for
  now; done since, "Surrogate keys and purge by tag"). The bucket target keeps its `html_max_age` (60 s) for pages behind a
  CDN invalidation. `url(...)` references inside a stylesheet are not
  rewritten to hashed names (they revalidate).

### Front door: TLS and HTTP/3 defaults
- **Files.** `deploy/front-door.caddy` holds two snippets, `tls_modern` and
  `security_headers`; `deploy/Caddyfile.tls` is the HTTPS front door for a
  real domain (`{$HAMMERWRIGHT_DOMAIN}`, certificate by ACME, HTTP/3 on) using
  them. The publishing routing that was inline in `Caddyfile.publish` is
  now the `hammerwright_site` snippet (`deploy/hammerwright-site.caddy`), imported by
  both, so the two cannot drift; the compose files and
  `scripts/check-caching.sh` mount it. Its forced `X-Forwarded-Proto http`
  went (Caddy passes the real scheme by default; the engine does not read
  it; it would have been wrong behind TLS).
- **TLS:** `protocols tls1.2 tls1.3` (Go negotiates 1.3 whenever the client
  can); for 1.2 only `ECDHE_{ECDSA,RSA}_WITH_{AES_128_GCM,AES_256_GCM,
  CHACHA20_POLY1305}` (Caddy's own default list is close, but stated here
  so an upgrade cannot widen it); TLS 1.3 suites are fixed in Go and all
  AEAD. Go chooses AES-GCM or ChaCha20 by the CPU's AES support, which is
  what the spec asks for a Pi without AES instructions. `key_type p256`
  explicit. Curves are left to Caddy (its default includes the hybrid
  post-quantum X25519MLKEM768; naming curves would drop it). Session
  tickets and OCSP stapling: Caddy's defaults, untouched.
- **HSTS `max-age=31536000`, no `includeSubDomains`, no `preload`.** A year
  is the usual value and what preload lists require; `includeSubDomains`
  can lock browsers out of other hosts under the domain that are not yet on
  HTTPS, and `preload` is effectively permanent (months to undo) and needs
  a submission; both are the owner's decision per domain, explained in the
  deployment docs.
- **Headers defer to the engine.** `X-Frame-Options SAMEORIGIN`,
  `Content-Security-Policy "frame-ancestors 'self'"`, `Permissions-Policy`
  and `Referrer-Policy` are set with `?` (only when absent). The sign-in
  pages and admin send their own CSP (`frame-ancestors 'none'`),
  `X-Frame-Options DENY` and `Referrer-Policy same-origin` (needed so login
  posts carry an Origin and reset tokens never leave the site); the visual
  editor's preview frame sends its own CSP with `frame-ancestors 'self'`.
  Found while doing this: `Caddyfile.publish` set `Referrer-Policy`
  unconditionally, and because its header block deletes `Server`, Caddy
  applied it after the engine answered, replacing the engine's
  `same-origin` on proxied pages; now `?` there too. No site-wide script
  or style CSP: templates may use inline code and only the site knows its
  sources; the docs say how to add one.
- **Verified** by `scripts/check-front-door.sh` (host.yml job
  `front-door`): `engine serve` on the cms example (SQLite) behind the
  shipped `Caddyfile.tls` in a `wrought-test-front-door` container
  (host network, bound to 127.0.0.1, ports 29443/29480; read-only root,
  `/data` on tmpfs), switched by a test-only `global.d` file to
  `local_certs` (Caddy's internal CA: no ACME, no public calls; its keys
  vanish with the container, nothing generated is kept or committed).
  The host's OpenSSL 3.5 and curl check: TLS 1.3 by default; each 1.3
  suite; ECDSA P-256 certificate; the three ECDHE-ECDSA AEAD suites on 1.2;
  eight CBC/SHA-1/RSA-key-exchange suites refused by a server alert (the
  client offers them at security level 0, so a client-side refusal cannot
  pass for one); TLS 1.0 and 1.1 refused likewise; HTTP/2; the HTTP/3
  listener and its `Alt-Svc`; the 308 to https; HSTS and every header on a
  published file; the sign-in page keeping its own single CSP,
  `DENY`, `same-origin` and `private, no-store`, with HSTS added. 12 checks.
  HTTP/3 itself is not exercised (no HTTP/3 client on the machine); the
  listener and announcement are.

### Known performance gaps carried past v1.0 (owner, 2026-11-27)
- **Decision:** no further tuning passes before v1.0. The gaps below are
  recorded in the spec next to the v1.0 release item and carried past it;
  the speed guard (`scripts/check-speed.sh`, host.yml) keeps the current
  numbers from slipping.
- **The gaps** (benchmark machine, isolated cores; see "Benchmark: complete
  run" and "Faster request rendering and search" above):
  - article rendered per request ~1,360–1,670 req/s, Loco 1,801;
  - listing ~1,630 req/s, Loco 2,778;
  - search ~1,115 req/s, Loco 2,202 (Loco and Phoenix do no ranking,
    snippets or result count, Hammerwright does all three);
  - 1,000-article Markdown build on one core 1.14 s with pre-compressed
    copies, 0.66 s without; Hugo 0.78 s, Zola 0.64 s.
- **Unexplained, left open:** the search-index phase creeping from 0.74 s
  to 1.25 s over 25 builds, in the benchmark stack only (not reproduced
  outside it); and the 19 % difference in the article figure between two
  Hammerwright runs that differed only by a memory change, which the rig did
  not reproduce.

### Survive a sleeping database
- **Why:** the pool stopped checking connections on checkout for speed
  ("Faster request rendering and search"), so after a PostgreSQL restart it
  handed out connections to the old server: one failed query per pooled
  connection, a `500` each. And for the small host the database is to
  sleep when a site is idle, so "unreachable" becomes a normal state, not
  an incident.
- **Recover, without a ping per query** (`engine_db::health`). A query on
  the pool whose error says the connection went away (an I/O error,
  SQLSTATE `57P01`/`57P02`/`57P03`, class `08`) records a break time. From
  then on `before_acquire` checks (one round trip) only connections idle
  since before the break; a connection used after it is not checked again,
  so the steady state costs one atomic load per checkout. The failed query
  is closed (never given back to the pool) and run again on a fresh
  connection when that is safe: reads (`SELECT`/`WITH` without a
  data-modifying part, judged from the text only after a failure) always;
  writes only when the server said the session ended before the statement
  ran (`57P0x`, refused, broken pipe). An I/O error during a write is
  ambiguous (it may have committed), so it is returned, not retried; the
  form path below makes that case safe with a key. `BEGIN` is always
  retried, so transactions recover too. At most three tries.
- **Unreachable: fail fast.** Before a retry, one probe connection (2 s
  timeout; shared by all queries that saw the same break) says whether the
  server is there. If not, the database is marked down: every query fails
  at once with an "unavailable" error (instead of the pool's 10 s acquire
  timeout, during which sqlx retries refused connections), and one
  background task probes every 0.25–2 s until it answers, then marks it up
  and notifies watchers. The engine still needs the database to start
  (migrations); a stopped database during start is left to the sleeping-
  Postgres work.
- **Pages:** published files never touch the database. A page rendered per
  request whose render fails while the database is down is served from its
  published copy if `public/` has one (`/?q=…` of a published page),
  otherwise `503` with `Retry-After: 30` and `no-store`. Pages that render
  without the database (cached fragments) keep working.
- **Health:** `GET /_engine/health` reports the last known state (no
  query, so a load balancer polling it cannot wake a sleeping database);
  `?check` probes first. `engine doctor` connects (5 s timeout) and lists
  the spool. The spec's v0.9 health-check endpoint can grow from this one.
- **Form spool** (`engine_forms::spool`): a post goes to the database when
  it is up, with no disk write (spec). Only when the insert fails with an
  unavailable/disconnect error, or the database is known down, or older
  posts still wait in the spool (so order is kept), is it spooled: one
  JSON file per post, written to a temporary name, `fsync`ed, renamed, the
  folder `fsync`ed, then the visitor gets the normal `303`. Files 0600 in a
  0700 folder (`<site>/.engine/spool/forms`, or `ENGINE_FORM_SPOOL_DIR`);
  half-written temporary files are deleted on start. The byte limit is
  `engine_core::limits::form_spool_bytes` (1/32 of memory, 16–256 MiB,
  `[limits] form_spool_mb`), reserved with a compare-and-swap before the
  write, so concurrent posts cannot overshoot; a full spool answers `503`
  with a message and `Retry-After: 300`.
- **Exactly once:** every post (spooled or not) gets a random 128-bit key,
  stored in `engine_form_submissions.idem_key` (unique). The replay, oldest
  file first, does in one transaction: claim the key in
  `engine_form_replays` (`ON CONFLICT DO NOTHING`; already claimed means
  already replayed: just delete the file), insert the submission (a
  conflict on the key means the first, ambiguous insert did commit; its
  effects never ran, so they run now), and queue the receipt and notices
  (`Mailer::send_in`, the jobs table, same transaction). The file is
  deleted only after commit. A crash anywhere replays at most once more,
  and that replay finds the key claimed. `Hooks::submitted` gained the
  transaction for this. The replay runs when a post is spooled, when the
  database comes back (health watch), and every 5 s while posts wait;
  one at a time. Claims are pruned after 30 days.
- **Not spooled:** file uploads (media rows are in the database) and admin-
  made forms (their definition is): `503`. The rate limit cannot be read
  while the database is down; the spool's byte bound limits a flood.
- **Tested** by `crates/engine-cli/tests/outage.rs` through
  `scripts/check-db-outage.sh`, on a container of its own
  (`wrought-test-pgsleep`, port 55499, removed afterwards), since the
  shared `wrought-test-postgres` serves other suites: restart during
  traffic (no `500`, no response over 5 s), stop with posts (spooled,
  0600, replayed in order, mail queued once), engine killed between spool
  and replay, the same file replayed twice, a 1 MiB spool filled.

### Harden the form spool and the health endpoint (review, 2026-11-27)
- **A refused post no longer wedges intake.** The replay told "the
  database is unavailable" (stop, keep the post, try later) from "the
  database refused this post" (a constraint, data jsonb will not take)
  only by stopping in both cases, and `submit` spools while the spool
  holds anything, so one bad file sent every later post to the spool with
  the database up, for good. Now a refused post is tried
  `spool::MAX_TRIES` (3) times (one per replay round, 5 s apart or on the
  next post), then moved to `quarantine/` in the spool: still 0600, still
  counted against the byte limit (so a stream of bad posts cannot grow
  the disk use), logged, reported by `engine doctor` and the health
  endpoint (`quarantined`). The order guarantee holds for the posts that
  are not set aside. The rule "spool while older posts wait" stays (it is
  what keeps the order while a replay runs), but it can no longer stick:
  every waiting post is either written or set aside within three rounds.
- **The rate limit holds during an outage.** It was skipped when the
  database could not count, so one client could fill the spool and get
  receipts sent to any address it typed at replay. Now: (1) every spooled
  post passes an in-memory per-form, per-client limiter with the form's
  own `max_per_hour` (`engine_forms::outage`, at most 4,096 pairs, expired
  ones dropped, a new client refused when full); (2) one client may hold at
  most 1/16 of the spool's bytes (at least 64 KiB); (3) at replay each
  post is counted in `engine_form_events` in the replay's transaction, and
  a post over the hour's limit (live posts before the outage plus spooled
  ones) is stored but sends no receipt or notice (a `spam` event "rate
  limit (replayed)" is logged). The per-client byte counts start empty
  after a restart; the total limit still holds.
- **Health tells the public only the status.** `/_engine/health` answers
  everyone `{"status":"ok"|"degraded"}` with 200/503. The detail (last
  database error, outages, probes, the spool) goes only to a loopback
  caller without forwarding headers (`X-Forwarded-For`, `Forwarded`,
  `X-Real-IP`; Caddy always adds the first, so a request through the
  front door is never "local") or to a caller with `Authorization: Bearer`
  `ENGINE_HEALTH_TOKEN` (16 characters at least; compared in constant
  time). `?check` probes at most once per 10 s whoever asks; within that it
  answers from the last probe.

### Fix intermittent outage failures (2026-11-27)
- **(a) `500` instead of `503` during the outage test.** Template
  functions turned the query's error into a string
  (`Error::new(InvalidOperation, e.to_string())` in `list_items`,
  `get_item`, `search()`, `media()`, the forms and shop functions), and
  the build's `template_error` did the same to the minijinja error. The
  request path could then only go by the health flag, read *after* the
  render had failed, and a failure can leave that flag "up": the log line
  quoted with the failure ("the database is unavailable" for `/`) came
  from the restart phase, where a probe marks the database up again
  moments after the query was refused. In the stop phase the likely path
  is the checkout: after the restart every pooled connection idle since
  before it is pinged on checkout; dead ones are dropped and sqlx opens a
  new one, retrying the refused connection until the pool's 10 s timeout.
  `PoolTimedOut` never marked the database down and reached the template
  as text: `500`. Which connections are left idle depends on the traffic
  thread's timing, hence one failure in three runs.
- **Fix: classify by the chain, everywhere.** `engine_core::templates::
  fn_error` (and `fn_error_in`) build a template error that keeps its
  cause, `render_error` keeps the template error inside the render's
  `anyhow::Error`, and `any_cause` walks `source()` plus those kept causes
  (left out of `source()` so a logged chain does not print the same text
  twice). `engine_db::health::is_unavailable_any` / `is_unavailable_err`
  use it and also recognise the parts of a `sqlx::Error` that a
  `#[error(transparent)]` wrapper exposes without it (the marked
  `io::Error`, a `PgDatabaseError` with `57P0x`/`08xxx`). Every place where
  a database error can become the response now asks the chain: request
  renders (published copy or `503`), the engine UI's template failures,
  admin pages (`Admin::error`), its JSON endpoints, media pages, the
  admin gate (an unreadable session is `503`, not a redirect to sign in),
  account pages (`server_error`), the API (`internal`), forms, the shop
  and its webhooks. All `503`s carry `Retry-After: 30` (the engine UI adds
  it to any `503` page). A last layer turns a `500` into a `503` while the
  database is known to be down, for a handler that was missed.
- **Checkout fails fast.** Every PostgreSQL checkout goes through
  `pg_checkout` (and `Db::begin` through the same code): with idle
  connections in the pool it is a plain checkout; one that has to open a
  connection and is not done in 0.5 s, or that fails, asks one probe (at
  most one per 250 ms, shared), which marks the database down if it is, so
  a stopped database answers in about half a second, not after the pool's
  10 s, and the flag is right for the next request.
- **Deterministic tests:** `request::tests::template_function_unavailable_
  is_503_or_the_published_copy` (a template function failing with the
  unavailable error while the flag says up: `503` with `Retry-After`, or
  the published copy) and `a_template_function_keeps_the_database_error`
  (engine-content, both databases: `list_items` on a closed pool, which the
  health flag never sees, is recognised through the template error).
- **(b) "pool timed out while waiting for an open connection" opening a
  new SQLite file.** Not the health code: on SQLite it has no probe, no
  down state and no checks (`Health::local`), and c55a93e did not change
  the SQLite pool; no engine was left running (the outage test's engines
  are killed and waited for on drop, and nothing it starts uses
  `target/caching-work`). `strace` of `engine migrate` on a new file: the
  first connection makes four `fsync`s (rollback journal, folder, journal,
  database) to create the file and switch it to WAL, all inside sqlx's
  `connect_with`, whose deadline is the pool's 15 s acquire timeout. On
  this VM's disk a sync takes 2–8.6 s now and then, in bursts (the
  disk probe beside the repeat runs logged syncs of up to 10.6 s), right
  after the outage test removed its PostgreSQL container and volume. An
  existing WAL file opens with no sync at all.
- **Fix:** a new (or empty) SQLite file is made first on a connection of
  its own, which waits for the disk as long as it takes; the pool then only
  opens an existing file. Not a longer timeout: the pool's wait is about
  contention between connections, and the disk's syncs are no longer
  inside it.
- **Scripts:** `scripts/lib.sh` `stop_pid` (SIGTERM, wait, SIGKILL after
  10 s) for the engines of check-caching, check-memory and check-speed, so
  a script never exits while its engine still holds a port or a file;
  check-caching refuses to start when its port is taken (naming the
  process) and its trap is set before the engine starts.
- **Repeat runs** (`check-db-outage.sh` then `check-caching.sh`, back to
  back, with an 8 KiB `fdatasync` probe on the same disk): 5 rounds
  straight after each other, then 4 with both scripts pinned to two cores
  that two busy loops also occupy. Outage 9 of 9 passed, caching 9 of 9;
  the probe logged syncs of up to 10.6 s during them. The original
  failures were not reproduced before the fix (one clean baseline round);
  the causes above come from the code paths and the traces, and the
  deterministic tests force the first one.

### No error detail in responses (2026-11-27)
- **Why:** the admin's JSON endpoints (`blocksapi::server_error`, and
  `get_item` directly) answered a `500` with the whole error chain
  (`format!("{e:#}")`): SQL, table and column names, file paths and the
  database's own messages, to anyone signed in to the admin.
- **Rule:** an unexpected failure is logged with its full chain on the
  server (`eprintln!`, as before) and answered with a fixed message;
  `503` with `Retry-After` when the chain says the database is
  unavailable, as before. Messages written for the user (validation,
  conflicts, limits, a file refused for its type or size) still say what
  was wrong.
- **Sweep** (admin, API, forms, shop, account): fixed the admin JSON
  endpoints; the visual editor's preview (a render failure quoted the
  template or database error; now "could not be rendered", reason in the
  log); the API's list query (any error of the count went back as
  `400 bad_query` with its text: now only the query's own validation
  message does, and a failure from the database is the generic `500`/`503`,
  `ApiError::query`); a media upload in the admin and a form upload whose
  multipart body could not be read (`MediaError::Other`, which can carry
  I/O and database errors: now the admin's error page and "the upload
  could not be read"). The shop (`failed`), the account pages
  (`server_error`), the API's `internal` and the admin's HTML pages
  (`Admin::error`) already answered generically. OIDC errors are logged and
  shown as fixed messages already.
- **Tests:** `blocksapi::tests` (a chain naming a table and a path is not in
  the body; the unavailable case is still `503` with `Retry-After`) and
  `engine-api` `web::error_tests` (a database error in a list query is a
  `500` without its text; a validation error is still a `400` that names
  the bad value).

### Start on demand (2026-11-27)
- **Socket activation** (`engine_core::serve::activated_listener`): when
  `LISTEN_PID` is this process and `LISTEN_FDS` is 1, the listening socket
  is fd 3 (taken once; more than one socket is an error naming the
  `.socket` unit). Otherwise the engine binds its own port: one code path,
  both ways. Units in `deploy/systemd/` (`hammerwright-site@.socket`/`.service`,
  `hammerwright-wake@.timer`/`.service`, `host.toml.example`); none is installed
  on any machine by the project.
- **Listen first** (`serve::Starting`). `engine serve` takes the socket and
  starts an early server before it touches the database. It answers
  published files at once. A request the files cannot answer, or a file
  asked for with a query (it may be a page rendered per request), waits
  for the start (at most 10 s, `START_WAIT`) and is then handed to the full
  server; while the database is unreachable it gets the outage answer at
  once (published copy, else `503` with `Retry-After: 30`). The CLI tries
  the database (`engine_db::reachable`: one connection, 2 s at most, no
  pool, so a stopped server is told in milliseconds, not after the pool's
  10 s), backing off 0.25–2 s, then connects, checks the migrations and
  wires the features; only then is the full router installed, so nothing
  that needs the database or a migration is served before. A server that
  answers and refuses (password, missing database) or missing migrations
  is still an error. Handover: the full server accepts on a duplicate of
  the same socket and the early one stops taking connections (the kernel
  queues meanwhile; nothing is refused); requests it still holds go to the
  full router. Steady state has no extra layer (the early server is gone),
  so the speed guard is unaffected.
- **Ready is not "the port is open"** any more: the port answers from the
  first millisecond. A deploy or test that needs the whole engine waits for
  one request that needs it (`GET /_engine/health` waits for the start, as
  above); the tests' `serve` helper does that.
- **Not covered while starting:** a form post while the database is
  unreachable *at start* gets `503` with `Retry-After`, not the spool (the
  spool needs the form definitions and their validation, which are wired
  after the database). Once started, the outage path and spool are as
  before.
- **Deferred:** the search index check (`ensure_built`) runs beside
  serving instead of before it.
- **Idle exit** (`engine_core::host`): a host setting only,
  `ENGINE_IDLE_EXIT_SECONDS`, else `/etc/hammerwright/host.toml`
  (`ENGINE_HOST_CONFIG`; `[defaults]` and `[sites.<ENGINE_SITE_ID>]`). Never
  read from `site.toml`. Off by default. Idle means no request counted for
  the period, no job running (`engine_jobs::running`), and no post in the
  form spool while the database is up (posts waiting for a down database
  do not keep it awake; the next start replays them first thing). The exit
  is a graceful shutdown: requests in flight finish, then the job workers
  are stopped and finish theirs; status 0, so `Restart=on-failure` leaves
  it to the socket.
- **SIGTERM** is handled like Ctrl+C (graceful, status 0).
- **Scheduled jobs:** `hammerwright-wake@.timer` starts the service every 5
  minutes; schedules are rows with a due time, so each one that came due
  while the engine was stopped is enqueued once on waking and run; then the
  idle exit applies again. Schedules are at most the timer's interval late.
- **Cold start** (`scripts/check-coldstart.sh`, release build, `cms`
  preset, `examples/cms-site` on PostgreSQL; `scripts/coldstart.py`
  measures from just before the process is created to the first byte; 15
  starts per case, median): published page under socket activation 7.9 ms
  (max 13.8), the same with the database down 7.2 ms, normal start 8.6 ms;
  first page rendered per request with PostgreSQL warm 94.1 ms (max 141).
  Then 5 runs of the script with the budgets set (75 starts per case):
  published-page medians 7.5–23.2 ms (the high ones while the machine was
  loaded), first per-request page medians 94–114 ms (max 255 ms). Budgets:
  40 ms and 200 ms (medians). The final 5 runs before the commit (all
  passed): published page 7.4–14.9 ms medians under activation, normal
  start 8.1–32.7 ms (two slow runs: this VM's start-up noise, the same
  binary), first per-request page 84–153 ms (max 289 ms). The 40 ms budget
  is within 1.3x of the worst median seen; a noisy runner can raise it with
  `HAMMERWRIGHT_COLDSTART_BUDGET_MS`.
  The spec's 200 ms target for a published page is met with a wide margin.
  CI: `host.yml` job `cold-start` (budgets overridable by repository
  variables for a slower runner).
- **Tests:** `crates/engine-cli/tests/startup.rs` (socket-activated start
  through `systemd-socket-activate`, normal start with idle exit off still
  running after the quiet period, SIGTERM during a request whose body is
  still arriving: answered, then exit 0, idle exit on: exit 0 after the
  period and not while requests come), `outage.rs`
  `start_with_the_database_down_then_up` (published page about 0.1 s after
  the start with PostgreSQL stopped, `503` with `Retry-After` for a
  per-request page within 3 s, everything served about 0.2 s after the
  database answers; the outage file now runs its tests one at a time, as
  they share the container), `engine_core::host` unit tests.

### Spool form posts during start (2026-11-28)
- **Why:** a post that arrived while the database was unreachable at the
  engine's start got `503` ("Start on demand": the spool needed the form
  definitions and validation, wired after the database). With a sleeping
  PostgreSQL that is the normal case, not an incident.
- **What is needed without the database:** the definitions come from the
  site's `forms/*.toml` and the built-in forms (`engine_forms::load_files`),
  validation is pure, the CSRF check of a signed-out visitor is the
  double-submit cookie. Only two things lived in the database: the
  time-trap key (`engine_key("forms.stamp")`) and admin-made forms.
- **The key:** the full engine writes it beside the spool
  (`<spool>/stamp.key`, 0600 in the 0700 folder, temporary file, `fsync`,
  rename; rewritten only when it differs). `Forms::offline` reads it; with
  no file yet (the very first start of a site) there are no early forms and
  posts get `503` as before. The key only signs anti-spam stamps; it sits
  next to the posts it protects, readable by the engine's user only.
- **The early server** (`Starting::early`) takes an optional router that
  answers what the published files cannot while the database is
  unreachable (or the start took longer than `START_WAIT`): the forms
  router over `Forms::offline`, with hooks that know no visitor and render
  no page (errors are shown as text), and the outage answer as fallback.
  `submit` with no store spools every valid post (`db_down`); it asks the
  database nothing while the health flag says it is down (no honeypot or
  spam event rows, no rate-limit count: these go to the log, the in-memory
  limiter and the replay's count, as in any outage).
- **Same limits, one spool:** the spool is opened once before the early
  server and handed to the full engine's forms; the in-memory per-client
  hourly limit is one `Arc` shared by both (`share_outage_limit`), and the
  per-client byte share and the total are the spool's own. Order and
  exactly-once are unchanged (the replay takes the start's posts first).
- **Still `503`:** a name the files do not have (it may be an admin-made
  form, defined in the database), a multipart post (files are media rows),
  and a post whose token is not the anonymous cookie's (a signed-in
  visitor: the session is in the database); all with `Retry-After: 30`.
- **Tested** in `outage.rs` `start_with_the_database_down_then_up`: the
  engine started once with the database up keeps `stamp.key` (0600); then,
  started with PostgreSQL stopped, 20 posts are spooled (0600) and the 21st
  gets `429`, an invalid post `422`, a forged stamp `422`, an unknown form
  and a bad token `503`; once the database is up all 20 are written once,
  in order, with 40 mail jobs (receipt and notice each).

### Sleeping Postgres watchdog (2026-11-28)
- **What:** for sites that are not web apps, the hosting admin can have a
  site's own PostgreSQL stopped when unused and started on demand
  (spec, "Start on demand"). Host settings only (`engine_core::host`,
  `/etc/hammerwright/host.toml`, per site by `ENGINE_SITE_ID` or in
  `[defaults]`): `db_sleep_seconds` (0/absent: off, the default),
  `db_wake_command`, `db_sleep_command` (argv, no shell, `{site}`
  replaced), `db_wake_timeout_seconds` (60). Separate from
  `engine_idle_exit_seconds`. Never read from `site.toml`. A
  `[defaults]` `db_sleep_seconds` does not apply to an `app`-preset engine:
  a web app sleeps only with its own `[sites.<id>]` entry.
- **Mechanism: the engine is the watchdog; the host gives a wake/sleep
  command pair.** Shipped: `deploy/hammerwright-db-hook wake|sleep
  systemd:<unit>|docker:<container>`, `deploy/systemd/hammerwright-pg@.service`
  (Type=notify, `KillSignal=SIGINT`, `SendSIGKILL=no`, `TimeoutStopSec=
  infinity`), a polkit rule letting the engines' user start/stop
  `hammerwright-pg@*.service` only, and `deploy/compose.site-db.yml`
  (`restart: "no"`, SIGINT). The Docker target sends SIGINT and waits
  (`docker wait`), never `docker stop` (its timeout ends in SIGKILL).
  No new daemon. Ingotyard (read-only, looked at) defines no control
  interface for this; its per-site Postgres containers fit the Docker
  target.
- **Alternatives considered.** (1) `systemd-socket-proxyd` in front of
  PostgreSQL with `--exit-idle-time` and `StopWhenUnneeded=` on the
  server: no privilege needed and any client wakes it, but it judges idle
  by open connections only. The engine's pool keeps connections open, so
  it would have to close them on its own idle judgement anyway; a backup
  over the Unix socket bypasses the proxy and could be cut off; the proxy
  adds a hop (and a process) to every query of a site that does not
  sleep unless set up per site; and Docker has no equivalent. (2) A
  supervisor inside the PostgreSQL container controlled through a shared
  socket: a small daemon of our own, for Docker only. (3) A host daemon
  watching all sites: a new long-running component. The command pair
  works the same for systemd, Docker and anything else, keeps the
  decision where the knowledge is (the engine knows its queries, jobs,
  spool and publishes), and costs a site with sleeping off nothing.
- **Use and demand** (`engine_db::sleep`, `Health`): with sleeping on,
  every checkout outside `sleep::quietly` counts as use (one relaxed
  `fetch_add`; with it off, one relaxed load of the `counting` flag).
  Background work runs `quietly` (task-local, or thread-local for
  blocking work): the job workers' housekeeping, schedule tick and claim
  poll, the publish listener's safety poll (now: a quiet look at the change
  log, a batch only if there is work), the search index check. Quiet
  queries never wake a sleeping database and get the outage error at
  once; the worker and listener loops simply wait for `wait_up()` while it
  sleeps. Jobs that run (spawned tasks) are use.
- **Sleep** (`sleep::watch`, every idle/10, 0.1-5 s): after
  `db_sleep_seconds` with no counted use, no running job
  (`engine_jobs::running`), the form spool empty, no `hold_awake` guard
  (a publish batch), the database up: compute the next due job quietly
  (schedules and queued jobs of the kinds this process's workers handle;
  due now: not now), mark it asleep (`begin_sleep`: counts as down; demands
  wait), check that none of the pool's connections is in use and that the
  server has no other client session (`pg_stat_activity`, excluding this
  process's sessions by their `application_name`, now
  `hammerwright-engine-<pid>`: a backup, `engine migrate`, `engine build`, a
  `psql`, another site's engine all keep it awake), write
  `<site>/.engine/db-sleep.json` (0600: since, next due), run the sleep
  command (300 s at most). A failed command: if the server still answers,
  it is up again; if not, it counts as asleep (the next demand wakes it);
  the error is kept for the health detail. On the engine's idle exit the
  database is put to sleep at once (same checks): the engine is its only
  user.
- **Wake** (`Health::wake`): a checkout that finds it asleep (not quiet)
  starts the wake and waits up to `WAKE_WAIT` (10 s, the same as the start's
  `START_WAIT`); one wake in flight whoever asks; the wake runs the
  command, then one probe connection every 50 ms until it answers (bounded
  by `db_wake_timeout_seconds`); then the up flag, and pooled connections
  from before are checked on checkout (`broke`). Waiters see either the
  up flag or the end of the wake; a failed wake is not run again for 10 s
  (`WAKE_RETRY`): requests in between get the outage answer at once, no
  herd of commands or connection attempts. Form posts never wait: the
  health flag says down, so they go to the spool, and `replay_forever`
  starts the wake. `/_engine/health` reports asleep as `ok` and never
  probes a sleeping database; `?check` neither.
- **Start while asleep** (`db::connect_when_reachable`): if the state file
  says asleep and no job is due, the engine does not touch the database:
  phase `Asleep`, published pages served, a request the files cannot
  answer is a demand (pages wait up to 10 s, form posts go to the spool
  at once), the next due time wakes it, and the engine's idle exit applies
  meanwhile. So the 5-minute `hammerwright-wake@.timer` start with nothing due
  never wakes the database. An unreachable database with sleeping on is
  woken by the command (once per `WAKE_RETRY`, on demand).
- **Visible:** loopback health detail `database.sleep` (asleep, sleeps,
  wakes, wake_failures, last_wake_ms, last_sleep_error, and `last_error`
  "wake failed: ..."); `engine doctor` prints the setting and the state
  file (asleep for, next job due, "LAST WAKE FAILED: ...") without
  connecting.
- **Cost for a site with sleeping off:** none on the request path beyond
  one relaxed atomic load per checkout (the `is_down` check was already
  there); the speed guard holds (numbers below). A small install gets no
  new process, thread or dependency (the commands use `std::process`, no
  new tokio feature).
- **Found on the way:** the pool's own idle count is no guide to "in
  use" (a connection goes back a moment after its query), so busy
  sessions of this process are read from `pg_stat_activity` too (state
  not `idle`). Every early `is_down` check on the query paths (`Tx::begin`,
  `Conn::acquire`, the pooled and held executors) goes through the same
  `sql::usable`, so a demand from any of them wakes the database.
- **Measured** (`scripts/check-db-sleep.sh`, this VM, PostgreSQL 17 in
  Docker, `postgres:17`, debug build of the engine; 5 passing runs of the
  final code, 5 wakes each):
  - **Wake** (asleep to the first page rendered per request, engine
    running): medians 1227, 1227, 1276, 1326, 1470 ms; single wakes
    1138-1702 ms, plus one in five runs around 10 s. The engine's own part
    after the server answers is about 0.2 s (log: "awake after" 0.86-1.35
    s); the rest is `docker start` (0.6-0.8 s by hand, eight cycles) and
    PostgreSQL's start (0.2-0.5 s). The 10 s outliers are `docker start`
    itself (one of eight hand cycles took 7.2 s), not the engine; the
    systemd target skips Docker. Budget: 3000 ms on the median (about 2x
    the worst median seen), `HAMMERWRIGHT_DBSLEEP_BUDGET_MS` to change it.
  - **Engine started with the database asleep** (a request needing it):
    1.4-9.1 s to the first such page (the wake plus connect, migration
    check and wiring); the high values coincide with slow `docker start`s.
  - **Memory freed while asleep:** the container's whole use, 33.1-38.1
    MiB (`docker stats`, idle PostgreSQL 17 with one small site) on every
    run; nothing of it while stopped.
  - **Wakes on an idle site:** 0 in 20 s of idle with job workers, the
    publish listener and the search check running (container start time
    unchanged), and 0 when the engine was started with the database
    asleep and nothing due. Due jobs wake it: with the engine's hourly
    `engine.cleanup` schedule, once an hour.
  - Put to sleep 5.1-8.0 s after the last use with a 2 s idle period
    (the watchdog's steps plus PostgreSQL's shutdown checkpoint); a post
    sent while asleep was answered in under a second and written 1.5-2.0
    s later.
  - With sleeping off nothing changes: the speed guard held (7176 /
    1092 / 2474 req/s against floors 4400 / 750 / 1550), memory 24.5 MiB
    RSS (budget 28), cold start medians 8.8-15.1 ms.
- **Not done:** the systemd units and the polkit rule are shipped but
  were not installed or run on this machine (no units are installed by
  the project); only the Docker target was exercised. A shared
  PostgreSQL server never sleeps (other sites' sessions keep it awake),
  by design.

### PostgreSQL only: SQLite removed (owner, 2026-11-28)
- **Decision (owner):** PostgreSQL is the only database. The `static`
  preset needs no database at all; `cms` and `app` come with PostgreSQL
  (Docker or a dedicated server). Reason: one code path, one SQL dialect,
  no duplicate implementation. This supersedes "SQLite parity" (v0.5),
  the v0.8 roadmap item "SQLite everywhere" and the dual-backend parts of
  "Queries: one statement catalogue checked against both backends" and
  "`Db` is a struct over a pool enum".
- **Removed:** the sqlx `sqlite` feature and with it libsqlite3-sys and
  `sqlx-sqlite` from every build (`cargo tree --workspace --all-features`
  has no SQLite; `scripts/check-features.sh` now fails if one appears;
  Cargo.lock still lists them as sqlx's unused optional dependencies, as it
  lists `sqlx-mysql`); the `db-sqlite` feature of engine-cli and
  engine-core and the `postgres`/`sqlite` features of every library crate
  (engine-db always builds its PostgreSQL pool; the feature that switches
  the database layer on is engine-cli's `db-postgres`, which `content`,
  `auth`, `forms`, `media` and `jobs` now enable themselves); 11
  `migrations/sqlite/` folders (8 engine crates, 3 examples); every SQLite
  text of the statement catalogue; `scripts/test-sqlite.sh`; the
  `test-sqlite` and `queries-sqlite` CI jobs.
- **Simplified (no one-variant enum, no dead trait left):**
  `engine_db::Backend` is gone, with `Db::backend`, `Tx::backend`,
  `TestDb::backend`, `testing::test_backend`, `TestDb::create_postgres`
  and `postgres_only`. `Db` holds a `PgPool` (no pool enum); `Row` wraps a
  `PgRow`; `FromRow` and `Col` are the PostgreSQL bounds (the per-backend
  helper traits are gone); `Sql` has one `text`; `statements!` takes
  `NAME = "sql";` only. `Ex` keeps its three variants (pool, transaction,
  held connection), which are real. Every `migrations(backend)` became
  `migrations()`; `migrate::site_dir`/`site_migrations` take the site
  only; `engine types sync` writes one migration. `DbConfig::from_site`
  lost the site-folder argument (it only resolved SQLite paths).
  `Timestamp` lost its text encoding. The in-process change signal
  (`Db::notify_changed`), the database-file watch and the two-second poll
  of the publish listener are gone (`LISTEN` plus the minute's safety
  poll remain), and so is engine-publish's `notify` dependency. The
  search index lost its FTS5 path (`fts5_query`, the `QUERY` and `CLEAR`
  statements, a second row type); `visitor_query` is the one place a
  visitor's words are cleaned. The run-time guards "jobs/payments need
  PostgreSQL" (`require_pg`, `refuse_on_sqlite`, the payments check) and
  the SQLite notes in `engine serve` are gone. The tag index and the search
  index always take their array statements; deleting an item always locks
  its row first. Statements that only existed as `PG_*` twins lost the
  prefix (`UPSERT_PAGES`, `CLEAR_TAGS_OF`, `ASYNC_COMMIT`, `BULK_UPSERT`,
  `PRUNE`, `PAGE`, `PAGE_HEADLINE`).
- **Kept on purpose:** the site folder `migrations/postgres/` keeps its
  name, so existing sites need no change (the runner reads only it). The
  migration texts and their checksums are unchanged (the media change-log
  trigger's text is byte for byte the old PostgreSQL one). A site whose
  `migrations/postgres/` is empty still gets the whole schema on its next
  `engine types sync`.
- **A site that asks for SQLite** (`[database] url` or
  `ENGINE_DATABASE_URL` starting with `sqlite:`) is refused when its
  configuration is read, before anything connects: "names a SQLite
  database, and this engine no longer supports SQLite (since 0.8
  PostgreSQL is the only database). Create a PostgreSQL database for the
  site (`engine new --preset cms` writes a compose.yml that runs one in
  Docker; or use a PostgreSQL server), set ENGINE_DATABASE_URL (or
  [database] url in site.toml) to its postgres:// URL, then run `engine
  migrate`. The site's migrations/sqlite/ folder is no longer used."
  (password redacted). `engine doctor` shows the same message under
  Database and points out a leftover `migrations/sqlite/` folder. There is
  no data converter: content is re-entered or put in seed files.
- **One command for a new site's database:** `engine new <dir> --preset
  cms|app` writes `<dir>/compose.yml` (PostgreSQL 17, project
  `hammerwright-site-<slug>`, a named volume, `127.0.0.1:<port>` with the port
  the first free one of 15432-15531, below the kernel's ephemeral range;
  a 144-bit random password from the OS, written only into that folder)
  and puts the matching `url` under `[database]` in its `site.toml`; it
  prints `docker compose up -d --wait`, then `engine migrate && engine
  content seed`, then `engine dev`. `ENGINE_DATABASE_URL` still overrides
  the line (production, or a server one already runs). A connection error
  on a site with a `compose.yml` adds "is the site's PostgreSQL running?
  Start it with `docker compose up -d --wait` in <dir>".
  **Rejected:** `engine new` or `engine dev` starting Docker themselves
  (the engine would shell out to Docker, start containers as a side effect
  of scaffolding, including in CI and in the check scripts; one documented
  command is clearer and the spec's "started by `engine new`" is now "a
  compose file written by `engine new`, started with one `docker compose
  up`"); a Unix-socket-only compose file with no published port and no
  password (Unix sockets in bind mounts do not work with Docker Desktop on
  macOS); `POSTGRES_HOST_AUTH_METHOD=trust` (any local user could connect);
  an embedded database (owner: none; see "PGlite evaluation").
- **Tests ported, none deleted.** Before: 338 tests in 56 test binaries,
  the same 338 in the SQLite and the PostgreSQL suite (the SQLite suite
  skipped the PostgreSQL-only ones). After: 338 tests in the same 56
  binaries, per binary the same number, all passing on PostgreSQL (the
  test names differ in exactly the four below). SQLite-only tests were
  replaced by PostgreSQL ones with the same purpose:
  `sqlite_paths_resolve_against_the_site` → `sqlite_urls_are_refused_with_
  what_to_do`; `sqlite_text_sorts_like_time` → `parses_and_formats`;
  `fts5_queries_are_quoted` → `visitor_queries_are_cleaned`;
  `only_postgres_features_are_postgres_only` (catalogue) →
  `statements_are_postgresql_only` (no `json_each`, `sqlite_master`,
  `strftime`, `GLOB`, `BEGIN IMMEDIATE`, `AUTOINCREMENT` left in any
  statement). Tests that used a SQLite file as the easy database now use a
  throwaway PostgreSQL database: `themes::every_preset_and_theme_builds`
  (each `cms`/`app` theme on its own database; it also checks that `engine
  new` writes `compose.yml` for those presets only), `s3::keys_in_site_
  toml_are_refused` (an unreachable `postgres://` URL: the check comes
  before any connection), and the OIDC end-to-end test (its nine
  registered ports are now one pool). `TestDb::create_postgres` callers use
  `TestDb::create`.
- **Scripts and CI:** `scripts/check-caching.sh`, `check-editor.sh`,
  `check-a11y.sh` and `check-front-door.sh` create throwaway databases
  (`hammerwright_check_<tag>_<pid>`) on `wrought-test-postgres` and drop them on
  exit (`scripts/lib.sh`: `check_db`, `drop_check_dbs`); with
  `HAMMERWRIGHT_PG_URL` set they use that server through `psql` instead and
  start no container. `scripts/test-postgres.sh` and `check-queries.sh`
  take `HAMMERWRIGHT_PG_URL` the same way (then no Mailpit, MinIO or Dex: those
  tests skip). In `ci.yml`, `test-postgres` and `queries` replace
  `test-sqlite` and `queries-sqlite`, and `a11y` and `caching` get a
  database, each from a `services: postgres` container (PostgreSQL 17;
  `--shm-size=256mb` for the suite; a service takes no command line, so it
  keeps 100 connections and the suite runs with
  `ENGINE_TEST_DB_CONCURRENCY=4`). A self-hosted `ubuntu-latest` runner
  must support service containers (CONTRIBUTING.md). The benchmark lost
  its `wrought_sqlite` target and SQLite cold builds; `bench/compose.yml`
  defaults to the stack's PostgreSQL; old results keep their SQLite rows
  (labelled historical in the docs).
- **`cargo deny` / `cargo audit`:** `deny.toml` and `.cargo/audit.toml`
  had no entry that existed only for SQLite (RUSTSEC-2026-0459 in
  libsqlite3-sys was fixed by upgrading in 0.6, never ignored), so nothing
  was dropped; `cargo deny check` passes.
- **Size and memory** (release builds, this machine, the old and new
  binaries measured back to back; idle = after the warm-up of
  `scripts/check-memory.sh`, `static` serving the static blog, `cms` the
  cms example on `wrought-test-postgres`):
  - `static`: 6,538,904 → 6,538,840 bytes (64 bytes less: a shorter
    timeline text); idle RSS 7.7-8.5 MiB before and 7.9-8.3 MiB after over
    five runs each, anonymous 948-1012 and 996-1024 KiB: the same within
    noise. No database code in it before or after (`cargo tree`).
  - `cms`: 29,292,696 → 25,275,064 bytes (-4.0 MB, -13.7 %: the bundled
    SQLite, sqlx's SQLite driver, the second statement texts and the
    embedded `migrations/sqlite/` of the example); idle RSS 26.9-27.3 MiB
    → 25.1-25.2 MiB, anonymous 4.3-4.4 MiB both. `check-memory.sh`: 22.4
    MiB against its 28 MiB budget.
  - Speed guard after the change: 7441 / 1068 / 2229 req/s (file /
    render / search) against floors 4400 / 750 / 1550; cold start medians
    7.2 and 8.2 ms, 99.3 ms for the first request-rendered page.
- **Candidates not done** (each a change of its own, with a measurement):
  - Compile-time checked `sqlx::query!` again: with one database the
    original objection (two offline data sets) is gone, but builds would
    need `DATABASE_URL` or committed `.sqlx/` data, which v0.5 removed on
    purpose; the catalogue test covers the same mistakes.
  - Times bound from Rust (`at > $3` with `Timestamp::now()...`) instead
    of `now()` in SQL: kept; it also makes statements testable at a fixed
    time.
  - Public structs carry times as `String` (`YYYY-MM-DDTHH:MM:SSZ`), a
    leftover of text times; `Timestamp` everywhere would touch templates
    and the API.
  - `lower(title) LIKE ... ESCAPE` in the admin list search could be
    `ILIKE`, with a `pg_trgm` index for large tables (needs `CREATE
    EXTENSION pg_trgm`, a superuser step on some managed servers).
  - `status` and `op` columns as PostgreSQL enum types, slug checks as a
    domain type, `CAST($n AS TEXT)` parameter casts written `$n::text`:
    cosmetic or a migration for every site, no measured gain.
  - `NOTIFY` could carry the change id so the publisher skips one read of
    the change log; the log stays the source of truth either way.
  - The site migrations folder could become plain `migrations/` (would
    move every existing site's files).
  - The `Arg` enum could give way to sqlx's `PgArguments` directly; it is
    also what lets a broken-connection retry run the same arguments again,
    so it stays until that is redesigned.

### PGlite evaluation (research only, 2026-11-28)
- **Asked:** whether PGlite (PostgreSQL compiled to WebAssembly) could make
  a `cms` site zero-setup locally, now that PostgreSQL is the only
  database. Judged against "no second implementation for the same job"
  and "the engine builds and runs without Node". Nothing was added; no
  dependency, no code.
- **What it is:** ElectricSQL's build of PostgreSQL (the real server code,
  no Linux VM) to WASM, packaged as a TypeScript/JavaScript library
  (`@electric-sql/pglite`, under 3 MB gzipped) for browsers, Node.js and
  Bun. Data lives in memory, in IndexedDB (browser) or in a folder (Node,
  Bun). The project calls itself beta on its own pages (electric.ax).
- **Without Node?** Not as shipped. The library is the JavaScript host of
  the WASM module (Emscripten glue, its file system, the query and
  protocol entry points). A Rust server would have to embed the `.wasm` in
  a runtime of its own (wasmtime or wasmer) and reimplement that host
  interface: a second PostgreSQL runtime inside the engine, kept in step
  with PGlite's releases. No maintained Rust embedding was found (searched
  2026-11-28; not verified in depth). The engine must build and run
  without Node, so `pglite-server` (`@electric-sql/pglite-socket`, a
  Node.js process) is out as a dependency, though a developer could run it
  by hand.
- **Wire protocol:** PGlite processes PostgreSQL protocol messages, and
  `pglite-socket` exposes them on TCP or a Unix socket, so sqlx could
  connect unchanged. But PGlite is a single-connection database: the
  socket server multiplexes several clients over that one session, which
  its own documentation says does not cover every case; no SSL. The
  engine's design assumes real sessions: a pool (renders pin a connection,
  builds render on several threads), a separate `LISTEN` connection for the
  publisher and the job workers, `FOR UPDATE SKIP LOCKED` between workers,
  advisory locks in `engine migrate`, `SET LOCAL synchronous_commit`,
  `application_name` and `pg_stat_activity` for the sleeping database.
  Under a multiplexer, transactions and `LISTEN` of different clients
  share one backend; whether that is safe for these uses was not tested.
- **Extensions:** the engine needs none beyond core PostgreSQL: PL/pgSQL
  (triggers), `tsvector`/`websearch_to_tsquery`/`ts_rank`/`ts_headline`
  with the `english` (Snowball) configuration, `jsonb`, arrays, unlogged
  tables. PGlite lists contrib extensions (pg_trgm, pgvector, PostGIS and
  others) as loadable; whether the full-text dictionaries other than
  `simple` and `english`, and `ts_headline`, behave as on native PostgreSQL
  was not verified.
- **Performance and durability:** one backend, one thread: every query of
  every client is serialised, so publish batches, builds and requests
  queue behind each other, the opposite of "never trade performance for
  resource saving". WASM runs slower than native code (no measured figure
  here). Durability rests on the host's file layer (Emscripten's file
  system over Node's `fs`); how `fsync` and crash safety map to the disk
  was not verified, and the docs present PGlite for development, tests and
  embedded apps rather than as a server for live sites.
- **Recommendation: do not adopt.** It would be a second way of running
  the database with different concurrency, durability and failure modes,
  and either a Node.js dependency or a WASM host to maintain in the
  engine: a second implementation for a job the shipped `compose.yml`
  already does with the real server (one `docker compose up`). Revisit
  only if a maintained native embedding with real multi-session support
  appears, and then only as a development and test convenience behind the
  same wire protocol, never as a production backend.
- **Not verified here** (research only: PGlite was not installed or run,
  and the engine's rules keep Node out): the current PGlite release and
  its PostgreSQL major version, the multiplexer's behaviour with sqlx's
  pool, `LISTEN/NOTIFY` across socket clients, the text-search
  dictionaries, speed against native PostgreSQL, and crash safety. Sources: pglite.dev (about, API, extensions,
  pglite-socket pages) read on 2026-11-28.

### Benchmark re-run on the PostgreSQL-only build (2026-11-28)
- **What:** one run of the harness as designed (`--group core`, then
  `--group extended`) at commit `435d3a3`; results in
  `bench/results/results.json` and `results-extended.json`, the previous
  files kept in `bench/results/2026-11-27/`. No tuning, no engine change.
- **Idle memory read once settled (method change):** `resources.profile`
  read "idle" 5 s after a warm-up and "idle after" 10 s after the last load;
  the engine trims freed memory 10–20 s after its last request, so both
  were too early. Now: 60 s without requests, then a reading every 15 s
  until two in a row agree within 2 % (total and anonymous; 0.1 MiB at
  least), at most eight more readings; the readings are recorded under
  `settle`. The 20-sites-on-one-PostgreSQL step waits the same way. Every
  stack settled at the first pair. Cost: about 2.5 minutes per profiled
  stack (core run 102 minutes instead of 66). Idle figures before this
  date are therefore not comparable; the docs say so.
- **Outliers repeated, not published:** the core run's Drupal search (3.3
  req/s against 10.3 minutes later in the same run) and Loco cold start
  (8.5 s against 0.78 s before) were re-measured with `--targets
  drupal,loco` and merged with `bench/merge.py`
  (`results/rerun-2026-11-28-drupal-loco.json`): 10.1 req/s and 0.58 s.
  Drupal's search turned out bimodal (one measurement near 10, one near 3
  in each run); both are reported. Side effect of `merge.py`: fields the
  re-run could not fill (`images.phoenix`, `images.rails`,
  `disk_mb.astro_*`) were overwritten with nulls; none is in a published
  table.
- **The run now records its commit** (`commit`, `uncommitted` in
  results.json).
- **Regressions found, not investigated** (docs, "Changes since the
  2026-11-27 run"): published files through `engine serve` −6.5 %
  (article) and −9.7 % (listing) with 8 % more CPU per page; the
  request-mode engine holds 16.2 MiB after its load tests against 10.7.

### Rename to Hammerwright (2026-11-28)
- **Decision:** the product is Hammerwright (was Wrought) and its serving
  stack Ingotyard (was Bloomery), in one commit with no behaviour change
  beyond the names. Crate names (`engine-*`) and the `engine` binary stay;
  Cargo metadata names the product only in each crate's `description`.
- **Renamed:** prose (README, docs site, spec, CONTRIBUTING, GOVERNANCE,
  SECURITY, ARCHITECTURE, LICENSE-MIT, CHANGELOG top matter and Unreleased,
  templates, admin and CLI strings, comments); the spec folder `wrought/`
  → `spec/`; variables `WROUGHT_*` → `HAMMERWRIGHT_*` in scripts, tests,
  the engine (`HAMMERWRIGHT_TAGCHECK`, `HAMMERWRIGHT_PAGEFIND`), Caddy files
  (`HAMMERWRIGHT_DOMAIN`, `HAMMERWRIGHT_PORT`) and the workflows, including
  the GitHub repository variables they read (`vars.HAMMERWRIGHT_*`);
  `/etc/wrought/` → `/etc/hammerwright/`, `/srv/wrought/` →
  `/srv/hammerwright/`, `/usr/local/lib/wrought/` →
  `/usr/local/lib/hammerwright/`, the system user `wrought` →
  `hammerwright`; `deploy/hammerwright-site.caddy` (snippet
  `hammerwright_site`), `deploy/hammerwright-db-hook`,
  `deploy/systemd/hammerwright-{site@.service,site@.socket,pg@.service,wake@.service,wake@.timer,db-sleep.rules}`;
  `application_name` `hammerwright-engine-<pid>`; cookies
  `__Host-hammerwright_{session,csrf,oidc}`; headers
  `X-Hammerwright-Fragments` and `Hammerwright-Signature`; the user agent
  `hammerwright/<version>`; the `<hammerwright-video>` element, the
  `hammerwright-components` CSS layer, `/pagefind/hammerwright-start.js`,
  the editor's `#hammerwright-editor` and `data-hammerwright-*` markers
  (bundle rebuilt); the compose project `hammerwright-site-<slug>` that
  `engine new` writes; the release signing principal and namespace
  `hammerwright-release`; throwaway check databases
  (`hammerwright_check_*`, `hammerwright_memcheck_*`, ...); the benchmark's
  `bench/hammerwright/` build folder, its compose services
  (`hammerwright`, `hammerwright-tool`, `hammerwright-db`), its database
  user and work folders; package metadata (`editor/package.json`).
- **Kept, to finish when the GitHub repository is renamed (owner's
  go-ahead):** the repository URL `github.com/kovirlabs/wrought` and what
  must match it: `Cargo.toml` (`repository`), README (badge, clone),
  CONTRIBUTING.md, CHANGELOG.md (compare links), docs/site.toml,
  docs/content/docs/{architecture,benchmarks,content-types,getting-started,project,releases}.md,
  examples/static-blog/content/_index.md,
  crates/engine-core/builtin/components/footer.html and the spec; the
  folder name `cd wrought` after a clone (README, getting-started.md).
  Also the Ingotyard repository URL `github.com/kovirlabs/bloomery`
  (README.md) and the docs domain `wrought.kovirlabs.org` (docs/site.toml,
  crates/engine-cli/tests/gallery.rs), which need the owner's DNS.
  **Done 2026-11-28:** the owner gave the go-ahead and the GitHub
  repositories were renamed to `kovirlabs/hammerwright` and
  `kovirlabs/ingotyard`; the URLs and the `cd hammerwright` clone step
  now use the new names. The docs domain and the local folder are still
  as they were.
- **Kept: test and benchmark containers.** Names `wrought-test-*` and
  `wrought-bench-*` (containers, compose projects, networks, volumes,
  images; the benchmark's volumes `wrought-pg`, `wrought-pg-socket`),
  and names derived from that prefix: `wrought_test_*` test databases,
  `wrought-test-*` buckets and MinIO keys, the dex clients `wrought-test`
  and `wrought-public` (deploy/dex/config.yml, mounted into the running
  `wrought-test-oidc`). The credentials of the test PostgreSQL (user,
  password and database `wrought`) must match the running
  `wrought-test-postgres` and are kept wherever they name a test server:
  scripts/{lib,test-postgres,check-*}.sh, deploy/compose.postgres.yml,
  .github/workflows/ci.yml (kept the same as local), README.md,
  docs/content/docs/content-types.md and examples/{cms-site,shop,small-app}/README.md.
- **Kept: data.** `bench/results/` unchanged; the benchmark's target and
  result keys (`wrought`, `wrought_markdown`, `wrought_postgres_*`, ...;
  `--targets wrought`) stay in bench/run.py and bench/report.py so the
  scripts still read the recorded results, and docs/content/docs/benchmarks.md
  keeps `wrought-db` and `wrought_shared_pg` as the report prints them.
- **Kept: would change behaviour.** The comment line of every migration
  (`crates/*/migrations/postgres/*.sql`, 13 files): the runner checksums
  the whole file, so editing one breaks databases that applied it. The
  key-derivation label `wrought site key v1: totp secrets`
  (crates/engine-auth/src/sitekey.rs): changing it would make stored TOTP
  secrets unreadable.
- **Kept: the English word and history.** "wrought iron" in example
  content, tests and the spec (the slug `why-wrought-iron` and its file);
  CHANGELOG sections of released versions; DECISIONS entries about naming
  (v0.1 crate naming, the 2026-11-26 name check) and facts about the
  owner's stack (compose project `wrought`).
- **Operators:** rename `WROUGHT_*` variables (including the GitHub
  repository variables), move `/etc/wrought/host.toml` and
  `/etc/wrought/sites/`, `/srv/wrought*`, `/usr/local/lib/wrought/`,
  reinstall the systemd units and polkit rule under the new names with
  the `hammerwright` user, and update Caddy mounts of the snippet. The new
  cookie names sign everyone out once; webhook senders using the fake
  provider's header must send `Hammerwright-Signature`.

### App crate API (2026-11-28)
Roadmap v0.8, "App crate API": a site can be its own Rust crate that
registers handlers, queries, jobs, hooks and CLI tasks on the engine;
compile-time crates are the plugin model.
- **Decision: the API lives in `engine-cli`, which became a library plus
  the `engine` binary.** `engine_cli::App` is the public API; `main.rs` of
  the stock binary is `App::new().run()`, the empty app, and a site
  crate's `main.rs` is the same call with registrations in between. Why
  there and not in `engine-core` or a new thin crate: all the wiring
  (which features exist, the server's router, the job worker's table, the
  publish listener, form hooks, migrations, the command line) already
  lives in `engine-cli`; `engine-core` depends on no feature crate by
  design and could not name a database pool, a job or a publish report;
  a new facade crate would either duplicate the wiring or re-export
  `engine-cli` with nothing of its own. The crate keeps its name
  (`hammerwright-*` names are a v1.0 task); it re-exports what the API is
  made of (`axum`, `clap`, `minijinja`, `serde_json`, `tokio`, `anyhow`,
  `engine_core` and the feature crates it uses) so a site gets the
  engine's versions.
- **Features are the site crate's choice:** it depends on
  `engine-cli` with a preset or features, as the stock build does, and
  each registration method exists only with the features it needs
  (handlers, queries and migrations with a database feature; `job` with
  `jobs`; `on_publish` with `publish`; `on_form_submitted` with `forms`;
  `command` always). A missing feature is a compile error, not a runtime
  surprise.
- **Resolved at startup, nothing added per request.** `App::run` stores
  the registrations in a process-wide `OnceLock` before the command line
  is parsed; each part is used where the engine already assembles the
  same thing: handlers are axum `MethodRouter<Context>`s mounted on the
  server's router next to the engine's routes (so a request costs what
  axum's routing costs, no table of our own and no `dyn` call beyond the
  handler itself); queries are one template function added only when the
  site registered queries; job handlers join `engine_jobs::Handlers`;
  publish hooks run in a task of their own subscribed to the publisher's
  existing broadcast (spawned only when there are hooks, so a slow hook
  never delays a page); form hooks are called from the existing
  `FormHooks::submitted`. A site that registers nothing runs exactly the
  stock code paths (`router()` returns `None`, no extension, no task).
- **Handlers are plain axum handlers** with `State<Context>`. Reasons:
  every extractor and response type works and is documented upstream; the
  engine's own routes are axum routers, so site routes share the 503
  mapping of database outages, `cache_safety` (`private, no-store` by
  default) and the start-on-demand path for free. `Context` carries the
  pool, sessions and accounts (`auth`), rendering through the site's
  templates (on the blocking pool, one pinned connection per render,
  bounded by the pool size like `request` pages), fragment eviction by tag,
  the job queue and the mailer. `HandlerResult` gives `?` with the
  "no error detail in responses" rule. Paths under the engine's routes
  (`/_engine/`, `/admin`, `/account`, `/api/v1/`, `/media/`) are refused
  at registration. CSRF is the handler's job for cookie-authenticated
  unsafe methods (documented, with `same_origin`); a JSON API without
  cookies needs none.
- **Named queries return rows as JSON made by PostgreSQL**
  (`SELECT to_jsonb(q) FROM (<sql>) AS q`, one round trip). This handles
  every column type without decoding code in the engine and keeps the
  query's order (a plain projection of the subquery). Arguments bind with
  their template type; other types are cast in the SQL. Each query is
  prepared when the site starts (build, serve), the same idea as the
  statement catalogue test: a typo fails the start with the query's name.
  During a whole-site build a (query, arguments) pair runs once (memo, as
  `media()` does).
- **Cache tags through the change log, with one engine change:** a
  query declares the tags pages using it depend on (`c:signups`). A
  site's own table gets the existing `engine_record_change('<name>')`
  trigger; `tags_for_change` now gives a kind the content registry does
  not know (a site table, or `media`) the collection tag `c:<kind>` as
  well as `i:<kind>:<id>`, so a list made by a named query is
  republished when a row is added. The extra tag costs one more key in the
  tag-index lookup per changed row; for media it matches nothing (no page
  records `c:media`). No new invalidation path was built: inserts from a
  handler, a job or `psql` all publish the same way, fragments are
  evicted by the same broadcast, and `on_publish` hooks see the batch.
- **Hooks use what exists; before-save hooks are not built.** The
  engine has two event points: the publish batch (content saved anywhere,
  rows of triggered tables) and the accepted form post (including spooled
  posts at replay). Both are hooks now, async, errors logged, never
  changing the visitor's answer. A hook before a content save (validate,
  veto) needs a hook point inside `engine_content::Store` used by the
  admin, the API and the CLI alike; that is the "model lifecycle"
  (validations, hooks/signals) of v0.9 and is left to it. The form hook
  runs outside the replay transaction, so delivery is at least once
  (documented: put retryable work in a job).
- **Migrations:** `App::migration(name, sql)` embeds a migration
  (`app/<name>`), applied after the engine's and before the site folder's
  `migrations/postgres/`, which work as before (including `types sync`).
  The site folder's migrations stay the place for generated ones; embedded
  ones let a crate ship its tables with its code.
- **Commands:** a `clap::Command` plus a function; `--site` is added
  unless the command has one; engine command names are refused. The
  command line is now built from `Cli::command()` with the site's commands
  added and dispatched by name before the derive parser sees the matches,
  so the engine's commands, help and the feature-missing message are
  unchanged.
- **Registration errors stop the binary before anything runs** (collected
  and printed by `run`), instead of panicking in a builder: a site sees
  every mistake at once.
- **The example (`examples/custom-app`) is a workspace member but not a
  default member.** `--workspace` (CI's clippy and test jobs) checks,
  lints and tests it; a plain `cargo build`/`cargo test` does not build it.
  Its cost under `--workspace --all-features` is one more link of an
  `app` binary: every crate it uses is already compiled for `engine-cli`.
  Side effect worth knowing: `cargo test --workspace` without
  `--all-features` now builds `engine-cli` with the `app` preset (Cargo
  unifies features across members), so the database tests in
  `engine-cli` are compiled there too and skip without
  `ENGINE_TEST_DATABASE_URL`, as they do under `--all-features`.
- **Not designed out:** `engine generate` can write an app crate's
  `main.rs` and handler files against this API; `engine routes` can list
  the registry's routes next to the site's; real-time (SSE) can be a
  handler kind on the same router with the same `Context` and the publish
  broadcast; a test client can drive `app::router` with `tower::oneshot`
  without a socket. An `askama` path (deferred in v0.6 until a library API
  existed) can now be a registration of compiled templates for named
  routes.

### Generators and engine routes (2026-11-28)
Roadmap v0.8, "Generators" (`engine generate` scaffolds types, routes,
handlers, forms, jobs and mailers) and, under developer experience,
`engine routes`.
- **One command, `engine generate <kind>`, with the same contract for
  every kind:** plan the files to create and the files to edit, refuse to
  replace an existing file unless `--force` (and then write nothing at
  all, rather than half a scaffold), `--dry-run` lists the plan, then write
  and check. The check is what the engine would do next anyway: load
  `site.toml`, load the type registry and write the type's migration with
  `engine_content::schema::sync` (the same code as `engine types sync`, so
  a generated migration is the one `types sync` would have written). A
  failed check restores every file and removes the folders it made, so a
  refused type leaves no `types/x.toml` behind to break the next build.
  Edits (appending `[[routes]]`, a `pub mod` line, a registration) are
  never "overwrites": they are refused only when they would duplicate (a
  route path already in `site.toml`, a path or job already registered).
- **Templates of the generated files are files in `crates/engine-cli/
  generators/`, embedded with `include_dir`**, with `__token__`
  placeholders replaced by plain string substitution. Not minijinja: the
  generated HTML templates are themselves Jinja, and a second syntax
  would need escaping in every one of them. The parts that depend on the
  fields (the type's TOML, the item page's markup per field type, a
  payload struct) are built in Rust, where each field type is one match
  arm. A unit test checks every template is embedded; the integration
  test runs every generator.
- **Handlers and jobs need an app crate; converting is an explicit step,
  `engine generate app`.** Generating Rust into a site that is not a crate
  would silently turn a no-Rust site into one that needs a toolchain, a
  `Cargo.toml` with an engine version and a build; a generator that does
  that as a side effect surprises. So `generate handler|job` on such a site
  stops with a message naming `engine generate app`, and `generate mailer`
  writes the templates (useful on their own with `Mailer::send`) and says
  how to get the sender. `generate app` writes `Cargo.toml` (engine-cli
  from crates.io at this version's minor, or `--engine-path` for a
  checkout; `--features`, default `app`), `src/lib.rs` with `pub fn app()
  -> App`, `src/main.rs` calling it, a test and `/target/` in
  `.gitignore`.
- **A generated crate is a library plus a thin binary.** Registrations live
  in `lib.rs`, modules are `pub mod`: a generated sender or job helper
  that nothing calls yet is not dead code (a binary-only crate would fail
  `clippy -D warnings` on every fresh scaffold), and tests can reach
  `app()`. Hand-written crates with everything in `main.rs` (like
  `examples/custom-app`) still work: the generator registers in whichever
  of `lib.rs`/`main.rs` has `App::new()`, and marks a mailer module of a
  binary-only crate `allow(dead_code)` until it is used.
- **Registration is a text edit right after `App::new()`, then rustfmt.**
  Parsing Rust (syn) to insert one chained call would add a dependency and
  still lose comments' places; the chain after `App::new()` is the one
  place every app has. The line is inserted there (a one-line
  `App::new().run()` is split), module declarations go after the last
  `mod` or `use`, and `rustfmt --edition 2024` formats the written files
  when it is on `PATH` (a missing rustfmt is a note, not an error). A unit
  test covers the shapes (one-line chain, multi-line `use`, comments).
- **Generated tests need no database.** A handler's test runs the crate's
  own binary with `routes --json` and checks the path and method are
  registered (it proves the registration was accepted: `App::run` stops
  on a refused one before any command); a job's test reads a sample
  payload; a mailer's test renders its templates with
  `engine_mail::MailTemplates` and sample data. They run in plain `cargo
  test`; HTTP-level tests against a throwaway database stay what
  "Testing an app crate" describes (a test client is a later task).
- **Generated JSON handlers check the origin with
  `engine_core::serve::same_origin`.** It lived in `engine_core::web`,
  which only the `request` feature compiles, so an app with `jobs` and
  `mail` but no `request` could not call it; moved to the always-compiled
  `serve` module and re-exported from `web` (no caller changes).
- **`engine routes` reads, it does not render.** Pages come from
  `site.toml` and `content/` with the same template and mode rules as the
  build's route table (re-implemented in a few lines rather than calling
  `routes::build_routes`, which fails on a mode the build lacks: a listing
  should say "needs the `publish` feature" next to the route instead);
  cache tags come from the last build's `.engine-manifest.json` (exactly
  what each page recorded; pattern routes show `i:<type>:*` plus the
  generalised tags of their built pages); no database connection, so it
  works on a laptop without PostgreSQL. There was no `build --routes`;
  `build -v` prints the rendered route table and stays.
- **Handlers' methods come from the registration.** axum's
  `MethodRouter` has no accessor for its methods; its `Debug` output names
  each method's endpoint (`None` when absent). `App::route` reads that
  once, at registration, and a unit test pins the format (`get`, `post` +
  `delete`, `any` as `*`), so an axum upgrade that changes it fails a test
  instead of listing wrong methods. `HEAD` is folded into `GET`.
- **The engine's own endpoints are one table in `routes.rs`**, filtered by
  the features compiled in, with the admin as one line (`/admin/`, about
  forty screens: listing them would bury the site's own routes). A test
  checks every listed path is under a prefix the App API reserves, so the
  table and the reserved list cannot drift apart silently. A listed
  endpoint may still need configuration to be live (`[[auth.oidc]]`,
  `[shop]`); its note says so.
- **The stock binary cannot see an app crate's handlers** (they are
  compiled into the site's own binary). `engine routes` on an app crate
  run with the stock `engine` notes that and names `cargo run -- routes`.
- **Testing the generated crate compiles it for real.** The integration
  test makes a static site an app crate on this checkout with features
  `jobs,mail` (no admin, media or image codecs: the smallest engine with
  handlers, jobs and mail), then runs `cargo fmt --check`, `clippy
  --all-targets -D warnings` and `cargo test` in it, offline, with the
  workspace's `Cargo.lock` (same versions, nothing fetched), the pinned
  toolchain's binaries first on `PATH` (the temporary crate has no
  `rust-toolchain.toml`) and its own target folder,
  `target/generators`: Cargo holds the workspace target folder's lock for
  the whole outer `cargo test`, so a nested build there would wait
  forever. The first run builds that engine once (about six minutes on a
  24-thread machine); later runs reuse it (well under a minute). With a
  database it migrates, builds and serves the crate's binary and calls
  both generated handlers over HTTP.

### Real-time (2026-11-28)
Roadmap v0.8, "Real-time" (server-sent events with htmx, driven by the same
change feed and cache tags as publish) and "One database" (real-time on the
site's PostgreSQL, no Redis).
- **A feature and a crate of its own:** `realtime` (`engine-realtime`;
  engine-core marker), needs the database like `forms`; in the `app`
  preset, not in `cms` (a cms site adds it with `--features cms,realtime`;
  it costs one `NOTIFY` per publish batch, so a preset that rarely needs it
  does not pay for it). Every `any(content, auth, forms, jobs, media)` gate
  of engine-cli gained `realtime`, so a build with only `realtime` serves
  an app crate's handlers and the endpoint.
- **Events come from the publish reports, not the raw change log.** The
  task that already evicts fragments for each `PublishReport` hands the
  batch's tags to the hub after the eviction, so an event arrives after
  the page is written and the cache is clean: a region fetching again gets
  the new content. No query per change, nothing on the publish path (the
  report task runs beside it). A rebuild or a template change is a
  `reset` (every region fetches). An app crate's `Context::evict` sends a
  change for its tags, `Context::notify` / `JobContext::notify` /
  `engine_realtime::notify` a message with an optional JSON payload.
- **Between processes: `NOTIFY engine_realtime`** from the process that
  published (or evicted, or sent the message), with its origin (pid and a
  random key) so it skips its own; the others hand the event to their
  subscribers and, for a change, drop their own fragments of those tags
  (otherwise a region refetching on another node would get a stale
  fragment). PostgreSQL's 8000-byte payload limit: tag lists are split
  over several notifications, a message's payload is at most 4 KiB, a
  batch of more than 256 tags is sent as a reset. Local subscribers get the
  event directly, before the round trip.
- **One `LISTEN` connection per process, only while it has subscribers.**
  It connects when the first subscriber arrives and closes 60 s after the
  last one left (`listener.rs`), on its own one-connection pool
  (`Db::pg_listener`, as the publish listener). Not shared with the
  publish listener: that loop runs publish batches inline, so an event
  would wait for a batch (a rebuild: seconds), and it exists only with
  `publish`; the speed of events wins over one connection, and with nobody
  subscribed there is none at all. Subscribers never hold a connection.
- **Ids and resume.** Event ids are `<epoch>-<seq>`. The epoch changes
  whenever events of other processes may have been missed (a new listener
  session after a lost connection, the database asleep, the listener
  closed for lack of subscribers), and at start. A reconnect with
  `Last-Event-ID` (header from the browser's own reconnect, `last=` from
  the page's script after it closed a stream) of the current epoch, still
  covered by the history (recent events, 16 buffers' worth of bytes), gets
  the events of its tags since; otherwise a `reset`. A lost listener
  session sends `reset` to the subscribers once listening again. Not
  covered, inherent: the moment between a page's render and its stream
  opening (a region catches up on the next change).
- **Fan-out in memory, bounded in bytes.** Each event is formatted once
  (one `Bytes`, shared by reference count) per tag; one mutex guards the
  subscriptions, the history and the counter, so "subscribe and replay"
  and "publish" are exclusive (no event lost or doubled for a subscriber
  that arrives meanwhile); events are rare next to requests. A subscriber's
  queue counts its bytes: past `[limits] live_buffer_kb` it is
  disconnected (what was queued is still sent, then the stream ends; the
  browser reconnects and resumes or resets). Its queue cannot grow past
  that; the kernel's socket buffers fill first, so a stalled client is
  dropped after its socket buffers plus the cap (the integration test
  sends 4 KiB messages to a client that does not read: dropped, the server
  keeps nothing more for it, the other subscriber unaffected).
- **Limits scaled to the machine** (`engine_core::limits`): buffer 1/32768
  of memory, 16 to 64 KiB (an event is ~100 bytes); subscribers as many as
  fit 1/16 of memory with every buffer full, 256 to 65536 (512 MiB: 16 KiB
  and 2048; 8 GiB: 64 KiB and 8192; 256 GiB: 65536). More get `503` with
  `Retry-After`. `engine doctor` prints both and the open-file limit;
  `serve` raises its soft open-file limit to the hard one (every stream is
  a socket; systemd's soft default of 1024 would bind long before
  memory). Heartbeat: a comment line every 25 s (proxies close silent
  connections after 60 s); `retry: 3000`.
- **Tag rule: public tags only on the engine's endpoint.** Public: the
  site's content types and vocabularies (`c:<type>`, `i:<type>:<id>`,
  `s:<singleton type>`), which are the content of published pages, plus
  what an app crate declares with `App::live_public` (`c:board`,
  `i:game:*`). Everything else (`media`, a site's own tables, anything
  personal) gets `403`. Events carry the tag (and a message's payload),
  never content: the region fetches through its normal route and that
  route's access checks. Residual, documented: an event says *when* a
  tag's data changed (a draft save of a published item changes its tag
  too), and a payload reaches everyone following the tag. Private tags are
  streamed by the site's own handler after it checked the visitor
  (`Context::live(tags, headers, query)`, tags chosen by the handler, never
  taken from the request), and a region's `endpoint` points the page's
  stream there.
- **Sleep and idle (start on demand, sleeping database).** An open stream
  is not use: it is counted as one request when it opens and never after
  (heartbeats are not requests). The idle exit happens on schedule; the
  new `ServeConfig::on_shutdown` (called when the server begins to stop,
  before the graceful shutdown waits for requests in flight) ends every
  stream with `bye` (`{"idle":true}` for the idle exit), since axum's
  graceful shutdown would otherwise wait for them for ever. The page's
  script then stays quiet until the visitor does something (key, click,
  focus, scroll, the tab shown again), so an open tab does not start a
  socket-activated engine again by itself; after a restart (`idle:false`)
  it reconnects after 2-5 s. The sleeping database's watchdog ignores
  streams (no query, no checkout; the `LISTEN` session is this process's
  and idle, so `pg_stat_activity` does not count it); the listener waits
  for the database to wake and then resets its subscribers. The hosting
  admin can choose otherwise per site or in `[defaults]` with
  `live_keeps_awake = true` (host.toml only): an open stream then keeps
  the engine (idle exit) and its database (watchdog busy) awake. Tested:
  idle exit with a stream open (bye, exit 0), and with
  `live_keeps_awake` (still running 5 s past the quiet period, exits
  once the stream closed).
- **The client: one module, no htmx dependency.** TagAction (the shipped
  behaviour library, 0.2.0) was checked: it has no fetch, no swap and no
  event source, and htmx is bundled only in admin builds. So the
  `live_region` component (group App UI, `features = ["realtime"]`, from
  engine-realtime's template folder; hidden in the visual editor, as it
  needs a page's data) renders `<div id data-live>` and loads
  `live_region.js` (content-hashed under `/_engine/components/`, ~5 KB):
  one `EventSource` per page per endpoint, refetch of `data-live-src` or
  the page itself (revalidated: `no-cache` and the page's ETag), the
  children of the element with the region's id swapped in (scripts
  removed), a 50 ms debounce per region, `aria-busy` while fetching,
  `aria-live` only on request. htmx works with it: a region with `hx-get`
  gets an htmx `live` trigger; `data-live-swap="none"` and the
  `hammerwright:live` DOM event leave it to the page's own script.
- **No WebSockets.** Nothing needs browser-to-server messages over the same
  connection: a page changes data through ordinary requests (forms,
  handlers), which keep CSRF, sessions, the outage path and rate limits as
  they are. SSE reconnects and resumes by itself, passes every proxy,
  needs no new dependency (axum's `ws` feature pulls in tungstenite and a
  SHA-1) and no upgrade handling at the front door. A collaborative editor
  would be the concrete need; it could add a route on the same hub.
- **Front door.** `hammerwright-site.caddy` routes `/_engine/live` first,
  to the engine with `flush_interval -1` and without `encode` (the
  compression writer holds small writes back). The response also sends
  `X-Accel-Buffering: no` for nginx and `Cache-Control: no-store`.
- **No `engine generate` kind for a live fragment.** A live region is one
  component call around content a template already renders; its fragment
  route, if any, is what `generate route` already writes. A generator
  would write one line.
- **Cost when nobody subscribes:** nothing on the request path (the hub is
  touched only by the publish report task and the endpoint); one
  `pg_notify` per publish batch with tags, in the report task; no
  listening connection; the history is not kept. Speed guard
  (`scripts/check-speed.sh`, this VM): `cms` 7245 / 1115 / 2242 req/s
  (file / render / search; floors 4400 / 750 / 1550); the same run with
  `cms,realtime` compiled in 6936 / 1165 / 2382, within the run-to-run
  noise both ways.
- **Tests:** unit tests of the hub (fan-out by tag, payloads, resume and
  reset, the slow subscriber dropped at its byte cap, the limit and
  closing, own messages skipped, remote changes evict), of the wire format
  (splitting under the limit, payload cap, tag check), of the query and
  pattern parsing, the limits at the three machine sizes and with
  overrides, and the host setting. `engine-cli/tests/realtime.rs`
  (PostgreSQL): the cms example with a live region; 403/400 for tags that
  are not public or not tags; an `engine content set` reaches a
  `c:article` subscriber as an event after the list page holds the new
  title (about 0.56 s from the command's start, which includes the CLI's
  own start and connect); another process's `NOTIFY` with a payload; a
  `Last-Event-ID` reconnect replays, an unknown id resets; the slow
  client; the idle exit and `live_keeps_awake`. Browser
  (`scripts/check-realtime.sh`, headless Chromium through Playwright):
  the region shows an edit without a reload, the rest of the page
  untouched, one stream per page, no script errors, straight against
  `engine serve` and through the shipped Caddy configuration.
- **Not done:** regions added to the page after it loaded (an htmx swap)
  are not picked up until the next page load; focus inside a region is
  lost when it is swapped. (Cross-process fragment eviction used to happen
  only while a process had subscribers; since v0.1.1 every serving process
  listens, see "Several engine nodes on one database".)

### Dev server tools (2026-11-28)
Roadmap v0.8, "Developer experience", first half: `engine dev` serves the
whole app, rich dev error pages, the query log with N+1 detection, mail
previews in the browser. (`engine routes` and `engine doctor` existed;
`engine console`, seeds, fixtures, a test client and factories are the
next task.)
- **`engine dev` runs `server::serve`, not a copy of it.** `ServeOptions`
  gained `dev: Option<DevServe>` (the tools, the live-reload version, the
  build options, TagCheck); `engine serve` passes `None`. Whether a site
  needs that server is one function (`server::wanted`), used by both
  commands, so `dev` and `serve` cannot disagree about which server a site
  gets. Under `dev` the server also: sets `ServeConfig::live_reload` (the
  existing `/_engine/reload` and `no-store`), re-renders after template
  changes as `serve` does and, without a publisher, writes the `build`
  pages again (`builder::build_site_with` with the same extensions; `serve`
  leaves them to `engine build`), then bumps the reload version and runs
  TagCheck. Job workers always run. A site without a database keeps the
  static dev server (same layer, same rebuild loop as before). The first
  build is `build_any`, the same as `engine build`; a failed one is
  printed and the server starts anyway.
- **App crates: no Rust hot reloader.** The crate's binary *is* the engine,
  so changed Rust needs it rebuilt and restarted. `engine dev` says so at
  start (when the site folder has a `Cargo.toml`) and when `src/` or
  `Cargo.toml` changes, naming `cargo watch -x 'run -- dev'`. Restarting
  from inside would mean `engine dev` running Cargo and supervising its
  own replacement: a second, fragile process model for the one case Cargo
  already handles.
- **Dev is decided by the command, never by configuration.** The switch is
  `engine_core::dev::enable_for_engine_dev()` (doc-hidden), called by
  `dev::run` and nothing else; no `site.toml` key, no environment variable.
  The layer is `ServeConfig::outer` and the `/_engine/dev/` routes are
  merged only when `ServeOptions::dev` is set, which only `dev::run` does.
  So a site cannot ship it switched on, and "No error detail in
  responses" holds for `engine serve` by construction. The integration
  test runs the same site under both commands and checks `serve`'s
  answers byte for byte (500 body, 403 body, no overlay, `/_engine/dev/`
  is a 404).
- **Errors reach the page as a response extension.** `app::Error` (handler
  `?`) and `request::failed` (request renders) keep the `anyhow::Error` on
  the response (`engine_core::dev::ErrorDetail`) when dev is on; nothing is
  attached otherwise and the body is unchanged either way, so production
  output is identical. The layer turns such a `500` into the page: chain,
  the innermost template's file and line (`templates::error_location`,
  which walks the same causes as `any_cause`, so an error in an include
  or a component names that file) with six lines either side (site file,
  else the built-in one), the request (cookie values and authorization
  hidden), and the queries. A client asking for JSON without HTML gets the
  chain as text. A `500` a handler built itself carries nothing; the page
  says to look at the terminal. Other crates' errors (admin, forms, shop)
  can attach theirs the same way later.
- **Query log: recorded at the one place every query runs.** Every query
  goes through `engine_db::sql::Query`'s methods (feature crates never
  touch the pool, "Queries" decision), so recording there covers the
  engine's catalogue statements, per-type SQL and an app crate's named and
  ad-hoc queries alike. `Query` carries the statement's catalogue name and
  a `#[track_caller]` location from `Sql::q`/`Sql::bind`/`query()` (the
  Rust call site, free: a pointer); `App::query` names its runs
  `App::query("name")` (only under dev: the name is formatted then). The
  request's log is a `tokio::task_local` entered by the layer and carried
  into blocking renders by `engine_core::dev::carry` (a thread-local while
  the closure runs: template functions block on their queries on that
  thread); the four `spawn_blocking` sites of request rendering, handler
  renders and render-on-miss use it. Only statement text is kept (bound
  values never: they are the visitor's data); at most 2000 queries per
  request; the last 100 requests in memory. Template-level call sites
  (which `{{ }}` ran the query) are not recorded: minijinja's state does
  not expose the line, and the statement name plus Rust location already
  say which function to look at.
- **N+1 = the same statement text, whitespace collapsed, at least N times
  in one request; N = `engine dev --n-plus-one`, default 5.** Values are
  parameters, so the text is the shape; no SQL normalisation is needed for
  the engine's own queries, and an app that interpolates values into SQL
  is not something to encourage with smarter matching. 5 rather than 2
  (Bullet) because a page legitimately calls the same lookup a few times
  (three `get_page` calls for a nav); the flag lowers it. Warned on the
  terminal (with the first call site), on the overlay and on the request
  page.
- **Cost on `engine serve`: one relaxed atomic load per query**
  (`dev::current()` returns `None` before touching the task-local), two
  more pointer-sized fields in `Query`, and nothing else: no layer, no
  route, no allocation. Speed guard (`scripts/check-speed.sh`, this VM,
  `cms`, two runs): 7650 / 1012 / 2814 and 7972 / 1319 / 2686 req/s
  (file / render / search; floors 4400 / 750 / 1550; the Real-time entry's
  run was 7245 / 1115 / 2242): within the run-to-run noise.
- **Overlay and pages are server HTML, no script of their own.** The
  overlay is one `<aside>` link added before `</body>` of successful HTML
  responses (pages that are not files also get the live-reload script, as
  request pages and handlers never had it); the body is buffered only
  then (16 MiB cap, compressed responses untouched). `/_engine/dev/`
  (requests), `/_engine/dev/requests/<id>`, `/_engine/dev/mail/...` are
  plain pages, axe-checked.
- **404 near matches** come from `routes::list` (the same listing as
  `engine routes`, read per 404, dev only): edit distance between paths,
  where a `{param}` segment takes the requested segment at its place,
  within half the path's length (at least 3); the eight nearest, and all
  routes under a fold. A refused `/_engine/live` stream gets per-tag
  verdicts from the server's own `Public` rule and the rule spelled out.
- **Mail: captured in the worker, after the queue.** `Mailer::capture_into`
  (dev only) makes `deliver` keep the message (built by the same
  `message()` as the SMTP path, so headers are what would have gone out)
  in an in-memory ring of 200 and makes `configured()` true, so account
  messages use the mailer too. Capturing after the queue (not in `send`)
  keeps the job queue, retries and payload scrubbing exercised as in
  production; a dev server never sends, whatever `ENGINE_SMTP_URL` says.
  Residual, documented: an `engine serve` or `engine jobs work` on the same
  database would deliver jobs it picks up. Previews render each template
  with `templates/mail/<name>.sample.json` (site, else built-in; the
  built-in templates ship theirs, `generate mailer` writes one) through
  `Mailer::render`, sending nothing; HTML parts are shown in a sandboxed
  frame served with `Content-Security-Policy: sandbox`.
- **Tests:** unit tests of N+1 grouping, the off state (nothing current,
  nothing attached), `error_location` through an include, near-route
  matching with patterns, hidden cookie and authorization values, the
  source excerpt, the mail capture ring and header parsing, and every
  built-in mail template previewing with its sample.
  `engine-cli/tests/devserver.rs` (PostgreSQL): the small-app example
  under `engine dev` serves request pages and the reset form with the
  overlay and live reload; a template error shows chain, file, line 3 and
  its source; JSON clients get text; six runs of one statement give the
  N+1 warning on the overlay, the request page (6 times, a `.rs:` call
  site) and the terminal; a 404 suggests `/updates/`; a refused live tag
  is explained per tag; a password reset is captured (headers, the reset
  link, HTML served with `CSP: sandbox`) and templates preview. Then the
  same site under `engine serve` answers as before. axe (WCAG 2.2 AA,
  three views) over the dev pages: 0 violations.
- **Who sees the tools (security review, 2026-11-28).** An automated
  review flagged `/_engine/dev/mail/{id}` and `/_engine/dev/requests/{id}`:
  captured mail holds reset and sign-in links, request pages queries and
  headers, so a page on another site using DNS rebinding (its own name
  pointed at `127.0.0.1`) could read them, and so could the network when
  `engine dev --host 0.0.0.0`. Fixed with one gate (`DevTools::gate`) used
  by the pages (a layer on their router, whatever wraps it) and by the
  outer layer for everything it adds: (a) the `Host` (or the HTTP/2
  authority) must be `localhost`, a loopback address literal, any port, or
  the host of `ENGINE_PUBLIC_URL` / `[site] base_url`; otherwise the
  production answer (`404` for the pages, the response untouched
  otherwise). (b) When the listen address is not loopback, a 256-bit
  random token made per run (`getrandom`, hex) is needed too, compared
  with `subtle` in constant time; the terminal prints the tools' address
  with `?token=`, which answers `303` to the same path with an `HttpOnly`,
  `SameSite=Strict`, `Path=/` cookie (so links work and the token leaves
  the address bar). Exposed, any address literal is accepted as `Host`
  (rebinding needs a DNS name; the token covers the network), else only
  loopback ones. The rich `500` needed (a) too, and gets (b) with it: its
  chain can carry SQL, file paths and values, and the request section the
  headers; the 404 suggestions, live-refusal explanation and overlay are
  behind the same gate for simplicity (one rule: either a request may see
  the tools or it gets `engine serve`'s answer). Recording and the
  terminal's lines are unchanged (the terminal is the developer's). Unit
  tests drive the router and the layer with `tower::oneshot`: allowed and
  refused hosts (rebinding names, an address beyond loopback, none),
  token absent/wrong/right, the redirect's cookie flags, the cookie under
  another name, and the `500` and `404` detail per case.
- **Not designed out (next task):** `engine console` can open a
  `RequestLog` scope around each statement to show the same timing; a
  test client can drive the router with the layer to assert query counts
  (`dev::repeated` is public); seeds and fixtures can use `Mailer`
  capture to assert mail without Mailpit.

### The start's handover dropped connections (2026-11-28)
Two full `scripts/test-postgres.sh` runs each had one test fail with an
empty HTTP answer just after an `engine serve` started (once in `app`,
once in `realtime`, right after a start with a 2 s idle exit); alone they
passed, CI was green.
- **Cause: an engine bug in listen first, not the tests.** The early
  server (`serve::Starting::early`) ran `axum::serve` with a graceful
  shutdown on `Phase::Ready`. Graceful shutdown does two things: stop
  accepting, and tell every connection it holds to shut down, which hyper
  does at once for a connection with no request in progress. Both servers
  accept on the same socket around the handover, and axum only notices
  the signal a task hop later (and `select!` picks a ready accept at
  random), so a connection the early server accepted in that moment, its
  request not read yet, was closed with no answer; so was a browser's
  kept-alive connection from the start (a form post on it would fail, a
  `GET` the browser retries). The tests' `serve` helper waits for
  `/_engine/health` (answered just after `Ready`) and the next request
  comes microseconds later, so on a loaded machine it sometimes landed in
  that window.
- **Reproduced:** a stress loop (200 starts, four clients opening
  connections across the handover, CPU burners on every core) got 6 empty
  answers in 862 connections before the fix, 0 after; a unit test with a
  kept-alive connection from the start fails before the fix
  deterministically.
- **Fix:** the early server's listener (`UntilReady`) stops accepting at
  `Ready` and drops its copy of the socket, but its connections are not
  shut down then: they go on being answered by the full router (as held
  requests already were) and end with the full server, through a
  `closing` signal sent when it begins to stop (shutdown or idle exit), so
  the idle exit is not held up by them. No retry, no sleep. Tests:
  `connections_taken_while_starting_are_answered_after_the_start`,
  `idle_exit_is_not_held_up_by_an_early_connection` (engine-core).

### Console, seeds and fixtures (2026-11-28)
Roadmap v0.8, "Developer experience": "`engine console` (query and content
shell) ... seeds, fixtures". The test client and factories are the next
task.
- **`engine console` is SQL plus `\` commands, psql's shape.** SQL runs
  when a line ends with `;` (no SQL lexer: a dollar-quoted body with `;`
  at a line end would run early; the console is for queries, not for
  writing functions). It runs through `engine_db::sql::console` on one
  connection held for the session, with the **simple query protocol**:
  several statements per input, and every value arrives in PostgreSQL's
  own text form whatever its type, so the console needs no decoder per
  type (the extended protocol would give binary values and need one).
  Zero-row results show no header (the simple protocol's row description
  is not exposed by sqlx without rows): "(0 rows)".
- **Content commands reuse `engine content`'s clap definitions and code**
  (`cms::content_with`, split out of `content_cmd`), so the console and the
  command line take the same arguments and run the same store calls as the
  admin: validation, optimistic locking, revisions, the change-log trigger
  (publish, live regions and `on_publish` hooks then fire in the serving
  process, as for any save). `publish`/`unpublish` were added to `engine
  content` for both.
- **Timing reuses `engine dev`'s query log.** `engine_core::dev` gained
  `enable_for_console` (doc-hidden, called only by `engine console`, which
  serves nothing) and `on_thread(log, f)`; each content command or named
  query runs with a `RequestLog` on the thread, and the console prints its
  queries with their times. SQL inputs are timed as a whole.
- **`--read-only`:** each SQL input is first *prepared* (PostgreSQL
  refuses to prepare several statements, so `COMMIT; DELETE ...` cannot
  smuggle a second one), then run between `BEGIN READ ONLY` and
  `ROLLBACK`. Content commands that write are refused before the store is
  called; named queries run in a `READ ONLY` transaction. Documented: a
  read-only role is the guarantee beyond the console.
- **No line editor.** rustyline and reedline pull in terminal and Unix
  crates (nix, fd-lock, unicode tables) for every binary; the console reads
  plain standard input, appends inputs to `.engine/console_history`
  (`\history`) and the docs name `rlwrap`. History can hold data typed
  into SQL (security review, 2026-11-28): the file is 0600 in a 0700
  `.engine/` that carries its own `.gitignore` of `*`, and inputs starting
  with a space or naming a password, secret or token are not kept. Non-interactive (stdin not a
  terminal, or `-c`): no prompt, the first error exits 1.
- **Seeds keep the `seed/` folder** that `engine content seed` and the
  examples already use (the roadmap's wording said `seeds/`; two folders
  for one thing would confuse). `engine db seed` runs `seed/*.toml`
  (content, existing slug skipped), then `seed/*.sql` in name order (each in
  a transaction), then `App::seed` functions in registration order. SQL and
  functions are run every time and must be written to be re-runnable
  (`ON CONFLICT DO NOTHING`), like Rails' `seeds.rb`; tracking applied seed
  files in a table would make "edit the seed, run it again" not work and
  needs a migration. Content first: SQL can refer to content by slug, never
  the other way round.
- **Fixtures share the format, not the contract.** `fixtures/<name>/`
  holds the same `.toml` and `.sql` files; loading applies every migration,
  then the content with `Existing::Fail` (a fixture is the whole data set:
  an existing item means the database was not fresh), then the SQL. On a
  fresh database ids and data are the same every time (the test loads the
  same fixture twice and compares). `engine db fixtures load` refuses a
  database that already holds content (`--force`). In Rust,
  `engine_cli::fixtures::FixtureDb::create(site, name)` builds on
  `engine_db::testing::TestDb` (skipped without
  `ENGINE_TEST_DATABASE_URL`, panics on a bad fixture: it is for tests) and
  gives `db()` and `url()`, which is what the next task's test client
  needs to drive the app's router or its binary.
- **`App::install()`** puts an app crate's registrations (migrations,
  queries, seeds, handlers) in the process-wide registry without the
  command line, first install wins; `FixtureDb` needs the crate's
  migrations, and a test client its handlers.
- **`engine generate seed`** writes one example item per content type in
  dependency order (relations, blocks, media and tokens as comments), or an
  SQL template with `--sql`.
- **Not designed out:** factories can be functions over `SeedContext`/the
  store, registered like seeds; fixtures may later take app functions
  (`App::fixture`) if a data set needs Rust; the test client can take a
  `FixtureDb` and `app::router`.

### Test client and factories (2026-11-28)
Roadmap v0.8, "Developer experience": "a test client and factories".
- **The client drives the real router in-process.** `engine serve`'s
  wiring (every compiled feature's routes, render hooks, the site crate's
  handlers, the mailer, the hub) was one 700-line block between listening
  and serving; it is now `server::wire(Wire) -> Wired`, called by `serve`
  after it connected and by the test client after it made a database, and
  the task that follows publish reports (evictions, live events) is
  `server::spawn_reports`, also shared. The router is
  `engine_core::serve::router(config)`, the one `serve` answers with;
  requests go into it with `tower::ServiceExt::oneshot` (no socket, no
  second process). One path, so a test cannot pass against wiring that
  `serve` does not have. Listen first, the idle exit, the sleeping
  database, job workers and the publish listener stay `serve`'s.
  `Wire::quiet` silences the start-up messages for tests; nothing changes
  on the request path.
- **Per `TestApp`: a fresh database and a copy of the site folder.**
  `FixtureDb` (every migration, an optional fixture; `fresh()` for none),
  and the site copied without `target/`, `.git`, `.engine/` and its output
  folder into a temporary folder, then built there on that database
  (`build_any_on`, the `engine build` of the content or plain site). So
  parallel tests never share an output folder, a form spool or media files,
  and a crate's folder is never written by its tests. Dropping the
  `TestApp` aborts its tasks, drops the database (`TestDb::cleanup_blocking`:
  one connection of its own on a thread with its own runtime, `WITH
  (FORCE)`, so it works from `Drop` whatever runtime the test is on) and
  removes the copy. The wiring blocks on its queries (as `serve` does on its
  main thread), so it runs in `spawn_blocking`; tests use the
  `multi_thread` flavour (documented; the generated ones do).
- **A browser, not a bypass.** The client keeps a cookie jar (paths,
  deletion; `Secure` cookies are sent: it is the site's own browser on its
  `base_url`), follows same-site redirects (`303`/`301`/`302` become a
  `GET`, `307`/`308` repeat, at most 10), sends `Origin` and
  `Sec-Fetch-Site: same-origin` on unsafe methods, and comes from
  `127.0.0.1` (`ConnectInfo`, so login rate limits work as for a local
  client). CSRF is handled the way a browser would: a form is read from its
  page with every field's value, hidden ones (the token) included, and
  submitted; there is no test switch that turns a check off. `login` uses
  `/account/login/` and its form; `login_as(roles)` makes the account with
  `Auth::create_user` (as `engine user create`) first. Two-factor sign-in
  is refused, not faked.
- **Query counts reuse `engine dev`'s log.** `engine_core::dev` gained
  `enable_for_tests` (doc-hidden, called only by the test client, which
  only the `testing` feature compiles); each request runs in
  `dev::scope`, and the response carries its queries. Turning the log on
  changes what it changes under `engine dev`: named queries get labels, a
  handler's error is attached to the response (never sent). Assertions
  choose the threshold (`assert_no_repeated_queries(n)`;
  `assert_no_n_plus_one()` is `engine dev`'s 5).
- **Mail, jobs, publish, live.** `Wire::capture` keeps mail after the queue,
  as `engine dev` does (the job queue, retries and the account messages
  run as in production; nothing is ever sent). `engine_jobs::run_pending`
  claims and runs due jobs one at a time on the caller's task with the
  workers' own claim, lease, timeout and result code, so `run_jobs()`
  finishes when the queue is empty and a failed attempt is retried later,
  as by the workers. Publishing is explicit (`publish()`, the publisher's
  `process_pending`) instead of the `LISTEN` listener: a test says when,
  and gets the report. The report task and `on_publish` hooks run as in
  `serve`, so a live stream (`client.live(tags)`, read frame by frame from
  the response body) receives the event; the cross-process `LISTEN` task is
  not started (local subscribers get events directly).
- **HTML helpers without a dependency.** `scraper` is not in the tree, and
  `html5ever` is only there through `ammonia` with `content` (a `jobs`
  app has neither). A forgiving parser into a small tree (void and raw-text
  elements, implied ends of `p`, `li`, `option`, table cells; entities) and
  a CSS subset (tags, `#id`, `.class`, attribute operators, descendant and
  child combinators, lists; pseudo-classes refused with a message) are
  about 500 lines with unit tests, enough for the engine's well-formed
  pages.
- **Factories: one string-keyed API, not `factory::<Note>()`.** Content
  types are TOML data, not Rust types, and an app crate's tables have no
  Rust model in the engine either; a typed API would need code generation
  or a derive the engine does not have (models are v0.9's "model
  lifecycle"). So `app.factory(name).set(field, value).create()` returns
  JSON for both: every content type has a built-in factory from its type
  file (required fields and the title get a value, a sequence number where
  it must be unique, relations an item made by their type's factory,
  published unless `.draft()`, through the admin's store with its
  validation and change log), and an app crate registers factories for its
  own tables with `App::factory(name, f)` (`FactoryContext`: overrides,
  `seq()`, the database), the same shape as `App::seed`. A registered
  factory of a content type's name replaces the built-in one. Sequences
  count per test app, so data is the same every run.
- **`testing` is a feature for `[dev-dependencies]`.** With resolver 2+ a
  dev-dependency's features are not unified into the site's binary, so
  production builds never compile it. It adds `tower` (`util`), already in
  the tree through axum with the same feature. The module needs a
  database feature; `scripts/check-features.sh` checks it with several.
- **Generators write tests that use the client.** A handler's test requests
  it (a JSON one also checks a cross-site request is refused), a job's
  queues it and runs the queue, a mailer's sends and reads the delivered
  mail, and in an app crate `generate type` and `generate form` write one
  too (factory, publish, page and list without N+1; the form posted from
  its page after its time trap). They replace the `routes --json` checks;
  the cost is that they need `ENGINE_TEST_DATABASE_URL` and are skipped
  without it, so `tests/app.rs` keeps a check that runs anywhere
  (`app().install()` fails on a refused registration) and the tests inside
  `src/` (payload, templates) still need no database. `generate app` adds
  the dev-dependency; the first generated test adds it to a crate that has
  none. A crate whose registrations live in `main.rs` only gets a note
  instead of a test (`tests/` reaches `app()` through a library), so
  `examples/custom-app` became a library plus a thin binary.
- **Tests:** unit tests of the HTML parser and selectors, the cookie jar
  and form encoding; `engine-cli/tests/testing.rs` (small-app example):
  factories and publish, request pages and their queries, the redirect to
  sign in, `login_as`, the support form posted from its page with its
  receipts delivered, a password reset's mailed link opening the form, a
  live event after a publish, a refused private tag, and factory errors;
  `examples/custom-app/tests/test_client.rs`: the handler, job, named
  queries on the published home page, publish hook and factory; the
  generated crate of `tests/generate.rs` and the acceptance script run the
  generated tests.
- **Not covered:** two-factor sign-in, file uploads (a file field is left
  out), JavaScript (the browser checks cover pages in Chromium), events
  from other processes.

### v0.8 acceptance (2026-11-28)
Spec, v0.8: "A custom app with its own handler, job and mailer is
scaffolded, tested and running on PostgreSQL alone (no Redis, no second
store)".
- **`scripts/check-app-acceptance.sh`** does it from nothing, in
  `target/acceptance-work`: `engine new --preset app`, `engine generate
  app` (this checkout, `app` features), `generate handler signup --method
  post`, `generate job signup.welcome email:string`, `generate mailer
  welcome`, `generate type note` and `generate form contact`; then wires
  them (the handler queues the job, the job sends the mail: two small
  edits the script makes, as a developer would) and adds a test of that
  chain written with the test client. In the generated crate: `cargo fmt
  --check`, `clippy -D warnings`, `cargo test` (every generated test plus
  the chain's, on throwaway databases on `wrought-test-postgres`; a skipped
  test fails the check). Then the crate's own binary migrates, builds and
  serves on a throwaway database, a signup is posted over HTTP and the
  welcome mail must reach Mailpit (`wrought-test-mailpit`; nothing leaves
  the machine).
- **"PostgreSQL alone" is checked three ways:** the crate's dependency
  tree has no client of another store (Redis, Memcached, Kafka, AMQP,
  MongoDB, SQLite, embedded key-value stores, search servers) and does
  have `sqlx-postgres`; nothing in its configuration or code names one,
  nor the environment; and while it serves, the process's only TCP
  connections are to PostgreSQL and the SMTP sink (plus the check's own
  request), and it listens on its port only.
- **Where it runs:** host CI (`host.yml`, job `app-acceptance`): it builds
  the app preset engine once more for the generated crate (its own target
  folder, `target/acceptance`, kept between runs: about six minutes cold on
  this 24-thread machine, under a minute warm) and needs Docker for
  Mailpit, like the other host checks; too heavy for every pull request.
- **What it found on the way:** a job's `cx.mailer` was decided when the
  handlers were registered (`configured()` then), so the test client's
  capture, set after, gave jobs no mailer; it is asked per job now (one
  atomic read). And the generated sample payload for a field named
  `email` is an address now (the job's own test failed once the job sent
  mail to `"x"`).
- **Result:** passes on this machine; the spec's checkbox is ticked.

### A shutdown that waited for the disk; doctests on a `noexec` /tmp (2026-11-28)
- **`shutdown_finishes_or_releases_running_jobs` (engine-jobs) took over
  its 5 s bound once under full-suite load.** The bound is right: with a
  1 s grace the shutdown is about one second plus one statement. The
  cause was the statement: releasing the job stopped at shutdown was the
  only job bookkeeping that committed synchronously (claims, heartbeats,
  results and failures use `begin_relaxed`, "Edit to published" and the
  build stall entries), so the shutdown waited for the write-ahead log's
  `fdatasync`, and on this VM's disk an 8 KiB sync takes 5 to 8.6 s
  several times an hour ("The intermittent build stall"). A real slow
  shutdown, not test timing: `engine serve` stopping while a job runs
  waited the same way. Fixed: the release commits relaxed too (lost in a
  crash, the job is taken back at lease expiry, as for a crashed worker).
  Also found: a run's heartbeat task was a separate `tokio::spawn` that
  nothing stopped when the run was aborted at shutdown; it is aborted on
  drop now. No timeout was changed.
- **Doctests "failed with no message" on this machine because `/tmp` is
  mounted `noexec`.** rustdoc compiles each doctest into the system's
  temporary folder and runs it from there; the merged doctests of edition
  2024 report only "all doctests ran ...; error: doctest failed". A probe
  crate outside the workspace failed the same way on the pinned 1.100.0
  (so not the workspace, sccache, the linker or `--all-features`); rustdoc
  with `--persist-doctests --no-capture` (unstable, used once to
  diagnose) printed "Couldn't run the test: Permission denied (os error
  13) - maybe your tempdir is mounted with noexec?", `findmnt /tmp` shows
  `noexec` (and `/dev/shm` too), and with `TMPDIR` on an exec tmpfs the
  same doctest passes. Fixed where the suite runs: `scripts/lib.sh`'s
  `exec_tmpdir` (called by `test-postgres.sh` and the acceptance check)
  probes `TMPDIR`/`/tmp` and, when it cannot run programs, uses
  `$XDG_RUNTIME_DIR/hammerwright-tmp` (a tmpfs that can) or
  `target/tmp`. CI's runners mount `/tmp` with exec and need nothing. A
  plain `cargo test` by hand on such a machine needs `TMPDIR` set the same
  way (CONTRIBUTING.md). The App API examples (module docs, `App::route`,
  `App::factory`, `FixtureDb`, the testing module) are compiled doctests
  again, the registration ones run.

### Surrogate keys and purge by tag (2026-11-29)
- **The last item of the v0.8 caching block** (spec: shared caches get the
  page's cache tags as `Cache-Tag` / `Surrogate-Key`, are purged by tag on
  publish, with a short `s-maxage` plus `stale-while-revalidate` where tag
  purge is unavailable). `[cache.cdn]`, off by default, under the existing
  `[cache]` (it is about caching; `[publish.cdn]` is the bucket target's
  URL invalidation and stays as it is). One switch, `enabled`, for keys,
  lifetime and markers; `purge = "none" | "webhook"` on top.
- **Which responses.** Exactly those that are already the same for every
  visitor: published pages (the files' `no-cache` branch, so never a hashed
  file) and `request` pages with a shared ETag (signed out, no form token),
  and their 304s (a CDN updates stored headers from a 304). Personal
  responses never: `request.rs` only adds them with the shared ETag, and
  the safety layer (`cache_safety`) removes all four headers from whatever
  it forces to `private, no-store`, so a handler that forgets cannot leak
  them. Checked through the test client with a real sign-in.
- **Keys** (`engine_core::cdn`). A tag of `A-Z a-z 0-9 . _ : -` up to 64
  bytes is its own key; anything else is `h:` + the first 16 hex digits of
  its SHA-256 (64 bits: a collision only purges more). Every page carries
  `hw:all` (purged by template changes, full rebuilds and `engine build`).
  A page's list is bounded (180 bytes, so a marker's folder name stays
  below 255 with the lifetime beside it) by three widening steps: drop
  `i:T:id` when the page has `c:T`; then turn every `i:T:id` into `c:T`;
  then `hw:all hw:more`. All three are safe because every purge set is
  closed the other way: each `i:T:id` purged also purges `c:T`, and every
  purge includes `hw:more`. The change log already emits `c:T` with every
  item change, so for publish batches the closure purges nothing extra
  (those pages were re-rendered anyway); only `engine rebuild --tag i:..`
  over-purges. `key_prefix` namespaces several sites on one CDN zone.
- **The fallback lifetime is not in `Cache-Control`.** `no-cache` binds
  shared caches too (RFC 9111: no `s-maxage` overrides it), and
  `stale-while-revalidate` in `Cache-Control` is honoured by browsers
  (Chrome would show a stale page on a link click, breaking "a refresh is
  all it takes"). So `Cache-Control` stays `no-cache` + ETag for browsers
  and the shared lifetime goes where only shared caches look:
  `CDN-Cache-Control` (RFC 9213: Cloudflare, Akamai) and
  `Surrogate-Control` (Fastly, Varnish), `max-age=60,
  stale-while-revalidate=60` by default (in a header that only shared
  caches read, `max-age` is the shared lifetime: the spec's `s-maxage`).
  With purge working, a site raises `shared_max_age`.
- **How Caddy gets the tags of a published file without asking the engine.**
  Probed on `caddy:2.11.8-alpine` (a throwaway `wrought-test-surrogate-probe`
  container, high port, removed): Caddy's `{file.*}` placeholder reads a
  file only at a path written in the configuration (no placeholder
  nesting: `{file./srv{path}.tags}` is cut at the first `}`); `map`'s regex
  output is expanded once and not replaced again, and expands only the
  first match (so it cannot turn spaces into commas); `templates` would
  run every page body through Go templates and cannot read the
  pre-compressed copies; a generated `map` file needs the admin API, a
  reload of the whole configuration on every publish, a linear scan per
  request, and leaves keys stale until the reload; proxying HTML to the
  engine is the per-request engine call this was to avoid. What Caddy can
  do cheaply is a glob in a `file` matcher's `try_files`, and
  `{http.matchers.file.relative}` then holds the matched path. So the
  engine writes, beside the output, a *marker* whose path is the data:
  `.engine-keys/<file>/#<Surrogate-Key>#<CDN-Cache-Control>/<Cache-Tag>`
  (both key forms, because the comma one cannot be derived in Caddy). One
  folder per file, so the glob reads a folder holding one entry (a
  listing's own folder may hold thousands of children); `#` separates the
  parts because it can never be in a URL path, and keys never hold `#`,
  `/` or glob characters. A `map` with one regex turns the path into the
  three values, one `header` block sets four headers (the matcher runs
  once). Cost with `HAMMERWRIGHT_CDN=on`: a glob of a one-entry folder per
  page request (up to two more failed stats for paths that are not a
  directory URL). With `off` (the default) `import
  hammerwright_cdn_{$HAMMERWRIGHT_CDN:off}` picks an empty snippet when
  Caddy reads its configuration: nothing per request. `engine serve` reads
  the same markers (one `read_dir`, only with `[cache.cdn] enabled`), so
  both front doors answer alike. The folder is a dotfolder: never served
  (`@hidden`, `serve::resolve`), never uploaded (the bucket sync skips
  dotfolders).
- **Markers are written after their page and before the purge is queued.**
  `engine build` writes each page's marker into staging on the render
  threads (swapped in with the rest). The publisher collects (output, tags)
  while rendering and writes the markers after the batch's files
  (`PublishTarget::put_keys` / `delete_keys`; the disk target only, a
  bucket's objects cannot carry these headers). A CDN that fetches in
  between gets the new page with its old keys, which contain the batch's
  triggering tag (that is how the page was found) and which the batch's
  purge, queued after the markers, names. The other order (marker first)
  could pair an old page with new keys that lack the tag being purged.
  A marker for the same keys is left alone (no write per unchanged page).
- **Purge** (crate `engine-cdn`). `CdnPurger` (`max_keys`, `interval`,
  `purge(keys)`) is provider-neutral; `WebhookPurger` sends `{"tags":
  [...]}` (Cloudflare's purge body as it is; any other provider behind a
  small relay) with the token from `token_env` in a configurable header;
  `RecordingPurger` serves the tests. No provider's API ships or is
  called; an adapter is one more `CdnPurger` chosen in `from_config`.
  After each publish report `engine serve` spawns the enqueue (the batch's
  tags plus `c:search` when the search index changed, as for fragments),
  so publishing never waits; `engine rebuild` and `engine build` queue
  theirs. One job kind, `engine.cdn_purge`, in the existing queue (no
  second store): `Jobs::enqueue_merged` adds the keys to a queued job that
  has not run yet (`attempts = 0`: a job waiting for a retry is not
  delayed further by joining it), else queues one `interval_ms` later, so
  a burst of publishes is one job and a few requests. The handler sends
  `max_keys` per request, at most one request per `interval_ms` across the
  process's jobs (one async mutex), collapses to `hw:all` above 1000 keys,
  and fails the attempt on any non-2xx (retried with the queue's backoff,
  12 attempts, about a day). A crash between a publish and its enqueue
  loses that purge; the CDN copy then expires after `shared_max_age` (the
  same fallback as a CDN without tag purge). Purge needs `jobs` (the
  queue), so `engine-cdn` comes with the `jobs` feature (the `app` preset
  already had reqwest through `s3`); no new spec feature. A `cms` build
  gets keys and the lifetime; its `engine doctor` and config check say
  purge needs `jobs`.
- **Secrets.** The token only from the environment; `[cache.cdn.webhook]`
  is kept as a table and a setting named like a secret (`token`,
  `secret`, `password`...) is refused by name before it is parsed (the
  TOML error would have printed the line, value and all). The token is only
  sent over HTTPS or plain HTTP to loopback, checked at start and before
  each request; redirects are never followed; the header value is marked
  sensitive.
- **Verified.** Unit tests: header-safe keys and consistent hashing, the
  three widening steps and the purge closure, config refusals (no secret
  echoed), marker round trip and replacement. engine-jobs:
  `enqueue_merged` merges, never loses an item under 20 concurrent
  callers, leaves a job that ran alone. engine-cdn: batches split, spaced
  and collapsed; two publishes become one job through the queue, a failed
  attempt is retried; the webhook against a local axum server (body,
  token header from the environment, other header and method, 503 and a
  307 as errors with the redirect target untouched, an unset token
  variable sending nothing, plain HTTP refused except to loopback).
  engine-cli `tests/cdn.rs` (test client on the small-app example): keys
  and lifetime on a published page and its 304, on the shared status page
  and its 304, none for a signed-in member or a page with a form token,
  and an edit purged by `i:update:<id>`, `c:update` and `hw:more` through
  `run_jobs` and the webhook. `scripts/check-caching.sh` now also asserts
  no CDN headers with the section off, then turns it on, rebuilds and
  checks keys, lifetime, 304s, an edit's republished page, and none on
  hashed files, sign-in and admin, through `engine serve` and Caddy with
  `HAMMERWRIGHT_CDN=on`.
- **Found by the check:** `engine serve` answers published pages from an
  early router while it reaches the database (listen first), and that
  router had no `[cache.cdn]` flag, so the first seconds' pages came
  without keys. `Starting::early` takes the flag too.
- **Off costs nothing measurable:** a `bool` in the file server, the
  `enabled` check after a request render, and four header removals only on
  the branch that already forces `private`. `scripts/check-speed.sh` after
  the change: file 7,351, render 1,220, search 2,545 a second (the
  recorded means: 7,160, 1,220, 2,530).

## v0.9 "agency" (2026-11-29)

### Model lifecycle (2026-11-29)
Roadmap v0.9: "Model lifecycle: validations, hooks/signals, data
migrations, rollback, outbound webhooks, audit log."
- **One path, inside the store.** The hook point the App crate API
  deferred is in `engine_content::Store` (every content save: admin, API,
  console, `engine content`, seeds, fixtures, factories) and in the new
  `engine_lifecycle::model::Models` (the site crate's own tables). Both run
  the same steps: field rules, a transaction that locks and reads the row,
  before hooks, record checks (cross-field, `unique`, validators), the
  write with its revision, audit row and sinks, commit, after hooks. A new
  crate, `engine-lifecycle`, holds what both share (rules, actors, events,
  hooks, the audit log, models) and depends only on `engine-db`, so a
  `jobs`-only app has models and the audit log without `content`.
- **Registrations reach every store through the pool.** Stores are made in
  a dozen places (the admin, the API, `ContentApp`, fixtures, the test
  client, the payments wiring); passing hooks to each would be easy to
  miss in one. `engine_db::Db` gained a write-once slot (`Db::attach`, a
  `OnceLock<Arc<dyn Any>>` shared by clones): `engine-cli` attaches the
  site's `Lifecycle` (the App's validators, hooks and models plus the
  site's sinks) wherever it makes a pool for a site (`db::connect`,
  `connect_when_reachable`, `FixtureDb`). Per pool, not per process, so
  test apps of different sites in one process each get theirs. Reading it
  is one atomic load and a type check per save; a type with no hook for an
  action does no other work (no clone of the change, no `Change` built).
- **Order of checks.** Field rules run first (cheap, no connection), then
  before hooks (so they see valid values and may normalise them; a value a
  hook sets is validated again with its field's rule), then the record as
  a whole. Rails validates before `before_save` and Django cleans before
  `pre_save`; here record-level checks come after hooks because hooks may
  fill fields those checks compare.
- **Actions.** A content update that changes status is a `publish` or
  `unpublish`, not an `update`, one action per save: a webhook filter or
  an audit search for publishes then sees exactly those, and a hook names
  every action it wants (`Action::SAVES`). Restore is an update with a
  note in the audit log, not an action of its own.
- **Before hooks own the transaction while they run.** A hook gets the
  `Change` by value (values, the row before, the `Tx`) and returns it, so
  hooks are plain `async move` closures with no borrowed lifetimes, can
  run queries in the save's transaction, and an error drops the
  transaction (rollback). After hooks run after the commit in the saving
  process and cannot undo it; anything that must happen goes through
  `after_job` (queued in the save's transaction) or a job queued by the
  hook.
- **Validation rules are one evaluator.** `engine_lifecycle::rules`
  (`check_length`, `check_pattern`, `check_one_of`, `check_range`,
  `Check`) serves type files, models and form fields, so a rule means the
  same and reads the same everywhere. Patterns use the `regex` crate (new
  dependency; lazy DFA, the fast matcher), compiled once when a definition
  is read, anchored to the whole value, with a 1 MB compile limit. The
  admin gets `minlength` as a browser hint but not `pattern`: JavaScript's
  regex dialect differs, and a browser refusing what the server accepts
  (or the reverse) is worse than one round trip.
- **`unique` is checked and enforced.** The save checks it in its
  transaction (a friendly field error) and `engine types sync` writes a
  unique index (snapshot column `unique`), whose violation by a
  concurrent save is turned into the same field error. Models check it the
  same way and should have their own index (documented).
- **App models are JSON over a table.** No derive and no code generation:
  `Model::new(name, table)` with per-column `Rules`; values are a JSON
  object, written with `jsonb_populate_record` and read back with
  `to_jsonb`, so PostgreSQL converts every column type and the engine needs
  no decoder (the same choice as named queries). Unknown keys are field
  errors (`jsonb_populate_record` would ignore them silently): the
  table's columns are read once per process. Keys are `bigint`. Model
  names share the namespace of content types and are checked against them
  at start.
- **Data migrations share the schema history.** A separate history would
  need its own ordering rules against schema changes; one numbered list
  (`-- migrate:data`, `-- migrate:batch`, `App::data_migration`) keeps a
  backfill exactly between the migration that adds a column and the one
  that drops the old. Batched migrations commit each batch with a cursor in
  `engine_migration_progress` under the runner's advisory lock (two
  `migrate` processes cannot run one batch twice) and resume after a
  crash; batches are found by key order (`OFFSET size-1 LIMIT 1`), so
  sparse ids give full batches. Rust migrations are checksummed by name.
  `engine_migrations` gained `kind` and `down` (added in place by the
  runner, `IF NOT EXISTS`) and `applied_at` now uses `clock_timestamp()`.
- **Rollback is all or nothing.** Every migration to undo is checked for a
  down step before anything runs; one without (the engine's own never have
  one) refuses the whole command. The down step is the part after `--
  migrate:down` (outside the checksum, so it can be added later) and is
  also recorded at apply time, so a migration whose file is gone can still
  be undone. Each undo is one transaction with the removal of its record.
  `types sync` does not write down steps yet (dropping a table is a
  decision, not a default).
- **Webhooks: an outbox in the save's transaction.** The sink writes a
  delivery row (the exact body) and queues one `engine.webhook` job per
  endpoint in the save's transaction: no committed change loses its
  delivery, no rolled-back one sends anything, and saving never touches
  the network. Each attempt signs the stored body with a fresh timestamp
  (`t=..,v1=HMAC-SHA256("<t>.<body>")`, Stripe's scheme; the module moved
  from `engine-payments` to `engine-webhooks` so inbound and outbound use
  one implementation); a receiver refuses timestamps more than 300 s off
  (the replay window) and drops duplicates by the delivery or event id.
  The CDN purge webhook's checks are reused, now public in `engine-cdn`
  (`check_outbound_url`, `outbound_client` without redirects,
  `request_error` without the URL) and `engine_core::config::
  refuse_secret_settings` (secrets refused by name, value never echoed).
  An endpoint without its secret variable fails its attempts with that
  reason instead of sending unsigned. Webhooks need `jobs`, like CDN purge;
  no new spec feature.
- **Audit log.** One row per save in the save's transaction (no change
  without its record), `actor_kind` + `actor` + `request_id`, the action,
  `source`/`object_type`/`object_id`, and `changes` as `{"field": {"from",
  "to"}}` of the changed fields only (content: fields as save input, slug
  and status; models: the row's columns). Secrets (declared `sensitive`,
  or named `password`, `*_token`...) record that they changed, never the
  value; long values are cut at 2,000 characters (revisions keep the
  item). Append-only by a trigger that refuses `UPDATE`, `DELETE` and
  `TRUNCATE` unless the transaction set `engine.audit_prune` (only the
  retention prune does): it stops mistakes and application code, not a
  database superuser (documented). Request ids are the client's
  `X-Request-Id` when it is 1–64 safe characters, else random, made where
  the actor is (admin and API handlers): no per-request middleware for
  pages that never save. Retention runs in the hourly `engine.cleanup` job
  (or `engine audit prune` without `jobs`).
- **Cost.** A save without hooks pays: one atomic load, a locking read
  before an update (the audit's "from" and the version check, one
  statement), the audit insert, and for each matching webhook endpoint a
  delivery insert and a job insert. `scripts/check-speed.sh` measures
  serving, which no save is on.
- **Not done here:** `types sync` writing down steps; auditing account,
  role, form and media changes (they do not go through the content store;
  `audit::write` is public for them); webhooks for form submissions;
  showing a field's error for blocks inside a blocks field.

### Compartments: the core (2026-11-30)
Roadmap v0.9, "Compartments (graceful degradation)": isolation, bulkheads,
circuit breakers, starting degraded, priorities and shedding, visible
state and the fault-injection suite. The control room (its panel, reserved
capacity, door, break-glass, levers and two-person rule) is the next task;
this one builds what it sits on. Module `engine_core::compartments`; the
wiring is `engine-cli/src/compartments.rs` and `server.rs`.
- **The compartment list.** health; sign-in (`/account/`); pages
  (per-request renders); publish (the publisher and render-on-miss);
  forms; payments (cart, checkout, provider webhooks, `payments.*` jobs);
  search (`search()`, a compartment inside a page); realtime
  (`/_engine/live`); api; app (the site crate's handlers); editing
  (`/admin/`); jobs; mail (`mail.*` jobs); webhooks (`engine.webhook`).
  Published files, `/media/` files and `/_engine/ui/` assets are in no
  compartment: they never pass through a guard, so the file path is
  unchanged (the guard is a layer on the feature routers only; the files
  fallback is added after it). Only compiled features have compartments.
- **Priorities** are fixed: 1 published files and the control room
  (`Priority::Top`, reserved now, nothing else uses it), 2 health, 3
  sign-in, 4 pages and the features visitors use on them (publish, forms,
  payments, search, realtime, api, app), 5 editing, 6 background jobs.
- **Shares are fractions of the machine-sized limits**, like the other
  limits: no compartment may hold more than its fraction of the database
  pool (pages and app three quarters, health an eighth, the rest a quarter;
  rounded up, at least one), of the requests in flight (the same
  fractions of one request per 256 KiB of memory, 256 to 65,536: a
  waiting request is a task, not a thread, and a share of the threads
  (16 on one CPU) would refuse half of the speed guard's 32 connections)
  and, for jobs, of `[jobs] workers`. Shares
  overlap (they add up to more than the whole): a fixed partition would
  leave connections idle on a quiet feature while a busy one waits. The
  point is that one stuck feature cannot take what the others need. The
  pool share is a semaphore per compartment on each `Db`, taken in
  engine-db's checkout (`fail_fast`) when the work runs in a compartment
  (a task-local, carried to blocking renders by `dev::carry`) and held with
  the connection (`share::Checked`, and in `Tx`); work outside any
  compartment (start-up, the publisher's batches, commands, the audit
  write of a state change) takes no permit. Waiting longer than 2 s for a
  share fails with `PoolTimedOut` and counts as the compartment's failure.
  "Memory caps" are those bounds: in-flight requests times each route's
  body limit, plus the caches' existing limits; per-allocation accounting
  was not added (no allocator hook that stays cheap).
- **Deadlines:** 5 s health, 10 s search and live streams (until the
  response starts), 15 s sign-in, 120 s editing (uploads), 30 s the rest;
  jobs keep `[jobs] timeout_seconds` (a job past it is now aborted: it
  used to run on, detached, after its attempt was recorded as failed). A
  request past its deadline, or one
  that panics (caught with `catch_unwind` around the handler's future),
  gets the "temporarily unavailable" answer and counts as a failure.
- **Breaker thresholds:** open when the last two 10 s windows hold at
  least 5 failures that are at least half of the calls; then refused at
  once (`503`, `Retry-After`, the styled page or JSON) for 5 s, then one
  trial request or job (a compare-and-swap; the others are still refused);
  success closes it, failure doubles the wait up to 60 s. A trial whose
  client went away is neither. Failures are panics, deadlines, `5xx` other
  than `503` and exhausted shares; a `503` from the database's outage
  handling is the database's (engine-db's health already covers it) and
  does not count; a `4xx` is the feature working (a wrong request) and
  counts as a success, so a trial answered `400` closes the breaker. Admission is one atomic load on the
  fast path; successes are one atomic add (the mutex is taken only on a
  failure or a state change).
- **Nested compartments.** `search()` runs inside a page:
  `compartments::nested` admits it with search's breaker, runs its queries
  on search's share and counts its outcome for search only; a failure or a
  refusal reaches the page as `compartments::Unavailable` in the error
  chain, and the page answers "temporarily unavailable" for search (its
  published copy if it has one) without counting against pages.
- **Start degraded.** A feature that cannot start is `off` with its reason
  and a `Starter` the supervisor retries (5 s, doubling to 60 s). Done for:
  the shop (provider key or fake provider not allowed; its routes are
  mounted at once on a `Late` slot under `/_engine/shop/` and
  `/_engine/payments/` and filled when it starts), the API (settings it
  cannot use: off until the next start), and a feature whose *own*
  migrations are pending (forms, payments, search, api, webhooks: up once
  `engine migrate` has run). The engine's core tables and the site's own
  still stop the start, as before: nothing works without them. OIDC
  provider set-up errors still stop the start (deferred).
- **Shedding signals.** CoDel's idea: the *shortest* wait for a database
  connection or a render slot over each 500 ms (a standing queue: even
  the luckiest request waited) of 250 ms or more raises the level by one,
  up to 4 (background, editing, pages, sign-in); a starved runtime (the
  monitor's 100 ms tick 250 ms late three times running) raises it to 1
  only, since a busy machine is not the engine's queue; 2 s without either
  lowers it by one. In-flight counts were not used: a closed-loop load
  such as the speed guard's 32 connections keeps a deep but draining
  queue, which is not overload. `Registry::set_shed_floor` is the manual
  lever. Shed pages with a published copy get the copy.
- **Visible.** The health endpoint lists each compartment's state, its
  reason, shares, work in flight and the shedding readings, and
  `features` (`degraded` when one is not up), for a local caller or one
  with the health token only; `?format=text` is a plain-text form, under
  the same rule. Anyone else (a load balancer is one) gets `status`
  alone, as before this task: the state of each feature would tell an
  attacker which features exist and which are struggling (owner,
  2026-11-30, after `tests/outage.rs` caught the first version, which
  listed the states for anyone). `status` still follows the database
  alone: a site with one feature off is working, and a load balancer must
  not pull it. Each state change goes to the audit log (`engine` /
  `compartment`, actions `degrade`, `recover`, `switch_off`, the reason in
  the note; `audit::record_engine`, written off the request path) and to
  `.engine/compartments.json`, which `engine doctor` reads beside each
  compartment's shares on this machine.
- **Builds and publishes.** A page whose template fails (an error or a
  panic) keeps its last good copy with its old tags and the rest is
  written; `engine build` swaps the new output in and still exits with an
  error listing the failed pages, so CI and deploys notice. A write error
  still stops the build. The publisher already kept old files; it now
  catches panics too, and its errors are reported on `publish` without
  counting against its breaker (one bad template is not a broken
  publisher).
- **Fault injection** (`fault-injection` Cargo feature, and only in debug
  builds: `cfg(all(feature, debug_assertions))`, so a release binary never
  has it, whatever its features). Faults enter where the real ones would:
  a panic inside the handler, the job or the render; database errors and an
  exhausted share in engine-db's checkout; a timeout as a hang past the
  deadline; a misconfiguration as a failed start check. Work that makes no
  query (a live stream, an SMTP send, a static handler) gets the database
  faults at its boundary as the error it would have hit.
  `tests/compartments.rs` breaks 12 compartments with 5 faults each in one
  test-client app on PostgreSQL and checks published pages, health, every
  other feature, the `503`, the recovery and the audit rows;
  `tests/compartments_start.rs` starts the shop without its provider;
  `engine-db/tests/shares.rs` holds a compartment's share with stuck
  queries and checks another still gets connections at once. Search and
  forms are not exercised while `pages` is broken (their own pages are
  request pages). Webhooks is not in the matrix: it would need an outbound
  endpoint, and it runs on the same job path as jobs and mail.
- **Deferred:** the control room itself; reserved connections and threads
  for it (`Priority::Top` is reserved, nothing is held back yet); OIDC
  starting degraded; a starter for the API (its settings are re-read at
  the next start); per-allocation memory caps; active probes for a
  degraded compartment with no traffic (it is tried with the next request
  or job after the wait; health shows when); webhooks in the fault matrix.

### The control room (2026-11-30)
**Superseded in part (2026-12-06) by "The control room as a host
process (D010)" below**: the room's door, sign-in store and host-level
readings move to one host process; the site keeps its gate and its
socket. The in-site door below (`/admin/control/`, `[control] listen`,
its sessions, D013's `[control] origin`) was removed on 2026-12-07: see
"Retiring the in-site door" under D010.

Roadmap v0.9, "The control room: the capsule": the operators' panel,
reserved capacity, its own door, break-glass, the levers, manual over
automatic and the two-person rule, on top of the compartments core.
Modules `engine_core::control` (the gate) and `engine-cli/src/control/`
(the room, levers, socket, panel, commands); templates and two small
assets in engine-admin.
- **It comes with `admin`.** Operator sign-in needs accounts and the
  panel uses the admin's UI; `engine control` and break-glass talk to a
  server that has it. A build without the admin has no control room.
- **Reserved capacity, concretely.** A thread of its own with a
  current-thread runtime (the control listener, the control socket, the
  once-a-second sampler, the replay of the host's audit log): a flood
  that keeps the site's runtime busy is scheduled against it by the
  kernel, not ahead of it. A database pool of its own
  (`Db::reserved`, `[control] reserved_connections`, 2, held open with
  `min_connections`, made inside that runtime) for sign-in, re-checks,
  the audit log and job counts. Its routes are outside every compartment
  (`Priority::Top`: no breaker, share or shedding level refuses them)
  and render the engine UI's templates directly, with no render slot.
  "Memory headroom" is bounded, preallocated state (a 300-sample ring,
  at most 64 sessions, 4,096 blocks, 16 × 4,096 rate-limit buckets),
  not a held-back allocation: there is no allocator hook that would let
  a reservation be handed to one part of the process.
- **The panel reads memory only.** Compartments, the gate, samples, the
  last job counts (read every 5 s while the database answers) and
  sessions are in memory, so it renders with the database down. Live
  updates: each second the sampler delivers a message for
  `s:engine-control` to the local hub only (`Hub::deliver`, no NOTIFY:
  readings are per process and must not cost a database round trip);
  the panel's stream (`/admin/control/live`, signed-in operators, not the
  public endpoint) wakes a 60-line module that fetches
  `/admin/control/readings.json` and swaps text, meters, lights and
  graph lines in place, never the forms. The JSON is the same flat map
  the template renders from, so both always agree. Without `realtime`, or
  with that compartment off, the page is read on reload.
- **The gate on every public request.** Modes (read-only, files-only),
  blocks, the per-address rate limit and the "under attack" check are a
  layer outside everything in `serve::router`. At rest it costs one
  relaxed atomic load plus the request counters the graphs need (two
  clock reads, three relaxed adds); measured by the speed guard below.
  Files-only sends the request to a second files router built with no
  request handler and no render-on-miss. The control room's paths,
  `/_engine/ui/` and health are exempt from modes, rate limit and check
  (an operator can always undo a lever); blocks apply to everything on
  the public listener, and the block preview warns when the operator's
  own address is inside.
- **The "under attack" check is a cookie check, not proof of work.** A
  plain HTML page (503, `Retry-After: 1`, `no-store`) sets a pass,
  `HMAC-SHA256(key, address | expiry)` truncated to 128 bits, valid an
  hour, and continues by `<meta http-equiv=refresh>` or a link. No
  script: it works with assistive technology and with scripts off.
  Floods that keep no cookies (wrk, most bots) never pass; a client that
  keeps cookies does, by design. A proof-of-work challenge is already on
  the roadmap with account security, where it protects sign-up and
  sign-in. The key derives from the host credential and rotates with it.
- **Its own door.** `[control] listen` adds a listener on the control
  thread, answering only `allow` (default: this machine). Sessions are
  in memory (a restart signs operators out; they are short anyway: 30
  minutes, 10 idle), a `__Host-` cookie with `SameSite=Strict`. Sign-in
  is a passkey only, administrators only (owner's ruling on #23, D008,
  D012; replaced the password and TOTP sign-in 2026-12-04): the door
  hands out its own challenge (`purpose` `control` in
  `engine_passkey_challenges`, from `POST /admin/control/passkey/`),
  which the site's sign-in does not take and the door does not take the
  site's. No password field, no TOTP step; `require_2fa` is kept only so
  older `site.toml` files load (a user-verified passkey is two factors).
  Every lever that cuts service shows its preview, then asks for a fresh
  passkey assertion (`ControlRoom::recheck`): a new `confirm` challenge
  bound to the operator's account each time, answered in `confirm`, and
  only that account's passkeys count. Break-glass operators keep the
  printed confirmation code. Passkeys are checked against the site's
  origin (scheme, host, port), so for now a browser signs in at the
  site's own address; the separate `listen` door needs an origin of its
  own under the site's host name (open question for the owner).
  The host acceptance check signs with a software passkey from
  `engine control softkey` (debug builds with `fault-injection` only).
  Restoring levers (bring back, resume,
  unblock, normal mode, check or limit off, no shedding, the hold) need
  no re-check: undoing must never be harder than breaking.
  `Cache-Control: no-store` and no CDN header on every answer.
- **Break-glass: a socket, and links signed on the host.** The host
  credential is `.engine/control.key` (32 random bytes, 0600 in the 0700
  `.engine/` with its `.gitignore`; refused when others can read it).
  `engine control` uses a Unix socket rather than a file the server
  watches: an answer comes back at once (applied, refused and why), the
  kernel names the caller (`SO_PEERCRED`, checked against the key file's
  owner), and nothing polls. Three checks: the socket file's mode, the
  caller's uid, the credential in the request. A path too long for a
  socket name uses `$XDG_RUNTIME_DIR`. With no server running, levers
  with state are saved for its next start. `engine admin break-glass`
  signs a token on the host (`HMAC(key, nonce | expiry)`, at most 15
  minutes), so the server needs nothing but the key to check it; each
  nonce is taken once (memory plus `.engine/break-glass-used`, so a
  restart cannot replay one). The link opens a page whose button signs
  in (a POST: a link previewer cannot use it up). Dangerous levers then
  ask for an eight-digit code derived from the nonce and printed beside
  the link, never in it.
- **Logged and alerted.** Every lever, sign-in, approval and
  break-glass issue and use is in the audit log (`source` `control`, the
  new `actor_kind` `operator`), written on the reserved pool. While the
  database is down (or the write fails within 3 s) the entry is
  appended to `.engine/control-audit.jsonl` (0600) and replayed with its
  original time (`INSERT_AUDIT_AT`) once the database answers; the file
  is renamed before replay so new entries never mix in. The engine has
  no alerting yet, so an alert is an `error: ALERT: control room:` line
  in the server's log plus counts in the health endpoint's detail
  (`control.break_glass`, `audit_waiting_on_host`); mail and
  notifications join when the notifications feature lands.
- **The levers.** Switch off and bring back (`Registry::bring_back`:
  switched on, breaker closed, or a start tried now); modes; the shed
  floor; pause and resume of jobs (the jobs, mail and webhooks
  compartments switched off: jobs wait), publishing (a flag in the
  publisher: changes wait in the change log with the cursor kept) and
  editing; the rate limit; blocks; the check; the hold; revoke-all
  (`engine_sessions` emptied, every API token revoked, every other
  control session ended); rotate secrets (the engine's own: the host
  credential and the pass key; `ENGINE_SECRET_KEY` and database
  credentials come from the environment and are the host's to rotate);
  purge the CDN through the site's `CdnPurger` directly (works with the
  database down; tests use the recording purger).
- **Deferred, with reasons.** Roll back: the engine keeps no previous
  release or previous publish (`engine build` replaces the output, the
  publisher rewrites in place); content keeps revisions. Releases come
  with Ingotyard and backups with v1.1. Country blocks: they need a
  GeoIP database, and no MMDB reader is in the tree; adding one without
  a database to test against would ship untested code, so countries are
  left for v1.7's edge work. Mail or webhook alerts: no notification
  system yet.
- **Manual over automatic.** The compartments' trial now closes a
  breaker with a compare-and-swap (`TRIAL` to `UP`), so an operator's
  switch-off made while a trial was out is no longer undone by it (it
  could be before). The hold (`Registry::set_hold`) stops trials and
  restarts until an operator brings a compartment back or releases it;
  self-healing (v1.1) and the scaler (v1.7) will read the same flag. The
  levers' state is kept in `.engine/control.json` and put back at start,
  with a line saying so.
- **Two people.** `[control] two_person = true` makes revoke-all wait
  for a second operator: a different account (not the same name or user
  id, never a break-glass session), with its own re-check, within an
  hour. Restore and failover join when they exist.
- **Who the client is (security review, same day).** One rule,
  `engine_core::control::Trust::client`, serves blocks, the rate limit,
  the pass, the audit log and the control listener's allow-list:
  - the peer, unless the peer is a trusted proxy (`[control]
    trusted_proxies`; default this machine when `[auth] behind_proxy` is
    on, since Caddy on the same host is the shipped front door, else
    nobody);
  - then every `X-Forwarded-For` line joined in order (`get_all`), and
    the entry `proxy_hops` from the right; only those rightmost entries
    are parsed, so what the client wrote to their left can neither be
    taken nor force a fallback;
  - if they are malformed, the peer. The allow-list refuses a request
    whose client resolves to a trusted proxy itself (a client it cannot
    name is never "local"). *Changed 2026-12-15: a client that cannot be
    named is unknown, never the peer; see "Client unknown behind a proxy"
    under v0.1.1 edge.*

  The first version read only the first header line, took its last
  entry, and trusted it from any peer when `behind_proxy` was set: a
  client could send its own line, or a second one, and a forged
  `127.0.0.1` could have satisfied the allow-list. Sign-in's own rate
  limit (`engine_core::web::Client::ip`) still uses the older
  last-entry rule; moving it to `Trust` is left to account security.
- **The rate limit cannot be reset by spraying addresses.** A full shard
  (4,096 addresses) used to be cleared, so an attacker spraying
  addresses (cheap with IPv6) could wipe real flooders' buckets. Now:
  - one entry of a 16-entry sample, the least recently seen, is
    forgotten (an approximate LRU; a flooder, seen constantly, goes
    last);
  - a new address arriving at a full shard starts with an empty bucket,
    never a full one;
  - IPv6 clients are keyed by their `/64` (`[control] ipv6_prefix`).

  A test sprays twice the table's size while a limited flooder keeps
  asking: it stays limited.
- **Acceptance** (`scripts/check-control-room.sh`, a `host` job). The
  cms example on the app preset, debug with `fault-injection`, the
  engine pinned to one CPU, on a PostgreSQL container of its own. The
  flood is wrk at 512 connections on pages rendered per request; it
  goes through a small TCP relay that connects from 127.0.0.3, because
  wrk cannot choose a source address and Docker's bridge cannot reach
  this host through its firewall. Search and the API are broken with
  injected panics.
  - Last run under that flood, with a per-request page taking 2.5 s
    against 19 ms unloaded: sign-in on the control listener 0.73 s,
    files-only 0.33 s, block 0.14 s (7,083 requests turned away in the
    next 1.5 s), both compartments back 0.03 s; 1.25 s for the four
    steps (5 s budget for sign-in and each lever).
  - An earlier run took 1.40, 0.83, 3.00 and 3.43 s on a busier
    machine: one audit write hit its 3 s timeout and was kept on the
    host, then replayed. Slow levers and audit writes are now logged.
  - With the database container stopped: the password sign-in is
    refused with a pointer to break-glass; the break-glass sign-in and
    the panel took 0.01 s; the link works once; a lever confirmed with
    the code is kept on the host; `engine control status` answers. With
    the database back, the five host entries were in the audit log
    within 2 s.
  - Observed, not changed: under this flood the shedding level stayed
    0. The engine is CPU-bound on one core, so no request waits for a
    connection or a render slot, and the starved-runtime signal never
    held for three ticks running. Whether CPU saturation should raise
    shedding is a question for the proving ground's tuning.
- **Fault injection over the socket.** `engine control fault <c> <fault
  | clear>` exists only in debug builds with `fault-injection`, like the
  hooks it reaches; the acceptance script uses it on a running server.

### Contrib set and SEO (2026-11-30)
Roadmap v0.9: "Contrib set: RSS/Atom feeds, redirects manager, flash
messages, admin list filters, bulk actions and inline editing, CSV
import/export, object-level permissions", and "SEO and sharing". Modules
`engine_core::{seo, cards, redirects, flash}`, `engine_content::{redirects,
csv, exchange}`, `engine_auth::objects`, `engine-admin/src/contrib/`,
`engine-cli/src/contrib.rs`.
- **Feeds are routes.** A `[[routes]]` entry with `[routes.feed]` (a type
  or a named query, Atom or RSS) renders a built-in template
  (`feeds/atom.xml`, `feeds/rss.xml`, overridable) through
  `feed_entries(feed)`, which calls `list_items` or `query`. So a feed
  records the cache tags of what it lists and the publisher rewrites it
  with the pages that list the same items: "kept in step" is the tag
  index, not a second mechanism. A feed is a file path (`.xml`, `.atom`,
  `.rss`) in `publish` or `build` mode, never `request`.
- **The sitemap follows the set of pages.** `engine build` wrote it
  before; now the publisher writes it again when a batch deletes a page
  or records one the tag index did not hold (one `count` over the
  batch's paths), from the tag index plus the `build` routes: one query,
  no render.
- **Social cards: bundled fonts and the png crate** (text drawing replaced
  on 2026-12-11, D034: see "Social cards: shaped text"). The ask
  was "SVG to PNG with a pure-Rust rasteriser if cheap". resvg is pure
  Rust but not cheap here: some thirty crates (usvg, fontdb, rustybuzz,
  tiny-skia...) and it still needs fonts, which containers lack. A card
  is a background, rectangles and wrapped text, so the card template is
  a small TOML file (`cards/default.toml`, every string a template
  expression) drawn by the engine, PNG by `png` (already in the tree
  through `image`), fast compression. Behind engine-core's `cards`
  feature, which `publish` brings: the static preset has no font in its
  binary.
  - **Drawn once per change.** The PNG carries a hash of its spec (a
    `tEXt` chunk in its first bytes). The publisher reads the first 128
    bytes of the published card (disk) and skips an unchanged one; a
    bucket target cannot read back, so each publisher process remembers
    the hashes it drew. A build hard-links the previous build's card when
    the hash matches. Names are stable (`/_engine/cards/<page path>.png`),
    not content-hashed, so a card that fails to draw keeps its last good
    copy and the page still points at it.
  - **Recorded like tags.** `social_card(page)` records the card in a
    thread-local collector while a page is rendered for writing
    (`Renderer::render_for_publish`); a request render records nothing.
- **JSON-LD is declared in the type file** (`[jsonld] type`, properties
  mapped to fields; relations give the related item's title, media its
  address, terms their names, Markdown its text). The content extension
  replaces core's `jsonld(page)` and falls back to it (the home page's
  `WebSite`). The JSON is escaped (`<`, `>`, `&` as `<`...) so no
  value can end the `<script>`.
- **Canonical, Open Graph, hreflang in one partial**, `seo.html`,
  included by the built-in layout (every example and theme extends it). A
  `canonical` value on a page or item overrides the address.
  `alternates(page)` is the `hreflang` seam: `engine_core::seo::
  alternates` returns nothing until internationalisation (the next task)
  fills it; the partial already prints what it returns.
- **A `sharing` compartment.** Feeds, the sitemap, cards and the
  redirect file are work a publish does beside its pages; putting them
  in `publish` would let a broken feed count against rendering pages.
  `compartments::isolated` runs such background work admitted by the
  compartment's breaker with its outcome counted, a panic caught, the
  fault hooks applied; refused, the caller keeps what it had. A degraded
  `sharing` leaves those files as they were while every page is still
  written. `tests/sharing.rs` breaks it with each fault (in
  `scripts/check-compartments.sh`): pages publish, the feed, sitemap and
  card keep their last good copies, health says why, and the next
  publish after the fault brings them up to date. Background priority;
  the default pool share.
- **Redirects: the database for editing, a published file for serving.**
  Every change to `engine_redirects` adds an `engine_changes` row of the
  pseudo type `_redirects` (a statement trigger), so the publisher of
  whichever process serves the site writes `.engine-redirects` into the
  local output folder (a dotfile: the front door never serves it); the
  admin also writes it at once. The file server keeps the table in
  memory, looks at the file at most once a second (one `stat`) and reads
  it only when its size or time changed; a file that cannot be read
  keeps the old table, a line that fails the checks is skipped.
  - **Only on a miss, before render-on-miss.** A request that finds its
    file never looks at redirects, so the published-file path is
    unchanged (the speed guard below). A miss checks the table before
    asking the publisher to render, so an old address costs no database
    query. A page wins: publishing an item at an address removes a
    redirect from it.
  - **Caddy unchanged.** The shipped front door already sends misses to
    `engine serve`. A Caddy-only map (with the engine stopped) was
    considered: Caddy's file matcher cannot carry a target URL without a
    plugin, and a generated Caddyfile snippet would need a reload per
    change. With start on demand, an old address wakes the engine.
  - **Open-redirect safety.** Targets are a path of this site (one
    leading `/`) or an `http(s)` URL with a host and no user name; no
    `javascript:`, `data:`, `//host`, backslash, quote, space or control
    character, at most 2,000 bytes; sources are paths of this site, never
    the engine's own. Nothing in a request chooses a target (only the
    request's query string is carried over, when the target has none).
    The reader applies the same checks, so a hand-edited file cannot add
    an unsafe one.
  - **Loops** are refused with the chain they would make, and so are
    chains over five hops; saves take a transaction-scoped advisory lock
    so two saves cannot each make half a loop.
  - **Slug changes** add a 301 in the save's own transaction (a lifecycle
    sink, so every way of saving does it) and repoint redirects that led
    to the old address. 301s may be kept by browsers for an hour
    (`max-age=3600`), so a correction reaches them the same day.
- **Flash messages: a cookie, not the URL.** The admin's
  `?notice=` codes stay for the pages that use them; new and converted
  actions set `__Host-hammerwright_flash` (`HttpOnly`, `SameSite=Lax`,
  one minute). The admin reads it through a task-local set by a small
  layer, and clears it in the response of the page that printed it.
  Pages rendered per request read it too (and are then personal, never
  cached). It is not signed: only this origin can set a `__Host-` cookie,
  and it is printed escaped. The admin's live region (`role="status"`)
  is always in the page, so htmx's out-of-band swap is announced; no
  focus is moved.
- **Bulk actions audit per item.** The owner's choice: each item is
  saved through the store on its own (its validation, hooks, audit row and
  webhook event), the batch id is on the `Actor` (so it reaches the audit
  row's new `batch` column and every event's `actor.batch`), and one
  failure never stops the rest. A single "bulk" audit row was rejected:
  it would hide which items changed from the item's own history. At most
  500 items; delete asks once more.
- **CSV without a dependency.** A small RFC 4180 reader and writer
  (`engine_content::csv`): UTF-8 with a byte order mark (spreadsheets read
  accents), `\r\n`, quoting. Cells that start with `= + - @`, tab or CR are
  written with a `'` (OWASP's CSV injection advice); import removes that
  prefix, so an export round-trips. Limits come from the machine (1/128 of
  memory, 1 to 64 MiB; a row per 128 bytes, at most a million;
  `[limits] csv_import_mb`), checked while the upload is read. The
  preview and dry run run the save's field rules (`Store::
  validate_changes`, model `check_values`) and rights per row; checks
  that need the row in the database (`unique`, cross-field checks, hooks)
  run on the real import and are reported per row there.
- **Object grants only add.** `engine_object_grants` (roles feature): a
  role or an account, an item, four rights (any implies view; creating
  stays a type right). Additive because a grant that could take away
  would need every type check to read grants; adding means a type the
  roles open needs no grant lookup at all.
  - **Cheap:** the session's `Access` carries a per-type summary (one
    grouped query when the session is read, none for administrators);
    lists of a type the roles do not open are filtered in SQL
    (`ListQuery::granted`, a semi-join on indexed grants); one item's page
    or a bulk action reads exactly those items' grants in one query and
    uses `Access::for_item`.
  - **Everywhere:** admin handlers narrow the session per item; the API
    narrows the caller per item and filters lists; CSV export filters,
    import checks each row; `engine console --as EMAIL` checks each
    content command and refuses raw SQL and named queries, which would
    bypass both. Without `--as` the console stays the owner at a shell.
- **Security review, same day: nothing the user may not see leaks.**
  - *Bulk actions* checked only at the action; the delete confirmation
    listed the title and status of every selected id. Now every item's
    grants are read first and an item the user may not see, or may not
    do the action on, is never named on any screen (confirmation or
    result): it is "not permitted (or no such item)" by number, and the
    two cases are not told apart.
  - *CSV* widened the columns to every field when only object grants
    opened the type. Now the columns are the fields the user may see on
    some exported item, with each item's rights the type's rights
    narrowed by its grants (`Access::for_item`, which never opens a field
    the type's grant hides), and a cell the user may not see on its item
    is empty. An import row is checked field by field against its own
    item's rights and refused with the fields it may not change.
  - *Filters* on a hidden field (`f.<field>`), a title search when the
    title is hidden, and sorting by a hidden field would let anyone read
    it by trying values. The admin drops such filters and searches; the
    API refuses them (`400`), and so does the console's `--as` (and its
    export, unless every field is readable).
- **Accessibility check of posted pages.** Bulk results, the delete
  confirmation and import reports answer posts, so the crawler never
  reaches them; `axe-check.mjs --posts` posts with the page's CSRF token
  and checks the answer (and TagCheck its saved HTML). The posts the a11y
  run makes change nothing (already published items, dry runs).
- **Speed note (same day): pages rendered per request lost a third.**
  `scripts/check-speed.sh` on the benchmark machine went from 1193 render
  / 2495 search req/s (`9534570`) to 793 / 1918 after this set, above the
  floors, so nothing failed. Measured, not guessed (statements per
  request with the test client; instructions per request with `perf
  stat` on the engine, old and new binaries side by side; an empty
  `seo.html` brought the new engine to the old one's count exactly):
  - *Two statements twice.* `jsonld(page)` in the `<head>` read the
    article's author (`get_item`) and cover (`media`), which the template
    then read again: 6 statements where the page needs 4. Both functions
    now keep what they found in the render's temporaries (minijinja's
    `State::set_temp`), so a render asks once and still records its cache
    tag on every call; nothing outlives the render.
  - *A social card resolved on every request.* `social_card(page)` parsed
    the card's TOML, rendered its seven strings as templates and hashed
    the spec, then dropped the result: outside a publish nothing is
    collected. It now returns the address before that work unless
    `cards::collecting()`. `feeds()` and the home page's `WebSite` are
    built once at start, and `jsonld` no longer clones the type.
  - *Bytes.* The page grew by about 1.1 KB (Open Graph, feeds, JSON-LD),
    and every byte of a page rendered for a signed-out visitor is hashed
    for its ETag: SHA-256 without SHA instructions (the benchmark's Xeon
    4214 has none) was about 33 instructions a byte, a sixth of the
    search page's work before this set. The request ETag is now 128 bits
    of BLAKE2b (`request::etag_hash`; already in the tree through argon2),
    still a cryptographic hash, at about a third of the cost. The ETag's
    shape (`"r` + 32 hex) is unchanged, so browsers revalidate once.
    Published files keep SHA-256 ETags (hashed once per file, cached).
  - Instructions per request (user), `9534570` / with the first two
    fixes / with BLAKE2b too: render 775k / 929k / 785k, search 473k /
    551k / 457k. `tests/request_queries.rs`
    pins the statements: 4 for the article rendered per request, 1 for
    search. `scripts/check-speed.sh` on the same machine, before the fix
    800 / 1855 (file 6567); after, two runs back to back: file 7360 /
    7499, render 1075 / 1188, search 2352 / 2321 req/s. Idle memory
    (`scripts/check-memory.sh`) 26,456 KiB, from 28,572.
- **ttf-parser unmaintained (2026-11-30, owner; closed 2026-12-11).**
  RUSTSEC-2026-0192 was ignored while fontdue drew the cards. The cards
  moved to `skrifa` (D034), ttf-parser left `Cargo.lock` and the ignores
  left `.cargo/audit.toml` and `deny.toml`.
- **Not done here:** CSV of app models from the command line (the admin
  has it); a card for pages that are only rendered per request; feeds of
  Markdown sections (types and named queries only); redirects as bucket
  object metadata (with the `s3` target the engine answers them from
  its local output); a dry run that also runs hooks and `unique` (that
  needs a rolled-back transaction per row, which the store does not
  offer yet).

### Internationalisation (2026-11-30)
Roadmap v0.9: "Internationalisation: translations, locale-aware dates and
numbers, time zones, translated content and URLs". Modules
`engine_core::i18n` (catalogues, locale data, formats, languages and their
URLs, template functions), `engine-cli/src/i18n.rs` (the engine pages'
language, the switcher, `/`), `engine-admin/src/translations.rs`; the
store, the content extension, search and the publisher learnt languages.
- **Catalogues: Fluent syntax, read by the engine.** Fluent rather than
  gettext: plurals are CLDR categories selected inside the message (a
  translator writes Polish's four forms without a formula in a header),
  messages have ids rather than English text as keys (a changed English
  sentence does not orphan its translations), and translation tools
  (Pontoon, Weblate) read it. The `fluent-bundle` crate was not taken:
  nine crates, bundles that are not `Sync` without a second memoizer, and
  an argument map built per call. `i18n::fluent` parses the subset the
  engine needs (messages, terms, attributes, variables, references,
  select expressions on plural categories, numbers and keys, `NUMBER()`)
  into patterns once; a message without placeables is handed out as the
  text it was parsed into (one binary search, no allocation after its first use);
  the rest format into one `String`. An entry that does not parse is
  reported with its line and left out, never the file; a `}` or variant
  in column 0 continues an open placeable, as Fluent allows. Isolation
  marks around placeables are not written: messages are escaped HTML
  text, and `<bdi>` is the template's tool.
- **Lookup order:** the locale, its language, the site's default
  language, English; then the id itself. Fallbacks are flat (each
  language's own messages, loaded once, in a list), so English ↔ default
  can never recurse. A language's catalogue is parsed the first time it
  is used: a site in one language reads only that one. A site's file
  overrides the engine's message of the same id. `engine doctor` lists,
  per language, the messages it lacks against the default language and
  English, and every problem found reading the files.
- **Engine text.** English is complete (about 710 messages: site
  templates, account pages, the admin, the control room, the shop, mail,
  the "temporarily unavailable" page). Most template text was converted
  by a script that gave each text node and label an id made from its
  words; sentences built around values were written by hand where a
  translation needs the whole sentence (counts with plurals, "Signed in
  as", the conflict screen). The first version shipped Polish for the
  visitors' pages, account pages, mail, errors and the admin's main
  screens (dashboard, lists, editing, deleting, notices); see the owner's
  decision below for the shipped set. Arabic is a small sample
  (navigation, sign-in, the dashboard) that proves right to left. Rust code passes message ids (titles,
  notices, errors) and the engine's templates print `t(x)`, which gives
  any text that is not an id back unchanged, so no handler changed type.
  About 120 admin sentences that mix text and values in one line (job
  and delivery counts, import help, the control room's detail lines) are
  still English in the templates: not in the catalogue yet.
- **Locale data: a small CLDR table, no ICU.** ICU4X's compiled data and
  chrono's `unstable-locales` (all of glibc's locales) each cost
  megabytes for what pages use: month and weekday names, four date
  patterns, two time patterns, separators, currency placement, native
  digits. `i18n::data` holds those for English (US, UK), German, French,
  Spanish, Italian, Dutch, Portuguese, Polish, Arabic and Hebrew
  (Unicode License v3, in `crates/engine-core/locales/CLDR-LICENSE.txt`); other
  languages use English formats and doctor says so. Plural rules for
  about thirty languages are written out from CLDR's rules. Cost, with
  `jiff` and the catalogues: the `cms` release binary went from
  32,523,672 to 34,043,928 bytes (+1.45 MiB, both built the same day):
  the time zone database built in is 230 KB, the three catalogues 55 KB
  of text, the tables about 10 KB, and the rest is code (jiff's zone
  rules and parsing, the i18n module). Memory: see the speed note.
- **Time zones: `jiff`.** IANA names, read from the system's zoneinfo,
  else from the copy of the database built into the binary
  (`tzdb-bundle-always`: containers often have no zoneinfo; nothing is
  downloaded). Stored times stay UTC; a time is moved into a zone only to
  be shown. A calendar date (`2026-11-30`) is never moved. The zone is a
  filter's `tz=`, the page's `time_zone`, the visitor's cookie or
  account (engine pages), else `[i18n] time_zone`.
- **The engine's pages' language: a task-local set by a layer on the
  feature routers.** The layer reads the explicit-choice cookie (and the
  zone cookie) and runs the handler in that scope; `t()` and the `date`
  filter of the engine's templates read it. The published-file router
  and request pages are not under it, so the file path is unchanged. The
  account's choice is copied into the cookies at sign-in and when saved
  in the profile, so no request reads the account for its language.
- **`Accept-Language` only at `/`, and only when every language has a
  prefix.** `/` then answers `302` to the explicit choice, else the best
  match, else the default (`Vary: Accept-Language, Cookie`, `private`).
  A plain web server serves the built `index.html` instead (a refresh to
  the default language and links to the others). When the default
  language is at the root, `/` is its home page and nothing reads the
  header. Published pages never vary on it.
- **Translated content: each translation is its own item (the owner's
  decision), in a translation group.** A type file says `translatable =
  true`; `engine types sync` adds `locale`, `translation_group` and
  `source_version` and makes slugs unique per language (existing rows
  become the default language's, each its own group); undoing that is a
  hand-written migration. A new group's id is the new item's id, taken
  with `nextval` before the insert. Validations, hooks, the audit log and
  webhooks run per translation; `Event` gained `locale` and `group`, the
  audit table the same two columns (`lifecycle/0003_locale`), and the
  webhook body names them under `object`. Object grants were already per
  item.
- **An item's translations come with its row.** The item's select list
  gains a correlated subquery (`json_agg` of the group's other rows), as
  the terms column did, so an item page on a multilingual site runs the
  same statements as before (`tests/request_queries.rs` asserts 4 for the
  Polish article and 1 for the Polish search, as with one language). The
  page records its translations' item tags, so a translation published,
  renamed or withdrawn rewrites the pages that name it; a new
  translation's own change finds its siblings' pages.
- **Out of date.** A translation keeps the source's version it was last
  checked against (`source_version`; the source is the default
  language's item). The admin flags a translation whose source moved on,
  and "up to date" on save records the source's current version. A
  field-by-field comparison of the source's revisions was not built.
- **URLs.** A language's prefix (or domain) is applied around the
  existing routes rather than inside them: plain routes are made once per
  language (`[routes.paths]` translates a path), Markdown files carry
  their language in the name (`about.pl.md`), pattern routes match the
  path without its prefix and get the language as a parameter, so the
  route table and the single-language path stay as they were. A
  translatable item has one page; other items one per language. A domain
  language is still published under its prefix and its public addresses
  drop it: one output folder, one tag index keyed by path.
- **Sitemaps and feeds per language.** `sitemap.xml` becomes an index of
  `sitemap-<tag>.xml` (each language's public addresses); feeds are plain
  routes, so each language has its own, listing its items. Slug-change
  redirects pair each language's old address with the same language's
  new one.
- **Search per language.** Each document carries its language and is
  stemmed with that language's PostgreSQL configuration where one is
  installed (checked once against `pg_ts_config`), `simple` otherwise
  (Polish has none in PostgreSQL). A search in a language finds its
  documents and those of types that are not translatable. The
  single-language statements are unchanged; a multilingual search runs
  its own (`PAGE_LOCALE`), still one statement.
- **A broken catalogue or locale never stops serving.** A bad `[i18n]`
  is a warning: the site is served in `[site] language` alone. A
  catalogue that does not parse loses only its broken entries; a lookup
  that panics is caught and answered in the default language, counted
  and reported. The fault suite (`scripts/check-compartments.sh`) breaks
  a catalogue and makes lookups panic, per site, and checks pages keep
  rendering in the default language and recover when cleared. i18n is not
  a compartment of its own: it has no routes, jobs or pool share to shed;
  its failures degrade to the default language instead.
- **Speed and memory.** `scripts/check-speed.sh` twice after the last
  change (no CI job on this machine's runner at the time): file 7348 /
  7182, render 1166 / 1098, search 2294 / 2321 req/s (at `78fd977`: about
  7400, 1075 to 1188, 2320 to 2350). A first pair, before two fixes, had
  search at 2243 / 2242, about 4% under: `t()` and `alternates()` looked
  for the page's `locale` and `translations` in the render's context on
  every call, and a lookup that finds nothing walks every scope of the
  render. On a site with one language they no longer look (nor do
  `search()` and `get_item`), and the default language's catalogue is
  read without a lock. Request pages run the same statements with one
  language and with two (4 and 1). Idle memory (`scripts/check-memory.sh`):
  28,232 and 27,912 KiB against the 28,672 budget (a first run straight
  after a release build, on a busy machine, read 30,300); measured the
  same way the same day, the base binary used 28,284 and 28,560 KiB and
  the new one 28,204 and 27,976 KiB: about 0.5 MB more anonymous memory
  (the English catalogue, parsed at the first engine page) and slightly
  fewer file-backed pages. The budget was not raised; its headroom is now
  about 0.5 MB.
- **The shipped languages (owner, 2026-12-01).** The engine's admin
  catalogues are English and Arabic plus Spanish, French, Portuguese and
  Simplified Chinese, the same scope as the first Polish catalogue. Every
  catalogue but English is marked, in a header comment and in the docs
  ("Languages"), as a machine-drafted first pass that needs review by a
  fluent speaker (`i18n::MACHINE_DRAFTED` lists them). Polish is no longer
  shipped: it stays as a test fixture (`i18n/fixtures/pl.ftl`) because
  its four plural categories exercise the plural rules, which the
  shipped catalogues do not. `zh-Hans` falls back to `zh`, then English
  (the lookup's language step), and takes no plural forms: CLDR gives
  Chinese only `other`, and its catalogue selects only on exact numbers
  (a test refuses `one`/`few`/`many` in it). Chinese dates and numbers
  were added to the CLDR table. The a11y check covers the admin in each
  of the five languages.
- **Scope narrowed (owner, 2026-12-01, later the same day).** The owner
  then dropped the Spanish, French, Portuguese and Chinese catalogues from
  the plan: English and the Arabic sample are what the engine is meant to
  ship, with Polish as the plural-rules fixture. The four catalogues were
  already committed and stay, marked machine-drafted, until the owner
  decides whether to keep them; no more work goes into them. What stays
  regardless is the machinery (negotiation, the fallback chain, right to
  left, plural rules, per-language formats), a test that every English
  message is in each shipped catalogue or listed in
  `locales/untranslated.txt` (so CI reports a gap instead of hiding it;
  `HAMMERWRIGHT_BLESS=1` rewrites the list), and the docs page "Adding a
  language" for contributed catalogues.
- **Not done here:** translating taxonomy terms; per-language 404 pages
  (the 404 is the default language's); a per-language `og:locale`;
  `xhtml:link` alternates inside the sitemaps; validation messages
  produced in Rust (`is required`...) are English; the remaining admin
  sentences above; feed entry addresses on a language's own domain; XLIFF
  export and import (the v1.x translation workflow builds on this).

### v1.0 proving ground (owner, 2026-11-29)

The owner asked for most of the v1.0 phase to be testing, benchmarks and fine tuning against real sites rather than synthetic pages: a static site, a CMS site, a site built with the page editor and a web app with username and password logins, all in Docker, with simulated traffic from several instances. Choices made with the owner:
- **Test host:** Linux on the development server, which is close to rented cloud hardware. It runs in an isolated system container (LXD, Docker nested inside) rather than in the server's own Docker, so the tests never share containers, ports or volumes with the owner's running sites. An LXD VM, or a hypervisor VM, is the fallback.
- **Web app:** "members and bookings" was chosen because it uses the most of the engine in one app: accounts, forms, jobs, mail, live updates and payments.
- **Addresses:** local `.test` names with Caddy's local CA. They exercise TLS and HTTP/3 like a real deployment, with no public domain or ACME.
- **Load generators:** containers on this machine and on a second machine on the LAN (Docker Desktop on Windows). The traffic crosses a real network, and Ingotyard gets a Windows rollout.
- **Tuning:** the "no tuning passes before v1.0" rule (2026-11-27) ends at this phase; the proving ground is where tuning is measured.

### v1.7 traffic and edge, v1.8 AI operation (owner, 2026-11-29)

The owner asked for three more post-v1.0 milestones:
- a load balancer that can be stood up, that balances requests and traffic, and that adds hosts in Google Cloud or AWS when needed;
- first-class Bunny and Cloudflare integration;
- MCP instruction sets so an AI assistant or a local model can administer, draft, publish, edit, check and deploy the whole stack.

The owner offered a new repository for the load balancer.

- **No new repository; it goes in Ingotyard as a component.** The positioning rule is one product per job, with heavier features as toggles or separate Ingotyard components, so a small install stays one Caddy. Caddy already balances HTTP/1–3 with health checks, so the balancer is Caddy configuration plus a small control loop for scaling, not a second proxy. The scaler drives the clouds' own scaling groups, AWS Auto Scaling and Google Cloud managed instance groups, where they exist, rather than reimplementing them, and adds spending caps.
- **CDNs:** the v0.8 `CdnPurger` trait stays provider-neutral, and Bunny and Cloudflare become adapters behind it with setup, rules and analytics. v1.5's "several CDN providers" now points to v1.7.
- **MCP:** the admin, CLI, API and MCP tools must be thin layers over the same operations, so an assistant can do nothing a person with the same role cannot. Approvals, the audit log (v0.9) and scoped tokens (v1.3) carry the safety. The instruction sets are tested on a local open-weight model as well as a hosted one, because the owner wants local models to work.
- **Numbering:** added as v1.7 and v1.8 after the existing v1.1–v1.6 so earlier references stay valid; the section already says the order can change with demand. Later gateways moved to item 19.

### More of the roadmap: suggested gaps and self-healing (owner, 2026-11-29)

The owner accepted every gap suggested on 2026-11-29 ("I like all of these ideas... even if they go into v2.x") and asked what self-healing would include. Where each went:
- **v0.9:** organisations and teams, account security (passkeys, credential-stuffing protection, breached-password refusal against a local hash list, a proof-of-work bot challenge), upload scanning and moderation, mail deliverability, notifications, and SEO and sharing. They come before v1.0 so the proving ground's members app can exercise them under load. v1.0 adds no features.
- **v1.0:** energy per thousand requests is measured in the proving ground.
- **v1.1:** self-healing. It extends what v0.8 already does on one host: database reconnects, the form spool, published fallbacks, start on demand and job release. It belongs with high availability because the same checks drive failover.
  - **Rules:** every fix is audited, fixes are rate-limited, and the system escalates to a person when a fix fails. Fixes that could lose data need approval.
- **v1.3:** an OAuth 2.1 authorisation server, which v1.8's remote MCP needs.
- **v1.4:** search by meaning with pgvector, which keeps one database; AI help for editors, always accepted by a person; and real-user Core Web Vitals.
- **v1.5:** status pages, energy and cost per site, and preview environments per change.
- **v1.6:** full export in an open format, and opt-in crash reports.
- **v2.x:** video streaming, and sales tax and VAT.

### Compartments: a broken feature never takes the site down (owner, 2026-11-29)

The owner wants the stack to work like the Apollo guidance software: "everything has a small compartmentalized job it does fast, super well, and predictably". Any feature that is not the heart of web serving should be able to fail while the engine still serves, without the WordPress failure where one fault stops PHP rendering the whole site. This is now a Goal.
- The v0.9 "Compartments" block makes it concrete: per-feature fault isolation, bulkheads, circuit breakers, starting degraded, fixed priorities, and visible state.
- It is checked by a CI fault-injection suite that breaks each feature in turn.
- It is scheduled as the second v0.9 task, straight after the model lifecycle, so every later feature is built inside a compartment instead of being retrofitted.
- v1.1 self-healing builds on it: the compartments contain faults, and self-healing repairs them.

### The control room: admin access as the capsule (owner, 2026-11-29)

The owner: the admin sign-in and admin panel "are like the space capsule". They must stay accessible while the system sheds low-priority work, so people can get in during a crisis or an attack and "make things whole again", with "levers that can manually control the ship" when self-healing is not enough.
- **Priority:** the control room shares the top priority with published pages and has reserved capacity that is never shed.
- **Content editing stays separate:** it is still a compartment with a lower priority. A struggling system keeps the controls even when it stops taking edits.
- **Shell access:** `engine control` and a break-glass one-time link from a host shell work with the database down.
- **The levers:** recorded in the v0.9 "Compartments" block. Those for later milestones join as they land.
- **Manual over automatic:** operators can pause the automation, and automation never undoes an operator's change while it is paused.

### Names and vocabulary: forged in a flight-grade craft (owner, 2026-11-29)

The owner considered a space-themed name and decided to keep Hammerwright, with the space idea in the vocabulary instead. Hammerwright is "the place the web is forged, but it's done in a spaceship Ingotyard". The product is durable, and it is forged with and within a highly resilient and predictable craft. The spec's "Names and vocabulary" section sets the rule: forge words for making, flight words for running and safety, used only where the analogy is exact, each with its plain meaning first. Reasons for not renaming: crowded space names (Rocket, Apollo, Gemini, Artemis, Astro's "Houston"); a third rename after the repo and crates.io changes; and the reputation comes from behaviour, not the name.

### Agency operations: credentials, flags, health, logs (v0.9, 2026-12-02)
- **Credentials:** a table per site database, `engine_credentials`, one row
  per name, each value sealed with the site key (the TOTP key:
  `ENGINE_SECRET_KEY` or `[auth] secret_key_file`) and bound to its name
  as associated data. `SiteKey` moved from engine-auth to engine-lifecycle
  (re-exported) so sites without accounts can keep credentials; the key
  derivation is unchanged, so stored TOTP secrets still open. Decrypted
  once at start into memory (`Context::credentials`); a value prints as
  `***`. A start with credentials it cannot open fails (like TOTP without
  a key). `engine credentials edit` uses `$EDITOR` on a 0600 file in a 0700
  folder (`$XDG_RUNTIME_DIR` first), removed afterwards.
- **Rejected:** an encrypted file in the site folder (Rails style): one
  install hosts many sites from their databases, and containers often have
  a read-only site folder; a second key just for credentials (one more
  secret to rotate, with no gain: the associated data separates the uses).
- **Feature flags:** `engine_flags` (name, on/off). Read through an
  in-memory map behind a `RwLock` (no query per request); loaded at start,
  reloaded every 15 s by a background task (skipped while the database
  sleeps or is down). A change in the control room updates that process's
  map at once. Each change and its audit entry (`flag.on`, `flag.off`,
  `flag.delete`, object type `flag`) are one transaction.
- **Rejected for flags:** `LISTEN` for instant reloads (a third held
  connection per process, and it would keep a sleeping database awake, for
  switches that change a few times a day); per-request reads (a query per
  request); percentage rollouts and per-user targeting (later, if asked:
  a flag is a site's switch for now).
- **Health:** the per-compartment endpoint already existed (v0.8); its
  reasons now pass through `log::scrub`, which hides URL passwords.
- **Structured logs:** `engine_core::log`, one event shape (time, level,
  message, request id, site, compartment), written as text or, with
  `ENGINE_LOG_FORMAT=json`, as one JSON object per line. One code path:
  the format is only how the same event is printed. The request id is the
  `X-Request-Id` header when sane, else made up when a line is written, so
  a request that logs nothing pays nothing. Errors go to every
  `ErrorReporter` installed (`engine_cli::log::add_reporter`); the engine
  ships no outside sink. Request render failures use it now; the other
  `eprintln!` lines move over as their code is touched.
- **Rejected:** the `tracing` stack (spans, subscribers and a dependency
  tree for what one small module does; spans can come later if profiling
  needs them).

### Two database logins (v0.9, 2026-12-02)
Roadmap (e), planning answer R26a: requests run as a role with rows only.
- **Owner and request role.** `<site>_owner` owns the database, its
  `public` schema and every table; only `engine migrate` (and its
  rollback) connect as it, through `ENGINE_DATABASE_OWNER_URL` or
  `[database] owner_url` (`DbConfig::owner_from_site`). `<site>_app`
  (`ENGINE_DATABASE_URL`) is what `engine serve`, jobs and every other
  command use: `SELECT`, `INSERT`, `UPDATE`, `DELETE` and the sequences
  (`USAGE`, `SELECT`, `UPDATE`), nothing else, and `NOSUPERUSER
  NOCREATEDB NOCREATEROLE NOBYPASSRLS`. An SQL injection can't change the
  schema, make roles or run `COPY ... TO PROGRAM`.
- **Grants follow the tables.** `engine migrate`, after applying, runs
  `engine_db::roles::grant` as the owner: grants on every table and
  sequence now, plus default privileges for those the owner makes later.
  An existing one-login site becomes the owner; it only needs a new
  request role. The request role is the URL's user name; with one login
  (development) nothing is granted and `engine doctor` says so.
- **Setup is printed, not run:** `engine migrate roles --name <site>`
  prints the superuser's SQL (roles, the database, `REVOKE ALL ON
  DATABASE ... FROM PUBLIC`, the schema's owner). The engine never holds a
  superuser login, and the hosting admin sees what runs.
- **Kept honest by tests:** `engine-db/tests/roles.rs` shows on a real
  server that the request role reads and writes rows and fails at
  `CREATE` (table, index, schema, function, role, database), `DROP`,
  `ALTER`, `TRUNCATE` and `COPY ... TO PROGRAM`, that its `GRANT` grants
  nothing, and that two sites' logins can't open each other's database.
  The query catalogue test checks every runtime statement is rows-only
  (or transaction control, `SET`); the migration runner's bootstrap DDL
  runs only in `apply` and `rollback`, as the owner.
- **Rejected:** keeping the owner URL in the server's environment and
  migrating at start (an RCE or a leaked environment gets schema rights;
  start-up already only checks for pending migrations); a role per
  compartment now (the planning answer's Q37 order: one request role
  first, compartments' roles later, when their tables are split by
  schema); row-level security now (it filters by organisation, which
  arrives in (f); `NOBYPASSRLS` keeps the request role ready for it).

### Many sites on one host (v0.9, 2026-12-02)
- **What existed:** one engine process per site (systemd template units,
  `host.toml` per-site settings, socket activation, a sleeping PostgreSQL
  per site), each with its own database, folder and environment file.
  Flags, credentials, caches, rate limits and compartments live in that
  process, so they were already per site.
- **Gaps closed:** every site ran as the same Unix user, so a site's
  process could read another's folder and its `/proc/<pid>/environ` (the
  database URL and site key), and PostgreSQL's default `CONNECT` for
  `PUBLIC` let any site's login open any other site's database. Now:
  a user per site (`hammerwright-%i`), `TemporaryFileSystem` +
  `BindPaths` showing only the site's own folder, `InaccessiblePaths` on
  `/etc/hammerwright/sites`, `ProtectProc=invisible`, `CONNECT` revoked
  from `PUBLIC`, and the owner login only in `hammerwright-migrate@`
  (its own environment file). A test reads the units and checks each.
- **Rejected:** one process serving many sites by host name (one site's
  crash, leak or stuck feature would reach the others; the compartments
  isolate features within a site, not tenants); `DynamicUser=` (a new uid
  at each start, which can't own a persistent site folder outside
  `StateDirectory`); `ProcSubset=pid` (hides `/proc/meminfo`, which the
  engine reads to size its limits).

### OpenAPI from the route table (v0.9, 2026-12-02)
- `engine_api::openapi::ENDPOINTS` lists each method and path with its
  summary and answers; `web::router` builds the routes from it (an
  exhaustive match from each `Op` to its handler) and `openapi::document`
  builds the OpenAPI 3.1 document, served at `GET /api/v1/openapi.json`
  (no token, cached in memory once, `Cache-Control: public`). A test
  routes every documented method and path to its op through the same
  builder, and checks every other method answers 405.
- **Generic over types:** `{ty}` is a path parameter, so the document is
  the same for every caller and names none of the site's types.
- **Rejected:** `utoipa` or `aide` (macros on every handler and a
  dependency tree for seven endpoints); per-type schemas in the public
  document (they would show a site's content model to anyone; a token-only
  per-type document can come later if asked).

### Closed-world routing and the fake-crawler check (v0.9, 2026-12-02)

The first items of the owner's cross-domain build order (security notes
6.12): cheapest and most protective first. Code: `engine_core::defense`.

- **Misses are sorted, not guessed at.** The engine knows its real URLs
  (published files, its reserved paths, rendered routes), so a request
  that finds none of them is a typo (under one of the output folder's
  top-level names or a reserved path), a stray, or impossible: a probe
  for software the site doesn't run (WordPress's own names, database
  tools, version-control folders, secrets files, `.php`/`.asp`/`.jsp`/CGI
  scripts). WordPress matches only WordPress's names (`wp-admin`,
  `wp-*.php`, `xmlrpc.php`), not every `wp-` slug, so a post called
  `wp-vs-static` is never a probe. Encoded bytes are not decoded: an
  encoded probe is at worst a stray, never a false ban. A site that does
  serve one class says so in `[defense] allow`.
- **An impossible path skips the render on a miss** and gets the site's
  ordinary 404 page (uniform refusals, 6.10). The check sits only on the
  miss path, so a request that finds its file or route pays nothing.
  Hidden paths too: `/.env` and `/.git/config` resolve as hidden files
  (a 403 for anything else), but a probe among them gets the same 404
  and the same mark. Caddy hands every dot-path to the engine rather
  than answering an empty 404 of its own, so these probes are seen and
  the refusal reads the same (2026-12-03 fix; a marked client's
  dot-paths are still refused by Caddy alone).
- **The reflex list is a folder of marker files, not a generated
  include that Caddy reloads.** One file per banned address in
  `.engine/reflex/`; Caddy's `file` matcher (`try_files /{client_ip}`)
  checks it on misses only, the same way it already reads the
  `.engine-keys` markers. A ban takes effect at once and ends when the
  engine deletes the file: no reload per ban, no config churn during a
  scan, and nginx can use it with `-f`. The Caddy snippet itself is
  static, in `deploy/hammerwright-site.caddy`. Rejected: a generated
  `remote_ip` include plus `caddy reload` (one reload per new scanner;
  needs a path unit or the admin API).
- **Bans are short and cover one class of path.** 15 minutes, doubled for
  a repeat within a day, 4 hours at most, never permanent; IPv6 is
  counted per prefix (the control room's `ipv6_prefix`) but marked per
  address, since Caddy can't mask (up to 16 addresses per prefix). The
  ban covers misses only: published pages, engine routes and forms still
  answer, because many clients share one address behind carrier-grade
  NAT. A page the engine would render on its first visit is a miss for a
  marked address until the ban ends: an accepted cost. The front door's
  own address and the trusted proxies are never marked (without a trusted
  proxy, the peer is Caddy, and nobody is banned). `engine serve` empties
  the list when it starts and stops, so a sleeping site keeps no stale
  bans. `engine dev` keeps bans in memory only.
- **Passive only.** The engine observes requests for paths that don't
  exist and never injects decoy links or pages for suspected clients
  (stay-out list, 6.12).
- **Fake crawlers: forward-confirmed reverse DNS, off the request path.**
  A `User-Agent` claiming Googlebot (and Google's other crawlers),
  Bingbot, Applebot, YandexBot or Baiduspider is checked against the
  domains those operators publish: the PTR name must be the domain or
  under it (a label boundary, so `evilgooglebot.com` fails), and resolve
  back to the address. Requests read a sharded cache only (pass for a
  day, failure for an hour); unknown addresses are looked up on a
  blocking thread after the answer is ready, at most 8 at once, with the
  system resolver (`getnameinfo`, `getaddrinfo`): no new dependency.
  Failures are counted, logged and marked on the request
  (`defense::crawler::Claim`), never refused. Crawlers proved only by
  address lists (DuckDuckBot) are not claimed yet.
- **Room for Web Bot Auth:** `crawler::Proof` names how a claim was
  proved; HTTP message signatures (`Signature-Agent`) become a second
  proof checked before DNS, without changing the cache or the flag.
- **Prior art (old, public):** default-deny and self/non-self
  discrimination (immune-system analogies in intrusion detection, 1990s);
  fail2ban-style log-driven short bans (2004); the search engines' own
  published reverse-DNS check for their crawlers (mid-2000s).

### Design: site and user databases, wrapped user keys (owner, 2026-12-02; build in v0.1.3)
Dated prior art; planning answer Q3: design now, build in v0.1.3
(identity and compliance). v0.0.9a keeps one database with the two logins
above (row-level security arrives with organisations).
- **Two databases, one server.** Per site: `<site>` (content, media,
  jobs, flags, credentials, audit) and `<site>_users` (accounts,
  sessions, passkeys, TOTP, OIDC identities, API tokens, order personal
  data). Separate logins: `<site>_owner`/`<site>_app` and
  `<site>_users_owner`/`<site>_users_app`, each with `CONNECT` on its own
  database only, made by the same `engine_db::roles::setup` (it already
  takes the database and both role names). The engine holds two pools; an
  injection through a content query reaches a login that can't open the
  user database. PostgreSQL has no cross-database joins, so content keeps
  a user's id and public display name; everything else is looked up.
  Migrations carry a target (`site` or `users`); `engine migrate` runs
  each set as that database's owner; `engine doctor` reports both logins.
- **Envelope encryption of private fields.** Each user has a random
  256-bit data key; private profile fields are sealed with it (AEAD, the
  user id and field name as associated data). The data key is stored only
  wrapped, once per unlock method, in `user_key_wraps (user, kind, params,
  wrapped)`:
  - **password:** a key from Argon2id of the password with its own salt
    and context (not the login hash, which must never unwrap anything);
  - **passkey:** the WebAuthn PRF extension's output for that credential
    (CTAP2 `hmac-secret`), through HKDF; a passkey without PRF adds no
    wrap;
  - **recovery code:** a random code shown once, through Argon2id;
  - **orders:** the fields the shop owner needs to fulfil an order
    (shipping name, address, phone) are sealed with an order key wrapped
    to the shop's public key (X25519), so checkout can seal them and only
    the shop owner, whose private key is wrapped by their own factors,
    opens them.
  The unwrapped key lives only for a session: wrapped again with a secret
  held in the session cookie alone, so a copy of the database without the
  cookies opens nothing. Changing a password or adding a passkey rewraps
  the data key; nothing is re-encrypted.
- **What stays plain:** the login e-mail and display name (mail is sent
  when the user is not signed in: password reset, notices); they are
  protected by the separate database and logins instead.
- **Consequences:** a password reset by e-mail, with no passkey or
  recovery code, cannot open the old private fields; the user is told and
  they start empty. Private fields can't be searched or sorted in SQL.
- **Prior art (old, public):** multiple key slots wrapping one master key
  (LUKS, 2004–2005); one session key wrapped for several recipients (PGP,
  1991; RFC 4880); AES key wrap (RFC 3394, 2002); Argon2 (RFC 9106). We
  avoid server-side escrow of the user's data key and any key recovery
  that bypasses the user's own factors.
- **Rejected:** one server key for every user's fields (the credentials
  design: right for the site's own secrets, but a server compromise would
  read every user); client-side-only encryption (server-rendered pages,
  mail and orders need the server to seal and, within a session, open).

### Organisations and teams (v0.9, 2026-12-04)
Roadmap (f), chunk 1: accounts in organisations, invitations by email,
roles per organisation, the owner hand-over, `generate app
--organisations`; subscriptions get only a hook.
- **A module of `engine-auth`, a feature of its own.** `orgs` behind
  `organisations` (like `oidc`): memberships are about accounts, the pages
  live in the account area and its compartment (sign-in), and a site
  without the feature compiles none of it. It needs `roles`, because
  without roles every account is an administrator and invitations make
  accounts. It is in no preset; `generate app --organisations` adds it
  with `mail`.
- **Roles: two of the engine's, the rest the site's.** `owner` (exactly
  one: the engine's rule, and a partial unique index so the database never
  holds two) and `admin` manage; `[auth.organisations] roles` (default
  `member`) are names the site's code checks with `Auth::org_role`. Only
  the owner makes admins, so an admin can't promote a friend over the
  owner's head. Organisation roles are separate from site roles and give
  no admin rights.
- **Invitations are reset-style links**: a random token, its SHA-256
  stored, single use, expiring (`invitation_days`), claimed by one `UPDATE
  ... WHERE email = <the account's>` so the claim and the address check are
  one atomic step. One open invitation per address and organisation
  (inviting again replaces it, so an old link dies). A per-organisation
  hourly limit on the auth event log. Following a link signed out with no
  account creates the account there, even with registration closed (the
  invitation is the permission), with `default_roles` and the address
  verified (the link proves it). `safe_next` now lets sign-in return to the
  invitation and organisation pages only, so a signed-out invitee comes
  back after signing in.
- **The hand-over is offered, then accepted.** The owner offers to a
  member (`handover_to`, 7 days); the member accepts on the
  organisation's page, and one transaction locks the row, demotes the old
  owner to admin and promotes the new one (in that order, for the unique
  index). An offer lapses when its member leaves; the owner withdraws, the
  member declines. Rejected: an instant transfer (a mis-click or a stolen
  session would give the organisation away without the receiver knowing).
- **Subscriptions: a hook only.** `orgs::Subscriber` (person or
  organisation) is what `payments` will key plans by, and
  `Auth::may_manage_subscription` the rule (a person their own, an
  organisation's only its owner). No tables until plans exist.
- **IDs stay `bigserial` for now**; D004's cross-cell UUIDv7 records are
  placed in v0.1.x and will cover organisations with the other records.
- **Row-level security is chunk 2** (planning answer R26b): the
  organisation is the key it filters by, and the request role is already
  `NOBYPASSRLS`.

### Row-level security by organisation (v0.9, 2026-12-04)
Roadmap (f), chunk 2; planning answer R26b (left blank by the owner, so
its recommendation): PostgreSQL filters organisation-owned rows by the
organisation, a second lock behind the engine's checks.
- **The key is per transaction, sent with `BEGIN`.**
  `Db::begin_scoped(Scope)` opens a transaction with `BEGIN; SET LOCAL
  hammerwright.org_id = '<id>'` (and `user_id`, `link_token` when given)
  as one simple-protocol message, so keying costs no round trip of its own.
  `SET LOCAL` ends with the transaction: a pooled connection never carries
  one request's organisation into the next (a test checks it). Values are
  written as digits and hex only. `Tx::set_org` re-keys a transaction
  that learnt its organisation (a new organisation's id, a claimed link).
- **Policies read the key through `engine_org_id()`** (and
  `engine_user_id()`, `engine_link_token()`): inlinable `STABLE` SQL
  functions over `current_setting(..., true)`, where unset and ended both
  read NULL, so no key or another organisation's key matches nothing
  (never other organisations' rows). Policies are not `FORCE`d: they bind
  the request role (`NOBYPASSRLS`, which `engine doctor` already checks),
  while the tables' owner (migrations, foreign-key cascades such as
  deleting an account) is not filtered. With one login (development) the
  policies exist but filter nothing.
- **Which tables:** the engine's `engine_org_members` and
  `engine_org_invitations` (`org_id = engine_org_id()` for reads and
  writes; an account also reads its own memberships, for its list of
  organisations; a link's holder reads and claims its own invitation,
  before it knows the organisation, and can't delete it), and any site
  table with an `org_id` that its migration passes to
  `engine_org_rows('<table>')` (owner-only: `EXECUTE` revoked from
  `PUBLIC`). `engine_organisations` itself is not filtered: it is the
  directory the checks read (names for an invitation page, an account's
  per-account limit), and holds no organisation's data.
- **Every organisation query of the engine goes through it** (one code
  path): `org_role`, members, invitations, hand-over and the rest open a
  keyed transaction; `Auth::in_organisation(org, &user)` gives a site's
  handlers a keyed transaction and the member's role, read in it. The
  organisation tests now run as a request role (`TestDb::request_role`), so
  any query missing its key fails them.
- **Cost, measured** (`engine-auth/tests/org_rows.rs`, the member-role read,
  300 times, debug build, the test PostgreSQL in Docker): alone 467 µs, in a
  plain transaction 1.03 ms, in a keyed one 1.06 ms. The key and policy
  add about 3 % to a transaction; a single read pays the transaction's
  `BEGIN` and `COMMIT` round trips. Pages that touch no organisation table
  are unchanged: the page query counts (`engine-cli/tests/testing.rs`) and
  the speed check (cms preset; file 7,602, render 1,231, search 2,298
  requests a second against floors of 4,400, 750 and 1,550, within the
  run-to-run spread of the recorded means 7,160, 1,220 and 2,530) pass
  unchanged.
- **Rejected:** a session `SET` reset when the connection returns to the
  pool (a missed reset leaks an organisation to the next request); letting
  a dropped read-only transaction roll back lazily instead of `COMMIT`
  (saves a round trip only if the queued `ROLLBACK` is always flushed
  before the connection's next use; not worth the risk); `FORCE ROW LEVEL
  SECURITY` (the owner must see everything to migrate and cascade); a
  schema per organisation (thousands of schemas, and migrations per
  schema); filtering `engine_organisations` by membership (a sub-query in
  every policy check, for rows that are no organisation's data).

### Passkeys and the first-administrator setup link (v0.9, 2026-12-04)

- **Context:** the owner chose passwordless sign-in (planning questions 14,
  16 and R16): passkeys and OIDC first, an email link as the fallback,
  passwords locked down; administrators need two passkeys; the first
  administrator gets a single-use setup link instead of typing a password.
  This is part 1 of 3 (passkeys, recovery codes, setup links, the
  two-passkey rule).
- **Decision:** WebAuthn on `ring`, in `engine_auth::webauthn` (about 500
  lines with a minimal CBOR reader and COSE ES256 / EdDSA / RS256), not
  `webauthn-rs`: webauthn-rs needs OpenSSL, which `deny.toml` bans (rustls
  and ring are the one crypto stack; the release binaries are static).
  Attestation is not verified (off by default by policy; any format is
  accepted and its statement ignored), user verification is required,
  origins compare exactly, a counter that goes backwards is refused and the
  counter update is compare-and-set. Challenges are single use (SHA-256
  stored, five minutes, consumed by `DELETE`); sign-in uses discoverable
  credentials and a random per-account user handle, never the account
  number or address. A credential id is unique across accounts.
  Recovery codes: ten 80-bit codes, SHA-256 stored (they are random, so a
  slow hash adds nothing), compared without case or dashes, counted by the
  sign-in limits. Setup links: one hour, single use, printed by `engine user
  create` (without `--password-stdin`) and `engine user setup-link`; they
  enrol a passkey, confirm the address, sign in and show recovery codes.
  `[auth] admin_passkeys` (default 2 then; 1 since D008, below; 0 turns it off): the admin gate sends
  an administrator with fewer to `/account/passkeys/`, and removing a
  passkey cannot go below it (nor below one for an account without a
  password). The user row carries its passkey count (one indexed
  sub-select), so the gate costs no extra query. The page script
  (`passkey.mjs`, ~60 lines) only fetches options, runs the browser dialog
  and fills a hidden field; every form stays a plain POST.
- **Consequences:** "super-admin" in the owner's text maps to today's
  administrator rights until the role set (R14) is decided. The e2e harness
  sets `admin_passkeys = 0` in its site copies, so one software passkey
  signs an administrator in. The browser checks (`scripts/check-a11y.sh`,
  its admin crawl, and `scripts/check-editor.sh`) keep the rule on (D014;
  the `no_admin_passkeys` opt-out is gone) and sign in as a real
  administrator does (never with a password): `scripts/a11y/passkey.mjs`
  gives Chromium a virtual authenticator (the DevTools WebAuthn domain),
  opens the account's setup link once, then opens `/admin/` and, while the
  gate sends it to `/account/passkeys/`, registers one more passkey on the
  same authenticator (Chromium holds one discoverable credential per account
  and site, so the earlier one is set aside for the ceremony). It saves the
  first credential (with its signature counter) for later runs, which sign
  in on `/account/login/`; the a11y crawl checks `/account/passkeys/`.
  Since D008 (below) it also finishes the backup step while the gate sends
  it to `/account/backup/`: recovery codes shown, the first typed back.
  Both checks run on the factory host for every job that touches sign-in,
  admin or editor pages (D015) and in both workflows: ci.yml's a11y job
  and host.yml's `browser-checks` job (added 2026-12-06, job 089; before
  it host.yml only installed Playwright for the caching check). First host
  run with the backup step (job 089, at 38d92b4): both green, the backup
  step logged for the administrator.
  The servers' public address is
  `http://localhost:PORT`, since a relying party cannot be an IP address.
  The `engine test` kit enrols software passkeys for administrators. A passkey sign-in is a full session (the
  device checked its owner), also for accounts with TOTP.
- **Rejected:** webauthn-rs (OpenSSL); verifying attestation by default
  (needs the FIDO metadata; an optional policy later); storing challenges
  in a signed cookie (a stolen cookie could be replayed within its life;
  the table makes each one single use).

### Emailed sign-in, holds and the client address (v0.9, 2026-12-04)

- **Context:** passwordless sign-in, part 2 of 3 (planning questions 14
  and R16: passkey → OIDC → email link plus 6-digit code), and the owner's
  cross-domain note (bank fraud checks): count attempts per target
  account as well as per network, record a reason on every hold, step up
  rather than refuse.
- **Decision:** `engine_auth::signin` (migration `auth/0005_signin`).
  - *Emailed sign-in:* `POST /account/email/` always answers the same
    (303 to the code page, a fresh browser cookie); only an active account
    gets mail. Link and code work ten minutes, once, and only in the
    browser that asked: the cookie's SHA-256 keys the row, the link must
    arrive with that cookie (elsewhere it says "type the code"; a mail
    scanner cannot use it up), and the code's hash is SHA-256(browser
    token, code), so six digits cannot be searched from the table alone.
    Five wrong codes void it; wrong codes count as failed sign-ins.
    Following it confirms the address. Two-factor accounts still owe
    their TOTP code. Administrators (whatever `admin_passkeys` says),
    other admin-area accounts with a passkey (D009, below) and accounts
    held for review get a "use your passkey" message instead.
  - *Throttles:* sign-in failures, emailed sign-ins (3 per account, 10
    per network per 15 minutes), resets and registrations (also through
    a provider) are counted per target address (`email:`, known or not)
    and per network.
  - *Holds:* going over a limit writes a hold row with a reason code
    (`account_failures`, `network_failures`, `account_requests`,
    `network_requests`, `review`) for 15 minutes; a new hold on an account
    mails its owner (`sign_in_hold`) once. Step up: an account held for
    failures refuses passwords and recovery codes, but signs in with a
    passkey, a provider or an emailed code. Request holds only drop
    requests (otherwise anyone could stop an owner's password by asking
    for codes). The third hold in a day is `review`: a day long, passkey
    or provider only.
  - *Client address:* the defense layer puts the address
    `Trust::client` resolved (with its rate-limit key, IPv6 masked to the
    trust rule's prefix) in the request as `ClientAddr`; `Client::ip`/
    `net` read it, and `X-Forwarded-For` is never read anywhere else.
    Sign-in, forms and the API limit by the network key; sessions store
    it too (an IPv6 session shows its /64).
  - *Page order:* passkey, providers, emailed code, then the password
    (until part 3 turns passwords off by default).
- **Consequences:** `[auth] behind_proxy` now trusts `X-Forwarded-For`
  only from this machine (127.0.0.0/8, ::1), as the control room's rule
  does; `[api] behind_proxy` no longer has an effect of its own. The
  reason codes and holds have no admin screen yet.
- **Rejected:** a signed cookie instead of the table (could be replayed
  within its life); an emailed link that signs in from any browser (a
  forwarded or scanned mail would be a session); refusing outright on a
  hold (locks owners out on an attacker's say); per-target counts only
  for known accounts (would reveal which exist).

### Passwords off by default, breached-password list (v0.9, 2026-12-04)

- **Context:** passwordless sign-in, part 3 of 3 (planning questions 14
  and R16): passwords are off; turning them on needs a super-admin, a
  written disclosure they acknowledge and an audit entry; privileged roles
  never use passwords. New passwords are checked against a breached list
  kept on the server.
- **Decision:**
  - *Policy:* one row in `engine_auth_policy` (migration
    `auth/0006_policy`), `passwords` false by default, with the disclosure
    version, who and when. `engine_auth::policy`: each process caches it
    for 10 seconds (one primary-key read at most per 10 s for sign-in
    pages; the CLI's change shows within that time). Turning on needs the
    acknowledgement; on and off both write an audit row (`source`
    `control`, object `auth_policy/passwords`) in the same transaction
    (`audit::write_operator`). Front ends: `/admin/security/`
    (administrators; the disclosure and a required checkbox) and `engine
    user passwords on --accept-risk` (host shell, prints the disclosure).
  - *Privileged:* `policy::privileged` is `Access::is_admin()` until R14
    adds super-admin and developer. Their password sign-in answers like a
    wrong password (and counts as a failure); setting or resetting a
    password is refused; reset mails are not sent.
  - *Off:* the login page has no password form or "forgot password" link,
    `/account/reset/` is a 404, registration takes no password (the
    account signs in by passkey, provider or emailed code), `login()`
    refuses before any check (nothing counted).
  - *Breached list:* `[auth] breached_passwords` names a file made by
    `engine user breached-import` from the Pwned Passwords downloader's
    sorted `SHA1:COUNT` output: a 16-byte header and sorted 8-byte SHA-1
    prefixes (8 bytes per password; false matches under one in a billion
    at a billion entries). Lookup is a binary search with `pread`, no
    memory map and nothing loaded; import streams and checks the order.
    Checked on create, register, set and reset. Nothing leaves the server.
  - *Tests:* the e2e harness signs administrators in with a software
    passkey (`Browser::sign_in`: a setup link from `engine user
    setup-link` the first time); tests whose editors use passwords turn
    them on with `passwords_on`.
- **Rejected:** a `site.toml` switch (no super-admin, disclosure or audit
  entry); the k-anonymity range API (sends a hash prefix out); a Bloom
  filter (smaller, but its false positives refuse good passwords and it
  must be loaded into memory); honeywords or decoy passwords (patented).

### One passkey plus a confirmed backup (D008); emailed code by role (D009) (v0.9, 2026-12-06)

- **Context:** owner answers to Q10 and Q11 (planning questions): two
  passkeys are hard to get for a phone-only administrator, and the
  emailed-code refusal covered editors and contributors who had no other
  way in.
- **Decision (D008):** `[auth] admin_passkeys` defaults to 1. An
  administrator also needs a *confirmed backup*: more passkeys than the
  rule asks for, or unused codes of a recovery code set they confirmed by
  typing one code back (checking does not use it). Migration
  `auth/0008_recovery_backup` adds `pending` and `confirmed_at` to
  `engine_recovery_codes`; the user row carries the count of confirmed
  unused codes (`User::backup_codes`, one more indexed sub-select), so the
  admin gate still costs no extra query. A new set waits (`pending`) beside
  the old one, which keeps signing in, until one of its codes is typed
  back; only then does it replace the old set (a first set, or one after
  every code is used, is live at once but still unconfirmed). A newer set
  replaces a waiting one. The step is `/account/backup/` (server-rendered,
  phone-first: add a second passkey or hardware key, or save recovery
  codes and type one back); setup links and the first passkey added on
  `/account/passkeys/` lead there, and the admin gate sends an
  administrator without a backup there (`Denied::BackupRequired`; JSON:
  `backup_required`), existing administrators included on their next
  visit. Accounts that are not administrators see it with "Not now".
  Removing a passkey keeps one more than the rule while the account has no
  confirmed codes. `admin_passkeys = 0` turns off both the rule and the
  step (setup links then go to `/account/passkeys/`).
- **Decision (D009):** `Auth::email_code_refused`: administrators never
  sign in by emailed code (whatever `admin_passkeys` says); other accounts
  that can open the admin (editors, contributors) may until they register
  their first passkey; accounts held for review stay refused. The check
  runs when the code is asked for and again when the code or link is used
  (a passkey added or an admin role given in between wins). Without the
  `roles` feature every account is an administrator, so no emailed code.
  After a sign-in by emailed code, an account without a passkey first
  sees `/account/passkey-prompt/` (add one, or "Not now" to
  where it was going); `safe_next` allows that one account path. The
  redirect checks in `web.rs` (`begin_session`) and `oidc/web.rs` only
  choose `/` over `/admin/` for accounts without admin access; they need
  no change for D009.
- **Consequences:** the engine-cli harness confirms a recovery code set
  after enrolling an administrator's software passkey; its site copies keep
  `admin_passkeys = 0`. `scripts/a11y/passkey.mjs` finishes the backup step
  in its redirect loop. The emailed sign-in e2e signs in an editor (the
  first CLI account is an administrator). New English strings
  (`backup-*`, `notice-backup-done`, `passkey-prompt-*`) and the reworded
  `passkeys-required` are untranslated. Per-role requirements are revisited
  with roles (R14, job 080).
- **Rejected:** deleting the old recovery codes when new ones are made
  (could leave an administrator with no backup); using up the typed-back
  code (the owner would hold nine of ten without knowing which); an
  `admin_passkeys` switch for the emailed-code rule (the owner made it
  unconditional for administrators); blocking editors after an emailed
  sign-in until they add a passkey (a prompt, not a block).

### Roles and confirmations (g2a; R13–R15, R17) (v0.9, 2026-12-06)

- **Context:** job 080. R14 (role set), R15 (single-admin confirmation),
  R17 (publish re-check) and R13 (one email per account) were unanswered;
  the recommendations were taken as reversible defaults, shaped by Q11 and
  Q13's answers and D008/D009/D012.
- **Role set:** migration `roles/0003_role_set` adds
  `engine_roles.privilege` (`super_admin`, `admin`, `developer`) and seeds
  `super_admin`, `developer`, `contributor` (create and edit, no publish)
  and `member` beside `admin` and `editor`. Privileged roles cannot be
  edited or deleted, and an account holds privileged roles or content
  roles, never both (Q11: separate accounts). `is_admin` stays and means
  "administers settings and accounts" (super-admin, admin).
  `Access::from_roles` takes a `Privilege`; a privileged role clears every
  content right (`can`, fields, taxonomy, media, object grants) — only
  `Access::full()` (no `roles` feature) still edits everything
  (`sees_all_content`). Super-admin: security policy, the control room,
  administrator roles. Admin: settings, accounts below administrator,
  developer roles, audit. Developer (`can_develop`): models, redirects,
  webhooks, jobs. The CLI's first account is now `super_admin`.
- **Per-role sign-in rules (D008/D009/D012 revisited):** the passkey rule
  and the emailed-code refusal cover every privileged role, developers
  included; the confirmed-backup step stays with administrators
  (`is_admin`); passwords never for privileged roles.
- **Upgrade:** accounts that held the old all-powerful `admin` get
  `engine_user_roles.choose = true` (on the role row, so the per-request
  roles query carries it free). The admin gate sends them to
  `/admin/role-choice/` (JSON: `role_choice_required`) to pick
  super-admin, admin, developer or editor after a fresh check; no second
  person, since their old role already had every right.
- **Confirmations (R15):** a change that adds or removes a privileged role
  is never applied directly from the admin: it becomes a row of
  `engine_role_requests` (one per account, 24 h). When another active
  account could approve (a super-admin for administrator roles, an
  administrator or super-admin for developer), it waits for that person
  (`/admin/role-requests/`); the requester and the account changed never
  approve. Otherwise the requester confirms with a second credential
  distinct from the one their session was re-checked with, at least one
  a passkey (another passkey, or a recovery code after a passkey, used
  up). A change never leaves the site without an active administrator,
  nor without a super-admin once it has one. Every applied change is
  audited (`user_roles`). The CLI (host shell) stays the break-glass path
  and sets roles directly.
- **Fresh credential checks (R17):** `engine_sessions.checked_at` /
  `checked_with` (sign-in sets the time; `/account/recheck/` with a
  passkey — the `confirm` challenge — or a recovery code sets both).
  Publishing (create or edit to published, review approval, the visual
  editor's JSON: `recheck_required`) needs a check within
  `engine_auth_policy.recheck_minutes` (default 240, 15–720, set on
  `/admin/security/`, audited). Role and security changes need one within
  5 minutes (`recheck::CHANGE_MINUTES`). Accounts without a passkey
  re-check by signing in again.
- **R13:** emails were already unique per account (`engine_users.email`
  UNIQUE, lower-case); no change.
- **Follow-up (medic after job 080):** `engine console --as` checks `\content
  import TYPE` against the type's create, edit and publish rights and
  `\content seed` against create and publish on every type (it was
  `is_admin()`, which no longer edits content). Tests and the browser
  checks do content work as `editor` accounts and back-end work as
  `admin` or the first account (`super_admin`); check-a11y.sh signs in
  both and splits the admin pages between them.
- **Rejected:** TOTP as a second credential (privileged roles never use TOTP, D012);
  letting privileged accounts keep content rights (R14: no content).

### Passwords + TOTP as one site policy with a step-up switch; passkey or provider first at sign-up (D012) (v0.9, 2026-12-06)

- **Context:** job g1c rework after g2a, from D012 (issue #24 and the
  owner's revision: the switch stays at the site's `/admin/security/`, not
  the control room; the host always wins). Refines "Passwords off by
  default" above.
- **Decision:**
  - *One switch:* the `engine_auth_policy.passwords` row now governs TOTP
    too. `Auth::may_use_totp` = `may_use_password` (policy on, account not
    privileged). Off: no TOTP enrolment on `/account/profile/` or
    `/admin/profile/` (forms hidden, POSTs refused; `enable_totp` refuses
    as the backstop) and no TOTP step at sign-in (`Auth::first_stage` is
    async and reads the policy). Stored secrets stay, unused; `totp-off`
    and `engine user totp-off` still work.
  - *Switch ceremony:* `/admin/security/` is for `is_admin()` (the site's
    administrators and super-admins); the publish re-check form stays
    super-admin only. Turning on is one POST (`policy::TurnOn`,
    `Auth::turn_passwords_on`): the disclosure acknowledged, the phrase
    typed (`confirmation_phrase()`: the passkey domain, the site's domain;
    trimmed, case-insensitive) and `credential`, a passkey assertion
    answering a new `confirm` challenge bound to the account
    (`check_credential`). The session's own re-check does not count (the
    5-minute `change_recheck` no longer guards this form: the assertion
    is fresher). Phrase and acknowledgement are checked first, so a typo
    does not spend the challenge. Off: no ceremony. Audit row in the same
    transaction as before; disclosure version `2026-12-06` (now mentions
    TOTP, developers and password reuse).
  - *Host forbid:* `[auth] passwords = "forbid"` in the host file
    (`engine_core::host::passwords_forbidden`, read in
    `AuthConfig::from_site` into `host_forbids_passwords`, never from
    `site.toml`). `passwords_on()` is then false without a query, the
    switch is shown read-only, and `set_passwords(true)` (admin and
    `engine user passwords on`) is refused.
  - *Sign-up:* `register.html` leads with name, email and "Create account
    with a passkey" (the form's default button), then the providers, then
    (policy on) the password with its own `method=password` button
    (`form=` attribute, one set of fields). `Auth::register` takes
    `Option<&str>`: `None` is a passkey sign-up. It reuses the setup-link
    flow (`webauthn` registration, `finish_setup` confirms the address):
    with `verify_email` the welcome mail carries the setup link (1 hour)
    instead of the verify link; without, the page redirects to it
    (`Auth::setup_path`).
  - *Nudge:* every password or emailed-code sign-in of an account without
    a passkey, and a password sign-up, goes through
    `/account/passkey-prompt/` first (skippable).
  - *Privileged:* unchanged and tested per role: super-admin, admin and
    developer get no password and no TOTP whatever the policy; the
    control room stays passkey-only. `require_totp_for_admins` is retired:
    `false` still loads, `true` is a config error; the admin gate's TOTP
    step and `Denied::TotpRequired` are gone.
  - *Known limit (documented in the admin guide):* a password reused on
    two sites can be caught on the second when the first leaks. The
    breached list and sign-in limits reduce it; sites with passwords off
    are immune.
- **Rejected:** a separate TOTP switch (D012: one policy); moving the
  switch to the control room (replaced by the owner's revision); checking
  the phrase against `[site] base_url` (the passkey domain is what the
  ceremony proves anyway, and they match on real sites); a passkey
  sign-up that registers the passkey before the address is confirmed
  (anyone could then squat an address).

### Separate admin origin and the black-hole door (g2b; Q12, security notes 6.11) (v0.9, 2026-12-06)

The admin can be served from its own origin (`[auth] admin_url`), the
default in the Ingotyard templates (documented in the deployment guide;
the templates themselves live outside this repository). Same-origin stays
possible: without `admin_url` nothing changes. Code: `engine_core::door`
(the check), `engine_auth::door` (records, the enrolment handler),
`engine door` (the host shell).

- **Every request is sorted by host before anything else**, in the
  outermost layer: the public origin gets everything but `/admin`, which
  answers with the published files alone (the site's ordinary 404); the
  admin origin with proof gets everything (sign-in and the visual editor's
  same-origin preview need the site there too); every other name, and the
  admin origin without proof, gets the black hole.
- **The black hole is one fixed answer**: `421 Misdirected Request`, no
  body, `content-length: 0`, `cache-control: no-store`. Chosen over the
  site's 404 because it is what a name the engine does not serve should
  get, and it carries nothing site-specific. The front door must forward
  the wildcard to the engine untouched for this to hold at the edge.
- **The proof is checked with no database work and the same work for
  every non-public request**: the door cookie is `<record id>.<MAC>` (16
  bytes each, HMAC-SHA256 truncated) under a key derived from the site key
  (`SiteKey::derive`, its own label); the live record ids are a set in
  memory. A missing or malformed cookie is replaced by a dummy so the MAC
  is always computed, on unknown names too. Rejected: a token looked up in
  the database (a refusal would cost a query and could be timed), and a
  stateless cookie with no record (could not be revoked per device).
- **Revocation** removes the id from memory at once in the process that
  revoked it; every process reloads the live set each minute. Rejected:
  `NOTIFY` for now (one more listener for a rare event).
- **Enrolment links carry their own MAC and expiry** (15 minutes), so the
  door can let them through without the database; the handler behind the
  door then uses the link once (`engine_door_links.used_at`), records the
  device and sets the cookie (`__Host-`, HttpOnly, Secure,
  SameSite=Strict, 400 days, host-only). Links come from the first
  administrator's setup link (it enrols, then goes on to the passkey setup
  page), and `engine door enrol` (break-glass, printed in the host shell
  only). An enrolled administrator enrolling another device from the
  admin, with confirmation and an audit entry, is not built yet (next
  chunk).
- **Failed proofs feed the reflex list**: a presented but wrong cookie or
  link on any non-public name strikes as probe class `door` (listable in
  `[defense] allow`). Absence is never a strike, so a ban never tells a
  scanner which name was the door.
- **Passkeys**: the relying party accepts the admin origin as well; its
  host must be the passkey domain or a name under it (checked at start).
- **`door = false`** keeps the separate origin without proof (for sites
  behind their own network door); one code path, the proof check is
  skipped for the admin name only.
- Client certificates and a device-key app are later (backlog). Rotating
  the admin's name is on the stay-out list (moving-target defence).

### Uploads: user-content origin, scans, quarantine and moderation (g3; Q29, Q36) (v0.9, 2026-12-06)

- **User-content origin (Q36).** `[media] user_content_url` names a host of
  its own for visitors' uploads (form attachments, the private files). The
  admin's download link for such a file answers `303` to
  `<user_content_url>/_engine/uc/<id>/<file>?e=..&s=..`: an HMAC-SHA256
  link for that file alone, live for five minutes, keyed from the site key
  under the label `hammerwright user content v1`. The outermost layer
  (outside even the admin door) sorts by host: on the user-content host
  only `/_engine/uc/` exists (anything else is an empty `404`), and
  `/_engine/uc/` is an empty `404` on every other host. The host holds no
  cookies and no session, so a file a browser misreads there can act as
  nobody. Without the setting, the fallback is the strict headers the
  admin already sent: `Content-Security-Policy: ... sandbox`,
  `Content-Disposition: attachment`, `nosniff`. Editors' public `/media/`
  files stay on the site origin for now (follow-up).
- **Type by content** was already the rule (`engine_media::sniff`: magic
  bytes, markup refused, re-encoding); unchanged and still the one path
  for the admin library, form fields and the CLI.
- **Malware scan hook.** `engine_media::Scanner` is a trait; the one
  implementation is a `clamd` client (`INSTREAM`, `tcp://` or `unix:`),
  configured by `[media] clamav`, off by default, 20 s timeout. It runs on
  the bytes as sent, after the type check and before decoding. A match
  refuses the upload (nothing written, for editors and visitors alike). A
  scanner that cannot decide refuses an editor's upload ("try again") and
  holds a visitor's in quarantine. Tests use a fake `Scanner` and a fake
  daemon on a local socket; no real ClamAV in CI.
- **Quarantine ("isolate until proven clean").** Every visitor upload is
  stored with `engine_media.quarantine` set (`unscanned` without a
  scanner, `scan_failed` when it could not decide) unless a scan passed
  it. A held file is never handed out, not even to the admin (`409`), and
  is never public (visitor files are private). A moderator releases it
  from `/admin/moderation/` (`cleared_by`, `cleared_at` kept).
- **Moderation queue.** `engine_form_submissions.status` is `published`,
  `held` or `rejected`. A form's `moderation` decides what waits:
  `first_posts` (default: a signed-in account with fewer than three
  published posts on any form), `all` (every post: comments, reviews,
  anything shown to other visitors) or `none`. Anonymous posts to the
  default forms are not held, so contact forms keep working. A held post
  is stored but has none of its effects (receipt, notifications, app
  hooks) until a moderator publishes it, which runs them then; rejecting
  runs none. Forms that do not store posts cannot hold them. The spool
  replay makes the same decision. Comments and reviews do not exist as
  features yet; they are forms with `moderation = "all"` until they do,
  and a later feature reuses the same status column and queue page.
- **security.txt (Q29).** The build writes `/.well-known/security.txt` for
  every site (served by the engine and by any plain server of the output)
  unless the site ships its own in `static/`. `[security] contact`,
  `policy`, `languages`; without a contact it names the engine's GitHub
  private-reporting address with a comment saying so, and `engine check`
  warns for https sites. `Expires` is midnight UTC of the build day plus
  180 days (whole days, so same-day builds are byte-identical), so
  every publish renews it. SECURITY.md points at GitHub private
  vulnerability reporting (no email address) and has a safe-harbour
  section.

### Security review of g1–g3 (2026-12-07, v0.9-secfix)

An independent attacker's-eye review of `v0.9-orgs..v0.9-uploads`
(docs/security-review-v0.9.md lists what was checked and why the rest
was judged sound). Four fixes, each with a test that failed first:

- **Emailed code tries:** `TRY_EMAIL_CODE` takes a try only while
  `attempts < CODE_TRIES`; a request with no try left voids the sign-in
  without comparing the code, so racing guesses cannot outrun the limit.
- **Bulk publish** goes through the same R17 publish re-check as one item.
- **Own credentials** (add or remove a passkey, a new recovery code set,
  on `/account/passkeys/` and `/account/backup/`) need a check within
  `recheck::CHANGE_MINUTES`, like role and security changes. The first
  passkey of an account without one is exempt: its sign-in is its only
  check, and blocking it would undo D009's gentle prompt. Consequence: a
  slow setup (over five minutes between sign-in and the backup step's
  codes) is sent to `/account/recheck/`, where the new passkey answers.
- **Role approvals** carry the roles the approver was shown (hidden
  `roles` fields); `approve_role_change` refuses when the waiting request
  no longer matches, since the requester may replace it at any time.

### Mail: inbound, DKIM, suppression (h1, chunk 1 of 2) (v0.9, 2026-12-07)
Spec "Inbound email" and "Mail deliverability".
- **One signed webhook shape for every provider.** `POST
  /_engine/mail/inbound/` (`{"envelope_from", "recipients", "raw":
  base64}`) and `POST /_engine/mail/events/` (`{"events": [{"type",
  "address", "permanent", "detail"}]}`), signed like payments'
  (`Hammerwright-Signature: t=..,v1=HMAC-SHA256("<t>.<body>")`, five
  minutes' tolerance, `engine_webhooks::signature`) with
  `ENGINE_MAIL_WEBHOOK_SECRET` (16+ characters; without it the routes are
  not mounted). A provider's own format is adapted in front of the engine;
  `engine_mail::testing::FakeProvider` signs the shape for tests. JSON
  carries the envelope under the signature (a header beside a raw body
  would be unsigned); base64 costs a third more bytes, accepted for that.
  The routes sit in the `mail` compartment, and `mail/` migrations are
  that compartment's (a pending one keeps it off, not the site).
- **Parsing:** `mail-parser` (Stalwart's, maintained, no default
  features). Size cap `[mail.inbound] max_bytes` (10 MiB default, 1 KiB to
  50 MiB): the body limit allows the base64 of it, the decoded message is
  checked again. A message without a `From` header is refused (422).
- **Routing:** `[[mail.inbound.routes]] address = "..." job = "..."`, an
  address or a pattern with one `*`, case-insensitive, first match wins.
  Per matched recipient one `engine_mail_inbound` row and its job (payload
  `{inbound_id, recipient, route}`) in one transaction; handlers read the
  row with `engine_mail::inbound::get`. **Mail no route matches is not
  stored** (a catch-all domain can't fill the database); the answer lists
  it as `unrouted`. A retry with the same recipient and `Message-ID` is
  stored once (partial unique index).
- **Attachments** get the uploads' content check (`engine_media::sniff`:
  type from the bytes). Every attachment's check is kept on the row;
  `InboundMessage::attachments()` hands handlers only accepted ones.
  ClamAV scanning of inbound attachments is not wired yet (chunk 2).
- **Suppression list** `engine_mail_suppressions` (address lower-cased,
  reason `bounce`/`complaint`/`manual`, hits). Permanent bounces and
  complaints suppress; soft bounces and other events are ignored; a
  complaint is never downgraded. Checked in the `mail.send` worker just
  before sending (not at queue time), so a report that arrives while a
  message waits still stops it; the job ends `done`, its payload scrubbed.
  One indexed lookup per message. `engine mail suppressed | suppress |
  unsuppress` until the phone-first admin page (chunk 2).
- **DKIM signing is not in chunk 1.** lettre's `dkim` feature brings
  the `rsa` crate, which has an advisory with no fixed release
  (RUSTSEC-2023-0071, Marvin timing side channel), and with it
  curve25519-dalek 4.1.3 (RUSTSEC-2026-0620); `cargo deny` fails on both,
  and ignoring them is the owner's call, not a job's. Chunk 2 signs with
  `ring` (already in the tree through rustls; constant-time RSA
  PKCS#1 v1.5 SHA-256) and the engine's own relaxed/relaxed
  canonicalisation of the messages it builds. `[mail] dkim_selector`
  exists now for `engine doctor`'s check.
- **`engine doctor`** checks SPF, DKIM (at `[mail] dkim_selector`) and
  DMARC for `from`'s domain and prints the exact
  TXT host and value to add. Lookups go through a `Resolver` trait (faked
  in tests); the real one is a ~100-line stub client (UDP with EDNS, TCP
  on truncation) to the first `/etc/resolv.conf` server, not a resolver
  crate: three questions don't justify the dependency tree.
- **Rows and roles:** both tables are per site with no organisation, so
  no row-level security (R26b keys by organisation); the request role's
  rights come from `engine migrate`'s default grants (R26a). Queries are
  `engine_mail::sql` statements in the catalogue test.
- **Not in chunk 1:** DKIM signing and its key command, the SMTP
  listener behind a switch, the admin page for the suppression list,
  ClamAV on inbound attachments.

### Notifications, new-device alerts, operator alerts (h2, chunk 2 of 2) (v0.9, 2026-12-08)

- **Context:** job 190 (h2). One notification layer over h1's mail; D008
  (alerts on credential changes), D012 (the password switch), spec line
  293 (break-glass is logged and alerted), D010 (the control room
  subscribes later). Run in the factory clone (D027).
- **Decision:**
  - *One layer:* `Auth::notify(user, Notice)` in `engine_auth::notify`.
    Categories `security` (cannot be turned off by email), `workflow`,
    `operator`; per-user preferences (`engine_notify_prefs`, no row = both
    channels on); an email limit per kind per hour (security 5, workflow
    30, operator 20) and once per hour per `key`. A held-back notice still
    shows in the in-admin channel (`engine_notices`, `/account/notices/`,
    which also holds the preferences form). The email channel is the
    `AccountNotifier`; `MailNotifier` now checks the suppression list
    before queueing (delivery still checks). Mail carries the account's
    `locale`. Stored notices drop every `*link` key (bearer secrets).
    The decision is the pure `notify::channels`, unit-tested.
  - *New device:* a random `hammerwright_device` cookie (`__Host-` when
    secure, 400 days, HttpOnly, Lax); the account stores its SHA-256 and
    a coarse name (`devices::device_name`). Every full sign-in (password,
    TOTP, emailed code, passkey, recovery code, provider, registration)
    calls `Auth::note_device`. Unknown browser on an account that knows
    one: `new_device` mail with time (UTC), the device, the network (IPv4
    /24, IPv6 /48 from `Trust::client`, never the full address), the
    method and a "not me" link. An account's first browser is learnt
    silently (existing accounts after upgrade too). No GeoIP: the network
    is the approximate place.
  - *Credential changes:* `add_passkey`, `remove_passkey` and
    `new_recovery_codes` send `passkey_added`, `passkey_removed`,
    `recovery_codes_new` with the same link. Registration's first passkey
    does not.
  - *Not me:* `engine_not_me` (hash only, 7 days, single use). The GET
    page only shows a button (mail scanners), `Referrer-Policy:
    no-referrer`; the POST ends every session, voids pending emailed
    sign-ins and other links, forgets the known devices, raises an
    `account_reported` operator alert and mails `not_me_done` (sign in
    with your passkey, check passkeys and codes). It creates no session
    and is no credential. No hold is placed (reversible default: a hold
    for review would lock out editors who sign in by emailed code).
  - *Operator alerts:* `engine_auth::alerts`, one stream in `engine_alerts`
    with a stable shape (`Alert`, `v` 1: id, at, kind, severity, subject,
    detail), `pg_notify('hammerwright_alerts', id)`, and
    `Auth::alerts_after(cursor)` for the control room. Each alert is sent
    to active administrators (category `operator`); the same key within
    an hour is recorded but not sent again. Sources: dead jobs (new
    `Handlers::on_dead` hook in engine-jobs, wired in `jobs::parts`),
    `set_passwords(true)` (D012), the door's break-glass enrolment link,
    "not me". `engine` commands now build their `Auth` with the mailer
    (`jobs::alerts_auth`), so CLI-raised alerts are queued as mail.
- **Consequences:** migration `auth/0011_notify`. New English strings
  (`mail-device-*`, `mail-alert-*`, `not-me-*`, `notices-*`, ...) are
  untranslated. Tests counting mail now filter by template.
- **Not yet:** certificate expiry has its kind
  (`certificate_expiring`) but no source; break-glass of the control room
  (`engine admin break-glass`) is in the room's audit, not this per-site
  stream; a lease-expired (reaped) dead job raises no alert.

### Payments: PayPal, donations, admin refunds (i1, chunk 1 of 2) (v0.9, 2026-12-09)

- **Context:** roadmap item 9, spec "Payments and donations". Fake
  providers and local mocks only; real sandbox keys are a later owner
  step. D005 (phone-first lists), D020 (publish-style re-check).
- **Decision:**
  - *PayPal* (`engine_payments::paypal`) behind the one `Provider`
    trait: Orders v2 checkout with the engine's prices and a
    `PayPal-Request-Id`; capture when `CHECKOUT.ORDER.APPROVED` arrives
    (idempotent; the `PAYMENT.CAPTURE.COMPLETED` that follows pays the
    order through the shared state machine); refund to the capture.
  - *Webhook trust the way PayPal does it:* PayPal has no shared secret,
    so a delivery is accepted only when PayPal's verification call
    (`/v1/notifications/verify-webhook-signature`) answers `SUCCESS`.
    Checked first, without calling out: all five transmission headers,
    the transmission time within the tolerance (replays of old
    deliveries), the certificate URL on `*.paypal.com` over https. The
    event id stays the replay guard. PayPal unreachable → **fail closed**:
    503, nothing stored, PayPal retries. Chosen over self-verifying the
    certificate chain, which would add an X.509 parser to the tree.
  - *Keys:* `ENGINE_PAYPAL_CLIENT_ID`, `_CLIENT_SECRET`, `_WEBHOOK_ID`
    from the environment only, sent only to `api-m.paypal.com` (or the
    sandbox host with `[payments] paypal_sandbox = true`); no redirects
    followed. Missing keys start the provider **degraded** (cart and
    order pages work, checkout says payments are unavailable, webhooks
    get 503) instead of keeping the payments compartment off. Stripe
    still refuses to start without its keys (unchanged).
  - *Trait:* `parse_webhook` is async (PayPal's check calls out);
    `capture` (default no-op) and `refund` are new. Stripe refunds by
    `POST /v1/refunds` with an idempotency key.
  - *Donations* are their own record (`engine_donations`, 0003) beside
    orders, through the same state machine (`decide`): amount chosen by
    the giver, optional employer and occupation, the order states
    including `pending` and `returned`. An event no order claims makes a
    donation when the provider marks it as one (Stripe `metadata[kind] =
    donation`, PayPal `custom_id = donation`, or a `don_` reference), in
    the event's state; `source_event` (unique per provider) and the
    event table's replay guard de-duplicate on the event id.
  - *Admin refunds* (`/admin/orders/<id>/refund/`,
    `/admin/donations/<id>/refund/`): administrators only, the publish
    re-check (D020), full refunds only, the same idempotency key on a
    repeat. Every attempt, refused or not, writes an audit entry
    (`source = payments`). The record moves when the provider's refund
    webhook arrives. Order and donation lists are cards (D005).
  - *Fake provider:* PayPal-shaped bodies (`Shape::Paypal`), donation
    events with no order, and a refund outbox delivered through the same
    webhook handling.
- **Not yet:** the public donation form route (the store side,
  `DonationStore::create_pending`, is built); capture on the buyer's
  return (only the approval webhook captures); partial refunds.

### Payments: subscriptions and the two-site acceptance (i2, chunk 2 of 2) (v0.9, 2026-12-09)

- **Context:** roadmap item 9, spec "Payments and donations" and
  "Organisations and teams"; fakes and local mocks only. D005 (phone
  first), DECISIONS "Row-level security by organisation", "Many sites on
  one host".
- **Decision:**
  - *One trait, two new calls:* `create_subscription` (a hosted checkout)
    and `manage_subscription(id, Pause | Resume | Cancel)`. Stripe:
    Checkout `mode=subscription` with recurring `price_data`;
    `pause_collection` to pause and resume; `DELETE` to cancel. PayPal:
    Subscriptions v1 against a plan made in PayPal (`paypal_plan`, PayPal
    has no ad-hoc prices); `suspend`, `activate`, `cancel`.
  - *Events, not a second path:* subscription events go through the
    order events' table, replay guard and job; two new kinds (`paused`,
    `resumed`) and the provider's subscription id on the event. A renewal
    is `paid` (amount checked, else flagged), a failed one `failed`
    (`past_due`), the end `cancelled`. Stripe's first invoice
    (`billing_reason = subscription_create`) only starts it, so it is not
    counted as a renewal.
  - *Holder:* a person or an organisation (`engine_subscriptions`,
    payments/0004). Owner **and admins** manage an organisation's
    (`Auth::may_manage_subscription`, was owner only; the spec says
    "owner or admins"); members never.
  - *Row-level security:* payments/0005 (only with `organisations`) puts
    the table under `engine_org_rows` plus a policy for a person's own
    rows (`engine_user_id()`). Every query opens a keyed transaction. The
    job that applies an event first reads the key through
    `engine_subscription_key(...)`, a `SECURITY DEFINER` function that
    returns the key only, never the row, then re-keys its transaction
    (`Tx::set_user`, new beside `set_org`). Rejected: running the job as
    the owner (it would bypass every policy).
  - *Fake shapes:* `[payments] fake_shape = "stripe" | "paypal"` makes the
    fake send that provider's bodies, so each mapping runs end to end; the
    two-site acceptance uses one of each.
  - *Late routers also take their bare prefix* (`/account/payments/`): a
    catch-all never matched the empty rest.
- **Not yet:** an admin list of subscriptions; plan changes (upgrade or
  downgrade); proration; the public donation form route (from i1).

### Cross-site containment: the gate for many sites in one process (j1; D012) (v0.9, 2026-12-09)

- **Context:** roadmap item 11, left open by the D001 rework (job 120):
  a session on site A gets nothing from site B. DECISIONS "Many sites on
  one host" (a Unix user, folder, database and process per site),
  "Two database logins", "Row-level security by organisation", "Separate
  admin origin and the black-hole door", "Uploads: user-content origin".
- **Decision:** three checks, one per layer, each pairing every refusal
  with the same credential working on its own site (a refusal from a
  broken setup proves nothing):
  - *Requests* (`engine-cli/tests/containment.rs`, in host.yml's
    test-postgres): two small-app sites, one `engine serve` each, own
    database, site key, admin origin with the door, user-content origin and
    fake webhook secret, the same accounts on both. B refuses A's session
    cookie, door cookie (on B's admin name and on A's), API token, setup
    link and its door link, emailed code and link (in a browser that asked
    B), passkey (a fresh assertion to B's challenge and a replay of one A
    took; both sites are `localhost`, so only the credential is foreign),
    user-content link (signed by A for an id and name B has), and a webhook
    signed with A's secret. Every credential is either a random token
    looked up in the site's own database or a MAC under a key derived from
    the site's own key, so nothing is shared to leak.
  - *Database* (`engine-db/tests/containment.rs`): A's request role can't
    open B's database, become another role (`SET ROLE`, `SET SESSION
    AUTHORIZATION`, `GRANT`, `ALTER ROLE ... BYPASSRLS`), reach across
    (`dblink`, `postgres_fdw`, server files, large objects, `COPY ... FROM
    PROGRAM`), read B's statements in `pg_stat_activity`, or slip out of
    row-level security in its own database (`row_security = off` fails
    the query; disabling, dropping or replacing the policy and `SECURITY
    DEFINER` functions are refused).
  - *Unix users* (`scripts/check-containment.sh`, root, host.yml's
    `containment` job): two system users with the deployment guide's
    layout under a scratch root; A's user can't read B's environment files
    (site key, both logins), folder, settings, media, `.engine` state,
    control socket (status or levers), `/proc/<pid>/environ`, open files or
    signal B's process, and A's logins can't open B's database. Plain
    permissions only: the systemd units' walls (TemporaryFileSystem,
    InaccessiblePaths, ProtectProc) come on top and are checked by
    `deploy_units.rs`. It never skips (D015): missing tools or a
    `noexec` scratch folder fail it.
  - *Fix found on the way:* `engine control` treated a socket it may not
    open as "no server running" and printed the offline state with exit 0;
    a permission error now fails with "permission denied".
- **The gate (D012):** these three checks are the gate any later
  many-sites-per-process tier must pass unchanged before it ships: the same
  credentials refused, the same files, socket, process and database out of
  reach, with sites sharing a process. Rows filtered by a per-transaction
  key are not enough for that: inside one database, a request role that
  can run `SET` can set any key (the organisation key is a second lock
  behind the engine's checks, not a tenant wall), so such a tier needs a
  database (or at least a login without access to the others' tables) per
  site, and per-site keys never held by a shared process's other tenants.
- **Rejected:** checking file access with `test -r` instead of trying
  (permission bits are not the whole story: ACLs, capabilities);
  installing real systemd units in CI (no units on hosts, and the unit
  test already reads them); one test with the database and file halves in
  Rust (file checks need two real users, so root).

### Licence and version: AGPL-3.0-or-later with an extension exception (owner, 2026-12-07)
Owner answers Q6, Q8, Q10 and Q11, and R7 to R9 as recommended
(spec/Planning-Questions_2026-11-30.md). Supersedes the `deny.toml` licence
rule for our own crates and "No DCO, no CLA" (both v0.6, "Project files").
- **Licence:** the engine (every crate under `crates/`, Cargo.toml
  `[workspace.package] license`) is `AGPL-3.0-or-later` (`LICENSE`, the FSF
  text). The sole author relicenses; nothing else had to agree.
  **Rejected:** AGPL-3.0-only (a later version could only be adopted with
  every contributor's consent); waiting for a lawyer before switching (the
  exception can only be widened later, never narrowed).
- **Extension exception** (`LICENSE-EXCEPTION.md`, an AGPL section 7
  additional permission, marked "draft, pending legal review"): a work that
  uses the engine only through (a) the documented `App` registration API
  (a `hammerwright` facade crate later), (b) the WebAssembly plugin
  interface, (c) themes, templates, components, content and configuration,
  or (d) HTTP, the API or MCP may be under any terms, also when statically
  linked with the engine. Copying or changing engine source, or reaching
  into undocumented items, stays AGPL. Built output is not covered by the
  AGPL. The file has no SPDX identifier (none exists for it), so the
  manifest names it in an `exception` field instead of `WITH`.
- **Permissive parts (R8):** `editor/` (npm package), `themes/`, `examples/`
  and Ingotyard keep MIT OR Apache-2.0, strictly more permissive than
  Apache-only and the Rust norm. `examples/custom-app` declares MIT OR
  Apache-2.0 in its own manifest: it uses the engine only through the App
  registration API, which the exception covers, and it exists to be copied.
  `LICENSE-MIT` and `LICENSE-APACHE` stay for these parts.
- **`deny.toml`:** one `[[licenses.exceptions]]` entry per engine crate
  allowing `AGPL-3.0-or-later`, so an AGPL third-party crate can never pass
  by name; the third-party allow list is unchanged (permissive plus MPL-2.0),
  which keeps the exception's promise that an App crate picks up no other
  copyleft. `publish = false` crates stay ignored (`[licenses.private]`).
  **Rejected:** allowing AGPL globally (would admit third-party AGPL).
- **DCO, no CLA:** every commit of a pull request from a fork needs a
  `Signed-off-by` for its author's email (`scripts/check-dco.sh`, the `dco`
  job in ci.yml). Branches of this repository (the owner's and the
  factory's) are not checked (owner, Q35): keep the `if:` on the `dco` job
  until the owner says otherwise. The factory never adds a `Signed-off-by`
  line in the owner's name or anyone's; for factory work the owner's review
  and merge is the certification. No CLA, so the project cannot relicense
  contributions away from AGPL.
- **Version (R9):** the workspace is `0.0.9-alpha` (was 0.7.0; Cargo needs
  semver). Release tags use the short form `v0.0.9a` (`-alpha` -> `a`,
  `-beta.N` -> `bN`, `-rc.N` -> `rcN`); `scripts/release.sh` maps the
  version to the tag and refuses any other tag. Archive names keep the
  semver form. The editor's package version follows. Release archives now
  carry `LICENSE` and `LICENSE-EXCEPTION.md` beside the permissive texts.
- **Manifest:** `hammerwright.manifest.toml` lists engine, edge (stage
  `planned`), Ingotyard, editor and themes with version, licence and stage,
  plus the release version, tag and stage. `scripts/check-manifest.py`
  (stdlib only; the `manifest` job in ci.yml) fails when it disagrees with
  Cargo.toml, a crate's manifest or `editor/package.json`. Ingotyard's entry
  cannot be checked from here: it is 0.0.9-alpha like the workspace (owner,
  Q36), the two versions move together, and Ingotyard's own repository gets
  the same check against its Cargo.toml.
- **Lock file:** `serde_json` 1.0.154 -> 1.0.157 (RUSTSEC-2026-0649/0650)
  and `pin-project-lite` 0.2.18 -> 0.2.19 (yanked), new advisories that had
  turned `cargo deny check` red independently of this change.

### v0.0.9a acceptance (roadmap item 11, 2026-12-09)
- **Context:** the v0.9 stack goes to main as one pull request; the
  acceptance walks its features end to end with nothing skipped (D015).
- **Decision:** `scripts/check-acceptance-v009a.sh` (host.yml job
  `acceptance-v009a`) runs one new end-to-end test and the suites that
  already walk the other features, each test binary on its own, and fails
  when one runs no test or prints a skip. The new engine-cli test
  `acceptance_v009a` drives the stock `engine` binary over HTTP on one site
  with an admin origin behind the door and a user-content origin, with the
  default passkey rule (one passkey plus a confirmed backup, D008): the
  first administrator's setup link, passkey and backup step; the admin
  refused on the public origin (404) and without the door (421); a
  privileged role change (editor to admin) that waits until a second
  super-admin approves it (R15); the new-browser notice (h2); a visitor's
  upload held in quarantine, released by a moderator, then handed out only
  through a signed link on the user-content origin. Inbound mail to a job
  handler (engine-mail `inbound`), payments against the fake provider
  (engine-cli `payments`, `two_sites`) and organisations with row-level
  security (engine-auth `orgs`, `org_rows`, engine-db `containment`,
  `roles`, engine-cli `organisations`) run beside it.
- **Rejected:** one test that also takes payments and inbound mail on the
  same site: the stock binary has no inbound handler to route to (an App
  crate registers one), and the shop example already walks checkout and
  subscriptions on two sites; duplicating them would add minutes, not
  coverage. A `cargo test` filter run once: a filter that matches nothing
  passes silently, so each binary is run and counted.
- **Where it runs:** the script needs the docker test containers
  (PostgreSQL and Mailpit), so its job is in host.yml beside the other
  heavy checks. ci.yml's `test-postgres` runs the same tests in the whole
  suite on a PostgreSQL service without Mailpit, so the walk and the
  containment test skip there; host.yml's `test-postgres` and
  `acceptance-v009a` run them in full.

### Developer builds only; one role per account (D039) (v0.9, 2026-12-09)

- **Context:** rework of g2a before the v0.0.9a review gate, from owner
  decision D039 (issue #65) and the owner's answer to its open point:
  every pair of roles, content roles included. Narrows "Roles and
  confirmations (g2a)" above.
- **Developer scope:** `Access::can_develop` (developer, admin,
  super-admin) now covers only build work that can be handed to a third
  party: components, themes, styles, content models (`/admin/models/`),
  form definitions (`Access::can_edit_forms`) and embeds. The new
  `Access::can_operate` (admin, super-admin, every account without
  `roles`) guards the job queue and its retry/delete actions, the webhook
  log and redirects. Submissions, their CSV export, private form files and
  moderation stay on `can_manage_forms` (admin or the `forms` grant), which
  a developer never has. `formsadmin::guard` takes a `Need` (definitions
  or submissions); a developer saving a form lands on the form list, not
  its submissions. Site settings, accounts and roles, `/admin/security/`
  and audit were already `is_admin`. Each route checks on the server; the
  nav only mirrors it. Components, themes, styles and embeds have no admin
  page yet (they are site files), so nothing gates them here.
- **Notify list (v0.9 review gate, 2026-12-09):** a form's `[notify] to`
  list emails every submission's values, so it is submissions access, not
  a definition detail. A developer may create and edit forms but a save
  that sets or changes the list is refused (`formsadmin::notify_refusal`;
  a new form has none, an edit must keep the stored one). Rejected:
  hiding the list and silently keeping it (the refusal says why).
- **One role per account:** `roles::check_role_set` refuses any set of
  more than one role, whatever the pair, with "each role needs its own
  account with its own email address and passkeys"
  (`roles::ONE_ROLE`). Every role write goes through it (create, edit,
  role requests, approvals, the upgrade choice). Rights a role includes
  through the hierarchy are not a second role. The account form's roles
  are radio buttons with "No role". `[auth] default_roles` (the role of
  accounts made by registration or org invitation) holds at most one role
  and never a privileged one. Organisation memberships (`orgs`, owner /
  admin / member of an organisation) are not site roles and are untouched.
- **Upgrade:** migration `roles/0004_one_role` sets the R14
  `engine_user_roles.choose` flag on every account holding more than one
  role. `access_for` gives such an account only its lowest role's rights
  (super-admin > admin > developer > editor > contributor > roles made in
  the admin > member) and `Access::role_choices` lists the roles it held;
  the R14 page `/admin/role-choice/` offers those (the old single `admin`
  still gets the R14 choices). Choosing needs a fresh check, no second
  person (the account already held the role), is audited (`user_roles`,
  "chosen on upgrade") and raises a `role_chosen` alert to the site's
  administrators (R14 choices too).
- **Rejected:** refusing only privileged pairs (the owner chose every
  pair); keeping the highest role until the choice (a handed-over
  developer account would keep admin rights); a separate "developer forms"
  page (one forms screen, two guards).
- **Not here:** the Site maintenance page (v0.1.1).

## v0.1.0 prep (roadmap item 13, 2026-12-06 to 2026-12-12)

The work that prepares the v0.1.0 proving ground, on the `v0.1-prep`
branch. Its entries, in order: federation-ready records (D004, D036, D040);
the phone-first control room (D005); small query futures; the sites'
slice, host reserve and storage floor (D033, D011); one site's memory
ceiling (D042, **interim**: decided by the supervisor for the owner, who
may confirm, change or revert it; its known gap is that several runaway
sites together can still fill the slice and the kernel then chooses among
all of them, which v0.1.1's supervisor covers); the phone release gates
(D005, D034); uniform refusals; the per-layer speed budget; the host-shell
code (D019); resumable uploads and the phone's side of them; DKIM signing
(D028, D029); the static musl release binaries and their allocator (D041);
shaped social cards and the sw/hi/bn catalogues (D034); Ingotyard and its
Proxmox VE test host; and the acceptance that checks them together.

### Mail: DKIM signing (v0.1.0 prep, 2026-12-10)
D028 and D029; replaces "DKIM signing is not in chunk 1" above.
- **Signer** (`engine_mail::dkim`): `rsa-sha256`, PKCS#1 v1.5 on `ring`
  (constant time, already in the tree). Not lettre's `dkim` feature: it
  needs the `rsa` crate (RUSTSEC-2023-0071). No advisory is ignored.
- **What is signed:** the finished bytes. `Mailer::wire` formats the
  message once, signs it and hands exactly those bytes to the relay
  (`send_raw`) or to `engine dev`'s capture; nothing formats it again.
- **Canonicalisation:** relaxed/relaxed only (RFC 6376, 3.4.2 and 3.4.4),
  because relays refold headers and trim line ends. Simple is not written:
  nothing needs it. Checked against the RFC 6376 examples, the RFC 8463
  signed message, and a second implementation in `engine_mail::testing`
  that verifies what Mailpit received.
- **Signed fields:** From, To, Cc, Subject, Date, Message-ID, Reply-To,
  MIME-Version, Content-Type, Content-Transfer-Encoding, List-Unsubscribe
  and List-Unsubscribe-Post: what a reader sees or a mail program acts on,
  every instance present. From is listed once more than it occurs, so an
  added second From breaks the signature. Trace fields are left out
  (relays add them). No `l=` (it would let text be appended) and no `x=`.
- **Key:** imported, never made here (D029). One credential per selector,
  `mail.dkim.<selector>`, in the site's encrypted credentials
  (`engine_credentials`, sealed with the site key), like every other
  secret the owner gives a site; a separate file or systemd credential
  would have been a second scheme. Per selector, so the next key waits
  beside the one in use. RSA 2048 to 4096 bits, PKCS#8 or PKCS#1; a test
  signature at load finds damaged keys. `Debug` and errors never show key
  material. Overwriting a selector's key with another needs `--replace`.
- **Selector but no key:** a warning at start-up and in `engine doctor`,
  and the mail goes out unsigned. Refusing to start was rejected: the
  selector already had a meaning without a key (the relay signs, the
  doctor checks its record), and a mail setting must not take a site down
  or stop its password resets.
- **Key present but unusable:** the site runs, `mail.send` jobs fail with
  the reason and are retried, so nothing the owner meant to sign goes out
  unsigned. A mailer with a selector that was never told its key
  (`Mailer::set_signing`) also sends nothing: forgotten wiring can't pass
  unnoticed.

### Federation-ready records, part 1: cell, record ids, clock (v0.1, 2026-12-06)

D004 makes a site's data syncable later without changing its tables
again. This part adds the identity and the clock; delete markers in
every read path, the purge command and the signed sync format come next.

- **The cell.** `records/0001_cell` generates the site's identity once
  (`engine_cell`, a UUIDv7) with the site's owning organisation (`owner`,
  NULL while the site belongs to none). A restored backup is the same
  cell; a copy turned into a new site will need a new identity (not built).
- **Records columns** on every site-data table: terms, redirects, media,
  form entries and each content type's table (settings have no table yet;
  they live in the site's files). `record_id` uuid (UUIDv7, unique, the
  identity for sync and the API), `origin_cell`, `hlc`, `deleted`,
  `owner` (bigint, the organisation key `engine_org_id()` uses) and
  `published`. `bigserial id` stays the local join key; no foreign key
  moves. Content's `published` is a generated column (`status =
  'published'`) and media's (`NOT private`), so there is one source of
  truth and no handler changes; terms and redirects default to true, form
  entries to false. Cell-local tables (sessions, jobs, rate limits,
  webhook deliveries, audit) are left alone.
- **One code path for the stamp.** A `BEFORE INSERT OR UPDATE` trigger
  (`engine_record_stamp`) fills the columns on every write, whatever wrote
  it: new rows get an id, this cell, the owner and a timestamp unless the
  writer gave them (a sync apply will); an update keeps the id and origin
  and moves the clock past the row's last value. Rejected: setting them in
  each store's SQL (several paths to keep in step) and column defaults
  (cannot keep an update's clock above the old row's).
- **The hybrid logical clock** is one bigint, Unix ms << 16 | counter,
  sorting in time order (`engine_db::records::Hlc`). It is a PostgreSQL
  sequence: persisted and never going back across restarts or crashes,
  even if the wall clock steps back. Most calls are one `nextval`; when
  the wall clock passes the counter, the jump takes a session advisory
  lock for one `setval` and releases it at once, never held to the end of
  the transaction, so writers do not queue. `engine_hlc_observe(remote)`
  is the receive rule for sync. Two rows can, very rarely, share a value
  (only after 65536 writes in one millisecond); order ties by
  `(hlc, origin_cell, record_id)`. Rejected: a clock row updated per write
  (its row lock serialises every writing transaction until commit) and an
  in-process clock (two processes of one site during a handover would
  disagree).
- **UUIDv7 in SQL** (`engine_uuidv7()`), since the target PostgreSQL 17
  has no `uuidv7()`; one code path on 18 too. Backfilled ids carry the
  row's `created_at`, backfilled clocks its `updated_at`.
- **Backfill** is `engine_records_adopt(table, …)`, run by the owner login
  in each feature's migration (`content/0004_records`,
  `media/0004_records`, `forms/0004_records`), with down steps
  (`engine_records_drop`), so `engine migrate rollback` undoes it. User
  triggers are off during the backfill update, so it writes no change-log
  rows and re-renders nothing. Content tables made by a site's older
  generated migrations (after the engine's) are adopted by
  `engine_records_ensure()`, which `migrate::apply` calls after every run
  (a catalog read when nothing is missing); `engine types sync` now
  writes the adopt call into new migrations.
- **Branch.** This work is stacked on the v0.9 stack (`v0.9-auth`), not on
  `main`, because the redirects table and organisations exist only there.

### The sync record format (v0.1, 2026-12-06)

`engine_db::sync_format` defines what a records row looks like between
cells (D004); no network sync yet.

- **Record:** table, `record_id`, `origin_cell`, `hlc`, `deleted`,
  `owner`, `published`, the row's fields as JSON (`payload`) and
  `payload_hash` (hex SHA-256 of the payload's canonical JSON: keys
  sorted, no spaces, so the hash does not depend on `serde_json`'s map
  order). A delete marker has no payload and no hash; sealing or opening
  one with content fails, so a marker never carries what was deleted.
- **Envelope:** `format` (1), the sending `cell`, the record and an
  Ed25519 signature (ring, already in the tree) over the envelope's
  canonical JSON without the signature. Opening refuses an unknown
  format, a payload that doesn't match its hash and a signature that
  doesn't match the cell's public key. Signing goes through a
  `CellSigner` trait: where a cell keeps its key (D010's capsule store or
  the site's key store) is not decided here, and the tests use a
  throwaway in-memory key.
- **Order:** last writer wins by `(hlc, origin_cell, record_id)`.
- JSON, not a binary format: readable, the same in the API, and fast
  enough for records of a few kilobytes. A later format version can
  change that; `format` is checked first.

### Organisations are records too (D036) (v0.1, 2026-12-09)

- **Decision:** `organisations/0003_records` makes `engine_organisations`
  and `engine_org_members` records tables with `engine_records_adopt`
  (record id, origin cell, clock, delete marker, site owner, published),
  so they travel in the versioned sync format like terms, media and
  content. Both default to unpublished. Memberships have no change time:
  their id and clock come from `joined_at`. `owner` is the site's owning
  organisation, as on every records table, not the row's `org_id`.
- **Not records:** invitations stay cell-local, like the other one-time
  links (emailed sign-in, verification): a pending token hash should not
  travel, and an invitation lives for days. Accounts wait for the v0.1.3
  site/user database split; sessions, jobs and the audit log stay in
  their cell (owner's answer on issue #8).
- **Row-level security** is unchanged: the policies key on `org_id`, the
  stamp trigger only reads `engine_cell`, and the request role's writes
  are stamped under its policies (`engine-auth` test `org_records`).
- **Order:** the `organisations` feature lists the shared
  `records/0001_cell` before its own migration, after every v0.9 auth
  migration, so a fresh database and an upgraded v0.0.9a one both run it
  last.

### The control room is phone first: one component kit, container queries (D005, 2026-12-06)

The existing admin is reworked phone first without new screens, URLs or wording changes (the one addition is bulk actions on the jobs screen).
- **One kit:** `crates/engine-auth/assets/kit.css` (served as `kit-<fnv32>.css`, loaded by `engine/base.html` after TagBrush on every engine page) and the macros in `engine/kit/macros.html` (pager, row checkbox, bulk bar). It lives in engine-auth, next to the shared layout, so sign-in, the admin and the later Pi and server recovery pages share it. No second stylesheet or device-specific template.
- **Container queries, never device detection:** the narrow layout is the base and wider layouts come from `@container kit-main (min-width: …)` on `<main>`. A browser without container queries gets one plain column that works. Tables are cards by default: each row is a card, each `<td>` is labelled from `data-label` (its column heading), and the visually hidden `<thead>` stays for screen readers. They are tables again from 42rem of `<main>`.
- **Tap targets:** at least 2.75rem (44 CSS px) for buttons, fields, nav links and row headings, and a checkbox with its label makes one 44 px row. Inline links in sentences are exempt (WCAG 2.5.8). The editor's preview no longer depends on hover: blocks always show a faint outline, a tap selects, and the toolbar buttons are 44 px with text beside each icon.
- **Keyboard:** `interactive-widget=resizes-content` in the viewport, plus `scroll-margin`/`scroll-padding` so the focused field stays above the on-screen keyboard and clear of the sticky bulk bar. Where a list is known, a `<datalist>` offers picks (token expiry days, a form's field names).
- **Bulk actions (jobs):** a server-rendered select mode (`?select=1`, no JavaScript needed) puts a checkbox on each job and a sticky bar that applies retry or delete to the ticked jobs at once (`Jobs::retry_many`/`delete_many` on their ids, the same statements as the single-job retry and delete), or with `retry-all`/`delete-all` to everything the status filter shows, after a confirmation page (below).
- **Checked by** `scripts/check-phone.sh` (`scripts/a11y/phone-check.mjs`): every admin page at 360 and 390 px, LTR and RTL, with screenshots, failing on a tap target under 44 px or sideways scrolling (now a release gate with size and slow-3G limits and real Arabic pages: "Phone-first release gates", below). The kit uses logical properties only, so translation needs no new CSS.

### Everything-matching job actions confirm first (Q20, 2026-12-07)

"Retry every dead one" and "Delete all but running" can reach many jobs, queued emails included when the filter is All, so they take two POSTs; ticked-job actions stay one step.
- **First POST changes nothing:** `/admin/jobs/bulk/` with `retry-all`/`delete-all` renders `admin/jobs-confirm.html`: the filter, the count, and the kinds affected with their counts (`Jobs::matching`, one `GROUP BY GROUPING SETS ((kind), ())` statement). No JavaScript; kit buttons with an icon beside the text; Cancel goes back to select mode.
- **Second POST acts on exactly what was shown:** the page carries `confirm`, a stamp (md5 of the matching ids in order; not a secret), with `_csrf`, `status` and `action`. `Jobs::apply_matching` is one statement: it locks the matching rows (`FOR UPDATE`), compares their stamp, and retries or deletes those rows only if it matches. A job that joined, left or changed status since (a worker claiming it, a new email queued) makes the stamp differ: nothing changes and the page is shown again (409) with the new count. Jobs queued after the lock are never swept in.
- **One code path:** `Pick` is gone. `retry_many`/`delete_many` take ids; "everything matching" exists only as `matching` + `apply_matching`.
- **Checks:** `scripts/check-phone.sh` and `check-a11y.sh` (cms-site) visit the confirmation page with a paths line `PATH >> SELECTOR` (open PATH, click the submit button, check the page it leads to); the click is a DOM click, because headless Chromium may run no animation frames and Playwright's stable-element wait would never end.
- **Strings:** English in the template. This branch has no message catalogue yet; v0.9-i18n moves them with the rest of the admin.

### Small query futures: the checkout boxes `acquire` (v0.1, 2026-12-09)

`engine-auth --test orgs` (`members_invitations_and_handover`) overflowed the 2 MB test-thread stack after `migrate::apply_with` gained two queries (`engine_records_ensure`). The cause was the size of every query's future, not the stack.
- **Measured (debug):** `pg_checkout` was 10 KB, because `fail_fast` held the pool's 2.4 KB `acquire` future in several slots (argument, `pin!`, `select!`) and two 2.1 KB `check_recent` probes. Every `Query` future embeds a checkout, so each was 11 KB, and every caller's future held that again. Unoptimised builds keep a stack slot per awaited future, so a test of about 130 awaits needed a 1.5 MB poll frame.
- **Now:** `pg_checkout` and `Tx::begin` pass `Box::pin(acquire)`, and the probes run as `Box::pin(check_recent(..))`, but only on the slow or failed path. A checkout's future is 680 bytes and a query's about 3 KB; the test runs in 768 KB.
- **Cost:** one small allocation (about 2.4 KB) per checkout, which is nothing next to the round trip it waits for. In return, every in-flight request holds less memory. The stack size is not raised anywhere (no `RUST_MIN_STACK`, no bigger-stack threads).
- **Guarded by** `engine-db` unit test `a_checkout_future_stays_small` (≤ 1 KB).

### The sites' slice and the host reserve (D033, D011) (v0.1, 2026-12-09)

One site, or all of them, must not be able to starve the OS and the control room. D011 asked for a parent slice with hard limits; the owner brought it forward from v0.1.1. The PSI supervisor stays there.
- **One slice:** `hammerwright-site@`, `-migrate@`, `-wake@` and `-pg@` name `Slice=hammerwright-sites.slice`. systemd nests by dashes, so its cgroup is `hammerwright.slice/hammerwright-sites.slice`. The host's own services stay in `system.slice`. `deploy_units.rs` reads every service in `deploy/systemd`: a template is a site's and must name the slice, anything else must not.
- **Limits are the machine minus a reserve** (`engine_core::host`, pure functions): memory 1/8 (512 MiB to 8 GiB), CPU 1/10 (0.25 to 2 CPUs), tasks 1/8 (4096 to 32768), never over half the machine by default. The total for tasks is the lower of `pid_max` and `threads-max`, because a small machine reaches the second first. The figures are the whole machine's, not those of the process that asks.
- **`[reserve]` in `host.toml` wins per key.** `engine host slice` refuses less than 256 MiB, 0.1 CPU or 512 tasks, and a reserve that leaves the sites under 128 MiB, 0.25 CPU or 256 tasks. The sizes are checked only there, so a wrong one never stops a site's engine.
- **A drop-in, not a generated unit:** `engine host slice --write` writes `50-reserve.conf`; the shipped slice carries `MemoryMax=80%` and `TasksMax=80%`, so it is never unlimited before that. `CPUQuota=` can't be given as a share of the machine, so the CPU limit needs the drop-in.
- **No swap for the sites:** `MemorySwapMax=0` in the shipped slice and in the drop-in (for hosts with an older unit), with no setting for it. With `MemoryMax=` alone, the kernel can move the sites' memory to the host's swap at the limit, so a hard limit would only move the load to the host's swap and disk, which the reserve is there to protect. The cost: sites at the limit are killed rather than slowed down. The first full run of `scripts/check-slice.sh` on a host found it: the slice reached `memory.max` and nothing was killed. The earlier container trials had a swap limit of their own and missed it.
- **`engine doctor` reads cgroupfs** (no `systemctl`, no root): the limits in force against the plan (1% slack, because `MemTotal` moves with the kernel), running site units outside the slice, and installed unit files that don't name it.
- **CPU quotas round up:** `resources::get().cpus` took `available_parallelism`, which rounds a quota down. With the slice, every host has a fractional quota: a 4-CPU Pi (3.6) would have run 3 workers and a 2-CPU host (1.75) one, leaving CPU no thread could use. The engine now reads the cgroup v2 quota itself and rounds up, within the affinity mask. A container limited to 1.5 CPUs gets 2 workers instead of 1.
- **Not covered:** a PostgreSQL server shared by the sites is outside the slice, and its memory has to be added to `[reserve]`. Between sites there is only the kernel's even CPU sharing; one site could use all of the slice's memory ("One site's memory ceiling", below, now bounds it). The storage floor is the next entry.

### The storage floor, and one site can't starve the rest (D033, D011) (v0.1, 2026-12-10)

Sites must not be able to fill the disk the OS and the control room write to, and a check must show that one busy site can't starve its neighbours.
- **The wall is the filesystem's:** the sites' folders on a filesystem of their own (preferred: any filesystem, nothing to keep in step) or under one XFS/ext4 project quota. The engine doesn't set either up: partitioning is the admin's. `engine doctor` tells which one holds by comparing device and size with the state folder (a project quota shows as a smaller filesystem) and warns when there is none. ext4's root-reserved blocks were not chosen: they exist on ext4 only, and a site's own control-room files could not use them.
- **The engine's check is the backstop:** `engine_core::storage::admit` before every write that adds data: published files and whole builds, uploads, the form spool, form posts, inbound mail, saved content. It calls `statvfs` each time (about a microsecond) instead of caching, because a fast writer would pass the floor within any cache's lifetime. Deletes, sign-in, jobs, payments and the control room never ask.
- **The database is judged by the site's folder:** the engine can't see PostgreSQL's data folder. On a host set up as documented both are on the same filesystem or quota.
- **Default 1/20 of the filesystem, 512 MiB to 5 GiB, at most a quarter.** A wrong `[reserve] storage` warns and uses the default: it neither stops a site nor leaves it without a floor.
- **`507`, neutral for compartments:** the first version counted it as a failure of the feature, so refused saves would have switched the API or the admin off for readers too.
- **Publishing waits:** a batch that meets the floor removes pages that are gone, renders nothing more and keeps its cursor, so nothing is lost and the safety poll publishes it once there is room. Before, a page that could not be written was reported and its change skipped.
- **One alert** (`storage_full`, critical) when the floor is reached, from a 5-second look in `engine serve`; it counts as over only a tenth above the floor. It waits until the database takes it.
- **Control-room files outside the sites' path:** `/var/lib/hammerwright/sites/<site>` (`StateDirectory=`), found from the site folder's name with no setting, so `engine control` in a shell finds the same one. Used only if it is a real folder owned by the site folder's owner. Files from `.engine/` are moved at start.
- **`/tmp` in memory:** `PrivateTmp=` keeps a unit's `/tmp` and `/var/tmp` on the host's disk, a way round the wall. The site units mount 64 MiB tmpfs ones, counted in the slice.
- **The check** (`scripts/check-slice.sh`, host CI) installs the shipped units on a throwaway machine. Bounds: p95 500 ms and worst 5 s for a published page, on 4 shared CPUs with a debug engine. Memory kills are compared with the whole machine's `oom_kill`, so one outside the slice fails it. The workflow declares only GitHub-hosted runners disposable (`HAMMERWRIGHT_SLICE_HOST`), passed through `sudo env` because the runner's sudo ignores `-E`; on a self-hosted runner the script refuses and the job fails.
- **Not covered (then):** inside the slice, nothing protected one site's memory from another; the next entry adds a ceiling per site. In a trial with many small processes holding the slice's memory, the kernel killed the neighbour's engine, the largest process left (systemd restarts it, and its socket holds new connections), and under a memory storm the neighbour's database connections timed out while its published pages were served. Per-site `memory.low` and the supervisor (v0.1.1) are for that. A shared PostgreSQL server's disk is not behind the wall either.

### One site's memory ceiling (D042, D033, D011) (v0.1, 2026-12-10)

**Interim: decided by the supervisor standing in for the owner (D042), for the owner to confirm, change or revert.** It amends D011's "no fixed per-site limits" for memory only.

The first full run of `scripts/check-slice.sh` with no swap showed the kernel killing the quiet neighbour's engine (9.4 MiB) while another site filled the slice. With one limit, on the slice, every site is a candidate for the kill.
- **A ceiling on every site unit, below the slice's limit:** `MemoryMax=` at 75% of the slice's, and `MemorySwapMax=0`. A runaway site reaches its own limit first, and the kernel then chooses only among the processes of that unit. It is a safety net, not a quota or a nominal share: a site still bursts up to it.
- **Computed, the same for every site** (`engine_core::host`, `SlicePlan::site_memory`): `engine host slice --write` writes `<unit>@.service.d/50-ceiling.conf` beside the slice's drop-in. `[reserve] site_memory_percent` (10 to 95) changes the share; less than 64 MiB is refused. D011 was against fixed limits because they need tuning per site, and this one has nothing to tune.
- **All four site units have it:** `-site@` and `-migrate@` run the site's code, `-pg@` its queries. `-wake@` only calls `systemctl`; it has the ceiling so that the rule is "every unit in the slice". No template-wide drop-in (`hammerwright-.service.d`): it would reach the host's own services too. Before the drop-in is written the shipped units say `MemoryMax=60%`, three quarters of the slice's own 80%.
- **At the ceiling the unit is killed as a whole** (`OOMPolicy=kill`, so `memory.oom.group`) for `-site@` and `-migrate@`. The engine is one process, so a leak in it ends the unit either way. A group kill matters when there are others: the hook that wakes the database, or what a taken-over site started. Killing only the largest could leave the engine without a part of itself, or the engine dead and the culprit alive. systemd's default (`stop`) does end the unit, but politely, with up to 60 s at the limit. `Restart=on-failure` brings the engine back and the socket holds new connections meanwhile. A site that reaches its ceiling again at once, five times in ten seconds, stays down (systemd's start limit), as with any crash loop.
- **PostgreSQL is the exception** (`OOMPolicy=continue` for `-pg@`): its postmaster handles a killed backend itself, by ending the other sessions and recovering from the log. A group kill would hit the postmaster, and the default would stop the whole server.
- **No kill priorities:** D042 rules out `OOMScoreAdjust=` to protect engines. The `-900` of `-pg@` is older and unchanged.
- **The engine sizes itself from the ceiling:** `resources` takes the lowest `memory.max` up the tree, so caches and pools are sized for what one site may use and not for the whole slice.
- **Shared memory.** The check's load takes anonymous shared memory (`mmap(MAP_SHARED)`). It has no name, so it goes with its last process; but the kernel's OOM reaper can't free shared pages early, so they stay charged until the killed process gets CPU time to exit, and meanwhile the kernel may look for another victim. That is a likely reason why the neighbour was chosen (not proven). Those pages are now charged to the unit that took them, so the next victim is in the same site. Shared memory with a name (`/dev/shm`, System V) does outlive its processes: while the unit runs it counts against the ceiling, but after a restart it would count only against the slice, and a site could fill that in rounds. `RemoveIPC=yes` in `-site@` and `-migrate@` has systemd delete it when the user's last unit stops. Not for `-pg@`: every database runs as `postgres`, so one stopping would delete what another uses. The units' `/tmp` goes with the unit's mount namespace.
- **`engine doctor`** lists the ceiling of every running site unit beside the slice's limits, and warns when one has none or not the planned one.
- **The check is as strict as before.** Its transient units get the properties read from the drop-in the engine wrote, but not `OOMPolicy=kill`, which would end the load at its first kill. New: both site units have the ceiling; the load was stopped at it; the kernel killed in the load's unit and in neither engine's; both engines are the same start of the unit as before (`InvocationID`).
- **The check's load starts itself again**, since the first run under the ceiling (host run 48485165176). The neighbour was never disturbed (2726 requests, worst 35 ms), but the load's own unit ended early: the kernel now picks every victim inside it, and the load only survived losing a memory grabber. Now a small shell (`scripts/slice/load.sh`) is the unit's main process and starts `load.py` again when it ends, `load.py` replaces any worker that dies, and its processes end with their parent, so leftovers can't hold the unit's tasks. A refill of the disk goes on with new files and frees nothing. This makes the load harder to stop, not easier: it takes the same memory, CPU, tasks and disk, under the same limits and for the same time, with no kill priority added (D042). systemd's `Restart=` was not used, because a new start could reset the cgroup counters the check reads. The check is stricter too: memory, forks and disk must each still report in the last third of the window, and how often something was started again is printed. If the unit has ended, the check says that nothing was measured and fails, and any failure prints the journals of the load's units.
- **Not covered:** several runaway sites together can still fill the slice, and then the kernel chooses among all sites. The ceiling is per unit, so one site's engine and its own PostgreSQL (or a migration), both running away, can do the same. A site just under its ceiling leaves the others a quarter of the slice, which may be too little for many sites. Named shared memory left by a site's own PostgreSQL is cleared only when that server starts again. v0.1.1's `memory.low` and supervisor are for the first three (D011, D033).

### Phone-first release gates (D005, D034) (v0.1, 2026-12-10)

`scripts/check-phone.sh` runs in host CI (`browser-checks`) and fails the build. It covers every admin page at 360 and 390 px, in English and Arabic, as an administrator, an editor and signed out (83 pages, 332 views).
- **The older check passed too easily.** It measured sizes with a warm browser cache, so scripts counted as 0 KB, and only as an administrator, who has no content rights (R14): the content pages, media and the visual editor were never opened. Right-to-left was `dir="rtl"` set on the English page. Now sizes are a first visit's (cache emptied), an editor is crawled too, and Arabic is chosen with the language switcher's link; a view that isn't `lang="ar" dir="rtl"` fails.
- **Size budget: 100 KB transferred, 30 KB of JavaScript,** for every request of the page. Measured with an empty cache, admin pages were about 160 KB with 85 KB of JavaScript, because `/_engine/ui/` files went out uncompressed. They are now sent in Brotli or gzip. The largest page is now 68.4 KB (a media item) and the most JavaScript 29.3 KB (`/admin/security/`), so there is hardly room for another script on every page; that is intended.
- **One page has its own limit** (`PAGE_LIMITS` in `phone-check.mjs`): the visual editor, 300 KB and 215 KB of JavaScript, measured at 269.1 and 196.6. Its bundle is Svelte and TipTap, and it loads the site's page in a preview frame. The plain edit form stays within the general budget.
- **UI files are compressed once, on first request, and kept** (`Served` in engine-auth), off the request threads and with the same encoders and levels as published files. Rejected: compressing per request; compressing in the build scripts (a C or slow unoptimised encoder for every build, for files of which most processes serve a few); committed `.br` files (they go stale). HTML of the engine's own pages stays uncompressed: it is 2 to 12 KB and carries CSRF tokens next to reflected input (BREACH).
- **Slow 3G on a low-end phone:** Chrome DevTools' "Slow 3G" (2 s latency, 51,200 bytes/s) and 6x CPU slowdown, first visit, median of 3 loads. Limits for first contentful paint and the load event: 6.0 s for sign-in, 6.5 s for the dashboard, content list, edit form and jobs. Measured in two sets of 5 loads, the second with the server and browser held to 2 CPUs (medians, paint / load in ms):

  | Page | 24 CPUs | 2 CPUs | Before compression |
  | --- | --- | --- | --- |
  | sign-in | 4832 / 4911 | 4844 / 4997 | 6604 / 6639 |
  | dashboard | 5116 / 5307 | 5064 / 5301 | 7684 / 7722 |
  | content list | 5184 / 5420 | 5148 / 5490 | 7556 / 7810 |
  | edit form | 5112 / 5298 | 5080 / 5367 | 7640 / 7697 |
  | jobs | 5120 / 5320 | 5092 / 5333 | 7592 / 7766 |

  The throttled network decides these times, not the machine, so about 20% headroom is enough and the uncompressed files would have failed every page.
- **Tap targets:** 44 px now holds for width as well as height, in the kit: checkbox labels, buttons, selects and links that stand alone.
- **By hand:** one cheap real Android phone is a step in the release checklist (docs, "How releases are made"), not a CI gate (D034).

### Uniform refusals on account pages (v0.1, 2026-12-11)

An outsider must not learn from an answer's status, headers, body, size or time whether an account, a token or a private page exists. Uniform timing means equal work, never a random sleep (security notes, section 6).

| Refusal | What differed | Now |
| --- | --- | --- |
| Password sign-in | Accounts with no usable password (passkey only, the usual kind) skipped the hash: about 30 ms faster than an unknown address. The right password of a privileged account did more queries and cleared the failure count. | `password::verify_account` always computes one hash, and the privilege is read by one query for every address before it. |
| Sign-in over a limit | Refused before the hash, for every address alike (limits are kept per address, with or without an account). The new hold's notice was sent before the answer, only for accounts. | No hash there on purpose: a limit that still costs 19 MiB a try is none. The notice goes out after the answer. |
| Emailed code or link, asking | Only accounts got a stored row and a queued mail. | Every address gets the row (random hashes, no account); the account is looked up after the answer. |
| Emailed code, typing it | Without an account (or for a passkey-only one) wrong codes were not counted, so after five of them the password page said "on hold" only for real accounts. | The row holds the address asked for; wrong codes count against it either way. |
| Emailed link | Unknown, used and expired were already one answer. "Opened in another browser" needs the live link. | No change. |
| Password reset, asking | Only accounts got a token and a mail. | After the answer. |
| Reset, confirm, setup and invitation links | Unknown, used and expired were already one answer (lookup by SHA-256 of a 256-bit token). | No change; now tested. |
| Registration, taken address | `verify_email = true`: "already used". | The same "check your email" page. The account is made after the answer; the owner of a taken address gets `already_registered`. |
| Registration, taken address | `verify_email = false`: "already used". | No change: the visitor is signed in at once, so the two cases can't look alike. Documented. |
| Recovery code | One query for any wrong code; same answer. | No change; now tested. |
| Passkey options | No account is asked for and `allowCredentials` is empty. | No change; now tested. |
| Passkey sign-in | A passkey not on file was refused before the signature check. | Checked against a key nobody holds, then refused. |
| Admin gate | The session is checked before anything is looked up. | No change; now tested for an item that exists and one that doesn't. |
| Draft page | The same 404 as any miss. | No change; now tested. |

- **Account mail was queued, not sent inline** (`MailNotifier` writes a job), but looking the account up, storing the token, rendering and the insert were all in the request, and only for accounts.
- **`Auth::later` runs that work after the answer,** in the same process: at most 256 pieces waiting (a full queue makes every request wait alike), two at a time so they don't take the request path's connections, and 50 ms after the request. The delay is fixed and is not in the answer: without it the follow-up shared the CPU with the page being rendered, and registering a new address measured 1 to 2 ms slower. It keeps the request's language. `engine serve` waits up to 10 s for it when stopping.
- **Rejected: a durable job for every address.** It would put the browser's secret or the password hash in the jobs table and write a job for every address anyone types. The price of the choice: a crash within that moment loses a mail, and the visitor asks again.
- **No mail and no usable token for an address without an account.** The stored row of an emailed sign-in has no account and two random hashes, and the statements that use it up ask for an account too.
- **Comparisons:** tokens are found by the SHA-256 of what was sent; emailed codes, CSRF tokens and door MACs are compared with `subtle`.
- **Compression (BREACH):** the engine never compresses a page per request, but the shipped Caddyfile did (`encode zstd gzip` for everything passed to the engine). Every personal answer is now `private, no-store, no-transform`, which Caddy's `encode` respects, and the Caddyfile leaves `/admin` and `/account` out as well. Public pages the engine renders (search, misses, links with a query string) are still compressed, and published files keep their stored copies.
- **Tests:** `crates/engine-cli/tests/refusals.rs` compares status, headers and body for four kinds of account (password, passkey only, switched off, administrator) with none. The timing half is ignored in the suite and runs from `scripts/check-refusals.sh` in host CI, pinned to two CPUs: 60 rounds in random order, medians, and a tolerance of five standard errors plus what two sets of unknown addresses differ by plus 0.25 ms. It waits for no disk (`synchronous_commit = off`), or the disk's noise would hide an extra statement. Measured on the development machine (debug build): differences up to 0.9 ms for pages that hash a password (tolerance 3 to 5 ms) and up to 0.45 ms for the rest (1 to 3 ms). With the dummy hash removed the password page differs by 32 ms and the test fails.
- **Left:** the follow-up itself is more work for an account than without one. Someone who sends many requests of their own in the 50 ms after asking might see it as load on a very small, idle machine. An invitation's page says whether the invited address has an account, but only to whoever holds the link. The first use of a passkey's key type other than P-256 takes some microseconds more or less than the dummy; finding it needs a random credential id of at least 16 bytes.

### Per-layer speed budget (v0.1, 2026-12-11)

R22 wants security checks priced in microseconds, with a budget per layer in host CI. `bench/layer-budget.toml` is the ledger (layer, what it protects, median, limit, date, machine), `crates/engine-cli/tests/layers.rs` measures, and `scripts/check-layers.sh` runs it in host CI (`layers`). The p99 target of R22 belongs to the v0.2.0 gate and is neither measured nor claimed here.
- **No timers in the engine, and no off switch.** The middleware of `engine_core::serve::router` is priced by building the router with and without one part of its `ServeConfig`, in front of a handler that answers at once. `language` and `compartment` wrap a plain route the same way. Session, access, CSRF, organisation scope and rendering are called directly. The test client (feature `testing`, never in a production binary) gained access to its router and renderer for this; nothing else in the engine changed.
- **How:** release build, test process pinned to one CPU, PostgreSQL not pinned, one warm-up and five measured runs; the median run is judged. In-memory layers: 150 pairs of 100-request batches next to each other, alternating order, median difference. Layers that ask the database: 400 calls.
- **Figures** in microseconds (Xeon Silver 4214 at 2.20 GHz, the middle of six runs of the script):

  | Layer | Median | Limit |
  | --- | --- | --- |
  | user-content origin | 0.51 | 1.5 |
  | admin door | 0.56 | 1.5 |
  | rate limit and 32 blocked networks | 1.10 | 2.5 |
  | "under attack" pass (lever on) | 3.23 | 6.5 |
  | client address | 0.99 | 2.0 |
  | cache safety, request count, hand-over | 1.25 | 2.5 |
  | language (feature routes only) | 0.68 | 1.5 |
  | compartment | 0.90 | 2.0 |
  | session and account (2 queries) | 842 | 1,700 |
  | access check (roles) | 487 | 1,000 |
  | CSRF check | 0.19 | 0.5 |
  | organisation scope, rows filtered | 704 | 1,450 |
  | render (small-app's account page) | 880 | 1,800 |
  | response headers | 0.34 | 1.0 |
  | whole page, `GET /me/` | 2,434 | 4,900 |
  | whole form, site handler with CSRF and organisation | 2,132 | 4,300 |

- **Reading it:** the in-memory security layers together cost under 10 microseconds. The time goes to the database's round trips: session and access are over half of the signed-in page.
- **Limits are twice the median,** rounded up. In-memory layers move by up to 15% between runs; those that ask the database moved by up to 40% with the machine's other load, so a much smaller margin could fail without a cause. A regression below 2x passes: compare the table's `ledger` column when a layer is touched.
- **The gap.** Of both whole requests the listed layers explain about 98%; 42 and 31 microseconds are left (routing, the hand-over between tasks, the form's body, noise). The limit is 250, about half of what one query costs here, so an unlisted layer that asks the database fails the check: with `access-check` taken off the page's list the gap is 583. An unlisted layer that costs a few microseconds in memory is **not** caught; that stays a matter of review. Database layers are taken off call by call, timed beside the request: with separate loops the database's drift put the gap anywhere from -490 to 320.
- **Organisation scope has two figures:** the price is measured as the request role, where the row policies filter. The gap of the form uses the same call on the test server's own database, whose owner is not filtered.
- **Not in it:** HTTP parsing, the socket, TLS and Caddy (the requests go straight into the router), and layers that only act on refusals.
- **The lists must match.** The normal suite fails when the ledger and the harness name different layers, and so does the script.
- **Other runners:** `HAMMERWRIGHT_LAYERS_SCALE` (a repository variable) multiplies every limit, `HAMMERWRIGHT_LAYERS_LIMIT_<NAME>` sets one. Not yet run on GitHub: unknown whether the defaults hold there.

### Host-shell code as a single administrator's second credential (D019; R15) (v0.1, 2026-12-11)

- **Context:** R15's recommendation, left for later by g2a. A single administrator with one passkey and no recovery codes at hand could not confirm a privileged role change in the admin.
- **`engine user role-code --email ADMIN [--for ACCOUNT]`** prints what the change is (account, roles before and after), then a code of 80 random bits, valid 10 minutes. It is issued only for a change ADMIN asked for that is still waiting, while ADMIN may make it and nobody else could approve it. `--for` is needed only when several of ADMIN's changes wait.
- **The hash is on the request's own row** (`roles/0005_host_code`: `host_code_hash`, `host_code_expires_at` on `engine_role_requests`), not in a table of its own. The row already holds who asked, the account and the exact roles. Asking again clears the code, even for the same roles, and applying or withdrawing the change deletes it with the row, so there is no binding to keep in step and nothing to prune. The statement that uses the code compares all three again. No new grant: the request role has row rights on the table.
- **One transaction** uses up the code, sets the roles, deletes the request and writes the audit row. Of parallel posts one updates the row and the others find no code. If the change is refused (it would leave no administrator), the code is not used up either.
- **Only `confirm_role_change` takes `Proof::HostCode`,** and only after a passkey check within 5 minutes. `check_credential`, behind `/account/recheck/`, refuses it always; sign-in, publishing and the password policy never look at the column. Wrong codes count against the client address, as recovery codes do.
- **Audit and alerts:** making one is a `role_code` row (actor `cli`); using one is the `user_roles` row with the note "confirmed with a passkey and a host-shell code". Each raises a critical `break_glass` alert (`what`: `role_code_issued`, `role_code_used`), never folded into an earlier one.
- **No script added.** The confirmation page has plain forms and stays at 29.3 of 30 KB of JavaScript; `scripts/check-phone.sh` now opens it at 360 and 390 px with a change waiting.
- **The command on the page is quoted for the shell.** An email address may hold `$`, a backquote or a quote, and the page invites copying it into a shell on the server.
- **What it doesn't protect against:** whoever has the host shell can already set roles with `engine user set`. The code adds no right there; it lets the change go through the admin, with its passkey check.
- **Rejected:** a code not tied to a change (it would be a general second credential); accepting it after a recovery code (neither would be a passkey); a script to copy the command (`/admin/security/` is near its JavaScript budget, and the text can be selected).

### Resumable uploads: tus on files, checked at every write (D005) (v0.1, 2026-12-11)

An editor on a bad phone connection must be able to continue an upload. This is the server side for the admin's media library (`engine_media::partial`, routes in `engine-admin/src/media.rs`); the browser script comes next.
- **A subset of tus 1.0:** core, creation, expiration, termination. Not the IETF draft: it still changes between versions and leans on `104` interim responses, which our HTTP stack doesn't send. Left out: checksum, concatenation, deferred length, creation with upload, and `OPTIONS` discovery (it would be a route without the gate).
- **`finish/` is ours.** In tus the last `PATCH` completes the file. Here completing means a scan, a re-encode and a library number, which can take long and whose answer can be lost. A request of its own takes the alt text and can be repeated: it returns the same file.
- **The state is the folder,** `<media>/partial/<128 random bits>/`, no table: the length of `part` is the offset, so a crash leaves nothing to reconcile, and a part costs no database query beyond the session's. Not synced to the disk per part: after a power cut the offset may be lower, which the client asks for anyway.
- **Compare under a lock at each write,** not one lock per request. Each write (128 KiB or less) goes in only if the file ends where it begins. A retry, parallel appends, and a dead connection that wakes up are all the same case. A lock per request was rejected: the server may hold a dead phone connection for up to 20 s, and the phone coming back would be refused that long. `flock` also covers the two engines of a hand-over and dies with its process.
- **Appends and finishing run to their end when the request is gone** (a task in the same compartment): the last bytes read are kept, and a finish whose phone vanished is found done by the next try.
- **An append ends after 20 s of silence or 60 s in all** and answers with the offset reached. The admin's compartment ends requests at 120 s and counts that as a failure of the feature, so slow phones would have switched the admin off for everyone.
- **Nothing is looked at before `finish/`,** which calls `MediaStore::upload`: one way into the library. A refused file is deleted at once.
- **`MediaError::Later`** (`503`) for "the scanner can't be reached". It was `Refused` (`415`), which would have thrown a complete upload away for a restart of clamd.
- **Limits are constants** (10 per account, 100 per site, 24 h, 15 min when empty), not settings: nobody has asked to change them. The site's limit isn't a disk quota; the storage floor is asked at creation, for the whole file, and before each write.
- **At the account's limit the longest idle upload makes way after an hour.** Else an editor whose answers got lost ten times would be locked out for a day.
- **Another account's id gets the unknown id's answer,** and ids can't be guessed. `HEAD` needs the CSRF token too, so all five requests share one gate.
- **Finish is idempotent across a crash** (v0.1.0 prep, 2026-12-12): `engine_media.upload_id` (`<account>:<upload id>`, unique where not null, migration `media/0005_upload_id`) is written in the same transaction as the file's row. A finish asked again after an engine was killed between the library's commit and the `done` note finds that row (looked up first, and `ON CONFLICT DO NOTHING` for a race) and returns it, instead of adding the file twice. The column stays in its cell like the parts on disk. It was a known gap until then.
- **Orphaned file folders are swept** (v0.1.0 prep, 2026-12-12): every upload path already removes its folder when the commit fails, but a crash between the folder write and the commit (or between a row's delete and its folder's) left a folder no row owns. `MediaStore::sweep_orphans` runs with the abandoned-upload sweep (at start and every ten minutes), looks only at `public/<id>` and `private/<id>` folders older than an hour (so an upload on its way to its commit is never touched), and asks the database about them 500 ids at a time. Copies in public object storage are not swept: a later job, if they matter.
- **Caddy:** nothing to change; no body limit, no read timeout, bodies are streamed. `scripts/check-front-door.sh` now sends an upload through the shipped files over HTTP/2, cuts it and continues it.

### The phone's side of uploads: one script, one cookie (D005) (v0.1, 2026-12-11)

`crates/engine-admin/assets/upload.mjs`, loaded by the media page only, speaks the protocol of "Resumable uploads" above. No dependency, about 6 KB compressed, and the Content-Security-Policy is unchanged.
- **The note that survives a reload is a cookie,** `<upload id>.<SHA-256 of what is sent>.<flag>`, `SameSite=Strict`, `Path=/admin/media/`, 24 hours. Rejected: `sessionStorage` and `localStorage`, which only a script on the open page can clear, so signing out from another page or tab would leave it on a shared phone; `Clear-Site-Data`, which would also wipe what the site's own pages keep and needs HTTPS. Signing out and "not me" clear the cookie on the server. A session that merely ends leaves it: the same person can continue, and for another account the id answers `404` and the page drops it.
- **The hash covers the bytes that are sent, not the file's name and date.** Phones give the same photo a new name or date at each choice, and a photo made smaller twice need not give the same bytes; continuing with other bytes would corrupt the file. Different hash, new upload. It is computed over 4 MiB pieces, so memory stays flat. Without a secure context there is no hash and no note.
- **Photos are resized with `createImageBitmap` and a canvas,** to the widest of `[media] widths` (the widest copy a page can ask for), `max_megapixels` and `jpeg_quality`. No new settings. `imageOrientation: "from-image"` doubles as the feature test: browsers that don't know it throw, and the original goes out with its EXIF note. One test pixel is read back first, because canvases without memory stay empty and some privacy modes return noise; canvases over 16.8 million pixels (Safari's limit) are not tried. If the browser dies while resizing, the reloaded page has "Send the original" ticked.
- **Parts aim at ten seconds,** from 64 KiB to 8 MiB, starting at 256 KiB. Nothing that arrived is lost when a part breaks, so larger parts cost nothing, and on slow 3G each answer costs two seconds.
- **`XMLHttpRequest`, not `fetch`:** only it reports how much of a body went out.
- **Links to the media page aren't boosted,** nor is anything on it: htmx runs no scripts of a page it swaps in, and would leave an upload running behind another page. So this page doesn't load htmx: with it, it had 33.7 KB of JavaScript, over the 30 KB budget.
- **Tested with real cuts:** `scripts/a11y/upload-e2e.mjs` puts a TCP relay between browser and server and destroys its sockets. Playwright's offline switch only tells the browser it is offline.
### Static musl release binaries, cross-compiled with zig; reproducible builds (2026-12-09)

- **Decision:** release binaries target `x86_64-unknown-linux-musl` and
  `aarch64-unknown-linux-musl` only (`scripts/release.sh` refuses any other
  target). Both are built with **cargo-zigbuild and a pinned zig**
  (`scripts/release-tools.sh`: ziglang 0.16.0 and cargo-zigbuild 0.24.1
  from PyPI, exact wheel SHA-256 hashes, installed in a virtual environment
  outside the repository; release.sh runs it first). zig is the C compiler
  and linker for the C dependencies (ring, libdeflate, bundled SQLite) and
  ships its own musl, so both targets build static from any Linux host,
  x86-64 or ARM64, with no apt packages and no root.
- **Rejected:** musl-tools plus a separate aarch64 musl cross compiler.
  Ubuntu packages no aarch64 musl gcc; the usual prebuilt ones (musl.cc)
  are unsigned downloads from a single host, and it would be two toolchains
  instead of one. `cross` needs Docker on the release runner, which the
  runner rules forbid. Keeping `-gnu` targets: they need glibc of a given
  age at run time, and the owner's rule is no runtime dependencies (Q33).
- **Static check:** every binary is checked with `readelf` before it is
  archived: the ELF machine matches the target, no `INTERP` (program
  interpreter), no `DYNAMIC` segment, no `NEEDED` entry, and `file` (when
  present) says "statically linked". Any failure fails the release.
- **evex512:** zig's clang turns the `evex512` feature off for a baseline
  x86-64 CPU, which breaks libdeflate's AVX-512 functions (selected at run
  time by CPUID). release.sh passes `-mevex512` to the x86-64 C builds; it
  only changes functions whose target attribute already asks for AVX-512,
  so the binary still runs on any x86-64.
- **Reproducible:** release.sh sets `--remap-path-prefix` for the cargo home
  (`/cargo`), the rustup home (`/rustup`), the checkout (`/hammerwright`) and
  the target folder (`/target`), the same maps as `-ffile-prefix-map` for the
  C code, and `CARGO_INCREMENTAL=0`; archives already used
  `SOURCE_DATE_EPOCH`, sorted names, numeric owner 0 and `gzip -n`, and now
  also fixed file modes (0755/0644), since checkout modes follow the umask.
  Measured: two builds from different checkout paths and target folders
  gave the same archive SHA-256, and the binaries contain no home path.
  The ci job `reproducible` builds the static preset for x86-64 musl twice
  that way and fails on any byte difference (printing `cmp` and section
  differences, and diffoscope output when it is installed). It uses a dry
  run (throwaway key) and `--skip-editor-check` (dry runs only; the
  `editor-bundle` job checks the bundle).
- **Allocator:** mimalloc, see the next section.

### Allocator of the musl release binaries: mimalloc (D041, 2026-12-11)

- **Decision:** the static musl binaries use **mimalloc 3.3**
  (`mimalloc` and `libmimalloc-sys`, MIT), set in `engine-cli`'s binary
  for `target_env = "musl"` only (`src/allocator.rs`). glibc builds keep
  glibc's; no library crate sets one, so an App crate's own musl binary
  has musl's unless it chooses.
- **Measured** with `bench/allocator.sh`: static musl x86-64 binary from
  `scripts/release.sh`, `cms` preset, examples/cms-site on PostgreSQL, 24-CPU
  Xeon Silver 4214, engine pinned to CPUs 12-19, wrk (4 threads, 128
  connections, 5 s after a 2 s warm-up) to 20-23. Five rounds, every
  binary in each round. Other work ran on the machine, hence the rounds in
  turn and the wide ranges. Median (lowest-highest); "idle" is anonymous
  memory 32 s after the load, "peak" its highest 50 ms sample:

  | | musl's | mimalloc | jemalloc 5.4 (`narenas:8`) | glibc build, for reference |
  |---|---|---|---|---|
  | render, req/s | 1,091 (781-1,097) | 1,437 (975-1,500) | 1,447 (1,317-1,519) | 1,416 (1,394-1,442) |
  | render, p95 ms | 136 (127-251) | 103 (101-219) | 103 (99-134) | 108 (101-111) |
  | search, req/s | 1,826 (1,365-1,983) | 2,478 (2,339-2,483) | 2,461 (2,180-2,551) | 2,346 (2,271-2,462) |
  | search, p95 ms | 82 (69-171) | 60 (58-66) | 61 (57-67) | 65 (59-69) |
  | file, req/s | 7,168 (7,100-7,328) | 10,213 (10,173-10,402) | 10,036 (9,960-10,122) | 10,016 (9,952-10,156) |
  | file, p95 ms | 33 (32-34) | 23 (23-24) | 24 (24-24) | 24 (23-24) |
  | peak, MiB | 32 (31-36) | 32 (31-35) | 40 (38-40) | 40 (38-41) |
  | idle, MiB | 26 (25-29) | 10 (10-11) | 14 (14-15) | 18 (17-19) |

- **Memory limit (D024, 6,144 KiB), `scripts/check-memory.sh PATH`:**
  musl's allocator is over it: 7,180-7,752 KiB on 24 CPUs, 6,308-7,448 on
  four. mimalloc passes: 5,784-6,072 KiB over five runs on 24 CPUs,
  5,172-5,212 over three on four CPUs. Each CPU adds a worker thread with a
  heap, so the margin is thin on 24 CPUs and wide on a small server.
  jemalloc read 9,748 KiB as it comes and 6,744-7,164 tuned. host.yml's
  `memory-budget-musl` job checks the binary `scripts/release.sh` builds.
- **Settings** (defaults, set before mimalloc's own start; `MIMALLOC_*`
  variables still win): `allow_thp=0` (the whole process opts out of
  transparent huge pages: with them, the same check read 29,616 KiB);
  `purge_delay=1` and `page_full_retain=0` (5,688-5,864 KiB against
  5,816-6,200 with mimalloc's defaults, and no slower: render 1,455 against
  1,430 req/s over five rounds).
- **Idle trim:** `engine_core::memory` takes a registered allocator. A
  thread can only hand back its own heap's free memory, so the trim runs
  `mi_collect` once on every async worker (each waits at most 50 ms for the
  others, on a server that has gone quiet) and then on a blocking thread
  for what ended threads left. After the load above that leaves 12 MiB
  where collecting on one thread left 21 (one round). There are no arenas to cap;
  `engine doctor` says "none" and names the allocator.
- **Why not jemalloc:** as fast, and it builds with the pinned zig for both
  targets, but over the memory limit, and its page size is fixed when it
  is built.
- **Page sizes:** mimalloc reads the page size at start and works in 64 KiB
  slices, a multiple of both 4 KiB and 16 KiB; the ARM64 binary's segments
  are aligned to 64 KiB. **Not run on 16 KiB pages or on any ARM64
  machine:** the build host is x86-64 with 4 KiB pages and no emulator.
  Run the ARM64 binary and check-memory.sh on a Raspberry Pi 5 before
  relying on it there.
- **Still static and reproducible:** release.sh's readelf checks pass for
  both targets, and two builds of the static preset per target, from two
  checkouts into two target folders, gave identical archives.
### Social cards: shaped text (D034) (v0.1, 2026-12-11)

Cards were drawn one character at a time with fontdue: Arabic did not
join, right-to-left text ran the wrong way, and Devanagari and Bengali had
no glyphs. fontdue also brought the unmaintained ttf-parser.

- **Crates:** `skrifa` (outlines, metrics) and `harfrust` (shaping), both on
  one `read-fonts`; `unicode-bidi` (already in the tree);
  `unicode-segmentation`; `ab_glyph_rasterizer` (no dependencies). MIT or
  Apache-2.0, no open advisories. Rejected: rustybuzz (ttf-parser again);
  cosmic-text or parley (font databases and layout engines for a few lines
  of text); skrifa's auto-hinter (off: cards are drawn unhinted).
- **Fonts:** DejaVu Sans Bold stays for everything it covers, Arabic
  included. Noto Sans Devanagari Bold and Noto Sans Bengali Bold (SIL OFL
  1.1, `fonts/Noto-OFL.txt`) are added whole: about 100 KB each gzipped, so
  a subset was not worth a modified font and a subsetting tool. The font is
  chosen per run from the characters' script; spaces, digits and
  punctuation stay with the run before them when its font has them. A
  grapheme cluster no font has is one box drawn by the engine. Fonts stay
  built in; nothing on a site can name a font file.
- **Inflated on first use, each on its own**, and kept: which font a
  character needs is decided from its code point, so a Latin site never
  inflates the Noto fonts.
- **Layout:** the paragraph's direction is its first letter's (UAX 9), not
  the page's language: a title and the site name on one card can differ.
  Text is shaped once in ems and the sizes tried scale that; only lines cut
  inside a word and the line with the `…` are shaped again. Breaks fall
  where a shaped cluster and a grapheme cluster both begin. A word wider
  than its box now shrinks, then breaks (it ran off the card before), and a
  box never reaches past the card.
- **One fill per line:** a line's outlines are rasterised together, so
  joined letters and the Devanagari headline show no seams.
- **The card bounds the work, not the text:** outlines are cut to the card
  before rasterising, so the raster area is at most the card and a pixel or
  two around it, and text wholly off the card allocates none. A grapheme
  cluster keeps its first 32 code points (a thousand combining marks are one
  cluster). Cards without such text are unchanged, byte for byte.
- **`DRAWING_VERSION` 2:** each existing card is drawn again once.
- **Cost** (x86-64, release): the app binary grows from 43,877,848 to
  45,610,456 bytes (+1.7 MB: 0.2 MB of fonts, the rest shaping and font
  code). The static binary is unchanged at 8,574,136 bytes and has no font. Memory after the first
  Latin card: 1.2 MB anonymous, from 19 MB (fontdue unpacked every glyph of
  the font). CPU for 200 cards: 0.65 s, from 0.79 s.
- **Not here:** Chinese, Japanese, Korean and emoji (boxes; those fonts are
  megabytes); other Indic scripts.
### Swahili, Hindi and Bengali for the engine's own text (D034) (v0.1, 2026-12-11)

- **Catalogues:** `sw.ftl`, `hi.ftl` and `bn.ftl` translate the same
  messages as `es.ftl` (296 of English's), machine-drafted first passes
  in `MACHINE_DRAFTED` until a fluent speaker reviews them. Polite forms
  (Hindi "आप", Bengali "আপনি"); product names, code and `Webhooks`, `API`,
  `CSV`, `JavaScript` stay as they are.
- **Plurals (CLDR):** Swahili uses the one/other rule (`i = 1 and v = 0`).
  Hindi and Bengali share a new rule, `i = 0 or n = 1`: `one` for 0, for
  fractions below 1 and for 1; 1.5 and 2 are `other`. Messages keep an
  exact `[0]` variant where English has one.
- **Formats (CLDR):** dates, numbers and money for the three. Hindi and
  Bengali group `#,##,##0` (lakh/crore, `12,34,567`): `LocaleData` gains
  `group2`, the size of every group after the first three digits, 3 for
  every other language, so their output is unchanged (one grouping loop,
  no second code path). Digits follow CLDR's default numbering system:
  Bengali `beng` (০-৯), Hindi `latn` (Devanagari digits are only the
  native alternative), Swahili `latn`.
- **Phone width:** the a11y check's per-language admin run includes the
  three and fails any page wider than a 360 px screen, with screenshots
  kept. Pages use the phone's own fonts; no web fonts ship (social cards
  bring their own Devanagari and Bengali fonts on another branch).
- **Rejected:** Devanagari digits by default for Hindi (not CLDR's
  default; most Hindi web text uses 0-9); one rule for Hindi shared with
  French (`i = 0,1` makes 1.5 `one`, which CLDR's Hindi rule does not).
### Ingotyard: an Ansible role and cloud-init for Ubuntu LTS (roadmap item 13) (v0.1, 2026-12-11)
- **What:** `deploy/ingotyard/` (MIT OR Apache-2.0, the Ingotyard
  component's licence): the `hammerwright` role, an example playbook and
  inventory, and `cloud-init/user-data.yml`, which installs a pinned
  ansible-core (2.21.2) and runs the role on the server itself. A fresh
  Ubuntu 26.04 LTS server (x86-64, ARM64) gets PostgreSQL, Caddy, the engine
  and many sites, in the order of "Many sites on one host".
  `scripts/check-ingotyard.sh` (host.yml `ingotyard`) runs it in a systemd
  Ubuntu container with two sites.
- **Where it lives (reversible default):** in this repository, beside the
  units and Caddy files it copies, until it moves to the Ingotyard
  repository. The role copies `deploy/systemd/` and the Caddy files from the
  repository (`hammerwright_deploy_dir`) and keeps no second copies, so a
  move must take them along or point at a Hammerwright checkout.
- **Distribution values in one file:** `vars/<distribution>-<version>.yml`
  (packages, service names, Caddy's repository); Debian and Rocky Linux
  each add one in v0.1.4. An unlisted system is refused.
- **Release archive:** a path or `https://` URL with a required SHA-256;
  a missing, malformed or wrong checksum stops the run before anything is
  unpacked, and a refused download is deleted. An archive named for the
  other processor is refused. A new engine re-runs every site's migrations
  (a marker in `/var/lib/hammerwright/migrated/<site>` holds the engine's
  checksum they last ran with) and restarts running engines.
- **Caddy 2.11.8 from Caddy's signed apt repository, held:** Ubuntu 26.04
  ships 2.6.2, older than the shipped Caddy files are checked with. The
  repository key is checked against a pinned fingerprint.
- **Many sites behind one Caddy:** `hammerwright-site.caddy`'s routing is
  now also `hammerwright_site_at <folder> <output> <engine>`;
  `hammerwright_site` imports it with the environment's values (its
  adapted JSON is byte-identical before and after, so the front-door,
  caching and realtime checks are unaffected). `deploy/Caddyfile.sites` is
  the multi-site Caddyfile: `admin off` (a site's process can't reconfigure
  Caddy through a local admin port), so changes restart Caddy after
  `caddy validate`. Caddy joins each site's group to read its published
  files; no site user joins another's.
- **Secrets on the host, once:** `files/site-secrets.sh` makes the two
  database passwords and the site key from `/dev/urandom`, writes them only
  to the 0600 env files, hands them to psql on standard input (never argv)
  and runs under `no_log`. Existing files are never replaced; a database
  without its env files is refused (a new site key would orphan the sealed
  credentials).
- **First build:** `engine serve` refuses a site without its output
  folder, so a site with none gets one `engine build` as its user with its
  env file (`systemd-run`, sandboxed like the units).
- **No account (D008):** the README shows the `engine user create` command
  that prints the single-use setup link; the check runs it.
- **`base_url` from the domain, once** (v0.1.0 prep, 2026-12-12): a site
  the role makes from a preset gets `base_url = "https://<domain>"` right
  after `engine new`, so the setup link and passkeys name the real address
  without a hand edit. Only on that run: a later run never touches it, so
  an operator's change stays. Sites whose files the operator brings are
  left alone.
- **`-` in site names** (v0.1.0 prep, 2026-12-12): `engine migrate roles`
  takes `[a-z0-9_]` only, so `site-secrets.sh` uses the name with `-` as
  `_` for the database and its logins (`my-blog` → `my_blog`,
  `my_blog_owner`, `my_blog_app`); users, folders, units and env files keep
  the site's name. Two names that differ only there are refused.
  Rejected: allowing `-` in the engine's PostgreSQL names (quoted
  everywhere, and every hand-written `psql` line would need quotes too).
- **Release archive paths** (v0.1.0 prep, 2026-12-12): a relative path is
  taken from the operator's working folder (`PWD`), not the role's
  `files/`; `http://` and any other scheme are refused before anything
  runs, instead of failing later on the checksum.
- **Rejected:** Ubuntu's Caddy 2.6 (too old); a Caddy per site (one front
  door on 443); Caddy's admin API on localhost (any site could change it);
  secrets made on the controller with Ansible's `password` lookup (they
  would leave the host and sit on the operator's machine); Ansible
  collections (`community.postgresql`): ansible-core alone keeps the pin to
  one package.

### Ingotyard: a Proxmox VE test host with OpenTofu (2026-12-12)
- **What:** `deploy/ingotyard/tofu/proxmox/` (MIT OR Apache-2.0): an
  OpenTofu configuration that makes one Ubuntu 26.04 LTS VM on Proxmox VE
  for the Ingotyard role, and outputs its address and an Ansible inventory
  for `site.yml`. `scripts/check-ingotyard-tofu.sh` (ci.yml
  `ingotyard-tofu`; no Docker, so the sandboxed workflow) runs `fmt`,
  `init` against the lock file, `validate` and `tofu test` with a mocked
  provider.
- **Ansible from the operator's machine, not cloud-init running the role:**
  the role takes a release archive from a local path, so a test works
  before any release is published; `cloud-init/user-data.yml` needs the
  `v0.1.0` tag and its GitHub release. Once those exist, the VM can take
  that file as its user data instead (reversible default).
- **Provider `bpg/proxmox`, pinned to 0.125.2 with a committed lock file:**
  actively maintained (releases weekly), covers the image download,
  disk import and cloud-init without SSH to the nodes. `Telmate/proxmox`
  has had only release candidates of 3.x for months.
- **cloud-init through `proxmox_cloudinit_bootstrap`, not Proxmox's
  cloud-init drive:** the drive can't install packages without a snippet,
  and snippets can only be uploaded over SSH to the node, a second
  credential. The bootstrap puts a NoCloud seed on a temporary ISO through
  the API, waits for cloud-init through the guest agent and removes the
  ISO. It is new (provider 0.124.0, 2026-11-26): the first real apply is
  its test here.
- **Image pinned by URL and SHA-256** (a dated build, never `current/`);
  Proxmox downloads it and refuses a mismatch. `image_file_id` takes one
  uploaded by hand instead, so the token needs no `Sys.Modify` on the node.
- **Credentials only from the environment** (`PROXMOX_VE_ENDPOINT`,
  `PROXMOX_VE_API_TOKEN`); a privilege-separated token with one role
  granted on the pool, the datastores, the node and the bridge only.
  Local state holds no secret but names the network; it is git-ignored.
- **Rejected:** a `local_file` inventory (a second provider for one file;
  `tofu output -raw` writes it); the release and sites as OpenTofu
  variables (changing a site would need an apply); a login password
  (keys only, passwordless sudo for the role's `become`).

### v0.1.0 prep acceptance (roadmap item 13, 2026-12-12)
- **Decision:** `scripts/check-acceptance-v010-prep.sh` checks every item
  13 deliverable in one run, in the manner of the v0.0.9a acceptance: each
  test binary or unit-test filter must run at least one test and print no
  skip (D015). Locally it runs everything; a step this machine can't run
  (the starvation check needs root on a throwaway machine) is printed with
  the host.yml job that runs it.
- **Release binaries:** `release.sh --dry-run` (cms preset, x86-64 and
  ARM64) twice, from the work tree and from a second checkout at another
  path, each into an empty target folder (the first run reused `target/`
  and differed: objects left there by other builds, such as the C
  dependencies under other CFLAGS, are not what a clean release build
  makes): release.sh's
  readelf checks prove them static, both binaries per target and all
  archives must be byte-identical, mimalloc must be linked (its own
  `mimalloc: ` messages are in the binary), and `check-memory.sh PATH`
  holds the x86-64 binary to D024's 6,144 KiB. ci.yml's `reproducible`
  compares only x86-64 static; this covers ARM64 and the preset the memory
  limit is measured on. It needs a clean work tree, since the second
  checkout is of HEAD.
- **host.yml `acceptance-v010-prep`** runs it with `--in-host` and
  `needs:` `slice`, `queries` (refusal timing), `layers`, `browser-checks`
  (phone gates, upload e2e) and `ingotyard`, so those heavy checks run once
  per commit and this job is green only when they are. The load
  generator's smoke run (`bench/proving-ground/smoke.sh`, all four shapes,
  about five minutes) had no job before; it runs here.
- **Found by the first run: zig's cache broke reproducibility.** Two clean
  builds of one commit differed in one string, mimalloc's `__TIME__`. zig's
  clang takes `__DATE__`/`__TIME__` from `SOURCE_DATE_EPOCH`, but zig's
  global cache of C objects (`~/.cache/zig`) is keyed on the flags, not on
  that variable, so the second build got mimalloc's object from a build at
  the previous commit. release.sh now passes both as `-D` flags computed
  from `SOURCE_DATE_EPOCH`, which puts them in the key. ci.yml's
  `reproducible` could not see it: its runner starts with an empty zig
  cache.
- **Not checks:** `lxd init`, the hosts file and local CA, the payment
  sandbox, one cheap Android phone and the Raspberry Pi 5 16 KiB-page run
  change a real machine, use a real account or need hardware CI lacks;
  they are listed for the maintainer in docs "Proving ground".
- **Rejected:** reading ci.yml's results from the GitHub API: ci.yml does
  not run on a pushed branch, and waiting on another workflow adds a token
  permission for nothing the script can't build itself.

## v0.1.1 capsule (roadmap item 14)

### The control room as a host process (D010) (v0.1.1, 2026-12-06)
Owner decision D010 (with D011's hard reserve): the control room must
stay up while every site on the host is starved, so it cannot live in a
site's process. It is now one host process, `engine control-room
serve` (`control::capsule`), supersedes the door, sessions and sign-in
store of "The control room" above, and keeps everything else there
(the gate, the levers, break-glass, manual over automatic).
- **One host process, outside the sites' slice.** The unit
  (`deploy/systemd/hammerwright-control-room.service`) is `Type=notify`
  with `WatchdogSec=10`, `Restart=always`, `OOMScoreAdjust=-1000` and
  `Slice=system.slice`; D011's `hammerwright-sites.slice` with its hard
  limits comes in a later chunk. One current-thread runtime: the
  watchdog ping comes from the same runtime that serves the door, so a
  wedged room stops pinging and systemd restarts it.
- **Its own store, no database.** Operators, passkeys, setup links
  (hashed), WireGuard peers: `state.json` (0600) in the state folder
  (0700, refused otherwise), replaced whole (write beside, sync, rename)
  because it is tiny and rarely written. The audit log is
  `audit.jsonl`, appended and synced before the answer; a failed write
  alerts but never undoes the action. Files, not PostgreSQL: the
  owner's "no site Postgres dependency", and a database of its own would
  be one more thing to keep alive inside the reserve. PostgreSQL stays
  the only database for site data.
- **Passkeys only.** Sign-in and lever re-checks use
  `engine_auth::webauthn` (pure functions, no database) against the
  room's own relying party, `[door] origin`. Challenges are in memory
  (at most 256, five minutes, one use, bound to purpose and operator);
  sessions in memory (64, 30 minutes, 10 idle, `SameSite=Strict`,
  `__Host-` on https). Every POST must carry the room's own `Origin`.
  Operators get their first passkey from a one-time setup link printed
  by `engine control-room operator add` on the host. This replaces
  D013's `[control] origin` once the in-site door is removed.
- **The WireGuard door.** The room binds its address on the WireGuard
  interface with `SO_BINDTODEVICE`, so the same address reached through
  the public interface finds no socket; it refuses to start when the
  interface is not WireGuard (`DEVTYPE=wireguard` in sysfs), never
  falling back to another address. This is the owner's "black hole
  except to holders of a key": without a peer key nothing answers at
  all. Peers are made by the room: an X25519 pair (`x25519-dalek` 3,
  audited, BSD-3; version 3 because 2 pins curve25519-dalek 4.1.3, which
  RUSTSEC-2026-0620 flags; 3 brings the patched 5.1, checked against
  RFC 7748's test vector), the next free address, a client config shown once as
  a QR code (terminal or SVG) whose private key is never kept, and the
  door's side written as `<state>/<interface>.conf` for `wg-quick`.
  Applying peers to the kernel through netlink came in job 170 (see
  "Host scans, live WireGuard and certificate reload" below); the host
  still needs `wg-quick` to bring the interface up.
- **Each site's socket.** The room asks every site's existing control
  socket (`Op::Status`, `Op::Lever`) in parallel with
  `socket::ask_within` (2 s for readings, 30 s for levers), so a stopped
  site shows "not running" and a starved one "not answering" while the
  rest of the panel works. The gate's fast path stays in the site
  process. (Job 150 had the socket accept root and ran the room as
  root; D022 replaced that, see "The room's host user" below.)
- **Break-glass from a host shell** signs a link with the room's own
  host credential (`<state>/.engine/control.key`, same format and checks
  as a site's); each nonce works once, across restarts. Cutting levers
  then take the printed eight-digit code instead of a passkey.
- **Pages.** Plain HTML rendered by the room with the engine's
  `passkey.mjs`, readable on a phone over a slow tunnel; the full panel
  moved over on 2026-12-07 ("Retiring the in-site door" below).
- **TLS on the door.** Browsers only offer passkeys on https (or
  localhost), so an https `[door] origin` needs `tls_cert` and `tls_key`
  (PEM; rustls with ring, already in the tree), and a plain http origin
  is refused unless it is `localhost` (a tunnel, the tests). Handshakes
  run in their own tasks with a 10 s limit, so a slow peer never holds
  the accept loop. How the certificate is obtained and renewed for a
  name that resolves to a WireGuard address (DNS-01 through the host's
  Caddy, or a private CA on the operators' devices) was settled by D021
  (DNS-01 through Caddy); a renewed certificate is reloaded without a
  restart since job 170.

#### The room's host user and narrow sudo (D022, 2026-12-07)
Owner decision D022 (Q26): the room is not root. Code:
`control::capsule::privilege`, `control::socket::Peers`,
`control::key::share_with_group`.
- **User and groups.** `engine control-room install` (root, after
  `init`, safe to repeat) makes the system user `hammerwright-control`
  (`useradd --system --user-group`, shell `/usr/sbin/nologin`, home the
  0700 state folder it is given, no other home) and adds it to the group
  owning each site folder: the site's own `hammerwright-<id>`, or the one
  shared group in shared-user mode (D006), so no mode switch is needed.
  It is never added to group 0 or a general-root group (`sudo`, `wheel`,
  `admin`, `root`). `site add`/`site remove` run as root keep the
  membership current (a group still used by another site is kept) and
  rewrite the drop-in; the room picks up a new group when restarted
  (systemd sets supplementary groups at start). Any room command run by
  root hands the state folder back to the user afterwards.
- **Group-readable key and socket.** A site's `.engine/` is 0750, its
  `control.key` 0640 (refused if others can read it or the group can
  write it) and `control.sock` 0660; every other file there stays 0600.
  A site from before D022 is opened to its group by its own server at
  start, never wider. The socket admits a caller (`SO_PEERCRED`) whose
  uid is the key's owner or whose effective group is
  `hammerwright-control` (looked up once at start); root and other
  members of the site's group are refused. Rejected: admitting the site
  group (a shared group would let one site steer another).
- **Narrow sudo, one list.** The enum `Privileged` is the only list of
  root commands (now: `systemctl start|restart
  hammerwright-site@<name>.service` per site); the drop-in
  `/etc/sudoers.d/hammerwright-control` (0440, NOPASSWD, exact paths
  and arguments) is rendered from it, written beside under a dotted name
  sudo ignores, checked with `visudo -c` and renamed in. Job 160 adds
  levers' commands as variants. `engine doctor` warns when the drop-in
  has any rule beyond the list (exact comparison when the room's config
  is readable, otherwise each rule must be one of the room's forms;
  `#include` and `Defaults` count as rules), lacks one, or the user is
  in a general-root group. Owner's words asked for "added to the sudoer's
  group automatically"; D022 settled on the drop-in instead, pending the
  owner's confirmation.
- **Audit.** `privilege::run` writes `privileged` to the room's
  append-only log before running `sudo -n --`, and refuses to run when
  that entry cannot be written; the outcome (`privileged done` /
  `privileged failed`, exit status and stderr, 300 chars) follows.
- **Unit.** `User=`/`Group=hammerwright-control`,
  `AmbientCapabilities=CAP_NET_ADMIN` (WireGuard), nothing for the port
  (8443) or `SO_BINDTODEVICE` (unprivileged since Linux 5.7).
  `NoNewPrivileges=no` and no `CapabilityBoundingSet`, because sudo must
  work; `AF_NETLINK` allowed for WireGuard and sudo. Watchdog,
  `Restart=always`, `OOMScoreAdjust=-1000` kept.
- **Limits.** A site whose socket path is too long falls back to
  `$XDG_RUNTIME_DIR`, which the room cannot enter; keep site paths
  short. The cross-user behaviour (a real second user refused, the room
  reading as its group) needs root to test and is for the v0.1.1 review
  gate on a host; the unit tests cover the admission rule, key modes,
  the drop-in check and the audit. **Touches the privilege boundary:
  flagged for the v0.1.1 review gate.**

#### Retiring the in-site door; the full panel in the room (2026-12-07)
D010, second capsule chunk. **D013 is retired**: the owner's answer to
Q15 made `[control] origin` an interim measure until the capsule's
WireGuard door and store existed; they do now, so the in-site door goes
with it. Code: `control::view` (site side), `control::capsule::panel`
(room side), `control::socket` (`panel`, `flag`).
- **No door on a site.** `/admin/control/` and its sign-in, sessions,
  break-glass links, readings endpoints and live feed are removed from
  the site's admin, with their templates, `control-1.css/.mjs`, the
  admin nav link, the gate's `/admin/control/` exemption and the site's
  `control` passkey purpose (`Auth::control_login`). The site keeps its
  gate, levers, readings, reserved pool and control socket.
- **Config.** `[control] listen` or `origin` in `site.toml` fails the
  load (`SiteConfig::validate` and the room's own parse, one function,
  `engine_core::config::control_retired`) with a message naming the
  capsule: a site that sets them expects a door that is gone, and a
  silent ignore would leave operators locked out without knowing why.
  `allow`, `session_minutes`, `idle_minutes` and `require_2fa` only
  tuned that door: dropped with a warning (backlog 2026-12-04).
  `engine admin break-glass` stays as a hidden command that fails with
  the same pointer (`engine control-room break-glass`).
- **The panel's data, not its HTML, crosses the socket.** A new `panel`
  op returns `control::view::Panel` (readings flattened to text, meter
  values, graph points for the 300 samples, compartments, flags,
  approvals, what this build has); the room renders it. The overview
  keeps the light `status` op, so the home page with many sites never
  moves five minutes of samples per site. Rejected: rendering in the
  site (the room would serve a site's HTML, and a starved site would
  render slowly).
- **Preview, then a fresh passkey.** Every lever form opens the site's
  preview (`lever` with `preview: true`): effect, reverse, warnings.
  Applying a cutting lever needs a fresh assertion to a `confirm`
  challenge bound to the signed-in operator, checked against the room's
  own store (`webauthn`, no database), or the break-glass code. Never a
  password or TOTP. Restoring levers apply at once. Approvals need the
  same re-check, and break-glass sessions cannot approve (checked in the
  room; the site's `Operator` no longer carries a break-glass marker).
  Feature flags are switches, audited, no re-check (as before). Every
  action is in the room's `audit.jsonl` and the site's audit log as
  `NAME (control room)`; `engine control` shows as `USER (shell)`
  (the socket's new `via` field).
- **Phone first (D005).** One inline sheet: a single column at 360 px,
  cards with `container-type: inline-size` that switch their readings
  to two columns from 26 rem of their own width, 44 px targets, visible
  focus, inline SVG icons that are always `aria-hidden` beside a text
  label, `<meter>` gauges, SVG polylines for the graphs, nothing on
  hover, dark scheme by preference. No live feed: pages are current
  when loaded (a Refresh link); a feed through the tunnel is a later
  choice.
- **Break-glass with no database** is unchanged: `engine control` on the
  socket with the host key, and offline levers saved for the next start.
- **Touches auth: flagged for the v0.1.1 review gate.**

### The browser checks reach the capsule on a loopback door (D026) (v0.1.1, 2026-12-07)
Owner decision D026 (Q31). The browser and acceptance checks drove the
in-site door, which is gone; the capsule listens on a WireGuard
interface only, which a CI runner does not have. Code:
`control::capsule::door` (`LOOPBACK_DOOR`, `loopback`).
- **The gate is the software passkey's**: `cfg(all(feature =
  "fault-injection", debug_assertions))`. Only there may `[door]` name
  `interface = "lo"`, and then only with the address `127.0.0.1` and an
  `http://localhost` origin; the room logs `LOOPBACK DOOR` at start.
  Every other build refuses `lo` like any interface that is not
  WireGuard (`this_build_has_no_loopback_door`; the gated build's test,
  `the_loopback_door_is_127_0_0_1_only`, proves nothing wider opens).
  Nothing else changes: passkey sign-in from the room's own store, the
  `confirm` re-check (or the break-glass code) on cutting levers, the
  Origin check on every post.
- **`engine control softkey create FILE ORIGIN`** (same gate) answers
  the room's `setup` creation options, so the acceptance registers its
  operator through a real setup link (`engine control-room operator
  add`), as a phone would; `sign` is unchanged.
- **check-a11y.sh** builds `app,fault-injection` (one binary for the
  whole run; the fault hooks are inert unless injected, the pages are
  the same) and, for every `db+admin` site, runs a room of its own on
  `localhost:59311` (`HAMMERWRIGHT_A11Y_CONTROL_PORT`): signed out (the
  sign-in page, a setup page, a break-glass page), then signed in as an
  operator who registered a passkey with Chromium's virtual
  authenticator, then through a break-glass link: home, the site's
  panel (which must show its compartment rows), two lever previews, a
  refused apply (403), a restoring lever's answer and the host scans' cards (since job 170). The saved HTML is
  TagChecked with the admin's. The break-glass alert must be in the
  room's log.
- **check-control-room.sh** proves the same two boxes against the room:
  sign-in within 5 s and the three levers under the flood (each opens
  the site's preview and is re-checked with a fresh passkey), and
  break-glass with the database stopped (link used once, wrong code
  refused, a lever with the printed code, the host record replayed, the
  room's audit log has the sign-in and the lever). One property changed
  because the thing it tested is gone: the in-site door could not check
  a passkey with the database down and pointed to break-glass; the
  room's passkeys are in its own store, so the check now requires a
  passkey sign-in to *work* with the site's database stopped.
- **Rejected:** a network namespace with a real WireGuard interface in
  the checks (root or user namespaces on every runner, for no more
  coverage of the pages), and a release-build flag (D026 keeps release
  builds WireGuard-only).

### Host scans, live WireGuard and certificate reload (v0.1.1, 2026-12-07)
D010 third capsule chunk (job 170), with D021 and D025. Code:
`control::capsule::{scan, wg, door}`, `privilege::Privileged::Smart`.
- **The door's certificate reloads itself.** rustls asks a resolver
  (`door::CertStore`) for the pair on each handshake; the pair is
  swapped whole under a lock, so a handshake in flight keeps the one it
  started with and no connection drops. Triggers: an inotify watch on
  the certificate's and key's folders (the `notify` crate, already in
  the tree; Caddy writes beside and renames, which a watch on the file
  itself would lose) and SIGHUP (`ExecReload`). Events are gathered for
  one second, so a pair written one file at a time is read once. A
  digest of both files' bytes tells a renewal from a touch. A pair that
  fails (unreadable, key not the certificate's) is refused and the old
  one keeps serving, with an audit entry and an alert. Rejected: polling
  the mtime (wakes the room forever for an event every 60 days), and a
  restart on renewal (drops operators mid-crisis).
- **Tests use a generated certificate.** `rcgen` (ring, no aws-lc-rs) is
  a dev-dependency only. The handshake test binds the door's socket on
  `lo` with `SO_BINDTODEVICE` (the same call a WireGuard door makes),
  completes a real TLS handshake, renames a renewed pair into place,
  waits for the watch, and proves the old certificate is no longer
  served and a mismatched key is refused.
- **WireGuard through generic netlink, one path.** `wg::apply` reads the
  kernel's peers (`WG_CMD_GET_DEVICE`) and sends only the difference
  (`WG_CMD_SET_DEVICE`): removed peers with `REMOVE_ME`, the record's
  peers with `REPLACE_ALLOWEDIPS` and their one /32, 32 peers a message.
  Peers that stay keep their sessions; a full `REPLACE_PEERS` would make
  every connected device handshake again. No new dependency: the
  socket is `socket2`'s, the messages are built and parsed by hand
  (about 150 lines, no unsafe code). `<state>/hwcr0.conf` stays the
  record of truth: `peer add`/`remove` write it first, then apply; the
  room applies it again at start, before the door opens, so a device
  revoked while the room was down is gone before it can knock. A
  failure (interface down, no `CAP_NET_ADMIN`) keeps the record and is
  audited (`wireguard not applied`). **Rejected: `wg syncconf` as a
  fallback.** It uses the same netlink family with the same permission,
  so it fails exactly when netlink does, and it would be a second code
  path and a runtime dependency on `wireguard-tools`. The round trip
  against a real device is the env-gated test
  `apply_round_trip_in_a_namespace` (needs a WireGuard interface,
  e.g. in `unshare -rn`); unprivileged user namespaces are off on the
  factory host, so it ran only up to the kernel's `EPERM` there.
- **Scans run when asked, never in the background.** The room's idle
  cost stays nil (D011's reserve). "Host scans" posts to `/scans/`; the
  work runs in `spawn_blocking`; every run is one `scan` audit entry
  naming each card's state.
  - *SMART*: `smartctl --json=c -H -A -i /dev/<disk>` needs root for
    the pass-through commands, so it is a new `Privileged::Smart`
    variant (D025): one exact rule per whole disk in /sys/block (names of
    letters and digits only), rendered into the drop-in by `install`
    and checked exactly by `engine doctor`; each call is audited by
    `privilege::read`. Its exit status is a bit mask, so bits 0–1
    (could not run) fail and the rest grade the card. No smartctl, or a
    device without SMART (a VM's disk), shows "not available" with the
    reason. A disk added later needs `install` again (doctor says so).
  - *Filesystems*: `/proc/self/mounts` (disk filesystems, each device
    once), `statvfs` through `rustix` (already in the tree; no unsafe
    code in engine-cli), ext4's `errors_count` in sysfs, and the kernel
    log's filesystem and block-layer complaints since boot from
    /dev/kmsg, counted by device. /dev/kmsg is closed when
    `kernel.dmesg_restrict=1`, so the unit adds `CAP_SYSLOG` to its
    ambient capabilities (narrower than sudo; D022 prefers capabilities)
    and keeps `ProtectKernelLogs` off. 85 % space or inodes warns, 95 %
    fails; a read-only mount or any logged error warns.
  - *Integrity*: `<state>/manifest.json` lists SHA-256 of the engine
    binary and the room's unit (and any `--also` files), MACed with the
    room's host key; `install` writes it, `engine control-room manifest`
    rewrites it after an upgrade. The scan hashes `/proc/self/exe` (the
    running image, even if the file was replaced) and each listed file.
    **Limit:** the key lives with the room, so this catches a binary or
    unit changed by anything but root or the room's own user, and
    corruption; it is not a defence against root. A release-signed
    manifest comes with the images and A/B slots (v0.1.4, item 17).
- **Not here:** the one-shot recovery boot, debug shell and A/B slots
  (v0.1.4, item 17); D011's `hammerwright-sites.slice` and the PSI
  supervisor (next capsule chunk).
- **Touches the privilege boundary (a new sudo rule and a capability):
  flagged for the v0.1.1 review gate.**

### Each site's readings, read-only, in its own admin (D032) (v0.1.1, 2026-12-09)
Owner decision D032 (issue #26): each site's `/admin` keeps a read-only
view of that site's own readings; levers (anything that changes state)
live in the control-room capsule only (D010). Code:
`engine_core::readings`, `engine_admin::readings`,
`templates/admin/readings.html`.
- **One page, `/admin/readings/`, not `/admin/control/`.** The old path
  stays retired, so nothing that remembers the in-site door finds a
  page there. Gauges (database, memory, disk, shedding, jobs,
  publishing), the gate's state (mode, turned away, rate limit, the
  check, the hold), compartments with state and reason, feature flags
  and the 300-sample graphs.
- **The same readings as the room, in process.** `View` and `Item` move
  from `control::view` to `engine_core::readings` (re-exported, so the
  socket's `panel` answer is unchanged); a `readings::Page` carries them
  with the meter maxima, and `readings::Source` (implemented by the
  site's `ControlRoom`) hands it to the admin. Reading it is memory only:
  no database round trip, no socket. Rejected: asking the control socket
  from the admin (a round trip to itself), or a copy of the room's
  renderer (two code paths for the same readings).
- **Who.** Super-admin, admin, developer (`Access::is_privileged`), on
  the admin origin like every admin page; other roles get `404`, and the
  menu link shows only to those who can open it. A member with no admin
  access is stopped by the admin's own gate first, as everywhere.
- **GET only.** No forms, no buttons, no lever previews, approvals or
  break-glass; one `get` route. `tests/control.rs`
  (`the_readings_page_only_reads`) sends POST, PUT, PATCH and DELETE to
  the page and to lever-like paths under it, expects `404`/`405`, and
  checks the gate's mode, the compartments and the flags are unchanged.
- **Levers named, not linked.** A plain-text note says the levers are in
  the control room on the host. No link to the WireGuard door: its
  address is the host's business, and a link from a site's admin would
  publish it to every privileged account.
- **Phone first (D005).** One column at 360 px: cards (`.card`, the
  kit's) in the kit's `.grid`, each a size container whose readings switch
  to two columns from 26 rem of its own width; `<meter>` gauges, SVG
  polylines, inline icons `aria-hidden` beside a text label, nothing on
  hover. A small stylesheet of its own (`readings-1.css`, loaded by the
  page only) for what the kit has no element for. Cache: `private,
  no-store`, as every `/admin/` page. The admin crawl of
  `check-a11y.sh` opens it with the passkey rule on (D014).
- **Unchanged from job 160:** `[control] listen`/`origin` still fail the
  load; no sign-in, sessions, break-glass or live feed on the site.
- **Strings:** English in `en.ftl` (new `admin-readings-*`, plus the
  existing `control-*` labels); other languages fall back to English
  until translated, as the room's labels do.

### v0.1.1-capsule rebased onto main after v0.1.0 prep (2026-12-13)
- **Rebased, not merged:** the capsule's commits were replayed one by one
  onto `main` (with the v0.1-prep merge). Its earlier merge of v0.9-roles
  dropped out (main has it), and the serde/lettre lockfile commit became
  empty. Conflicts were the admin's nav and assets, the locale counts, the
  a11y scripts and the lockfile; none changed a decision.
- **The retired in-site room stays retired.** Main's changes to it
  (`panel.rs`: compressed UI files) went with it. Kept from main: the
  host-shell role code (D019, `engine user role-code`), which never used
  the room; the `break_glass` alerts in `engine-auth/src/alerts.rs`;
  the control files in the host's state folder (D033, `key::state_dir`),
  including the move of `.engine/` files and their waiting audit entries.
  The a11y check uses main's port (29310) and 29311 for the capsule's
  loopback door (D026).
- **The site key's folder is readable by the site's group** (D022 meets
  D033): the room's user reads each site's `control.key` through the
  site's group, so the unit's `StateDirectoryMode` is 0750 (was 0700) and
  the server opens that folder and the key (0640) to the group when it
  starts, as it did for `.engine/`. Lever state, used links and waiting
  audit entries stay 0600.

### The capsule in the starvation check and the phone gates (v0.1.1, 2026-12-13)
- **The starvation check runs the capsule as shipped.** `scripts/check-slice.sh`
  sets up the room as a host would (`control-room init`, `site add` for both
  sites, `install`: its user, the sites' groups, sudoers) and starts
  `hammerwright-control-room.service` from `deploy/systemd/`, less only its
  `wg-quick@hwcr0` lines (the check asserts that is the whole difference).
  It must run in `system.slice` as `hammerwright-control`, with the unit's
  memory floor, CPU weight and OOM score; answer every request within the
  neighbour's bounds while the noisy site takes everything, and again with
  the slice out of tasks; and end with no restart, the same invocation and
  no memory kill in its cgroup. This is D033's acceptance ("can't starve its
  neighbours or the capsule"); the per-site ceiling (D042) and the check's
  strictness are unchanged.
- **Loopback door, so a fault-injection build.** The room's real door needs
  a WireGuard device and a peer in another network namespace: a socket bound
  to `hwcr0` never sees the host's own traffic, which arrives on `lo`. What
  the check measures is CPU, memory, tasks and disk, not the tunnel, so it
  uses the checks' loopback door (D026), as the browser checks do, and the
  `slice` job builds `--features app,fault-injection`. A real WireGuard
  round-trip under load is left out on purpose.
- **Phone-first gates for the capsule's pages** (D005): `scripts/check-phone.sh`
  also runs `phone-check.mjs --room` against the capsule: signed out its
  sign-in and a break-glass link's confirmation page, as an operator its
  home, a site's panel and the host scans, at 360 and 390 px, with the same
  tap-target, sideways-scroll and size limits, and its sign-in and panel on
  slow 3G. The room has no translations (its pages say `lang="en"`), so
  right to left is its pages with `dir="rtl"` set: the layout an Arabic room
  would need. Translating the room is not decided.

### The PSI supervisor: elastic shares between sites (D011, D033) (v0.1.1, 2026-12-13)

D011's third point: one host, many sites, each with a nominal share it can
burst past, held back only when a neighbour suffers. Code:
`engine_core::supervisor`, `engine host supervise`,
`deploy/systemd/hammerwright-supervisor.service`,
`deploy/polkit/50-hammerwright-supervisor.rules`.
- **Nominal share, computed:** every running `hammerwright-site@` unit gets
  the same `memory.low` (`[supervisor] protect_percent` of the sites'
  memory, default 50%, divided evenly, at most the ceiling), `CPUWeight=`
  and `IOWeight=` (default 100). Recomputed when a site starts or stops;
  nothing is set per site. `engine host slice --write` gives the slice and
  `hammerwright.slice` the same total as `MemoryLow=`, because a child's
  protection counts only within its parents'.
- **Tightening:** each look (2 s) reads `memory|cpu|io.pressure`
  (`some avg10`), `memory.current`, `cpu.stat` and `io.stat` of the slice
  and each site. When a site's pressure reaches `pressure_high` (10%), the
  other site using the most of that resource, and more than an even part,
  is held back one step: `memory.high` a quarter of the room between the
  nominal share and the ceiling below what it uses, or its weight halved.
  At most one step per resource every 10 s, the time `avg10` needs to show
  a step. Floors: `memory.high` never under the nominal `memory.low`; a
  weight never under an eighth of the nominal one. A lone site, or sites
  using the same, are never held back: there is no neighbour to protect.
- **The neighbour's pressure must be someone else's doing** (2026-12-14,
  host run 49226161630): the site whose pressure triggers a step is never
  one held back on any resource, nor one busier overall than the site to
  be held back (busy overall: the sum of its parts of the sites' memory,
  CPU time and I/O since the last look). The run's journal showed why: the
  busy site, already at `CPUWeight=12`, felt 18.9% CPU pressure of its own
  doing while the quiet site serving visitors briefly used more CPU, and
  the quiet site was held back for it (D011 says never). The same holds
  for I/O, which a site serving visitors uses more of than one burning
  CPU. Cost: two sites each bursting a different resource no longer hold
  each other back; only the less busy one counts as the neighbour, so the
  busier one is held back. Rejected: comparing pressure per resource only
  (the cause), or skipping every victim that tops some resource (the busy
  site would never be held back while the quiet one tops I/O).
- **Hysteresis:** a resource counts as quiet when every site not held back
  on it is under `pressure_low` (2%); after `quiet_seconds` (30) quiet, and
  30 s after its last change, every held-back site is let go one step. A
  pressure between the two thresholds does neither. `memory.high` going
  past the ceiling (D042) becomes `infinity`; a weight stops at nominal.
- **Logged with its reason:** each change is one journal line (unit,
  properties, reason); the latest state, with the reason and when, is
  `/run/hammerwright-supervisor/state.json`, which the control room's site
  panel shows read-only ("Share of the host", `control-supervisor-*` keys,
  D045). No lever: levers stay in the capsule (D010).
- **How it runs (reversible default):** its own unit, in `system.slice`
  beside the capsule, never in the sites' slice. Not root, no sudo: a
  `DynamicUser=` named `hammerwright-supervisor` (now a static system
  user: "The supervisor runs as a static system user"), no capabilities,
  read-only cgroupfs, `AF_UNIX` only. It changes sites only through
  `systemctl set-property --runtime`, allowed by one polkit rule:
  `manage-units`, verb `set-property`, unit
  `hammerwright-site@<name>.service`, that user. Runtime properties live in
  `/run` and go at reboot, so a host always starts from the nominal shares.
  Rejected: writing the cgroup files directly (systemd would overwrite them
  at its next reload, and the unit would need write access to cgroupfs);
  widening the room's sudoers list or a sudo group (D022, D025). A change
  systemd refuses is logged and the site is set again from its nominal
  share at the next look.
- **Not covered yet:** only `hammerwright-site@` units are steered; a site's
  `-pg@` and `-migrate@` keep the ceiling alone. The rule's exact match
  under polkit and `DynamicUser=` needs a host run (polkit resolves the
  dynamic user through nss-systemd); `scripts/check-slice.sh` runs the
  supervisor since the next entry. Several runaway sites together are now held back one
  by one while their neighbours feel it, but the kernel may still act
  first in a fast storm (D042's remaining gap narrows, it does not close).

### Held-back sites queue their visitors; a balancer interface (D011) (v0.1.1, 2026-12-13)

The supervisor's second half: what a site does while it is held back, and
the acceptance check. Code: `engine_core::supervisor` (`SiteShare`,
`publish_shares`, `Balancer`), `Registry::queue` and
`Registry::spawn_host_watch` in `engine_core::compartments`.
- **Published per site, in a file:** each look (2 s) the supervisor writes
  `/run/hammerwright-supervisor/sites/<site>/share.json`: `level` (0 the
  nominal share, 1 to 3 the most steps held back on any resource: a halved
  weight is a step, a weight at its eighth floor is 3; a `memory.high` step
  is a quarter of the room between nominal and ceiling), the resources, when
  it changed and `at`. The site's unit binds only its own folder read-only at
  `/run/hammerwright-share` and cannot see `/run/hammerwright-supervisor`
  (the other sites' shares and `state.json` were readable by every site
  before). A file, not the control socket: the future edge reads the same
  files without a connection per site, and a site needs no listener for it.
  The supervisor makes a folder for every folder in `/srv/hammerwright` too,
  so a site's unit finds its bind at its first start after a boot; its
  runtime folder is kept across its own restarts (`RuntimeDirectoryPreserve=`)
  so a running site's bind never points at a removed one.
- **Fails open:** no file, an unreadable one or one older than 30 s
  (`STALE_AFTER`) is the nominal share. A held-back site whose supervisor
  stops is back to normal within 32 s.
- **The engine's admission, one path:** the engine reads the file every 2 s.
  At a level above 0 the shedding level is at least 1 (background jobs wait,
  as under the engine's own overload), and visitors' work (priority
  `pages`: pages, app, forms, search, API, realtime handshakes, payments)
  waits for a place before its compartment admits it: the pages' work share
  halved per level, at least 2 places, at most 2 s (`HOST_QUEUE_WAIT`), and
  at most 4 waiting per place (`HOST_QUEUE_DEPTH`, so the queue's memory is
  bounded); past either it is refused `503`, `Retry-After: 2`. Sign-in,
  editing (the admin), health and the control room never queue: their
  shares are reserved. At level 0 the check is one atomic load. The wait is
  not reported as the engine's own queue, so it never raises the engine's
  shedding into sign-in and editing. Rejected: refusing at once (a short
  burst would turn into errors, where a queue of 2 s smooths it); queueing
  by session (needs the cookie read before admission; the priority classes
  already separate visitors from the admin).
- **A balancer interface, no balancer:** `Balancer` (`wants_summary`,
  `report(HostSummary)`) with `Local`, a no-op the supervisor calls each
  look. `HostSummary` holds the sites' memory and ceiling, the slice's
  pressure and per site its memory, pressure, share, level and a
  `would_move` hint (held back at the top level for at least a quiet
  period: this host can't give it more). No site is moved; moving sites
  between hosts is past the stop line (D003, D004).
- **Acceptance (`scripts/check-slice.sh`, last phase):** the supervisor and
  its polkit rule as shipped, from before the sites start. The noisy site's
  own unit, as shipped but for `ExecStart=` (its ceiling, `OOMPolicy=kill`,
  its nominal share; no kill-priority setting, D042), burns every CPU and
  holds four fifths of its ceiling for 60 s while the quiet site has one
  visitor per CPU at once. It fails unless the noisy site's share file
  shows a level above 0 and the journal says "tightened" with no refused
  change, the quiet site is never held back, the quiet site and the
  capsule answer within the starvation bounds (p95 500 ms, worst 5 s), the
  noisy site is back at `memory.high` max and `cpu.weight` 100 within 300 s
  of the load's end, nothing was restarted or killed, and each site sees
  only its own share. The runner installs `polkitd` if it lacks it.
- **Memory (D024):** `scripts/check-memory.sh` runs a supervisor on an empty
  slice folder (`ENGINE_SUPERVISOR_SLICE`, `ENGINE_SUPERVISOR_SHARES`) and
  reports its memory (1,984 KiB anonymous on the factory host; advisory,
  its unit caps it at 64 MiB). The engine's idle anonymous memory stays
  under the 6,144 KiB budget (5,076 KiB).
- **Remaining gap:** several runaway sites together are held back one per
  resource every 10 s; a fast storm can still fill the slice before that,
  and the kernel then chooses among all sites (D042's gap narrows; it does
  not close). The queue applies to the engine only: until the edge reads the
  same files, published files keep being served at full speed, which is
  intended (they are the cheapest work). Only `hammerwright-site@` units are
  steered.

### The supervisor's bus path: a probe, nss-systemd, and a back-off (D011, D047) (v0.1.1, 2026-12-13)

- **What failed:** on the host runner (run 49119705746) every
  `systemctl set-property` from `hammerwright-supervisor.service` failed with
  "Transport endpoint is not connected": the system bus closed the
  connection before systemd or polkit saw the request (sd-bus reports
  `ENOTCONN` when the bus drops a client during authentication or `Hello`).
  The supervisor never acted, and nine slice checks failed.
- **Likely cause, not yet proven:** the bus daemon checks every
  connecting uid by name through NSS. If nss-systemd is missing, it can't
  resolve a `DynamicUser=` uid and rejects the connection. polkit needs the
  same lookup for `subject.user`. Nothing in the unit's sandbox touches
  `/run/dbus/system_bus_socket`. `ProtectSystem=strict` does not stop a
  connection to a socket, and the unit allows `AF_UNIX`. The runner could
  not be reproduced locally (the factory host takes no units), so the
  check now proves or disproves this on the next host run.
- **Changes:** no unit line is relaxed, and the polkit rule is unchanged.
  The host workflow installs `libnss-systemd` and adds `systemd` to
  `nsswitch.conf` when the image lacks them, as on an Ubuntu LTS host.
  The deployment docs list nss-systemd as a requirement next to `polkitd`.
- **A probe that names the cause:** `scripts/check-slice.sh` asks systemd
  for a site unit's name over the bus right after the supervisor starts.
  It does this in a transient unit with the shipped unit's own `[Service]`
  lines and dynamic user. If the probe fails, the check fails at once and
  says why. It repeats the probe with each line left out, with
  `DynamicUser=yes` alone, and with the sandbox as `nobody`. It also prints
  the NSS lines, whether the dynamic user resolves, which bus daemon runs,
  and the bus and polkit journals. Three new `pkcheck` checks confirm that
  polkit lets the supervisor set a site's properties but not start one or
  touch the capsule's unit. No existing check, limit or bound changed.
- **Back-off:** a failed change now holds the supervisor's next tries back
  (`Backoff`): one interval, then doubling up to 60 s, and the first change
  that goes through ends it. Pressure is still read and the state written
  meanwhile; sites that missed a change are set again from their nominal
  share at the next try.
- **If the probe shows a sandbox line instead:** relax only that one line,
  with the reason in the unit file. If it shows the bus daemon rejecting
  dynamic users even with nss-systemd, D047's dynamic user cannot work on
  that host, and the owner must choose another way.

### The supervisor runs as a static system user (D011; changes D047) (v0.1.1, 2026-12-14)

- **What the probe showed:** on the host runner (run 49172785869, at
  717f704) the bus probe of the entry above failed with the shipped
  sandbox, with every line left out in turn, and with `DynamicUser=yes`
  alone, while the same sandbox as a static user reached systemd. The
  runner, like Ubuntu 26.04 LTS by default, runs the classic dbus-daemon,
  and it drops connections from a systemd dynamic user even with
  nss-systemd in place. The dynamic user of D047 cannot work there.
- **The owner's decision (2026-12-14):** the supervisor runs as a fixed
  system user, `hammerwright-supervisor`, made at install like the room's
  `hammerwright-control` (D022). D047's "no fixed system user" is
  withdrawn; the rest of D047 stands.
- **How it is made:** `engine host supervisor-user`, as root, safe to
  repeat: `useradd --system --user-group --no-create-home --home-dir
  /nonexistent --shell /usr/sbin/nologin`. It is a separate step from
  `engine control-room install` because the supervisor is not part of the
  room: a host may run either without the other. The user is in no group
  but its own (not sudo/wheel, not any site's group: it never reads a
  site's files). The user helpers the room's installer used moved to
  `engine-cli/src/sysuser.rs` so both installers share one code path.
  `engine doctor` warns when the unit is installed without the user, or
  when the user has a login shell, a user uid or another group.
- **The unit is no weaker:** `User=`/`Group=hammerwright-supervisor`
  replace `DynamicUser=yes`. What the dynamic user implied is now written
  out: `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`,
  `NoNewPrivileges=yes`, plus `RestrictSUIDSGID=yes` and `RemoveIPC=yes`.
  Every other sandbox line stays. A static uid outlives the service, so
  files it could leave behind matter: it can write only its runtime folder
  (`ProtectSystem=strict`, private `/tmp`, IPC removed at stop).
- **The grant is unchanged:** one polkit rule, one `polkit.Result.YES`,
  `manage-units` with verb `set-property` on
  `hammerwright-site@<name>.service`, for that user only. No capabilities,
  no sudo, read-only cgroupfs; the room's sudoers drop-in is untouched
  (D022, D025). A host without polkit runs without the supervisor, and the
  D042 ceiling and the slice's limits still hold.
- **Checks:** `scripts/check-slice.sh` makes the user with the engine as a
  host would (twice, to prove it is safe to repeat), checks it is a system
  uid without a login shell and in no other group, and keeps the bus probe
  and the three `pkcheck` checks as the proof. The host workflow no longer
  installs `libnss-systemd` or edits `nsswitch.conf`: nothing else needed
  it.
- **Not yet:** the Ingotyard role does not install the supervisor (nor the
  capsule) yet; when it does, it runs `engine host supervisor-user` and
  installs `polkitd` with it.

## v0.1.1 site maintenance (roadmap item 14, from 2026-12-13)

### Site maintenance page, part 1: guards and four actions (D039) (v0.1.1, 2026-12-13)

Each site's `/admin/maintenance/` (`engine_admin::maintenance`) queues
maintenance work a site administrator may run without a lever (levers stay
in the control room, D010; the D032 readings stay read-only). Part 2 adds
dead-letter retry and CDN purge by tag.
- **Who:** `Access::is_admin` (admin, super-admin), checked on the server
  for every route, the nav only mirroring it. Developers and content roles
  get the usual 403 (`admin_gate`'s developer list covers it).
- **Never in the request:** each action is a job (`maintenance.*`) in the
  `jobs` compartment (background priority, the first that shedding
  refuses), registered by `engine serve` only where it has a publisher
  (`engine-cli/src/maintenance.rs`); `engine jobs work` doesn't claim them.
- **Guards, in order:** role; shedding (`shed_level() > 0`, 503) and the
  disk watermark (`Room::past_watermark`, a tenth above the storage floor,
  507: the same tenth after which the `storage_full` alert counts room
  again, now one function); heavy actions (re-render all, check and repair,
  rebuild indexes) go through a confirmation page (`GET
  /admin/maintenance/{action}/`) behind a credential check within
  `recheck::CHANGE_MINUTES` (the g2a window for security changes), and the
  POST checks it again; then one at a time plus a cooldown per action.
- **One at a time and cooldowns:** `Jobs::enqueue_once` locks the kind's
  row in `engine_job_once` (migration `jobs/0002_once`), refuses while its
  last job is queued or running (409) or until the cooldown since it was
  queued has passed (429), and queues the job in the caller's transaction,
  with the audit entry (`maintenance`, object `site/<action>`). A keyed
  table, not a scan of `engine_jobs` (which holds every email). Cooldowns:
  30 min for the heavy three, 5 min for clearing caches, 2 min for a
  re-render by tag. Two attempts, then dead (the usual operator alert).
- **Actions:** re-render all (`Publisher::rebuild_all`, as `engine
  rebuild`) or by tag (1 to 20 cache tags, parsed as `CacheTag`); check and
  repair (`Publisher::verify(true)`: every row of the tag index against the
  file, `PublishTarget::check` = SHA-256 of the bytes plus the compressed
  copies' freshness; missing or damaged pages are rendered and written
  even where the index holds their hash); rebuild indexes (search
  `reindex_all`, then `Publisher::rebuild_index`: every route rendered,
  tags and hashes recorded afresh, a file written only where its bytes
  differ); clear caches (`Publisher::clear_caches`: an event that drops the
  fragment cache and resets live regions, and purges nothing at the CDN).
- **Not checked:** a bucket target can't read its objects back cheaply;
  its files count as "not readable on this target" and are left alone.
  (Part 2 checks them; see below.)
- **Rejected:** running small actions in the request (one code path, and a
  big site's "small" action is not); a cooldown read from `engine_jobs`
  (a scan, and two requests at once would both pass); the 4-hour publish
  re-check window for heavy actions (they are integrity actions, like
  security changes).

### Site maintenance page, part 2: dead-letter retry, CDN purge by tag, bucket check, run counts (D039) (v0.1.1, 2026-12-13)

- **Same guards:** both new actions are entries of `ACTIONS` and go through
  part 1's guards (role, shedding, watermark, one at a time, cooldown,
  audit in the job's transaction). The retry is heavy (passkey re-check
  and confirmation), 5-minute cooldown; the purge is light, 2 minutes.
- **Retry dead jobs of a kind:** the page lists the dead jobs by kind
  (`Jobs::matching(Bulk::Retry)`), never the page's own `maintenance.*`
  (retrying one would skip its guards). The confirmation page
  (`?kind=`) shows the count and carries a stamp of the set
  (`Jobs::dead_of_kind`, the Q20 pattern); the POST compares it again and
  on a change shows the new count (409) instead of queuing. The job
  retries that kind's dead jobs up to the newest id the administrator saw
  (`Jobs::dead_ids`, then `Jobs::retry_many`): one that died after the
  confirmation is not theirs to retry. Dead `engine.webhook` jobs first
  have their failed deliveries opened again (`engine_webhooks::reopen`),
  or the job would skip them.
- **CDN purge by tag:** 1 to 20 cache tags (each at most 200 bytes, no
  control characters, parsed as `CacheTag`, so `hw:all` and `*` are
  refused), turned into keys by `CdnConfig::purge_keys` (each tag, its
  collection, the shortened lists) and sent by `engine_cdn::Purge`, which
  now holds the purger and its pacing for the whole process, so the
  publish purges and this one keep the purger's interval between them.
  The audit entry keeps the tags `escape_default`-escaped (an item id may
  hold quotes). Offered only where the server has a purger and a
  publisher. No "purge everything" (v0.1.7 brings the fake CDNs for it).
- **Bucket check:** `S3Target::put` writes `x-amz-meta-sha256` (the
  page's SHA-256) on the page and its compressed copies; `check` is a HEAD
  per object, compared with the recorded hash, plus the local mirror's own
  check (a damaged mirror is rewritten with the bucket). An object without
  the header (`engine build --sync`) is compared by ETag with the MD5 of
  the mirror's bytes once those match the hash; an ETag that is no MD5
  (multipart, SSE-KMS) stays "not readable". Rejected: downloading every
  object (cost and egress), a stored MD5 per page (a second hash column
  for one target).
- **Run counts:** a maintenance job that succeeds records its counts on
  its `engine_job_once` row (`ok_at`, `ok_summary`, migration
  `jobs/0003_once_summary`; `Jobs::once_summary`): files checked,
  repaired, not readable; pages re-rendered (written or unchanged),
  removed; documents indexed; jobs retried; tags purged. A failed run
  records nothing, so the card shows the last successful one. A failure
  to record is logged, never a reason to run the job again.

## v0.1.1 test databases (roadmap item 14)

### Test databases on a shared server (Q44, v0.1.1, 2026-12-13)
- **Problem:** two full `cargo test --workspace` runs at once against
  `wrought-test-postgres` failed at setup (`engine-media` `partial`:
  "connecting to test database … pool timed out while waiting for an open
  connection"; `engine-mail` `smtp`: "the database is unavailable") and
  passed alone. Names did not collide and connections peaked at 44 of
  300. The server log showed the cause: every test's `DROP DATABASE`
  forces an immediate checkpoint, and with fsync on, one took 9 s (4.9 s
  of fsync) on a busy disk; new connections waited behind it past the
  pool's 10 s timeout.
- **Decision:** the test server runs without durability (`fsync`,
  `full_page_writes`, `synchronous_commit` off): in
  `deploy/compose.postgres.yml` for a new container, and by `ALTER SYSTEM`
  plus a reload in `start_postgres` for the running one (never a restart,
  the container stays up). The data is throwaway. Benchmarks that use the
  same server (`check-speed`, `check-memory`) now see a server that does
  not wait on the disk, which is what they measure the engine against
  anyway.
- **Names:** every server-wide name a test makes is
  `wrought_test_<pid>_…` (`engine_db::testing::server_name`); the roles
  and containment tests used `wrought_test_<word>_<pid>`, which the old
  shell sweep read as a dead pid and dropped under a live run. The sweep
  moved into `TestDb::create` (once per test binary, databases then roles,
  only those whose pid has no `/proc` entry), replacing
  `drop_stale_test_databases` in `scripts/lib.sh`: one code path, and it
  also covers a plain `cargo test`.
- **Ports:** `fixed_port` (OIDC redirect URIs) claims its port with a lock
  file in the temporary folder, held while the test runs; two runs had
  both seen 31111 free and both bound it.
- **Budget:** 6 test databases per binary × about 11 connections = about
  70 per run; 300 holds three runs plus the check scripts
  (`engine_db::testing` module doc, docs "Testing").
- **Rejected:** reusing databases between tests to avoid the checkpoints
  (breaks "a fresh, empty database" and adds a reset path); retrying the
  connect in `TestDb::create` (hides the stall from setup, but the
  engine processes the tests start hit the same stall).

## v0.1.1 admin times and currency symbols (roadmap item 14)

### Engine times are formatted on the server (2026-12-13)

- **Cause:** the admin's "updated" times showed in English ("Dec 11,
  2026, 7:58 PM") whatever language the admin chose. The server already
  wrote them in the request's language and zone (the language layer's
  task-local scope reaches every render; `current_or_builtin()` was not
  at fault). TagAction 0.2.0, loaded on every engine page, then rewrote
  every `<time datetime="…T…Z">` in the browser with
  `Intl.DateTimeFormat(undefined, …)`: the browser's language and zone,
  no zone named.
- **Choice:** the engine's pages write `{{ when | time }}` (engine-auth's
  `Ui`), one filter giving `<time datetime="…" data-tagaction="off">`
  with the text of the `date` filter: the reader's chosen language, their
  account's or cookie's zone (else the site's), the zone named. Every
  `<time>` in the admin templates goes through it, including the ones
  that printed raw ISO text for TagAction to format. TagAction's other
  behaviours on the page are untouched (`data-tagaction="off"` is per
  element here).
- **Rejected:** patching the vendored TagAction (it would stop matching
  upstream 0.2.0); turning TagAction off for whole pages (tables and menus
  need it); keeping the client rewrite with the page's `lang` (it would
  still use the browser's zone, not the account's, and name none).
- **Currencies:** KES (Ksh), TZS (TSh), UGX (USh, no minor unit) and BDT
  (৳) join both currency tables (`i18n::data::currency` and
  engine-payments' `SYMBOLS`); minor units follow ISO 4217. The tables
  stay separate.

## v0.1.1 scale-out (roadmap item 14)

### Several engine nodes on one database (v0.1.1, 2026-12-14)
Spec v1.1, "Several engine nodes", "One publisher at a time" and the
health bullet of self-healing, brought forward: any number of `engine
serve` processes for one site share one PostgreSQL. Guide:
`docs/content/docs/scale-out.md`.
- **Leader lock, not a lock per publish.** `engine_db::leader`: a session
  `pg_try_advisory_lock(PUBLISH_KEY)` on a connection outside the pool,
  held for as long as the session lives. Advisory locks are local to a
  database and each site has its own, so a constant key is site-scoped. A
  lock per batch (`pg_advisory_lock` around each publish) would also
  serialise, but every node would still LISTEN, wake and read the change
  log for every change, and the scheduled maintenance runs would need a
  second mechanism. With a leader, followers hold one idle connection.
- **Losing the lease.** The leader pings its session every 2 s and stops
  publishing on the first failed check, before PostgreSQL may have
  released the lock (by this side's view never two leaders). The session
  sets `tcp_keepalives_*` and `tcp_user_timeout` so the server ends a
  vanished leader's session within about 11 s; a killed process's socket
  closes and frees the lock at once. Followers retry every 2 s. A new
  leader catches up from the shared cursor first.
- **The in-process mutex stays,** inside the lease: session advisory locks
  are re-entrant per session, so they can't serialise the listener and a
  maintenance job of the same process. `Publisher::lead()` takes the mutex
  and then checks the lease; publishing work without it fails with
  `NOT_LEADER`. Render on miss and asset writes don't need the lease
  (atomic, idempotent writes of the current render).
- **Publishes asked for on any node run on the leader through the queue.**
  `WorkerOptions::leader_kinds` (the Site maintenance page's kinds, D039):
  a follower's workers leave them in the queue; the leader claims them
  (`SKIP LOCKED`). Schedules were already safe across nodes (`FOR UPDATE
  SKIP LOCKED` on the schedule rows), so a scheduled run is queued once
  and runs on the leader once. Engine jobs of other kinds run on any node.
- **Fragment eviction on every node.** A hub with an eviction listens on
  `engine_realtime` for the life of the process, subscribers or not, and
  evicts everything whenever its session (re)opens. Cost: one idle
  connection per node. It rides the `realtime` feature (in `app`); a `cms`
  build without it is a single-node build or relies on the fragment TTL.
- **Liveness and readiness.** `/_engine/live` was taken (live-region
  streams), so liveness is `/_engine/alive` (no query); readiness is
  `/_engine/ready`: database up or asleep, or the published copy present;
  no pending migrations of this binary (re-checked at most every 10 s
  while pending); not draining. `/_engine/health` keeps its JSON.
  `ENGINE_DRAIN_SECONDS` (default 0, at most 60) keeps answering after
  SIGTERM with readiness failing, so a balancer leaves first; one node
  stops at once as before. `deploy/Caddyfile.nodes` balances on readiness.
- **Audit of process memory.** Made safe: publishing (lease), maintenance
  jobs (leader kinds), the fragment cache (NOTIFY, evict-all on
  reconnect). Per node, documented with the reason in the guide: API rate
  limits (the edge counts a shared limit later), the outage form limit
  (replayed against the database), unsaved visual-editor previews (keep
  the admin on one node), defence counters (bans are marker files the
  front door reads), redirects (reloaded from the shared file), the
  control room's pause lever and socket.
- **Not done:** `engine rebuild` doesn't take the lock; the control room's
  pause applies to one node; a shared rate limit; unsaved previews in the
  database; a `cms` build's cross-node eviction without `realtime`.

### Published output in generations (v0.1.1, 2026-12-14)
Spec v1.1, "Published output goes to shared or replicated storage with the
same atomic swap" and "zero-downtime deploys". Guide:
`docs/content/docs/scale-out.md`.
- **A link switched by rename, not a folder swapped.** The old build
  removed `public/` and renamed the staging folder in: a moment with no
  output, and on a shared folder another node could see it. Now `public`
  is a relative symlink to `.public.gen/<n>/`; `rename(2)` of a new link
  over it is one step on a local disk and on NFS alike. A plain folder
  from before becomes a generation at the next build (one rename-gap,
  once). `engine_core::generations`.
- **Builds make generations; publishes between them don't.** Copying or
  linking the whole tree for each edit would make a one-page publish cost
  O(site); per-file atomic renames into the current generation stay as on
  one node. Builds hard-link files whose bytes didn't change (and their
  compressed copies) from the previous generation, so a generation costs
  disk for what changed only, and an unchanged build writes almost
  nothing. Safe because published files are only ever replaced by rename.
- **Nodes follow the link, they don't pin it.** The server used to
  canonicalise its root once. `generations::Root` re-resolves the link at
  most once a second (one `realpath`, amortised over every request in that
  second) and at once on the leader's `NOTIFY engine_realtime,
  '!generation'`, heard by the always-on realtime listener. A node a
  second behind serves the previous generation, which is why at least two
  are kept.
- **The floor is asked before anything is made.** A build asks
  `storage::admit` before it creates its staging folder, before each
  hard link and the manifest, and `generations::swap_in` asks once before
  it makes the store folder or the link. A full disk is then refused as
  "storage floor reached" with nothing created (D033), never as the
  system's ENOSPC part-way; a refused swap removes the finished staging
  folder and leaves the published generation. Host run 49309613056 caught
  the staging folder made first.
- **Clearing:** `ENGINE_KEEP_GENERATIONS` (default 3, minimum 2) after each
  swap; past the disk watermark (`storage::Room::past_watermark`) only the
  current and previous ones. The current one is never removed.
- **A bucket has no folders to switch** (the CDN serves its objects
  directly). `engine build` uploads new and changed objects, then writes
  `.engine-current.json` (the manifest's SHA-256) as the commit point,
  then deletes what the build dropped. Generation-prefixed keys would need
  a CDN function to follow a pointer: not worth it before multi-region.
- **Draining gives up the lock first.** `engine serve` releases the
  publish lock when draining begins (`host::wait_drain`), not when the
  server stops: another node publishes during the drain. A batch already
  running finishes; its file writes are atomic renders of the same state,
  and the new leader catches up from the shared cursor, so the overlap is
  at worst a page written twice.
- **Expand and contract for migrations.** `engine_db::migrate::lint` flags
  dropping tables, views, types, functions or columns, renames, type
  changes, `SET NOT NULL`, required columns without a default and
  `TRUNCATE` (comments, strings and dollar-quoted bodies ignored; the down
  part skipped). A later release's contract step carries `-- migrate:contract`.
  `scripts/check-rolling.sh` lints migrations added since the merge-base,
  builds the merge-base binary (from `git archive`, its own target folder)
  and runs its smoke test (pages published and rendered per request, an edit published) against the
  new schema. An old binary ignores migrations it doesn't know, so that
  part needed no change.
- **The kill-a-node check** (`scripts/check-nodes.sh`, host job `nodes`):
  two nodes behind `deploy/Caddyfile.nodes` (now `NODES_LISTEN`), wrk load
  on published and per-request pages; SIGKILL of the leader, an edit
  published by the other node, a restart, a generation switch under load,
  a drain, and no failed published request. In the host workflow the nodes
  run in `hammerwright-sites.slice` under the D042 ceiling of a site's
  units, and any OOM kill there fails it. Caddy serves published files from
  the shared folder itself, so published pages never depended on a node;
  the check proves that the switch and the handover keep it so. Since
  2026-12-16 it covers both halves of the v1.1 acceptance "one engine
  node and then the primary database are killed": see "The failover
  drill" under "Database resilience".
- **Not done:** (`engine rebuild` takes the lock since 2026-12-15, see
  "PgBouncer transaction mode needs 1.21+"); per-node metrics of the
  generation served. (Edits in the check go through a signed-in editor's
  admin since 2026-12-16.)


### Database resilience (v0.1.1, 2026-12-14)
Spec v1.1, "Database resilience", engine side. Guide:
`docs/content/docs/scale-out.md` ("The database: failover, replicas and
poolers"). Code: `engine_db::failover`.
- **The engine follows a failover; it never makes one.** sqlx takes one
  host, so a multi-host `url` is split per host (`config::hosts`) and a
  `Target` keeps which is current. Connecting tries the current host,
  then the others; with `target_session_attrs=read-write` a host in
  recovery is passed over. A new primary is switched into every pool made
  from the target (`Pool::set_connect_options`), and a connection opened
  before the switch is dropped at checkout (its age against the switch
  time) instead of being probed: a demoted primary still answers a ping.
  The search runs where a connection is made anyway (the health probe
  after a failed query, the publish lock's 2 s check), so there is no
  extra poller. `25006` (a write on a just-demoted primary) counts as
  "didn't run" and is retried on the new one. Promotion stays with
  Patroni or the operator (Ingotyard waits for v0.1.4/v0.1.5).
- **Replica reads are scoped by the render's pin, not by passing another
  pool.** Stores keep the one `Db`; `Db::pinned_read` marks the render's
  thread-local pin with a replica, and a statement on that `Db`, or on a
  connection held from it, checks out from the replica while it is
  `health::replica_safe` (a read without row locks, advisory locks,
  `set_config`). The first statement that may write moves the rest of the
  render to the primary. Transactions always use the primary. Only
  signed-out request-rendered pages use it: a signed-in editor never
  reads their own edit from a lagging replica, and sessions and auth never
  touch one. Without `replica_urls` the pin has no replica and the path is
  the one from before (one extra `Option` check per statement).
- **Lag guard:** each replica is asked once a second, from one task; lag
  is zero when it has replayed all it received (an idle primary would
  otherwise look behind), else the age of the last replayed transaction.
  Over `replica_max_lag` (default 5 s) or no answer: left out until a
  check passes. A read that fails on a replica is run again on the primary.
- **PgBouncer transaction mode keeps prepared statements.** The spec asked
  for none at session level. Turning sqlx's statement cache off doesn't
  help: sqlx then uses the unnamed statement with a Sync between Parse and
  Bind, which transaction pooling may split across server connections;
  and re-parsing every statement costs throughput. So `pooler =
  "transaction"` requires PgBouncer 1.21+ with `max_prepared_statements`,
  which tracks protocol-level statements per server connection. The
  engine already sends no session `SET` through `url` (scope keys are
  `SET LOCAL`); `LISTEN` and the publish lock use `direct_url`. Doctor
  warns on a mismatch by port 6432 or a host named like a pooler; it
  can't ask PgBouncer its mode without its admin console.
- **Readiness when the database is ahead:** not for every unknown
  migration, since the previous release runs on the next one's expanded
  schema during a rolling deploy (see "Published output in generations").
  `engine_migrations` gains `contract` (set from `-- migrate:contract`),
  and `/_engine/ready` fails while an applied contract migration is one
  this binary doesn't know (read through `to_jsonb`, so an older table
  without the column still works). Checked at most every health interval.
- **Test:** `crates/engine-cli/tests/db_failover.rs` starts a primary and
  a `pg_basebackup -R` replica in containers of its own (removed on drop)
  and checks replica reads (replay paused: the older title), the lag
  guard, and a kill-and-promote after which the same process serves, takes
  the lock on the new primary and publishes.
- **The failover drill** (2026-12-16): `scripts/check-nodes.sh` runs its
  two nodes on a primary and a `pg_basebackup -R` replica of its own
  (containers `wrought-bench-nodes-pg1/pg2`, fixed loopback ports 24432/3)
  instead of a database on the shared test server, so one run covers both
  halves of the v1.1 acceptance: after the node kill, generation switch
  and drain, the primary is killed with SIGKILL under the same wrk load
  and the replica promoted with `pg_ctl promote` (the failover manager's
  step; nothing is done on the nodes). It passes when both nodes answer
  `/_engine/alive` at every 0.2 s probe from the kill on (D049), come back
  ready, the lock is taken again (an advisory lock held on the new
  primary), an edit saved through node B's admin is published, and no
  published request failed with the load still running at the end. Edits
  are saved by a signed-in **editor** (password sign-in turned on for the
  check), not an administrator: an administrator's account needs a
  passkey before the admin opens (D008), which curl can't give; the save
  path is the same. One script, not a second one beside it: the database
  half needs the nodes' state the first half leaves (a restarted leader, a
  drained follower), and one wrk run must span both kills.
- **A demand asks again while down** (2026-12-17, the drill red on
  v0.1.2-editorial): after the kill a node is marked down and only the
  background watcher probed (every 0.25–2 s), while `/_engine/ready` stays
  200 on the published copy. An editor's page that arrived after the lock
  was retaken but before that node's next probe got 503 ("reading session:
  the database is unavailable"), a race the check lost on host CI and in
  one of two local runs. Now `sql::usable` lets a demand (never `quietly`
  background work) ask itself (`Health::ask_again`): one caller per 250 ms
  probes, waiting at most 250 ms for a probe already running; every other
  caller still fails at once, so an outage costs no queueing. The up path
  is unchanged (one atomic load). Test:
  `health::tests::a_demand_finds_the_database_back_while_marked_down`.
- **Not done:** replica reads for the JSON API's anonymous GETs and the
  search page; read-your-writes across requests (a cookie with the last
  write's LSN). Doctor asks PgBouncer's admin console for its version and
  `max_prepared_statements` since 2026-12-15 (not `pool_mode`).


### PgBouncer transaction mode needs 1.21+ (v0.1.1, 2026-12-15)
Departs from the spec v1.1 wording ("Database resilience": no prepared
statements in transaction mode) on purpose; flagged for the owner's
review. Code: `engine_db::pooler`. Guide: `docs/content/docs/databases.md`
and `scale-out.md`; example `deploy/pgbouncer.ini`.
- **Prepared statements stay on with `pooler = "transaction"`**, never
  turned off (one code path). Off, sqlx sends the unnamed statement with a
  Sync between Parse and Bind, which transaction pooling may split across
  server connections, and re-parses every statement. So the requirement
  is PgBouncer 1.21 or later with `max_prepared_statements` above 0.
- **How it is checked:** a normal connection through PgBouncer can't
  tell (`SHOW` goes to the server), so `engine_db::pooler::check` opens
  one connection to the admin console (database `pgbouncer`, `url`'s host,
  port and user; simple protocol, no `extra_float_digits`) and reads
  `SHOW VERSION` and `max_prepared_statements` from `SHOW CONFIG`.
  `engine doctor` prints "NOT MET" with the reasons, or a warning that it
  can't tell (console unreachable, user not in `stats_users`), never a
  failure. `engine serve` runs the same check once, in a spawned task off
  the start path, and prints only "NOT MET" (most operators won't grant
  console access, and a start-up warning each time would be noise).
  `pool_mode` itself isn't checked: it may differ per database.
- **The example sets `ignore_startup_parameters = extra_float_digits`:**
  sqlx sends it at startup and PgBouncer refuses a parameter it doesn't
  know. Docs say so rather than the engine dropping it (floats are read
  in binary, but text casts in site SQL would change).
- **`engine rebuild` takes the publish lock** (`leader::try_take`, through
  `direct_url`) for as long as it runs, and refuses, naming the holder,
  while another process holds it (the follow-up from "Published output
  in generations"). It doesn't wait: a leading node holds it for its
  life. Test: `scale_out::rebuild_refuses_while_another_holds_the_publish_lock`.


### Backups: pg_basebackup and WAL archiving, driven by engine (v0.1.1, 2026-12-14)
Spec v1.1, "Backup and restore". Guide: `docs/content/docs/backups.md`.
Code: `crates/engine-cli/src/backup.rs`.
- **PostgreSQL's own tools, no third-party backup tool.** pgBackRest and
  WAL-G do more (parallel, delta, encryption) but are another program to
  install, configure and keep the same version on every host, with their
  own repository format. `pg_basebackup` ships with every server, and
  `archive_command`/`restore_command` are the documented hooks. The engine
  drives them: `engine backup run`, `wal-push` (archive), `wal-fetch`
  (restore), `prune`, `restore`. Reversible: the target layout is plain
  files and a JSON manifest, so another tool can take over.
- **Plain format, files stored by SHA-256.** `pg_basebackup -Fp -X
  stream` (not tar): each data file, media file and published file goes to
  `objects/aa/<sha256>` once, so an unchanged table segment, photo or page
  costs nothing in the next backup, and a folder target takes the base
  backup's files by rename. The manifest (`backups/<id>.json`, size and
  SHA-256 of every file, the start WAL segment, the time the backup became
  consistent) is written last as the commit point; a restore checks every
  file against it. A bucket upload above 32 MiB is a multipart upload,
  one part in memory at a time (`Bucket::put_file`); downloads stream.
- **Media and published output are as of the base backup**, not
  point-in-time: they are files, not WAL. The output can be rebuilt from
  the restored database; a media file uploaded after the base backup is in
  the next one. Restoring them continuously would need a change log of the
  media folder: not now.
- **The scheduled backup is a leader kind** (`maintenance.backup`, with
  the Site maintenance kinds of D039 in `WorkerOptions::leader_kinds`), so
  one node of several runs it; it is refused, logged and not retried, past
  the disk watermark of the output, the staging folder or a folder target.
  `pg_basebackup` runs under `nice -n 10`; `max_rate` limits its reads.
  A folder target takes a lock file so a backup and a prune never overlap;
  on a bucket the leader lock does.
- **Retention:** the newest backup, the newest of each of the last
  `keep_daily` days and `keep_weekly` ISO weeks; then objects no kept
  manifest lists and WAL older than the oldest kept start segment.
  Timeline history files stay.
- **Restore:** `recovery.signal`, `restore_command` running `engine backup
  wal-fetch`, `recovery_target_time`, `recovery_target_timeline =
  'latest'`, `recovery_target_action = 'promote'` and `archive_mode =
  'off'` (a restored copy must not archive into the original's WAL until
  the operator says so). The password of the database URL goes to
  `pg_basebackup` in `PGPASSWORD`, never on its command line.
- **No signing key in a backup:** only the data folder, the media folder
  and the current output generation are read; the cell's key is in the
  capsule store (D017) and the site key in the environment or its key
  file. `scripts/check-restore.sh` asserts neither appears in any backup
  file.
- **The check** runs a PostgreSQL of its own from the host's server
  binaries (archive_command must run the engine binary, which a
  `postgres` image's older C library can't), and recovers the restored
  folder in a fresh container with no network and only `/usr` (read-only)
  and the work folder from the host.
- **Not done:** control-room levers for backups, restoring into the cloud
  (beyond the stop line, D007), copies in other regions, encryption of
  backups at rest (spec v1.1 "Data protection"), media between base
  backups, a cache of file hashes (each backup reads the media and output
  once to hash them).

## v0.1.1 edge (roadmap item 14)

### Edge binary foundation (roadmap item 14, 2026-12-14)
- **Decision:** a new crate `engine-edge` builds `hammerwright-edge`, a
  separate process in front of the engine nodes, on hyper and tokio (the
  HTTP stack the engine already parses with, so edge and engine read a
  request the same way). It has no database client and does not link
  engine-core: the edge must keep serving and limiting while the engine
  or PostgreSQL is down, and a small binary with no feature crates starts
  fast. It is plain HTTP for now; Caddy keeps TLS in front of it until the
  edge takes over TLS and ACME later in v0.1.x.
- **Pipeline:** `[[rule]]` tables become stages that run in a fixed order,
  cheapest first: `limits` (connection cap, head size and count, URI
  length, body size), `sanity` (listed methods, origin-form paths without
  dot segments, NUL, backslash or broken percent-encoding), `ip` (deny,
  then allow), `rate_ip`, `rate_key`, then the proxy. The config must list
  them in that order (it is refused otherwise), so the file reads as the
  pipeline runs. The first refusal stops the request: a request refused
  by a cheap stage never spends a rate-limit token. The connection cap
  is enforced at accept, before a byte is read; the parser gets the head
  limits too (hyper's `max_buf_size`, `max_headers`, header read timeout
  against slow heads).
- **Fail open or closed:** each stage returns pass, refuse or *cannot
  decide* (counter store full or unavailable, no client address, a path
  that decodes to non-UTF-8, an unreadable `Content-Length`). Every rule
  must declare `fail = "open"` or `"closed"`; the stage carries it in code
  (`Stage::fail`) and the pipeline applies it to *cannot decide*. A rule
  without it makes `--check-config` and start-up fail, naming the rule.
  The example config closes the cheap checks and opens the rate limits,
  so a full store never takes a site down (the engine's own limits still
  apply behind the edge).
- **Rate limits in memory, behind `CounterStore`:** token buckets in a
  sharded, bounded map (`[listen] counters`, default 2^20). A bucket that
  has refilled to its burst equals no bucket, so a full shard drops those,
  at most once a second (a flood of new addresses can't make every request
  scan); if it is still full the store says `Full` and the rule's fail mode
  decides. Keys are a rule index plus a client network (IPv6 by
  `ipv6_prefix`, /64) or a per-process SipHash of a header value, so the
  edge never keeps API keys. Chunk 2's shared counters implement the same
  trait; sharing per-key buckets between nodes will need a cluster-wide
  hash key in place of the per-process one.
- **Client and forwarding:** the edge names the client with the engine's
  `Trust::client` rule, repeated in `engine_edge::net` (the edge doesn't
  link engine-core; the two must stay the same). It sends the node exactly
  one `X-Forwarded-For` entry, that client, after dropping the client's
  own and any `Forwarded`; the engine trusts the edge with
  `trusted_proxies = [edge]`, `proxy_hops = 1`, whatever stands in front
  of the edge. Appending instead would make the engine's hop count depend
  on whether Caddy is in front, and an untrusted client's forged entry
  could then sit at the counted place.
- **Proxy:** round robin over nodes that are healthy (last poll of
  `health_path`, default `/_engine/ready`, answered 2xx; a node starts
  healthy so a fresh edge serves at once) and not ejected (`eject_after`
  failures in a row: refused connection, 502-504, or a timeout on a
  request without a body, for `eject_ms`). What the client causes (a body
  cut off at `max_body_bytes` while streaming, which answers 413; a slow
  upload) never counts, or a client could eject healthy nodes. A bodiless GET, HEAD or OPTIONS that can't reach a node is
  tried once on another; a request with a body never is (it may have been
  consumed). The pooled hyper client keeps connections to the nodes.
  WebSocket upgrades are not proxied yet.
- **Checks:** unit tests per stage, for the order and for fail open and
  closed (with a store that always fails); an integration test with two
  fake nodes where one dies (every request still served, the dead one
  ejected and marked unhealthy); `scripts/check-edge.sh` floods a local
  edge (ci job `edge`).
- **Rejected:** Pingora (a proxy framework with no file server or HTTP/3
  server, both needed later); linking engine-core for `Trust` (pulls the
  templating and config stack into the edge); sorting rules into order
  silently (the file would not say what runs); a database or Valkey for
  counters (planning R5: in memory, shared between edge nodes later).

### Client unknown behind a proxy (security review, 2026-12-15)

The client rule (`engine_core::control::Trust::client`, repeated as
`engine_edge::net::Trust::client`) now reads:

- From a peer that is not a trusted proxy (or with `hops = 0`): the peer.
- From a trusted proxy: every `X-Forwarded-For` line, in order, is read as
  raw bytes and split on `,`. Only the rightmost `hops` entries are looked
  at; the client is the leftmost of them. Nothing to their left is decoded
  or parsed, so no byte the client wrote there can change the answer.
- If those entries are missing, too few, or not all addresses, the client
  is **unknown**. The proxy's own address is never used for the client.
  Before, any line that was not visible ASCII (even one the client added)
  made the rule fall back to the proxy's address, so the client was
  counted and filtered as the proxy.

What "unknown" does:

- Edge: `Head::client` is `None`. The IP rules and the per-network rate
  limit answer "cannot decide" and apply their `fail` mode. The edge then
  sends the engine no `X-Forwarded-For`, so the engine sees the client as
  unknown too.
- Engine gate (blocks, rate limit, "under attack" pass): the client is
  checked as `UNKNOWN_CLIENT` (0.0.0.0), so every unknown client shares
  one rate bucket and one pass and none is counted as the proxy. Blocks
  match it only through a network that covers 0.0.0.0. Without connection
  info (tests, in-process calls) the gate checks nothing, as before.
- Defense layer: marks the request `ClientUnknown`, so the `Client`
  extractor gives no address rather than the peer. Form and API rate
  limits then use their shared `"unknown"` key; sessions, devices and the
  audit log record no address; a probe or a wrong door bans nobody.
- Control listener: an unknown client is refused. The extra check that
  refused a client equal to the proxy is gone: it only guarded the old
  fallback.

Both copies run the same cases from `crates/engine-core/tests/forwarded_for.cases`.
The edge reads the file with `include_str!` rather than taking engine-core
as a dev-dependency: engine-core has no database client, but it would add
its C builds (Brotli, libdeflate) and the templating stack to every edge
test run.

### Rate-limit counts shared between front doors (roadmap item 14, 2026-12-15)
- **Decision:** `engine_edge::cluster::SharedStore` implements
  `CounterStore` for several doors in one cell (D003), still without
  PostgreSQL. Each door keeps its token buckets in its own `MemoryStore`,
  which also notes every token it lets through, in the same shard map under
  the same lock (so sharing adds no lock to a request). Every `interval_ms`
  (default 100) the door sends the notes to each peer in UDP datagrams of at
  most 1400 bytes; a peer spends the same tokens from its own buckets
  (`MemoryStore::debit`). The count a door checks is therefore its own plus
  the latest its peers reported: one global token bucket, seen up to one
  interval late.
- **Overshoot:** a steady client gets at most about
  `limit × (1 + peers × interval / window)` through per window
  (`window = burst / per_second`). A debit may take a bucket below zero
  (floor: minus the burst), so what the doors let through over the limit
  before the counts arrived is paid back. A burst sent at every door in
  one interval can pass once per door; documented.
- **Messages:** magic, a fingerprint of the rate rules (place, kind, rate,
  burst, header), the sender's bind address, an epoch (the sender's start
  time in ns), a sequence number, the send time (unix ms) and entries
  (rule, subject, tokens), then HMAC-SHA256 with the key from `key_file`
  (at least 32 bytes, refused unless mode 0600 or tighter, checked at start
  and by `--check-config`). The receiver checks, in order: shape, tag
  (constant-time), a listed sender (its own address is not listed, so a
  reflected message is dropped), the same rules, freshness
  (`max_age_ms`, default 5 s, both ways, so clocks must agree within it),
  then a 64-message replay window per sender epoch. A later epoch is a
  restarted peer; an earlier one is taken only after the current epoch has
  been silent for `max_age_ms`, when any message kept from before is stale.
  Every drop is counted by reason in the status.
- **UDP, no resend:** a lost datagram is a count the peer misses (it errs
  toward letting a request through, as the open rules already do). TCP
  would add a connection per peer, head-of-line blocking and reconnect
  logic for counts that are stale after one interval anyway. An interval
  sends at most 65,536 entries (about 1,150 datagrams per peer); beyond it,
  a flood of new subjects is counted locally only (`unsent_entries`).
- **Peer loss:** a peer not heard for `peer_timeout_ms` (default 1 s; every
  door sends at least one, possibly empty, datagram per interval) is lost.
  The store knows each rate rule's `fail` mode: closed rules then take
  `limit / doors` (rate and burst, burst at least 1), open rules keep the
  whole limit and count what they still hear. A door starts with its peers
  lost until it first hears them, so a closed rule is divided for the
  first interval after start.
- **Per-key hashes:** `rate_key` header values are hashed with SipHash-1-3
  (`siphasher`), keyed from HMAC(key, label) when clustered and from
  `/dev/urandom` otherwise. Every door then files a key under the same
  bucket and the edge still never keeps the key itself.
- **Status:** `[listen] status` (refused unless loopback) serves
  `/_edge/status` on its own listener: a separate listener, because behind
  Caddy every request on the main one comes from loopback. JSON only;
  read-only; the edge still never writes to the database and serves no
  admin pages.
- **Checks:** unit tests for the replay window, the divided limit, and
  tampered, re-signed stale, foreign-sender, own-reflected and other-rules
  datagrams; an integration test with three doors on loopback (a client
  spread over all three gets 44 to 46 of a global 45; a door killed
  mid-run shows lost, closed divided, open whole, the two left still
  sharing; the status endpoint over HTTP; the key file mode);
  `scripts/check-edge.sh` runs two real doors.
- **Rejected:** a consensus protocol or a leader (not needed for limits that
  may be a little loose, and it would stall on partition); gossiping
  absolute counts (deltas need no clock alignment between buckets); sharing
  across cells (out of scope); PostgreSQL or Valkey (R5).

### Edge in front of real engine nodes: readiness routes, liveness names (v0.1.1 acceptance, 2026-12-16)
- **Decision:** the edge routes on `health_path` (`/_engine/ready`) only.
  When a node fails that check, the edge also asks `alive_path`
  (`/_engine/alive`, D049) and records the node as `alive, not ready` or
  `down`. The state is logged when it changes and shown in `/_edge/status`
  (`nodes`). The liveness answer never routes and never ejects.
- **Why:** an operator (and the acceptance check) must tell a draining or
  migrating node from a dead one. A ready node answers 2xx to readiness,
  which already proves it is alive, so liveness is asked only on failure.
  The healthy path keeps one probe per node per interval.
- **Checks:** `tests/proxy.rs` puts a stand-in node that answers 503 on
  readiness and 200 on liveness next to a ready node and a dead address,
  and checks the three states and that only the ready node gets traffic.
  `scripts/check-edge.sh` now also runs two real `engine serve` nodes
  (cms preset, a database of its own) behind an edge. A node draining on
  SIGTERM (`ENGINE_DRAIN_SECONDS`) shows `alive, not ready` while the site
  keeps answering. With the other node killed, the edge answers 503 while
  the draining node still serves pages directly. Once the drained node
  exits, it shows `down`. ci's `edge` job gets a PostgreSQL service for it.
- **Rejected:** probing both paths every interval (twice the probes for no
  routing gain); routing on liveness when no node is ready (a draining or
  schema-behind node would serve; 503 is the honest answer).

## v0.1.1 acceptance (roadmap item 14)

### One acceptance run for v0.1.1 (2026-12-16)
- **Decision:** `scripts/check-acceptance-v011.sh` runs every item 14
  check in one go. That covers the capsule (`control::` and `control`
  tests, `check-control-room.sh`), site maintenance (`maintenance`,
  `maintenance_storage`, engine-admin `maintenance::`, `storage::`) and
  the PSI supervisor (`supervisor::`, `hostcmd::`, `check-slice.sh`). It
  also covers scale-out (`scale_out`, `db_failover`, `check-nodes.sh`,
  both kill halves, D050), backups (`backup::`, `check-restore.sh`), the
  edge (engine-edge tests, `check-edge.sh` with real nodes) and
  `check-features.sh`. It follows `check-acceptance-v010-prep.sh`: a test
  binary or filter that runs nothing, or a skip, fails (D015). Unlike
  that script, a failing step does not stop the run, and every failure is
  listed at the end.
- **In the host workflow:** the job `acceptance-v011` runs it with
  `--in-host`. It `needs:` `control-room`, `slice`, `nodes` and `restore`,
  and those scripts are printed as covered rather than run twice. The
  feature combinations are ci.yml's `features` job. The edge check runs
  in the job itself, since host.yml has no edge job.
- **Image tags:** `check-control-room.sh` and `check-speed.sh` build
  bench/loadgen under tags of their own (`wrought-bench-control-wrk`,
  `wrought-bench-speed-wrk`), as `check-nodes.sh` already did, and every
  time (cached). Before, they used `wrought-bench-loadgen` whenever an
  image of that name existed. On a bench host that name can belong to the
  proving ground's generator, which is a different image.
- **Rejected:** a single host job that runs every heavy check in turn.
  It would be slower than the parallel jobs and would repeat work that
  they already do on the same commit.

## v0.1.1 review gate (2026-12-16)

### The room's own files never widen what root does for it (D022, D025)

- **Context:** after `install` hands the state folder to
  `hammerwright-control`, everything in it is the room's to write. Root
  read three things from there: the site list (names into the sudoers
  drop-in, paths whose group the room joins) and, through the documented
  link, the door's `wg-quick` file, whose hook lines wg-quick runs as
  root.
- **Decision:** root treats the room's files as untrusted. Site names
  are checked on every load and again before the drop-in is written;
  the room joins a site folder's group only when it is the folder
  owner's own primary group (never root's, never a group a service
  owns a file in); `install` writes `/etc/wireguard/<iface>.conf`
  itself, root's and 0600, with the interface alone, rebuilt from
  checked values, and the room puts its peers into the kernel itself.
- **Rejected:** linking `/etc/wireguard/<iface>.conf` to the state file
  (the room's user could add a hook line); a fixed allow-list of group
  names (`hammerwright-*`), which would break hand-made site users.

### Backups stay private and outside what the site serves

- **Decision:** a folder target's directories are 0700 and its files
  0600, and a target or staging folder inside the output, the output's
  generations or the media folder is refused when the backup opens.
- **Rejected:** relying on `pg_basebackup`'s own file modes, which
  leave the manifests and copied media at the umask.

## v0.1.2 editorial at scale

### Configurable approvals grow the one-step workflow (spec v1.2, 2026-12-16)

- **Context:** the `workflow` feature had one step (draft, review,
  published). v1.2 asks for multi-step approvals per content type and
  section, with assignments, due dates, comments and notifications.
- **Decision:** the same feature and tables grow; there is no second
  implementation. `workflow/0002_steps` is expand-only (new tables,
  nullable or defaulted columns, a wider CHECK on the log's actions), so
  the previous release runs against it during a rolling deploy. A
  definition is per type and optional section (`''`, `path:<prefix>`,
  `term:<name>`; a section wins over the whole type). Items no definition
  covers, and items sent before one existed (`def_id` null), keep the
  one-step review unchanged. Quorum counts distinct approvers at the
  current step; the submitter never approves their own item. Moving on is
  guarded by `WHERE step = <current>`, so two approvals at once advance
  it once. The last step publishes through the versioned save and keeps
  the publish re-check (D020).
- **Decision:** steps name a role by exact name or one user. Only roles
  that do content work can be named: `editor` and roles made in the
  admin. The spec's list (editor, admin, super_admin) is narrowed because
  privileged roles hold no content rights (R14, D039): an admin or
  super-admin step could never be acted on. The CHECK refuses developer,
  admin and super_admin. Asked of the owner; reversible by widening the
  CHECK if privileged review is ever wanted.
- **Decision:** due-soon (24 hours before) and overdue notices come from
  the built-in schedule `engine.workflow.due` (every 15 minutes). The
  schedule row is locked by the node that enqueues it, and each notice's
  flag is set by the same `UPDATE … RETURNING` that picks it, so a notice
  goes out once per step even if two nodes run the job.
- **Decision:** workflow tables (definitions, steps, per-item state,
  approvals, comments, log) are cell-local editorial state, not federated
  site data (D040): they are not shared between sites or carried by
  content exchange.
- **Rejected:** a separate "approvals" feature beside `workflow` (two code
  paths); role ranks where a higher role meets a lower step (privileged
  roles have no content to review); a table of sent notices (two flags on
  the item's row do it without another table).

### Content releases: drafts published in one transaction (spec v1.2, 2026-12-17)

- **Context:** v1.2 asks for a set of changes across items, previewed as
  a whole site and published together at a set time.
- **Decision:** releases are part of the `workflow` feature (they need its
  approvals), not a feature of their own. `workflow/0003_releases` adds
  two tables (expand-only). A member records the draft version it
  publishes, the published version it replaces (from the revisions; for
  the rollback still to come) and the approved version. An item is in at
  most one open release: a unique index on members `WHERE open`, cleared
  when the release is published.
- **Replaced** by "Draft-over-live revisions" (D053) below: published
  items with a staged draft are members too. As first built:
- **Decision:** members are drafts. The content model keeps one row per
  item (draft or published), so a published page has no separate draft to
  stage; staging an edit to a live page needs a draft-over-live revision,
  which is not built yet (asked of the owner).
- **Decision:** "cleared its approval" means the member's draft is the one
  approved. The workflow's last approval of an item in an open release
  marks it approved for the release instead of publishing it. Items no
  workflow covers are cleared when someone who may publish their type
  adds them (the same right that would let them publish directly).
  "Changed since approval" is computed (the item's version moved past the
  member's), not stored, so no save path needs a hook.
- **Decision:** publishing uses the content store's new `Batch`: the same
  versioned save as `Store::update` (one code path; `update` now runs
  `update_in` in its own transaction), several in one transaction, with
  the after-hooks run once it commits. The release's row is claimed by an
  `UPDATE … WHERE state = ANY(…)` in that transaction, so a second
  publisher waits and then finds nothing to do: once across nodes even
  without the schedule's row lock. Any member failing (a version conflict
  when it was edited after approval) rolls everything back; the release is
  then marked `failed` with the reason, and stays open.
- **Decision:** one rebuild through the publish leader lock comes for
  free: the members' change rows commit together, and the leader's
  listener processes them as one batch. No extra trigger path.
- **Decision:** scheduling is the built-in schedule `engine.releases.due`
  every minute (precision one minute), not a job enqueued per release at
  its time: rescheduling and unscheduling are then a column update, and a
  time missed while every node was down is simply due at the next start
  (logged when more than two minutes late).
- **Decision:** the whole-site preview renders on request through the site
  renderer with a thread-local overlay snapshot in `ContentSite` (every
  item as stored, the members shown as published), the same in-memory
  snapshot a full build uses. Other renders on other threads never see it;
  the last two overlays are kept by key (release, member versions, newest
  change id) so following links does not re-read the site. Links to pages
  (`href` paths ending in `/`, on the origin or the public URL) are
  rewritten into the preview; assets, the admin and accounts are not.
  Queries the snapshot cannot answer (search) read published content.
- **Decision:** admins and super-admins see release items' titles and the
  preview, since they schedule and publish them; they still cannot edit
  content (D039). Editors build releases and cannot publish them.
- **Rejected:** copying drafts into release-owned rows (a second content
  path); publishing members one by one (not all or nothing); a per-release
  delayed job (rescheduling would need cancelling queued jobs); writing
  preview pages to a separate output directory (it could leak to a CDN or
  deploy and goes stale).

### Release rollback, scheduled unpublish and embargoes (spec v1.2, 2026-12-17)

- **Context:** v1.2 asks for releases rolled back together, scheduled
  unpublish and embargo, the embargo enforced below the UI.
- **Decision:** rollback is one `Batch` transaction (the same versioned
  save as every other path), claimed by `UPDATE … WHERE state =
  'published'`, so one rebuild and once only. A member with a recorded
  `live_version` gets that revision's fields back, published (the new
  `Batch::restore`, the same code as `Store::restore`); one without goes
  back to draft. "Edited since publishing" compares the item's version
  with the version the publish wrote (`published_version`, recorded from
  now on; draft version plus one for older releases). Edited members are
  listed and need an explicit confirmation. `rolled_back` is final: the
  publish claim never accepts it; "copy" makes a new draft release.
- **Decision:** embargoes are rows in a core content table,
  `engine_publish_holds` (item, source, until), checked by
  `update_in` whenever a save turns a draft into published. That is the
  one place every publish path passes (admin, API, CLI, workflow,
  releases, apps), so no lifecycle hook is needed (a hook can be missing
  when no lifecycle is attached). An embargoed release holds each member
  (`source = release:<id>`), kept in step by add, remove, delete and the
  embargo action in their transactions; the release's own publish claim
  also refuses before `embargo_until`. The check is one primary-key read,
  only on publishing saves.
- **Decision:** feeds, the sitemap and search follow published content,
  so refusing the publish covers them. Webhook events of a held item are
  still written in the save's transaction but their delivery job is
  delayed until the hold ends (the queue's delay), so nothing leaves
  early and nothing is lost. Lifting an embargo early does not hurry the
  events already held.
- **Decision:** scheduled unpublish (release `unpublish_at`, and
  `engine_item_unpublish` per item) runs in `engine.releases.due` after
  publishing, each claimed in its own transaction. A failed release
  unpublish clears the time and records why rather than retrying every
  minute. The state check gains `unpublished` (widening it is
  expand-only: older binaries never write it).
- **Decision:** per-item embargo and unpublish are set by whoever may
  publish the type (the right an embargo restricts); release embargo and
  unpublish by admins, like scheduling (D039); all after the publish
  re-check (D020) and audited.
- **Rejected:** a lifecycle before-hook for embargoes (optional, so not a
  guarantee); copying release embargoes into each item's own row (lifting
  one would lose the other); dropping held webhook events (an integration
  would miss them for good).


### Edge check: two doors held to a derived bound at a steady pace (v0.1.2 ci fix, 2026-12-17)
- **Context:** `scripts/check-edge.sh` flaked on the host runner in the
  two-door check (28 and 30 passed against `limit × 1.25 + 2`, about 27).
  The client sent 200 requests in about 0.1 s, so each door saw about ten
  requests per 20 ms sync round: the "burst at every door within one
  interval passes once per door" case the shared-counts decision already
  allows. The engine was right (debits go below zero, nothing reported is
  lost); the constant ignored sync lag.
- **Decision:** the client sends one request every `interval_ms` (a sleep
  after each request, so it never speeds up to catch up) and the check
  asserts `ok <= burst + per_second × elapsed + u`, where `u` is what one
  door can admit in `peer_timeout_ms + interval_ms` (the latest a peer
  still counted as up can report) at that pace: 9. It also asserts no peer
  was lost during the run (else the bound does not apply) and that two
  unshared doors (`2 × limit`) would exceed the bound by more than 10.
  Measured: shared 46 to 52 within one limit (excess -1 to 0, 64 runs idle
  and loaded); unshared 86 against a bound of 52.
- **Rejected:** widening the constant (no derivation holds at flood pace,
  where the bound reaches two bursts, about what unshared doors allow);
  retries.

### A step's one user holds a content role; a step naming one that does not falls to publishers (D052, v0.1.2, 2026-12-17)
- **Context:** owner answer to Q51 (D052): workflow steps never name
  admin, super-admin or developer, which hold no content rights (D039).
  Roles were already filtered; a step naming one user by email was not,
  so an admin's account could be saved. `may_act` never lets that account
  act (it cannot view content) and the reassign list was empty for a
  one-user step, so items stalled there.
- **Decision:** saving a definition refuses a step whose user holds none of
  the roles offered for steps (privilege none and not `is_admin`), with
  `admin-wf-error-user`; the form is the only writer of steps, so every
  saved or changed step passes the check. Builds without `roles` accept
  any active account (every account has every right there). Steps saved
  before the rule are flagged when definitions load (`Step::unfit`, one
  query that runs only when some step names a user, `roles` builds only):
  such a step has no people of its own, like one whose user was deleted,
  so it falls to those who may publish the type, its reassign list is
  theirs, and `/admin/workflows/` lists it as needing a new user. Admins
  keep the reassign right as built, without content rights.
- **Rejected:** a migration that clears such users (it would hide the
  admin's mistake instead of showing it, and a later role change can make
  an account unfit again, so the load-time flag is needed anyway); a
  database CHECK (a step cannot see the account's role).

### Translation status and language fallbacks (spec v1.2, 2026-12-17)
The translation workflow's first half, on top of v0.9's translation
groups (`engine-admin/src/translations.rs`, `engine_core::i18n::Locales`,
`engine-content/src/render.rs`).
- **One out-of-date rule, in Rust and in SQL.** `out_of_date` moved to
  `engine_content::store` (the edit panel and side-by-side page use it);
  the status page's counts use `TRANSLATION_STATE_SQL`, the same rule as a
  `CASE`, with a draft counted as draft before it is out of date. The
  default language's items are the sources; each is joined to its group's
  translation in every language in one statement per type (`unnest` of
  the languages, `GROUP BY` language and state), and the list is a second,
  filtered and paged one. No query per item or per language.
- **Content roles only (D039).** A type is on the page for an account
  that may view the whole type; types seen only through object grants
  are left out rather than filtered row by row (a later step can add the
  grant filter `ListQuery::granted` uses).
- **Fallback chains are followed through the languages they name**, depth
  first, the default language appended; a language met again on the way
  is a cycle. Unknown languages, the default language given a fallback,
  and a language naming itself are refused with the rest of `[i18n]`
  (the site is then served in its default language alone, as for any bad
  `[i18n]`). Unlisted languages fall back to the default language
  (reversible default).
- **Fallback pages are off by default** (`fallback_pages = false`: a
  missing translation stays `404`). On, a page in language L with slug s
  is the first chain language's published item with slug s, if L has no
  slug s of its own and the item's group has no published version nearer
  in L's chain (`Locales::shown_for`). The page keeps L's layout and
  `lang`, puts the content's language on `<main>`, sets `canonical` to the
  item's own page and has no versions, so no `hreflang` is printed on it
  or names it. It carries the `s:_fallback` tag, which both sitemaps
  (the build's and the publisher's, `SITEMAP_PAGES`) skip.
- **Fallback pages are real pages.** A build writes them from the
  published list (a set of each language's slugs, no extra query), a
  request route resolves them (one `get_in` per chain language on a
  miss, only when on), and a change to a group asks again every address
  its versions' slugs could have in the other languages
  (`fallback_paths`): each is a fallback page or no page, so a new
  translation removes the fallback it replaces. With fallbacks off none
  of this runs, so single-fallback-off sites read nothing more.

### XLIFF for translation vendors (spec v1.2, 2026-12-17)
The translation workflow's second half (`engine_content::xliff`,
`engine-admin/src/translation_files.rs`).
- **Ids, not extension attributes.** A `<file>` per item with id
  `<type>.<id>.v<source version>`, a `<unit>` per text or Markdown field
  with the field as its id. Every translation tool keeps ids; custom
  attributes are dropped by some. An existing translation is sent as the
  target. Blocks fields are not exported yet.
- **A pull parser with nothing expanded.** `quick-xml` (no DTD support at
  all): a `<!DOCTYPE>` or processing instruction refuses the file, only
  XML's five entities and character references are resolved, nesting,
  bytes and units are bounded (the machine's CSV import limits), inline
  codes the export never writes refuse it. Zips are read by a small
  reader of our own (stored or deflated, no zip64, bounded inflation and
  CRC-checked) rather than a zip crate, as export writes them.
- **Checked whole, then all or nothing.** The preview checks every unit
  against the site (unknown types, items, fields, rights refuse the
  file) and keeps the checked file in `engine_translation_imports` for
  that account, for a day, so a phone applies it without a second
  upload. The apply takes the row and saves everything in one content
  store `Batch`: `imp::create` became `create_in` (as `update` did) so
  `Batch::create` and `Batch::create_translation` share the one save
  path, and `Store::create_translation` is now that batch of one.
- **Stale units are flagged, not applied.** A unit whose recorded version
  is not the source's current version is left out unless the user ticks
  to include it; an item is marked up to date only when every unit of it
  in the file is translated and current.
- **"As a draft" means as the editor saves.** A missing translation is
  made as a draft. An existing published translation gets the new text
  in place and stays published, as an editor's save does: the content
  model has one row per item and no draft over a live page (see "Content
  releases"). Staging imports over live translations waits on that.
- **Markdown is not cleaned at import.** It is stored as the editor
  stores it, through the same validation, and every Markdown field is
  rendered through the same `ammonia` sanitiser (`sanitize`), so there is
  one cleaning path, at render.
- **Content roles only (D039, D052).** Role rights on the type and fields;
  object grants are not consulted (as the status page). One audit row per
  import (`source = translations`), and the items' own rows share its
  batch id.


### Quality checks before publish: the rendered page, through the renderer (spec v1.2, 2026-12-17)
- **Context:** v1.2 asks for broken-link, alt-text, accessibility and SEO
  checks as gates in the workflow and on releases.
- **Decision:** one module, `engine_content::quality`, checks one page's
  HTML in a single pass (no tree, no new dependency): links, images and
  headings inside `<main>` (the editor's content; the theme's chrome is
  covered by `check-a11y`), title, description and `lang` from the whole
  page. The page is the draft rendered by the site's own templates as an
  anonymous visitor gets it, and each distinct internal path is resolved
  by the renderer's own router (`resolve_path`), so "exists" means what
  the site would serve, not a second routing rule. The renderer does it
  through `Preview::quality` (the CLI owns the renderer, as for the
  previews). An item alone is checked against the published site, no
  snapshot read; a release, or an item in an open release, against the
  release's whole-site overlay, keyed and kept as the preview's, so links
  between its drafts resolve and a check after a preview reads nothing.
- **Decision:** severities (block, warn) per check, stored on the workflow
  definition as `check=severity` pairs that differ from the defaults
  (`workflow/0005_quality`, a defaulted column; an unknown pair is
  ignored, so a newer definition read by an older release keeps
  defaults). Reversible default: broken internal links and missing alt
  text block, the rest warn. Types without a definition use the
  defaults. Setting a definition is the admins' as before; it is policy
  for a type, not a waiver of an item's block, and it is audited.
- **Decision:** gates. The workflow's last-step approval checks the item
  (a block refuses it; warnings need the approver's reason, and the last
  step already needs the right to publish; the reason and findings go to
  the audit log). Release publish checks the whole site before claiming
  the release: a block marks it failed with the findings (`last_error`),
  and a due release so held is not retried every minute and its owners
  (creator, scheduler) get `release_held`. Warnings do not stop a
  release: admins publish releases and hold no content rights (D039,
  D052), and each member's warnings were accepted with a reason at its
  last approval; they are noted in the publish's audit row. Nobody
  waives a block.
- **Decision:** a job worker checks due releases through the server's
  renderer, handed to it once built (`preview::Slot`). `engine jobs work`
  has no renderer, so it leaves due releases (logged) for a server's
  worker rather than publishing unchecked.
- **Rejected:** checking the stored fields instead of the page (would
  miss what templates add and need a second routing rule for links);
  fetching external links (an outside call on every publish, slow and
  flaky); warnings that hold scheduled releases (nobody who may override
  is there at the time); a renderer built in `engine jobs work` for now
  (a follow-up).

### Environment bundles: configuration and content between a site's copies (spec v1.2, 2026-12-17)

- **Context:** v1.2 asks for content and configuration moved between
  development, staging and production in a controlled way, without one
  copy reading another's database (D012) and without secrets leaving a
  site (D001).
- **Decision:** one versioned bundle format (`hammerwright-bundle`,
  version 1): a zip with `manifest.json` naming the source's applied
  migrations and a SHA-256 per entry. Three parts with D039's split:
  build (types, components, templates, forms and `static/css` files, the
  `[ui]` tables of `site.toml`, forms made in the admin; developer, admin,
  super-admin), configuration (flags, hand-made redirects, workflow
  definitions; admin, super-admin) and content (chosen items or a
  release's, with translations; create and edit rights on each type). The
  same code serves `engine env export|import` and `/admin/environments/`
  (`engine_admin::environments`); no second path.
- **Decision:** never carried, refused on import: names such as secrets,
  users, sessions, audit, submissions, key and certificate files,
  secret-like keys in configuration JSON, and values for fields the
  target's type marks `sensitive` (those are also left out of exports).
  A workflow step naming one account is carried as "one account"; the
  target keeps its own account at that step.
- **Decision:** an import refuses a target missing any of the source's
  migrations, then applies the whole diff in one content-store Batch.
  Site files are staged next to their place and renamed in after the
  commit (files are not transactional; a failed commit removes them).
  Media files are added through the library before the transaction; one
  left behind by a failed import is swept as an orphan. Content lands as
  drafts (a release bundle as a new draft release), never published, so
  the quality gates and workflow apply. An item edited on the target after
  the bundle's copy wins unless `--overwrite`; a published target item is
  never changed (the engine has no draft over a published item, and
  making it a draft would take it offline): it is listed as conflicting.
  Workflow definitions only on the target are kept, not removed (items
  may be in review under them).
- **Decision:** relations travel by slug; media by hash. The library
  re-encodes what it takes, so its own hash differs between sites: an
  imported file records the source's hash as its `upload_id`
  (`bundle:<sha256>`), which is its identity in later diffs and imports.
- **Decision:** the zip reader and writer are ours (deflate through
  `flate2`, checksums through `crc32fast`, both already in the tree): a
  bundle is a handful of in-memory entries, and the reader refuses
  encryption, zip64, unsafe paths, repeated paths, and entries that
  inflate past their stated size, within limits sized from the machine's
  CSV import limit. Checked bundles wait for the admin's apply in
  `engine_bundle_imports` (`content/0007_bundle_imports`, expand-only, a
  day, the uploading account only, once).
- **Reversible:** the format is versioned; a later version can add parts
  (terms, media without items) and the reader refuses versions it does
  not know.
- **The bulk bar is sticky only once a row is ticked** (`kit.css`, changes
  the phone-first kit's always-sticky bar): on a phone it is about 255 px
  tall and covered the controls of the cards under it on arrival, so whether
  axe's `target-size` passed depended on the fonts and on how many lines the
  menu takes (one more menu entry failed it). A 24 px checkbox was tried and
  only moved the overlap to other controls. CSS `:has()`, no script; without
  `:has()` the bar stays at the end of the list. `phone-check.mjs` holds both
  states.

### Draft-over-live revisions, part 1: the model, preview, releases (D053, v0.1.2, 2026-12-18)

- **Context:** releases and reviews could only stage items that were not
  live; an edit to a published page went live when saved.
- **Decision:** a published item's draft is one row in its own table,
  `engine_staged_drafts` (`content/0008_staged_drafts`), not a second
  content row or a status. The `content_<type>` row stays the only thing
  public reads see, so they gain no query and no condition, and no reader
  can forget to filter. Cell-local, never synced (D040).
- **Decision:** it holds every field as save input, so it stands alone if
  the live row changes. Its version comes from a sequence and is never
  reused: an approval of a discarded draft cannot match a later one.
  Versions of drafts and rows count separately, so release members and
  reviews record which they are about (`workflow/0006_staged`).
- **Decision:** publishing is `update_in` with the fields that differ,
  then the staged row is deleted, in one transaction. It is an `update`
  to hooks and webhooks (the page was live already), but runs the embargo
  check, which an ordinary edit of a live page does not. Staging and
  discarding write an audit row and run no sinks and no hooks (hooks run
  at publish); fields, checks, relations, uniqueness and slug are already
  checked when staging, so the author sees the errors.
- **Decision:** the draft records the live version it was made from. If
  that moved, publishing is a conflict until the draft is saved again
  naming the new version. No automatic merge.
- **Decision:** `Working::draft()` names the one draft that counts (the
  staged one over a live page, else the row); review, quality checks,
  preview and releases all use it. An item unpublished meanwhile keeps
  its staged draft, which the edit page offers; releases and reviews then
  see the row.
- **Decision:** a release rollback restores the slug as well as the
  fields (a staged draft may move a live page; before, the old content
  came back at the new address). It fails as a whole if the old slug was
  taken since. Copying a rolled-back release stages what it had published
  over the pages it replaced, unless a newer staged draft is there.
- **Rejected:** a draft flag or extra rows in the content tables (every
  public query would need a filter); drafts as unpublished revisions
  (revisions are append-only history, one per live version).
- **Part 2** (below) moved every other save path onto it.

### Draft-over-live revisions, part 2: every save stages (D053, D054, v0.1.2, 2026-12-18)

- **Decision:** one rule in one place, `Store::save` (`Batch::save`): a
  draft is saved in place; over a published item the change is staged;
  only a status in the change reaches the live page. `published` publishes
  it with the draft staged already as one versioned save (one revision,
  one audit row, embargo check); `draft` unpublishes. The admin, API, CLI
  and imports all call it and decide only who may publish.
- **`Store::update` stays, in place,** for workflow approval, releases and
  rollback, and for a site's own Rust code, whose meaning does not change
  under it. It is documented as such.
- **Decision:** the versions of staged drafts start above 1,000,000,000
  (`content/0009_staged_versions`), so one number says which of the two a
  writer read. Before, both counted from 1: a save based on live version 3
  could have replaced a staged draft numbered 3 unseen. People are shown
  the small number. **Rejected:** a second version field in every form, API
  body and `If-Match`.
- **Default, reversible (API and CLI):** an update of a published item
  stages. `"status": "published"` in the API, or `--publish`, publishes in
  the same transaction, with the publish right. Answers say `staged`.
  Reversing it means passing `published` for callers that name no status.
- **Default, reversible (CSV):** `published` in a row's status column is
  not a publish request over a live item, because every export writes it;
  publish in bulk afterwards, or `content import --publish`.
- **Decision:** a save that changes nothing stages nothing, so importing
  an unedited export does not leave a draft over every page.
- **Decision:** unpublishing through a save makes the staged draft the
  item's own; the version that was live is in the history. A scheduled or
  release unpublish, where no one is asked, keeps the two apart as in
  part 1. Deleting names the staged draft's version, so one staged since
  the confirmation was opened is not lost unseen.
- **Decision:** lists show live values and say "with staged changes"; the
  edit forms open the staged draft. A translation's out-of-date state
  stays that of its live version.
- **Decision:** an environment import may stage over a published item
  under the rule it has for drafts: a newer edit here wins unless
  `--overwrite`. Its release takes the staged draft as the member.

### Content shared between sites: signed bundles through the control room (spec v1.2, D055, v0.1.2, 2026-12-27)

- **Context:** v1.2 asks for content shared between the sites of one
  install with local overrides. Each site has its own database, and no
  site may read another's (D012). The owner approved the model (Q54).
- **Decision:** the control room's process is the only thing that moves a
  bundle, and only over each site's own control socket. The library keeps
  its current bundle in its own database; the room fetches it, signs it
  into its spool (`share/` in its 0700 state folder) and hands it to each
  subscriber. The room never opens a file in a site's folder for this: a
  site could swap such a file for a link to another site's, which the room
  can read. Bytes are raw beside the JSON line and the room streams them,
  so its memory does not grow with a bundle.
- **Decision:** the cell keys of D017 are made here, by the room, on
  first use (`cells/<site>.json`, 0600). The path did not exist in code
  before. A site is held to the first cell id it reports and a cell to
  one site, or a site could have bundles signed as another's library.
- **Decision:** the signature covers a small envelope (library cell,
  organisation, sequence, SHA-256, length), with a kind so no other signed
  document of a cell passes as a share, not the zip. The subscriber checks
  it before it reads the bundle's bytes. The key and the organisation are
  pinned when an admin subscribes; a change of either needs an admin again.
- **Decision:** a bundle holds everything the library offers, not a
  delta. One missed is made good by the next, a withdrawn item is seen by
  its absence, and the spool keeps one file per library. It is made again
  only when the published versions of the offered types changed; a round
  on an unchanged library reads one index entry, and never wakes a
  sleeping database.
- **Decision:** the environments format and its one apply path
  (`environments::apply`, one transaction), with a planner of its own:
  the environments' rule "the newer edit wins" is about whole items, this
  one merges by field.
- **Decision:** a copy is an ordinary content row with a marker
  (`engine_share_items`: the library's values, the overridden fields, the
  conflicts), not a second kind of item. Public reads, search and feeds
  gain no query. "Read-only" is enforced in `Batch::save`, the one path of
  the admin, API, CLI and imports, by comparing the saved values (one
  index lookup a save), and shown in the forms through the account's field
  rights. `Store::update` stays free, as for D053: releases, rollback and
  a site's own code use it.
- **Decision:** an override is explicit. A difference nobody declared (a
  rolled-back release, a discarded draft) is not one, and the next update
  offers the library's value again, as a draft.
- **Default, reversible:** offering is to the whole organisation; the
  library does not approve each subscriber.
- **Default, reversible:** one item that is not valid on the subscriber
  refuses the whole bundle, as an environment import does. What can be
  told beforehand (no such type, field, language or related item) is left
  out with a note instead.
- **Rejected:** a spool folder the sites write to and read from (shared
  permissions between site users, and the link attack above); a
  read-only database role on the library (D012); sharing by cache or HTTP
  between sites (nothing to review, and a page would depend on another
  site being up).
- **Next:** shared components and themes; unsubscribe and detach.

## v0.1.2 backlog checks (2026-12-18)

### A "primary reachable" signal in the health detail, not in readiness

- **Context:** `/_engine/ready` stays 200 on the published copy while the
  database is down (D049), so a failover drill can't wait on it to learn
  that a node has found the new primary.
- **Decision:** `failover::Target` remembers what connecting last found:
  reached when a connection passes its `pg_is_in_recovery()` check, lost
  when no host does, a query's connection breaks or the publish lock's
  session fails. `/_engine/health`'s detail shows it as
  `database.primary_reachable` with `database.primary_losses`, under the
  detail's access rule. Reading it is two atomic loads; no check was added
  to any path. The counter is there because a failover can finish before
  the node notices the loss: the flag alone would read `true` on both
  sides of it.
- **`null` without `target_session_attrs=read-write`:** such a node never
  checks that its server takes writes, so it doesn't claim to know. When
  only `direct_url` asks for it (a pooler in front), that target answers.
- **Rejected:** changing readiness; a public endpoint; a write or a
  recovery check on each health request.

### Engine migrations without a down step fail a test

- **Decision:** `crates/engine-db/tests/migration_downs.rs` reads every
  `crates/*/migrations/**/*.sql` with the runner's parser and fails on one
  whose down step is missing or only comments. It runs with the workspace
  tests (ci job `test-postgres`) and needs no database. The migrations
  already released without one are a closed list in the test, which also
  fails when a listed file gains a down step or goes away.

### The edge's flood bound is a unit test

- **Decision:** a burst at two doors inside one sync round passes once per
  door and no more; after the doors exchange counts, neither lets anything
  in until the overshoot is paid back, and the total then equals one
  door's. The test passes its own instants and hands the datagrams over
  directly: no sleeps, no sockets.

## v0.1.2 asset library (roadmap item 15)

### Asset library: details, focal point, rights, usage (v0.1.2, 2026-12-27)

- **Sync format unchanged:** the new columns are part of the media record.
  The envelope carries a row's payload as JSON, so its version stays 1.
  `withdrawn_at`, the crops and the usage index are this cell's own.
- **Crops are made when a render first asks** for a ratio, not at upload:
  only the template knows the ratio, and most files are never cropped. The
  focal point is part of the file name, so a file still never changes and
  stays cacheable for a year; crops of an older point go a day after the
  move. Crops have their own table: writing one is no change of the record
  and re-renders nothing. One crop is decoded at a time, and 24 ratios per
  file bound a template that passes on a visitor's value.
- **Rejected:** CSS `object-position` (sends the pixels it hides; needs
  inline styles the policy forbids); cropping per request.
- **Expired rights are only flagged by default** (reversible): a wrong date
  must not take a picture off a site. `[media] withdraw_expired` moves the
  public folder to `withdrawn/`, so serving still asks no database, 410
  costs one look for a file that is missing anyway, and a front server that
  serves the folder itself stops too. Days are UTC.
- **Usage is written by a lifecycle sink** in the save's transaction, from
  the item's values before and after: every save path is covered, and a save
  that leaves its files alone costs no statement. A hash of the content
  types' fields says when to rebuild; the rebuild locks the index so no save
  falls between. **Rejected:** a trigger per content table (needs the field
  kinds in SQL, and a migration for each change of a type); reading the
  revisions (they would count old uses).
- **No foreign key** from usage to media: an item naming a deleted file must
  still save.

### Asset library: renditions, folders, search, bulk (v0.1.2, 2026-12-28)

- **One kind of crop:** a named rendition and `ratio="16:9"` are the same
  `Shape` in the same table and code. The key is a hash of the file's own
  SHA-256, the shape, the focal point, `widths` and `jpeg_quality`, and part
  of the file name (it replaces the focal point there; no release had that).
  So a changed setting gives new files too, and an address stays cacheable
  for a year. The crops table is created once, in `media/0006_library`, in
  its final shape: 0006 and 0007 are both unreleased, and a release's
  migrations may only add (see "Expand and contract").
- **Copies of older settings are kept** until the file is deleted. Published
  pages may still name them, and nothing says when the last one is rewritten.
- **The file's page makes missing renditions** as the browser loads their
  pictures, in a section that starts closed: an editor sees what a focal
  point does, and the page stays within its 100 KB otherwise.
- **The library has its own `tsvector`,** in the table, as the site search
  has. **Rejected:** rows in `engine_search`, which visitors query and which
  needs the `search` feature. Text search configuration `simple`: file names
  and credits are in no language; every word matches as a beginning.
- **Keywords are the tags:** a generated `tags` array beside the text an
  editor types, so there is one truth. **Rejected:** the taxonomy's terms,
  which are public and belong to content types.
- **Folders are places, not addresses:** no URL, page or right depends on one.
  They are records (D004). Changes of the tree take one advisory lock, so two
  moves can't make a circle; the tree (at most 1,000) is read whole.
- **Editors' notes write no page:** the change log now fires only for columns
  a page can show. Moving 5,000 files would have rendered every page using
  one of them.
- **"All that match" carries the number the editor saw.** The server matches
  again with the rows locked and refuses if the number differs. **Rejected:**
  a confirmation page as for jobs: the count is on the button's own form, and
  nothing here deletes.
- **Several files are a queue in the browser** over the same uploads, one at
  a time: the server holds one file in memory, and the checks, limits and
  origin are those of a single upload. The cookie also keeps a 40-bit hash
  per finished file (of name, size and date) so a reload doesn't send them
  twice. Without the script the form takes one file: several in one request
  would be held in memory together.

## v0.1.2 on one branch (2026-12-28)

### Asset usage follows staged drafts through a draft sink

- **Context:** the usage index hears of saves through the lifecycle's sinks,
  and a draft staged over a live page (D053) reaches no sink until it is
  published. A file only such a draft used looked unused and could be deleted.
- **Decision:** the lifecycle has a second, separate list, `draft_sink`,
  called in the transaction that stages, publishes, discards or deletes a
  staged draft. The index keeps those uses as rows of their own
  (`staged`), so publishing or discarding a draft never touches the live
  version's. Webhooks, search and rebuilds still hear nothing of a draft.
- **Existing sites:** the layout now names the drafts' table, so its
  signature changes and the next start builds the index anew.
- **Rejected:** telling the normal sinks about drafts (each would have to
  tell them apart, and one that forgets leaks unpublished text); searching the
  drafts' JSON whenever a file's page opens.

### Bundles carry what the library says about a file

- **Decision:** `content/media.json` has the title, caption, credit,
  keywords, rights and focal point, all optional, so older bundles import as
  before. They are set on files that are new to the target; a file it already
  has keeps its own. Folders stay behind: they are each site's own order.
- **Why:** without them a picture lost the last day of its rights on the way
  to production, and its crops moved to the centre.

### The browser checks open the editorial pages with something on them

- **Decision:** `editorial_config` and `editorial_seed` in `scripts/lib.sh`
  prepare the cms example once for `check-a11y.sh` and `check-phone.sh`: a
  second language (Arabic), a workflow with an item at its last step, a draft
  and a published release, a staged draft, an XLIFF file and two bundles.
  Both checks read the same two page lists, one per account.
- **Uploads:** a paths line `PATH >> upload:FILE >> SELECTOR` checks the page
  that answers a file, such as a bundle's diff.
- `/admin/schedule/<type>/<id>/` is in the editor's list only: an
  administrator without content rights gets a 403 there (D039).

## v0.1.2 acceptance (roadmap item 15)

### One acceptance run for v0.1.2 (2026-12-28)

- **Decision:** `scripts/check-acceptance-v012.sh` has a step per v1.2
  deliverable, made of the tests that already prove it, and
  `check-campaign.sh`. It keeps `check-acceptance-v011.sh`'s rules (D015,
  `--in-host`, every failure listed at the end) and adds one: a step that
  names tests fails when any of them is gone, not only when all are.
- **Side by side:** the test binaries are built first, then up to four steps
  run at once, each on databases of its own. Between the two the script runs
  `sync -f target`. A fresh build left 4.5 GB to write back, and the engines'
  fsyncs waited behind it for over a minute, so tests timed out on an
  otherwise idle machine. With the flush the same run passes.
- **The scenario that crosses features** is in `tests/campaign.rs`, so ci
  runs it too. While it waits for the set time it reads the public output
  first and the release's state second: output read before a "not published
  yet" must be the live version, whatever the machine's speed. No time bound
  is involved.
- **In the host workflow:** `acceptance-v012` `needs:` `browser-checks` and
  `containment`, whose scripts are printed as covered.

### A link to a redirected path is not broken

- **Decision:** the renderer, which tells the quality checks what resolves,
  asks the redirects table about a path that has no page. The checks
  themselves are unchanged. `301` and `302` resolve; `410 Gone` doesn't,
  since its visitor arrives nowhere. A database error fails the check as an
  error and is never reported as a broken link.
- **From the table, not the published file:** the file is written a moment
  after a redirect is saved. It is one indexed lookup, only for a link that
  has no page.

## v0.1.2 review gate (2026-12-28)

The record is `docs/security-reviews/2026-12-28-v0.1.2-editorial.md`.

### An approval is of one version of the draft

- **Context:** a stepped review kept its step and approvals when the draft
  was edited, so a last approver could publish text the earlier steps had
  not seen.
- **Decision:** a review records the draft version it is about
  (`workflow/0007_version`, expand-only). An edit sends it back to the
  first step without its approvals. The admin's save does that at once; a
  save by the API, command line or an import is noticed when the review is
  next opened, listed or decided, so no save path has to know the
  workflow. The approval's own statement names the version, so an edit
  between the page and the click counts for nothing.
- **Default, reversible:** any edit restarts all steps, also a reviewer's
  own correction. **Rejected:** keeping approvals for small changes (who
  says what is small), and freezing the draft during a review.

### A bundle goes through the admin's own checks

- **Decision:** the build part may replace the `[ui]` tables only: the
  resulting `site.toml` is parsed and must equal the old one in everything
  else. Redirects and form definitions pass the checks of their admin
  pages, and content the role's rights field by field. The difference
  shows an account only the parts it may read.
- **Decision:** a private file is carried as private. A configuration
  export with a secret-like key is refused, as its import already was.
- **Decision:** a share bundle leaves out a relation to an item that is not
  published: its slug is not another site's to know.

### A release publishes what its checks saw

- **Decision:** each member's version must be the one the quality checks
  read; one approved at another version meanwhile fails the release, which
  can be published again. Its drafts' titles, findings and preview are
  shown to admins and to accounts that may view the types in it.

## v0.1.3 supply chain (2026-12-18)

### A bill of materials with every release

- **Decision:** `scripts/release.sh` writes one CycloneDX 1.6 JSON file per
  archive (`<archive name>.cdx.json`) with `scripts/sbom.py`, a script over
  cargo's own output. The crates are those in the `compiler-artifact`
  messages of the release build itself, so the list is what was compiled.
  Whether a unit was written to the target's folder or the build machine's
  tells what is in the binary (`required`) from what only built it
  (`excluded`: build scripts, procedural macros, their dependencies).
- **Not only crates:** C code bundled in crates, with versions read from the
  compiled headers; zig's musl, libunwind and compiler-rt, which
  cargo-zigbuild links instead of rustup's copies; Rust's standard library
  and the crates in it; the files in `VENDOR.toml`; the npm packages that
  the bundler itself listed in `editor-licenses.txt`, with hashes from
  `package-lock.json`. A crate that compiles or links native code and is
  not in the script's table stops the build.
- **No false matches:** our own crates have a `pkg:github` address, not
  `pkg:cargo`, because they are not on crates.io. BoringSSL's code in
  `ring` has no version in the crate, so none is claimed.
- **Reproducible:** no timestamp and no serial number (both optional in
  CycloneDX), no local path, sorted. The file holds the SHA-256 of the
  `engine` binary it describes. It is in `SHA256SUMS`, which the ci job
  `reproducible` compares between two builds, and signed like an archive.
- **Check:** `scripts/check-sbom.py` runs at the end of every release.sh
  run. It validates against the official schema and compares the crates and
  their scope with `cargo tree`, which is a different source from the
  generator's. It then damages copies of a good SBOM and expects each to be
  refused. Its two pure Python wheels are pinned in
  `scripts/release-tools.sh`: fastjsonschema (BSD-3-Clause) and
  cyclonedx-python-lib (Apache-2.0, only for its schema files).
- **Rejected:** cargo-cyclonedx and similar generators (they read
  `cargo metadata`, whose features are unified over the workspace, and know
  nothing of C code, musl or the editor bundle, so a script was needed
  anyway); embedding the list in the binary (cargo-auditable: it makes the
  binary larger and covers crates only); a timestamp from
  `SOURCE_DATE_EPOCH` (it says nothing the tag doesn't).

## v0.1.3 identity (2026-12-28)

### Two pools and migration targets

Chunk 1 of the split in "Design: site and user databases, wrapped user
keys": the plumbing. No table has moved.

- **Decision:** `[database] users_url` and its owner, direct and replica URLs
  name a second database. `Databases` holds both configurations and `Pools`
  both pools; without `users_url`, `Pools::users()` is the site's pool, so
  callers have one code path. Half a configuration, or a `users_url` naming
  the site's own database, is an error, never a silent single database.
- **One pooler setting:** `pooler` and `replica_max_lag` hold for both, since
  a site has one server and one pooler in front of it. `users_direct_url` is
  separate because it names a database (D051).
- **Connections are divided, not doubled:** the users pool takes a quarter of
  `max_connections`, rounded up, and the site's pool the rest (4 is 3 + 1,
  32 is 24 + 8). Its queries will be short lookups by key. Idle anonymous
  memory of the cms preset: 5,292 KiB with one database, 5,468 KiB with
  two, budget 6,144 KiB (D024).
- **A target per migration:** `site` by default, `-- migrate:target users` in
  a file, `Migration::for_target` for one a crate embeds. The builder leaves
  the id and checksum alone, so an engine migration that is already applied
  can be retargeted without looking changed. Each database has its own
  `engine_migrations`.
- **Rollback is one history:** the applied migrations of both databases are
  merged by the time they were applied, and every step is checked before any
  runs. It isn't atomic across the two, because no transaction is. Rows the
  site's database recorded for the other set before a split are skipped.
- **The lint reads names:** a statement that names a table made only by the
  other set fails, because a one-database site would hide the mistake. It
  doesn't read function bodies or Rust steps. A unit test runs it over the
  embedded migrations.
- **Sleep:** the users pool has its own reachability, so an outage of one
  database is told from the other's. When the server sleeps both pools are
  marked asleep, and a demand on the users pool wakes it through the site's
  pool, so there is one wake command.
- **Readiness:** "the database is reachable" now means both. The exception
  for a node with published pages to answer from is unchanged.
- **Rejected:** a `users` field inside `Db` (every holder of the content pool
  could then reach accounts); a second connection limit (twice the
  connections by default, and one more thing to size); a separate migrations
  folder for users (it would break the site folder's single numbering).

### Accounts in the users database

Chunk 2 of the split. A new site with `users_url` has its accounts there;
nothing copies an existing site's yet (chunk 3).

- **Placement.** Users database: accounts, sessions, passkeys, recovery codes,
  setup links, TOTP, resets, verifications, sign-in rows, holds and events,
  the auth policy, door links and devices, notices, preferences, alerts, OIDC
  states and identities, roles, role requests, organisations, members,
  invitations, API tokens, `engine_outbox`. Site database: everything else,
  `engine_object_grants` included, because the content lists filter by it in
  SQL. Alerts are with the accounts because they share a shipped migration
  with the notices and only `Auth` reads them.
- **One code path.** One-database sites lose the foreign keys to accounts too
  and use the same outbox. Rejected: keeping the keys where they still work,
  which would leave the clean-up untested on most sites.
- **Shipped migrations never change; stand-ins on a split site.** Nine
  shipped migrations have foreign keys to `engine_users`, `engine_roles` or
  `engine_organisations`, which a split site's own database doesn't have.
  Each is marked in Rust (`Migration::with_account_refs`, no part of the
  checksum). `Pools::apply` tells the runner that the site is split, and in
  such a migration's one transaction the runner makes an empty stand-in for
  each of the three tables that is missing, runs the shipped SQL, drops the
  foreign keys to the stand-ins, then the stand-ins, without CASCADE. A
  table that was already there is left alone. With one database nothing is
  made, so a missing account table is still an error, and the new
  `*_user_refs` migrations drop the real keys. `lint_targets` lets a marked
  migration name the three tables in `REFERENCES` only. Rejected: editing
  the files and substituting the shipped checksum (done at first): it hides
  an edited migration from the runner, and `scripts/check-rolling.sh`
  refuses it; accepting several checksums, because an older binary would
  then refuse a new site's database; guessing a split from a missing table.
- **New users migrations say so in the file** (`-- migrate:target users`),
  embedded ones too: `engine migrate lint` and `scripts/check-rolling.sh`
  read the files, not the Rust list. Shipped ones get it from Rust alone.
- **`Target::Both`** for `records/0001_cell`: organisations are records and
  need its functions. The two databases are one cell, so `engine migrate`
  gives the users database the site's id. Each has its own clock.
- **What a foreign key's ON DELETE did** is declared on the column with
  `engine_user_ref(table, column, 'set null' | 'delete')`, stored as the
  column's comment. `engine_user_gone(id)` runs them. It is `SECURITY
  DEFINER`, as a foreign key's action is in effect, so it reaches rows under
  row-level security; it acts only on tables its owner owns, so a comment on
  the request role's temporary table does nothing. Rejected: a registry
  table (the request role can write rows, and the function runs as the
  owner); a list in Rust (a process built without a feature would skip that
  feature's tables).
- **The outbox.** `engine_outbox` in the users database takes audit entries in
  the change's transaction, and a trigger adds a notice when an account or a
  role is deleted, whoever deletes it. `Auth::relay_outbox` does each in the
  site's database, then removes the row. Audit rows carry the outbox row's
  random key under a unique index (`engine_audit.outbox_key`), so repeats and
  parallel relays add nothing; the clean-ups are idempotent. It runs after
  each change, at start and in the hourly clean-up. Rejected: a job in
  `engine_jobs` (it is in the other database, so queuing it has the same
  gap); a table of relayed ids (one more to prune, and serial ids repeat
  after a restore).
- **Organisations.** Row-level security holds in both databases:
  `organisations/0004_site_rows` makes the key functions and
  `engine_org_rows` in the site's. `Auth::in_organisation` checks membership
  in the users database and returns a transaction on the site's. The key
  from subscriptions to organisations is gone; nothing deletes an
  organisation, and what would must end its subscriptions first.
- **Tests in both modes.** `ENGINE_TEST_USERS_DATABASE=1` gives every `TestDb`
  a users database, so the same tests cover either kind of site.

### Moving a site's accounts

Chunk 3 of the split: `engine db split`, `unsplit` and `drop-old-accounts`
(`engine_db::accounts`).

- **Decision: one transaction on the site's database** takes the hold, reads
  the rows, compares and moves the old tables. The copy is committed in the
  users database before the comparison, the switch last. A crash before the
  switch's commit leaves the site as it was, with nothing to clean up; the next
  run replaces the copy. A marker table tells an unfinished copy from accounts
  someone made there, which only `--replace` overwrites.
- **The hold is a trigger and an advisory lock.** A statement trigger on each
  account table tries a shared lock and refuses with SQLSTATE `HWA01`; the
  command holds the lock exclusively. It reaches every node at once and ends
  with the command's session. Taking the lock waits for the writes under way.
  Rejected: a flag the nodes poll (a node may miss it, and a crash leaves it
  set); revoking rights (a one-login site owns its tables; a crash leaves them
  revoked); `LOCK TABLE` (writers would hang instead of getting an answer).
- **What visitors get.** `HWA01` answers 503 with `Retry-After` and a text that
  says accounts are being moved. "Last seen" and "last used" writes are skipped
  meanwhile, so signed-in users and tokens go on.
- **The old tables move to the schema `engine_accounts_before_split`**, without
  rights for the site's login. The site's database then looks like a new
  two-database site's, so later migrations have one case. A node still running
  with one database finds no account tables and answers 503: a stale copy never
  accepts a revoked session. With a single login for everything, that login
  owns the schema and could give itself the rights back; two logins close it.
- **Comparison:** row count and the sum of a 64-bit hash of each row's text, per
  table, plus the sequences. It finds accidents, not forgery.
- **Settings and place must agree.** `users_url` set with accounts in the site's
  database, or the reverse, stops the start and every command that uses the
  accounts. `engine migrate` only warns in the first case, where it makes empty
  tables.
- **`ENGINE_DATABASE_URL` replaces both of `site.toml`'s databases.** A new
  site's file names its own `compose.yml`'s two; overriding one alone would mix
  a production site with local accounts. It warns.
- **`engine new` uses one login for both local databases:** the container's own
  superuser, as before. Separate logins come from `engine migrate roles`, which
  the Ingotyard role uses. The second database is made by a Compose `configs`
  entry with inline content (Compose 2.23.1 or later).
- **Backups:** a base backup is the whole server, so both databases are restored
  to one moment. `engine backup run` compares the servers' system identifiers
  and refuses if they differ.
- **Checks with two databases:** check-nodes (the primary killed under load),
  db_failover, check-db-outage, check-restore and check-memory. check-rolling
  runs the old and new release on one database, then splits the site and runs
  the new one on two.
- **Idle memory** (check-memory, cms preset, D024): 5,800 to 6,028 KiB with two
  databases over four runs, 5,640 to 5,808 KiB with one over three; the budget
  is 6,144 KiB.

### Sealed account fields

Envelope encryption, chunk 1 of 2: the key hierarchy, its sources, rotation,
and the fields nothing searches on. `engine_lifecycle::{userkeys, keysource}`
and `engine_auth::keys`.

- **This is encryption at rest, held by the server.** It protects a copy of the
  database, not against the engine's own process. "Design: site and user
  databases, wrapped user keys" also has private fields only the user's own
  factors unlock. That needs a signed-in user, and these fields are written
  while signing in. The table has one wrap per account; more kinds of wrap
  would be another table.
- **Hierarchy.** A random 256-bit data key per account in `engine_user_keys`,
  deleted with the account, wrapped by a key-encryption key. That is derived
  from the site key with its own label (`hammerwright user data keys v1`),
  never the `v1:` cipher key. Values are `v2:` + base64(nonce, ChaCha20-Poly1305
  ciphertext, tag) with `table.column:account` as associated data; the wrapped
  key's names the account too. `v1:` values are unchanged and still open.
- **`key_id` names what wrapped a key:** `local:` and 8 bytes of an HMAC of the
  key, or `transit:<mount>/<key>:v<n>`. So a rotation finds its rows with SQL,
  and a missing key can be named.
- **Sources** are one trait: wrap, unwrap, the current id. The site key comes
  from the environment, a file or a systemd credential, in that order. The
  external one is the transit engine (Vault, OpenBao), with batches and
  associated data. It keeps unwrapped keys for 5 minutes, so not every use
  is a request, and fails at once for 5 seconds after it was unreachable, so
  an outage doesn't add a time-out to every sign-in.
- **When the key can't be had, sign-in goes on** and the field is stored empty,
  with the reason in the log. Rejected: refusing sign-in, which would lock
  administrators out of the site during a key service's outage for fields
  that are only displayed; storing plain text and sealing later. A data key
  that is there but doesn't unwrap is never replaced. Chunk 2 must decide this
  again for the email address, which sign-in needs.
- **Changing the site key** needs the old one beside it
  (`ENGINE_SECRET_KEY_PREVIOUS`), and `engine keys rotate` seals TOTP secrets
  and credentials again too. Without that the site wouldn't start on the new
  key alone. Rotation changes wraps, not data keys: a data key that leaked
  stays valid. Re-sealing with new data keys isn't built.
- **Batches.** Rotation and sealing commit per batch and write a row only if it
  is still as it was read, with `SKIP LOCKED`, so they never wait for or
  deadlock with a sign-in, and two runs do each row once. Progress is the data
  itself (`key_id`, the `v2:` prefix), so there is no progress table. Existing
  rows are sealed by the server in the background at each start, and by
  `engine keys seal`, not by the migration, which has no key.
- **A plain value that looks sealed** (a browser that calls itself `v2:...`) is
  stored empty on a site without a key.
- **The down step** empties sealed fields: without their data keys they are
  noise.
- **`reqwest` in `engine-lifecycle`** is behind its feature `user-keys`, which
  engine-auth turns on. Every preset with accounts had it already.

Every personal column in the users database. No SQL filters, joins or sorts on
the ones sealed now. "Plain" ones are protected by the separate database and
logins.

| Column | State | Reason |
| --- | --- | --- |
| `engine_sessions.ip`, `.user_agent` | sealed now | written at sign-in, never in a condition |
| `engine_known_devices.name` | sealed now | written only; devices are found by `device_hash` |
| `engine_oidc_identities.email` | sealed now | displayed; identities are found by issuer and subject |
| `engine_scim_users.external_id` | sealed, SHA-256 beside it | some providers send a user name; found by the hash |
| `engine_groups.name`, `.external_id` | plain | names of groups, not of people; compared and joined on |
| `engine_users.email`, `.name` | sealed in `email_sealed`, `name_sealed` | found by `engine_user_index`; see "Sealed addresses and names" |
| `engine_email_signins.email` | keyed hash | only counts wrong codes; lives minutes |
| `engine_org_invitations.email` | sealed in `email_sealed`, hash in `email_index` | there may be no account, so the index key's sealing key |
| `engine_auth_events.key`, `engine_auth_holds.key` | keyed hash of an address; networks plain | rate limits count by them; networks are masked and last a day or two |
| `engine_notices.data` | plain | holds a device's name, a network and the "not me" link; `jsonb`, which the batch sealer doesn't handle. A follow-up |
| `engine_passkeys.name` | plain | the user's own label, displayed only. A follow-up |
| `engine_users.totp_secret` | sealed (`v1:`, site key) | since v0.4 |
| `engine_users.password_hash`, every `*_hash` | plain | already one-way |
| `engine_users.locale`, `.time_zone` | plain | read for each page and mail; says little |
| `engine_users.active`, `.version`, `*_at` columns | plain | conditions and sorting |
| `engine_users.passkey_handle`, `engine_passkeys.credential_id`, `.public_key`, `.aaguid` | plain | random or public, looked up at sign-in |
| `engine_oidc_identities.issuer`, `.subject`, `.provider` | plain | the lookup key of a sign-in |
| `engine_oidc_states` | plain | random values that live minutes; no personal data |
| `engine_saml_attempts.answer` | sealed, key from a one-time ticket | waits minutes for the browser; the rest of the row is random |
| `engine_saml_assertions` | plain | the provider's random ids, until they expire |
| `engine_saml_entities` | plain | institutions' public metadata; nobody's personal data |
| `engine_auth_policy.changed_by`, `engine_outbox.body` | plain | the actor's name for the audit log, which is plain in the site's database; the outbox empties at once |
| `engine_alerts.subject`, `.detail` | plain | for operators, account ids mostly; belongs to no one account |
| `engine_door_devices.label` | plain | an administrator's label for a device, shown to all administrators |
| `engine_api_tokens.name`, `engine_organisations.name`, `engine_roles.label` | plain | labels of things, not of a person |
| `engine_user_roles`, `engine_role_requests`, `engine_org_members`, `engine_notify_prefs` | plain | ids and settings used in joins |

### Sealed addresses and names

Envelope encryption, chunk 2 of 2. `engine_lifecycle::addressindex`,
`engine_auth::sealing`, migrations `auth/0015` and `organisations/0005`.

- **Index key.** HMAC-SHA256 of the normalised address, under a key derived with
  its own label from a random secret in `engine_index_keys`, wrapped like a data
  key (under the negative of its id, so never an account's). Rejected: deriving
  it from the site key directly. Every change of the site key would then hash
  every address again, and a site whose keys are in a key service would need a
  site key as well. A process keeps the unwrapped key, so an outage of the key
  service stops lookups only on a node that starts during it.
- **A table, `engine_user_index`,** not a column: `hash` is its primary key,
  which keeps an address to one account, and an account has one row per index
  key. So a new key is filled in beside the old one and becomes current by
  changing one row, however many accounts there are.
- **One lookup.** `Auth::id_by_email` is the only way from an address to an
  account; what used to join on the address (password, recovery code, member)
  now asks by id, with id 0 when there is none, so the work is the same.
- **The switch is one row, `engine_account_sealing`.** Statements work before
  and after it. A trigger on `engine_users` and `engine_org_invitations` reads
  it `FOR SHARE`: before the switch it drops a sealed copy the previous release
  made stale, after it it refuses a plain address (SQLSTATE `HWA02`), so an old
  node fails instead of leaving one. The switch locks the row, looks for
  accounts without a sealed copy, and goes back to filling if there are any. That
  check reads every account once while account writes wait.
- **The previous release can't read a moved account.** The migration alone
  keeps it working (check-rolling); the move is a separate command for after the
  deploy. There is no list of nodes and their releases to check, so the command
  says so and the docs do.
- **An empty site with a key switches with its first account.** During a rolling
  deploy of a site without accounts, the old nodes can't register any more.
- **Going back:** the down step refuses while an address is sealed only, rather
  than empty it, because an account without its address is lost.
  `move-accounts --back` stores them plain first.
- **When a key can't be had** (chunk 1 left this open): an account's address reads
  as `account <id>`. Sessions, passkeys and providers go on; `User::address()`
  is an error, so nothing is mailed, counted or changed on a wrong address. New
  accounts are refused rather than stored plain.
- **No order by address or name.** Accounts are listed by id, a page at a time
  (`Auth::users_after`), and found by the whole address. Rejected: opening every
  account to sort them, which isn't bounded; an order-preserving or prefix index,
  which tells a reader of the database much of the address. An organisation's
  members are sorted by address in memory, as they were already read whole.
  A workflow step's people are found by reading accounts 200 at a time.
- **Limits and holds** use `email:` and the hash. While both forms or two index
  keys exist, a node counts all of them and writes one. A new index key carries
  over the counters of accounts; those of addresses without an account end.
- **CHECKs moved to code.** `valid_email`, `normalize_email` and `check_name`
  run on every write of an address or name; the CHECKs still guard plain values.
  A colon in an address is refused, so a plain one never looks sealed.
- **Still plain, outside the users database** (for the privacy and retention
  jobs): `engine_audit.actor` and its notes and changes, the mail log's
  recipient, job payloads (queued mail has the address, the name and the text),
  form submissions, donors' addresses, inbound mail and its suppression list, and
  the server's log where a message to an address fails. In the users database: `engine_outbox`
  until it is relayed (at once, normally), `engine_auth_policy.changed_by`.

### A provider's sign-in to a privileged account also needs its passkey (D056, v0.1.3, 2026-12-29)

`Auth::provider_step`, `provider_web.rs`, migration `auth/0016`.

- **One rule for every protocol.** `Auth::provider_step` decides, and
  `begin_provider_session` starts what it allows; SAML is to call the same one.
  Super-admins, admins and developers get a half session (`Stage::Passkey`, ten
  minutes) and `/account/passkey-step/`, or no session when they have no passkey.
  `[auth] admin_passkeys` and the provider's `amr`/`acr` are not asked.
- **The half session is not signed in** to anything: `Auth::signed_in` takes only
  full ones, `checked_within` is false for it, and a stage this release doesn't
  know is no session. It can finish the step or sign out. Its challenge has a
  purpose of its own (`step`), so an answer is no re-check and no sign-in, nor
  the other way round.
- **A recovery code** counts against the account and the address, as at sign-in,
  and leads to the passkeys page to register a new passkey, as there.
- **A role given later.** `engine_sessions.proved` says whether a passkey,
  recovery code or setup link was used in the session (at its start or in a
  re-check). A full session without one is not valid while its account is
  privileged, whichever way it began (provider, password, emailed code). It is
  checked where the session is read, in the query that was there. Rejected:
  ending the sessions when the role changes. A sign-in that read the old role
  just before could still start one, and each way to change a role (the admin,
  the CLI, the choice after an upgrade) would have to remember it.
- **`proved` is false for the sessions there are at the upgrade,** as how they
  began was not recorded. Privileged accounts sign in once more. During a rolling
  deploy a session that an old node starts for one of them isn't accepted by a
  new node; the other way round works. Rejected: trusting them, which keeps the
  gap open for the length of a session.
- **A role still to be chosen counts as held (2026-12-30).** An account with
  several roles from before D039 has only the lowest one's rights until it
  chooses. It was therefore not privileged here, and a provider's sign-in
  without a passkey could add a first one and choose `super_admin`; a password
  or an emailed code could do the same. `policy::privileged` now asks
  `Access::signs_in_as_privileged`, which is also true when one of the choices
  is a privileged role, for providers, passwords, TOTP, emailed codes and the
  session rule above. The account's rights until it chooses are unchanged.
  Without a passkey it needs a setup link, as other privileged accounts do.
- **A re-check proves only what was there before the session.** `proved` is set
  by a passkey or recovery code older than the session; one made in it counts
  as a fresh check but not as proof. `choose_role` also refuses a privileged
  role to a session without it. Rejected: asking for the credential's age in
  `choose_role` only, which leaves a role given later to a session like that.
- **It counts as held when others change the account too (2026-12-30).** The
  admin's `guard_target` asked for the rights held now, so an account manager
  could move an undecided account to their own address, and an administrator
  one that may choose `super_admin`. It now asks `Access::protected_as`, the
  highest privilege held or still to be chosen. `can_use_admin` is true for such
  an account, or one whose lowest role opens no admin page (`member`) could never
  reach the choice.
- **The upgrade choices are for the old `admin` only (2026-12-30).** Deleting a
  role takes its rows, and could leave one row still marked `choose`; that read
  as the old `admin` (R14), and offered `super_admin` to an editor. The mark on a
  single role now counts only on `admin`: a role set with `admin` and a role that
  can be deleted is from before the role set, as it was refused from then on.
  This is decided where the roles are read, so accounts already in that state are
  right without a migration. Rejected: clearing the mark when a role is deleted,
  which leaves those accounts as they are.

### SAML sign-in (`saml`, v0.1.3, 2026-12-29)

`engine-auth/src/saml/`, `engine-auth/src/sso/`, migration `saml/0001`; docs:
"Single sign-on (SAML)".

- **The answer's post signs nobody in.** The provider's page posts it from
  another site, so `SameSite=Lax` cookies don't come with it. `acs` checks it,
  keeps what it said with the request it answers, and redirects to
  `/account/saml/finish/` with a one-time ticket. That GET does bring the Lax
  cookie of the attempt, and only cookie and ticket together sign in. So an
  answer obtained for one browser can't be used to sign another in (login
  CSRF). Rejected: a `SameSite=None` cookie (sent with every cross-site
  request, and refused by browsers without `Secure`, so no plain-http
  development); a page that posts the answer again from this site (needs a
  script, and moves the whole document twice); RelayState as the only binding
  (whoever has the answer has it too).
- **What it said is sealed** while it waits, with a key made from the ticket,
  which the database has only as a SHA-256: no new plain place for addresses
  (both tables are in the list of plain fields above), and no key to manage.
- **Signature wrapping** is answered twice. The document may hold one
  assertion, directly in the response, with one signature directly in it that
  names its ID, and no ID twice. And the claims are read from the bytes the
  digest was taken of, parsed again, not from the document that came. A
  signature on the response is not looked at; the assertion's is required.
- **Own XML signature code** on quick-xml and `ring`: exclusive
  canonicalisation and the enveloped-signature transform, nothing else. It is
  small because the parser refuses DTDs, comments, processing instructions,
  CDATA and non-ASCII names. Tested against libxml2's canonical form and
  signatures made with OpenSSL (`saml/fixtures/`), a table of hostile
  responses, and 20,000 mangled ones. Rejected: xmlsec (C, breaks the static
  musl builds) and the `rsa` crate (D028).
- **A certificate only carries a key.** Its dates and issuer aren't checked,
  as is usual in SAML: the operator put it in `site.toml`.
- **Identities are (issuer, persistent NameID)**, in the table OpenID Connect
  has (`oidc/0001` now comes with either feature), the issuer stored as
  `saml:<entity id>` so that an OpenID Connect issuer of the same name can't
  share its subjects. Qualifiers must be the provider's and the site's own, or
  absent.
- **`create_accounts` is off by default**, unlike `[[auth.oidc]]`, where it
  follows `registration`. SAML has no `email_verified`, so an address is
  taken as confirmed only where the operator says so with this key.
- **The account rules moved to `sso/`** and are the same code for both
  protocols, D056's passkey step included.
- **One entity id and one ACS address for the site**, not one per provider:
  the signed issuer says whose answer it is, and it must be the provider the
  request went to.
- **Assertion ids are kept** in the users database until they would have
  expired (at most eleven minutes after they were made), so a replay is
  refused on every node; each request also takes one answer.
- **Not supported, and said so to the visitor:** sign-ins started at the
  provider, and encrypted assertions. Also not: signed requests, single
  logout, artifact binding. Later jobs: roles from groups, SCIM.

### SAML federations (v0.1.3, 2026-12-30)

`saml/metadata.rs`, `saml/feeds.rs`, migration `saml/0002`; docs: "Single
sign-on (SAML)", Federations.

- **One XML parser and one signature check.** `xml::stream` runs the parser of
  `Doc::parse` and drops each entity once it is read and digested, so memory is
  bounded by the largest entity, not by the document. Checked against lxml
  (libxml2) and OpenSSL (`fixtures/federation.xml`). Comments are passed over
  in metadata, as real feeds have them and the canonical form leaves them out;
  the text around one is read as one text. Responses still refuse them.
  Measured (release build, factory host, 2026-12-30): a signed aggregate of
  103 MB with 10,000 entities, 5,000 of them kept, takes 3.6 s and 4 MB of
  anonymous memory.
- **The signature must come first in the document,** as the schema has it. The
  whole root element is digested as it is read, and nothing found in it is
  returned before the digest matches, so there is no reference to resolve and
  nothing to wrap. Rejected: reading the document twice (a file could change in
  between, and a download would have to be stored).
- **`validUntil` is required.** Without it, an old copy could be played back for
  ever. A shorter one than the copy before is accepted: a federation may
  shorten it after an incident.
- **Kept in the users database, not in memory:** a sign-in reads one row, a
  second node needs no fetch of its own, and idle memory doesn't grow with the
  federation. Rows count only under a hash of the settings that chose them, so
  a certificate taken out of `site.toml` takes what it vouched for with it.
- **MDQ needs `entities`.** It can't list a registrar's members, and looking up
  whatever a visitor types would let anyone make the server send requests.
- **One identifier per provider, chosen in the settings** (`pairwise-id` by
  default in a federation). Rejected: taking the best one sent, as a provider
  that starts to send a better one would lock its people out.
  `eduPersonPrincipalName` is possible but never the default: some
  institutions reassign it.
- **Scoped identifiers are stored as SHA-256** with the attribute's name. They
  read like addresses and are only ever compared.
- **In a federation an address is confirmed only in a scope of the provider**
  or a domain below one. `create_accounts` would otherwise let any member make
  accounts for anyone's address.
- **Pattern scopes don't count.** Matching them needs a regular expression from
  outside, and one that matches too much lets one member speak for another.
- **Several certificates of different keys in one `KeyDescriptor` are skipped:**
  it is a chain, and nothing says which key is the entity's.
- **The site publishes certificates but has no key** (`saml_certificates`, `use`
  is `signing`): federations ask for one, and the engine signs nothing.
- **An answer must be from the entity its request went to**
  (`engine_saml_attempts.entity_id`), not only from the same federation.

### SCIM and roles from groups (v0.1.3, 2026-12-30)

`engine-auth/src/scim/`, `engine-auth/src/groups/`, migration `roles/0008`;
docs: "Provisioning (SCIM) and roles from groups".

- **A setting, not a Cargo feature.** It adds no dependency, and without
  `[auth.scim] enabled` its routes aren't there. It is part of `roles`, as
  without roles every account is an administrator.
- **At `/_engine/scim/v2`,** a reserved path already, so no site's page can be
  in its way. In the `Api` compartment, so that a directory sent whole holds up
  nobody's sign-in.
- **A client reaches only accounts it made** (`engine_scim_users`). An address
  in use is a 409 and the account is not found by a filter, or a client would
  match it and go on to change it. That is the sign-in rule of `sso/`: an address
  proves nothing. Rejected for now: linking an account whose owner has linked the
  provider, as SCIM's `externalId` needn't be the provider's subject.
- **`userName` is the address.** `emails` is read only. Two addresses for one
  account would need a rule for which one counts.
- **DELETE blocks,** and the client gets 404 from then on. Making it again takes
  the same `externalId`: an address can pass to someone else. Erasing is the
  privacy job's.
- **A client lifts only its own block** (`engine_scim_users.blocked`), else the
  next full sync would undo an administrator's.
- **API tokens are revoked, not only dead** while the account is blocked: one made
  before someone left shouldn't work when they return. A block in the admin
  still leaves them, as before.
- **One place for all sources.** The groups of a provider's sign-in are kept
  too (only those in the table), so the role is worked out over all of an
  account's groups at once. Rejected: deciding from the source at hand, which
  makes the role depend on who spoke last.
- **`priority` is unique over all sources,** so there is never a tie.
- **`engine_mapped_roles`** remembers that a role came from a group. Without it,
  leaving the last group couldn't be told from a role given by hand.
- **Privileged accounts are asked for with the account's row held.** Every
  change of a role takes that row first (`set_user_roles`), so one made at
  the same time is seen or waits. A group with an administrator in it is still
  changed; only that account's role is refused, or one person would stop a
  whole group.
- **What changes nothing is not refused.** Clients send whole profiles again and
  again; an alert each time would teach people to ignore them. The same for an
  administrator's groups at a sign-in: told when they are new.
- **Locks in one order:** the mapping (advisory, shared for uses and alone for
  changes), the group, then accounts by id.
- **No `displayName eq` for groups,** as the filters were set for this job. Entra
  ID has to match groups by `externalId`.
- **Audit rows say that an address changed, not which:** the log is plain text.
- **No groups from federations:** any member could name any group.

### Second factors and session limits per role (v0.1.3, 2026-12-30)

`engine_auth::sessions`, migrations `auth/0017` and `roles/0009`.

- **The rules are columns of `engine_roles`,** which every signed-in request
  reads for the account's rights. No statement was added per request; the
  session's own also returns the password switch and when the account's newer
  sessions were last seen. Rejected: a cached policy, which each node would drop
  at its own time.
- **What a session owes is worked out when it is read,** not stored: a full
  session that lacks the second factor reads as `Stage::Passkey` or
  `Stage::Totp`, the half session of D056. A stricter rule, a role given later,
  a removed passkey and passwords turned off all count at the next request,
  on every node, and so does a session an older node starts in a rolling deploy.
  Rejected: ending or marking sessions when the rule is saved.
- **Only a passkey, or a password with TOTP, meets it.** TOTP after an emailed
  code or a provider doesn't, as the job's words name the password. An account
  with TOTP proves the code before it may add a passkey.
- **`engine_sessions.method` and `totp`** record how a session began. NULL for
  sessions from before; with the rule on they prove a factor once more.
- **A first passkey added in the half session is `added`, not `proved`:** it
  meets the rule and never carries a privileged role (D056).
- **Without a role, an account follows `member`,** or taking its role away
  would lift the rule.
- **Several roles (from before D039):** the strictest of each limit.
- **The limit on sessions is checked at each read** as well as at sign-in, so
  sign-ins at once on two nodes leave the right number. Newer sessions that
  have gone idle don't count.
- **Shortest limits: 15 minutes, 5 idle, one session,** enough to sign in,
  prove a passkey and undo the change. With the second factor refused for
  privileged roles (also by a CHECK), no rule locks out the last administrator.
- **A privileged role's limits are a super-admin's to set,** so an
  administrator can't loosen them.
- **A recovery code is no passkey for the policy page,** as for SCIM tokens.

### Roles limited to sections and languages

Spec v1.3 "Fine-grained permissions", chunk 1 of 2: the model, the admin's
item pages and lists, and the content API.

- **Decision:** a role's `TypeGrant` has an optional `only` (sections and
  languages; an item must match one of each list that isn't empty). Without
  it the stored JSON is as before.
- **Unknown to older nodes on purpose.** `deny_unknown_fields` makes an engine
  from before limits refuse the role's grants, so its accounts get an error
  there during a rolling deploy. Rejected: a column of its own, which an older
  node would ignore and read the role as unlimited.
- **Refused until the item is known.** `Access::can` is false for a limited
  type. Only `for_item`, told whether the limits cover the item, or `for_new`
  opens it, so a path nobody has adapted refuses the role. `role_can` says
  what to offer, `can_all` whether a list needs a filter.
- **The save holds the limit.** `Changes::within` is checked in the save's own
  transaction, on the item as stored after hooks: a new item must be covered,
  and a change may not alter whether it is. That covers slug, terms, restores
  and staged drafts, also for an item opened by an object grant, which would
  otherwise be a way to gain the role's other rights on it.
- **Staged drafts (D053):** opening or changing an item needs both the live
  version and the draft covered. Lists and a plain API read go by the live
  version, which is what they show.
- **One reading of a section:** `engine_content::scope`, for workflow
  definitions and limits, with the SQL form beside it. `path:` is a prefix of
  the slug, as workflows already had it.
- **An item without a language is outside every language limit.** Reading it
  as the default language would open types nobody thought of.
- **Two different limits never add up.** One role per account (D039) means
  they don't meet; if they did, the limited grant would add nothing.
- **Cost:** none for other roles. A limited role costs one more read of the
  item on item pages and API changes, and a condition in the list query.
- **Role changes are audited.** Making and editing a role wrote no audit row
  before; now both do, with the rights before and after.

### Roles limited to sections and languages, part 2: every content path and workflow steps

Spec v1.3 "Fine-grained permissions", chunk 2 of 2.

- **One batch check.** `contrib::rights_on` (and `rights_by_type`) gives the
  rights on many items in a fixed number of queries: one for object grants,
  one for the limits (`Store::covered`), and the staged drafts only of items
  that have one. None for a role without limits or grants. Bulk actions,
  imports, translations, releases, the Review page, sharing and "used by" lists
  all use it.
- **Whole or by item, as each path already was.** Bulk actions and CSV decide
  per row. XLIFF and bundles refuse the whole file for one item outside, which
  is named only to an account that may see it. The saves carry
  `Changes::within` too, so the import's transaction holds the limit.
- **Making a translation needs its source inside the limits.** It copies the
  source's fields. Rejected: letting a role limited to Polish read the English
  source, which would be a way to read unpublished drafts outside its limits.
- **Only admins publish or roll back a release,** as before (D039). It writes
  every member, and an admin's role has no limits. A content role is refused,
  whether or not its limits cover all members. A release's failure reason names
  members, so an account that may not see them all is told to ask an
  administrator, on the page and by mail.
- **A step's people are found per item.** `may_act` takes the rights on that
  item, for the decision, the assignee, the notices and the reminders. An
  assignee who can't act any more is passed over for the others who can.
- **"Nobody can complete this step" is judged by role,** from the roles, their
  numbers of active accounts and the named users: three small queries, not a
  walk over all accounts. Two `path:` sections are compared; a term may meet
  anything, so it gives no warning. It is a hint, not a check.
- **Routes declare their check.** `engine-cli/tests/scoped_routes.txt` lists
  each admin and API route as `item`, `items` or `site`. The test fails on a
  route that is missing, and probes each `item` route from outside the limits.
- **Checked, nothing to change:** search indexes and returns published items
  only, and live regions render the site's public pages, so neither can show a
  draft.
- **`\content seed --as`** still needs a role without limits: it writes items of
  every type.

### OAuth 2.1 authorisation server, part 1: registered apps, consent, tokens, revocation

Spec v1.3 "Hammerwright as an OAuth 2.1 authorisation server", chunk 1 of 2.
Read for it: draft-ietf-oauth-v2-1-18 (11 December 2026), RFCs 7636, 7009,
8414, 8707, 9207 and 9700.

- **In `engine-api`, not `engine-auth`.** Its tokens open the JSON API and
  reuse `Scope`; `[api.oauth]` sits with the rest of `[api]`. Its templates are
  in that crate too, so a build without `oauth` has none of it.
- **One row per consent.** The code's binding (app, redirect URI, challenge,
  resource) and the revocation are columns of `engine_oauth_grants`, and tokens
  point at it. One update ends a code and its whole family, and no list of
  related tokens has to be walked.
- **Row locks, not memory.** Two uses of a code wait on the grant's row, two of
  a refresh token on the token's row (locking only the grant would let the
  second read a stale token). Consent holds its session's row, so ending the
  session and allowing an app at the same moment can't miss each other.
- **A replayed code revokes only when the rest of the request is right**
  (draft 7.5.3). Otherwise whoever saw a code could end the real app's access.
- **No grace for a refresh token used twice.** A lost answer costs a new
  consent. Rejected: a few seconds of tolerance, which hides a theft.
- **One audience: the site.** `resource` may name the site or its API; both are
  stored as the issuer and compared on every request, so a copy of a database
  on another address accepts none of its tokens.
- **Signed out, the app's own mistakes get a page with a link,** not a
  redirect (draft 7.13.2). It also keeps such a redirect out of the sign-in
  form's chain, where `form-action` would block it.
- **`form-action` names the one origin** the answer goes to. A policy can't
  name `[::1]`, so there the answer is a page with `Refresh`. Rejected: `http:`
  as a source, which opens every host.
- **`localhost` counts as loopback,** though the draft advises against it:
  common desktop apps register it.
- **No CORS,** as for the rest of the API, so no apps that live in another
  site's page. Chunk 2 or v1.8 may need to revisit it.
- **Any session an administrator ends takes the apps along.** A grant doesn't
  record its session, and one worth ending is not one to trust. Ending your own
  sessions doesn't: the connected-apps page (chunk 2) is for that.
- **Revoking is in one place,** `engine_auth::tokens`, in the transaction that
  blocks the account or ends its sessions. SCIM's own copy is gone.

### OAuth 2.1 authorisation server, part 2: apps that register themselves, resource metadata, connected apps

Chunk 2 of 2. Read for it: RFCs 7591 and 9728.

- **In `engine-api` with the rest,** though the plan named `engine-auth`: the
  apps table and the scopes are there.
- **The switch is a database row, not `site.toml`.** A super-admin turns it on
  with a passkey and an audit row, and it holds on every node at once.
  Registering locks that row, so the cap of 100 unused apps is exact and none
  slips in after it is off.
- **A full cap answers `503`.** Many addresses together can fill it for up to a
  day and so stop new registrations, never apps in use. Rejected: evicting the
  oldest, which would let the same flood remove an app during its first consent.
- **"Unused" is "never allowed".** An app that was allowed keeps its client id
  for 180 days after the last consent, since clients store it and can't tell
  that it is gone.
- **A secret or an unknown grant asked for by name is refused,** not replaced
  (RFC 7591 allows both): the app learns it at registration, not at its first
  token. A missing `token_endpoint_auth_method` becomes `none`.
- **No own schemes for self-registered apps.** Any app on the device can claim
  one, and nobody looked at this one.
- **Errors never redirect to an unchecked address** (draft 7.13.2), signed in or
  not: a link instead. A person's Allow or Deny does redirect.
- **Without `scope`, `read` only.** An unknown type in a scope isn't reported at
  registration, but asking for consent still shows whether a type exists.
- **Consent updates the app's row first,** and only if it isn't blocked. So
  blocking an app and allowing it at the same moment can't miss each other.
- **Still one audience.** The site and its API are the only resources, so a
  token for any other is refused when asked for and when used. v1.8's MCP
  address needs its own value in `engine_oauth_grants.resource` if its tokens
  must not work on the API.
- **Metadata per path.** RFC 9728 wants `resource` to repeat the identifier the
  client used, so the API has its own address with and without the last slash.
- **The connected-apps page has one entry per app,** not per consent: ending
  "an app" has to end all of it.
- **"Nobody has checked it" is now only for unapproved self-registered apps.**
  Said about every app, it would warn of nothing.

## v0.1.3 audit log export (2026-12-18)

### The read horizon comes from the table's locks

- **Context:** an entry's id is handed out before its transaction
  commits, so a reader that asks for `id > last` loses an entry that
  commits after a later one.
- **Decision:** read the last id handed out, then which transactions hold
  `ROW EXCLUSIVE` on `engine_audit` (`pg_locks`). An insert takes that
  lock before its id and keeps it until its commit is visible, so once
  those transactions have ended, every id up to the one read is visible
  or will never come. If one stays open past a short wait, the export
  goes up to the first missing id after the cursor and no further
  (`engine_lifecycle::export::settle`).
- **Why:** it costs a save nothing, needs no column on the log, and waits
  only for transactions that wrote to this table.
- **Rejected:** a transaction-id column read below
  `pg_snapshot_xmin` (held back by a long write in any database of the
  server, and the numbers mean nothing after a restore into another
  server); locking the table against writers; an advisory lock per save
  (a statement more for each); a fixed delay (a guess).

### A failed push is not a failed job

- **Decision:** the push keeps its cursor, lease and backoff in one row
  (`engine_audit_export`), and its job succeeds when a delivery fails. The
  schedule's next tick after the backoff tries again. A lease makes one
  sender at a time across nodes, which keeps the order. A run stops after
  20 seconds and queues a new job for the rest.
- **Why:** as a failing job, each tick would add another to the queue,
  they would die after their attempts, and their failures would trip the
  breaker of the webhooks compartment the push shares (both wait for
  someone else's server).
- **Rejected:** a delivery row per batch, as the webhooks have (the log is
  already the queue).

### Unsent entries are held, then lost loudly

- **Decision:** retention removes what the collector confirmed; the rest
  is held `hold_days` (30) longer, then removed with an error in the log
  and an `export_gap` entry in the same transaction. A limit in days, not
  in size, because it is what a retention promise is written in.
- **Rejected:** holding without a limit (a dead collector fills the disk);
  counting the command's cursor as delivered (it lives outside the
  database).

### `uid` is the id and the time

- **Decision:** a collector drops duplicates by `<id>-<microseconds>`
  with the site. The number alone is used again after a restore from a
  backup, and a collector would then drop new entries as old ones.

## v0.1.3 retention and legal holds, part 1 (2026-12-30)

### A legal hold is one table, asked by triggers

- **Decision:** forms, submissions and items share `engine_legal_holds`
  (`lifecycle/0007_legal_holds`; both stores already depend on that crate).
  `BEFORE DELETE` (and `TRUNCATE`) triggers on each store refuse with
  SQLSTATE `HW001`, which the stores turn into `Held`. No Rust code asks
  first, so a new delete path cannot forget to.
- **Decision:** setting a hold takes an advisory lock on its target, and a
  delete shares it, so the two cannot cross.
- **Decision:** content tables come from site migrations and `engine_media`
  from another feature, so `engine migrate` attaches their triggers after
  every run. No trigger sees `DROP TABLE`: each migration's transaction ends
  with a check that every held item is still there.
- **Decision:** a hold is lifted, never deleted. The audit rows leave out
  the reason, which only admins may read.
- **The delete paths, each tested** (`engine-forms/tests/retention.rs`,
  `engine-content/tests/holds.rs`, `engine-cli/tests/retention.rs`): a
  submission by the admin's button, the cleanup, SQL and `TRUNCATE`; a form
  by the admin's button, by a bundle import (its statement) and by a
  rename; an item by the admin's page, a bulk action, the API, `engine
  content delete`, SQL, the `deleted` marker, `TRUNCATE` and a dropped
  type; versions and kept drafts by SQL; a submission's file by the media
  store.
- **Limits:** the login that owns the schema can drop the triggers, and a
  restore replaces the database. (A media file shown by a held item could
  still be deleted; part 2 closes that.)

### No version of a held item is lost

- **Context:** revisions are never deleted today, but a staged draft (D053)
  is replaced in place by the next save.
- **Decision:** while an item is held, a trigger copies a staged draft to
  `engine_held_drafts` before it is replaced or removed. Copies go with the
  item, not with the hold: lifting one deletes nothing.
- **Rejected:** keeping every staged draft of every item (writes and space
  on each save, for something only holds need).

### A retention rule is confirmed with the number it deletes

- **Decision:** the rule in force is a row (`engine_form_retention`), not
  part of the form's definition: older nodes refuse a definition with a key
  they do not know, and a rolling deploy runs both.
- **Decision:** `retention_days` in a form file waits for a confirmation;
  what keeps more is followed at once. The confirmation carries the number
  shown, and is asked again if more would go by then.
- **Decision:** the rule outlives its form, as the submissions do.
- **Decision:** the count of each batch is kept in the rule's row and
  becomes the audit row with the last batch, so a run that dies loses no
  count. The rule's row, claimed with `SKIP LOCKED`, is also what keeps two
  nodes off one form.

### A submission's files go with it

- **Decision:** `engine_form_files` links submissions to their uploads (a
  trigger fills it, so older nodes' posts count). The cleanup deletes the
  files left without a submission that no content item uses and no foreign
  key refers to; it does so after deletes by hand too. Files made public
  stay.
- **Default, reversible:** files of submissions deleted before this version
  are left alone: nothing says any more that they came with one.

### Stores that still need a rule

For later jobs: mail in the job queue (the only log of mail; its text is
cleared once sent),
suppressed addresses, inbound mail (whole messages), donors, orders and
subscriptions, accounts and sign-in events, content items and their
versions (part 2 archives them), media files. The audit log and webhook
deliveries have theirs.

## v0.1.3 retention and legal holds, part 2: the archive (2026-12-31)

### An archived item is a draft with a mark beside it

- **Context:** archived items must leave everything public and every list,
  keep their history, and old and new binaries must both run on the schema.
- **Decision:** archiving is the normal save to draft plus a row in
  `engine_archived_items` (`content/0012_archive`), in one transaction. The
  public queries ask for `published` and did not change; only lists of
  drafts or of any status gain an anti-join on a primary key. An older
  binary sees a draft.
- **Decision:** triggers refuse to change a marked item (SQLSTATE `HW002`),
  on `UPDATE OF version, status` of the content tables and on staged drafts.
  Every save sets `version`, so all paths are covered without a query more
  per save, older binaries included; a migration that fills a column is not
  stopped. The mark is written after the save that archives and removed
  before the one that restores.
- **Rejected:** a third status (`status` is checked in every content table,
  and older binaries fail on a value they do not know); a column on the
  content tables (a change to every site's tables, for few rows).
- **Consequence:** an archived item keeps its address, so a restore cannot
  fail on a slug taken since. The mark stays in its cell, like staged drafts.

### What stands on an item when it is archived

- **Staged draft:** becomes the item's draft, as when a person unpublishes.
- **Open release, review:** refused. Someone else counts on the item, and
  leaving the release or closing the review silently would surprise them.
  The rules skip such items.
- **Time to unpublish:** dropped, or it would take the page down again after
  a later restore. **Embargo:** kept, as it is about the content.
- **Singleton:** refused; templates expect it, and unpublishing is there.
- **Default, reversible:** archiving and restoring need the publish right,
  also for a draft, and no fresh credential check, like unpublishing.
- A legal hold allows archiving: nothing is lost by it.

### Content rules live in the database and are set by command

- **Decision:** `engine_content_retention`, one row per type, set with
  `engine retention content`, which asks with the numbers like the forms'
  rules. Not a key in the type's file: older nodes refuse a key they do not
  know, and two places to set one rule need the waiting state forms have.
- **Decision:** the cleanup saves item by item (hooks, audit, publish queue,
  webhooks), each naming the version it read. That makes a claim on the
  type unnecessary: a second node or an editor at the same moment is a
  version conflict, and the item is left. Read in id order, 200 at a time, so
  an item that is refused each time does not hold up the rest.
- **Decision:** the last change is the later one of the item's and its staged
  draft's.

### A held item's files, from the index of uses

- **Decision:** a trigger on `engine_media` asks `engine_media_usage`;
  `MediaStore::delete` builds that index first if it is missing.
- **Limit:** the index knows the live version and the staged draft, so a file
  only older versions showed can still be deleted.

## v0.1.3 on one branch (2026-12-31)

The audit export and the retention work, begun before the users database, on
top of the identity work.

- **Migrations renumbered, not reordered.** Both branches had a
  `lifecycle/0005`. `0005_outbox_key` stays; theirs, never shipped, are
  `0006_audit_export` (which got a down step) and `0007_legal_holds`. All of
  them are for the site's database and none refers to an account: `set_by` and
  `archived_by` are names as text, as in the audit log.
- **The cleanup goes on without the users database.** Relaying the outbox can
  fail while the site's database is fine. That error is the job's, but only
  after the retention rules ran.
- **The export reads the site's log only.** An entry still in the outbox gets
  its id when it is relayed, so the export's cursor never passes it.
- **Archived items count where somebody asks about given items** (a media
  file's uses, an item's translations, a role's limits); lists leave them out.
- **Nobody but a super-admin changes the rights or limits of a role they
  hold.** A role with *manage users* could otherwise widen itself. Its label
  they may change, and deleting it only takes rights away. The check is in
  `Auth::update_role`, which takes who asks. **Rejected:** a check in the
  admin's handler alone; the next caller would forget it.
- **Deleting a role is audited** with the label and rights it had, through the
  outbox like the other role changes.

## Privacy tooling: export and erasure (2026-12-31)

- **One register, in each crate's `privacy_part.rs`** (`engine_db::privacy`).
  An entry is constant SQL: how rows are found, the export's columns, what an
  erasure does and why. The columns are an allow list, so a new column is left
  out until somebody adds it. `tests/privacy.rs` fails for a table in no
  register, and checks what an entry says goes with the account against the
  database's keys and `engine_user_ref`. **Rejected:** a trait with code per
  table; it can't be checked against the schema.
- **The job does everything, the check too.** Submissions and the log are read
  whole, which no request should wait for.
- **The export is in the database, not on disk.** Any node can serve it, and it
  is sealed like the addresses. It is in the WAL for a day's worth of backups,
  as its sources are.
- **An address counts only as a whole value** in a submission or a job.
  Otherwise an erasure would delete somebody else's message about the person.
- **Order: list, block, rows, account.** The account goes last because the
  rest is found by it. Every step can be repeated. The request keeps the
  sealed address until it is done, so a run can finish after the account went.
- **The list of erased people is kept beside the backups**, since a restored
  database is as old as its backup. It is written first, and an erasure stops
  if it can't be. Its hashes use the address index key, with a fingerprint to
  tell when a database has another one. **Rejected:** a key of its own in the
  database, which would lie next to the hashes.
- **Applied again by age.** After a restore, account numbers are given out a
  second time, so only accounts and rows older than the erasure go.
- **An erasure is refused** for the last super-administrator, while a
  subscription runs, or if an organisation would lose its last owner.
- **Kept by default:** payment records, unlinked; stops on mail after a
  complaint or by hand; operator alerts until they age out.
- **Administrators see an export's content**, though D039 gives them no content
  rights. Somebody has to answer the request. Asking and downloading are
  audited, and an administrator's data is a super-administrator's to handle.
- **The fresh check takes a recovery code too**, as role changes do.
- **Invitations are found under row security** with a third setting,
  `hammerwright.person`, beside the organisation and the account.

## Privacy tooling: consent records and data residency (2027-01-01)

- **Records are only added.** The newest by the time it was sent holds, so a
  post replayed from the spool doesn't undo a withdrawal made while it waited.
  A trigger refuses changes. **Rejected:** a current state per person beside
  the log; an index seek finds it, and two copies can differ.
- **A consent belongs to an address if the form has one,** else to the
  account. Mail goes to addresses, and most sign-ups have no account. An
  account sees the records of an address only if it is confirmed, or if the
  newest record was made from that account.
- **The words shown are proved by the form's stamp.** It carries a signed
  digest of the consents' labels and the page's language. If the words changed
  since the page was shown, the page is shown again with the box empty.
  **Rejected:** a table of wording versions. The words themselves are short,
  and a record that holds them needs nothing else to be read.
- **Stored in the submission's own statement,** so there is no submission
  without its answers and no extra round trip. It is stored too when the
  `unique` value is there already: somebody who withdrew can sign up again.
- **An unticked box counts as a no,** also after an earlier yes. That errs
  towards not writing to somebody.
- **Answers outlive submissions.** Retention deletes what people wrote; the
  proof goes with an erasure. A post that was never published takes its answers
  with it.
- **An admin-made form keeps its purposes in a column beside the definition,**
  as with retention rules: an older node refuses a definition with a key it
  doesn't know.
- **An erasure deletes consent records** and its audit entry has their number.
  Legal holds win, by form or submission.
- **Withdrawing needs no fresh credential check.** It has to be as easy as
  agreeing was.
- **`[residency]` holds what the operator declares against the configuration.**
  An endpoint's name or address doesn't say where its disks are, so the engine
  doesn't guess. `engine doctor` reads the configuration without the features'
  own parsers, so a place counts as used even if this build lacks the feature.
  Without the section nothing changes.

## v0.1.3 data protection (roadmap item 16)

### Encrypted backups, with a key that is never in the backup (2026-12-30)
Spec v1.3, "Data protection", the backups part. Guide:
`docs/content/docs/backups.md`, "Encryption". Code:
`crates/engine-cli/src/backup/seal.rs`.
- **Decision:** the engine encrypts on the way to the target, off by
  default (`[backup] encrypt`). A bucket's own encryption does not protect
  from whoever may read the bucket; age or gpg would be another program on
  each host and could not keep "stored once".
- **Format:** ChaCha20-Poly1305 from `ring` (already in the tree; fast
  without AES instructions), chunks of 64 KiB, the nonce being the chunk's
  number and a last-chunk mark (the STREAM construction, as in age). Each
  file has a key of its own: HKDF-SHA256 over a random 32-byte salt, bound
  to the header and the file's name in the target. So cutting, reordering,
  repeating and swapping all fail to open, and no nonce repeats.
- **Names** are HMAC-SHA256 of the plain SHA-256, under a derived key. A new
  key therefore gives new names and stores everything once more: after the
  old backups are pruned nothing depends on the old key. Rejected: a
  wrapped data key that survives a key change, since a leaked old key would
  then still open new backups.
- **Key text** has one strict form (`hwbackup1_` and 32 bytes in hex), so a
  passphrase, which could be guessed offline, is refused. The key file may
  be readable by its group: `archive_command` runs as PostgreSQL's user.
- **Plain backups from before need `--allow-plain`** while `encrypt` is on.
  Otherwise someone who can write to the target could plant one, and a
  restore would take it. WAL follows the same rule: the `restore_command`
  of a restored plain backup carries the flag. Reversible.
- **An unreadable backup is never passed over:** `restore` stops if the one
  it would take can't be opened, `prune` removes nothing, `list` names it.
- **`wal-fetch` exits with 200 on a failure.** PostgreSQL takes 1 to 125 as
  "no such file" and ends the recovery there without an error (with
  `latest`); above 125 it stops. This holds for plain backups too, where a
  network error did the same.
- **Staging:** an encrypted folder target is staged in `[backup] staging`,
  not inside the target, which so never holds a plain file; this costs the
  rename. Files up to 32 MiB for a bucket are encrypted in memory, larger
  ones through an encrypted temporary file. SIGTERM and Ctrl-C end the
  backup through its normal clean-up; after SIGKILL the next run removes
  the leftovers, under a lock.
- **`fsync` in batches:** encrypted files get their names after 256 files
  or 256 MiB are synced together, and a restore syncs at its end. One by
  one it took 107 ms a file on a busy disk, 16 at a time 16 ms. The base
  backup in a staging folder is not synced (`--no-sync`): it is copied and
  removed.
- **Not done:** hiding sizes (padding), noticing that the newest backup was
  deleted (the bucket's versioning or object lock does that), a key from a
  key service, encryption of the live database and media.

### Encrypted backups on the merged branch (2027-01-01)
- **Two databases need nothing extra:** a base backup is the whole server, so a
  split site's users database is sealed with the rest. `check-restore.sh` looks
  for a known text of each database in the target and restores both.
- **The list of erased people is sealed too.** It holds account numbers and
  keyed hashes, and "everything in the target is encrypted" has to be true.
  It is never pruned, so after a key change `prune` seals its entries again
  with the new key; otherwise the old key could never be dropped.
- **A plain entry is refused while `encrypt` is on** (`engine privacy reapply
  --allow-plain` takes it), as plain backups are: whoever can write to the
  target could otherwise have an account erased. Refused, not skipped, since a
  skipped entry leaves somebody in the site who asked to go.
- **`.tmp` is swept by age, a day,** because `wal-push` takes no lock and may be
  writing there. Storing one file takes minutes at most.
- **A missing key is a warning at start, not a refusal:** pages and editing
  don't depend on it, and the backup job fails loudly by itself.
- **`Bucket::get_file` doesn't sync.** Its callers are the restore, which syncs
  all files together, `wal-fetch`, where PostgreSQL syncs the segments it
  keeps, and temporary files that are deleted again.

## v0.1.3 acceptance (roadmap item 16)

### One acceptance run for v0.1.3 (2027-01-01)

- **Decision:** `scripts/check-acceptance-v013.sh` has a step per v1.3
  deliverable, with `check-acceptance-v012.sh`'s rules (D015, every failure
  listed, `--in-host`).
- **One build for all steps.** The tests are built once for the whole
  workspace and the steps run the binaries, in their crates' folders. Before,
  each crate was built with features of its own, and steps side by side waited
  for each other's cargo.
- **A PostgreSQL of their own, in memory, for the acceptance scripts**
  (`own_postgres` in `scripts/lib.sh`, all five scripts). On the shared test
  server steps failed now and then with "the database is unavailable". A test's
  `DROP DATABASE` forces a checkpoint; while other jobs used the disk these took
  seconds, and once 83, with `fsync` off. The log shows `write=0.02 s` and
  `sync=0.001 s` for the long ones looked at, so the time probably goes to
  creating and deleting files. An engine gives up on a connection after 2 s.
  The `wrought-test-postgres` container is not touched. **Rejected:** fewer
  databases at once (the long checkpoints stayed), retries, and a longer limit
  in the engine, which visitors would wait for.
- **One person across the features** is `tests/person_journey.rs`, always with
  two databases. At its end it reads every column of every table in both
  databases, `bytea` in hex too, for the person's name and address. Only the
  audit log and operator alerts may have them, as `privacy.md` says. The same
  search must find the person while the holds stand, so an empty result means
  something.
- **A legal hold stops the erasure of what it holds, not of the account.** That
  is what `privacy.md` promises, so that is what the scenario checks: the
  account goes, the held submission and the held article's versions stay, and a
  second erasure by address takes them once the holds are lifted.
- **The questionnaire is checked as built HTML**
  (`scripts/check-questionnaire.py`): answers, headings, pages, files and the
  commit named. Links into the repository are looked up in the checkout, and
  nothing is fetched. `--self-test` spoils the page in six ways and each must be
  refused.
- **The upgrade is `check-rolling.sh`'s:** the old site now has pictures, a
  staged draft and submissions, no old table may change its number of rows, and
  the new release archives an article while the old node serves. The page goes,
  and the old binary's saves are refused by the triggers of
  `content/0012_archive`.

### The sitemap knows which pages it lacks

- **Context:** a batch wrote the sitemap when it met a page that was not in the
  tag index. A page that a reader asked for between its save and the batch was
  indexed by that render, so the batch took it for an old one and the sitemap
  never listed it.
- **Decision:** the render on demand marks a new page `sitemap_due`
  (`publish/0002_sitemap_due`, expand-only). The next batch writes the sitemap
  when anything is due, and clears the mark only for pages it had read before
  writing. A partial index keeps the question cheap: it holds due pages only.
- **Rejected:** writing the sitemap in the render on demand (a reader would wait
  for it, and it runs on nodes that do not publish), and not indexing the page
  there (a page no change is waiting for would never be updated).

### The phone check counted another page's scripts

- The revisions page loads 27.9 KB of JavaScript by itself, under the limit of
  30; the count was at fault.
  `phone-check.mjs` added up every request that finished, also those the page
  before had started (the visual editor's scripts). `f76d3a7` opens an empty
  page first. What was left was a page reached by pressing a button: now only
  requests since the page's own navigation count. The limit is unchanged.

## v0.1.3 before the review gate (2027-01-01)

### Nobody changes their own role, and account changes are audited

- **Context:** an account whose role manages accounts could save itself another
  ordinary role on its own page, also one it had just made. And changes of
  accounts, credentials and API tokens left nothing in the audit log.
- **Decision, own role:** `Auth::update_user` takes the acting account's rights
  (`None`: the host's shell) and refuses a change of its own roles, in the
  transaction, by what really changed. The rest of the form still saves with
  the role as it is. The admin is the only caller that gives roles for an
  account; the JSON API has no accounts. The request for a privileged role
  (R15) and the one choice on upgrade (D039) stay as they are: both have
  checks of their own.
- **Not closed, the detour over another account:** such an account can still
  make a second account, or change another one, with any ordinary role. The rule
  "a role you hold" doesn't fit: it stops a change of what one's own role
  allows, and the role given here is another. Allowing only rights one has
  oneself would stop a role that manages accounts and nothing else from making
  an editor, which is what it is for. The same account may change other roles'
  rights too. So the right to manage accounts counts as every ordinary role
  (the docs say so), privileged roles stay out of its reach, and each step is
  now in the audit log with who did it.
- **Decision, audit:** the entry is queued in the change's own transaction
  (`outbox::audit`), so it exists exactly when the change does, with one
  database or two. Methods that change an account take the `Actor`; there is no
  way to call them without one. A save that changes nothing writes nothing.
- **Every account made is recorded**, also by registration, an invitation or a
  sign-in provider (actor `system`), not only in the admin and the command line:
  they share one function, and a list with gaps would mislead.
- **One object type, `user`, with the account's number,** also for passkeys and
  tokens. The erasure check finds rows about a person by exactly that.
- **No personal values in the changes:** address and name are `changed`, as for
  SCIM. What somebody called a passkey or token is theirs too, so the entry has
  only its number. The actor is an address, as everywhere in the log;
  `privacy.md` says that it stays until retention removes it.
- **Blocking an account revokes its tokens** without an entry for each: the
  entry of the block stands for them. The control room's "revoke all" has its
  own.
- **Refusals in the catalogue:** `account-own-role-refused` and
  `role-you-hold-refused`, as whole sentences under the field `own_role`.
