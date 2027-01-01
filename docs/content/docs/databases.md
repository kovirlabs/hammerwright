+++
title = "Database: PostgreSQL"
description = "The one database the engine uses, how a new site gets one, how changes reach the publisher, and how the engine's queries are checked."
weight = 15
+++

The `static` preset needs no database at all: it builds pages from files.
Every database feature (content, publishing, accounts, roles, the admin,
review, forms, media, search, the JSON API, jobs, mail and payments) runs on
**PostgreSQL**, the only database the engine supports. One SQL dialect, one
code path: every query is written, tested and tuned once.

```toml
[database]
url = "postgres://engine@db.internal/site"
max_connections = 5      # optional: sized from the machine when unset
```

`ENGINE_DATABASE_URL` overrides `url` (keep passwords out of the site
folder in production).

## A database for a new site

`engine new my-site --preset cms` (or `app`) writes the site's own
`compose.yml`: PostgreSQL 17 in Docker, on a free port of `127.0.0.1` below
the kernel's ephemeral range, with a password generated for that folder.
`[database] url` in the new `site.toml` points at it, so one command starts
the database and nothing has to be exported:

```sh
engine new my-site --preset cms
cd my-site
docker compose up -d --wait      # this site's PostgreSQL
engine migrate && engine content seed && engine build
engine serve
```

For production, or to use a PostgreSQL server you already run, set
`ENGINE_DATABASE_URL` and `ENGINE_DATABASE_USERS_URL` (they override
`site.toml`) and delete `compose.yml`. On a small host one PostgreSQL server serves every site, a
database per site.

## Two logins: owner and request role

A site's database has two logins:

| Login | Used by | May |
| --- | --- | --- |
| `<site>_owner` (`ENGINE_DATABASE_OWNER_URL`, or `[database] owner_url`) | `engine migrate` and `engine migrate rollback` only | own the schema: `CREATE`, `ALTER`, `DROP` |
| `<site>_app` (`ENGINE_DATABASE_URL`) | `engine serve`, its jobs, every other command | read and write rows (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, sequences), nothing else |

So an SQL injection in a request can't drop a table, change the schema,
create a role or reach the database host's shell (`COPY ... TO PROGRAM`
needs a superuser). Neither login can connect to another site's database.

`engine migrate roles --name blog` prints the SQL a PostgreSQL superuser
runs once to make both roles and the `blog` database (and the same again
for [`blog_users`](#a-users-database-of-its-own), which stays empty until
you set its URLs):

```sh
engine migrate roles --name blog > blog-roles.sql
sudo -u postgres psql -v ON_ERROR_STOP=1 -f blog-roles.sql
sudo -u postgres psql -c '\password blog_owner' -c '\password blog_app'
```

Then put `ENGINE_DATABASE_URL=postgres://blog_app:...@host/blog` in the
site's environment, `ENGINE_DATABASE_OWNER_URL=postgres://blog_owner:...@host/blog`
where only migrations see it (on a many-site host,
`/etc/hammerwright/sites/blog.owner.env`, read by
`hammerwright-migrate@blog.service` only), and run `engine migrate`. After
the migrations it grants the request role its rows, on every table now
and (through default privileges) on every table the owner makes later.

**An existing site** with one login: that login becomes the owner. Make a
request role (the `CREATE ROLE ..._app`, `GRANT CONNECT` and `REVOKE ...
FROM PUBLIC` lines of the script), move the old URL to
`ENGINE_DATABASE_OWNER_URL`, point `ENGINE_DATABASE_URL` at the new role
and run `engine migrate` once.

**Development** keeps one login: without an owner URL, `engine migrate`
uses `ENGINE_DATABASE_URL`. `engine doctor` says which you have:

```text
  request role blog_app: rows only (no CREATE, DROP, ALTER; not a superuser)
  owner role  migrations use ENGINE_DATABASE_OWNER_URL (or [database] owner_url)
```

or lists each extra right the request login has (superuser, owns tables,
may create roles or databases, any login may connect to the database).

## A users database of its own

A site can keep accounts in a second database, `<site>_users`, with a login
pair of its own. The engine then holds two pools, and an SQL injection
through a content query reaches a login that can't open the users database.

The users database holds accounts, sessions, passkeys and recovery codes,
two-factor secrets, linked sign-in identities, sign-in and verification
rows, notices and alerts, roles and role requests, organisations with their
members and invitations, and API tokens. Everything else is in the site's
database: content, media, jobs, the audit log, orders and donations, and the
rights given on single items. Leave the settings out for one database, which
works the same way.

New sites have it: `engine new` and the Ingotyard role set it up. A site with
one database keeps it at an upgrade; to change that, see
[move accounts to a users database](/docs/users-database/). With `users_url`
set and the accounts still in the site's own database, the engine refuses to
start.

`ENGINE_DATABASE_URL` replaces both databases named in `site.toml`, so set
`ENGINE_DATABASE_USERS_URL` beside it.

| Setting | Variable | Meaning |
| --- | --- | --- |
| `users_url` | `ENGINE_DATABASE_USERS_URL` | the users database, as `<site>_users_app`; turns the second pool on |
| `users_owner_url` | `ENGINE_DATABASE_USERS_OWNER_URL` | the same as `<site>_users_owner`, for `engine migrate` only |
| `users_direct_url` | `ENGINE_DATABASE_USERS_DIRECT_URL` | the server itself, when `users_url` is a pooler |
| `users_replica_urls` | `ENGINE_DATABASE_USERS_REPLICA_URLS` | its read replicas |

- **Logins.** `engine migrate roles` prints the SQL for both databases. Each
  of the four logins can connect to its own database only.
- **Pooler.** `pooler` and `replica_max_lag` hold for both databases, with the
  same rules: with `pooler = "transaction"`, set `users_direct_url` too.
- **Connections.** `max_connections` stays the total. The users pool gets a
  quarter of it, rounded up; the site's pool gets the rest. It must be at
  least 2.
- **Server.** Both databases are on one PostgreSQL server. If the host puts an
  idle server to sleep, it sleeps and wakes for both.
- **Migrations.** A migration goes to the site's database unless its file has
  the line `-- migrate:target users`. `engine migrate` runs each set as that
  database's owner; `--status` marks the `users` ones, and `rollback` undoes
  the newest first across both. With one database, both sets run there.
- **No joins.** PostgreSQL has no query across databases. `engine migrate lint`
  fails on a migration that names a table of the other database.
- **Naming an account.** A table in the site's database keeps the account's id
  without a foreign key. Its migration says what happens to the rows when the
  account is deleted: `SELECT engine_user_ref('notes', 'author_id', 'set
  null');`, or `'delete'` to delete them. This works with one database too.
  `auth.people(ids)` looks up names and emails in one query.
- **After an account change.** The audit entry of a role or sign-in setting
  change, and the clean-up after a deleted account, are queued in the users
  database with the change and carried to the site's database right after it.
  If the engine stops in between, the next start or the hourly clean-up job
  carries them over, once.
- **Backups.** `engine backup` copies the whole PostgreSQL server, so both
  databases are in it and come back at the same moment. It refuses to run when
  the two are on different servers.
- **When only the users database is unreachable**, published pages and pages
  without account data serve as usual. Sign-in, the admin and the JSON API
  answer 503 and ask to try again. Nobody is signed out, and the site recovers
  by itself.

`engine doctor` reports each database and its login. The health detail has
`users_database` beside `database`, and `/_engine/ready` checks both.

## Sealed account fields

With a site key set, some account fields are stored encrypted, so a copy of
the database (a backup, a dump, an SQL injection) doesn't show them:

- the email address and name of each account, and the address of each open
  invitation to an organisation;
- the address and browser of each session;
- the names of an account's known devices;
- the email address a sign-in provider gave for a linked identity.

Each account has a random data key. It seals the account's fields and is
itself stored encrypted ("wrapped") by a key that is not in the database: one
derived from the site key, or one that stays in a
[key service](/docs/site-config/#auth-key-service). A value copied to another
account or column doesn't open, and deleting an account deletes its data key.

What this does not do:

- **A running server can read these fields.** It has the key, so it can show
  them. Someone who takes over the engine's process can read them too.
- **Losing the key loses the fields.** There is no other copy and no way
  around it. The same site key encrypts two-factor secrets and credentials.
  Keep it [apart from the backups](/docs/backups/#keys-to-keep-apart).
- **Copies elsewhere stay plain.** An address also ends up in the site's own
  database: the audit log (who did what), the mail log and queued mail, other
  jobs' data, and forms people fill in. Treat that database, its backups and
  the server's log as holding personal data.
- **A hash is not anonymous to someone with the key.** Whoever has the
  database and the key can check whether an address has an account.

Without a site key everything works as before and the fields are plain;
`engine doctor` says so. After you set a key, the next start seals what is
already stored, in small batches while the site runs, and `engine keys seal`
does the same by hand. `engine keys status` shows what is sealed.

If the key can't be had (a key service that doesn't answer), a passkey, a
provider and an open session still work. The fields of those sign-ins are left
empty, never stored in plain text, and pages show `account 12` in place of a
name. What needs the address fails until the key is back: sending mail to it,
two-factor and emailed codes, new accounts, and changing an address. A server
that starts without the key it needs says so and stops.

### How accounts are found

An encrypted address can't be searched, so each account also has a hash of its
address (HMAC-SHA256) under a random *index key*, stored wrapped like the data
keys. Signing in, registering and inviting look up that hash, and it is what
keeps an address to one account. Limits on failed sign-ins count by it too.

Nothing can sort or search by part of an address. **Accounts** in the admin and
`engine user list` show accounts in the order they were made, the admin 100 to a
page, and the admin's search takes a whole address.

### Moving an existing site

A site whose first account is made with a key set starts out sealed. One that
already has accounts keeps their plain addresses and names until you move it:

1. Bring every node to this release and set the site key on each. The release
   before can't read an account that was moved.
2. Optional: `engine keys move-accounts --prepare` seals every address and name
   beside the plain one and compares them. Nothing is taken away, and
   `engine migrate rollback` can still go back.
3. `engine keys move-accounts` does the same, then makes the database refuse
   plain addresses, from any release, and clears the plain ones.

The site serves meanwhile. If the command is interrupted, run it again: it goes
on with what is left. `engine keys move-accounts --back` stores everything in
plain text again, for going back to an older release.

Older backups keep the plain values, and so do the database's files until
PostgreSQL's `VACUUM` reuses the space.

`engine keys reindex` replaces the index key, for instance after a backup and
the site key leaked together. It hashes every address again while the nodes run,
then deletes the old key, and can be stopped and run again.

An app that reads `engine_users.email` or `engine_users.name` with SQL of its
own finds them empty on a moved site: use `Auth::user`, `Auth::people` and
`Auth::user_by_email`. One that reads `engine_sessions.ip`, `engine_sessions.user_agent`,
`engine_known_devices.name` or `engine_oidc_identities.email` with SQL of its
own now gets sealed text (`v2:...`). `auth.user_keys().open(...)` opens it.

### Changing the key

`engine keys rotate` wraps the data keys and the index key again. The fields themselves aren't
touched, so it is quick, and the site serves meanwhile.

1. Set the new site key as `ENGINE_SECRET_KEY` and the old one as
   `ENGINE_SECRET_KEY_PREVIOUS`, and restart. With several nodes, first
   restart each with the *new* key as the previous one, so every node can read
   both before any node writes with the new one.
2. Run `engine keys rotate` with the same settings. It also encrypts
   two-factor secrets and credentials with the new key. If it is interrupted,
   run it again: it goes on with what is left.
3. When `engine keys status` shows only the current key, remove the previous
   one and restart. Keep it for as long as you keep backups made before the
   change.

A new site key also ends what is only signed with it: devices enrolled at the
admin's [door](/docs/deployment/) enrol again.

With a key service, rotate the key there, then run `engine keys rotate`. To
move to a key service, add `[auth.key_service]`, keep the site key, restart and
rotate. To leave it, set `retiring = true`, restart, rotate, and then remove the
section.

Each rotation is in the audit log (`user_keys`) with key ids and counts, never
key material.

## SQLite was removed

Up to 0.7 a site could also use a SQLite file. That meant a second SQL text
for many statements, a second set of migrations and a second change-feed
mechanism, all to be kept in step. Since 0.8 the engine refuses a
`sqlite:` database URL with a message: create a PostgreSQL database (the
`compose.yml` above, or a server), point `ENGINE_DATABASE_URL` at it, and
run `engine migrate`. There is no automatic copy out of a SQLite file:
content is re-entered, or written into the site's seed files
(`seed/*.toml`, loaded by `engine content seed`). A site's
`migrations/sqlite/` folder is no longer read and can be deleted.

## How changes reach the publisher

Triggers write each change to `engine_changes` and send `NOTIFY`; the
publisher listens on a connection of its own and reads the change log from
its cursor, so nothing is lost while `engine serve` is down. A slow safety
poll covers a `NOTIFY` lost to a dropped connection.

## How the engine's queries are checked

Up to 0.4 every query was a `sqlx::query!` macro, checked against a live
PostgreSQL schema at compile time, with offline data in `.sqlx/` that took an
hour to regenerate. Since 0.5 each crate declares its statements in a `sql`
module (`engine_db::statements!`) and the **catalogue test** prepares every
one against a fully migrated database, so an unknown column, a missing table
or a syntax slip fails in seconds:

```sh
scripts/check-queries.sh
```

Column types are decoded with `#[derive(sqlx::FromRow)]` structs and checked
by the test suite (`scripts/test-postgres.sh`). Builds need no database and
no `DATABASE_URL`.

## PostgreSQL: restarts and outages

The engine keeps serving when PostgreSQL restarts, sleeps or goes away:

- a query whose connection broke is run again on a fresh connection when
  that cannot apply it twice (reads; writes the server refused before they
  ran); connections left over from before are checked once, then used as
  usual, so there is no extra round trip per query;
- while the database is unreachable, published pages are served as always;
  a page rendered per request is served from its published copy when there
  is one, and otherwise answers `503` with `Retry-After` at once (no
  waiting for the pool); form posts go to the [spool](/docs/forms/);
- the engine probes in the background and carries on by itself when the
  database is back.

`GET /_engine/health` answers `200` (database up) or `503` with
`{"status":"ok"}` or `{"status":"degraded"}`; nothing else, to anyone. A
caller on the same machine that did not come through a proxy, or one that
sends `Authorization: Bearer $ENGINE_HEALTH_TOKEN` (set it in the engine's
environment, 16 characters or more), also gets
`"database":{"up","primary_reachable","primary_losses","down_for_s","outages","probes","last_error"}` and
`"form_spool":{"posts","bytes","limit_bytes","quarantined"}`. It reports the
last known state without a query; `/_engine/health?check` connects first,
at most once every 10 seconds whoever asks. `engine doctor` also connects and says whether the
database answers. The engine still needs the database to start.

## PostgreSQL: connecting and tuning

**Same host: use the Unix socket.** When the engine and PostgreSQL run on
the same machine (Ingotyard's default: one VM), connect over the socket
instead of TCP. Each query then skips the TCP stack, and a build or a
publish batch makes thousands of them:

```sh
export ENGINE_DATABASE_URL="postgres://engine@localhost/site?host=/run/postgresql"
```

The `host` parameter names the socket's folder (`/var/run/postgresql` on
Debian). In containers, share that folder between the database and the
engine as a volume. Password or peer authentication both work (`pg_hba.conf`
`local` lines).

**Pool.** `[database] max_connections` (unset: sized from the machine, CPUs
+ 4 between 4 and 32, see [limits](/docs/site-config/#limits); or
`ENGINE_DATABASE_MAX_CONNECTIONS`) is the shared pool for requests, renders,
publish batches and jobs. The publisher's and the job workers' `LISTEN`
connections are separate and do not count against it. One connection is
opened at start, and each connection keeps up to 512 prepared statements,
so a statement is parsed and planned once per connection, not per query.
For `engine serve` with jobs, 5–10 is plenty; `engine build` renders on
several threads and needs no more, because whole-site renders read the
content once into memory (see the render dial page).

**PgBouncer: transaction mode needs 1.21 or later.** Those prepared
statements stay on behind a pooler. With `[database] pooler =
"transaction"`, PgBouncer must be **version 1.21 or later with
`max_prepared_statements` above 0**; an older one, or the setting at 0,
fails queries with "prepared statement does not exist". Session mode has
no such need. A minimal `pgbouncer.ini` (the full example is
`deploy/pgbouncer.ini`):

```ini
[pgbouncer]
pool_mode = transaction
max_prepared_statements = 200        ; above 0: required
ignore_startup_parameters = extra_float_digits
stats_users = engine                 ; lets engine doctor check the two above
```

This departs on purpose from the v1.1 spec, which says to turn prepared
statements off in transaction mode: with them off, the database library
splits each query in a way transaction pooling can break, and every
statement is parsed again, which costs throughput. `engine doctor` asks
PgBouncer's admin console for its version and `max_prepared_statements`
and names the requirement when either falls short (a running node warns
on start too); when it can't reach the console it says it can't tell, as
a warning. `LISTEN` and the publish lock go to `direct_url`, the server
itself. See [Several engine nodes](/docs/scale-out/).

**Indexes.** `engine types sync` creates, for every content type, a partial
index of the published rows in list order (`..._published_newest`), which
every listing, pattern route and `list_items()` uses. Sites made before 0.6
get it on their next `engine types sync` (the migration says "index
published"). The engine's own term table has a covering index for related
items and term listings.

**Durability.** Content saves, revisions, accounts and orders always wait
for the write-ahead log (`synchronous_commit` stays on). Only job
bookkeeping (claims, heartbeats, results) commits without waiting, per
transaction: a crash of the database server can at worst re-run a job,
which jobs already allow for (delivery is at least once).

### A tuning profile

PostgreSQL's defaults are sized for a tiny machine. For a host that runs
Hammerwright and PostgreSQL together, with an SSD, these settings are a sound
start (shown for 4 GB of RAM; scale the memory ones with the machine). Put
them in `postgresql.conf` or a file in `conf.d/`, or pass them with `-c` to
the container:

| Setting | 4 GB host | Rule of thumb | Why |
| --- | --- | --- | --- |
| `shared_buffers` | `1GB` | 25% of RAM | PostgreSQL's own cache |
| `effective_cache_size` | `3GB` | 75% of RAM | tells the planner the OS caches the rest |
| `work_mem` | `16MB` | RAM / (4 × max connections), at most 64MB | sorts and hashes per query step |
| `maintenance_work_mem` | `256MB` | 5–10% of RAM | index builds, vacuum |
| `random_page_cost` | `1.1` | 1.1 on SSD/NVMe | random reads cost about as much as sequential ones |
| `effective_io_concurrency` | `200` | 200 on SSD | prefetching for bitmap scans |
| `wal_compression` | `on` | | smaller WAL for the revision table's JSON |
| `checkpoint_completion_target` | `0.9` | | spreads checkpoint writes |
| `max_wal_size` | `2GB` | | fewer forced checkpoints during big imports |
| `autovacuum_vacuum_scale_factor` | `0.05` | | vacuums busy tables (sessions, jobs, change log) sooner |
| `autovacuum_analyze_scale_factor` | `0.02` | | keeps planner statistics fresh after imports |
| `autovacuum_naptime` | `30s` | | |
| `max_connections` | `50` | pool size × processes + headroom | each connection costs memory |

Leave `synchronous_commit`, `fsync` and `full_page_writes` on: the engine
already relaxes durability where it is safe (above). These values are what
Ingotyard's `postgres` role is meant to apply by RAM; the
[benchmark](/docs/benchmarks/) reports stock and tuned PostgreSQL
separately.
