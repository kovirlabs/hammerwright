+++
title = "Deployment"
description = "Serve the output folder with Caddy, nginx or the built-in server."
weight = 11
+++

A built site is a folder of files. Anything that serves files can serve it.

## Caddy in front

The intended setup puts Caddy (or nginx) in front: it serves the output folder
directly and passes misses and dynamic routes to the engine. A minimal
Caddyfile for a build-mode site:

```text
example.org {
	root * /srv/site
	encode zstd gzip
	@hidden path /.*
	respond @hidden 404
	@hashed path_regexp [.-][0-9a-f]{8,}[.][0-9A-Za-z]+$
	header @hashed Cache-Control "public, max-age=31536000, immutable"
	@other not path_regexp [.-][0-9a-f]{8,}[.][0-9A-Za-z]+$
	header @other Cache-Control "no-cache"
	file_server
	handle_errors {
		@404 expression {err.status_code} == 404
		rewrite @404 /404.html
		file_server
	}
}
```

The engine's assets carry a hash of their content in their names, so they
can be cached forever; everything else is revalidated (see
[browser caching](#browser-caching); this short version marks a few dated or
numbered names as hashed too, the shipped Caddyfile does not). The
repository's `deploy/` folder has the full Caddyfile, with pre-compressed
copies, and a Docker Compose file that serves `docs/public` this way:

```sh
engine build --site docs
docker compose -f deploy/compose.yml up -d
curl -I http://127.0.0.1:8790/docs/
```

## Caddy in front of a publishing site

For a site with `publish` routes, Caddy serves the files that exist and passes
everything else to `engine serve`, which renders a missing publish page,
writes it, and answers (or returns the 404 page):

```text
http://127.0.0.1:8791 {
	root * /srv/site/public
	@hidden path /.* */.*
	handle @hidden {
		respond 404
	}
	@published file {
		try_files {path} {path}/index.html
	}
	handle @published {
		file_server
	}
	handle {
		reverse_proxy 127.0.0.1:4400
	}
}
```

Put the hidden-file rule in its own `handle`: `handle` blocks run before
`respond` in Caddy's directive order. Mount the site folder, not the output
folder: `engine build` replaces the output folder, and a mount of the old one
would go stale. The repository's `deploy/Caddyfile.publish` (the routing
itself is the `hammerwright_site` snippet in `deploy/hammerwright-site.caddy`, shared
with the HTTPS front door below) and `deploy/compose.publish.yml` do this
for `examples/cms-site`:

```sh
engine build --site examples/cms-site
engine serve --site examples/cms-site &
docker compose -f deploy/compose.publish.yml up -d
curl -I http://127.0.0.1:8791/articles/
```

`engine serve` needs the database (`ENGINE_DATABASE_URL`); see
[content types](/docs/content-types/#the-database).

The companion Ingotyard project deploys the full stack (Caddy, the engine and
PostgreSQL) to cloud, bare-metal and local Docker hosts.

## HTTPS, HTTP/3 and security headers

`deploy/Caddyfile.tls` is the front door for a real domain. It imports the
same routing (`hammerwright-site.caddy`) and two snippets from
`deploy/front-door.caddy` that you can also use in a Caddyfile of your own
(`import front-door.caddy`, then `import tls_modern` and
`import security_headers` in the site):

```sh
# deploy/Caddyfile.tls, front-door.caddy and hammerwright-site.caddy side by side
# in /etc/caddy; the site folder mounted at /srv/site.
HAMMERWRIGHT_DOMAIN=example.org ENGINE_UPSTREAM=127.0.0.1:4400 caddy run --config /etc/caddy/Caddyfile.tls
```

Caddy gets and renews the certificate itself (ACME); add `email
you@example.org` to the global options to hear about problems. Open TCP 80
and 443 and UDP 443 (HTTP/3).

| Setting | Value | Why |
| --- | --- | --- |
| Protocols | TLS 1.3 preferred, TLS 1.2 the minimum | 1.0 and 1.1 are broken and no supported browser needs them; 1.2 is kept for older clients (some Android and embedded browsers, monitoring tools) |
| TLS 1.2 suites | ECDHE with AES-GCM or ChaCha20-Poly1305 only | forward secrecy and authenticated encryption; no CBC, no RSA key exchange, no SHA-1 |
| TLS 1.3 suites | all three (AES-128-GCM, AES-256-GCM, ChaCha20-Poly1305) | all are AEAD; the server picks AES-GCM where the CPU accelerates AES and ChaCha20 where it does not (a Raspberry Pi 4) |
| Certificate | ECDSA P-256 | smaller and faster handshakes than RSA |
| HTTP | HTTP/3, HTTP/2, HTTP/1.1; `http://` redirects to `https://` | HTTP/3 is announced with `Alt-Svc` and used by browsers that can |
| Session resumption, OCSP stapling | Caddy's defaults (on) | |
| `Strict-Transport-Security` | `max-age=31536000` | see below |
| `X-Content-Type-Options` | `nosniff` | |
| `Referrer-Policy` | `strict-origin-when-cross-origin`, unless the engine set one | the sign-in pages and the admin send `same-origin` |
| `X-Frame-Options`, `Content-Security-Policy` | `SAMEORIGIN` and `frame-ancestors 'self'`, unless the engine set them | no other site can frame yours; the engine's stricter policies on sign-in, admin and the visual editor stay as they are |
| `Permissions-Policy` | camera, microphone, geolocation and topics off, unless set | |

No site-wide script or style policy is set: a site's templates may use
inline code, and only the site knows where its scripts come from. Add a
`Content-Security-Policy` of your own in the site block when you know
them; the engine keeps its own on its pages.

**HSTS, `includeSubDomains` and `preload`.** The header tells browsers to
use HTTPS only, for a year. `includeSubDomains` is off because other
names under your domain (an old `mail.` or `intranet.` host) may not have
HTTPS yet, and the header would lock browsers out of them. `preload` is off
because it is a request to have the domain built into browsers as
HTTPS-only: removal takes months, it requires `includeSubDomains`, and it
needs a submission at hstspreload.org. When every subdomain serves HTTPS,
change the line in `front-door.caddy` to
`max-age=63072000; includeSubDomains; preload` and submit the domain.

`scripts/check-front-door.sh` checks all of this against the shipped files,
with Caddy's internal certificate authority (no public certificate is
requested) in a throwaway container: TLS 1.3 by default, the accepted and
refused TLS 1.2 suites, TLS 1.0 and 1.1 refused, HTTP/2, HTTP/3, the
redirect and the headers.

## Accounts behind Caddy

With accounts, some requests must reach the engine even when a file exists:
the admin and sign-in pages, every `POST`, and (the render dial's rule)
requests from signed-in visitors or with a query string. Put this `handle`
before the one that serves files (`deploy/Caddyfile.publish` has it):

```text
@engine expression `{http.request.uri.query} != "" || ({http.request.method} != "GET" && {http.request.method} != "HEAD") || {http.request.cookie.__Host-hammerwright_session} != "" || path('/admin', '/admin/*', '/account', '/account/*', '/_engine/ui/*')`
handle @engine {
	reverse_proxy 127.0.0.1:4400
}
```

Session cookies are `Secure`: serve the site over HTTPS (Caddy does it
automatically for a real domain). Set `[auth] behind_proxy = true` so login
and form rate limits see the client's address, and `ENGINE_PUBLIC_URL` (or
`[site] base_url`) so links in emails point at the public address. Without
an SMTP server, password-reset links are written to the engine's log; treat
the log as secret.

## A separate admin origin

The admin can live on a name of its own, with its own cookies, and the
public origin then refuses every `/admin` path with the site's ordinary
404. This is the recommended set-up, and the default in the Ingotyard
hosting templates; leaving `admin_url` unset keeps the admin on the public
origin.

```toml
[auth]
admin_url = "https://k7q2-desk.example.org"   # a non-obvious name
door = true                                    # the default
```

The admin's host must be the public host or a name under it (passkeys are
bound to the public host and work on both). Cookies are host-only
(`__Host-`), so a session on one origin never reaches the other.

**The black-hole door.** With `door = true` (it needs the site key,
`ENGINE_SECRET_KEY`), the admin origin answers only devices that hold a
door cookie. Anything else (no cookie, a forged or revoked one) gets the
same answer as a host name the engine does not serve: `421`, no body, the
same headers, through the same code path, with no database work. A wrong
cookie or enrolment link puts the client on the closed world's reflex list
(probe class `door`). A passkey is still needed behind the door. Devices
are enrolled by a one-time link:

* the first administrator's setup link (`engine user create`,
  `engine user setup-link`) enrols the browser that opens it;
* `engine door enrol --site .` prints a break-glass link in the host shell;
* `engine door list` and `engine door revoke <id>` manage devices (other
  engine processes see a revocation within a minute).

For the door to be indistinguishable from nothing, the front door must send
the admin's name, and every other name under the wildcard, to the engine
with nothing in between: no file serving, and a wildcard certificate
(DNS-01) with wildcard DNS so Certificate Transparency and DNS don't list
the admin's name.

```text
example.org {
	import hammerwright_site
}
*.example.org {
	tls {
		dns <provider> {env.DNS_API_TOKEN}
	}
	reverse_proxy 127.0.0.1:4400
}
```

Never rotate the admin's name to hide it: moving the door is not a defence
the engine relies on.

## An app behind Caddy

An `app` site is the same picture: Caddy serves the files `engine build` and
publishing wrote, and passes the rest to `engine serve`: `request` pages
(they have no file), form posts (`/_engine/forms/...`), the admin, and
anyone signed in. `deploy/compose.app.yml` runs it for `examples/small-app`
on port 8792 with the same Caddyfile:

```sh
engine build --site examples/small-app
engine serve --site examples/small-app &
docker compose -f deploy/compose.app.yml up -d
curl -sI http://127.0.0.1:8792/ | grep -i via        # none: a file from Caddy
curl -sI http://127.0.0.1:8792/support/ | grep -i x-hammerwright-fragments
```

What an app needs besides the database:

| Variable | For |
| --- | --- |
| `ENGINE_DATABASE_URL` | the database |
| `ENGINE_SMTP_URL` | sending mail (`smtps://user:password@host:465`); see [jobs and mail](/docs/jobs-and-mail/) |
| `ENGINE_SECRET_KEY` | encrypting two-factor secrets (32+ random characters) |
| `ENGINE_PUBLIC_URL` | links in emails |

Job workers run inside `engine serve`. To scale them separately, run
`engine serve --no-workers` and one or more `engine jobs work` processes
against the same database; they share the queue safely.

## Media, search and the API

Uploads live in `[media] dir`, outside the output folder (so `engine build`
never touches them; back the folder up with the database). Caddy can serve
public files straight from disk, with the same safety headers as the engine
(they keep a file from ever running script on the site):

```text
handle_path /media/* {
	root * /srv/site/data/media/public
	header {
		X-Content-Type-Options nosniff
		Content-Security-Policy "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox"
		Cache-Control "public, max-age=31536000, immutable"
	}
	@pdf path *.pdf
	header @pdf Content-Disposition attachment
	file_server
}
```

Never serve `data/media/private/`: form attachments are only for the admin.
Nor `data/media/withdrawn/`: [files whose rights ended](/docs/media/#when-the-rights-end)
(Caddy answers 404 for them where `engine serve` answers 410).
Nor `data/media/partial/`: [unfinished uploads](/docs/media/#uploads-that-continue),
not yet checked. With a proxy of your own in front, let request bodies of
`[media] max_mb` through, unbuffered if it can (Caddy does both by default).
The search page (`/search/?q=...`) has a query string and the API is under
`/api/`, so the `@engine` matcher above already sends them to the engine;
add `path('/api/*')` to it if your API clients send no query string.

## Browser caching

A page refresh is always enough to see an edit, and nothing needs purging,
while browsers and CDNs keep what they safely can. `engine serve` and the
shipped Caddyfiles (`deploy/Caddyfile`, `deploy/Caddyfile.publish`) apply
the same rules:

| Response | `Cache-Control` | Revalidation |
| --- | --- | --- |
| Content-hashed files: the engine's CSS and scripts, component files, the token stylesheet, `static/` files linked through [`asset()`](/docs/templates/#linking-your-own-css-scripts-fonts-and-images-asset) | `public, max-age=31536000, immutable` | never: an edit gives a new URL |
| Media (`/media/<id>/...`) | `public, max-age=31536000, immutable` | never: a new upload gets a new id |
| Published pages, feeds, sitemaps, files linked by a plain path | `no-cache` | every use; `304` from a strong `ETag` (one per pre-compressed encoding, with `Vary: Accept-Encoding`) |
| Pages rendered per request, the same for every visitor (signed out, no form) | `no-cache` with `Vary: Cookie` | every use; `304` without rendering while nothing the page read has changed |
| Signed-in visitors, pages with a form token, admin, account, anything that sets a cookie or names no policy | `private, no-store, no-transform` | never stored by a shared cache, never compressed on the way (below) |

Pages with a form token are not compressed, because the length of a
compressed page can give the token away (BREACH). Caddy's `encode` and CDNs
leave `no-transform` answers as they are, and the shipped Caddyfile never
compresses `/admin/` and `/account/`. nginx ignores `no-transform`: there,
leave `gzip` off for what is passed to the engine.

**Why `no-cache` and not a short `max-age`.** `no-cache` lets every cache
keep the page but makes it ask before each use; the answer is a `304` of a
few hundred bytes, from an ETag the server already knows (the file's
content hash, kept per file version; for a request page, the ETag of its last
render, kept while none of the cache tags it read has changed). A short
`max-age` (say 60 s with `must-revalidate`) would save that round trip, but
for up to a minute a link click, or the stylesheet of a refreshed page,
would show the old version: the "a refresh is enough" rule would no longer
hold.

**Content-hashed names.** A name is treated as hashed when the segment just
before the extension is 8 or more lowercase hex characters with at least
one digit and one letter (`site.3f2a9c1d0b.css`, `video_embed-8c1e0f2a7d.js`);
`photo-20240101.jpg` and `deadbeef.png` are not. Files from your own
bundler that follow this pattern get the same treatment. Old hashed files
stay on disk after `engine serve` republishes, so a page still open in a
browser keeps its stylesheet; the next `engine build` removes them.

**Request pages and 304s.** For a page rendered per request, the engine
keeps the ETag of its last render together with the cache tags that render
recorded. When a browser revalidates and none of those tags has changed
(the same change feed that evicts the fragment cache; search results pages
are dropped whenever the search index takes a change), the `304` is sent
without rendering and without the database. These ETags live as long as
fragments (`[cache] fragment_ttl_seconds`) and are bounded like the file
ETag cache; a template change starts afresh.

**CDNs.** Hashed files can be cached at the edge for a year. Pages may be
stored by a CDN too, but revalidated on each request, unless the site
turns on `[cache.cdn]` (next section).

## Behind a CDN

With `[cache.cdn] enabled = true` ([settings](/docs/site-config/#cache-cdn))
every page that is the same for every visitor (published pages, and
`request` pages served to signed-out visitors without a form) also says:

- `Cache-Tag: c:article,hw:all,i:page:3` and
  `Surrogate-Key: c:article hw:all i:page:3`: its cache tags as surrogate
  keys, comma-separated for Cloudflare and Akamai, space-separated for
  Fastly, Bunny and Varnish. The CDN removes them before the browser
  sees them, or ignores them.
- `CDN-Cache-Control` and `Surrogate-Control`: `max-age=60,
  stale-while-revalidate=60`. Only shared caches read them: a CDN keeps the
  page for a minute, then serves it while it fetches a new copy.
  Browsers still get `Cache-Control: no-cache` with the ETag, so a refresh
  shows an edit at once.

Nothing personal ever carries these headers: signed-in visitors, pages
with a form token, the admin and account pages and anything that sets a
cookie stay `private, no-store, no-transform`. Make the CDN pass requests with the
`__Host-hammerwright_session` cookie to the origin uncached, as for
`/admin/*` and `/account/*`.

**Purge by tag.** With `purge = "webhook"`, each publish queues the keys it
touched (the edited items, their collections) in the job queue; the next
publishes within `interval_ms` join the same job, which sends them to the
webhook as `{"tags": [...]}`, `max_keys` per request, one request per
`interval_ms`, retried with the queue's backoff when the CDN does not
answer. Publishing never waits for it. A template change or a full build
purges `hw:all`, which every page carries. The webhook is
provider-neutral: point it at a small relay that calls your CDN's purge
API (Cloudflare's takes `{"tags": [...]}` as it is). Without purge, a
CDN shows an edit within `shared_max_age`; with it, raise `shared_max_age`
(say to a day).

**Keys.** Tags of `A-Z a-z 0-9 . _ : -` up to 64 bytes are sent as they are;
any other tag is sent as `h:` and 16 hex digits of its SHA-256, the same in
headers and purges. To keep a page's list short, an item's tag is left out
when the page also has its collection's (a purge of an item always
purges its collection too); a page with very many keys carries its
collections instead, or `hw:more`, which every purge includes.

**Caddy.** Published files are served by Caddy without asking the engine:
the engine writes each page's keys into a marker under
`.engine-keys/` in the output folder (never served), and the shipped
`hammerwright-site.caddy` copies them into the headers when Caddy runs
with `HAMMERWRIGHT_CDN=on`. Turn both on together, and run `engine build`
after changing `[cache.cdn]`. `engine doctor` shows the settings.

## A bucket and a CDN instead of Caddy

With `[publish] target = "s3"` (the `s3` feature) pages and public media
live in an S3-compatible bucket and a CDN serves them; the CDN sends only
the dynamic routes (`/admin/*`, `/account/*`, `/api/*`, `/_engine/forms/*`,
`request` routes) to `engine serve`, with caching off. Caddy is then only
in front of that second origin, or not at all; a static site needs no
server. See [publishing to a bucket](/docs/buckets/#dynamic-routes-behind-the-cdn).

## A small site's database

A `cms` site made with `engine new` has its own `compose.yml` (PostgreSQL
in Docker, on `127.0.0.1`). On a host with several sites, run one
PostgreSQL server for all of them, a database per site with
[two logins](/docs/databases/#two-logins-owner-and-request-role), and give each site
its `ENGINE_DATABASE_URL`; back up with `pg_dump` plus the media folder. See
[databases](/docs/databases/).

## Many sites on one host

One install of the engine serves many client sites: one engine process
per site (`hammerwright-site@<site>.service`, from `deploy/systemd/`), one
PostgreSQL server with a database per site. Each site is kept apart from
the others at every layer:

| What | How it is kept apart |
| --- | --- |
| Process and memory | an engine per site: its own page cache, rate limits, flags, credentials and compartments; a crash or a stuck feature stays in that site |
| Unix user | `hammerwright-<site>` (`useradd --system --user-group --no-create-home --shell /usr/sbin/nologin hammerwright-blog`), owning `/srv/hammerwright/<site>`; other users' processes are hidden (`ProtectProc=invisible`), so one site can't read another's environment |
| Files | the unit shows the site only its own folder (`TemporaryFileSystem=/srv/hammerwright:ro` plus `BindPaths=/srv/hammerwright/%i`); the control socket and form spool are in that folder |
| Database | a database per site with two logins, `<site>_owner` for migrations and `<site>_app` for requests (rows only); `CONNECT` is revoked from `PUBLIC`, so no site's login can open another site's database (see [databases](/docs/databases/#two-logins-owner-and-request-role)) |
| Secrets | `/etc/hammerwright/sites/<site>.env`, root's, mode 0600, read by systemd before it switches user and hidden from every engine (`InaccessiblePaths`); a different `ENGINE_SECRET_KEY` per site, which seals that site's [credentials](/docs/operations/#credentials) and TOTP secrets in its own database |
| Media and pages in a bucket | a bucket (or `prefix`) and an access key per site, in that site's credentials |
| CDN | a `key_prefix` per site when sites share a zone |

Two checks keep this honest (D012): `engine-cli`'s `containment` test runs
two sites side by side and shows that every credential one issues (session
and admin-door cookies, API tokens, setup and emailed sign-in links and
codes, passkeys, upload links, payment-webhook signatures) is refused by the
other, and `scripts/check-containment.sh` (root; host CI) shows one site's
user can't read the other's secrets, folder, media, control socket,
process environment or database. The `engine control` commands answer
"permission denied" for another site's socket.

### The sites' slice and the host's reserve

Every site unit (the engine, migrations, the wake timer's service and a
site's own PostgreSQL) runs in `hammerwright-sites.slice`. The slice has hard
limits: all sites together get this machine minus a reserve, so the OS, SSH
and the control room keep working when every site is at its limit. The
control room's capsule (`hammerwright-control-room.service`) is one of those:
it runs in `system.slice`, inside the reserve, with a memory floor and the
kernel never picking it for an out-of-memory kill. Install the slice
once per host:

```sh
cp deploy/systemd/hammerwright-sites.slice /etc/systemd/system/
engine host slice            # look at the numbers
engine host slice --write    # write them as drop-ins for the slice and the site units
systemctl daemon-reload
engine doctor                # the limits in force, and any unit outside
```

Without settings the reserve follows the hardware:

| Machine | Memory kept | CPU kept | Tasks kept |
| --- | --- | --- | --- |
| Rule | 1/8, from 512 MiB to 8 GiB | 1/10, from 0.25 to 2 CPUs | 1/8, from 4096 to 32768 |
| Raspberry Pi, 4 GB | 512 MiB | 0.4 | 4096 |
| Raspberry Pi, 8 GB | 1 GiB | 0.4 | 4096 |
| 4 cores, 16 GB | 2 GiB | 0.4 | about 16,000 |
| 32 cores, 128 GB | 8 GiB | 2 | 32768 |

No default takes more than half the machine. `[reserve]` in
`/etc/hammerwright/host.toml` wins, key by key:

```toml
[reserve]
memory = "2G"    # a whole number with K, M or G
cpu = 0.5        # CPUs
tasks = 4096
site_memory_percent = 75    # one site's ceiling, below
```

Run `engine host slice --write` and `systemctl daemon-reload` again after
changing it or the hardware. A reserve below 256 MiB, 0.1 CPU or 512 tasks is
refused, and so is one that leaves the sites nothing to run in.

- **A PostgreSQL server shared by the sites** (`postgresql.service`) runs
  outside the slice, so its memory comes out of the reserve: add what it
  uses to `[reserve] memory`.
- **Upgrading a host:** a running unit stays where it was started. Install
  the new units, then restart each site and each `hammerwright-pg@<site>`.
- **Disk space** has a floor of its own: `[reserve] storage`, and a
  filesystem or quota for the sites. See
  [The slice, the reserve and the floor](/docs/operations/#the-slice-the-reserve-and-the-floor).
- **No swap for the sites:** the slice sets `MemorySwapMax=0`, so sites at
  their memory limit can't fill the host's swap and load its disk. The kernel
  stops a process there instead of slowing it down. The host's own services
  still use swap. If `engine doctor` warns about swap, run
  `engine host slice --write` and `systemctl daemon-reload`.
- **CPU has no limit per site:** inside the slice it is shared evenly between
  busy units.

#### One site's memory ceiling

Each site unit may use at most 75% of the memory all sites have together. A
site that runs away reaches that limit before the slice's, so the kernel kills
only inside it and its neighbours keep running. `engine host slice --write`
computes the ceiling and writes it for every site at once
(`50-ceiling.conf`); there is nothing to set per site. It is a safety net, not
a quota: a site may use all of it when the memory is free.

`[reserve] site_memory_percent` changes the share, from 10 to 95. A lower
value leaves more for the other sites when one runs away. A share that gives a
site less than 64 MiB is refused.

- **At the ceiling** the kernel kills the site's engine with everything it
  started, and systemd starts it again. The journal says `oom-kill`. A site's
  own PostgreSQL loses only the query's connection process and recovers by
  itself.
- **`engine doctor`** lists the ceiling of each running site unit and warns
  about one that has none.
- **Not covered:** several sites that run away at the same time can still fill
  the slice together, and so can one site's engine and its own PostgreSQL. The
  kernel then chooses among all sites.

#### The supervisor: shares that stretch

`hammerwright-supervisor.service` (`engine host supervise`) gives every
running site the same nominal share (protected memory and CPU and IO
weights) and lets a site burst past it. When a neighbour feels pressure
(PSI), the site using the most of that resource is held back one step at a
time, and let go step by step once the pressure has stayed low for 30
seconds. As root, make its system user, then install the unit and its
polkit rule:

```sh
engine host supervisor-user      # hammerwright-supervisor; safe to repeat
cp deploy/systemd/hammerwright-supervisor.service /etc/systemd/system/
cp deploy/polkit/50-hammerwright-supervisor.rules /etc/polkit-1/rules.d/
systemctl daemon-reload && systemctl enable --now hammerwright-supervisor
```

The user `hammerwright-supervisor` has a system uid, no home, no login
shell and no group but its own; it has no capabilities and no sudo, and the
polkit rule lets it do one thing: set runtime properties of
`hammerwright-site@<name>.service`. `engine doctor` warns if it is missing
while the unit is installed, or if it has gained a shell or a group. The
`[supervisor]` keys in the host file change the thresholds. It needs
polkit (Ubuntu LTS ships it; install `polkitd` on Debian 13, `polkit` on
Rocky Linux 10), and a kernel that reports pressure: Rocky's does so only
when it boots with `psi=1`, and without it no site is held back. If systemd
refuses a change, the journal says "not changed" and the supervisor waits,
doubling up to a minute, before it tries again. A host without polkit runs without the supervisor;
the ceiling and the slice's limits still hold.

- **What the site does when held back:** the supervisor writes each site's
  level (0 nominal, 1 to 3 held back) to
  `/run/hammerwright-supervisor/sites/<site>/share.json`. The site's unit
  sees only its own folder, at `/run/hammerwright-share`. The engine reads it
  every 2 seconds: held back, visitors' requests wait for fewer places (the
  pages' share halved per level, at least 2), at most 2 seconds, before a
  `503` with `Retry-After`; background jobs wait. Sign-in, editing, the
  health check and the control room keep their shares.
- **A stale file counts as nominal:** if the supervisor stops, its sites go
  back to normal after 30 seconds.
- **Not covered:** several sites that burst at the same time are held back one
  by one, every 10 seconds per resource; in a fast storm the kernel may act
  first. Only `hammerwright-site@` units are steered, not a site's own
  PostgreSQL.

### Set up a site

```sh
useradd --system --user-group --no-create-home --shell /usr/sbin/nologin hammerwright-blog
install -d -o hammerwright-blog -g hammerwright-blog -m 0750 /srv/hammerwright/blog
engine migrate roles --name blog | sudo -u postgres psql -v ON_ERROR_STOP=1
# set the two passwords, then:
install -m 0600 /dev/null /etc/hammerwright/sites/blog.env        # ENGINE_DATABASE_URL (blog_app), ENGINE_SECRET_KEY, ...
install -m 0600 /dev/null /etc/hammerwright/sites/blog.owner.env  # ENGINE_DATABASE_OWNER_URL (blog_owner)
systemctl start hammerwright-migrate@blog.service
systemctl enable --now hammerwright-site@blog.socket
```

At every upgrade, run `hammerwright-migrate@<site>.service` before the
sites start again. Give each site's socket its own port (a drop-in for
`hammerwright-site@<site>.socket`) and Caddy a block per site name.

One Caddy serves all the sites with `deploy/Caddyfile.sites` as its
Caddyfile (`front-door.caddy` and `hammerwright-site.caddy` beside it) and
a file per site in `sites.d/`, which names the site's folder, its output
folder and its socket:

```caddy
blog.example.org {
	import tls_modern
	import security_headers
	import hammerwright_site_at /srv/hammerwright/blog public 127.0.0.1:4401
}
```

Caddy reads each site's published files through the site's group
(`usermod -aG hammerwright-blog caddy`, then restart Caddy); no site's user
is in another's group. Caddy's admin API is off, so no site's process can
change its configuration: restart Caddy after a change.

### With Ansible or cloud-init (Ingotyard)

`deploy/ingotyard/` does all of the above on a fresh Ubuntu 26.04 LTS,
Debian 13 or Rocky Linux 10 server (x86-64 or ARM64): an Ansible role that
installs PostgreSQL, Caddy and the engine from a release archive (refused unless its SHA-256 matches),
copies the units and Caddy files from `deploy/`, installs the sites' slice
with limits that fit the machine and the supervisor with its user and polkit
rule, and sets up each site in
the order above, with its secrets made on the server once and never
printed or replaced; and a cloud-init file that installs a pinned
ansible-core and runs the role on the new server itself. It makes no
account: its README shows the command that prints the first
administrator's setup link. Run the role again after changing the machine's
memory or CPUs: it refreshes the limits. `scripts/check-ingotyard.sh` runs it
with two sites in an Ubuntu 26.04, a Debian 13 and a Rocky Linux 10
container. On Rocky Linux the role also adds the SELinux labels that Caddy and
the sites' ports need, leaving SELinux enforcing, and opens the web ports
when firewalld is running. `scripts/check-ingotyard-vm.sh`, run by hand,
boots the Debian 13 and Rocky Linux 10 cloud images in QEMU with the
cloud-init file and restarts them; on Rocky Linux it runs with SELinux
enforcing and finds no denials. The role does not install the control room yet. See
`deploy/ingotyard/README.md`.

To try it on a Proxmox VE server, `deploy/ingotyard/tofu/proxmox/` is an
OpenTofu configuration that makes the server: one VM from the cloud image of
Debian 13 (the default), Rocky Linux 10 or Ubuntu 26.04 (pinned by URL and
checksum), with a login user for your SSH key
and the guest agent, sized and placed by variables, through the Proxmox API
with an API token from the environment. It prints the VM's address and an
Ansible inventory; you then run the role from your machine with a release
archive built locally (`scripts/release.sh --dry-run`). Its README is the
runbook, listing every step from the archive to the first administrator's setup link, with the
token's privileges. `scripts/check-ingotyard-tofu.sh` checks it with a
mocked provider.

What is checked before the proving ground and what a maintainer does there
by hand (LXD, names and certificates, the payment sandbox, a phone, a
Raspberry Pi 5) is in [Proving ground](/docs/proving-ground/).

## Start on demand

An idle site can cost nothing but its socket. `deploy/systemd/` has the
units:

- `hammerwright-site@.socket` listens for the site (one `ListenStream`, set per
  site in a drop-in) and starts `hammerwright-site@.service` on the first
  connection. The engine takes the socket systemd passes (`LISTEN_FDS`);
  started by hand it binds its own port, so the same binary and settings
  work both ways. Published pages never need the engine: Caddy serves them
  from the output folder.
- The engine listens before it connects to the database. From its first
  millisecond it answers published files; a page rendered per request, a
  form post or the admin waits for the start (up to 10 s), or, if the
  database is unreachable, gets the outage answer at once (the published
  copy of the page, or `503` with `Retry-After`; a post to a form from the
  site's files goes to the [form spool](/docs/forms/)). It keeps trying the
  database and serves everything once it answers and its migrations are
  checked, without a restart.
- **Idle exit** is the hosting admin's setting, never the site's:
  `ENGINE_IDLE_EXIT_SECONDS` in the service's environment, or
  `/etc/hammerwright/host.toml` (`ENGINE_HOST_CONFIG`; see
  `deploy/systemd/host.toml.example`), for all sites and per site by
  `ENGINE_SITE_ID`. Nothing in `site.toml` reads it. Off by default. With it
  on, the engine exits with status 0 after that many seconds without a
  request, once requests in flight and running jobs are done, and not while
  the form spool holds posts the database could take now. Posts waiting for
  a database that is down do not keep it awake; the next start writes them.
- `SIGTERM` (systemd, Docker) stops taking connections, lets requests and
  jobs finish and exits 0.
- **Scheduled jobs** of a stopped engine: `hammerwright-wake@.timer` starts the
  engine every 5 minutes (change `OnCalendar` to suit); its workers enqueue
  every schedule that came due while it slept, once, run them, and the
  engine exits again after the quiet period. A site without schedules does
  not need the timer.

`scripts/check-coldstart.sh` measures the start (process start to the first
byte) and holds it to a budget.

## Sleeping database

For sites that are not web apps, the hosting admin can have each site's own
PostgreSQL server stopped when the site has not used it for a while, and
started again when it is needed: an idle site then holds no database memory
at all. This is the hosting admin's choice, per site, set apart from the
engine's own idle exit; nothing in a site's `site.toml` can turn it on or
off. It is off by default, and a host-wide default never applies to an
engine of the `app` preset (a web app keeps its database running unless
its own `[sites.<id>]` entry says otherwise). Only a server the site has to
itself can sleep: the engine never stops one with other sessions on it
(another site, a backup, a migration, `psql`).

**Switching it on** for the site `blog` in `/etc/hammerwright/host.toml` (see
`deploy/systemd/host.toml.example`):

```toml
[sites.blog]
db_sleep_seconds = 600        # unused this long: stopped (0: never)
db_wake_command  = ["/usr/local/lib/hammerwright/hammerwright-db-hook", "wake",  "systemd:hammerwright-pg@blog.service"]
db_sleep_command = ["/usr/local/lib/hammerwright/hammerwright-db-hook", "sleep", "systemd:hammerwright-pg@blog.service"]
# db_wake_timeout_seconds = 60  # a wake not answered by then has failed
```

The commands can also go in `[defaults]`, with `{site}` standing for the
site's `ENGINE_SITE_ID`. `deploy/hammerwright-db-hook` is the shipped hook; it
knows two kinds of server:

- **systemd** (`systemd:<unit>`): one `deploy/systemd/hammerwright-pg@.service`
  instance per site (its own data directory and port). It stops PostgreSQL
  with `SIGINT`, the fast clean shutdown, and never kills it. The engine's
  user starts and stops it through polkit:
  `deploy/systemd/hammerwright-db-sleep.rules` allows exactly that, for
  `hammerwright-pg@*.service` only. Do not enable the unit at boot; the engine
  starts it when it needs it.
- **Docker** (`docker:<container>`, the shipped compose setup): `docker
  start`, and `SIGINT` then a wait for the exit (never `docker stop`, whose
  timeout ends in `SIGKILL`). Give the container `restart: "no"`. The
  engine's user needs access to Docker, which is root-equivalent: prefer
  the systemd kind on a shared host.

Any other pair of commands works too: the wake command starts the server
(the engine then waits until it answers), the sleep command stops it
cleanly; both exit 0 when done.

**When it sleeps:** after `db_sleep_seconds` without a query from a visitor's
request, with no job running, no form post waiting in the spool, no publish
under way, none of the engine's connections in use and no other session on
the server. Background work does not count as use and never wakes it: the
job workers' polling, the publisher's safety poll and the search index
check simply wait. Before stopping it, the engine records in
`<site>/.engine/db-sleep.json` when the next scheduled job is due; it wakes
the database then, and an engine started later (`hammerwright-wake@.timer`)
reads that time instead of asking the database, so a timer start with
nothing due leaves it asleep. When the engine itself exits for its idle
exit, the database is put to sleep with it.

**What visitors see during a wake:** published pages are served as always,
from the files, whether the database sleeps or not. A page rendered per
request, a signed-in visitor or the admin starts the wake and waits for it
(measured with the Docker hook: medians of 1.1 to 1.5 s, most of it
`docker start` itself; at most 10 s, then the usual outage answer, `503`
with `Retry-After`). A form post is answered
at once from the [form spool](/docs/forms/) and written when the wake it
starts is done. A wake that fails (the command fails, or the server does
not answer within `db_wake_timeout_seconds`) gives the outage answer, is
logged, shown by `engine doctor` ("LAST WAKE FAILED") and in the loopback
health detail (`database.sleep.wake_failures`, `last_error`), and is tried
again on the next request that needs the database (at most every 10 s).
`/_engine/health` reports a sleeping database as `ok` and never wakes it.

**What it saves:** the PostgreSQL server's whole memory while it sleeps
(measured: 33 to 38 MiB for an idle PostgreSQL 17 container serving one
small site, more for a busy one whose caches have filled) and its background work (the
checkpointer, autovacuum, the WAL writer waking up). On an idle site it
wakes for nothing but due jobs: with the engine's own hourly cleanup job,
once an hour. `scripts/check-db-sleep.sh` measures the wake and holds it
to a budget.

## The built-in server

`engine serve` is fine for development and small installs. It:

- listens on `127.0.0.1` unless told otherwise;
- answers only `GET` and `HEAD` for files (with accounts and forms, the
  `/account/`, `/admin/` and `/_engine/forms/` routes also take `POST`, each
  checked for its CSRF token);
- refuses `..`, encoded traversal, backslashes and hidden files, and checks
  that every file it serves is inside the output folder, following symlinks;
- sends `X-Content-Type-Options: nosniff`;
- sends the pre-compressed Brotli or gzip copy of a text file when the
  browser takes it, with `Vary: Accept-Encoding`, an ETag per encoding and
  `304` answers ([pre-compressed copies](/docs/publishing/#pre-compressed-copies)).

## What to commit

Commit `site.toml`, `content/`, `templates/` and `static/`. Do not commit the
output folder; build it where you deploy, or in CI. Nor `.engine/`: the
engine's own state there (the [form spool](/docs/forms/)) belongs to the
running site, not to its source.
