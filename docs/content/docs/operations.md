+++
title = "Agency operations"
description = "Running many client sites: encrypted credentials, feature flags, the health check and structured logs with an error-reporting hook."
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
that encrypts two-factor secrets.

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
