+++
title = "The control room"
description = "The operators' panel for every site on a host: status, gauges and graphs, the levers with a preview and a passkey re-check, behind its own WireGuard door, break-glass access from the host, and the audit trail of every lever."
weight = 29
+++

The **control room** is the operators' panel of every site on a host:
operators see every compartment and gauge at a glance and pull levers by
hand when automation is not enough. It stays reachable when everything
else struggles (a flood, a failing feature, an attack, a database that is
down, every site starved), like a spacecraft's capsule.

It is one host process, `engine control-room serve` (the capsule, D010),
behind its own WireGuard door, with its own store of operators and
passkeys (see "On a host" below). Each site has no door of its own: the
room reaches it through the site's control socket. The in-site door of
earlier versions (`/admin/control/`, `[control] listen` and `origin`) is
retired: a `site.toml` that still sets `listen` or `origin` fails to
load with a message naming the capsule, and `allow`, `session_minutes`,
`idle_minutes` and `require_2fa` are ignored with a warning.

## What stays reachable, and why

- **The room is not in a site.** It runs outside the sites' slice, with
  a watchdog and `OOMScoreAdjust=-1000`, and needs no database.
- **Each site keeps reserved capacity** for the room's questions:
  - its own thread and runtime (the sampler and the control socket), so
    a flood that keeps the site's threads busy does not starve it;
  - its own small database pool, two connections by default
    (`reserved_connections`), held open for it alone.
- **Memory, not the database:** everything a site reports is in memory
  (the compartments, the levers, five minutes of samples, the last job
  counts), so it answers with its database down. A site that is stopped
  shows "not running", one that does not answer in two seconds "not
  answering", and the rest of the panel still works.

## Signing in

Only the room's operators can use it (a host's super-admins, D018).
They are not site accounts:

- `engine control-room operator add NAME` on the host prints a one-time
  setup link; the operator opens it through the WireGuard door and
  registers a passkey. Sign-in is a passkey, nothing else: no password
  field, no two-factor code (a passkey that asks for your PIN or
  fingerprint is already two factors);
- sessions are in the room's memory: 30 minutes at most, 10 minutes
  idle; every POST must come from the room's own page (`Origin`);
- each lever that cuts service first shows the site's preview (what it
  does, how to undo it, warnings), then asks for your passkey again: a
  new challenge each time, from the room's own store, answered by a
  passkey of the operator who is signed in. Approving another operator's
  lever asks the same way. Restoring levers (bring back, resume, normal
  mode, unblock) apply at once: undoing is never harder than breaking.

With no passkey at hand, `engine control-room break-glass` on the host
prints a one-time link and an eight-digit code; a break-glass session
confirms each cutting lever with that code and cannot approve.

## The panel

The home page has one card per site (answering or not, its mode, its
database, shedding, compartments not up). Each site's panel, at
`/site/NAME/`, has:

- **The site:** its mode, what the gate turned away, the blocked
  networks, the rate limit and the "under attack" check.
- **Compartments:** the state of each (up, degraded or off) with the
  reason, and its lever (switch off, or bring back); the hold.
- **Gauges:** the database pool and each compartment's share of it,
  memory, disk, the job queue, the shedding level, publishing and
  editing, each with its levers.
- **Traffic:** graphs of requests a second, latency and errors over the
  last five minutes.
- **Feature flags**, **other levers** (revoke every session and token,
  rotate secrets, purge the CDN, roll back) and **approvals** waiting
  for a second operator.

Phone first: one column at 360 px, cards that lay out by their own width,
every reading as text with a meter or graph beside it, icons always next
to a text label, and no control that needs hover. Pages are rendered by
the room on the server and are current when loaded (Refresh reloads).

### Each site's readings, in its own admin

Each site's admin keeps a read-only view of that site's own readings at
`/admin/readings/` (D032): the gauges, each compartment's state and
reason, the feature flags and the traffic graphs, rendered by the site
from the readings it already keeps in memory (no database round trip).
Super-admins, admins and developers see it (and a "Readings" link in
the admin's menu); other roles get `404`. It only reads: it has no forms
and no routes that change anything, and no link to the room's door. A
line on the page says that the levers are in the control room on the
host. Phone first like the room: one column at 360 px, cards that lay
out by their own width, icons beside text labels, nothing on hover.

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
- **Revoke every session, API token and SCIM token.** Every other control room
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

## The site's settings

```toml
[control]
two_person = false
reserved_connections = 2
trusted_proxies = ["127.0.0.1", "::1"]   # see below
proxy_hops = 1
ipv6_prefix = 64
```

### Who the client is

One rule names the client everywhere: for blocks, the rate limit, the
"under attack" pass and the audit log.

- The client is the address that connected, unless that address is a
  trusted proxy (`trusted_proxies`). The default trusts this machine when
  `[auth] behind_proxy` is on (Caddy, the front door, on the same host),
  and nobody otherwise.
- Behind a trusted proxy, every `X-Forwarded-For` line is read in order
  as one list. The client is the entry `proxy_hops` places from the
  right: what your proxies appended, never what the client wrote before
  it.
- Only those rightmost entries are read, so nothing the client wrote to
  their left (whatever its bytes) changes the answer. If they are
  missing, too few or not addresses, the client is unknown: never the
  proxy's own address, and never a value the client chose. Unknown
  clients share one rate-limit bucket.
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
- `engine control-room break-glass` prints a one-time sign-in link to
  the room, valid for 5 minutes, and an eight-digit confirmation code.
  The link signs in once. Dangerous levers then ask for the code, which
  is never in the link.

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
  resolve to the room's WireGuard address. The host's Caddy obtains and
  renews it by DNS-01 without serving the name; point the room at the
  files in Caddy's store (it only reads them). A renewed certificate is
  picked up without a restart: the room watches both files' folders, and
  `systemctl reload hammerwright-control-room` (SIGHUP) reads them at
  once. A pair that does not load (a key that is not the certificate's)
  is refused, the old one keeps serving, and the room's log and alert
  say so.
- **Devices take effect at once.** `peer add` and `peer remove` write
  the door's side to `hwcr0.conf` in the state folder (the record of
  truth) and set the kernel's WireGuard device to match it through
  netlink: a revoked device is gone before the command returns, and the
  devices that stay keep their sessions. Run them as root (or as the
  room's user, which has `CAP_NET_ADMIN`). When the interface is not up
  the record is still written, and the room applies it when it starts.
- **Host scans.** "Host scans" on the room's home page reads each
  disk's SMART health (through `smartctl --json`, when smartmontools is
  installed; otherwise it says SMART is not available), each disk
  filesystem's space and inodes, ext4's own error count and the errors
  the kernel logged about it since boot, and checks the engine binary
  (the running image and the file on disk) and the room's unit against
  a manifest signed with the room's key. `engine control-room manifest`
  writes it (`install` does); run it again after upgrading the binary.
  Every run is in the room's audit log; `engine control-room scan`
  prints the same from a shell.

```sh
engine control-room init --origin https://control.example.org:8443 \
    --endpoint host.example.org:51820 \
    --tls-cert /etc/ssl/control.pem --tls-key /etc/ssl/control.key
engine control-room site add blog /srv/blog
engine control-room install                # as root: the user, its groups, the sudo list, the manifest,
                                           # and /etc/wireguard/hwcr0.conf (the interface alone)
systemctl enable --now wg-quick@hwcr0
engine control-room operator add ana      # prints a setup link
engine control-room peer add "ana's phone" # a WireGuard config and QR code
engine control-room serve                  # or the systemd unit
engine control-room break-glass            # from a shell on the host
```

Root's `wg-quick@hwcr0` reads `/etc/wireguard/hwcr0.conf`, which
`install` writes, root's own, with the interface alone; never point
wg-quick at the room's state folder, whose files the room's user can
write (wg-quick runs a config's hook lines as root). The room puts its
peers into the kernel itself, when it starts and on every change.

### Sharing content between sites

`engine control-room site organisation <site> "<name>"` (or `--none`)
records which organisation a site belongs to, and `site list` shows it.
Within one organisation the room moves [shared
content](/docs/shared-content/) from a library site to its subscribers,
once a minute, or at once with `engine control-room share` (run it as the
room's user, for example `sudo -u hammerwright-control engine
control-room share`; root is refused by the sites' sockets).

The room holds what this needs in its state folder: each site's cell and
its Ed25519 signing key in `cells/`, made on first use, and the last
bundle of each library in `share/`. **Back up `cells/` with the rest of
the room's state**: with a new key, every subscriber must subscribe again.
A site is held to the first cell it reported. If its database was replaced
by another cell's on purpose, run `engine control-room site forget-cell
<site>`.

### The unit

The unit `deploy/systemd/hammerwright-control-room.service` runs it
as `hammerwright-control` with a watchdog, `Restart=always`,
`OOMScoreAdjust=-1000`, `CAP_NET_ADMIN` for WireGuard and `CAP_SYSLOG`
for the kernel log the filesystem scan reads. The sudo list holds one
read-only `smartctl` line per disk; after adding a disk, run `install`
again. Run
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

`crates/engine-cli/tests/control.rs` covers every lever in-process;
the room's pages, previews and re-checks are tested against a stand-in
site socket in `control::capsule`.
