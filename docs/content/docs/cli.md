+++
title = "Command line"
description = "engine new, build, dev, serve, check, and the database commands: migrate, audit, types, content, rebuild, user, jobs, media, search and api."
weight = 10
+++

Every command that works on a site takes `--site <folder>` (default: the
current folder). `engine --help` and `engine <command> --help` list all flags.

## engine new

```sh
engine new my-site --preset static [--theme docs|business|dashboard]
```

Creates `my-site/` from an example and names the site after the folder.
Refuses to write into a folder that is not empty. `--preset static` copies the
static blog; `--preset cms` copies the CMS example (needs an engine built with
the `cms` or `app` preset); `--preset app` copies the small app (accounts,
forms, emailed receipts; needs an `app` build).

`--theme` lays a [starter theme](/docs/themes/) over the preset's example:
`docs`, `business` (with any preset) or `dashboard` (cms or app). `engine new
--theme list` lists them.

```sh
engine new handbook --preset static --theme docs
engine new console --preset cms --theme dashboard
```

`engine --version` shows the preset a binary was built with. A `static`
binary has no `migrate`, `types`, `content`, `rebuild`, `user` or `jobs`
commands; it says so and how to get a fuller build (`cargo build --release
--features app`, or `cms`).

## engine build

```sh
engine build [--output <folder>] [--drafts] [-v] [--jobs <n>] [--timings]
```

Renders every `build` and `publish` route into the output folder
(`[site] output`, default `public/`). For a site with database content it also
writes the publish [tag index](/docs/publishing/). The build renders into a staging folder and swaps it in at the end,
so a failed build leaves the previous output as it was. It only replaces an
output folder that an earlier build created (it holds `.engine-manifest.json`)
or that is empty.

`-v` lists every route with its mode, template and cache tags. With the
`search` feature it also rebuilds the full-text index; with `[search]
pagefind = true` it runs [Pagefind](/docs/search/#on-a-static-site-pagefind)
over the result. With `[publish] target = "s3"` (the `s3` feature) it then
uploads what differs to the bucket, deletes what is gone and invalidates
the changed paths at the CDN ([publishing to a bucket](/docs/buckets/)).

Pages render on several threads: `--jobs` (or `ENGINE_BUILD_JOBS`) sets how
many, by default one per CPU the process may use. The output is the same as
with one thread. A site with database content is read once into memory for
the build (one query per content type) instead of several queries per page.
On a host that boots with `isolcpus` the kernel keeps every thread on the CPU
the process started on; there `ENGINE_BUILD_PIN_CPUS=1` pins each render
thread to its own CPU of the allowed set (Linux).

`--timings` prints, after the build, how long each phase took (connecting,
the search index, loading templates, reading the content, the route table,
rendering and writing, the swap, the tag index...) with its share of the
total, on standard error. It is how a slow build is told apart from a slow
disk or database; the benchmark records it for every build.

On PostgreSQL a build waits for no disk sync: the search index is an
unlogged table (derived data, refilled when empty) and the tag index commits
without waiting for the write-ahead log, like the pages it describes, which
are written without `fsync`. After a crash of the machine, run `engine
rebuild`.

## engine dev

```sh
engine dev [--port 4400] [--host 127.0.0.1] [--drafts] [--no-check] [--n-plus-one 5]
```

Builds, serves the output with the built-in server, watches the site folder
and rebuilds on every save. Open pages reload themselves: the dev server adds
a small script to HTML responses (never to the files on disk). If the build
fails, the error is printed and the last good output stays up.

A site with a database is served by the same server as `engine serve`
(request pages, accounts, forms, the admin, job workers, live regions and an
app crate's handlers), with the developer tools: error pages with the
template line and the request's queries, a query log with N+1 warnings, and
mail captured instead of sent. See [the dev server](/docs/dev-server/).

After each build `engine dev` runs TagCheck, when it can find it, and prints a
summary of problems.

## engine serve

```sh
engine serve [--dir <folder>] [--port 4400] [--host 127.0.0.1] [--no-workers]
```

Serves a built site with the built-in static file server: folders serve their
`index.html`, missing pages get `404.html` with status 404. For a site with
database content (cms builds), it also runs the publish listener, which
rewrites pages when content changes, and renders a missing `publish` page on
request ([publishing](/docs/publishing/); with a bucket target it publishes
to the bucket and renders nothing on request); with accounts it answers
`/account/` (sign-in, sign-out, password reset), `/admin/` and `request`
pages ([the admin](/docs/admin/)); with `forms` it takes form posts
([forms](/docs/forms/)); with `jobs` it runs job workers (`--no-workers`
leaves them to `engine jobs work`, see [jobs and mail](/docs/jobs-and-mail/));
and it reloads templates and Markdown when they change. It listens on
localhost only unless you pass `--host`. For production, put Caddy or nginx in
front, or let them serve the folder directly; see
[deployment](/docs/deployment/).

## engine doctor

```sh
engine doctor [--site <folder>]
```

Prints what the engine detected (the CPUs it may run on and its memory,
after any container quota or limit) and every limit sized from them:
worker and blocking threads, database connections (also the renders at
once), job workers, image variants at once, the caches in MiB and the
allocator's arenas ("none" in the static release binaries, whose allocator
has no arenas). Each line gives the value, the formula, and, when the
site's configuration set it, which key did. See [limits](/docs/site-config/#limits).
It also compares the limits of the sites' slice, and the memory ceiling of
each running site unit, with the planned ones, and warns about any site unit
outside the slice or without a ceiling.
With a [`[residency]`](/docs/site-config/#residency) section it ends with the
places your data goes to and their stated regions, and exits with status 1 if
one is not allowed or not stated.
Under the database it says whether [account fields](/docs/databases/#sealed-account-fields)
are sealed or plain, and whether the key that seals them can be had.

## engine host slice

```sh
engine host slice [--write [FOLDER]]
```

For the host's admin: prints the systemd drop-ins that limit the sites. The
slice's has the most memory, CPU and tasks all sites of this machine may use
together, which is the machine minus the host's reserve, and no swap. Each
site unit's has the most memory one site may use. `--write` puts them in
`/etc/systemd/system` (or FOLDER) instead. See
[the sites' slice](/docs/deployment/#the-sites-slice-and-the-host-s-reserve) and
[one site's memory ceiling](/docs/deployment/#one-site-s-memory-ceiling).
The slice and `hammerwright.slice` also get `MemoryLow=`, the memory kept for
the sites that the supervisor divides among them.

## engine host supervise

```sh
engine host supervise
```

Run by `hammerwright-supervisor.service`, not by hand. Every running site gets
the same nominal share (`memory.low`, `CPUWeight=`, `IOWeight=`). When a
site's pressure (PSI) is high, the neighbour using the most of that resource
is held back a step (`memory.high` or its weight); after a quiet period it is
let go again, never below the nominal share and never above its ceiling. Each
change is a journal line with its reason, set as runtime properties of
`hammerwright-site@*.service` through one polkit rule
(`deploy/polkit/50-hammerwright-supervisor.rules`). Settings: `[supervisor]`
in the host file (`deploy/systemd/host.toml.example`). The control room's
site panel shows each site's share and why.

Environment variables, for tests and hosts without systemd (an empty value
counts as unset):

| Variable | Read by | Default |
|---|---|---|
| `ENGINE_SUPERVISOR_STATE` | the supervisor (writes) and the control room (reads): the state file with each site's share and reason | `/run/hammerwright-supervisor/state.json` |
| `ENGINE_SUPERVISOR_SLICE` | the supervisor: the cgroup folder of the sites' slice it watches | the sites' slice under `/sys/fs/cgroup` |
| `ENGINE_SUPERVISOR_SHARES` | the supervisor: the folder where it publishes each site's share file | `/run/hammerwright-supervisor/sites` |
| `ENGINE_HOST_SHARE` | the site's engine: its own share file, read-only | `/run/hammerwright-share/share.json` |

## engine host supervisor-user

```sh
engine host supervisor-user
```

For the host's admin, as root, once before installing
`hammerwright-supervisor.service`: makes the system user
`hammerwright-supervisor` that the unit runs as and the polkit rule names,
with its own group, no home, no login shell and no other group. Safe to run
again: an existing user is left as it is, with a warning if it has a login
shell, a user uid or another group. See
[the supervisor](/docs/deployment/#the-supervisor-shares-that-stretch).

## engine check

```sh
engine check [--dir <folder>] [--strict] [--browser]
```

Runs [TagCheck](https://github.com/kovirlabs/tagcheck) over the built site: it
finds missing alt text and labels, fake buttons, skipped headings, broken id
references and invented classes. `--browser` adds contrast and overflow checks
in Chromium (needs Playwright installed next to TagCheck). The exit code is
TagCheck's: 0 when clean, 1 when there are problems.

TagCheck is a Node.js program (Node 20 or later), so it is not built into the
engine. `engine check` looks for, in order:

1. the command in the `HAMMERWRIGHT_TAGCHECK` environment variable;
2. `tagcheck` on your `PATH` (`npm install -g @kovirlabs/tagcheck@0.1.3`);
3. `npx`, which runs the pinned `@kovirlabs/tagcheck@0.1.3`.

Without any of them it says how to install it. Note that the unscoped npm
package `tagcheck` is a different project.

In the Hammerwright repository, `scripts/check-a11y.sh` runs TagCheck and
axe-core over the example sites, these docs and the admin.

## engine components

```sh
engine components [--site <folder>] [--json]
```

Lists the [component library](/docs/components/) of this build: each
component's version, the features it needs and whether it has a script or
stylesheet; in a site folder also the site's overrides and own components,
and its design tokens. `--json` prints everything, with every component's
arguments, editor hints and example, for tools and the visual editor.

## engine generate

```sh
engine generate type|route|form|mailer|handler|job|app <name> [fields...] [--force] [--dry-run]
```

Scaffolds a content type (with its templates, routes and migration), a
page, a form, a mail, or, in an [app crate](/docs/app-crates/), an HTTP
handler or a job with tests; `generate app` makes the site its own Rust
crate. Existing files are refused unless `--force`; `--dry-run` lists
what would be written. See [generators and routes](/docs/generators/).

## engine routes

```sh
engine routes [--site <folder>] [--json]
```

Lists every route: the site's pages with method, render mode, template,
source and the cache tags of the last build, the app crate's handlers (run
it with the site's own binary), form endpoints and the engine's own
endpoints. See [generators and routes](/docs/generators/#engine-routes).

## Database commands (cms and app presets)

These exist in engines built with the `cms` or `app` preset (each with the
feature it needs). See [content types](/docs/content-types/),
[publishing](/docs/publishing/) and [jobs and mail](/docs/jobs-and-mail/).

| Command | Does |
| --- | --- |
| `engine types sync [--check] [--allow-drop] [--snapshot-only]` | write a migration (one per backend) for changes to `types/*.toml` |
| `engine types list` | show types, fields, blocks and vocabularies |
| `engine migrate [--status]` | apply pending engine and site migrations, schema and data |
| `engine migrate rollback [--to <name>]` | undo the last migration, or those after `<name>` ([rollback](/docs/model-lifecycle/#rollback)) |
| `engine migrate lint <files>...` | check migration files against the expand/contract rule of rolling deploys; fails on drops, renames, type changes and new required columns not marked `-- migrate:contract` ([rolling deploys](/docs/scale-out/#rolling-deploys)), and on a statement that names a table of the [other database](/docs/databases/#a-users-database-of-its-own); needs no database |
| `engine migrate roles --name <site>` | print the SQL that makes `<site>` and `<site>_users`, each with an owner login for migrations and a rows-only request login ([two logins](/docs/databases/#two-logins-owner-and-request-role)) |
| `engine audit list [--type t] [--id n] [--actor a] [--action a]` | the [audit log](/docs/model-lifecycle/#the-audit-log), newest first |
| `engine audit export [--format json\|cef] [--output file] [--after id \| --cursor-file file] [--wait 10]` | the log for a [log collector](/docs/model-lifecycle/#exporting-to-a-siem), oldest first, as JSON Lines or CEF, with the filters of `list` and `--actor-kind`, `--request-id`, `--batch`, `--since`, `--until` |
| `engine audit prune` | remove entries older than `[audit] retention_days`; with `[audit.export]`, those not yet sent are held for `hold_days` more |
| `engine credentials edit\|show [name]\|set name\|remove name` | the site's [encrypted credentials](/docs/operations/#credentials) |
| `engine keys status` | what wraps the accounts' data keys, whether it answers, and how much of each [sealed field](/docs/databases/#sealed-account-fields) is sealed; fails when a key is missing |
| `engine keys seal` | seal the account fields stored before the site had a key (each start does it too) |
| `engine keys move-accounts` | [move an existing site](/docs/databases/#moving-an-existing-site): seal every account's address and name, compare them, refuse plain ones, clear them; `--prepare` stops before anything is taken away, `--back` stores them plain again; can be stopped and run again |
| `engine keys reindex` | find accounts by a new index key and delete the old one; can be stopped and run again while nodes run |
| `engine keys rotate` | finish a [key change](/docs/databases/#changing-the-key): wrap every data key with the current key, and encrypt two-factor secrets and credentials again; can be stopped and run again while nodes run |
| `engine mail dkim-key [file] [--selector s] [--replace]` | import the key that [signs outgoing mail](/docs/jobs-and-mail/#signing-mail-dkim) and print its DNS record |
| `engine retention status [--json]` | each form's and content type's [retention rule](/docs/retention/), what is due, and the legal holds that stand |
| `engine retention run [--dry-run]` | archive and delete the content, and delete the submissions, whose time is up, as the hourly job does |
| `engine retention content <type> --archive-after <days> [--delete-after <days>]` / `--off` | set or remove a [type's rule](/docs/retention/#how-long-content-is-kept); says first how many items would go, until you accept them with `--accept-archive <n> --accept-delete <n>` |
| `engine retention confirm <form> [--delete <number>]` | put a form file's `retention_days` into force; without `--delete`, say how many submissions would go |
| `engine flags list\|on name\|off name\|delete name` | [feature flags](/docs/operations/#feature-flags), each change audited |
| `engine content seed` | create items from `seed/*.toml` (skips existing) |
| `engine content publish <type> [<id or slug>]` / `unpublish` | publish an item with the draft staged over it, or make it a draft again (a staged draft becomes the item's) |
| `engine console [--read-only] [-c input]...` | SQL and content shell on the site's database ([console](/docs/console/)) |
| `engine db seed` | run `seed/*.toml`, `seed/*.sql` and the app crate's seed functions (safe to run again) |
| `engine db split [--dry-run] [--replace]` | move the accounts of a site with one database to a users database ([guide](/docs/users-database/)); safe to run again |
| `engine db unsplit --yes` | go back to one database; account changes made since the split are lost |
| `engine db drop-old-accounts --yes` | drop the old account tables a split left |
| `engine db fixtures load [name] [--force]` / `list` | migrate and load `fixtures/<name>/` into a fresh database |
| `engine content list <type> [--all\|--archived] [--order o] [--limit n]` | list items: published, with drafts, or only [the archive](/docs/admin/#the-archive) |
| `engine content show <type> [<id or slug>] [--draft]` | print one item as JSON (`--draft`: the draft staged over it, if any) |
| `engine content create <type> --set f=v... [--slug s] [--publish]` | create an item |
| `engine content set <type> [<id or slug>] --set f=v... [--publish/--unpublish] [--expect-version n]` | change an item; over a published one the change is staged as a draft unless `--publish` |
| `engine content archive <type> <id or slug>` / `unarchive` | put an item in [the archive](/docs/admin/#the-archive), or take it out as a draft |
| `engine content delete <type> <id or slug> [--expect-version n]` | delete an item |
| `engine content revisions <type> [<id or slug>]` | list revisions |
| `engine content restore <type> [<id or slug>] --version n` | save revision `n`'s fields as a new version (staged, over a published item) |
| `engine content terms <vocabulary>` | list terms |
| `engine rebuild [--tag <tag>]...` | re-render everything, or the pages carrying a tag; takes the publish lock, and refuses while a serving node leads |
| `engine user create --email e [--name n] [--role r]... [--password-stdin]` | create an account; the first one is an administrator |
| `engine user list` | list accounts, roles, two-factor state, last sign-in |
| `engine user setup-link --email e` | print a single-use link (one hour) that adds a passkey and signs in |
| `engine user reset-link --email e` | print a single-use link (one hour) to set the password |
| `engine user set --email e [--role r]... [--no-roles] [--active true/false]` | change roles, block or unblock |
| `engine user role-code --email e [--for e2]` | print a one-time code (10 minutes) that confirms the role change the site's single administrator `e` has waiting, after their passkey; shows the account and roles first; audited, and administrators are alerted (see [admin](/docs/admin/#privileged-role-changes)) |
| `engine user totp-off --email e` | turn off two-factor sign-in (lost authenticator) |
| `engine user passwords [on\|off] [--accept-risk]` | show or change password sign-in (off by default, never for administrators; audited) |
| `engine user breached-import <list> <out> [--min-count n]` | make the breached-password file `[auth] breached_passwords` reads |
| `engine privacy export --email e\|--account n --out <file>` | write everything held about a person to a zip ([privacy](/docs/privacy/)) |
| `engine privacy erase --email e\|--account n [--yes]` | list what an erasure would delete, unlink and keep; with `--yes`, erase |
| `engine privacy reapply [--list <file>] [--allow-plain]` | after restoring a backup: erase again who was erased since |
| `engine privacy erased` | print the list of erased people (account numbers and keyed hashes) |
| `engine jobs list [--status queued/running/done/dead] [--limit n]` | list background jobs, with counts and last errors |
| `engine jobs retry <id>` | queue a dead job again with fresh attempts |
| `engine jobs work` | run job workers only, without the web server |
| `engine control-room site organisation <site> <name>\|--none` | record which organisation a site belongs to: sites [share content](/docs/shared-content/) only within one (`site add … --organisation <name>` does it for a new site) |
| `engine control-room share` | move shared content between sites now and print what moved (the running room does it every minute) |
| `engine control-room site forget-cell <site>` | drop a site's cell and signing key after its database was replaced; subscribers must subscribe again |
| `engine env export [--config [all\|build\|operate]] [--content <type\|type:slugs\|release:id>]... [--out f]` | write an [environment bundle](/docs/environments/) of this site's configuration and/or content (never secrets, users, sessions, the audit log or submissions) |
| `engine env import <bundle> --dry-run\|--apply [--overwrite]` | check a bundle against this site and print the diff (added, changed, removed, conflicting), or apply it in one transaction; content lands as drafts ([environments](/docs/environments/)) |
| `engine backup run [--no-prune]` | back up the database (base backup), media and published output to `[backup] target`, then prune ([backups](/docs/backups/)) |
| `engine backup wal-push <path>` / `wal-fetch <name> <dest> [--allow-plain]` | PostgreSQL's `archive_command` / `restore_command`; `wal-fetch` exits with 1 when there is no such file and 200 on any other failure, which stops a recovery |
| `engine backup new-key [--out file]` | make a key for `[backup] encrypt = true`, on standard output or in a new private file; keep a copy away from the backups ([encryption](/docs/backups/#encryption)) |
| `engine backup list` / `prune [--dry-run]` | the backups kept / remove those past `keep_daily` and `keep_weekly` |
| `engine backup restore --to <time\|latest> --into <dir> [--engine path] [--allow-plain]` | a data folder set for point-in-time recovery, the media and the published output, checked against the manifest; `--allow-plain` takes an unencrypted backup although `encrypt` is on |
| `engine media add <file> [--alt text]` | add a file to the media library (checked and cleaned like an upload); prints its number |
| `engine media list [--limit n]` | list the media library |
| `engine media reindex` | read every content item again for [where files are used](/docs/media/#where-a-file-is-used); only needed after changing items directly in SQL |
| `engine search reindex` | rebuild the full-text index from the published content |
| `engine search query <words> [--type t] [--limit n]` | try a search |
| `engine api token create --email e --name n [--scope s]... [--days n]` | make an API token for an account (printed once) |
| `engine api token list` / `revoke <number>` | list tokens (never their secrets) / revoke one |

The database comes from `ENGINE_DATABASE_URL` or `[database] url`, which
may list several hosts (`postgres://u@db1,db2/site?target_session_attrs=read-write`:
the engine follows a failover). Further `[database]` keys, each with an
environment variable that wins: `replica_urls`
(`ENGINE_DATABASE_REPLICA_URLS`, comma-separated: read replicas for
signed-out pages), `replica_max_lag` (`ENGINE_DATABASE_REPLICA_MAX_LAG`,
seconds, default 5), `pooler = "transaction"` (`ENGINE_DATABASE_POOLER`,
for PgBouncer in transaction mode, which needs PgBouncer 1.21 or later
with `max_prepared_statements` above 0; `engine doctor` checks) and `direct_url`
(`ENGINE_DATABASE_DIRECT_URL`: the server itself, for `LISTEN` and the
publish lock). `users_url` (`ENGINE_DATABASE_USERS_URL`) names a separate
[users database](/docs/databases/#a-users-database-of-its-own). See [Several engine nodes](/docs/scale-out/). There are
no default accounts: create the first administrator with

```sh
engine user create --email you@example.org --name "You"
```

which prints a single-use setup link (valid one hour): open it on the
phone or computer you will sign in with and add a passkey; no password is
ever typed. The next page asks for a backup: add a second passkey or
hardware key, or save the recovery codes it shows and type one back.
Administrators cannot use the admin until one is done (`[auth]
admin_passkeys`, one passkey by default; 0 turns the rule and the step
off). Passkeys need https
or `localhost`. `--password-stdin` stores a password, which only signs in
while passwords are on and never for an administrator.
