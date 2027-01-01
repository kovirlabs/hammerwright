#!/bin/sh
# Backup and point-in-time restore (spec v1.1, "Backup and restore";
# DECISIONS.md, "Backups: pg_basebackup and WAL archiving, driven by
# engine"; docs/content/docs/backups.md).
#
# The site has two databases, its own and the users', on that one server:
# both are written in turn and must come back at the same point in time.
#
# A PostgreSQL of its own (the host's server binaries, a data folder under
# target/, WAL archived by `engine backup wal-push`): rows, media and
# published files written; `engine backup run`; more rows and a media file;
# a time noted; more rows; the primary stopped. `engine backup restore
# --to <time>` rebuilds a data folder, and a fresh container (no network,
# nothing of the host but /usr read-only and the work folder) recovers it
# through `engine backup wal-fetch`. Then exactly the rows up to the time,
# the media and published files of the backup, and nothing after, must be
# there; and no backup file may hold the signing keys (D017).
#
# All of it twice, at the same time: with plain backups and with encrypted
# ones ([backup] encrypt). The encrypted run also requires that a known text
# in a row, a media file and a page appears nowhere in the target (the plain
# run finds it, so the search works), that a stopped or failed backup leaves
# no plain file in the staging folder, and that a changed byte, a missing key
# and a wrong key are refused.
#
# The shared `wrought-test-*` containers are not used. The containers
# `wrought-test-restore-plain` and `-sealed` are removed afterwards, also on
# failure.
#
#   scripts/check-restore.sh
#
# HAMMERWRIGHT_ENGINE: an engine binary (default: build the app preset).
# HAMMERWRIGHT_PG_BIN: PostgreSQL's bin folder (default: the newest
#   /usr/lib/postgresql/*/bin). HAMMERWRIGHT_RESTORE_PORT (default 24590; the
#   encrypted run takes the next one). HAMMERWRIGHT_RESTORE_DIR: where the
#   work folders go (default target/; /dev/shm saves minutes on a busy disk).
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh

REPO="$PWD"
MODE="${1:-}" # plain or sealed: one run, started by this script itself
NAME="wrought-test-restore-$MODE"
PORT="${HAMMERWRIGHT_RESTORE_PORT:-24590}"
[ "$MODE" != sealed ] || PORT=$((PORT + 1))
IMAGE="${HAMMERWRIGHT_RESTORE_IMAGE:-debian:trixie-slim}"

fail() {
  echo "check-restore: FAIL: $*" >&2
  exit 1
}
ok() { echo "  ok: $*"; }

PGBIN="${HAMMERWRIGHT_PG_BIN:-$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -n 1)}"
[ -x "$PGBIN/postgres" ] && [ -x "$PGBIN/pg_basebackup" ] ||
  fail "no PostgreSQL server binaries (set HAMMERWRIGHT_PG_BIN)"
export PATH="$PGBIN:$PATH"

# target/ is missing on a cold cache (no cargo build has run yet).
mkdir -p "$REPO/target"

ENGINE="${HAMMERWRIGHT_ENGINE:-}"
if [ -z "$ENGINE" ]; then
  echo "== building the engine (app preset)"
  cargo build -q -p engine-cli --features app
  ENGINE="$REPO/target/debug/engine"
fi
[ -x "$ENGINE" ] || fail "no engine binary at $ENGINE"

if [ -z "$MODE" ]; then
  export HAMMERWRIGHT_ENGINE="$ENGINE"
  LOGS="$(mktemp -d "$REPO/target/check-restore-logs.XXXXXX")"
  scripts/check-restore.sh plain >"$LOGS/plain" 2>&1 &
  PLAIN=$!
  scripts/check-restore.sh sealed >"$LOGS/sealed" 2>&1 &
  SEALED=$!
  trap 'kill $PLAIN $SEALED 2>/dev/null || true; wait; rm -rf "$LOGS"' EXIT
  trap 'exit 130' INT TERM
  bad=
  wait $PLAIN || bad="$bad plain"
  wait $SEALED || bad="$bad sealed"
  for m in plain sealed; do
    echo "=== $m backups"
    cat "$LOGS/$m"
  done
  [ -z "$bad" ] || fail "failed:$bad"
  echo "check-restore: ok"
  exit 0
fi

WORK="$(mktemp -d "${HAMMERWRIGHT_RESTORE_DIR:-$REPO/target}/check-restore.XXXXXX")"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  [ -f "$WORK/primary/postmaster.pid" ] &&
    pg_ctl -D "$WORK/primary" -m immediate -w stop >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
docker rm -f "$NAME" >/dev/null 2>&1 || true
require_free_port "$PORT"

unset ENGINE_DATABASE_URL ENGINE_DATABASE_DIRECT_URL ENGINE_DATABASE_USERS_URL \
  ENGINE_DATABASE_USERS_DIRECT_URL 2>/dev/null || true
unset ENGINE_BACKUP_KEY ENGINE_BACKUP_KEY_PREVIOUS 2>/dev/null || true

# The signing keys live outside the site (the capsule store, D017) and in
# the environment; neither may reach a backup.
CELL_KEY="$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
SITE_KEY="$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
mkdir -p "$WORK/capsule"
printf '%s' "$CELL_KEY" >"$WORK/capsule/cell.key"
export ENGINE_SECRET_KEY="$SITE_KEY"

SITE="$WORK/site"
mkdir -p "$SITE/media/1" "$SITE/.public.gen/1/about"
ln -s .public.gen/1 "$SITE/public"
cat >"$SITE/site.toml" <<EOF
[site]
name = "Restore check"
output = "public"

[database]
url = "postgres://check@127.0.0.1:$PORT/site"
users_url = "postgres://check@127.0.0.1:$PORT/site_users"

[media]
dir = "media"

[backup]
target = "$WORK/backups"
fast_checkpoint = true
EOF
MARKER="known-text-$(od -An -N12 -tx1 /dev/urandom | tr -d ' \n')"
if [ "$MODE" = sealed ]; then
  "$ENGINE" backup new-key --out "$WORK/backup.key" 2>/dev/null
  cat >>"$SITE/site.toml" <<EOF
encrypt = true
key_file = "$WORK/backup.key"
staging = "$WORK/staging"
EOF
fi

echo "== a primary with WAL archived by engine backup wal-push ($PGBIN)"
initdb --no-sync -D "$WORK/primary" -U check --auth=trust -E UTF8 >/dev/null
cat >>"$WORK/primary/postgresql.conf" <<EOF
port = $PORT
listen_addresses = '127.0.0.1'
unix_socket_directories = '$WORK'
wal_level = replica
archive_mode = on
# No crash is tested here; the disk may be a busy shared one.
fsync = off
archive_command = '$ENGINE backup wal-push --site $SITE %p'
EOF
pg_ctl -D "$WORK/primary" -l "$WORK/primary.log" -w start >/dev/null
createdb -h 127.0.0.1 -p "$PORT" -U check site
createdb -h 127.0.0.1 -p "$PORT" -U check site_users
sql_in() { psql -X -q -t -A -v ON_ERROR_STOP=1 -h 127.0.0.1 -p "$PORT" -U check -d "$1" -c "$2"; }
sql() { sql_in site "$1"; }
# rows FROM TO: each row in the site's database, then in the users'.
rows() {
  n="$1"
  while [ "$n" -le "$2" ]; do
    sql_in site "insert into probe (n) values ($n)"
    sql_in site_users "insert into probe (n) values ($n)"
    n=$((n + 1))
  done
}

for d in site site_users; do
  sql_in "$d" "create table probe (n int primary key, at timestamptz not null default clock_timestamp())"
done
rows 1 10
head -c 300000 /dev/urandom >"$SITE/media/1/photo.jpg"
echo "$MARKER" >"$SITE/media/1/note.txt"
for d in site site_users; do
  sql_in "$d" "create table note (t text)"
  sql_in "$d" "insert into note values ('$MARKER-$d')"
done
echo "<h1>Home</h1><p>$MARKER</p>" >"$SITE/public/index.html"
echo '<h1>About</h1>' >"$SITE/public/about/index.html"

if [ "$MODE" = sealed ]; then
  echo "== a stopped or failed backup leaves no plain file"
  empty() { [ -z "$(find "$WORK/staging" -type f ! -name .lock)" ]; }
  # Slow enough to be stopped half-way: the database is over 20 MB.
  cp "$SITE/site.toml" "$WORK/site.toml.kept"
  echo 'max_rate = "1M"' >>"$SITE/site.toml"
  "$ENGINE" backup run --site "$SITE" >"$WORK/stopped.txt" 2>&1 &
  RUN=$!
  i=0
  until [ -n "$(find "$WORK/staging" -path '*/db/base/*' -type f 2>/dev/null | head -n 1)" ]; do
    i=$((i + 1))
    [ $i -lt 300 ] || fail "the slow backup did not start: $(tail -n 3 "$WORK/stopped.txt")"
    sleep 0.1
  done
  [ -z "$(find "$WORK/staging" -mindepth 1 -maxdepth 1 -type d -perm /077)" ] ||
    fail "the staging folder is not private"
  kill -TERM $RUN
  wait $RUN && fail "a stopped backup succeeded"
  grep -q "stopped by a signal" "$WORK/stopped.txt" || fail "not stopped: $(cat "$WORK/stopped.txt")"
  empty || fail "a stopped backup left plain files in the staging folder"
  cp "$WORK/site.toml.kept" "$SITE/site.toml"
  # Fails after the base backup, on a published file it can't read.
  echo x >"$SITE/public/unreadable"
  chmod 000 "$SITE/public/unreadable"
  "$ENGINE" backup run --site "$SITE" >/dev/null 2>&1 && fail "an unreadable file was passed over"
  rm -f "$SITE/public/unreadable"
  empty || fail "a failed backup left plain files in the staging folder"
  ok "private while it runs, empty after a signal and after an error"
fi

echo "== engine backup run"
"$ENGINE" backup run --site "$SITE" | tee "$WORK/run1.txt"
if [ "$MODE" = plain ]; then
  grep -q '"site_users"' "$WORK"/backups/backups/*.json || fail "the manifest doesn't name the users database"
fi
grep -q '^backup .*restorable from' "$WORK/run1.txt" || fail "backup run said nothing"

rows 11 20
# Again, for the WAL: the segment of the first is pruned.
for d in site site_users; do
  sql_in "$d" "insert into note values ('$MARKER-$d')"
done
head -c 1000 /dev/urandom >"$SITE/media/1/after.jpg"
sleep 1
T="$(sql "select to_char(clock_timestamp() at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")"
sleep 1
rows 21 30
SEG="$(sql "select pg_walfile_name(pg_switch_wal())")"
i=0
until [ "$(sql "select coalesce(last_archived_wal, '') >= '$SEG' from pg_stat_archiver")" = t ]; do
  i=$((i + 1))
  [ $i -lt 60 ] || fail "segment $SEG not archived: $(tail -n 5 "$WORK/primary.log")"
  sleep 0.5
done
[ "$(sql "select failed_count from pg_stat_archiver")" = 0 ] ||
  fail "archive_command failed: $(grep -i archive "$WORK/primary.log" | tail -n 3)"
ok "both databases: rows 1-10 before the backup, 11-20 before $T, 21-30 after; WAL up to $SEG archived"
pg_ctl -D "$WORK/primary" -m fast -w stop >/dev/null

echo "== no backup file holds a signing key"
grep -rqF "$CELL_KEY" "$WORK/backups" && fail "the cell's signing key is in the backup"
grep -rqF "$SITE_KEY" "$WORK/backups" && fail "the site key is in the backup"
ok "neither key is in $WORK/backups"

echo "== what the target shows"
if [ "$MODE" = plain ]; then
  for d in objects wal; do
    for db in site site_users; do
      grep -rqF "$MARKER-$db" "$WORK/backups/$d" ||
        fail "the known text of $db is not in plain $d: the search is broken"
    done
  done
  ok "the known text is found in plain files and WAL"
else
  "$ENGINE" backup list --site "$SITE" | grep -q encrypted || fail "the backup is not encrypted"
  PHOTO="$(sha256sum "$SITE/media/1/photo.jpg" | cut -d' ' -f1)"
  for w in "$MARKER" photo.jpg "$PHOTO" "$(cat "$WORK/backup.key")"; do
    grep -raqF "$w" "$WORK/backups" && fail "$w is in the encrypted target"
    find "$WORK/backups" | grep -qF "$w" && fail "$w is a name in the encrypted target"
  done
  [ -z "$(find "$WORK/backups" -type f ! -name '*.enc' ! -name .lock)" ] || fail "a plain file is in the target"
  empty || fail "plain files are left in the staging folder"
  ok "not the known text, a file name, a file's SHA-256 or the key; the staging folder is empty"

  echo "== a changed byte is refused"
  cp -a "$WORK/backups" "$WORK/kept"
  # Change the middle byte of a file.
  flip() {
    at=$(($(stat -c %s "$1") / 2))
    old="$(od -An -N1 -j$at -tu1 "$1" | tr -d ' ')"
    printf "\\$(printf %03o $(((old + 1) % 256)))" | dd of="$1" bs=1 seek=$at conv=notrunc 2>/dev/null
  }
  refused() { # WHAT COMMAND...
    what="$1"
    shift
    "$@" >"$WORK/refused.txt" 2>&1 && fail "$what was accepted"
    ok "$what: $(tail -n 1 "$WORK/refused.txt" | cut -c1-160)"
  }
  flip "$(find "$WORK/backups/objects" -type f -size +100k | head -n 1)"
  refused "a changed file" "$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/refused1"
  grep -q "does not open" "$WORK/refused.txt" || fail "refused for another reason"
  flip "$WORK/backups/wal/$SEG.enc"
  rc=0
  "$ENGINE" backup wal-fetch --site "$SITE" "$SEG" "$WORK/segment" 2>/dev/null || rc=$?
  [ $rc -gt 125 ] || fail "wal-fetch of a changed segment exits $rc: PostgreSQL would end the recovery there"
  [ ! -e "$WORK/segment" ] || fail "a changed segment was written"
  ok "a changed WAL segment: exit $rc, which stops a recovery"
  flip "$(find "$WORK/backups/backups" -type f | head -n 1)"
  refused "a changed manifest" "$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/refused2"
  grep -q "does not open" "$WORK/refused.txt" || fail "refused for another reason"
  rm -rf "$WORK/backups"
  mv "$WORK/kept" "$WORK/backups"
  echo "== a missing and a wrong key are refused"
  mv "$WORK/backup.key" "$WORK/backup.key.away"
  refused "a missing key file" "$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/refused3"
  grep -q "key_file .*backup.key" "$WORK/refused.txt" || fail "refused for another reason"
  # On a new machine, with a site.toml that says nothing of a key.
  sed -i '/^encrypt = /d; /^key_file = /d' "$SITE/site.toml"
  refused "no key at all" "$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/refused3"
  grep -q "no backup key is set" "$WORK/refused.txt" || fail "refused for another reason"
  cp "$WORK/site.toml.kept" "$SITE/site.toml"
  mv "$WORK/backup.key.away" "$WORK/backup.key"
  [ -z "$(find "$WORK/refused3" -type f 2>/dev/null)" ] || fail "a refused restore wrote files"
  ENGINE_BACKUP_KEY="$("$ENGINE" backup new-key 2>/dev/null)"
  export ENGINE_BACKUP_KEY
  refused "a wrong key" "$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/refused3"
  grep -q "another key" "$WORK/refused.txt" || fail "refused for another reason"
  unset ENGINE_BACKUP_KEY
fi

echo "== engine backup restore --to $T"
"$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/restored" | tee "$WORK/restore.txt"
grep -q 'database(s) site and site_users' "$WORK/restore.txt" || fail "the restore doesn't name both databases"
cmp -s "$SITE/media/1/photo.jpg" "$WORK/restored/media/1/photo.jpg" || fail "media file missing or different"
[ ! -e "$WORK/restored/media/1/after.jpg" ] || fail "a media file from after the backup came back"
cmp -s "$SITE/public/index.html" "$WORK/restored/public/index.html" &&
  cmp -s "$SITE/public/about/index.html" "$WORK/restored/public/about/index.html" ||
  fail "published files missing or different"
grep -qF "$MARKER" "$WORK/restored/media/1/note.txt" || fail "the media text file is missing"
[ "$(find "$WORK/restored/public" -type f | wc -l)" = 2 ] || fail "extra published files"
ok "media and published output as of the backup, checked against its manifest"

echo "== recovery in a fresh container ($IMAGE, no network)"
mkdir -p "$WORK/sock"
docker run -d --name "$NAME" --network none --user "$(id -u):$(id -g)" \
  -v /usr:/usr:ro -v /etc/ld.so.cache:/etc/ld.so.cache:ro -v /etc/passwd:/etc/passwd:ro \
  -v "$WORK:$WORK" -v "$ENGINE:$ENGINE:ro" -e "ENGINE_SECRET_KEY=$SITE_KEY" \
  "$IMAGE" "$PGBIN/postgres" -D "$WORK/restored/db" \
  -c listen_addresses= -c "unix_socket_directories=$WORK/sock" -c port=5432 >/dev/null
rsql_in() { docker exec "$NAME" "$PGBIN/psql" -X -q -t -A -v ON_ERROR_STOP=1 -h "$WORK/sock" -p 5432 -U check -d "$1" -c "$2"; }
rsql() { rsql_in site "$1"; }
i=0
until [ "$(rsql "select pg_is_in_recovery()" 2>/dev/null)" = f ]; do
  i=$((i + 1))
  if [ $i -ge 120 ] || [ "$(docker inspect -f '{{.State.Running}}' "$NAME")" != true ]; then
    docker logs "$NAME" 2>&1 | tail -n 20 >&2
    fail "the restored server did not finish recovery"
  fi
  sleep 0.5
done
docker logs "$NAME" 2>&1 | grep -q "recovery stopping before commit" ||
  fail "recovery did not stop at the target time"
for d in site site_users; do
  GOT="$(rsql_in "$d" "select count(*) || ' ' || min(n) || ' ' || max(n) from probe")"
  [ "$GOT" = "20 1 20" ] || fail "$d: expected rows 1-20, got (count min max) $GOT"
  LATE="$(rsql_in "$d" "select count(*) from probe where at > '$T'")"
  [ "$LATE" = 0 ] || fail "$d: $LATE row(s) from after $T"
  [ "$(rsql_in "$d" "select string_agg(t, ' ') from note")" = "$MARKER-$d $MARKER-$d" ] ||
    fail "$d: the note's text is not the one written"
  rsql_in "$d" "insert into probe (n) values (31)"
done
ok "exactly rows 1-20 (up to $T) in both databases, and the restored server takes writes"

echo "== the backup is listed, pruning keeps it"
"$ENGINE" backup list --site "$SITE" | grep -q 'consistent from' || fail "backup list is empty"
"$ENGINE" backup prune --site "$SITE" --dry-run | grep -q '1 backup(s) kept, 0 removed' ||
  fail "prune would remove the only backup"
ok "list and prune"
