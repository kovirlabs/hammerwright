#!/bin/sh
# Idle memory budget: the `cms` preset serving examples/cms-site on
# PostgreSQL, after a warm-up of pages, search and the admin sign-in page,
# must keep its anonymous memory (RssAnon: heap, stacks, private data;
# KiB) under the recorded budget. Fails when it grows past it, so a memory
# regression is a decision, not an accident.
#
# Total RSS is printed too, against the old 28,672 KiB figure, as an
# advisory WARNING only: most of it is the binary's code mapped from disk,
# shared between engine processes, and it moves with the host and kernel
# (D024).
#
# The PSI supervisor (`engine host supervise`, D011) runs beside it, on an
# empty slice folder of its own (never a host's sites), and its memory is
# reported too: advisory, its unit caps it (MemoryMax=64M).
#
#   scripts/check-memory.sh            # uses wrought-test-postgres (55432)
#   scripts/check-memory.sh PATH       # an `engine` binary already built
#                                      # (cms preset), e.g. the musl release
#
# The budget was recorded with the release build on the factory host and
# the host.yml runner (DECISIONS.md, "Engine memory budget"); raise it only
# with a reason there.
set -eu
ENGINE=""
if [ $# -gt 0 ]; then
  ENGINE=$(realpath "$1")
  [ -x "$ENGINE" ] || { echo "check-memory: $1 is not an executable" >&2; exit 2; }
fi
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
ANON_BUDGET_KIB="${HAMMERWRIGHT_MEMORY_ANON_BUDGET_KIB:-6144}"
RSS_ADVISORY_KIB="${HAMMERWRIGHT_MEMORY_BUDGET_KIB:-28672}"
. scripts/lib.sh

start_postgres
DB="hammerwright_memcheck_$$"
# Two databases, as a new site has: two pools cost a little more than one.
psql_c -d wrought -c "CREATE DATABASE $DB" -c "CREATE DATABASE ${DB}_users" >/dev/null
WORK="$(mktemp -d)"
cleanup() {
  stop_pid "${PID:-}"
  stop_pid "${SUP_PID:-}"
  psql_c -d wrought -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" \
    -c "DROP DATABASE IF EXISTS ${DB}_users WITH (FORCE)" >/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

if [ -z "$ENGINE" ]; then
  cargo build --release -q -p engine-cli --features cms
  ENGINE="$PWD/target/release/engine"
fi
cp -r examples/cms-site "$WORK/site"
rm -rf "$WORK/site/public" "$WORK/site/data"
export ENGINE_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/$DB"
export ENGINE_DATABASE_USERS_URL="${ENGINE_DATABASE_URL}_users"
export ENGINE_SECRET_KEY="memory-check key, not a secret, 0123456789abcdef"
"$ENGINE" migrate --site "$WORK/site" >/dev/null
"$ENGINE" content seed --site "$WORK/site" >/dev/null
"$ENGINE" build --site "$WORK/site" >/dev/null
APORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
"$ENGINE" serve --site "$WORK/site" --port "$APORT" >"$WORK/serve.log" 2>&1 &
PID=$!
mkdir "$WORK/slice" "$WORK/shares"
ENGINE_SUPERVISOR_SLICE="$WORK/slice" ENGINE_SUPERVISOR_SHARES="$WORK/shares" \
  ENGINE_SUPERVISOR_STATE="$WORK/supervisor.json" "$ENGINE" host supervise >"$WORK/supervise.log" 2>&1 &
SUP_PID=$!
i=0
until curl -fs "http://127.0.0.1:$APORT/" >/dev/null; do
  i=$((i + 1)); [ "$i" -gt 100 ] && { cat "$WORK/serve.log"; exit 1; }
  sleep 0.1
done
for n in $(seq 1 20); do
  for p in / /articles/ /topics/ /search/?q=plane /search/?q=glass+$n /admin/login/; do
    curl -fs -o /dev/null "http://127.0.0.1:$APORT$p" || true
  done
done
sleep 3
RSS=$(awk '/^VmRSS:/ {print $2}' "/proc/$PID/status")
ANON=$(awk '/^RssAnon:/ {print $2}' "/proc/$PID/status")
echo "engine serve (cms preset, two databases) idle after warm-up: anon ${ANON} KiB, budget ${ANON_BUDGET_KIB} KiB (RSS ${RSS} KiB, advisory ${RSS_ADVISORY_KIB} KiB)"
SUP_ANON=$(awk '/^RssAnon:/ {print $2}' "/proc/$SUP_PID/status" 2>/dev/null || true)
SUP_RSS=$(awk '/^VmRSS:/ {print $2}' "/proc/$SUP_PID/status" 2>/dev/null || true)
if [ -z "$SUP_ANON" ] || [ ! -s "$WORK/supervisor.json" ]; then
  cat "$WORK/supervise.log" >&2
  echo "FAIL: the supervisor did not run (no state written, or no /proc/$SUP_PID/status)" >&2
  exit 1
fi
echo "engine host supervise (no sites): anon ${SUP_ANON} KiB (RSS ${SUP_RSS} KiB; advisory, its unit caps it at 64 MiB)"
if [ -z "$ANON" ] || [ -z "$RSS" ]; then
  echo "FAIL: could not read RssAnon/VmRSS from /proc/$PID/status" >&2
  exit 1
fi
if [ "$RSS" -gt "$RSS_ADVISORY_KIB" ]; then
  echo "WARNING: total RSS ${RSS} KiB is over the advisory ${RSS_ADVISORY_KIB} KiB (file-backed pages vary by host; not a failure)"
fi
if [ "$ANON" -gt "$ANON_BUDGET_KIB" ]; then
  echo "FAIL: idle anonymous memory is over the budget" >&2
  exit 1
fi
