+++
title = "Backups and point-in-time restore"
description = "Scheduled backups of the database, media and published output to a folder or a bucket, WAL archiving for point-in-time recovery, retention, encryption with a key of its own, and a restore checked file by file."
weight = 33
+++

`engine backup` backs up the three things a site cannot rebuild from its
folder: the **database** (a PostgreSQL base backup plus its archived WAL,
so it can be restored to any moment; the site's own database and its users
database together, always at the same moment), the **media store** and the
**published output**. It uses PostgreSQL's own tools (`pg_basebackup`,
`archive_command`, `restore_command`), with no third-party backup tool.
Backups go to a local folder or an S3 bucket (the same client as
[publishing to a bucket](/docs/buckets/)).

## Settings

```toml
[backup]
target = "/var/backups/example"   # a folder, or "s3"
every = "1d"                      # a scheduled backup (unset: only by hand)
keep_daily = 7                    # the newest backup of each of the last 7 days
keep_weekly = 4                   # and of each of the last 4 weeks
# fast_checkpoint = false         # true: start at once, with a burst of writes
# max_rate = "32M"                # pg_basebackup --max-rate
# staging = ".backup-staging"     # where a bucket or encrypted backup is put together
# encrypt = true                  # see Encryption
# key_file = "/etc/hammerwright/backup.key"
```

With `target = "s3"`, `bucket`, `prefix`, `endpoint`, `region`,
`path_style` and `credentials` work as in `[publish]`. Keys never go in
`site.toml`: the bucket's credentials come from the environment or the
machine.

The database login (`[database] direct_url`, else `url`) needs the
`REPLICATION` attribute and a `replication` line in `pg_hba.conf`, as any
`pg_basebackup` does. `pg_basebackup` must be on `PATH`, of the server's
major version or newer.

## Archiving the WAL

Point PostgreSQL's archiving at the engine (`postgresql.conf`), with the
site folder the engine reads `[backup]` from:

```text
wal_level = replica
archive_mode = on
archive_command = '/usr/local/bin/engine backup wal-push --site /srv/example %p'
```

`wal-push` stores each finished WAL segment under `wal/`. If the segment
is there already with the same bytes (PostgreSQL retries after a crash) it
succeeds; with other bytes it fails rather than overwrite.

## What a backup holds

`engine backup run` (and the scheduled job) takes a base backup with
`pg_basebackup` (plain format, its WAL streamed alongside, at a lower CPU
priority), then reads the media folder and the current generation of the
published output. Every file is stored once under `objects/` by its
SHA-256, so a table file, photo or page that did not change since the last
backup is neither stored nor uploaded again. A manifest,
`backups/<id>.json`, lists every file with its size and SHA-256; it is
written last, so a backup without a manifest never happened. A folder
target takes the base backup's files by rename, with no copy (unless the
backup is [encrypted](#encryption)).

A backup reads only the database, the media folder and the published
output: never the site folder, the capsule store or a key file. The cell's
signing key (in the capsule store) and the site key are never in a
backup; restore them from where you keep them.

A person's data stays in the backups made before it was
[erased](/docs/privacy/) until those are pruned.

### Keys to keep apart

A backup holds the accounts' [sealed fields](/docs/databases/#sealed-account-fields),
two-factor secrets and credentials in encrypted form, with the accounts' data
keys wrapped. These open them, so keep them somewhere else, with a copy of
their own:

- **the site key** (`ENGINE_SECRET_KEY`, the file or the systemd credential);
- **each earlier site key**, for as long as you keep a backup made before
  `engine keys rotate` replaced it;
- **the key service's own backup**, if `[auth.key_service]` is set, with every
  version of the transit key an old backup may need. Don't trim or delete old
  versions before those backups are gone.

A backup and its key in one place protect nothing. A backup without its key
restores the site, its content and its accounts, but the sealed fields,
two-factor secrets and credentials are lost for good.

The media and published output are as of the base backup. A media file
uploaded after it is in the next backup; the published output can always
be rebuilt from the database with `engine rebuild`.

## Encryption

Without it, whoever can read the target can read the whole database. With
`encrypt = true`, everything that goes to the target (files, WAL segments
and manifests) is encrypted first:

```sh
engine backup new-key --out /etc/hammerwright/backup.key
```

```toml
[backup]
target = "s3"
bucket = "example-backups"
encrypt = true
key_file = "/etc/hammerwright/backup.key"
```

**Keep a copy of the key away from this machine and away from the
backups.** Without it nobody can restore an encrypted backup, and beside
the backups it protects nothing. It is a key of its own, not the site key,
and use one per site.

The engine takes the key from the first of these that is set. It is never
in `site.toml`, and a `key_file` inside the target, the media folder or
the output is refused.

1. the environment variable `ENGINE_BACKUP_KEY`;
2. the file `[backup] key_file`, which only its owner may write and only
   its owner and group may read (mode `0600` or `0640`);
3. the systemd credential `engine_backup_key`
   (`LoadCredential=engine_backup_key:/etc/hammerwright/backup.key`).

`archive_command` and `restore_command` run as PostgreSQL's user, so that
user needs the key too: a file of mode `0640`, with a group both users are
in, serves the two of them. With a bucket it also needs to write to the
`staging` folder when a segment is pushed again after a crash or is larger
than 32 MiB (what it writes there is encrypted).

A missing or wrong key is an error. Nothing is then stored or read
unencrypted instead: a failed `wal-push` makes PostgreSQL keep the segment
and try again, so watch its log, or `pg_wal` grows.

### What it protects, and what still shows

Each file is encrypted with ChaCha20-Poly1305 in chunks of 64 KiB, under a
key derived for that file and bound to its name. A changed byte, a cut or
reordered file, or one file put in another's place is refused by
`restore` and `wal-fetch`. Files are named by a keyed hash instead of
their SHA-256, so an unchanged file is still stored once, and nobody
without the key can test whether a known file is in the backup.

Someone who can read the target still sees:

- how many files there are, their sizes (48 bytes plus 16 for each 64 KiB
  more than the plain ones) and when they were written;
- the time of each backup, and which files are new since the one before;
- the names of the WAL segments, and so how much the database writes;
- which files were encrypted with the same backup key.

Someone who can write to the target can delete backups, and encryption
does not show that a newer one is gone. Use the bucket's versioning or
object lock for that.

**Only the target is encrypted.** While a backup runs, the `staging`
folder on the site's own disk holds the base backup as plain files. The
folder of each backup is private (mode `0700`) and removed when it ends,
also after an error, Ctrl-C or SIGTERM. If the engine is killed outright
or the machine stops, it stays until the next `engine backup run` removes
it. An encrypted backup never stages inside a folder target, so `staging`
needs room for the database, and must be outside the target. A restored
folder is plain too.

### Turning it on, changing the key

Turning it on changes nothing that is there. The next backup stores every
file again, encrypted, and the unencrypted backups go as
[retention](#retention) removes them; delete them sooner if the target has
been read by someone else. Until then `list` shows them, and `restore`
takes one with `--allow-plain`. It asks for that because nothing proves
who wrote an unencrypted backup.

To change the key, make a new one and keep the old one for reading as
`ENGINE_BACKUP_KEY_PREVIOUS`, `previous_key_file` or the credential
`engine_backup_key_previous` (several old keys: one per line). New files
use the new key, and the next backup stores every file again. Keep the old
key until `engine backup list` works without it. If a backup's key is
missing, `list` names the backup, `prune` removes nothing, and `restore`
stops rather than take an older backup in its place.

The list of erased people in `erasures/` is encrypted too. `prune` never
removes it, so the first `prune` with the new key encrypts its entries again;
let one run before you drop the old key. Entries written before encryption was
on stay plain, and [`engine privacy reapply`](/docs/privacy/#after-restoring-a-backup)
takes them with `--allow-plain`.

`engine doctor` says whether backups are encrypted and warns about an
unencrypted bucket. With `every` set, the server (and `engine jobs work`) warns
in its log when it starts without a usable key.

## The schedule

With `every`, the server's job workers run the backup as the job
`maintenance.backup`. Like the [Site maintenance](/docs/admin-tools/)
jobs it runs on the leader only when [several nodes](/docs/scale-out/)
share a database, and it is refused (logged, not retried) while the disk
holding the output, the staging folder or a folder target is past the
storage watermark. After each backup it prunes.

## Retention

`engine backup prune` (also run after each backup) keeps the newest
backup, the newest of each of the last `keep_daily` days that have one and
of each of the last `keep_weekly` ISO weeks. It removes the other
manifests, then the files no kept backup lists and the WAL from before the
oldest kept backup. In a folder target it also removes files older than a day
from `.tmp`, where a killed backup or `wal-push` leaves what it had not
finished. `--dry-run` only reports. On a folder target a backup
and a prune never run at once (a lock file); on a bucket the job's leader
lock keeps them apart, so don't run `engine backup prune` by hand while a
backup runs.

## Restoring

```sh
engine backup list
engine backup restore --to "2026-12-14T10:15:00Z" --into /srv/restore
```

`--to` is `latest` (everything archived) or a time (RFC 3339; without a
zone it is UTC). The restore takes the newest backup that finished by
then and writes `db/` (a PostgreSQL data folder), `media/` and `public/`
into the empty folder, checking every file's size and SHA-256 against the
manifest. It adds `recovery.signal` and, in `postgresql.auto.conf`, a
`restore_command` that runs `engine backup wal-fetch`, the target time,
`recovery_target_action = 'promote'` and `archive_mode = 'off'`
(turn archiving back on once you have checked the result). `--engine`
names the binary `restore_command` runs, if it is not this one.

If a WAL file can't be fetched for another reason than not being there (no
key, changed bytes, no network), `wal-fetch` exits with 200 and PostgreSQL
stops the recovery. It does not take that for the end of the archive and
open the database too early; start it again once the cause is gone.

Start PostgreSQL of the backup's major version on `db/`: it replays the
archived WAL up to the time, stops before the first transaction committed
after it, and opens for writes. Point the site's media folder and output
at the restored ones (or move them into place). Before you start the engine,
run [`engine privacy reapply`](/docs/privacy/#after-restoring-a-backup): it
erases again the people who were erased after the backup was made. Their list
is in `erasures/` in the backup target, which `prune` never touches.

## The restore check

`scripts/check-restore.sh` (the host workflow's `restore` job) writes
rows to the two databases of a site (its own and the accounts'), a media file
and published pages, on a PostgreSQL of its own, takes a
backup, writes more rows, notes a time, writes more, and restores to that
time. The restored data folder is recovered in a fresh container with no
network, and the check requires exactly the rows up to the time, the media
and published files of the backup, and that neither the signing key nor
the site key appears in any backup file.

It does so twice, with plain and with encrypted backups. The encrypted run
also requires that a known text in a row, a media file and a page appears
nowhere in the target, that a stopped or failed backup leaves nothing in
the staging folder, and that a changed byte, a missing key and a wrong key are
refused.
