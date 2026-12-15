#!/bin/sh
# Spec v1.1, "one engine node is killed under load; no published page
# fails, and editing resumes without manual steps" (the engine-node half;
# the primary database's half comes with failover). DECISIONS.md, "Several
# engine nodes on one database" and "Published output in generations".
#
# Two `engine serve` nodes of one site on one database, behind the shipped
# deploy/Caddyfile.nodes (both upstreams, health checks on /_engine/ready),
# the output folder shared. Under load from the loadgen container (wrk):
#   1. node A, the publish leader, is killed with SIGKILL;
#   2. an edit is published, by node B, with no manual step;
#   3. node A starts again and becomes ready;
#   4. a full build switches the output to a new generation;
#   5. node B drains on SIGTERM (readiness off, requests finished, the
#      publish lock given up at once) and A publishes the next edit.
# No published page may fail: every wrk request answered 2xx/3xx, no socket
# error. Pages the nodes render per request are counted and shown.
#
# With HAMMERWRIGHT_NODES_SLICE=1 (root, systemd, cgroup v2: the host
# workflow) the nodes run in hammerwright-sites.slice under the memory
# ceiling `engine host slice` computes for a site's units (D042), and the
# check fails if the kernel killed anything in them.
#
#     scripts/check-nodes.sh
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh

REPO="$PWD"
CADDY=wrought-test-nodes-caddy
LOAD=wrought-bench-nodes-load
DYN=wrought-bench-nodes-dyn
PA=24400
PB=24401
PORT=24480
SECONDS_LOAD="${HAMMERWRIGHT_NODES_SECONDS:-40}"
IN_SLICE="${HAMMERWRIGHT_NODES_SLICE:-}"
SLICE=hammerwright-sites.slice

fail() {
  echo "check-nodes: FAIL: $*" >&2
  exit 1
}
ok() { echo "  ok: $*"; }

# target/ is missing on a cold cache (no cargo build has run yet).
mkdir -p "$REPO/target"
WORK="$(mktemp -d "$REPO/target/check-nodes.XXXXXX")"
PIDA="" PIDB="" UNITS_RUN=""
cleanup() {
  docker rm -f "$LOAD" "$DYN" "$CADDY" >/dev/null 2>&1 || true
  stop_pid "$PIDA"
  stop_pid "$PIDB"
  for u in $UNITS_RUN; do
    systemctl stop "$u" >/dev/null 2>&1 || true
  done
  drop_check_dbs
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
docker rm -f "$LOAD" "$DYN" "$CADDY" >/dev/null 2>&1 || true
for p in $PA $PB $PORT; do require_free_port "$p"; done

# HAMMERWRIGHT_ENGINE: a binary built beforehand (as root, the host job
# doesn't run cargo).
ENGINE="${HAMMERWRIGHT_ENGINE:-}"
if [ -z "$ENGINE" ]; then
  echo "== building the engine (app preset)"
  cargo build -q -p engine-cli --features app
  ENGINE="$REPO/target/debug/engine"
fi
[ -x "$ENGINE" ] || fail "no engine binary at $ENGINE"
# A tag of its own: on a bench host `wrought-bench-loadgen` may name the
# proving ground's generator. Built every time (cached: a moment).
WRK=wrought-bench-nodes-wrk
docker build -q -t "$WRK" bench/loadgen >/dev/null

check_pg_ready
check_db nodes
export ENGINE_DATABASE_URL="$CHECK_DB_URL"
export ENGINE_DATABASE_MAX_CONNECTIONS=4
export ENGINE_SECRET_KEY="nodes check site key, not a secret, 0123456789abcdef"
export ENGINE_DRAIN_SECONDS=3

SITE="$WORK/site"
cp -r examples/cms-site "$SITE"
"$ENGINE" migrate --site "$SITE" >/dev/null
"$ENGINE" content seed --site "$SITE" >/dev/null
"$ENGINE" build --site "$SITE" >/dev/null
[ -L "$SITE/public" ] || fail "the output folder is not a generation link"
ok "the build is generation $(readlink "$SITE/public")"

CEILING=""
if [ -n "$IN_SLICE" ]; then
  [ "$(id -u)" = 0 ] || fail "HAMMERWRIGHT_NODES_SLICE needs root"
  [ -d /run/systemd/system ] || fail "HAMMERWRIGHT_NODES_SLICE needs systemd"
  "$ENGINE" host slice --write "$WORK/units" >/dev/null
  conf="$WORK/units/hammerwright-site@.service.d/50-ceiling.conf"
  CEILING="$(sed -n 's/^\(Memory[A-Za-z]*=[0-9A-Z]*\)$/-p \1/p' "$conf" | tr '\n' ' ')"
  [ -n "$CEILING" ] || fail "no ceiling in $conf"
  ok "nodes run in $SLICE with a site's ceiling: $CEILING"
fi

# start_node NAME PORT: sets STARTED to the pid.
start_node() {
  log="$WORK/$1.log"
  if [ -n "$IN_SLICE" ]; then
    unit="hammerwright-node-$1-$(date +%s%N)"
    UNITS_RUN="$UNITS_RUN $unit.scope"
    # The scope runs the engine in this process (same pid, same
    # environment), placed in the slice under a site's ceiling.
    # shellcheck disable=SC2086
    systemd-run -q --scope --collect --unit="$unit" --slice="$SLICE" $CEILING \
      -p OOMPolicy=continue \
      "$ENGINE" serve --site "$SITE" --port "$2" >>"$log" 2>&1 &
  else
    "$ENGINE" serve --site "$SITE" --port "$2" >>"$log" 2>&1 &
  fi
  STARTED=$!
}
wait_for() {
  what="$1"
  shift
  i=0
  until "$@"; do
    i=$((i + 1))
    [ "$i" -le 150 ] || fail "timed out waiting for $what"
    sleep 0.2
  done
}
ready() { [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$1/_engine/ready")" = 200 ]; }
leads() { grep -q "Publish lock taken" "$WORK/$1.log"; }
published() { cat "$SITE/public/index.html" "$SITE/public/articles/index.html" 2>/dev/null | grep -q "$1"; }
edit() { "$ENGINE" content set article 1 --site "$SITE" --set "title=$1" >/dev/null; }
oom_kills() {
  cg="$(systemctl show -P ControlGroup "$1" 2>/dev/null)" || return 0
  [ -n "$cg" ] && [ -f "/sys/fs/cgroup$cg/memory.events" ] || return 0
  awk '$1 == "oom_kill" { print $2 }' "/sys/fs/cgroup$cg/memory.events"
}
check_ceiling() {
  for u in $UNITS_RUN; do
    k="$(oom_kills "$u")"
    [ "${k:-0}" = 0 ] || fail "the kernel killed $k process(es) in $u (D042 ceiling)"
  done
}

echo "== node A, then node B"
start_node a $PA
PIDA=$STARTED
wait_for "node A to be ready" ready $PA
wait_for "node A to take the publish lock" leads a
start_node b $PB
PIDB=$STARTED
wait_for "node B to be ready" ready $PB
ok "both nodes ready; A leads"

echo "== Caddy in front (deploy/Caddyfile.nodes)"
docker run -d --name "$CADDY" --network host \
  -e NODES_LISTEN=":$PORT" -e SITE_ROOT="$SITE/public" \
  -e ENGINE_NODES="127.0.0.1:$PA 127.0.0.1:$PB" \
  -v "$REPO/deploy/Caddyfile.nodes:/etc/caddy/Caddyfile:ro" \
  -v "$SITE:$SITE:ro" caddy:2.10-alpine >/dev/null
wait_for "Caddy" sh -c "curl -sf -o /dev/null http://127.0.0.1:$PORT/"

cat >"$WORK/pages.lua" <<'EOF'
local paths = {"/", "/articles/", "/topics/", "/colophon/", "/articles/feed.xml"}
local i = 0
request = function()
  i = i + 1
  return wrk.format("GET", paths[(i % #paths) + 1])
end
EOF
echo "== load for ${SECONDS_LOAD} s: published pages, and /search/ (rendered per request)"
docker run -d --name "$LOAD" --network host -v "$WORK/pages.lua:/pages.lua:ro" \
  "$WRK" -t2 -c16 "-d${SECONDS_LOAD}s" --timeout 5s -s /pages.lua \
  "http://127.0.0.1:$PORT" >/dev/null
docker run -d --name "$DYN" --network host \
  "$WRK" -t1 -c4 "-d${SECONDS_LOAD}s" --timeout 5s \
  "http://127.0.0.1:$PORT/search/?q=iron" >/dev/null
sleep 5

echo "== SIGKILL node A (the leader)"
kill -9 "$PIDA"
wait "$PIDA" 2>/dev/null || true
PIDA=""
t0=$(date +%s)
wait_for "node B to take the publish lock" leads b
edit "Published after node A died"
wait_for "node B to publish the edit" published "Published after node A died"
ok "B leads and published an edit $(($(date +%s) - t0)) s after the kill"

echo "== node A again"
start_node a $PA
PIDA=$STARTED
wait_for "node A to be ready again" ready $PA
ok "A is back and ready (a follower)"

echo "== a full build switches the generation under load"
before="$(readlink "$SITE/public")"
"$ENGINE" build --site "$SITE" >/dev/null
after="$(readlink "$SITE/public")"
[ "$before" != "$after" ] || fail "the build did not switch the generation"
ok "output moved from $before to $after"

echo "== SIGTERM node B (drains, gives up the lock)"
kill -TERM "$PIDB"
wait_for "B's readiness to fail while it drains" sh -c "! curl -sf -o /dev/null http://127.0.0.1:$PB/_engine/ready"
wait_for "node A to take the publish lock" leads a
edit "Published while node B drained"
wait_for "node A to publish the edit" published "Published while node B drained"
wait "$PIDB" 2>/dev/null || true
PIDB=""
ok "A leads again and published while B drained"

[ -z "$IN_SLICE" ] || check_ceiling

echo "== results"
docker wait "$LOAD" "$DYN" >/dev/null
docker logs "$LOAD" >"$WORK/load.txt" 2>&1
docker logs "$DYN" >"$WORK/dyn.txt" 2>&1
grep -E "requests in|Non-2xx|Socket errors|Latency " "$WORK/load.txt" | sed 's/^/  published: /'
grep -E "requests in|Non-2xx|Socket errors" "$WORK/dyn.txt" | sed 's/^/  per request: /' || true
grep -q "requests in" "$WORK/load.txt" || fail "the load did not run: $(tail -n 5 "$WORK/load.txt")"
if grep -qE "Non-2xx|Socket errors" "$WORK/load.txt"; then
  fail "a published page failed under the node kill"
fi
ok "no published page failed"
[ -z "$IN_SLICE" ] || ok "no process killed under the D042 ceiling"
echo "check-nodes: all checks passed"
