+++
title = "Agency operations"
description = "Running many client sites: encrypted credentials, feature flags, the health check, structured logs with an error-reporting hook, and what keeps one site from starving the others."
weight = 30
+++

Four tools for running sites for clients. Each works per site: a site's
credentials and flags live in its own database, and every log line names
the site it came from.

## Credentials

API keys, passwords for outside services and other secrets a site's code
needs are kept in the site's database, **encrypted** with the site key
(ChaCha20-Poly1305, each value bound to its name). The key is never in
the database: set `ENGINE_SECRET_KEY` (32 or more random characters, for
example `openssl rand -base64 48`) or name a key file with
`[auth] secret_key_file` (a Docker or systemd secret). It is the same key
that encrypts two-factor secrets and seals
[account fields](/docs/databases/#sealed-account-fields); see there for how to
change it.

With systemd, `LoadCredential=engine_secret_key:/etc/hammerwright/site.key` in
the unit is enough: the engine finds the credential by that name. A command run
in a shell has no unit's credentials, so give it the variable or the file.

```sh
engine credentials edit                 # opens them in $EDITOR as TOML
engine credentials show                 # the names and when they changed
engine credentials show stripe.key      # one value, to standard output
printf %s "$VALUE" | engine credentials set smtp.password
engine credentials remove smtp.password
```

`edit` writes the plain text to a file only you can read, in
`$XDG_RUNTIME_DIR` (memory) when there is one, and removes it when the
editor closes. Names are 1 to 64 of `a-z`, `0-9`, `_`, `.` and `-`; quote a
name with a dot in the editor (`"stripe.key" = "…"`).

The server decrypts the credentials once, at start, and refuses to start
if they cannot be decrypted (no key, or a different key). Restart it after
a change. In a site crate's code:

```rust
let key = cx.credentials().get("stripe.key").map(|s| s.expose());
```

A value prints as `***` in logs and debug output; only `expose()` gives
it out.

## Feature flags

Named on/off switches for a site's own code: try a feature on one client's
site, or switch it off without a deploy.

```sh
engine flags list
engine flags on new-checkout
engine flags off new-checkout
engine flags delete new-checkout   # forget it: it reads as off
```

Operators can also turn flags on and off in the
[control room](/docs/control-room/) ("Feature flags"). Every change is
in the audit log (`flag.on`, `flag.off`, `flag.delete`, with who made it).

Reading a flag costs no query: `cx.flags().is_on("new-checkout")` looks
in memory. The server loads the flags at start and reloads them every 15
seconds, so a change from the command line reaches a running server within
that; a change in the control room is seen at once. A flag nobody set is
off.

## Health check

`GET /_engine/health` answers `200` when the database is up and `503`
otherwise; with the detail (a request from the machine itself, or with
the `ENGINE_HEALTH_TOKEN` bearer token) it reports every
[compartment](/docs/compartments/): its state, why, and its share of the
pool. `?format=text` gives the same as lines of text. The report holds no
secrets: no configuration, no credentials, and a reason that quotes a
connection URL shows it without its password.

In the detail's `database` section, `primary_reachable` says whether this
node has reached a writable primary since it last lost one, and
`primary_losses` counts the losses. During a database failover, wait on
these rather than on readiness, which stays `200` while there is a
published copy to serve:

```sh
curl -s http://127.0.0.1:4400/_engine/health | jq .database
```

See [Several engine nodes](/docs/scale-out/#liveness-and-readiness) for
what they mean exactly and when `primary_reachable` is `null`.

For a load balancer, `GET /_engine/alive` (liveness: the process answers)
and `GET /_engine/ready` (readiness: it can serve the site, and isn't
draining) answer plain `200` or `503`; `ENGINE_DRAIN_SECONDS` keeps a
stopping node answering for a while with readiness failing. The output
folder `public/` is a link to its current generation (`.public.gen/<n>/`,
`ENGINE_KEEP_GENERATIONS` kept, default 3); back up or copy the folder the
link points to. See [Several engine nodes](/docs/scale-out/).

## Structured logs

Every line the server logs about a request or a background failure has the
time, the level, the message and, when known, the site, the compartment
and the request id (the `X-Request-Id` header from your proxy, or one made
up). Set `ENGINE_LOG_FORMAT=json` to get one JSON object per line for a log
shipper:

```json
{"ts":"2026-12-02T10:00:00Z","level":"error","msg":"request render /shop/: …","request_id":"4f2a9c01d3e8b7a6","site":"acme","compartment":"pages"}
```

Passwords in URLs are hidden in every line (`postgres://app:***@db/acme`).

### Error reporting

Errors are also handed to every reporter a site crate installs, so they
can go to a file, a queue or a counter. The engine itself calls no outside
service.

```rust
struct Count(std::sync::atomic::AtomicU64);
impl engine_cli::log::ErrorReporter for Count {
    fn report(&self, _event: &engine_cli::log::Event<'_>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
engine_cli::log::add_reporter(std::sync::Arc::new(Count(Default::default())));
```

A reporter runs on the thread that logged: keep it quick, and send to an
outside service from a task of its own.

## The slice, the reserve and the floor

Four limits keep one site, or all of them, from taking the host down, and a
supervisor shares the sites' part out between them. They
belong to the hosting admin (`/etc/hammerwright/host.toml`); no site can
change them.

| Limit | What it stops | Set by |
| --- | --- | --- |
| The sites' slice | sites using more memory, CPU or tasks than the host can spare | `hammerwright-sites.slice` |
| One site's memory ceiling | a runaway site getting its neighbours killed | `[reserve] site_memory_percent`, `engine host slice --write` |
| The reserve | the OS and the control room being left with too little | `[reserve]`, `engine host slice --write` |
| The storage floor | sites filling the disk | a filesystem or quota of their own, and `[reserve] storage` |
| The supervisor | a bursting site slowing its neighbours down | `[supervisor]`, `hammerwright-supervisor.service`, its user ([`engine host supervisor-user`](/docs/cli/#engine-host-supervisor-user)) and its polkit rule ([`engine host supervise`](/docs/cli/#engine-host-supervise)) |

[The sites' slice and the host's reserve](/docs/deployment/#the-sites-slice-and-the-host-s-reserve) is in the
deployment guide, with [one site's memory ceiling](/docs/deployment/#one-site-s-memory-ceiling).
`engine doctor` shows all four: the limits in force, the floor, the free space
and the headroom (what sites may still write).

### The storage floor

The floor is disk space that site writes never use. Without a setting it is a
twentieth of the filesystem, from 512 MiB to 5 GiB and at most a quarter:

```toml
[reserve]
storage = "10G"    # a whole number with K, M or G; 64M or more
```

The engine reads it when it starts. Past the floor:

- publishing, uploads, form posts, inbound mail and saved content are refused
  with `507` and a message that says why (the API's code is `storage_full`);
- pages are still served, people can sign in, and deleting works, so space
  can be freed;
- administrators get one `storage_full` alert, by the notifications they
  chose, and the log has an `ALERT` line;
- changes that wait are published once there is room, within a minute.

### Give the sites a filesystem of their own

The engine's check covers what the engine writes. It can't stop PostgreSQL, or
a site's process that was taken over, so put a wall in the filesystem as well.
Keep `/srv/hammerwright` (the sites) and `/srv/hammerwright-pg` (their own
PostgreSQL servers) apart from `/var/lib/hammerwright`, in one of two ways:

**A filesystem of its own** (preferred: it works on every host, with any
filesystem). A partition or a logical volume mounted at `/srv`:

```sh
lvcreate -L 200G -n sites vg0
mkfs.ext4 /dev/vg0/sites
echo '/dev/vg0/sites /srv ext4 defaults,nodev,nosuid 0 2' >> /etc/fstab
mount /srv
```

**A project quota**, when there is one large filesystem (XFS mounted with
`prjquota`; ext4 needs the `project` and `quota` features as well). Both
folders share one project, so one limit holds for both:

```sh
xfs_quota -x -c 'project -s -p /srv/hammerwright -p /srv/hammerwright-pg 42' /
xfs_quota -x -c 'limit -p bhard=200g 42' /
```

`engine doctor` says which one it found (`held by`), and warns when there is
only the engine's check.

What stays outside, and can be written when the sites' part is full:

- **The control room's files**: its key, lever state and waiting audit entries
  are in `/var/lib/hammerwright/sites/<site>` (the unit's `StateDirectory=`).
  An upgraded site moves them there from `.engine/` when it starts.
- **Logs** go to the journal, which has limits of its own (`SystemMaxUse=` and
  `SystemKeepFree=` in `journald.conf`).
- **A site's `/tmp` and `/var/tmp`** are in memory, 64 MiB each, and count in
  the slice.

A PostgreSQL server shared by the sites keeps its data wherever the
distribution put it, usually on the host's own filesystem. Move it to the
sites' filesystem, or watch it yourself.

### Check it

`scripts/check-slice.sh` (root, on a machine made to be thrown away; host CI)
lets one site take every CPU, all the memory its ceiling allows, all the tasks
and the whole disk. The other site must answer every request (p95 within
500 ms, none over 5 s), its engine must not be killed or restarted, and the control room must still write its state.
The control-room capsule runs as its shipped unit (`hammerwright-control-room`,
in `system.slice`, outside the sites' slice) and must answer within the same
bounds, without a restart or a memory kill.

## Backups

Scheduled backups of the database (with point-in-time recovery), the
media and the published output, their retention and the restore are in
[Backups and point-in-time restore](/docs/backups/).

## Security and accessibility questionnaires

When a client sends a questionnaire, start from the
[security overview](/docs/security-overview/): what the product does, what
is your part as the operator, what is not provided, and a mapping to SOC 2
and ISO 27001. The [accessibility conformance
report](/docs/accessibility-conformance/) covers WCAG 2.2 A and AA.

`scripts/check-acceptance-v013.sh` runs the tests behind those answers in one
go: sign-in, provisioning, roles, connected apps, the two databases, sealed
fields, the audit export, retention and privacy. It also checks that every
question has an answer and that the page's links resolve. The backup, upgrade,
browser and phone checks follow, which take much longer. It needs Docker.
