# Hammerwright

[![CI](https://github.com/kovirlabs/hammerwright/actions/workflows/ci.yml/badge.svg)](https://github.com/kovirlabs/hammerwright/actions/workflows/ci.yml)
[![Licence: AGPL-3.0-or-later with extension exception](https://img.shields.io/badge/licence-AGPL--3.0--or--later%20%2B%20exception-blue)](#licence)

One open source Rust engine for static sites, content-managed sites and web
apps. Each route chooses when it renders (the *render dial*), and each
capability is a Cargo feature switched on at build time. With nothing
switched on, Hammerwright is a static site generator: no database, media or
account code is compiled in.

Hammerwright is where the site is forged; [Ingotyard](https://github.com/kovirlabs/ingotyard)
is the stack it is run in, built to behave as predictably as flight
software. The aim is one engine that a single developer can run on a
Raspberry Pi and that grows, without a rewrite, to a hosting company's
fleet: the same binary, the same SQL and the same commands at every size.
Security and speed come first, and neither is traded away for the other.
See [where it is going](#where-it-is-going).

| Render mode | When the page is made | Good for |
| --- | --- | --- |
| `build` | Once, by `engine build` | Docs, blogs, landing pages |
| `publish` | When its content changes; written to disk as a static file | CMS pages that many read and few edit |
| `request` | On each request, reusing cached fragments | Accounts, dashboards, forms |

One site can mix all three. A published page is a plain file that Caddy (or
any web server) serves without touching the engine, so a CMS site answers
like a static one, and in our benchmark an edit reached the public page in
under a fifth of a second (167 ms median on PostgreSQL).

| Preset | Adds |
| --- | --- |
| `static` (default) | Templates (minijinja), Markdown content, components, `engine new / dev / build / serve / check` |
| `cms` | PostgreSQL, content types, `publish` mode, accounts and roles, an admin with conflict-safe editing and review, a media library, full-text search |
| `app` | `request` mode with a fragment cache, forms with a spam guard and uploads, background jobs, email, a JSON API with scoped tokens |

Pages are plain semantic HTML styled by the bundled
[TagBrush.css](https://github.com/kovirlabs/tagbrush) and
[TagAction](https://github.com/kovirlabs/tagaction), served from your own
origin, and they work with JavaScript off.

- **Docs:** run them with `cargo run -p engine-cli -- dev --site docs`, or
  read the sources in [`docs/content/docs/`](docs/content/docs/).
- **Benchmarks:** [Hammerwright against WordPress, Drupal, Astro, Phoenix, Loco,
  Rails, Hugo and Zola](docs/content/docs/benchmarks.md) (`bench/run.sh`
  reproduces them; the table below is its 2026-11-28 run, one core each).

| One core each, 200 articles (builds: 1000) | Article page, requests/s | Search, requests/s | Idle memory, app + database (anonymous) |
| --- | ---: | ---: | ---: |
| Hammerwright, published file (`engine serve`) | 9,095 | 1,091 | 198 MiB (45) |
| Hammerwright, rendered per request | 1,624 | 1,108 | 167 MiB (19) |
| Loco (Rust), rendered per request | 1,766 | 2,246 | 84 MiB (10) |
| Phoenix (Elixir), rendered per request | 1,022 | 1,749 | 238 MiB (126) |
| Rails, rendered per request (with caching) | 379 | 81 | 246 MiB (109) |
| Astro output via Caddy | 7,105 | n/a | 12 MiB (11) |
| WordPress, stock / with Apache page cache | 12 / 4,514 | 9 | 533 / 465 MiB (185 / 127) |
| Drupal (page cache on, as installed) | 62 | 10 | 292 MiB (77) |

| Cold build of 1000 Markdown articles, one core | Seconds |
| --- | ---: |
| Hammerwright, with Brotli and gzip copies of every page | 1.13 |
| Hammerwright, without copies | 0.68 |
| Hugo / Zola (neither writes copies) | 0.74 / 0.69 |
| Astro | 6.97 |

Memory totals are cgroup `memory.current`, which includes the page cache
of the files the containers read; the anonymous figure in brackets is
what the processes allocated, read once it has settled (60 s without
requests). Hammerwright's search page is rendered per
request in both rows and does more work than the others' (ranking and
highlighted snippets); see the benchmarks page for what each number
means and where Hammerwright loses.
- **Deploying:** [Ingotyard](https://github.com/kovirlabs/ingotyard) runs
  many Hammerwright sites, each kept apart from the others, on a Docker
  host, a bare-metal server or a cloud VM, and is growing into a hosting
  platform with a control panel, a load balancer and cloud scale-out.
- **Design:** the specification is in [`spec/`](spec/), the
  architecture guide in [docs](docs/content/docs/architecture.md), and the
  reasons behind each choice in [DECISIONS.md](DECISIONS.md).

**Status: pre-release. Nothing is tagged or published to crates.io yet, so
build from source.** `main` holds the framework milestone (app crates,
generators, real-time pages, developer tools, a test client) on top of the
CMS, app, payments and visual editor work. The next milestone, v0.0.9a, is
being built on the `v0.9-*` branches; see [where it is going](#where-it-is-going)
and the [changelog](CHANGELOG.md). Until v1.0.0, any version may break
things.

## Quick start

Needs Rust 1.94 or newer.

```sh
git clone https://github.com/kovirlabs/hammerwright && cd hammerwright
cargo build --release
./target/release/engine new my-site --preset static   # or --theme docs|business
cd my-site
../target/release/engine dev          # http://127.0.0.1:4400/
```

A CMS site: `engine new my-site --preset cms` writes the site's own
`compose.yml`, so `docker compose up -d --wait` in that folder starts its
PostgreSQL. To try the example in this repository with the shared test
database (see [`examples/cms-site`](examples/cms-site/README.md)):

```sh
cargo build --release --features cms
docker compose -f deploy/compose.postgres.yml up -d --wait
export ENGINE_DATABASE_URL=postgres://wrought:wrought@127.0.0.1:55432/wrought
E=./target/release/engine S=examples/cms-site
$E migrate --site $S
$E media add --site $S $S/media-samples/harbour-at-dusk.jpg --alt "A harbour at dusk"
$E media add --site $S $S/media-samples/forge-yard.jpg --alt "A forge yard at sunset"
$E content seed --site $S && $E build --site $S
$E user create --site $S --email you@example.org   # prints a link to set the password
$E serve --site $S     # then open http://localhost:4400/admin/ and /search/
```

A web app (also needs an SMTP server for mail; Mailpit runs locally):

```sh
cargo build --release --features app
docker compose -f deploy/compose.mailpit.yml up -d --wait
export ENGINE_SMTP_URL=smtp://127.0.0.1:51025 ENGINE_SECRET_KEY="$(openssl rand -base64 48)"
E=./target/release/engine S=examples/small-app
$E migrate --site $S && $E content seed --site $S && $E build --site $S
$E serve --site $S     # then open http://localhost:4400/register/
```

## Repository layout

```text
crates/
  engine-core/     config, render modes, routes, cache tags, templates,
                   Markdown content, build mode, the Renderer, static server
    builtin/       built-in layouts and the `core` component set
    vendor/        bundled TagBrush.css and TagAction (see VENDOR.toml)
  engine-db/       `db-postgres`: the PostgreSQL pool, the statement
                   catalogue and queries, migrations, test DBs
  engine-content/  `content`: types/*.toml, blocks, taxonomy, revisions,
                   slugs, optimistic locking, sanitising, `types sync`, seeds
  engine-publish/  `publish`: tag index, NOTIFY listener, publisher,
                   atomic disk target, render-on-miss
  engine-auth/     `auth` + `roles`: accounts, Argon2id, sessions, CSRF,
                   password reset, rate limits, TOTP, roles, field access
  engine-admin/    `admin`: the admin UI (minijinja + bundled htmx), with
                   `workflow` (review, preview) and the forms screens
  engine-forms/    `forms`: form definitions, validation, submissions, spam guard
  engine-jobs/     `jobs`: job queue and schedules on Postgres (SKIP LOCKED)
  engine-cdn/      `jobs`: CDN purge by tag (purger trait, webhook purger),
                   batched and rate-limited through the job queue
  engine-mail/     `mail`: SMTP (lettre) with minijinja templates, via jobs
  engine-media/    `media`: uploads checked by content, metadata stripping,
                   responsive variants, `/media/`, `media()`
  engine-search/   `search`: PostgreSQL tsvector full-text search, components
  engine-api/      `api`: JSON API for content types, scoped tokens
  engine-s3/       `s3`: S3-compatible bucket target (SigV4), CDN
                   invalidation (CloudFront, Google Cloud CDN), media copies
  engine-payments/ `payments`: provider trait, Stripe, fake provider,
                   webhooks, orders, cart, Commerce components (PostgreSQL)
  engine-realtime/ `realtime`: live regions over server-sent events, fed by
                   the change feed through PostgreSQL LISTEN/NOTIFY
  engine-cli/      the `engine` binary
examples/
  static-blog/     the `static` preset copied by `engine new`
  cms-site/        the `cms` preset: content in PostgreSQL, publish
                   mode, admin, media, search
  small-app/       the `app` preset: accounts, forms, receipts, App UI
  shop/            payments with the fake provider (`--features app,payments`)
themes/            starter themes for `engine new --theme`: docs, business,
                   dashboard
editor/            the visual editor (TypeScript, Svelte, Tiptap); its built
                   bundle is committed under crates/engine-admin/editor-dist/
docs/              the documentation site, built with the engine
deploy/            Caddy front doors; Postgres, Mailpit, MinIO and Dex for
                   the tests (Docker Compose)
bench/             the benchmark against WordPress, Drupal, Astro, Phoenix, Loco, Rails, Hugo, Zola
scripts/           test-postgres.sh, check-queries.sh,
                   check-features.sh, check-a11y.sh, check-editor.sh,
                   build-editor.sh, release.sh, release-tools.sh,
                   sbom.py, check-sbom.py
spec/              the specification
```

## Status

| Area | On `main` |
| --- | --- |
| Render modes | `build` everywhere; `publish` and `request` in `cms`/`app` builds; `request` pages reuse fragments from an in-memory cache (moka) evicted by the same cache tags and change feed as `publish`, never shared across accounts |
| Accounts | Argon2id, server-side sessions, `__Host-` Secure/HttpOnly/SameSite cookies, CSRF on every form, login rate limits, registration (opt-in) with email verification, password reset by email, optional TOTP for every account with QR code and secrets encrypted at rest; single sign-on with OpenID Connect (`oidc`: PKCE, state, nonce, signed ID tokens, linking that cannot take over an account) and SAML 2.0 (`saml`) |
| Admin | Content of every type, taxonomy, revisions, conflict screen, accounts, roles with per-field access, review before publishing with preview, forms and submissions with a form builder, media library, jobs screen, API tokens |
| Forms | Files or admin-made; server-side validation; stored submissions; file uploads (private media); honeypot, time trap and rate limit; receipts and notifications by email; contact, newsletter and multi-step components |
| Jobs and mail | Postgres queue (`FOR UPDATE SKIP LOCKED`), leases, retries with backoff, dead jobs, schedules, graceful shutdown; SMTP via lettre with text + HTML templates; Postgres only |
| Media | Content sniffing (JPEG, PNG, GIF, WebP, PDF; SVG/HTML refused), size and pixel limits, engine-made names, EXIF/XMP stripped, responsive variants, sandboxed serving, `media` content fields |
| Search | PostgreSQL `tsvector`, results without JavaScript; Pagefind for static sites (external tool) |
| API | `/api/v1/` content CRUD, hashed scoped revocable tokens, roles and field rights, mandatory version checks, pagination, rate limits, one error shape |
| Visual editor | `visual-editor` (in `cms`/`app`): a block editor in the admin (Svelte + Tiptap, built at release and embedded; no Node to run or build the engine), live preview rendered by the engine from unsaved blocks with the same validation and sanitising as a save, click-to-edit and drag in the preview, keyboard reordering, design choices only from the site's tokens, version-checked saves with a conflict dialog; block types and components appear without editor changes |
| Components | The spec's whole library: Layout, Navigation, Content, Listings, Forms, Accounts, App UI and Commerce; each with a manifest (version, arguments, editor hints), overridable, scripts only on pages that use them; a gallery in the docs; `engine components [--json]` |
| Themes | `engine new --theme docs\|business\|dashboard`, built only from components |
| Payments | `payments` (PostgreSQL): provider trait, Stripe Checkout, a fake provider, signed webhooks with replay protection, an order state machine run by jobs, cart, order history, admin orders screen |
| Framework | A site can be its own Rust crate with handlers, jobs and mailers; `engine generate` and `engine routes`; live regions over server-sent events; `engine dev` with error pages, a query log that flags N+1 queries and mail previews; `engine console`, seeds and fixtures; a test client and factories; surrogate keys and CDN purge by tag |
| Features | `static` (default, core only), `cms`, `app` presets; every allowed combination compiles (`scripts/check-features.sh`) |
| Data | PostgreSQL only, via sqlx; every statement checked against a migrated database by a catalogue test (`scripts/check-queries.sh`); the `static` preset has no database code |
| Publish target | Local disk with atomic renames, or an S3-compatible bucket (`s3`) uploading only changed objects and invalidating exactly the changed paths at CloudFront or Google Cloud CDN |
| Builds | Parallel rendering; database content read once per build; tag and search indexes written in one transaction |
| Styling / behaviour | TagBrush.css 2.0.1 and TagAction 0.2.0 bundled, served from the site's origin; htmx 2.0.11 bundled with `admin` |
| Checks | `engine check` and `engine dev` run TagCheck 0.1.3; `scripts/check-a11y.sh` runs TagCheck and axe-core over the examples, themes, docs gallery and admin; CI runs fmt, clippy, the PostgreSQL suite, the feature matrix, `cargo audit` and `cargo deny` |

## Where it is going

Versions now have three parts, counted from v0.0.9a. The 0.1 to 0.7
headings in the changelog are milestones from the first build; none of
them was tagged or published.

| Version | What it brings |
| --- | --- |
| v0.0.9a (being built) | Compartments: any feature outside the heart of serving can fail on its own while published pages keep being served, each proved by a fault-injection test. An operator control room that stays reachable under overload. SEO and sharing, sites in several languages, agency features, organisations and teams, passwordless sign-in (passkeys and single sign-on, with email links as a fallback) with the admin on its own origin, notifications and payment gateways |
| v0.1.0 | The proving ground: several sites on a test host, deployed and run by Ingotyard |
| v0.1.x | Hammerwright's own edge server, with a security pipeline in front of the engine, in place of Caddy; scale-out and self-healing; editorial work at scale; enterprise sign-in; Ingotyard as a hosting platform with a load balancer and first-class CDNs; the whole stack run through AI assistants (MCP), with the same scopes, previews and audit as the command line |
| v0.2.0 | A go/no-go gate: signed-in, dynamic pages must stay fast with every security layer on. A first-class page editor |
| v0.9.0b, v1.0.0 | Beta, then general release |

Hosts: Debian for small machines such as a Raspberry Pi, Rocky Linux for
servers and cloud fleets. The design rule throughout: a single small
install never gets heavier or slower to make room for a large one.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and [GOVERNANCE.md](GOVERNANCE.md).
Report security problems privately, as described in
[SECURITY.md](SECURITY.md).

## Development

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test                      # the default (static) engine; no database code
scripts/test-postgres.sh        # every crate and feature, with PostgreSQL and Mailpit
scripts/check-queries.sh        # every engine statement prepares on PostgreSQL
scripts/check-features.sh       # every allowed feature combination compiles
scripts/check-a11y.sh           # TagCheck and axe-core over every site (Node.js)
cargo audit && cargo deny --all-features check
```

Tests that need a database read `ENGINE_TEST_DATABASE_URL` (a `postgres://`
URL; mail tests also `ENGINE_TEST_SMTP_URL` and
`ENGINE_TEST_MAILPIT_URL`) and are skipped without it, so `cargo test
--workspace --all-features` also passes on a machine with no database.
`scripts/test-postgres.sh` starts the `wrought-test-postgres` (port 55432),
`wrought-test-mailpit` (SMTP 51025, API 58025), `wrought-test-minio` (59000)
and `wrought-test-oidc` (Dex, 59110) containers and runs everything against
them. Builds need no database: queries are checked by the catalogue
test, not at compile time (see [databases](docs/content/docs/databases.md)).

Serve the built docs through Caddy, as in production:

```sh
cargo run -p engine-cli -- build --site docs
docker compose -f deploy/compose.yml up -d    # http://127.0.0.1:8790/
docker compose -f deploy/compose.yml down
```

With publish routes, Caddy serves existing files and passes misses to
`engine serve` (`deploy/compose.publish.yml`, port 8791; see
[deployment](docs/content/docs/deployment.md)).

## Licence

The engine (`crates/`) is licensed under the
[GNU Affero General Public License, version 3 or later](LICENSE)
(`AGPL-3.0-or-later`), with an additional permission in
[LICENSE-EXCEPTION.md](LICENSE-EXCEPTION.md) (**draft, pending legal
review**): whatever you build on top of the engine through its extension
interfaces is yours, under terms you choose. That covers an App crate using
the documented `App` registration API, WebAssembly plugins, themes,
templates, components, content and configuration, and programs that talk to
a site over HTTP, the API or MCP. Changes to the engine itself stay AGPL: if
you modify it and let people use it over a network, offer them its source.

The visual editor's sources (`editor/`), the bundled themes (`themes/`) and
the examples (`examples/`) are dual-licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option, as is
[Ingotyard](https://github.com/kovirlabs/ingotyard). Each component's
licence, version and release stage are listed in
[`hammerwright.manifest.toml`](hammerwright.manifest.toml). The bundled TagBrush.css and
TagAction are Apache-2.0; their licence texts are in
`crates/engine-core/vendor/` and are written to every built site under
`/_engine/licenses/`. htmx (bundled by the `admin` feature) is 0BSD; see
`crates/engine-admin/vendor/` (served at `/_engine/ui/htmx-LICENSE.txt`).
