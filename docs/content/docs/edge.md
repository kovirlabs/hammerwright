+++
title = "Edge"
description = "hammerwright-edge: ordered checks and in-memory rate limits in front of the engine nodes, with a round-robin proxy and health checks."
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
  again. The default path is the readiness endpoint, `/_engine/ready`,
  which comes with scale-out. Liveness (`/_engine/alive`) is the wrong
  probe for routing, because a node can be alive and still unable to
  serve.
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

## Checking it

`scripts/check-edge.sh` builds the edge and starts it in front of a
stand-in node. It then sends a small flood from one client and checks
that:

- at most the burst plus the refill gets through, and the rest gets 429;
- the node sees exactly the requests that passed;
- a quiet client is served all the while;
- a denied network and a `..` path never reach the node;
- the per-key limit holds for a client that changes address;
- when the node goes away, the edge answers at once and stays up.

ci runs it as the `edge` job, after `cargo test -p engine-edge`. Those
tests include two fake nodes, one of which dies mid-test.
