#!/bin/sh
# Cross-site containment, the Unix-user half (roadmap item 11; DECISIONS.md,
# "Cross-site containment: the gate for many sites in one process"). Two
# sites side by side in process-per-site mode, laid out as the deployment
# guide does ("Many sites on one host"): a Unix user per site
# (hammerwright-<site>), its folder 0750 under srv/hammerwright, its secrets
# in etc/hammerwright/sites/<site>.env and <site>.owner.env (root's, 0600),
# its own database with an owner and a request login (`engine migrate
# roles`), and `engine serve` running as that user. Site A's user then tries
# to reach site B and every attempt must fail:
#
#   - B's secrets: site key and database logins (B's .env and .owner.env);
#   - B's folder: its settings, media folder and .engine state;
#   - B's control socket (`engine control status` as A);
#   - B's running process: its /proc/<pid>/environ (database URL and site
#     key) and signals;
#   - B's database, with A's request and owner logins.
#
# Each refusal is paired with the same action working for B's own user (or
# A on A), so a refusal can't come from a broken setup. The request half
# (cookies, tokens, links, passkeys, uploads, webhooks) is
# crates/engine-cli/tests/containment.rs; the database roles' half is
# crates/engine-db/tests/containment.rs.
#
# Plain Unix permissions are what is checked here: no systemd units are
# installed, so the units' extra walls (TemporaryFileSystem,
# InaccessiblePaths, ProtectProc; crates/engine-cli/tests/deploy_units.rs)
# come on top in production.
#
# Root only (it makes two system users and removes them afterwards). Never
# skips (D015): anything missing is a failure. Build the engine first as
# yourself, then:
#
#   cargo build -q -p engine-cli --features app
#   sudo env "PATH=$PATH" scripts/check-containment.sh
#
# sudo may drop the caller's environment, even with -E: put any of these you
# set after `env` as well, as NAME=value.
#
#   HAMMERWRIGHT_ENGINE           the engine binary (target/debug/engine)
#   HAMMERWRIGHT_PG_URL           a PostgreSQL superuser URL (default: the
#                                 wrought-test-postgres container, started
#                                 if needed)
#   HAMMERWRIGHT_CONTAINMENT_DIR  where the scratch host goes; must allow
#                                 running programs (/var/lib/hammerwright-containment)
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh

fail_setup() {
  echo "check-containment: $*" >&2
  exit 2
}
[ "$(id -u)" -eq 0 ] || fail_setup "run as root: sudo env \"PATH=\$PATH\" $0"
for c in useradd userdel setpriv psql; do
  command -v "$c" >/dev/null 2>&1 || fail_setup "needs $c"
done
ENGINE_SRC="${HAMMERWRIGHT_ENGINE:-$PWD/target/debug/engine}"
[ -x "$ENGINE_SRC" ] ||
  fail_setup "no engine at $ENGINE_SRC: run cargo build -p engine-cli --features app first (as yourself)"

ROOT="${HAMMERWRIGHT_CONTAINMENT_DIR:-/var/lib/hammerwright-containment}"
[ ! -e "$ROOT" ] || fail_setup "$ROOT exists (a run left it? remove it first)"
SITES="containment-a containment-b"
for s in $SITES; do
  id "hammerwright-$s" >/dev/null 2>&1 &&
    fail_setup "user hammerwright-$s exists; not ours to remove"
done

if [ -z "${HAMMERWRIGHT_PG_URL:-}" ]; then
  start_postgres
fi
PG_SERVER="$(check_pg_server)"
PG_ADMIN="${HAMMERWRIGHT_PG_URL:-$PG_SERVER/wrought}"
pg() { psql "$1" -q -v ON_ERROR_STOP=1 -Atc "$2" </dev/null; }

PIDS=""
USERS=""
DBS=""
cleanup() {
  for p in $PIDS; do stop_pid "$p"; done
  # `engine migrate roles` makes <name> and <name>_users.
  for d in $DBS $(for d in $DBS; do echo "${d}_users"; done); do
    pg "$PG_ADMIN" "DROP DATABASE IF EXISTS \"$d\" WITH (FORCE)" >/dev/null 2>&1 || true
    pg "$PG_ADMIN" "DROP ROLE IF EXISTS \"${d}_app\"" >/dev/null 2>&1 || true
    pg "$PG_ADMIN" "DROP ROLE IF EXISTS \"${d}_owner\"" >/dev/null 2>&1 || true
  done
  for u in $USERS; do userdel "$u" >/dev/null 2>&1 || true; done
  rm -rf "$ROOT"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

install -d -m 0755 "$ROOT" "$ROOT/bin" "$ROOT/srv/hammerwright" "$ROOT/etc/hammerwright"
install -d -m 0700 "$ROOT/etc/hammerwright/sites"
can_exec_in "$ROOT" || fail_setup "$ROOT can't run programs (noexec): set HAMMERWRIGHT_CONTAINMENT_DIR"
# Every site user can run the engine; nobody can change it.
install -m 0755 "$ENGINE_SRC" "$ROOT/bin/engine"
ENGINE="$ROOT/bin/engine"

# as <site> <command...>: run as that site's user, nothing else.
as() {
  u="hammerwright-$1"
  shift
  setpriv --reuid="$u" --regid="$u" --init-groups -- "$@"
}

FAILS=0
# refused <site> <what> <command...>: the site's user must fail.
refused() {
  who=$1 what=$2
  shift 2
  if as "$who" "$@" >/dev/null 2>&1; then
    echo "FAIL: $who could $what" >&2
    FAILS=$((FAILS + 1))
  else
    echo "ok: $who can't $what"
  fi
}
# allowed <site> <what> <command...>: the control, which must work.
allowed() {
  who=$1 what=$2
  shift 2
  if as "$who" "$@" >/dev/null 2>&1; then
    echo "ok: $who can $what (control)"
  else
    echo "FAIL: $who can't $what: the setup is broken, refusals prove nothing" >&2
    FAILS=$((FAILS + 1))
  fi
}

PORT_A="${HAMMERWRIGHT_CONTAINMENT_PORT_A:-28461}"
PORT_B="${HAMMERWRIGHT_CONTAINMENT_PORT_B:-28462}"

echo "== two sites, two users, two databases"
for s in $SITES; do
  u="hammerwright-$s"
  useradd --system --user-group --no-create-home --shell /usr/sbin/nologin "$u"
  USERS="$USERS $u"
  db="hw_$(echo "$s" | tr - _)_$$"
  DBS="$DBS $db"
  "$ENGINE" migrate roles --name "$db" | psql "$PG_ADMIN" -q -v ON_ERROR_STOP=1 >/dev/null
  pw_o="$(head -c 18 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  pw_a="$(head -c 18 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  pg "$PG_ADMIN" "ALTER ROLE \"${db}_owner\" PASSWORD '$pw_o'"
  pg "$PG_ADMIN" "ALTER ROLE \"${db}_app\" PASSWORD '$pw_a'"
  srv="${PG_SERVER#*://}"
  srv="${srv#*@}"
  env="$ROOT/etc/hammerwright/sites/$s.env"
  install -m 0600 /dev/null "$env"
  install -m 0600 /dev/null "$ROOT/etc/hammerwright/sites/$s.owner.env"
  {
    echo "ENGINE_DATABASE_URL=postgres://${db}_app:$pw_a@$srv/$db"
    echo "ENGINE_SECRET_KEY=$(head -c 36 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  } >"$env"
  echo "ENGINE_DATABASE_OWNER_URL=postgres://${db}_owner:$pw_o@$srv/$db" \
    >"$ROOT/etc/hammerwright/sites/$s.owner.env"
  dir="$ROOT/srv/hammerwright/$s"
  cp -R examples/small-app "$dir"
  rm -rf "$dir/public" "$dir/.engine"
  mkdir -p "$dir/data/media/private" "$dir/.engine"
  echo "a visitor's private upload on $s" >"$dir/data/media/private/upload.txt"
  (
    set -a
    . "$env"
    . "$ROOT/etc/hammerwright/sites/$s.owner.env"
    set +a
    "$ENGINE" migrate --site "$dir" >/dev/null
    "$ENGINE" build --site "$dir" >/dev/null
  )
  chown -R "$u:$u" "$dir"
  chmod 0750 "$dir"
done

# serve <site> <port>: the site's engine as its user, with its environment
# file read by root first (as systemd does). Prints the pid.
serve() {
  s=$1
  (
    set -a
    . "$ROOT/etc/hammerwright/sites/$s.env"
    set +a
    cd "$ROOT/srv/hammerwright/$s"
    exec setpriv --reuid="hammerwright-$s" --regid="hammerwright-$s" --init-groups -- \
      "$ENGINE" serve --site "$ROOT/srv/hammerwright/$s" --port "$2"
  ) >"$ROOT/$s.log" 2>&1 &
  echo $!
}
PID_A="$(serve containment-a "$PORT_A")"
PID_B="$(serve containment-b "$PORT_B")"
PIDS="$PID_A $PID_B"
for s in $SITES; do
  i=0
  until [ -S "$ROOT/srv/hammerwright/$s/.engine/control.sock" ]; do
    i=$((i + 1))
    # A port in use, or anything else that stops the start, ends it here.
    for p in $PIDS; do
      kill -0 "$p" 2>/dev/null || { tail -n 40 "$ROOT"/*.log >&2; fail_setup "an engine did not start"; }
    done
    if [ "$i" -gt 300 ]; then
      tail -n 40 "$ROOT/$s.log" >&2
      fail_setup "$s's engine did not open its control socket within 30 s"
    fi
    sleep 0.1
  done
done

A=containment-a
B=containment-b
SA="$ROOT/srv/hammerwright/$A"
SB="$ROOT/srv/hammerwright/$B"
ETC="$ROOT/etc/hammerwright/sites"
. "$ETC/$A.env"
A_APP_URL="$ENGINE_DATABASE_URL"
. "$ETC/$A.owner.env"
A_OWNER_URL="$ENGINE_DATABASE_OWNER_URL"
. "$ETC/$B.env"
B_APP_URL="$ENGINE_DATABASE_URL"
B_DB="${B_APP_URL##*/}"
unset ENGINE_DATABASE_URL ENGINE_DATABASE_OWNER_URL ENGINE_SECRET_KEY

echo "== secrets (site key, database logins)"
refused "$A" "read B's environment file (site key, request login)" cat "$ETC/$B.env"
refused "$A" "read B's owner environment file (owner login)" cat "$ETC/$B.owner.env"
refused "$A" "list the sites' secrets" ls "$ETC"
refused "$B" "read its own environment file (systemd reads it, as root)" cat "$ETC/$B.env"

echo "== B's folder"
allowed "$B" "read its own settings" cat "$SB/site.toml"
refused "$A" "list B's folder" ls "$SB"
refused "$A" "read B's settings" cat "$SB/site.toml"
refused "$A" "read B's media folder" ls "$SB/data/media/private"
refused "$A" "read B's uploads" cat "$SB/data/media/private/upload.txt"
refused "$A" "read B's .engine state" ls "$SB/.engine"
refused "$A" "write into B's folder" touch "$SB/planted"

echo "== B's control socket"
allowed "$B" "use its own control socket" "$ENGINE" control status --site "$SB"
allowed "$A" "use its own control socket" "$ENGINE" control status --site "$SA"
refused "$A" "use B's control socket" "$ENGINE" control status --site "$SB"
refused "$A" "switch B to files-only" "$ENGINE" control mode files-only --site "$SB"

echo "== B's process"
allowed "$B" "read its own process environment" grep -q ENGINE_SECRET_KEY "/proc/$PID_B/environ"
refused "$A" "read B's process environment" cat "/proc/$PID_B/environ"
refused "$A" "signal B's process" sh -c 'kill -0 "$1"' _ "$PID_B"
refused "$A" "read B's open files" ls "/proc/$PID_B/fd"

echo "== B's database"
q="SELECT 1"
if pg "$A_APP_URL" "$q" >/dev/null 2>&1; then
  echo "ok: A's request login opens A's database (control)"
else
  echo "FAIL: A's request login can't open A's database" >&2
  FAILS=$((FAILS + 1))
fi
for url in "$A_APP_URL" "$A_OWNER_URL"; do
  other="${url%/*}/$B_DB"
  if pg "$other" "$q" >/dev/null 2>&1; then
    echo "FAIL: a login of A opened B's database" >&2
    FAILS=$((FAILS + 1))
  else
    login="${url#*://}"
    echo "ok: A's login ${login%%:*} can't open B's database"
  fi
done

for p in $PIDS; do
  kill -0 "$p" 2>/dev/null || { tail -n 40 "$ROOT"/*.log >&2; fail_setup "an engine stopped during the checks"; }
done
if [ "$FAILS" -ne 0 ]; then
  echo "check-containment: $FAILS check(s) failed" >&2
  exit 1
fi
echo "check-containment: site A's user reached nothing of site B"
