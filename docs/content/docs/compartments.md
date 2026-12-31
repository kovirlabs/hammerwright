+++
title = "Compartments"
description = "How a broken feature fails on its own: isolation, shares of the database pool and the job workers, deadlines, circuit breakers, starting without a feature, priorities under overload, and how to see each one's state."
weight = 28
+++

A **compartment** is a feature that can fail on its own. While it is
broken, the rest of the site keeps serving and that feature answers
"temporarily unavailable". Serving published pages is not a compartment:
it is the heart of the engine and depends on nothing below. Those
requests never pass through any of this, so nothing here slows them down.

The word comes from ships and spacecraft, where a leak in one compartment
is sealed off from the others. The rules follow the Apollo guidance
computer, which kept flying the landing by dropping its lowest-priority
work when it was overloaded.

## The compartments

Each one, with what it covers and its priority (1 is the highest):

- **health**: the health endpoint, `/_engine/health`. Priority 2.
- **sign-in**: visitors' accounts under `/account/` (sign-in,
  registration, password reset, single sign-on). Priority 3.
- **pages**: pages rendered for each request (`request` routes,
  signed-in visitors, URLs with a query string). Priority 4.
- **publish**: the publisher, and pages rendered when their file is
  missing. Priority 4.
- **forms**: form posts to `/_engine/forms/`. Priority 4.
- **payments**: the cart, checkout, the payment provider's webhooks and
  the jobs that apply them. Priority 4.
- **search**: `search()` in templates. Priority 4.
- **realtime**: live regions' event streams at `/_engine/live`.
  Priority 4.
- **api**: the JSON API under `/api/`. Priority 4.
- **app**: the site crate's own handlers (`App::route`). Priority 4.
- **editing**: the admin under `/admin/`. Priority 5.
- **jobs**: background jobs (the site's own, cleanup, CDN purges).
  Priority 6.
- **mail**: sending email (`mail.send` jobs). Priority 6.
- **webhooks**: outbound webhooks (`engine.webhook` jobs) and the audit
  log's push to a collector (`engine.audit-export`). Priority 6.
- **sharing**: the files a publish writes beside its pages: feeds, the
  sitemap, social cards and the redirect file ([SEO and
  sharing](/docs/seo/)). Not a request: while it is degraded, a publish
  still writes every page and these files keep their last good copies.
  Priority 6.

Priority 1 is published files and [the control room](/docs/control-room/)
(the operators' panel). Nothing else may use it. Only the
compartments of features compiled into the binary exist.

## What a compartment gets

### Isolation

A panic, an error or a deadline in one compartment's handler, hook, job
or template ends that request or job only. The process and every other
request carry on. The request gets the "temporarily unavailable" answer.

A page whose template fails while publishing, or during `engine build`,
keeps its last good copy and is reported. The other pages are still
written. `engine build` still exits with an error, so a deploy or CI run
notices.

### Shares

Each compartment has its own share of what the machine has, so a slow or
stuck feature cannot use up what the others need:

- **Database connections:** three quarters of the pool for `pages` and
  `app`, an eighth for `health`, a quarter for each of the others, at least one
  each. Work that cannot get a connection of its share within 2 seconds
  fails, and that counts as a failure of its compartment.
- **Requests in flight:** the same fraction of the requests the machine
  takes at once: one per 256 KiB of memory, 256 to 65,536. A waiting
  request is a small task, not a thread, so this is far more than the
  threads; it bounds what a stuck feature can pile up, and with each
  route's body limit, the memory it holds.
- **Job workers:** the same fraction of `[jobs] workers`, for `jobs`,
  `mail` and `webhooks`. A compartment's jobs wait in the queue while it
  is full, degraded or off.
- **A deadline** for each request: 5 seconds for health, 10 for search
  and live streams, 15 for sign-in, 120 for editing, 30 for the others.
  Jobs keep `[jobs] timeout_seconds`.

The shares come from the same machine-sized limits as the rest of the
engine (`engine doctor` prints them). A small container and a large
server run the same formulas: there is no small or large mode.

### A circuit breaker

When a compartment fails repeatedly it is marked **degraded**:

- at least 5 failures in the last 20 seconds, which are also at least
  half of its calls;
- a failure is a panic, a deadline, a `500`, or a share that stayed in
  use;
- a `503` the database's outage handling gave does not count; a `4xx`
  (a wrong request) counts as the feature working.

While it is degraded, its routes answer at once with `503 Service
Unavailable`, a `Retry-After` header, and a small "temporarily
unavailable" page ([see it](/examples/temporarily-unavailable.html)), or
JSON for the API. A page that has a published copy
is served from that copy instead. After 5 seconds one request (or job) is
let through as a trial. If it succeeds, the compartment is up again. If
it fails, the wait doubles, up to a minute.

### Starting without a feature

A feature that cannot start is left **off** and reported, and the engine
and every other feature start anyway. Examples:

- the shop without its payment provider's key;
- the JSON API with settings it cannot use;
- a feature whose own migrations are not applied yet (forms, payments,
  search, the API, webhooks): run `engine migrate` and it starts on its
  own.

An off compartment is tried again after 5 seconds, then with a doubling
wait up to a minute. The engine's core tables (content, accounts,
publishing, jobs, media, the audit log) and the site's own are still
needed: without them the engine does not start, as before.

## Overload: priorities and shedding

When the engine falls behind, it refuses the lowest priorities first.
This is called shedding. The levels are:

1. background jobs wait;
2. editing is refused too;
3. pages rendered per request are refused too (pages with a published
   copy are served from it);
4. sign-in is refused too.

Published files and the health endpoint are never refused.

Two signals decide the level, checked every half second:

- **A standing queue:** the shortest wait for a database connection or a
  render slot over that half second is 250 ms or more. Even the luckiest
  request waited, so the queue is not draining. Each half second it lasts
  raises the level by one.
- **A starved runtime:** the engine's own timer ran 250 ms late three
  times running (the machine is busy). This sheds background jobs only.

The level goes down by one after 2 seconds without either signal. A busy
but keeping-up server, such as the speed guard's 32 connections, sheds
nothing.

## Seeing the state

For the operators, the health endpoint lists each compartment as `up`,
`degraded` or `off`:

```sh
curl -s http://127.0.0.1:4400/_engine/health
curl -s 'http://127.0.0.1:4400/_engine/health?format=text'
```

Its `status` still follows the database alone: a site with one feature
off is a working site, so a load balancer should keep sending it
traffic. `features` is `degraded` when any compartment is not up.

Only a caller on the same machine that did not come through a proxy, or
one with the `ENGINE_HEALTH_TOKEN` bearer token, gets the compartments:
their states, reasons, shares, work in flight and the shedding readings
(and `features`). Anyone else, a load balancer included, gets the status
alone (`{"status":"ok"}`), in JSON and in `?format=text`: which features
a site has and which are struggling would tell an attacker where to
push.

Every state change is written to the audit log, with `engine` as the
source and `compartment` as the type:

```sh
engine audit list --type compartment
```

`engine doctor` prints each compartment's priority, shares and deadline
on this machine, and the states the running server last recorded (in
`.engine/compartments.json`).

## The fault-injection suite

`scripts/check-compartments.sh` breaks each compartment in turn with each
of five faults:

- a panic;
- a database error;
- a timeout;
- a misconfiguration;
- a used-up share of the pool.

For each one it checks that published pages, the health endpoint and
every other feature keep working, that the broken one answers
"temporarily unavailable", and that it recovers on its own once the
fault is removed. The hooks that inject the faults are compiled in only
with the `fault-injection` Cargo feature in a debug build, so a release
binary never has them.
