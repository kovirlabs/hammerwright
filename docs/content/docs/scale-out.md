+++
title = "Several engine nodes"
description = "Run several engine serve processes for one site on one PostgreSQL: one publishes, all serve, and a load balancer follows their readiness."
weight = 31
+++

Any number of `engine serve` processes (nodes) can serve one site from one
PostgreSQL database. Every node serves requests; one of them, the
**leader**, publishes. They share the database and the site's output
folder (a shared or replicated folder, or a bucket publish target).
Nothing a node keeps in its own memory makes another node answer wrongly;
what stays per node is listed below with the reason.

## One publisher at a time

The leader holds a PostgreSQL session advisory lock on a connection of its
own. Advisory locks are local to a database, and each site has its own
database, so the lock is the site's. While a node holds it:

- it listens for content changes and publishes them (the other nodes hold
  no listening connection for that);
- it alone takes the Site maintenance page's jobs (`maintenance.*`, queued
  by any node, scheduled or asked for): a re-render asked for on two nodes
  runs twice on the leader, one after the other, never on two nodes at
  once.

The leader checks its session every 2 s and stops publishing as soon as a
check fails. PostgreSQL releases the lock when the session ends: when the
process stops or is killed the socket closes and the lock is free at
once; when the leader's machine vanishes without closing it, short
server-side keepalives end the session within about 11 s. The other nodes
try to take the lock every 2 s, and a new leader first catches up from the
change log's shared cursor, so nothing is lost in the handover.

A follower still answers a request for a published page whose file is
missing by rendering and writing that one page (render on miss): the
write is atomic and idempotent, and the leader's next batch rewrites it.

`engine rebuild` from the command line takes the publish lock for as long
as it runs, so it never races a leader's build. While a serving node
leads it refuses, naming that node; use the Site maintenance page, which
queues the work for the leader, or run it when no node serves.

## Fragment cache

Each node keeps its own fragment cache. The leader's publish reports
become a `NOTIFY` on `engine_realtime`, and every serving node listens on
that channel for as long as it runs, whether or not anyone follows a live
region on it: an edit drops the fragments that recorded its tags on every
node. When a node's listening session is opened or reopened (after an
outage, or after a sleeping database woke), it drops every fragment,
since whatever was sent meanwhile is lost. This needs the `realtime`
feature (the `app` preset); a `cms` build without it keeps one node, or
relies on `[cache] fragment_ttl_seconds`.

## Published output in generations

The output folder (`public/`) is a symbolic link to one **generation**,
`.public.gen/<n>/` beside it. A build (`engine build`, or a re-render on
the leader) writes the next generation and then renames a new link over
`public` in one step, so a reader on any node, or Caddy serving the folder
directly, sees either the whole old output or the whole new one. The link
is relative, so nodes that mount a shared folder at different paths agree.

- **Every node serves whatever generation it finds.** It resolves the link
  at most once a second (a stat), and at once when the leader's `NOTIFY`
  (on the realtime channel) says the link moved. A node never restarts for
  a new generation.
- **Publishes between builds** write each changed page into the current
  generation, replaced by rename, as on a single node.
- **Disk:** files a build didn't change are hard links into the previous
  generation, so a generation costs disk only for what changed.
- **Old generations** are kept for `ENGINE_KEEP_GENERATIONS` swaps (default
  3, at least 2: a node a second behind still serves a complete one), then
  cleared. Past the disk watermark only the previous one is kept.
- An output folder from before generations becomes the first generation at
  the next build.

**A bucket** (`[publish] target = "s3"`) holds one copy and is served
directly by the CDN, so it has no folders to switch: `engine build` uploads
every new and changed file first, then writes the pointer object
`.engine-current.json` (the build manifest's SHA-256), and only then
deletes what the build dropped. A reader that finds generation X in the
pointer finds every file of X.

## Rolling deploys

After the release that seals account addresses, run `engine keys move-accounts`
only once every node is on it
([moving an existing site](/docs/databases/#moving-an-existing-site)).

Restart one node at a time: with `ENGINE_DRAIN_SECONDS` set, `SIGTERM`
turns readiness off, gives up the publish lock at once (another node
publishes while this one drains; a batch already running ends, its writes
are atomic renders the next leader catches up from), finishes the requests
in flight and stops. The balancer has moved its traffic by then.

**Migrations follow expand and contract.** While nodes roll, the previous
release runs against the schema the new release migrated, so a release's
migrations may only add: new tables, nullable columns or columns with a
default, indexes, functions. Dropping, renaming or retyping something,
`SET NOT NULL`, a required column without a default and `TRUNCATE` are
split in two: the release adds the new shape and writes both; a later
release, whose predecessor no longer uses the old shape, removes it in a
migration marked `-- migrate:contract`.

`engine migrate lint <files>` checks migration files against the rule (no
database needed). `scripts/check-rolling.sh` lints the migrations added
since the merge-base with `main`, builds that commit's binary, and runs its
smoke test (pages published and rendered per request, an edit published) against the schema this
release migrated.

## Liveness and readiness

| Check | Path | Fails when |
|---|---|---|
| Liveness | `GET /_engine/alive` | the process doesn't answer (it never asks the database) |
| Readiness | `GET /_engine/ready` | the database can't be reached and there is no published copy to answer from; migrations this binary expects are pending; the database has a contract migration (`-- migrate:contract`) this binary doesn't know; the node is draining |

Both answer plain text with `Cache-Control: no-store` and no detail.
`/_engine/health` keeps its JSON detail for people and monitoring.

**Has this node found the primary?** Readiness doesn't say: a node with a
published copy stays ready while the database is down, so visitors keep
their pages. The [health detail](/docs/operations/#health-check) does, in
its `database` section:

- `primary_reachable`: whether this node has reached a server that takes
  writes since it last lost one. `false` while the primary is down or only
  a standby answers. `null` when no URL has
  `target_session_attrs=read-write` (or `primary`), because the node then
  doesn't check. Behind a pooler, `direct_url` with that setting is enough.
- `primary_losses`: how many times the node has lost the primary since it
  started.

It is what the node's own connections last found; asking never runs a
query. A node notices a loss when a query or the publish lock's session
fails, within about five seconds even when idle. A quick failover can be
over before you look, so note `primary_losses` first, and wait until it
has gone up and `primary_reachable` is `true`.

**Draining.** With `ENGINE_DRAIN_SECONDS` set (at most 60), a node that
gets `SIGTERM` fails its readiness check at once but goes on answering for
that many seconds, so the balancer takes it out of the pool before it
stops taking connections. Set it above two health-check intervals. Unset,
a node stops at once, as a single node should.

`deploy/Caddyfile.nodes` balances the nodes on `/_engine/ready` (checked
every 2 s) and serves the shared output folder itself (`NODES_LISTEN`
sets its address). `engine doctor` shows how many engine processes are connected
and which one holds the publish lock.

## The database: failover, replicas and poolers

All keys go in `[database]` in `site.toml`; each has an environment
variable that wins over it.

| Key | Environment | What it does |
|---|---|---|
| `url` | `ENGINE_DATABASE_URL` | may list several hosts: `postgres://engine@db1,db2:5433/site?target_session_attrs=read-write` |
| `replica_urls` | `ENGINE_DATABASE_REPLICA_URLS` (comma-separated) | streaming replicas that serve signed-out visitors' request-rendered pages |
| `replica_max_lag` | `ENGINE_DATABASE_REPLICA_MAX_LAG` | seconds a replica may be behind before it is left out (default 5) |
| `pooler` | `ENGINE_DATABASE_POOLER` | `"transaction"` when `url` is PgBouncer in transaction mode |
| `direct_url` | `ENGINE_DATABASE_DIRECT_URL` | the server itself (not the pooler), for `LISTEN` and the publish lock |

**Failover.** With several hosts in `url` and
`target_session_attrs=read-write` (or `primary`), the engine uses the
first host that takes writes. When the primary goes away and a standby is
promoted (by Patroni, `pg_ctl promote` or a person), the first query that
fails makes the engine look again: it finds the new primary, every pool
switches to it, and connections opened to the old one are dropped instead
of reused. No restart. The leader's publish-lock session checks itself
every 2 s, so an idle node notices too; it takes the lock again on the new
primary, and the `LISTEN` connections reconnect there. A write that hits a
primary just demoted to a standby (`25006 read-only transaction`) didn't
run, and is run again on the new primary. Requests during the switch may
answer 503 for a few seconds; published pages are served throughout.
Nothing here promotes a standby: that is the failover manager's job.

**Read replicas.** A signed-out visitor's page that is rendered per
request (a `request` route, or a query string) reads from a replica, in
turn when there are several. Everything else uses the primary: signed-in
pages, sessions, sign-in, forms, the admin, the API, jobs, publishing, and
within a page any statement after the first one that writes. Once a
second each replica is asked how far behind it is
(`pg_last_xact_replay_timestamp()`, zero when it has replayed everything
it received); one further behind than `replica_max_lag`, or that doesn't
answer, serves nothing until it is back, and its reads go to the
primary. A page may show what was true up to `replica_max_lag` ago; it
never shows a signed-in editor their own stale edit, because signed-in
pages read from the primary.

**PgBouncer.** In transaction mode a server session lasts one
transaction, so nothing the engine sends through `url` relies on session
state: no `SET` (row-level-security keys are `SET LOCAL` inside each
transaction), no `LISTEN`, no session advisory lock. Prepared statements
stay on: **transaction mode needs PgBouncer 1.21 or later with
`max_prepared_statements` above 0** (e.g. 200), which tracks the
engine's protocol-level statements per server connection. An older
PgBouncer, or the setting at 0, fails queries with "prepared statement
does not exist". This departs on purpose from the spec, which turns
prepared statements off in transaction mode: off, the database library
splits each query in a way transaction pooling can break, and every
statement is parsed again. `deploy/pgbouncer.ini` is a working example:

```ini
[pgbouncer]
pool_mode = transaction
max_prepared_statements = 200
ignore_startup_parameters = extra_float_digits
stats_users = engine
```

`LISTEN` and the publish lock
connect through `direct_url`, which may list several hosts like `url`.
`engine migrate` uses `owner_url` (or `url`); its locks are per
transaction. `engine doctor` warns when `url` looks like PgBouncer (port
6432 or a host named so) and `pooler` isn't set, when `pooler =
"transaction"` has no `direct_url`, and when `direct_url` looks like the
pooler. With `pooler = "transaction"` it asks PgBouncer's admin console
(database `pgbouncer` on `url`'s host and port, as `url`'s user, which
must be in `stats_users`) for `SHOW VERSION` and `max_prepared_statements`:
"NOT MET" names what falls short, and a console it can't reach is a
warning that it can't tell, never a failure. A serving node asks once on
start and warns when the requirement isn't met. It also shows the
primary in use and each replica's lag.

## What stays per node

| State | Where | Per node because |
|---|---|---|
| API rate limits | `engine-api` `limit.rs` | a fixed window in memory; with N nodes a client gets up to N times the limit. The edge (Caddy or the CDN) is where a shared limit belongs; the per-node limit still bounds what one node does. |
| Form limits during an outage | `engine-forms` `outage.rs` | only while the database can't be read; each node spools to its own disk and replays later, when every post is counted again in the database. |
| Unsaved previews in the visual editor | `engine-admin` `editor.rs` | a preview is kept for its frame on the node that rendered it; a frame fetched from another node shows the last saved version instead. Keep the admin on one node (`lb_policy cookie` for `/admin/*`) if editors use live preview. |
| Reflex bans and the closed-world counters | `engine-core` `defense` | bans are marker files in the reflex folder, which the front door reads: when the nodes share that folder they apply to all of them; the counters behind them are per node. |
| Redirects | `engine-core` `redirects.rs` | read from the redirect file in the output folder and reloaded when the file changes, so every node sharing the folder answers the same. |
| Pause publishing (control room) | the publisher | a lever on the node it is sent to; pause the leader (`engine doctor` names it). |
| Live-region subscribers | `engine-realtime` | each node serves its own streams; events reach every node through `NOTIFY`. |
| The control room's socket | `.engine/control.sock` | one per site folder; a second node on the same folder serves without one. |

Sessions, jobs, locks, the change log, the publish cursor and the tag
index are in PostgreSQL, shared by every node.

## The failover drill: a node, then the primary

`scripts/check-nodes.sh` (the host workflow's `nodes` job) is the drill
for the whole scale-out setup, and the check for spec v1.1's "one engine
node and then the primary database are killed under load; no published
page fails, and editing resumes without manual steps". It runs two nodes
of the example CMS site behind `deploy/Caddyfile.nodes`, on a PostgreSQL
primary and a streaming replica of it (`pg_basebackup -R`, in containers
of the check's own) named together in one `url` with
`target_session_attrs=read-write`. Load from the loadgen container (wrk)
runs on published pages and on a page rendered per request for the whole
drill, and every edit is saved by a signed-in editor through a node's
admin, as a person would:

1. The leader, node A, is killed with `SIGKILL`. Node B takes the publish
   lock; an edit saved through B's admin is published.
2. A starts again and becomes ready; a full build switches the output to
   a new generation under load.
3. B drains on `SIGTERM` (readiness off, requests finished, the lock
   given up at once); A takes the lock and publishes the next edit.
4. B starts again. The primary is killed with `SIGKILL` and the replica
   promoted with `pg_ctl promote`, the step Patroni or the operator takes.
   Nothing is done on the nodes: both answer `/_engine/ready` again, the
   publish lock is taken again on the new primary, and an edit saved
   through B's admin is published.

What it proves: no published page request fails during the whole run
(every one answered 2xx or 3xx, no socket error, and the load still
running when the drill ends); editing resumes after each kill without a
manual step; liveness on `/_engine/alive` answers on both nodes every
time it is asked from the primary's kill on, since it never depends on
the database. Pages rendered per request may answer 503 for the few
seconds the database switches; the check counts and shows them. In the
host workflow the nodes run in `hammerwright-sites.slice` under a site's
memory ceiling, and the check fails if the kernel killed anything there.
On failure the job prints the nodes', databases', Caddy's and the load's
logs (kept in `target/check-nodes-logs/`).

To run the drill on your own setup, do the same by hand: kill a node, then
stop the primary and promote a standby your way, and watch that published
pages keep answering, that every node's health detail shows a higher
`primary_losses` and `primary_reachable` back at `true` (readiness alone
can stay `200` throughout), and that `engine doctor` names the new primary and the leader.


The [edge](/docs/edge/) in front of real nodes has a check of its own,
`scripts/check-edge.sh`. It drains one node and kills the other, and
checks that the edge routes on `/_engine/ready` alone. It asks
`/_engine/alive` only to tell a draining node from one that is down.

## v0.1.1 acceptance

```sh
scripts/check-acceptance-v011.sh
```

This runs every v0.1.1 (roadmap item 14) check in one go: the control
room's capsule (`check-control-room.sh`), site maintenance, the PSI
supervisor with the slice (`check-slice.sh`, root on a throwaway machine
only), this drill, backups and point-in-time restore
(`check-restore.sh`), the edge (`check-edge.sh`) and every feature
combination (`check-features.sh`). A failing step does not stop the run;
every failure is listed at the end. In the host workflow,
`acceptance-v011` runs it with `--in-host` and waits for the jobs that
run the heavy checks.
