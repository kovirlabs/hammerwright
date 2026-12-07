+++
title = "The control room"
description = "The operators' panel: status lights, gauges and live graphs, the levers next to them, its own door, break-glass access from the host, and the audit trail of every lever."
weight = 29
+++

The **control room** is the operators' panel of a site: administrators
see every compartment and gauge at a glance and pull levers by hand
when automation is not enough. It stays reachable when everything else
struggles (a flood, a failing feature, an attack, a database that is
down), like a spacecraft's capsule.

It comes with the `admin` feature, at `/admin/control/`.

## What stays reachable, and why

- **Top priority, never shed.** Its pages are in no
  [compartment](/docs/compartments/): no breaker, no share and no
  shedding level ever refuses them.
- **Reserved capacity:**
  - its own thread and runtime (the sampler, the control socket and its
    own listener), so a flood that keeps the site's threads busy does
    not starve it;
  - its own small database pool, two connections by default
    (`reserved_connections`), held open for it alone;
  - no render slot: its pages are rendered from the engine's own
    templates, with no site template and no optional feature.
- **Memory, not the database:** everything the panel shows is in
  memory (the compartments, the levers, five minutes of samples, the
  last job counts, operator sessions), so it answers with the database
  down.

## Signing in

Only administrators can use it. Its sign-in is separate from the
admin's:

- `/admin/control/login/`: a passkey, nothing else. The page asks the
  control room for a challenge of its own (a challenge from the site's
  sign-in page is refused there, and the other way round) and your
  passkey answers it. There is no password field and no two-factor
  code: administrators have no password, and a passkey that asks for
  your PIN or fingerprint is already two factors;
- sessions are short: 30 minutes at most, 10 minutes idle
  (`session_minutes`, `idle_minutes`), kept in memory;
- each lever that cuts service shows what it will do, and asks for your
  passkey again before it acts: a new challenge each time, answered by
  a passkey of the account that is signed in (another operator's
  passkey does not count). Approving another operator's lever asks the
  same way.

Passkeys are checked against the site's address (`[site] base_url`,
scheme, host name and port), so open the control room at that address,
`/admin/control/`. A browser cannot use the site's passkeys on a page
reached by IP address, another name or another port, which for now
includes the separate `listen` address below. With the database down, nothing can check a passkey: use
`engine admin break-glass` from the host. A break-glass session confirms
levers with the eight-digit code printed beside its link.

`require_2fa` is no longer used and changes nothing. It is still
accepted, so older `site.toml` files load.

## The panel

- **The site:** its mode, what the gate turned away, the blocked
  networks, the rate limit and the "under attack" check.
- **Compartments:** a status light for each (up, degraded or off) with
  the reason, and its lever (switch off, or bring back).
- **Gauges:** the database pool and each compartment's share of it,
  memory, disk, the job queue, the shedding level, publishing and
  editing, each with its levers.
- **Traffic:** live graphs of requests a second, latency and errors over
  the last five minutes.
- **Other levers:** revoke every session and token, rotate secrets,
  purge the CDN, roll back.

Every reading is text first, with a meter, light or graph beside it.
`/admin/control/readings.txt` has them all as plain text. With the
real-time feed (`realtime`), the readings update every second; when the
feed is switched off or not compiled in, the page is current when
loaded and on reload.

## The levers

Each lever is recorded in the audit log, with a preview first and a
reverse where there is one:

- **Switch a compartment off, or bring it back.** Bring back switches
  it on, closes its breaker, or starts it now.
- **Mode:**
  - `read-only` refuses any request that would change something
    (`503`);
  - `files-only` serves published files only: no feature, no page
    rendered per request, no render of a missing page;
  - `normal` undoes both.
- **Shedding level by hand** (0 to 4): it never goes below what you
  set.
- **Pause or resume** the job queues (jobs, mail, webhooks), publishing
  (changes wait in the change log) or editing.
- **Rate limit per address:** requests a second, with bursts of twice
  that; more get `429`.
- **Block** an address or a network (`203.0.113.0/24`, `2001:db8::/32`):
  `403` for everything, published files included. The preview warns
  you if your own address is in it.
- **"Under attack" check** for every visitor (below).
- **Hold:** automatic recovery stops until you release it.
- **Revoke every session and API token.** Every other control room
  session ends too.
- **Rotate secrets:** the ones the engine owns, which are the host
  credential and the key of the "under attack" passes. Secrets that
  come from the environment are not the engine's to rotate.
- **Purge the CDN:** everything, through the site's purger
  (`[cache.cdn] purge`).
- **Roll back** is not available yet: the engine keeps no previous
  release or publish. Content keeps its revisions.

Country blocks need a GeoIP database and are not supported yet. Database
failover, scaling and restoring a backup will join the levers with their
milestones.

The control room's own paths, the engine UI's files and the health
endpoint are never refused by a mode, the rate limit or the check, so
you can always undo a lever.

### The "under attack" check

While it is on, a visitor without a pass gets a small page: "Checking
your connection". It sets a pass cookie and continues to the page after
a second, or at once with its link. The pass is signed for the
visitor's address and lasts an hour.

- It needs no JavaScript, so it works with screen readers and with
  scripts off.
- Clients that keep no cookies, as most floods do, never get past it.
- It is not a proof of work. A bot challenge comes with account
  security.

### Manual over automatic

- An operator's switch-off is never undone by the breaker's trials or
  the start supervisor.
- With the **hold** on, nothing comes back on its own: a degraded
  compartment gets no trial, and a failed start is not retried, until
  an operator brings it back. Self-healing (v1.1) and the scaler (v1.7)
  will respect it too.
- The levers' state is kept in `.engine/control.json`, so a restart
  keeps the operators' changes. The server says so when it starts.

### Two operators

With `two_person = true`, revoke-all waits until a second operator
approves it in the panel (or with `engine control approve <id>`). A
second operator is a different account. Restore and failover will join
this rule.

## Its own door

```toml
[control]
listen = "127.0.0.1:4401"   # off by default
allow = ["127.0.0.1", "10.8.0.0/24"]
session_minutes = 30
idle_minutes = 10
two_person = false
reserved_connections = 2
trusted_proxies = ["127.0.0.1", "::1"]   # see below
proxy_hops = 1
ipv6_prefix = 64
```

- `listen` puts the control room on a separate address as well, for
  example on a management network or a VPN, so a flood of the public
  address does not reach it. That listener runs on the control room's
  own thread and answers only the addresses in `allow` (this machine,
  unless you say otherwise).
- Every control room answer is `Cache-Control: no-store`, with no CDN
  header.

### Who the client is

One rule names the client everywhere: for blocks, the rate limit, the
"under attack" pass, the audit log and the allow-list.

- The client is the address that connected, unless that address is a
  trusted proxy (`trusted_proxies`). The default trusts this machine when
  `[auth] behind_proxy` is on (Caddy, the front door, on the same host),
  and nobody otherwise.
- Behind a trusted proxy, every `X-Forwarded-For` line is read in order
  as one list. The client is the entry `proxy_hops` places from the
  right: what your proxies appended, never what the client wrote before
  it.
- If those entries are malformed, the engine uses the proxy's own
  address, never a value the client chose. The allow-list then refuses
  the request: a client it cannot name never counts as the local proxy.
- The rate limit counts IPv6 clients per `/64` (`ipv6_prefix`), since
  one subscriber usually holds a whole `/64`. When its table is full, it
  forgets the address seen least recently. A new address in a full
  table starts with an empty allowance, so sending from many addresses
  never gives a flooder a fresh one.

## The closed world

The engine knows every real URL of the site: its published files, its own
paths (`/admin/`, `/account/`, `/api/`, `/_engine/`, `/media/`) and the
pages it renders. Everything else is a miss, and every miss is sorted:

- **Typo:** under one of the site's own top-level folders (`/blog/helo/`).
  Counted, nothing more.
- **Stray:** any other plausible path. Counted, nothing more.
- **Impossible:** a probe for software the site doesn't run: WordPress
  (`/wp-login.php`, `/wp-admin/`), database tools (`/phpmyadmin/`),
  version-control folders (`/.git/`), secrets (`/.env`, `/.aws/`), and
  `.php`, `.asp`, `.jsp` or CGI scripts.

One impossible request marks the client. The engine answers it with the
site's ordinary 404 page, without trying to render it, and writes the
client's address into the reflex list, `.engine/reflex/` in the site
folder. Caddy reads that list on every miss (`deploy/hammerwright-site.caddy`),
so the client's next misses get the same 404 page from Caddy without
waking the engine. Probes for hidden files (`/.env`, `/.git/config`) are
treated the same way; other hidden files are never served.

- **Short bans:** 15 minutes, doubled each time the client is caught
  again within a day, 4 hours at most. A ban is never permanent: many
  people can share one address behind carrier-grade NAT.
- **One class of path:** a marked client is refused only misses. Published
  pages, the admin, sign-in, forms and the API still answer, so a neighbour
  behind the same address loses nothing they could have had. A page the
  engine would render on its first visit is a miss too, so a marked
  address sees it only after the ban.
- **Nothing kept:** bans end on time, and `engine serve` empties the list
  when it starts and stops.
- **Never this machine:** the front door's own address and the trusted
  proxies (see "Who the client is") are never marked.
- **Passive:** the engine only watches for paths that don't exist. It
  never adds decoy links or pages for anyone.

If the site really serves PHP files beside the engine, say so in
`[defense] allow` and those paths stay ordinary misses (see "Site
configuration").

With nginx as the front door, the same list works with
`if (-f /srv/site/.engine/reflex/$remote_addr) { return 404; }` in the
location that sends misses to the engine.

### Fake crawlers

A client whose `User-Agent` claims to be Googlebot, Bingbot, Applebot,
YandexBot or Baiduspider must prove it the way those search engines
document: its address's reverse-DNS name is under their domain
(`googlebot.com`, `search.msn.com` and so on), and that name resolves back
to the same address.

- The check never delays a page. A request only reads the cache; an
  address not seen before is looked up after its answer is sent, at most
  eight at once. A pass is kept for a day and a failure for an hour.
- A failure is **flagged, not refused:** it is counted, logged once an hour
  per address ("fake crawler: … flagged, not refused"), and marked on the
  request for site code that cares. The request is served as usual.

Turn the check off with `[defense] verify_crawlers = false`.

## Break-glass: from a shell on the host

Both commands work while the database is down.

- `engine control` pulls the same levers:
  - `engine control status`;
  - `engine control mode files-only`;
  - `engine control block 203.0.113.0/24`;
  - `engine control bring-back search`;
  - `--preview` with any lever says what it would do.

  It talks to the running server over its control socket. With no
  server running, levers that have state are saved for its next start.
- `engine admin break-glass` prints a one-time sign-in link, valid for
  5 minutes (`--minutes`, up to 15), and an eight-digit confirmation
  code. The link signs in once. Dangerous levers then ask for the code,
  which is never in the link.

The credential behind both is `control.key`: 32 random bytes, readable by
the site's owner only (0600, in a 0700 folder). It is in
`/var/lib/hammerwright/sites/<site>` when the host made that folder for the
site (the shipped unit does), with the levers' state and the waiting audit
entries, so a full site filesystem doesn't stop the control room. Elsewhere
these files are in the site's `.engine/` folder, which has its own
`.gitignore`. The server makes it when it first
starts, and refuses it if others can read it. The control socket,
`.engine/control.sock`, is 0600 too. The server also checks the
caller's user id, and every request must carry the credential.

### Logged and alerted

- Every lever, sign-in and break-glass use goes to the audit log (the
  flight recorder), with source `control` and the operator as the
  actor.
- While the database is down, entries go to
  `control-audit.jsonl` on the host, beside the key. They are written to the
  audit log, with their original time, once the database answers.
- Each break-glass link issued or used prints an error-level `ALERT`
  line in the server's log.
- It is also counted in the health endpoint's detail (`control`), for a
  monitor to watch. Mail and notification alerts come with the
  notifications feature.

## On a host: one control room for every site

On a host, the control room runs as its own process, outside every
site and outside the sites' share of the machine, so it answers while
every site on the host is stopped or starved. A host with no sites runs
it alone.

- **Its own store.** Operators, their passkeys, the devices allowed in
  and the audit log live in the room's state folder
  (`/var/lib/hammerwright/control-room`, 0700), not in any site's
  database. Sign-in is a passkey only; levers that cut service ask for a
  fresh passkey assertion.
- **A WireGuard door only.** The room listens on its WireGuard
  interface (`hwcr0` by default) and nowhere else. The public address
  never answers on its port, and without WireGuard the room does not
  start.
- **Each site's socket.** The room reads every site's gauges and pulls
  its levers through the site's control socket, asking all sites at
  once and waiting at most two seconds: a site that does not answer is
  shown as such, and the rest of the panel still works.
- **Not root.** The room runs as the system user `hammerwright-control`,
  a member of each site's group (in shared-user mode, of the one shared
  group). A site's control key is 0640 and its socket 0660, both in the
  site's group, so the room reads them as a group member; the socket
  admits the site's own user and the room's group and refuses everyone
  else, root included. The few commands the room may run as root
  (starting or restarting a site's service) are listed exactly in
  `/etc/sudoers.d/hammerwright-control`, written and checked with
  `visudo -c` by `engine control-room install`; the user is never in the
  `sudo` or `wheel` group. Every such call is written to the room's audit
  log before it runs and again with its outcome. `engine doctor` warns
  when the drop-in says more than that list or the user is in a
  general-root group.
- **https.** Browsers only offer passkeys on https, so the room serves
  its origin's certificate (`--tls-cert`, `--tls-key`); the name must
  resolve to the room's WireGuard address.

```sh
engine control-room init --origin https://control.example.org:8443 \
    --endpoint host.example.org:51820 \
    --tls-cert /etc/ssl/control.pem --tls-key /etc/ssl/control.key
wg-quick up /var/lib/hammerwright/control-room/hwcr0.conf
engine control-room site add blog /srv/blog
engine control-room install                # as root: the user, its groups, the sudo list
engine control-room operator add ana      # prints a setup link
engine control-room peer add "ana's phone" # a WireGuard config and QR code
engine control-room serve                  # or the systemd unit
engine control-room break-glass            # from a shell on the host
```

The unit `deploy/systemd/hammerwright-control-room.service` runs it
as `hammerwright-control` with a watchdog, `Restart=always`,
`OOMScoreAdjust=-1000` and `CAP_NET_ADMIN` for WireGuard. Run
`site add` and `site remove` as root: they keep the room's group
membership and sudo list current, then restart the room so it picks up
a new group. A site folder must let its group in (0750 or wider for the
group), and its socket path must fit in `.engine/` (under 100 bytes),
or the room cannot reach it.

## Checking it

`scripts/check-control-room.sh` runs the spec's two acceptance tests
against a real server:

- flood the site from a container, break two compartments, then time an
  operator signing in, switching to published files only, blocking the
  flood's source and bringing the compartments back;
- stop the database, sign in with break-glass, pull a lever, start the
  database again, and check the lever reaches the audit log.

`crates/engine-cli/tests/control.rs` covers every lever in-process.
