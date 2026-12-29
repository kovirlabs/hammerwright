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
# The shared `wrought-test-*` containers are not used. The container
# `wrought-test-restore` is removed afterwards, also on failure.
#
#   scripts/check-restore.sh
#
# HAMMERWRIGHT_ENGINE: an engine binary (default: build the app preset).
# HAMMERWRIGHT_PG_BIN: PostgreSQL's bin folder (default: the newest
#   /usr/lib/postgresql/*/bin). HAMMERWRIGHT_RESTORE_PORT (default 24590).
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh

REPO="$PWD"
NAME=wrought-test-restore
PORT="${HAMMERWRIGHT_RESTORE_PORT:-24590}"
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
WORK="$(mktemp -d "$REPO/target/check-restore.XXXXXX")"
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

ENGINE="${HAMMERWRIGHT_ENGINE:-}"
if [ -z "$ENGINE" ]; then
  echo "== building the engine (app preset)"
  cargo build -q -p engine-cli --features app
  ENGINE="$REPO/target/debug/engine"
fi
[ -x "$ENGINE" ] || fail "no engine binary at $ENGINE"
unset ENGINE_DATABASE_URL ENGINE_DATABASE_DIRECT_URL ENGINE_DATABASE_USERS_URL \
  ENGINE_DATABASE_USERS_DIRECT_URL 2>/dev/null || true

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

echo "== a primary with WAL archived by engine backup wal-push ($PGBIN)"
initdb -D "$WORK/primary" -U check --auth=trust -E UTF8 >/dev/null
cat >>"$WORK/primary/postgresql.conf" <<EOF
port = $PORT
listen_addresses = '127.0.0.1'
unix_socket_directories = '$WORK'
wal_level = replica
archive_mode = on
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
echo '<h1>Home</h1>' >"$SITE/public/index.html"
echo '<h1>About</h1>' >"$SITE/public/about/index.html"

echo "== engine backup run"
"$ENGINE" backup run --site "$SITE" | tee "$WORK/run1.txt"
grep -q '"site_users"' "$WORK"/backups/backups/*.json || fail "the manifest doesn't name the users database"
grep -q '^backup .*restorable from' "$WORK/run1.txt" || fail "backup run said nothing"

rows 11 20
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

echo "== engine backup restore --to $T"
"$ENGINE" backup restore --site "$SITE" --to "$T" --into "$WORK/restored"
cmp -s "$SITE/media/1/photo.jpg" "$WORK/restored/media/1/photo.jpg" || fail "media file missing or different"
[ ! -e "$WORK/restored/media/1/after.jpg" ] || fail "a media file from after the backup came back"
cmp -s "$SITE/public/index.html" "$WORK/restored/public/index.html" &&
  cmp -s "$SITE/public/about/index.html" "$WORK/restored/public/about/index.html" ||
  fail "published files missing or different"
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
  rsql_in "$d" "insert into probe (n) values (31)"
done
ok "exactly rows 1-20 (up to $T) in both databases, and the restored server takes writes"

echo "== the backup is listed, pruning keeps it"
"$ENGINE" backup list --site "$SITE" | grep -q 'consistent from' || fail "backup list is empty"
"$ENGINE" backup prune --site "$SITE" --dry-run | grep -q '1 backup(s) kept, 0 removed' ||
  fail "prune would remove the only backup"
ok "list and prune"
echo "check-restore: ok"
