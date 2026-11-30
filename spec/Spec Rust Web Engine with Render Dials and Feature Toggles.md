# Spec: Rust Web Engine with Render Dials and Feature Toggles

One open source Rust engine serves both static sites and full web apps. Each route chooses when it renders, and each capability is a feature you switch on at build time. A site with nothing switched on is a static site generator; switch on accounts, admin and jobs and it becomes a web app. Name: Hammerwright, after the smith who works wrought iron under the hammer: hand-worked, repairable and built to last for decades (the working name was Wrought, "a well-wrought web"). Its companion repo is Ingotyard (working name Bloomery, after the furnace where iron is first made): the OpenTofu and Ansible templates that build the infrastructure Hammerwright runs in.

## Goals

- **One stack for everything:** content sites, documentation, shops and dashboards share one core, one data layer and one template system.
- **HTML first:** server-rendered semantic HTML; JavaScript only as small modules or htmx where a page needs it.
- **Pay only for what you use:** features are Cargo features, so code that's switched off isn't compiled, shipped or attackable.
- **Fast reads by default:** published pages are files on disk served by any web server; dynamic routes render in milliseconds.
- **Community owned:** permissive licence, open governance, no required cloud service or vendor.
- **Runs anywhere:** a single binary, plus PostgreSQL for the database features; fine on a Raspberry Pi or a Proxmox VM.
- **Compartments: a broken feature never takes the site down, and people can always get in.** Modelled on the Apollo guidance computer, where every job was small, did one thing fast and predictably, and ran under a fixed priority. When the computer was overloaded during the landing (the 1202 alarms), it dropped low-priority work and kept flying. Serving published pages is the heart and depends on nothing else. Every other feature (sign-in, editing, forms, payments, search, live updates, mail, a single page's template) is a compartment that can fail on its own. While it is broken the rest of the site keeps serving, and that feature answers with a clear "temporarily unavailable". Unlike a PHP site, where one fatal error can blank every page, no single fault stops the site. The control room (admin sign-in and the operator controls) is the capsule: it has reserved capacity, is never shed, and lets people take manual control when automation is not enough. Decided 2026-11-29; the rules are under v0.9, "Compartments".

Non-goals (for now): a JavaScript front-end framework, a freeform visual page builder (the visual editor below is block-based), multi-region clustering.

## The render dial

Every route picks one of three render modes. The mix decides whether the site acts static, hybrid or app-like.

| Mode | When HTML is made | Stored | Typical use |
| --- | --- | --- | --- |
| `build` | At `engine build` | Files on disk | Docs, marketing pages, blogs with no CMS |
| `publish` | When content changes (Postgres NOTIFY or file watch) | Files on disk, swapped atomically | CMS-driven sites, catalogues, news |
| `request` | On every request | Fragment cache in memory | Accounts, carts, dashboards, search, anything personal |

Rules:

- A route may fall back from `publish` to `request` when its file is missing; the render then writes the file.
- Any request with a session cookie or a query string runs in `request` mode unless the route opts out.
- Every render records cache tags (`i:<type>:<id>`, `c:<type>`, `s:<singleton>`). `publish` uses them to know which files to rewrite; `request` uses them to evict fragments.

Publish target: `build` and `publish` output goes to local disk by default, or to an S3-compatible bucket (`[publish] target = "s3"`) served by a CDN, with CDN invalidation of changed paths after each publish. See the deployment spec for the cloud setup.

## Feature toggles

Features are Cargo features, and each one adds routes, tables and admin screens only when it's on.

| Feature | Adds | Needs |
| --- | --- | --- |
| `core` (always on) | Router, templates, static files, build mode, config | — |
| `content` | Content types, blocks, taxonomy, revisions, slugs | `db` |
| `db-postgres` | Data layer (PostgreSQL), migrations | — |
| `publish` | Publish mode, tag index, NOTIFY listener, atomic writes | `content` |
| `auth` | Accounts, sessions, argon2 passwords, password reset | `db` |
| `roles` | Roles, permissions, per-field access | `auth` |
| `admin` | Server-rendered admin UI for content and users | `auth`, `content` |
| `workflow` | Draft → review → published, preview, notifications | `admin` |
| `forms` | Form builder, validation, submissions, spam guard | `db` |
| `jobs` | Background jobs and schedules on Postgres (`SKIP LOCKED`) | `db-postgres` |
| `mail` | SMTP sending with templates | `jobs` |
| `media` | Uploads, image resizing to disk | `db` |
| `search` | Postgres full-text search, or Pagefind index at build | `content` |
| `api` | JSON API for content types, tokens | `auth` |
| `payments` | Checkout and webhooks through a pluggable provider | `auth`, `jobs` |
| `oidc` | Single sign-on via OpenID Connect | `auth` |
| `realtime` | Live regions: server-sent events driven by the change feed and cache tags, NOTIFY between engine processes | `db` |

Presets bundle common sets: `static` (core only), `cms` (content, publish, admin, workflow, media), `app` (cms plus auth, roles, forms, jobs, mail, api, realtime).

## Names and vocabulary

Decided 2026-11-29. Hammerwright is where the web is forged; Ingotyard is the craft it is forged in, a highly resilient and predictable one, like a spacecraft. The product is durable because it is made in, and run by, a system that behaves like flight software.

- **Forge words for making:**
  - Hammerwright (the engine) and its work: building, publishing, templates, components ("forged" output).
  - The brand stays in this register; no space names for products or crates.
- **Flight words for running and safety:**
  - Ingotyard (the stack) and the operating side use them, where the analogy is exact:
    - compartments (features that fail alone);
    - the control room (operator sign-in and levers);
    - manual override (pausing automation);
    - break-glass (emergency access);
    - preflight (the checks before a deploy: `engine doctor`, TagCheck, the speed guard);
    - go/no-go (release gates);
    - telemetry (health and metrics);
    - the flight recorder (the audit log);
    - abort modes (read-only and published-files-only).
  - The docs page "Built like flight software" explains them.
- **The picture:** a flying juggernaut, a heavy, iron, industrial craft. Its great bay is Ingotyard, where the web is forged. Its control room is a clean, orderly flight deck of gauges, status lights and graphs, like a foundry's control room. The brand art and docs follow the iron outside; the admin and control room follow the calm flight deck.
- **Plain first:** every term is introduced with its plain meaning ("the control room, the admin's operator panel") and command names stay plain. Use a metaphor only where it explains; never rename a plain thing just to fit the theme.

## Architecture

- **Language and runtime:** Rust stable, `tokio`, `axum` for HTTP.
- **Data:** `sqlx`, PostgreSQL only: one SQL dialect, one code path. Static sites need no database at all.
- **Templates:** `minijinja` by default (editable without recompiling); `askama` optional for compiled speed.
- **Cache:** `moka` in-memory fragment cache with tag-based eviction.
- **Front door:** Caddy or nginx serves the output folder and passes misses and dynamic routes to the engine. A built-in static file server covers dev and small installs.
- **Interactivity:** htmx and plain ES modules; islands of any JS library are allowed but never required.
- **Concurrency safety:** optimistic locking with a `version` column on every editable row; saves run in one transaction with their revision row.

Request flow: web server → file on disk (hit) → otherwise engine → route handler → data loaders (record tags) → template → response, written to disk if the route is in `publish` mode.

## Visual editor

An optional TypeScript app gives editors visual, in-place editing. Developers define which blocks exist; editors arrange and fill them. The editor never owns the HTML: it saves a block tree, and Hammerwright renders it.

- **Feature:** `visual-editor`, which needs `admin` and `content`.
- **What it edits:** a page is an ordered tree of typed blocks (hero, text, image, product grid, and so on), saved as JSON through the admin API with the usual version check.
- **Preview:** an iframe rendered by Hammerwright itself from draft data, so what editors see is exactly what ships.
- **Interaction:** click a block in the preview to edit its fields in a side panel; edit text in place; drag to reorder; add blocks from a library.
- **Design guardrails:** styling options come only from the site's design tokens (colours, fonts, spacing), so editors can't break the design.
- **Tech:** TypeScript with Svelte or Lit for the shell, Tiptap (ProseMirror) for rich text.
- **Packaging:** built at release time and embedded in the Rust binary as static assets; running a site never needs Node.
- **Blocks:** each block type = a type file (fields) + a template (markup) + optional editor hints (icon, preview thumbnail, field layout).
- **Rendering modes:** unaffected; publish and build modes render block trees like any other content.

## Built-in component library

Hammerwright ships a library of ready-made components inside the binary, so most sites and apps need no developer. Each component is a block type plus a template plus optional behaviour, usable from templates and from the visual editor.

| Group | Components | Needs feature |
| --- | --- | --- |
| Layout | Section, columns, grid, stack, container, spacer, divider | `core` |
| Navigation | Header, menu, mobile menu, breadcrumbs, footer, pagination, tabs | `core` |
| Content | Hero, rich text, image, gallery, video embed, quote, card, accordion, call to action, timeline | `core` |
| Listings | Content list, filtered list, tag cloud, related items, search box and results | `content`, `search` |
| Forms | Contact form, newsletter signup, multi-step form, file upload | `forms` |
| Accounts | Login, register, password reset, profile, account menu | `auth` |
| App UI | Data table (sort, filter, paginate), stat card, chart, alerts, modal, toast, empty state | `request` routes |
| Commerce | Product card, product grid, cart, checkout summary, order history | `payments` |

Design rules:

- **HTML first:** every component renders complete, semantic HTML on the server and works without JavaScript.
- **Progressive enhancement:** interactive parts (tabs, modal, data table sorting, mobile menu) are small, dependency-free custom elements (web components) that upgrade the server HTML.
- **Theming:** styling comes from design tokens as CSS custom properties; a site sets colours, fonts, radius and spacing once, and every component follows.
- **Overridable:** a site can override any component by placing a template with the same name in its own `templates/components/`; the built-in one is the fallback.
- **Accessible:** target WCAG 2.2 AA, with keyboard support, focus handling and ARIA patterns, tested in CI with TagCheck (axe-core as a second opinion).
- **Lean:** only components for features compiled in are included; JavaScript for a component loads only on pages that use it.
- **Versioned:** components follow semantic versioning; breaking markup changes only in major releases, with an upgrade note.

### Default styling and behaviour: the Tag stack

Unless a site needs something custom, components use the Kovir Labs Tag stack, so plain semantic HTML looks and behaves right with no classes and no framework.

| Layer | Default | Role in Hammerwright |
| --- | --- | --- |
| Styling | TagBrush | Classless CSS for semantic tags; Hammerwright's design tokens map onto TagBrush's custom properties |
| Behaviour | TagAction | Expected behaviour for tags (dialog, details, table sort, forms, password toggle, code copy, time, nav, heading anchors and more), replacing most bespoke component scripts |
| Checks | TagCheck | Semantic HTML checker with ADA checks for contrast and visibility; runs on every render in \`engine dev\`, as \`engine check\` over the built site, in CI, and in the visual editor to warn editors before they publish |

- **Components lean on tags:** templates emit semantic elements (`dialog`, `details`, `table`, `nav`, `form`) and let TagBrush and TagAction do the work; custom elements are only for what the Tag stack doesn't cover.
- **Bundled:** pinned versions of TagBrush and TagAction ship inside the binary and are served from the site's own origin, with no CDN required.
- **Swappable:** styling and behaviour are providers set in `site.toml` (`[ui] css = "tagbrush"`, `behaviour = "tagaction"`); a site can switch to another classless library, its own CSS, or none.
- **Upstream first:** fixes found while building Hammerwright components go back to the Tag repos, so both projects improve together.

Starter themes: two or three complete themes (documentation, business site, app dashboard) built only from these components, shipped with `engine new`.

## Project layout

A Cargo workspace keeps each feature in its own crate, so contributors can work on one area without touching the core.

```
engine/
  crates/
    engine-core/      # router, config, render modes, tags, templates
    engine-db/        # sqlx pool (PostgreSQL), migrations
    engine-content/   # content types, blocks, taxonomy, revisions
    engine-publish/   # NOTIFY listener, tag index, atomic writer
    engine-auth/      # accounts, sessions, roles
    engine-admin/     # admin UI (minijinja + htmx)
    engine-forms/ engine-jobs/ engine-mail/ engine-media/ engine-search/ engine-api/
    engine-cli/       # the `engine` binary
  examples/
    static-blog/  cms-site/  small-app/
  docs/           # built with the engine itself, build mode
```

## Site configuration

A site is a folder with `site.toml`, `templates/`, `content/` (for file-based content) and `migrations/`.

```toml
[site]
name = "Example"
base_url = "https://example.org"
output = "public"

[database]
url = "postgres://engine@localhost/example"

[render]
default = "publish"

[[routes]]
path = "/"
template = "home.html"
mode = "publish"

[[routes]]
path = "/account/*"
mode = "request"
requires = "auth"
```

Content types are declared in `types/*.toml` (fields, relations, validation). The engine generates migrations and admin forms from them, the way Drupal's content types worked.

## Command line

- `engine new <name> --preset static|cms|app` creates a site from an example.
- `engine dev` runs with live reload of templates and content.
- `engine build` renders every `build` and `publish` route to the output folder.
- `engine serve` runs the server, the publish listener and jobs.
- `engine migrate` applies schema changes; `engine types sync` generates migrations from type files.
- `engine rebuild [--tag <tag>]` re-renders everything, or only pages with a tag.

## Security baseline

- Auto-escaping templates; CSRF tokens on every form; secure, HttpOnly, SameSite session cookies.
- Argon2id passwords, login rate limits, optional TOTP 2FA for admin roles.
- Features not compiled in have no routes, so nothing to probe.
- `cargo audit` and `cargo deny` in CI; signed release binaries; a SECURITY.md with a private reporting address.

## Prototype roadmap

1. **v0.1, static:** `core`, build mode, minijinja templates, Markdown content, `engine new/dev/build`.
   - [ ] Builds the project's own docs site
2. **v0.2, publish:** `db-postgres`, `content`, `publish` with NOTIFY and tag index.
   - [ ] An edit rewrites only the affected pages
3. **v0.3, admin:** `auth`, `roles`, `admin`, revisions with optimistic locking.
   - [ ] Two editors saving the same item get a conflict, not an overwrite
4. **v0.4, app:** `request` mode with fragment cache, `forms`, `jobs`, `mail`.
   - [ ] The `small-app` example runs logins, a form and an emailed receipt
5. **v0.5, polish:** `media`, `search`, `api`, SQLite parity (SQLite was removed again in v0.8), benchmarks published.
6. **v0.6, completion:** full component library, starter themes, S3 publish target, `oidc`, `payments` (provider trait), Postgres query optimisation, CI with accessibility checks, community files.
   - [ ] `engine new` with every preset and theme builds and passes TagCheck
7. **v0.7, visual editor:** `visual-editor` as specified above.
   - [x] An editor rearranges blocks in the preview and publishes without touching a template
8. **v0.8, framework:** what a single developer or small agency gets from Rails or Django, so Hammerwright can replace them for custom apps.
   - **App crate API:** a site can be its own Rust crate that registers handlers, queries, jobs, hooks and CLI tasks on the engine; compile-time crates are the plugin model.
   - **Generators:** `engine generate` scaffolds types, routes, handlers, forms, jobs and mailers.
   - **One database:** `jobs`, `mail` and real-time run on the site's PostgreSQL, so an install needs no Redis or second store. (This item said "SQLite everywhere" until the decision below.)
   - **Real-time:** server-sent events (and WebSockets where needed) with htmx, driven by the same change feed and cache tags as publish.
   - **Developer experience:** rich dev error pages, query log with N+1 detection, `engine routes`, `engine doctor`, `engine console` (query and content shell), mail previews in the browser, seeds, fixtures, a test client and factories.
   - **Small host:** a Raspberry Pi class machine (4 to 8 GB RAM, NVMe storage) serves several sites without noticeable latency. Decided 2026-11-26.
     - **Disk is first class.** Published files on fast local storage remain the main serving strategy for the whole stack. NVMe is assumed (a Pi takes an NVMe HAT); the design is not bent to suit SD cards.
     - **Pre-compressed files:** every published text file is written with gzip and Brotli copies beside it, in the same atomic swap. The front door serves the compressed copy first. An edit recreates the copies for exactly the files it changes; nothing is compressed per request.
     - **One database engine: PostgreSQL, with no-setup installs kept.** Direction set 2026-11-26; decided and done 2026-11-28 (SQLite removed): every query is written, tested and tuned once, for PostgreSQL. The split is by flavour: the `static` preset is built from files and needs no database at all, so it is the no-setup install; the `cms` and `app` presets come with PostgreSQL, set up for the user either in Docker (a compose file written by `engine new`, started with one `docker compose up`) or pointed at a dedicated server, and growth is a change of connection address with no change of SQL dialect. SQLite support is removed; a `site.toml` that still names a SQLite database is refused with a message saying what to do. `engine new --preset cms|app` writes the site's own `compose.yml` (PostgreSQL in Docker, local port, generated password) and points `[database] url` at it. A site can start as `static` and add PostgreSQL later without rewriting content. An embedded PostgreSQL (PGlite) was evaluated as a no-setup option for `cms` and not adopted (DECISIONS.md, "PGlite evaluation"). On a small host, one PostgreSQL server is shared by all sites (a database per site), sized by the machine-scaled limits.
     - **Start on demand:** the engine can be started by the first request that needs it (socket activation) and exit after a quiet period; published pages are served with the engine stopped. Cold start target: under 200 ms. For `cms` sites the engine's own PostgreSQL sleeps with it: it is started when the engine wakes (an editor logs in, a form is submitted, a scheduled publish is due) and shut down cleanly after the quiet period, so an idle site uses no database memory. Public form posts always go straight to the database when it is up, with no extra disk write on that path. Only when the database is asleep or unreachable does a fallback handler catch the post: it is saved durably to a spool on disk, acknowledged to the visitor at once, and written to the database in order, exactly once, as soon as the database is up; the same handler covers a database outage. `app` sites and shared database servers stay running by default. The idle watchdog is a host-level setting: the hosting admin turns it on or off and sets the quiet period, for the whole host and per site, separately for the engine and for its PostgreSQL; a site owner cannot override the host's choice. The wake-up time is measured and published.
     - **The rule:** never trade performance for resource saving or to fit smaller hardware; always use the resource-efficient and fast method. The same binary must suit a hosting company's fleet, a large agency's servers, a NUC, a consumer PC and a single-board computer.
     - **Limits scaled to the machine:** worker threads, connection pools, caches and queues are capped in bytes and sized automatically from the resources actually available (CPU count and memory, honouring container limits), so a large server uses its capacity and a small one is not overrun. There is no separate "small" mode to choose; every limit can be overridden in configuration, and `engine doctor` prints the values chosen and why. Heavy background work (images, bulk publish) is throttled so it cannot starve serving.
     - **Fast encryption:** the shipped front-door configuration uses TLS 1.3, elliptic-curve certificates, modern AEAD cipher suites (AES-GCM where the CPU accelerates it, ChaCha20-Poly1305 where it does not), session resumption and HTTP/3.
     - **Browser caching without manual purges:** a page refresh is always enough to see an update.
       - Assets (CSS, JS, fonts, images, media variants) are served from content-hashed URLs with `Cache-Control: public, max-age=31536000, immutable`; changing a file changes its URL, and publish rewrites the references.
       - HTML and other un-hashed documents (feeds, sitemaps) are served `Cache-Control: no-cache` with a strong content-derived `ETag`, so browsers revalidate every time and get a `304` when nothing changed. Each compressed encoding has its own `ETag`, with `Vary: Accept-Encoding`.
       - Request-rendered pages derive their `ETag` from the versions of the cache tags they depend on, so revalidation is answered without rendering; personalised responses are `private`.
       - Shared caches and CDNs receive the page's cache tags as surrogate keys (`Cache-Tag` / `Surrogate-Key`) and are purged by tag on publish, with a short `s-maxage` plus `stale-while-revalidate` as the fallback where tag purge is unavailable.
       - No service worker caches pages by default.
     - [x] After any edit, one refresh in a browser that had the page and its assets cached shows the new content, with unchanged assets served from cache and no manual purge (`scripts/check-caching.sh`, through `engine serve` and Caddy, with and without `[cache.cdn]` surrogate keys; purge by tag through the job queue in `crates/engine-cli/tests/cdn.rs`)
     - **Disk to memory:** rely on the operating system's page cache first; measure before adding anything. Add engine-side work (zero-copy file sends, read-ahead of hot files after publish) only where a benchmark on NVMe shows a gain.
     - **ARM builds:** `aarch64` binaries are released with the others and run the full test suite.
     - [ ] Ten sites on one Raspberry Pi 5 with NVMe: memory, p50/p99 response time and power at the wall are measured on real hardware and published
     - [ ] Ten sites sharing one PostgreSQL server on a small host: total database memory is measured and published
   - [x] A custom app with its own handler, job and mailer is scaffolded, tested and running on PostgreSQL alone (no Redis, no second store) (`scripts/check-app-acceptance.sh`, host CI)
9. **v0.9, agency:** the rest of the Rails and Django toolkit, plus first-class payment gateways.
   - **Internationalisation:** translations, locale-aware dates and numbers, time zones, translated content and URLs.
   - **Model lifecycle:** validations, hooks/signals, data migrations, rollback, outbound webhooks, audit log.
   - **Contrib set:** RSS/Atom feeds, redirects manager, flash messages, admin list filters, bulk actions and inline editing, CSV import/export, object-level permissions.
   - **Compartments (graceful degradation).** The owner's rule from the Goals, made concrete and tested. It is done early in v0.9 so every later feature is built inside it.
     - **Isolation:**
       - A panic, error or timeout in one feature's handler, hook, job or template ends that request or job only, never the process.
       - A template that fails to render keeps its last good published copy and is reported; the rest of a build or publish carries on.
     - **Bulkheads:**
       - Each feature has its own share of the database pool, its own job workers and queue, and its own deadlines and memory caps.
       - One feature that is slow or stuck cannot use up the connections, threads or memory others need.
     - **Circuit breakers per feature:**
       - Repeated failures mark a feature as degraded.
       - Its routes then answer quickly with a styled "temporarily unavailable" page (or a JSON error) instead of piling up.
       - It is probed and brought back automatically when it recovers.
     - **Start degraded, not down:** a feature that cannot start (a missing payment key, a failing migration of its own, an unreachable service) is left switched off and reported by `engine doctor` and the health endpoint. The engine and every other feature still start.
     - **Priorities like the guidance computer:** work has fixed priorities, in order:
       1. published pages and the control room (below);
       2. health;
       3. sign-in for visitors;
       4. pages rendered per request;
       5. content editing;
       6. background jobs.
       Under overload the lowest priorities are shed first and the highest are always served.
     - **The control room: the capsule.** Admin sign-in and the operator controls must stay reachable when everything else struggles: overload, a failing feature, or an attack. People can then get in and put things right by hand when self-healing does not. It is the Apollo P66 idea, where the crew took manual control of the landing.
       - **An instrument panel, like a foundry's control room:**
         - a status light for each compartment (up, degraded, off);
         - gauges for the database pool, memory, disk, the job queue and the shedding level;
         - live graphs of requests, latency and errors;
         - the levers next to the readings they act on.
         The look is clean, calm and spare, a bright, orderly flight deck inside the heavy industrial craft. Every reading is also available as text, for screen readers and small screens. It is built from Tag stack components with minimal custom CSS and JavaScript. Its live readings come from the real-time feed (v0.8), and the panel still works, refreshed on reload, when that feed is down.
       - **Reserved capacity:** a few database connections, threads and memory are kept for the control room alone and are never shed. Its pages are small, rendered without any optional feature, and depend on no compartment but sign-in for operators.
       - **Its own door:**
         - Optionally on a separate management address or port, allow-listed or reached over a VPN, so a flood or attack on the public site does not reach it.
         - It is never cached by a CDN.
         - It is protected by passkeys or 2FA, short sessions and a re-check of credentials for each dangerous action.
       - **Break-glass access:** from a shell on the host, `engine control` gives the same levers, and `engine admin break-glass` issues a one-time, short-lived sign-in link. Both work while the database is down, using a credential kept on the host. Their use is logged and alerted.
       - **The levers:** manual controls over the whole ship, each one recorded in the audit log, with reverse and preview where possible:
         - switch any compartment off or on;
         - put a site into read-only or published-files-only mode;
         - set the shedding level by hand;
         - pause or resume job queues, publishing and editing;
         - tighten rate limits;
         - block addresses, networks or countries, or turn on an "under attack" challenge for every visitor;
         - revoke every session and token;
         - rotate secrets;
         - roll back to the previous release;
         - purge the CDN.
         The levers for later milestones join as those land: database failover (v1.1), scaling pools (v1.7) and restoring a backup (v1.1).
       - **Manual over automatic:** operators can pause self-healing (v1.1) or the scaler (v1.7) for a site or the host. Automation never undoes an operator's change while it is paused.
       - **Two people for the most dangerous levers** (optional): restore, failover and revoke-all can require a second operator to approve.
       - [x] While the public site is flooded past capacity and two compartments are failing, an operator signs in within five seconds, switches the site to published-files-only, blocks the flood's source and brings the compartments back. A break-glass sign-in works with the database stopped. (`scripts/check-control-room.sh`, host CI)
     - **Visible:** the health endpoint and the admin show each compartment as up, degraded or off, with the reason.
     - [x] A fault-injection suite in CI breaks each feature in turn (panic, database error, timeout, misconfiguration, exhausted pool). For each, published pages, the health endpoint and every other feature keep working, and the broken one answers "temporarily unavailable" and recovers on its own when the fault is removed. (`scripts/check-compartments.sh`, host CI)
   - **SEO and sharing:**
     - Open Graph and social-card images generated at publish from a template, as published files.
     - Structured data (JSON-LD) from content types.
     - Canonical URLs.
     - `hreflang` alternates for translated pages, with internationalisation.
     - Sitemaps and feeds kept in step.
     Added 2026-11-29.
   - **Agency operations:** multi-tenancy (many client sites from one install), encrypted credentials, feature flags, health-check endpoint, structured logs and error-reporting hooks, OpenAPI docs for the API.
   - **Organisations and teams:** accounts that belong to organisations, invitations by email, roles per organisation, an owner hand-over, and a personal or organisation subscription through `payments`. This is the base an app sells from, and it comes with the generators (`engine generate app --organisations`). Added 2026-11-29.
   - **Account security:**
     - Passkeys (WebAuthn) beside username and password and TOTP, with recovery codes.
     - Protection against credential stuffing: per-account and per-network throttles, and lockout with notice to the owner.
     - Refusal of known-breached passwords, checked against a downloaded hash list so no password or hash prefix leaves the server.
     - A privacy-friendly bot challenge for forms and sign-ups: proof of work, with no third-party script.
     Added 2026-11-29.
   - **Uploads and user content:** malware scanning of uploads (ClamAV in the Ingotyard stack, optional), file-type checks by content not name, and a moderation queue for comments, reviews and other content visitors submit. Added 2026-11-29.
   - **Inbound email:** route received mail to handlers.
   - **Mail deliverability:**
     - `engine doctor` checks the sending domain's SPF, DKIM and DMARC records and says what to add.
     - DKIM signing when the engine sends directly.
     - Bounce and complaint webhooks from the mail provider feed a suppression list.
     - Transactional and bulk mail go out as separate streams.
     - Every mail is traceable from the admin.
     Added 2026-11-29.
   - **Notifications:**
     - One API for email, in-app messages, browser push (Web Push, with keys generated per site) and SMS, behind a provider trait.
     - Per-user preferences and quiet hours.
     - Digests.
     - Delivery through the job queue.
     Added 2026-11-29.
   - **Payment gateways:** first-class Stripe (including ACH) and PayPal integrations behind the `payments` provider trait, for orders, donations, subscriptions and ticketing.
   - [ ] One install serves two client sites in two languages, each taking a payment through a different gateway
   - [ ] A member of an organisation signs in with a passkey, invites a colleague, and gets a booking reminder by mail and browser push; a scripted credential-stuffing run is throttled without locking out the real user
10. **v1.0, release:** everything through v0.9 finished, stable and documented. No new features.
    - The rename (engine: Hammerwright; serving stack: Ingotyard), crates and signed binaries published for x86-64 and `aarch64`.
    - A stability promise: semantic versioning, a documented upgrade path between releases, and database migrations that run forward without manual steps.
    - Benchmarks re-measured on the released binary and published with their method.
    - [ ] A new user installs from the published release and has a `cms` site live by following the docs alone
    - **Proving ground.** Most of the v1.0 phase is testing, benchmarking and tuning against real sites. Four sites of the kinds Hammerwright is for run together on one Linux test host. All four are in Docker and deployed with Ingotyard. Visitors are simulated from several machines. Decided 2026-11-29.
      - **Test host.** A Linux system container (LXD) on the development server, with Docker inside it, sized and limited like a small cloud server. It has its own network and its own Docker daemon, so it never shares containers, ports or volumes with anything else on the server. If nested Docker is not reliable, an LXD virtual machine is used instead (the server supports nested virtualisation), and failing that a VM on the hypervisor. The host is built and torn down by an Ingotyard rollout script, so a run can be repeated from nothing.
      - **The four sites.**
        - **Static:** a documentation and blog site from the `static` preset. No database.
        - **CMS:** a `cms` site with several editors, scheduled posts, media and search.
        - **Page editor:** a marketing site built and edited with the visual editor: blocks rearranged and published without touching a template.
        - **Web app ("members and bookings"):** an `app` site and its own app crate. Visitors sign up and log in with a username and password. Mail verification and password reset go through a local mail catcher, and two-factor sign-in is optional. Members manage a profile, book places on events or classes with a fixed capacity, cancel, and join a waiting list that fills freed places in order. Seat counts update live on open pages. Reminder and confirmation emails go through the job queue. Paid places and donations go through Stripe and PayPal in their sandbox modes (the fake provider until the owner supplies sandbox webhooks). Staff manage events, members, bookings and refunds in the admin.
      - **Admin that is easy to work with.** Each site's admin is reviewed and refined as its own task. Navigation starts from tasks ("write a post", "add an event", "refund a booking"), not tables. Lists filter and search, and forms validate inline. Errors say what to do next. It works at phone width and by keyboard. A set of common tasks is timed in walkthroughs before and after the refinements, and TagCheck and axe report no errors.
      - **Light theme.** The four sites are styled with the Tag stack components and design tokens. Custom CSS and JavaScript are kept to what a site cannot do with components; each site's custom CSS and JS are measured (compressed bytes) and published with the results.
      - **Addresses.** Each site has its own local name under `.test` (for example `blog.hammerwright.test`), served over HTTPS (HTTP/3 included) by the Ingotyard front door with Caddy's local certificate authority. Client machines get the names through a hosts-file entry or local DNS, and trust the local root certificate. No public domain, ACME or CDN.
      - **Simulated traffic.** Load-generator containers play scripted visitors: readers browsing and searching, members signing up, logging in, booking and cancelling, editors editing and publishing, form senders, live-page subscribers, and payment flows against the sandbox or fake provider. Each container runs a share of the visitors, and several run at once. They run on the test host's machine and on a second machine on the local network (Windows with Docker Desktop, through an Ingotyard Windows rollout), so the traffic also crosses a real network. Runs include:
        - a ramp to the point where latency or errors rise;
        - a soak of at least 24 hours;
        - a spike;
        - wake-from-sleep, with start on demand and the sleeping database switched on for the static and cms sites.
        Every run records p50, p95 and p99 latency, the error rate and throughput per scenario, and the CPU, memory, disk and database figures of the host, and the energy used, measured from the processor's energy counters (RAPL) where the host exposes them and by a wall meter where one is available, published as energy per thousand requests per site. A run is reproducible from one command, and the results are charted and published with their method.
      - **Tuning.** The owner's 2026-11-27 rule of no tuning passes before v1.0 ends with this phase. Problems the proving ground shows are fixed and re-measured there: the published-file regression of 2026-11-28, the gaps to Loco, and anything new. Each fix keeps the speed guard green and may raise its floors.
      - [ ] The four sites run on the test host from an Ingotyard rollout started from nothing, reachable by name over HTTPS from the second machine
      - [ ] A member signs up, logs in, books a paid place through a sandbox gateway, gets the confirmation mail, and staff refund it from the admin
      - [ ] Ramp, 24-hour soak, spike and wake-from-sleep runs from both machines are measured and published, with no errors below the stated capacity
      - [ ] The timed admin walkthroughs improve, and every site has no TagCheck or axe errors
    - **Known performance gaps carried past v1.0.** Measured on the benchmark machine with isolated cores (DECISIONS.md, "Known performance gaps carried past v1.0"). The owner decided on 2026-11-27 that there are no further tuning passes before v1.0; the speed guard (`scripts/check-speed.sh`, CI) protects the current numbers from regressions.
      - Article rendered per request: 1,624 requests a second, against Loco's 1,766 (benchmark run of 2026-11-28; 1,360 to 1,670 in the runs of 2026-11-27).
      - Listing: 1,534 a second, against Loco's 2,781.
      - Search: 1,108 a second, against Loco's 2,246. Loco and Phoenix do no ranking, no snippets and no result count.
      - Building 1,000 Markdown articles on one core: 1.13 s with the pre-compressed copies, 0.68 s without, against Hugo's 0.74 s and Zola's 0.69 s.
      - Unexplained: the search-index phase of a build creeping from 0.74 s to 1.25 s over 25 builds, seen in the benchmark stack only; and a 19 % difference in the article figure between two otherwise comparable runs (the 2026-11-28 run, 1,624, falls inside that spread).
      - Measured 2026-11-28, not investigated: published files through `engine serve` 6.5 % (article) and 9.7 % (listing) slower than on 2026-11-27, and the request-mode engine holding 16 MiB after its load tests (11 MiB before).

### After v1.0: closing the gap to enterprise systems

Decided 2026-11-27 (v1.7 and v1.8 added 2026-11-29): v1.0 ships first; the milestones below follow it. They list what enterprise platforms (Adobe Experience Manager, Sitecore, Drupal with a CDN, WordPress VIP, headless CMS plus a front-end host) provide that Hammerwright and Ingotyard do not yet. The order is by how much each gap blocks a growing customer; it can change with demand. The small-host rule still applies to all of it: nothing here may make a single small install heavier or slower, so each item is a feature toggle or a separate Ingotyard component.

11. **v1.1, scale-out and high availability.** Gap: one engine process and one database per site; a failed machine means downtime.
    - **Several engine nodes:** any number of engine processes behind a load balancer, with sessions, jobs, locks and the fragment cache held in PostgreSQL or shared storage, never in one process's memory.
    - **One publisher at a time:** a leader lock so exactly one node publishes; every node serves. Published output goes to shared or replicated storage (object storage, or a replicated folder) with the same atomic swap.
    - **Database resilience:** streaming replication with automatic failover, read replicas for request-rendered pages, and connection pooling (PgBouncer or equivalent) in the shipped Ingotyard configuration.
    - **Zero-downtime deploys:** rolling restarts and migrations that old and new binaries can both run against.
    - **Backup and restore:** scheduled backups with point-in-time recovery for the database, media and published output, and a restore that is tested automatically.
    - **Multi-region delivery:** published files replicated to more than one region behind a CDN, with tag purge reaching all of them.
    - [ ] Under load, one engine node and then the primary database are killed; no published page fails, and editing resumes without manual steps
    - [ ] A restore from backup to an empty machine is run in CI and produces the same published output
    - **Self-healing.** The stack notices known failures and fixes them without a person, on a single small host as well as in a fleet. It starts from what v0.8 already does: reconnecting to the database, spooling form posts, answering from published copies while the database is down, start on demand, and releasing stuck jobs. Every automatic fix is logged in the audit log (v0.9) and the health report. Fixes are rate-limited so the system cannot flap. When a fix fails or keeps recurring, the system stops and alerts a person. Anything that could lose data, such as failing over to a lagging replica or deleting files, needs a person's approval. Decided 2026-11-29.
      - **Processes:** supervised restarts with backoff. A crash loop after a deploy or configuration change rolls back to the last version that passed its health check.
      - **Health:** separate liveness (the process runs) and readiness (it can serve this site) checks. A node that fails readiness leaves the load-balancer pool (v1.7) and rejoins when it passes.
      - **Dependencies:** circuit breakers around mail, payments, CDN, webhooks and object storage. Work for a failing service waits in the job queue instead of failing requests. Jobs that fail permanently go to a dead-letter list with one-click retry. Expired locks and jobs whose workers died are reclaimed.
      - **Resources:**
        - Disk watermarks: at the first, caches and old logs are cleared and heavy background work pauses. At the second, uploads and builds are refused with a clear message before the disk fills.
        - Memory pressure sheds caches and then heavy work before the kernel would kill anything.
        - Overload sheds the lowest-priority requests with `503` and `Retry-After`, never published pages.
      - **Data integrity:**
        - Published output is checked against its manifest (sizes and hashes) on a schedule and after a crash; missing or damaged files are rebuilt.
        - The search and tag indexes are checked and rebuilt when they disagree with the database.
        - `engine doctor --repair` runs the same checks on demand.
        - PostgreSQL bloat, unused indexes, autovacuum and replication lag are watched. A failed primary is replaced by a caught-up replica (v1.1), and a new host replaces a failed one (v1.7).
      - **Certificates and secrets:** expiring certificates are renewed with retries and alerted on well before expiry, and secrets close to rotation dates are flagged.
      - **Security:** advisories for the dependencies are checked daily. A patched release reaches hosts through the staged fleet updates (v1.5), with rollback.
      - **Diagnosis by an assistant:** for failures with no known fix, the v1.8 MCP tools let an assistant read health, logs and metrics and propose a fix that a person approves.
    - [ ] In a soak run with injected faults (a full disk, the database killed, a crash-looping deploy, a corrupted published file, a dead mail server), every fault is healed or safely contained without a person, no published page fails, and each action is in the audit log
12. **v1.2, editorial at scale.** Gap: the workflow is draft, review, published for one item at a time.
    - **Configurable approvals:** multi-step workflows per content type and section, with assignments, due dates, comments and notifications.
    - **Releases:** a set of changes across many items scheduled, previewed as a whole site, published together and rolled back together; scheduled unpublish and embargo.
    - **Translation workflow:** on top of v0.9 internationalisation: per-locale status, side-by-side translation, fallbacks, export and import in XLIFF for translation vendors.
    - **Asset library:** a full digital asset manager: metadata, rights and expiry dates, usage tracking ("where is this used"), focal points, renditions, bulk upload, folders and search.
    - **Content reuse across sites:** shared content and components between sites in one install, with local overrides.
    - **Environments:** content and configuration moved between development, staging and production in a controlled way.
    - **Quality checks before publish:** broken links, missing alt text, accessibility and SEO checks as gates in the workflow.
    - [ ] A twenty-page campaign in two languages is approved by two roles, previewed whole, published at a set time and rolled back in one action
13. **v1.3, identity, governance and compliance.** Gap: OIDC sign-in and an audit log exist (v0.6, v0.9); enterprise buyers ask for much more on paper and in the product.
    - **Enterprise sign-in:** SAML alongside OIDC, SCIM user provisioning, group-to-role mapping, enforced 2FA and session policies.
    - **Hammerwright as an OAuth 2.1 authorisation server:** a site can issue scoped tokens to other apps acting for a user, with PKCE, consent screens, token revocation and dynamic client registration. Remote MCP clients (v1.8) sign in this way, so v1.8 depends on it. Added 2026-11-29.
    - **Fine-grained permissions:** roles scoped per site, section, locale and workflow step.
    - **Audit and retention:** an append-only audit log that can be exported to a SIEM; retention rules, legal hold, and content archiving.
    - **Privacy tooling:** export and erasure of a person's data, consent records, data-residency controls.
    - **Data protection:** encryption at rest for database, media and backups; secrets from a key-management service or vault.
    - **Supply chain:** a software bill of materials and reproducible builds with every release.
    - **Evidence:** an independent penetration test, a published accessibility conformance report for the admin and the default themes, and the controls a hosted offering needs for SOC 2 and ISO 27001 (organisational work, tracked here so it is not forgotten).
    - [ ] A security questionnaire from a large customer can be answered from published documents
14. **v1.4, personalisation, experiments and insight.** Gap: pre-built files are the same for every visitor.
    - **Segments on pre-built pages:** variants built ahead per segment and chosen at the front door or CDN edge, plus small request-rendered fragments inside a published page, so personalisation does not turn every page into a request-rendered one.
    - **Experiments:** A/B and multivariate tests with variant assignment, results and a clean way to end a test.
    - **Analytics:** first-party, privacy-respecting page and conversion statistics in the admin, with no third-party script needed.
    - **Real-user monitoring:** Core Web Vitals (LCP, INP, CLS) from real visitors, first-party and sampled, shown per page in the admin. A regression in the field is flagged the way the speed guard flags one in CI. Added 2026-11-29.
    - **Search at scale:** facets, synonyms, typo tolerance and relevance tuning; an optional external search engine behind the same interface.
    - **Search by meaning, in the same database:** embeddings stored with pgvector beside the full-text index, with hybrid ranking. Embeddings are made by a local model by default or by a hosted one if configured, and are updated through the job queue on publish. Added 2026-11-29.
    - **AI help for editors:** suggested alt text, summaries, titles and draft translations, always shown for a person to accept, working with local models as well as hosted ones, and marked in revisions. Added 2026-11-29.
    - **Marketing connections:** CRM, email-marketing and consent-platform integrations through the app crate API.
    - [ ] A page shows two variants to two segments while its unpersonalised parts are still served as files
15. **v1.5, hosting platform (Ingotyard).** Gap: Ingotyard is a serving stack an administrator sets up by hand; hosting companies need a product they can run a fleet on. This list is drawn from comparison with commercial platforms and must be checked against the Ingotyard repository before work starts.
    - **Control plane:** an API and panel to create, clone, suspend, move and delete sites; custom domains and certificates automated at scale.
    - **Tenant isolation:** per-site resource limits and quotas (CPU, memory, disk, bandwidth) enforced by the host, so one site cannot starve the rest.
    - **Metering and billing hooks:** usage per site exported for a host's billing system; white-label branding.
    - **Edge protection:** web application firewall rules, rate limiting, bot and denial-of-service controls in the shipped front door.
    - **CDN integration:** tag purge wired to several CDN providers, not only one. Bunny and Cloudflare come first, as full integrations, in v1.7.
    - **Observability:** metrics, traces and logs in OpenTelemetry form, shipped dashboards and alerts, per-site health and uptime.
    - **Status pages:** a public status page per site, and one for the host, fed by the health checks and by checks from outside, with incident notes. Added 2026-11-29.
    - **Energy and cost per site:** energy used (from processor counters or the host's power meter) and resource cost per site and per thousand requests, shown in the admin and exported with metering, so hosts and owners can see and reduce it. Added 2026-11-29.
    - **Fleet updates:** staged rollouts of engine and stack updates with automatic rollback.
    - **Environments for customers:** one-step staging copies and push to live.
    - **Preview environments per change:** each pull request (or each set of changes) gets a short-lived site at its own address, with seed or anonymised data, for a client to review, removed when the change is merged or closed. Added 2026-11-29.
    - **Deployment targets:** a Kubernetes operator or Helm chart and Terraform modules beside the Docker and dedicated-server setups.
    - [ ] A host creates one hundred sites through the API, updates them all in a staged rollout, and bills from the exported usage
16. **v1.6, ecosystem and support.** Gap: enterprises buy the surrounding assurances as much as the software.
    - **Migration tools:** importers for WordPress and Drupal content, media, users and redirects, since moving an existing site is the main adoption cost.
    - **Full export:** one command writes a site's content, media, users, settings and history in a documented open format that the import reads back, so leaving is as easy as arriving. The format is tested both ways in CI. Added 2026-11-29.
    - **Opt-in crash and health reports:** off by default. When an owner turns them on, crash reports and anonymous health figures go to a collector they choose (the project's or their own), with the exact payload shown before anything is sent. Added 2026-11-29.
    - **Extension registry:** a public index of themes, components and app crates with versioning and security review. Open question: whether runtime extensions (for example WebAssembly) are needed alongside compile-time crates for hosts that cannot recompile per site.
    - **Release policy:** long-term-support releases, security backports, and a written deprecation policy.
    - **Commercial backing:** paid support with response-time commitments, a partner programme for agencies and hosts, and training material.
    - [ ] An existing WordPress site with a thousand posts is imported, published and passes a link check without hand editing
17. **v1.7, traffic and edge: load balancer, cloud scale-out, first-class CDNs.** Gap: v1.1 runs several engine nodes behind "a load balancer", but the stack ships none and cannot add capacity by itself. Decided 2026-11-29. It is an Ingotyard component, off by default, not a separate product. It is built on the Caddy front door the stack already ships, so one small host still runs one Caddy and nothing more.
    - **Load balancer:**
      - Ingotyard can stand up a balancing tier in front of any number of hosts.
      - It balances HTTP/1.1, HTTP/2 and HTTP/3 requests by least load or round robin, with active and passive health checks, retries of safe requests, connection draining and slow start for new hosts.
      - It forwards TCP for services that need it.
      - Sessions live in PostgreSQL (v1.1), so no sticky sessions are needed.
      - Per-site and per-client rate limits and request queues stop one site or client from taking the whole tier.
      - The balancer itself can run as an active pair with a shared address, so it is not a single point of failure.
    - **Traffic management:**
      - Weighted routing for canary and blue/green releases, tied to the v1.1 zero-downtime deploys.
      - Sending a share of traffic to a new engine version, with automatic rollback when errors or latency rise.
      - Mirroring a share of traffic to a staging host for testing.
    - **Scale-out to the cloud:**
      - A small control loop watches each pool: requests a second, p95 latency, CPU, memory and job-queue depth.
      - It adds and removes hosts within limits the operator sets: minimum and maximum hosts, targets, cool-downs, and a spending cap per hour and per month.
      - New hosts come from an image or template built by the release pipeline, join the pool only after their health check passes, and are drained before removal.
      - Providers: AWS (EC2 launch templates and Auto Scaling groups) and Google Cloud (Compute Engine instance templates and managed instance groups) first, driving the cloud's own scaling groups where they exist; on-premises hypervisors (Proxmox) as a third target. A host on owned hardware can burst into a cloud and come back.
      - Credentials come from the environment or the cloud's workload identity, never from configuration files.
    - **First-class CDNs: Bunny and Cloudflare.** Beyond the v0.8 generic purge webhook, each gets a full integration:
      - purge by tag (Cloudflare cache tags; Bunny tags), with the v0.8 surrogate keys;
      - zone or pull-zone setup through the provider's API;
      - origin shielding and cache rules that follow the engine's caching headers;
      - TLS and DNS records for custom domains;
      - edge rules for the v1.4 segment variants;
      - each provider's analytics shown in the admin.
      The engine's tag purge stays provider-neutral (`CdnPurger`); the providers are adapters behind it.
    - [ ] Under a rising load from the v1.0 load generators, the tier adds two cloud hosts in each of AWS and Google Cloud within limits and spend caps, serves without errors through the change, and removes them again when the load falls
    - [ ] A canary release takes 5 % of traffic, is rolled back automatically on an injected error, and no visitor sees an error
    - [ ] An edit on a site behind Bunny and one behind Cloudflare is visible at the edge after one refresh, purged by tag
18. **v1.8, run by people, developers and AI agents alike.** Gap: Hammerwright is driven by a developer's command line or an editor's admin. The goal is that a person working through an AI assistant, including a local model, can run the whole stack with the same safety. Decided 2026-11-29.
    - **MCP servers:**
      - `engine mcp` serves the Model Context Protocol for a site, over standard input and output for a local assistant and over streamable HTTP for a remote one.
      - Ingotyard serves the same for the stack: sites, hosts, deploys, scaling, backups and logs.
    - **Tools for the whole life of a site:**
      - Content: list, read, draft, edit, schedule, publish and unpublish content and media, and arrange blocks in the visual editor.
      - Checks: TagCheck, accessibility, links, SEO and the speed guard.
      - Code: run `engine generate` scaffolds, run migrations, and build.
      - Operations: deploy to staging, then production; scale a pool; read logs, health and benchmark results; run read-only SQL; restore from backup.
      - Read-only resources describe the site to the assistant: content types, routes, components, design tokens, settings and the docs.
    - **Instruction sets:** task guides shipped with the servers, such as "write and publish a post", "fix the accessibility report", "add a content type and its admin" and "deploy and verify". They are written so a small local model can follow them as well as a large hosted one. They are tested against both, with open-weight models run locally through an MCP-capable client.
    - **The same rules as a person:**
      - An assistant signs in with a scoped token tied to a user and role (v1.3 fine-grained permissions), and can do nothing that user cannot.
      - Publishing, deploying, deleting, scaling and spending can be set to need a person's approval in the admin, with a preview or diff first.
      - Every action is in the audit log (v0.9), marked as done by an assistant, with the client and model named.
      - Tools never return secrets.
      - Rate limits and a read-only mode apply.
    - **One interface for everyone.** The command line, the admin, the API and the MCP tools are thin layers over the same operations, so a feature added once is available to all four and behaves the same.
    - [ ] Given only the MCP servers and a request in plain language, an assistant on a local open-weight model drafts a post with an image, passes the checks, gets a person's approval, publishes it and deploys a template fix to staging and then production, and every step is in the audit log
    - [ ] The same request succeeds with a hosted frontier model, and a request outside the token's role is refused
19. **Later, more gateways:** Givebutter, Anedot and Donorbox (embed plus sync), then GoCardless, Square, Braintree and Authorize.net, as set out under "Payments and donations".
20. **v2.x candidates.** Added 2026-11-29; to be ordered after v1.8.
    - **Video:** uploads transcoded to adaptive streams (HLS) through the job queue, with poster images and captions, served as published files.
    - **Sales tax and VAT:** tax calculation for shops and paid bookings, through the gateway's own tax service where one exists, with invoices that meet EU and US rules.

## Payments and donations

Decided 2026-11-26. Hammerwright handles both commerce (orders) and donations, as two record types behind the `payments` provider trait.

| Gateway | Integration | Notes |
| --- | --- | --- |
| Stripe | Full provider: checkout, refunds, subscriptions, ACH Direct Debit | Orders and donations |
| PayPal | Full provider: orders, refunds, subscriptions | Orders and donations |
| Givebutter | Their widget or hosted page, webhooks in, API to reconcile and to push contacts and offline gifts | Donations only; US and USD only; cannot charge from our server |
| Anedot | Their link or iframe, webhooks in | Donations only; US only; no public REST API |
| GoCardless | Full provider: bank debit (ACH, SEPA, Bacs), recurring mandates | Orders and donations |
| Square | Full provider | Orders and donations |
| Braintree | Full provider: cards, Venmo, ACH | Orders and donations |
| Authorize.net | Full provider: cards, eCheck (ACH) | Orders and donations |
| Donorbox | Their embed or hosted page, webhooks in, API to reconcile | Donations only |

The integration column for GoCardless, Square, Braintree, Authorize.net and Donorbox is the intended shape, to be confirmed against each provider's current documentation before it is built; a provider that cannot charge from our server falls back to embed plus sync. Bank debits settle over days and can be returned, so orders and donations have pending and returned states.

- **Accounts:** one API key per client site; no platform accounts (Stripe Connect, PayPal partner).
- **Recurring:** Hammerwright manages subscriptions on Stripe and PayPal (create, pause, cancel); it mirrors recurring plans from Givebutter and Anedot.
- **Tax receipts:** left to the payment platforms.
- **Campaign finance:** donations carry the compliance fields Anedot uses (employer, occupation and the rest of its payload), stored and available on Hammerwright's own donation forms too.
- **Webhook trust:** Givebutter webhooks are confirmed by fetching the transaction back from its API; Anedot's HMAC is accepted and de-duplicated on request ID. Donations can arrive with no order created first.
- **Ticketing:** events and tickets are in scope, sold through Stripe and PayPal and mirrored from Givebutter and Anedot.
- **Third-party scripts:** a provider embed (such as Givebutter's widget) is the one allowed exception to serving everything from the site's own origin, with a matching content-security-policy entry added only on pages that use it.

## Community and open source plan

- **Licence:** dual MIT / Apache-2.0, the Rust ecosystem norm, so anyone can use it, including commercially.
- **Home:** a public repository at github.com/kovirlabs/hammerwright.
- **Governance:** start with a simple BDFL model and a CONTRIBUTING.md; move to a small maintainer team once there are regular contributors.
- **Onboarding:** "good first issue" labels per crate, an architecture doc, and the three example sites.
- **Showing it off:** the docs site built with the engine, a public benchmark against WordPress, Drupal and Astro, and short write-ups on This Week in Rust, Lobsters and the Fediverse.
- **Branding:** under the Kovir Labs umbrella.

## Open questions

- **Name:** \`wrought\` and \`bloomery\` were taken on crates.io, so the engine became Hammerwright and the serving stack Ingotyard (2026-11-26; renamed in the repository 2026-11-28). Claiming the new names with a placeholder 0.0.1 release is the owner's step.
- **Default templates:** minijinja or askama as the default?
- **Content in files vs database:** should `build` mode read Markdown files, the database, or both from day one?
- **Plugin model:** compile-time crates only, or also runtime plugins (WebAssembly) later?
- **First real site:** which of your sites becomes the reference user?
