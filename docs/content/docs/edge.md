+++
title = "Edge"
description = "hammerwright-edge: ordered checks and in-memory rate limits, shared between front doors, in front of the engine nodes, with a round-robin proxy and health checks."
weight = 54
+++

`hammerwright-edge` is a separate program that sits in front of one or more
engine nodes. Every request passes a list of checks, cheapest first. If it
passes them all, the edge sends it to a healthy node, taking the nodes in
turn.

The edge keeps its own counters in memory. It has no database client, so
its rate limits keep working while the engine or PostgreSQL is down.

**For now it speaks plain HTTP.** Caddy still terminates TLS in front of it
and passes requests on to the edge. TLS, certificates, static serving and
the control-room levers move into the edge later in v0.1.x, when it
replaces Caddy as the front door.

```text
client -> Caddy (TLS) -> hammerwright-edge -> engine nodes
                         limits
                         sanity
                         ip
                         rate_ip
                         rate_key
                         proxy (round robin, health checks)
```

## Running it

```sh
cargo build --release -p engine-edge
target/release/hammerwright-edge --config edge.toml --check-config
target/release/hammerwright-edge --config edge.toml
```

`--check-config` reads and checks the file, then exits. It exits with 0 if
the file is valid, and otherwise prints the first problem and exits with
1. The edge itself runs the same check before it starts. SIGTERM or
Ctrl-C stops it.

The edge is not in the release archives yet: build it from the source.
`deploy/edge.toml` is a commented example.

## The rules

Rules are `[[rule]]` tables. They run in the order below, and the file must
list them in that order. An out-of-order file is refused, so the order you
read in the file is the order that runs. You can leave out any rule.

| `kind` | Checks | Refuses with |
| --- | --- | --- |
| `limits` | open connections (`max_connections`; one more is closed before it is read), request-head size and header count (`max_header_bytes`, at least 8192; `max_headers`), URI length (`max_uri_bytes`), body size (`max_body_bytes`, from `Content-Length`, or counted while the body streams) | 413, 414, 431 |
| `sanity` | the method is listed (`methods`); the target is a path (origin form) with no `.` or `..` segments, no NUL or backslash (raw or percent-encoded), and valid percent-encoding | 400, 405 |
| `ip` | `deny` networks; when `allow` is not empty, only those networks pass | 403 |
| `rate_ip` | a token bucket for each client network (`per_second`, `burst`). IPv6 clients are counted by their /64 (`[forwarded] ipv6_prefix`). | 429 with `Retry-After` |
| `rate_key` | a token bucket for each value of a request header (`header`, such as `authorization` or `x-api-key`). Requests without the header skip this rule. The edge keeps a hash of the value, never the value. | 429 with `Retry-After` |

As soon as one rule refuses a request, the request stops there. A request
refused by an early rule never reaches a later one, so it spends no
rate-limit token.

### Every rule declares `fail`

Each rule must say what it does when it **cannot decide**:

- `fail = "open"` lets the request on;
- `fail = "closed"` refuses it (400; 403 for `ip`; 503 with `Retry-After`
  for the rate limits).

The edge will not start if a rule has no `fail`. A rule cannot decide, for
example, when:

- the counter store is full of live buckets, because a flood of new
  addresses filled it (`[listen] counters` sets its size);
- the client's address cannot be read;
- a path decodes to bytes that are not UTF-8;
- the `Content-Length` header cannot be read.

The example config uses `closed` for the cheap checks and `open` for the
rate limits. That way a full counter store does not take the site offline,
and the engine's own limits still apply behind the edge.

## Who the client is

```toml
[forwarded]
trusted_proxies = ["127.0.0.0/8", "::1"]   # Caddy on this host
hops = 1
ipv6_prefix = 64
```

The edge uses the same rule as the engine's `Trust::client` (see
[Control room](/docs/control-room/)). By default the client is the address
of the connection's other end. When that address is a trusted proxy, the
client is instead the entry `hops` places from the right of
`X-Forwarded-For` (every line, in order). Only those rightmost `hops`
entries are read: whatever the client wrote to their left is ignored, even
bytes that are not text. If they are missing, too few or not addresses,
the client is **unknown**, never the proxy: the `ip` rules and the
per-network rate limits then apply their `fail` mode.

To the node, the edge sends **exactly one** `X-Forwarded-For` entry: the
client it named (none when the client is unknown, so the node sees it as
unknown too). Anything the client wrote there is dropped, along with
any `Forwarded` header. On each engine node, trust the edge with a single
hop:

```toml
[control]
trusted_proxies = ["127.0.0.1"]   # the edge's address
proxy_hops = 1
```

The edge also sets `X-Forwarded-Proto: http`. If the request came from a
trusted proxy that already set `X-Forwarded-Proto`, the edge passes that
value on instead; this is how Caddy's `https` reaches the node.
Hop-by-hop headers are removed in both directions.

## The engine nodes

```toml
[upstream]
nodes = ["127.0.0.1:3000", "127.0.0.1:3001"]
health_path = "/_engine/ready"
alive_path = "/_engine/alive"
health_interval_ms = 2000
health_timeout_ms = 1000
eject_after = 3
eject_ms = 10000
connect_timeout_ms = 1000
response_timeout_ms = 30000
```

- **Round robin:** each request goes to the next node that is usable.
- **Health checks:** every `health_interval_ms`, the edge requests
  `health_path` on each node. A node gets no traffic until it answers 2xx
  again. The default path is the readiness endpoint, `/_engine/ready`.
  Liveness (`/_engine/alive`) is the wrong probe for routing, because a
  node can be alive and still unable to serve (draining, say).
- **Liveness, to name the state:** only when a node fails its health
  check does the edge also ask `alive_path` (default `/_engine/alive`),
  so a ready node costs one request per interval. The answer never
  routes; it tells `alive, not ready` from `down` in the log and in
  `/_edge/status`. Liveness is `/alive`, not `/live`, because
  `/_engine/live` serves the pages' live regions (D049).
- **Passive ejection:** after `eject_after` failed requests in a row, a
  node gets no traffic for `eject_ms`. A failed request is one where the
  node refused the connection, answered 502 to 504, or timed out on a
  request without a body. What a client causes (an oversized body, a slow
  upload) never counts against a node.
- **One retry:** if a GET, HEAD or OPTIONS without a body cannot reach a
  node, the edge tries it once on another node. Requests with a body are
  never retried.
- If no node is usable, the edge answers 503. If a node fails, 502. If the
  node's response head does not arrive within `response_timeout_ms`, 504.
  After the head arrives, a response streams for as long as it runs, so
  live regions (server-sent events) pass through.

WebSocket upgrades are not proxied yet.

## Several front doors

A cell can run several edges side by side (behind DNS round robin or a
load balancer). Alone, each door counts only what it sees, so a client
that spreads its requests over three doors gets three times the limit. A
`[cluster]` table makes the doors share their counts:

```toml
[cluster]
bind = "10.0.0.11:9190"                   # this door, as the others list it
peers = ["10.0.0.12:9190", "10.0.0.13:9190"]
key_file = "/etc/hammerwright/edge-cluster.key"
interval_ms = 100      # how often a door sends what it let through
peer_timeout_ms = 1000 # a peer not heard from for this long is lost
max_age_ms = 5000      # older messages are stale and dropped
```

Each door still counts in memory. Every `interval_ms` it sends each peer,
over UDP, the tokens it took since the last message. A peer spends the same
tokens from its own buckets. So the count a door checks is its own plus
the latest its peers reported, and the doors together hold close to one
limit. Over-limit requests that slipped through before the counts arrived
are paid back: a bucket may go below zero, and the door then lets nothing
through until it has refilled.

**Worst case.** A peer's counts arrive up to one interval late. With `p`
peers, a client sending steadily gets at most about
`limit × (1 + p × interval / window)` through in a window, where `window`
is the time a bucket takes to refill (`burst / per_second`). With the
example's `rate_ip` rule (burst 100, 20 a second: a 5 s window), three
doors and a 100 ms interval, that is 4% over. A client that sends its
whole burst at every door within the same interval can, once, get up to a
burst per door through; the doors then pay it back.

On a busy host a door's send can run late, so counts can arrive later than
one interval. While a peer still counts as up, though, its counts are at
most `peer_timeout_ms + interval_ms` late (every door sends at least once
per interval). So over any stretch of `elapsed` seconds the doors together
let through at most `burst + per_second × elapsed`, plus whatever one peer
let through in the last `peer_timeout_ms + interval_ms`. The edge check
(`scripts/check-edge.sh`) holds two doors to that bound with a client that
sends one request every `interval_ms`.

**The key.** All doors read the same key file: at least 32 bytes, mode
0600 (the edge refuses to start, and `--check-config` fails, if the group
or others can read it).

```sh
openssl rand -hex 32 > /etc/hammerwright/edge-cluster.key
chmod 600 /etc/hammerwright/edge-cluster.key
```

Every message carries an HMAC-SHA256 tag made with it. A door drops a
message whose tag is wrong, that names a door it does not list, that was
sent more than `max_age_ms` ago, or that it has seen before (each door
numbers its messages, and a restarted door starts a new series). The doors'
clocks must agree within `max_age_ms`; NTP is enough. The key also seeds
the hash of `rate_key` header values, so every door files one API key in
the same bucket.

**Same rules everywhere.** Counts are filed by the rule's place in the
list. A door whose rate rules differ (place, kind, rate, burst, header)
drops the other's messages, and its status shows them as `rules_differ`.
Change the rules on every door together.

**When a peer is lost**, each rate rule's `fail` setting decides:

| `fail` | while a peer is lost |
|---|---|
| `closed` | the rule allows its limit divided by the number of doors (peers + 1), so the doors together stay within the limit |
| `open` | the rule keeps its whole limit and counts without the lost peer, so a client can get the limit through each door it reaches |

A door starts with its peers lost, until it first hears from them.

**No consensus.** There is no leader and no agreement round. A lost
message is a count a peer misses; nothing is resent. Doors share counts
only within one cell; cells don't share.

### Status

`[listen] status` serves `/_edge/status` on its own listener, which must be
a loopback address:

```toml
[listen]
status = "127.0.0.1:9180"
```

It answers JSON: each engine node's state (`ready`, `alive, not ready` or
`down`, and whether it is ejected), the number of doors, the lost peers, each rate rule's mode
now (`local` without a cluster, `shared`, `open` or `divided` while a peer
is lost) with the rate and burst it applies, each peer (up, how long since
it was heard, messages and tokens received), and the messages dropped by
reason (`bad_tag`, `stale`, `replayed`, `unknown_peer`, `rules_differ`,
`malformed`).

```sh
curl -s http://127.0.0.1:9180/_edge/status
```

The edge never writes to the database and serves no admin pages; the
status listener is read-only.

## Checking it

`scripts/check-edge.sh` builds the edge and starts it in front of a
stand-in node. It then sends a small flood from one client and checks
that:

- at most the burst plus the refill gets through, and the rest gets 429;
- the node sees exactly the requests that passed;
- a quiet client is served all the while;
- a denied network and a `..` path never reach the node;
- the per-key limit holds for a client that changes address;
- when the node goes away, the edge answers at once and stays up;
- two doors sharing counts let a client alternating between them through
  about one limit, not two;
- with one door killed, the other's `/_edge/status` shows the peer lost,
  the open rule at its full limit and the closed rule divided;
- a key file that others can read is refused.

Then it starts two real engine nodes (`engine serve`, on a database of
its own on the test PostgreSQL) behind a second edge and checks that:

- a node draining after SIGTERM shows as `alive, not ready` and the site
  keeps answering through the other;
- with the other node killed, the edge answers 503 even though the
  draining node still answers when asked directly: readiness routes,
  liveness never does;
- once the drained node exits, it shows as `down`.

ci runs it as the `edge` job, after `cargo test -p engine-edge`. Those
tests include two fake nodes, one of which dies mid-test, and three doors
in one process on loopback: a client spread over all three, a door killed
mid-run, and tampered, replayed, stale and foreign messages dropped.
