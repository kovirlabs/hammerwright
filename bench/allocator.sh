#!/bin/sh
# Compare `engine` binaries that differ in one thing, the allocator: the
# `cms` preset serving examples/cms-site on PostgreSQL under many threads
# (DECISIONS.md, "Allocator of the musl release binaries").
#
#   bench/allocator.sh musl=PATH mimalloc=PATH ...
#
# Each round starts every binary in turn (so a busy machine disturbs all of
# them alike), in an order that shifts by one each round, pinned to the same
# CPUs, and measures:
#   render, search, file   requests a second and p95 (wrk, other CPUs)
#   peak                   anonymous memory's highest sample, every 50 ms
#   idle                   anonymous memory once the idle trim has run
# One line per measurement on standard output (round, name, figures), then
# each binary's median and range. An environment setting for one binary is
# given as `name=VAR=value,PATH`.
#
#   BENCH_ENGINE_CPUS (12-19)  BENCH_LOAD_CPUS (20-23)  BENCH_ROUNDS (5)
#   BENCH_SECONDS (5)  BENCH_CONNECTIONS (128)  BENCH_IDLE_SECONDS (32)
#
# Uses wrought-test-postgres (a database of its own, dropped at the end) and
# bench/loadgen, built under an image tag of its own.
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
ECPUS="${BENCH_ENGINE_CPUS:-12-19}"
LCPUS="${BENCH_LOAD_CPUS:-20-23}"
ROUNDS="${BENCH_ROUNDS:-5}"
SECS="${BENCH_SECONDS:-5}"
CONNS="${BENCH_CONNECTIONS:-128}"
IDLE="${BENCH_IDLE_SECONDS:-32}"
. scripts/lib.sh
[ $# -gt 0 ] || { sed -n '2,25p' "$0"; exit 2; }

start_postgres
DB="hammerwright_allocbench_$$"
psql_c -d wrought -c "CREATE DATABASE $DB" >/dev/null
WORK="$(mktemp -d)"
PID="" SAMPLER=""
cleanup() {
  stop_pid "$PID"
  [ -z "$SAMPLER" ] || kill "$SAMPLER" 2>/dev/null || true
  docker rm -f wrought-bench-alloc-$$ >/dev/null 2>&1 || true
  psql_c -d wrought -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" >/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# A tag of its own: on a bench host `wrought-bench-loadgen` may name the
# proving ground's generator, another image. Built every time (cached: a
# moment), so a stale image of this tag is never used either.
WRK=wrought-bench-alloc-wrk
docker build -q -t "$WRK" bench/loadgen >/dev/null
cp -R examples/cms-site "$WORK/site"
rm -rf "$WORK/site/public" "$WORK/site/data"
export ENGINE_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/$DB"
export ENGINE_SECRET_KEY="allocator bench key, not a secret, 0123456789"
FIRST="${1##*[=,]}"
"$FIRST" migrate --site "$WORK/site" >/dev/null
"$FIRST" content seed --site "$WORK/site" >/dev/null
"$FIRST" build --site "$WORK/site" >/dev/null
# The second site folder renders every article per request.
cp -R "$WORK/site" "$WORK/request"
sed -i 's/^default = "publish"$/default = "request"/' "$WORK/request/site.toml"
APORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
ARTICLE="/articles/flattening-a-plane-sole/"

anon() { awk '/^RssAnon:/ {print $2}' "/proc/$PID/status"; }

# load PATH: "requests-a-second p95-microseconds" after a two-second warm-up.
load() {
  for s in 2 "$SECS"; do
    out=$(docker run --rm --name wrought-bench-alloc-$$ --network host --cpuset-cpus "$LCPUS" \
      -v "$PWD/bench/loadgen:/scripts:ro" "$WRK" \
      -t 4 -c "$CONNS" --timeout 10s -s /scripts/p95.lua -d "${s}s" "http://127.0.0.1:$APORT$1")
  done
  if printf '%s\n' "$out" | grep -q "Non-2xx"; then
    printf '%s\n' "$out" >&2
    exit 1
  fi
  printf '%s\n' "$out" | awk '/^Requests\/sec:/ {r=$2} /^p95_us:/ {p=$2} END {printf "%d %d\n", r, p}'
}

# start SITE BINARY [VAR=value ...]
start() {
  site=$1 bin=$2
  shift 2
  env "$@" taskset -c "$ECPUS" "$bin" serve --site "$WORK/$site" --port "$APORT" >"$WORK/serve.log" 2>&1 &
  PID=$!
  i=0
  until curl -fs -o /dev/null "http://127.0.0.1:$APORT$ARTICLE"; do
    i=$((i + 1)); [ "$i" -gt 200 ] && { cat "$WORK/serve.log" >&2; exit 1; }
    sleep 0.1
  done
}

measure() { # round name=[VAR=value,]PATH
  name="${2%%=*}" rest="${2#*=}"
  bin="${rest##*,}" vars=""
  [ "$rest" = "$bin" ] || vars=$(printf '%s' "${rest%,*}" | tr ',' ' ')
  # shellcheck disable=SC2086
  start request "$bin" $vars
  (
    m=0
    while a=$(awk '/^RssAnon:/ {print $2}' "/proc/$PID/status" 2>/dev/null) && [ -n "$a" ]; do
      [ "$a" -gt "$m" ] && { m=$a; echo "$m" >"$WORK/peak"; }
      sleep 0.05
    done
  ) &
  SAMPLER=$!
  render=$(load "$ARTICLE")
  search=$(load "/search/?q=WORD")
  sleep "$IDLE"
  idle=$(anon)
  kill "$SAMPLER" 2>/dev/null || true
  wait "$SAMPLER" 2>/dev/null || true
  SAMPLER=""
  stop_pid "$PID"
  # shellcheck disable=SC2086
  start site "$bin" $vars
  file=$(load "$ARTICLE")
  stop_pid "$PID"
  PID=""
  echo "$1 $name $render $search $file $(cat "$WORK/peak") $idle" | tee -a "$WORK/results"
}

echo "round name render/s p95us search/s p95us file/s p95us peak_kib idle_kib"
r=1
while [ "$r" -le "$ROUNDS" ]; do
  for b in "$@"; do measure "$r" "$b"; done
  first=$1
  shift
  set -- "$@" "$first"
  r=$((r + 1))
done
python3 - "$WORK/results" <<'PY'
import statistics, sys
cols = ["render/s", "p95us", "search/s", "p95us", "file/s", "p95us", "peak KiB", "idle KiB"]
rows = {}
for line in open(sys.argv[1]):
    f = line.split()
    rows.setdefault(f[1], []).append([int(x) for x in f[2:]])
print("\nmedian (lowest-highest)")
for name in sorted(rows):
    print(name)
    for i, c in enumerate(cols):
        v = [r[i] for r in rows[name]]
        print(f"  {c:9} {statistics.median(v):>8.0f}  ({min(v)}-{max(v)})")
PY
