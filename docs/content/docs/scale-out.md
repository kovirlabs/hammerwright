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

`engine rebuild` from the command line doesn't take the lock; run it only when no node serves, or use the Site maintenance
page, which queues the work for the leader.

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
| Readiness | `GET /_engine/ready` | the database can't be reached and there is no published copy to answer from; migrations this binary expects are pending; the node is draining |

Both answer plain text with `Cache-Control: no-store` and no detail.
`/_engine/health` keeps its JSON detail for people and monitoring.

**Draining.** With `ENGINE_DRAIN_SECONDS` set (at most 60), a node that
gets `SIGTERM` fails its readiness check at once but goes on answering for
that many seconds, so the balancer takes it out of the pool before it
stops taking connections. Set it above two health-check intervals. Unset,
a node stops at once, as a single node should.

`deploy/Caddyfile.nodes` balances the nodes on `/_engine/ready` (checked
every 2 s) and serves the shared output folder itself (`NODES_LISTEN`
sets its address). `engine doctor` shows how many engine processes are connected
and which one holds the publish lock.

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

## The kill-a-node check

`scripts/check-nodes.sh` (the host workflow's `nodes` job) runs two nodes
of the example CMS site on one database behind `deploy/Caddyfile.nodes`,
with load from the loadgen container on published pages and on a page
rendered per request. It kills the leader with `SIGKILL`, publishes an edit
(the other node takes the lock and publishes it, no manual step), starts
the node again, switches the output to a new generation under load, then
drains the other node with `SIGTERM` and publishes again. No published
page may fail. In the host workflow the nodes run in
`hammerwright-sites.slice` under a site's memory ceiling, and the check
fails if the kernel killed anything there. The database's half of the
acceptance (killing the primary) comes with failover.
