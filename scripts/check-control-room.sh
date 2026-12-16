#!/bin/sh
# The control room's acceptance (spec v0.9, "The control room: the capsule";
# DECISIONS.md, "The control room (2026-11-30)", "The control room as a
# host process (D010)"): the two boxes, timed, against the capsule.
#
#  1. While the public site is flooded past capacity and two compartments
#     are failing, an operator signs in to the room within five seconds,
#     switches the site to published-files-only, blocks the flood's source
#     and brings the compartments back.
#  2. A break-glass sign-in works with the database stopped (and the
#     room's own passkey sign-in does too: its store is not the site's).
#
#   scripts/check-control-room.sh
#
# The cms example on the `app` preset, a debug build with `fault-injection`
# (the fault hooks exist only there; Argon2 is optimised even in debug
# builds), on a PostgreSQL container of its own, `wrought-test-pgcontrol`
# (port 55497, localhost only), which part 2 stops and starts: the shared
# wrought-test-postgres is never touched. The flood is wrk (bench/loadgen,
# tagged `wrought-bench-control-wrk`, container `wrought-bench-flood`,
# host network) through a small TCP relay (scripts/control/relay.py) that
# connects to the engine from 127.0.0.3, so the flood has a source address
# of its own (wrk cannot choose one, and a container on Docker's bridge
# cannot reach this host where the firewall drops it). The operator and the
# script's own checks come from 127.0.0.1. The control room is its own
# process (`engine control-room serve`, the capsule, with a state folder
# of its own) on its loopback door, which exists only in debug builds with
# `fault-injection` (D026; a real room listens on WireGuard only), and
# steers the site through its control socket, as on a host. Every
# container and process is removed afterwards, also on failure. Needs
# Docker, python3, taskset and at least three CPUs.
#   HAMMERWRIGHT_PGCONTROL_PORT   the database's port (55497)
#   HAMMERWRIGHT_CONTROL_SIGN_IN_S  the sign-in budget (5)
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh
exec_tmpdir
PGNAME=wrought-test-pgcontrol
FLOOD=wrought-bench-flood
PGPORT="${HAMMERWRIGHT_PGCONTROL_PORT:-55497}"
NCPU=$(nproc)
[ "$NCPU" -ge 3 ] || { echo "check-control-room: needs at least three CPUs" >&2; exit 2; }
ECPU=1
LCPU=2
RCPU=0

WORK="$(mktemp -d)"
PID=""
RELAY=""
ROOM=""
cleanup() {
  stop_pid "$RELAY"
  stop_pid "$ROOM"
  stop_pid "$PID"
  docker rm -f "$FLOOD" >/dev/null 2>&1 || true
  docker rm -f -v "$PGNAME" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
docker rm -f "$FLOOD" >/dev/null 2>&1 || true
docker rm -f -v "$PGNAME" >/dev/null 2>&1 || true

echo "== building the engine (app preset, fault-injection, debug)"
cargo build -q -p engine-cli --features app,fault-injection
ENGINE="$PWD/target/debug/engine"
# A tag of its own: on a bench host `wrought-bench-loadgen` may name the
# proving ground's generator, another image. Built every time (cached: a
# moment), so a stale image of this tag is never used either.
WRK=wrought-bench-control-wrk
docker build -q -t "$WRK" bench/loadgen >/dev/null

echo "== PostgreSQL of its own ($PGNAME, 127.0.0.1:$PGPORT)"
docker run -d --name "$PGNAME" \
  -e POSTGRES_USER=wrought -e POSTGRES_PASSWORD=wrought -e POSTGRES_DB=wrought \
  -p "127.0.0.1:${PGPORT}:5432" -v /var/lib/postgresql/data postgres:17 >/dev/null
pg_ready() {
  i=0 ok=0
  while [ "$ok" -lt 3 ]; do
    if docker exec -e PGPASSWORD=wrought "$PGNAME" \
        psql -h 127.0.0.1 -U wrought -d wrought -Atc 'SELECT 1' >/dev/null 2>&1; then
      ok=$((ok + 1))
    else
      ok=0
    fi
    i=$((i + 1))
    [ "$i" -le 240 ] || { echo "$PGNAME did not become ready" >&2; docker logs --tail 30 "$PGNAME" >&2; exit 1; }
    sleep 0.25
  done
}
pg_ready

free_port() { python3 -c 'import socket,sys; s=socket.socket(); s.bind((sys.argv[1],0)); print(s.getsockname()[1])' "$1"; }
APORT=$(free_port 127.0.0.1)
CPORT=$(free_port 127.0.0.1)
RPORT=$(free_port 127.0.0.1)

SITE="$WORK/site"
cp -r examples/cms-site "$SITE"
rm -rf "$SITE/public" "$SITE/data"
export ENGINE_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PGPORT}/wrought"
export ENGINE_SECRET_KEY="control room check key, not a secret, 0123456789abcdef"
"$ENGINE" migrate --site "$SITE" >/dev/null
"$ENGINE" content seed --site "$SITE" >/dev/null
"$ENGINE" build --site "$SITE" >/dev/null
# The room: its own state folder, the site added by name, its door on
# 127.0.0.1 with a localhost origin (passkeys need a host name).
ROOM_STATE="$WORK/control-room"
SITE_NAME=cms
CONTROL_ORIGIN="http://localhost:$CPORT"
"$ENGINE" control-room --state "$ROOM_STATE" init --origin "$CONTROL_ORIGIN" \
  --endpoint localhost:51820 --interface lo --address 127.0.0.1/24 --port "$CPORT" >/dev/null
"$ENGINE" control-room --state "$ROOM_STATE" site add "$SITE_NAME" "$SITE" >/dev/null
# The operator, before the room starts (it reads its store at start).
SETUP_LINK=$("$ENGINE" control-room --state "$ROOM_STATE" operator add operator |
  grep -o "$CONTROL_ORIGIN/setup/[^[:space:]]*" | head -1)
[ -n "$SETUP_LINK" ] || { echo "FAIL: no setup link for the operator" >&2; exit 1; }

echo "== engine serve on 127.0.0.1:$APORT (CPU $ECPU), the control room on 127.0.0.1:$CPORT"
taskset -c "$ECPU" "$ENGINE" serve --site "$SITE" --port "$APORT" --no-workers \
  >"$WORK/serve.log" 2>&1 &
PID=$!
"$ENGINE" control-room --state "$ROOM_STATE" serve >"$WORK/room.log" 2>&1 &
ROOM=$!
i=0
until curl -fs -o /dev/null "http://127.0.0.1:$APORT/about/" && curl -fs -o /dev/null "http://127.0.0.1:$CPORT/health"; do
  i=$((i + 1)); [ "$i" -le 300 ] || { cat "$WORK/serve.log" "$WORK/room.log"; exit 1; }
  sleep 0.1
done
grep -q "LOOPBACK DOOR" "$WORK/room.log" || { cat "$WORK/room.log"; echo "FAIL: not the loopback door" >&2; exit 1; }

# Operators have no password: the operator registers a software passkey
# (fault-injection debug builds only) through the room's setup link and
# signs the door's and the levers' challenges with it, as a phone would.
OPERATOR_KEY="$WORK/operator-passkey.json"
export ENGINE SITE SITE_NAME ROOM_STATE OPERATOR_KEY CONTROL_ORIGIN SETUP_LINK
export PUBLIC="http://127.0.0.1:$APORT" CONTROL="http://127.0.0.1:$CPORT"
export SIGN_IN_BUDGET_S="${HAMMERWRIGHT_CONTROL_SIGN_IN_S:-5}"
python3 scripts/control/acceptance.py enrol || { tail -40 "$WORK/room.log"; exit 1; }

# The flood: pages rendered per request (a query string), 512 connections,
# through the relay, from 127.0.0.3.
taskset -c "$RCPU" python3 scripts/control/relay.py "$RPORT" 127.0.0.1 "$APORT" 127.0.0.3 &
RELAY=$!
docker run -d --name "$FLOOD" --network host --cpuset-cpus "$LCPU" "$WRK" \
  -t 2 -c 512 --timeout 10s -d 180s \
  "http://127.0.0.1:$RPORT/articles/flattening-a-plane-sole/?flood=1" >/dev/null
export FLOOD_SOURCE=127.0.0.3
python3 scripts/control/acceptance.py flood || { tail -40 "$WORK/serve.log"; tail -20 "$WORK/room.log"; exit 1; }
docker rm -f "$FLOOD" >/dev/null
stop_pid "$RELAY"
RELAY=""

docker stop -t 5 "$PGNAME" >/dev/null
python3 scripts/control/acceptance.py dbdown || { tail -40 "$WORK/serve.log"; tail -20 "$WORK/room.log"; exit 1; }
docker start "$PGNAME" >/dev/null
pg_ready
python3 scripts/control/acceptance.py replayed || { tail -40 "$WORK/serve.log"; tail -20 "$WORK/room.log"; exit 1; }
n=$(docker exec -e PGPASSWORD=wrought "$PGNAME" psql -h 127.0.0.1 -U wrought -d wrought -Atc \
  "SELECT count(*) FROM engine_audit WHERE source = 'control' AND note LIKE '%recorded on the host%'")
echo "  audit entries replayed from the host: $n"
[ "$n" -ge 2 ] || { echo "FAIL: the host's record is not in the audit log" >&2; exit 1; }
grep -q "ALERT: .*break-glass link was used" "$WORK/room.log" ||
  { echo "FAIL: no alert for the break-glass sign-in" >&2; exit 1; }
grep "^control room: .* took" "$WORK/serve.log" || true
echo "check-control-room: both acceptance boxes pass"
