# Contributing to Hammerwright

Thank you for helping. This file says how work flows, what a change needs
before it is merged, and the few project rules that keep the engine lean.
How decisions are made is in [GOVERNANCE.md](GOVERNANCE.md); security
problems go privately, as described in [SECURITY.md](SECURITY.md), never in
a public issue.

## Where things happen

- **Repository:** [github.com/kovirlabs/hammerwright](https://github.com/kovirlabs/hammerwright)
  (issues, pull requests, releases).
- Start with the [architecture guide](docs/content/docs/architecture.md),
  the [specification](spec/) and [DECISIONS.md](DECISIONS.md).

## Finding something to work on

Issues are labelled by area, one label per crate, plus a difficulty:

| Label | Area |
| --- | --- |
| `crate: core` | `engine-core`: config, routes, templates, components, build mode, server |
| `crate: db` | `engine-db`: pools, statements, migrations |
| `crate: content` | `engine-content` |
| `crate: publish` | `engine-publish` (and the S3 target, `engine-s3`) |
| `crate: auth` | `engine-auth` (with its `oidc` module) |
| `crate: admin` | `engine-admin` |
| `crate: forms`, `crate: jobs`, `crate: mail`, `crate: media`, `crate: search`, `crate: api`, `crate: payments` | the crate of that name |
| `crate: cli` | `engine-cli`: commands and feature wiring |
| `area: components` | built-in components and starter themes |
| `area: docs`, `area: ci` | the docs site; CI and release tooling |
| `good first issue` | small, well described, with a pointer to the code; combined with a crate label |
| `help wanted` | the maintainers would welcome a pull request |

`good first issue` issues name the files to change and how to test the
result. If you want to take one, say so in the issue so nobody duplicates
the work.

## The workflow

1. For anything bigger than a bug fix or a docs edit, open an issue first
   and describe the change; a short agreement on the approach saves a
   rewrite.
2. Fork, create a branch, make the change with tests and docs.
3. Run the checks below locally.
4. Open a pull request against `main` that says what changed and why, and
   links the issue. CI runs the same checks.
5. A maintainer reviews. Expect questions; small follow-up commits are fine,
   the branch is squashed or rebased when merged.

Commit messages: a short summary line (imperative, up to about 70
characters), a blank line, then what and why. Prefix the area when it helps
(`publish: retry failed renders on reload`).

## Checks

The Rust version is pinned in `rust-toolchain.toml` (with clippy and
rustfmt); rustup picks it up in this folder, and CI uses the same file.

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test                      # the default (static) engine; no database
scripts/test-postgres.sh        # every crate and feature on PostgreSQL, with Mailpit (Docker)
scripts/check-queries.sh        # every statement prepares on PostgreSQL
scripts/check-refusals.sh       # account pages take the same time with and without an account (run it on a quiet machine)
scripts/check-features.sh       # every allowed feature combination compiles
scripts/check-a11y.sh           # TagCheck and axe-core over the built pages (Node.js)
scripts/check-phone.sh          # every admin page on a phone: tap targets, page size, slow 3G, Arabic (after check-a11y)
scripts/check-editor.sh         # the visual editor in headless Chromium (after check-a11y)
scripts/check-caching.sh        # one refresh shows an edit; 304s and cached assets (Chromium; Caddy in Docker)
scripts/check-front-door.sh     # TLS versions and suites, HTTP/3, HSTS and headers of Caddyfile.tls (Docker)
scripts/check-memory.sh         # idle memory of the cms preset under its budget (Docker)
scripts/check-speed.sh          # requests a second above their floors (Docker)
scripts/check-layers.sh         # each layer of the request path within its limit in bench/layer-budget.toml (Docker; run it on a quiet machine)
scripts/check-app-acceptance.sh # v0.8 acceptance: a generated app tested and served on PostgreSQL (Docker)
cargo deny check && cargo audit # licences, advisories, sources
python3 scripts/check-manifest.py # hammerwright.manifest.toml matches Cargo.toml and the editor
scripts/check-dco.sh origin/main HEAD # every commit signed off (DCO)
```

Doctests run from the temporary folder: where `/tmp` is mounted `noexec`
they fail with only "doctest failed". The test scripts then point `TMPDIR`
at a folder that can run programs; by hand, `TMPDIR=$XDG_RUNTIME_DIR cargo
test` (DECISIONS.md, "A shutdown that waited for the disk; doctests on a
`noexec` /tmp").

`scripts/test-postgres.sh` starts its own containers (`wrought-test-*`, on
localhost ports) with Docker Compose. Tests that need a database read
`ENGINE_TEST_DATABASE_URL` and are skipped without it, so `cargo test`
always works on a machine with nothing installed. Use `-p <crate>` with the
test scripts while you work, the full runs before you push.

### What CI runs

CI runs from three workflows in `.github/workflows/`:

- `ci.yml` runs for every push to `main` and every pull request, including
  ones from forks: formatting, clippy, `cargo test`, the PostgreSQL suite
  and the statement catalogue (against a `services: postgres` container, no
  other test services), the feature matrix, `cargo audit`,
  `cargo deny` and the accessibility checks. All its jobs use the
  `ubuntu-latest` label.
- `host.yml` runs the PostgreSQL suite (with Mailpit and the other test
  containers), the statement catalogue, the idle memory budget
  (`scripts/check-memory.sh`), the speed guard (`scripts/check-speed.sh`),
  the layer budget (`scripts/check-layers.sh`), browser caching through Caddy (`scripts/check-caching.sh`) and the HTTPS
  front door (`scripts/check-front-door.sh`). These need Docker on the
  runner's host, so `host.yml` has **no pull-request trigger**: it runs only
  after a change is merged to `main`, or when a maintainer starts it by
  hand. Run `scripts/test-postgres.sh` locally before asking for a merge.
- `release.yml` runs only for pushed `v*` tags (see
  [releases](docs/content/docs/releases.md)).

### CI runners (for the repository owner)

A workflow file in a pull request can be edited by its author, so the
workflows themselves cannot stop a fork from asking for a powerful runner.
The protection is in the forge and runner settings, which the owner must
make:

- **Sandboxed runners for `ubuntu-latest`.** GitHub's hosted machines, or
  a self-hosted runner that starts a fresh container for every job
  (preferably an ephemeral VM), with no Docker socket mounted, no host
  mode, and nothing secret on the machine. Two `ci.yml` jobs (the
  PostgreSQL suite and the statement catalogue) ask for a `services:
  postgres` container: the runner starts it next to the job, on the job's
  own network, which GitHub's hosted machines do; a self-hosted
  `ubuntu-latest` runner must support service containers without giving
  the job the Docker socket.
- **The host runner (`HAMMERWRIGHT_DOCKER_RUNNER`) never takes jobs from forks.**
  Register a self-hosted runner for this repository only, with a label that
  only `host.yml` uses, and do not give it the `ubuntu-latest` label. Put
  it in a runner group limited to the selected workflows (`host.yml`), with
  "allow public repositories" off. Prefer an ephemeral VM per job there
  too.
- **Maintainer approval for workflow runs from fork pull requests:** set
  "Require approval for all external contributors", and check what a pull
  request changes in `.github/` before approving it.
- **The host runner is never the release runner.** Release builds
  (`HAMMERWRIGHT_RELEASE_RUNNER`) run on a clean, ephemeral machine that runs
  nothing else.

For a faster local build on a slow disk, set
`CARGO_PROFILE_DEV_DEBUG=line-tables-only`.

## Project rules

### Features stay switched off until asked for

Every capability is a Cargo feature of `engine-cli` that switches on its
crate plus an empty marker feature of `engine-core`. Code that is switched
off must not be compiled: the default `static` build has no database,
image or account code (`cargo tree -p engine-cli -e normal` shows no sqlx),
and features that are not compiled in have no routes. A new feature:

- gets its own crate (`crates/engine-<name>/`) depending on `engine-core`,
  not the other way round;
- is added to the feature list in `crates/engine-cli/Cargo.toml` with its
  dependency chain, and its combinations to `scripts/check-features.sh`;
- plugs in through the extension hooks (`SiteExtension`, `PublishTarget`,
  ...; see the architecture guide) behind `#[cfg(feature = ...)]` in the
  CLI.

### SQL goes through the statement catalogue

Never `sqlx::query!`. Declare statements in the crate's `sql` module with
`engine_db::statements!` (one PostgreSQL text each), run them through
`engine_db::Query`, and add migrations under `migrations/postgres/`. The catalogue test
(`crates/engine-cli/tests/queries.rs`) must see every new statement. Content
tables use run-time queries with validated identifiers and bound values
only; never put a value into SQL text.

### Security baseline

Auto-escaping everywhere, no `| safe` in templates (engine-made HTML is
passed as a safe value), CSRF on every form, `__Host-` cookies, secrets
only from environment variables and redacted in `Debug` and errors. A
change that touches accounts, sessions, uploads or the API needs tests that
try to break it.

### The evidence pages

Customers rely on two pages:
[the security overview](docs/content/docs/security-overview.md) and
[the accessibility conformance report](docs/content/docs/accessibility-conformance.md).
A change to sign-in, roles, isolation, encryption, logging, backups,
releases or CI updates the first; a change to the admin's or a theme's
templates or styles updates the second. Do it in the same pull request,
state new gaps as plainly as new features, and set the commit and date at
the top of the page to what you checked.

### Components

Built-in components are templates named `components/<name>.html`, render
complete semantic HTML without JavaScript, follow the site's design tokens,
target WCAG 2.2 AA (checked by `scripts/check-a11y.sh`) and are versioned:
a breaking markup change waits for a major release and gets an upgrade
note.

### Decisions are written down

A significant decision (a new dependency, a schema shape, a security
trade-off, a deviation from the spec) gets an entry in
[DECISIONS.md](DECISIONS.md) in the same pull request: a `###` title, then
**Decision**, **Why** and **Rejected** (the alternatives). User-visible
changes get a line in [CHANGELOG.md](CHANGELOG.md) under "Unreleased".

### Dependencies

Few, maintained and permissively licensed: `cargo deny check` enforces the
licence list, crates.io as the only source and the RustSec advisories. Prefer
what is already in the tree. Say in the pull request why a new crate is
worth it.

### Style

`rustfmt` defaults, clippy clean. Docs, comments and DECISIONS entries in
plain, concise British English, like the existing pages; no emojis.

## Licensing of contributions

The engine is licensed under `AGPL-3.0-or-later` with the extension
exception in `LICENSE-EXCEPTION.md` (a draft, pending legal review); the
editor's sources, the themes and the examples are MIT OR Apache-2.0 (see
`hammerwright.manifest.toml`). A contribution is licensed under the licence
of the part it changes (inbound = outbound), without additional terms or
conditions, and you agree that the engine's extension exception applies to
it.

There is no contributor licence agreement. Every commit in a pull request
from a fork must carry a sign-off under the
[Developer Certificate of Origin 1.1](https://developercertificate.org/):
a last line

    Signed-off-by: Your Name <you@example.org>

matching the commit's author, which `git commit -s` adds. By signing off you
certify that you wrote the change or otherwise have the right to submit it
under the project's licence. The `dco` job in CI checks this; to fix a
missing sign-off, run `git rebase --signoff main` and force-push your branch.

Branches of this repository itself (the maintainer's and the automated
factory's) are not checked. The factory never adds a `Signed-off-by` line, in
anyone's name: a sign-off is a person's certification. For factory work the
maintainer's review and merge is that certification.

## Conduct

Be kind and precise. Criticise code, not people. Maintainers may hide
comments, lock threads or block accounts that harass others; see
[GOVERNANCE.md](GOVERNANCE.md).
