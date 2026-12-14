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
every 2 s). `engine doctor` shows how many engine processes are connected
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
