#!/bin/sh
# Spec v1.1, "one engine node and then the primary database are killed
# under load; no published page fails, and editing resumes without manual
# steps" (both halves). DECISIONS.md, "Several engine nodes on one
# database", "Published output in generations" and "Database resilience".
#
# Two `engine serve` nodes of one site, behind the shipped
# deploy/Caddyfile.nodes (both upstreams, health checks on /_engine/ready),
# the output folder shared, on a PostgreSQL primary and a streaming replica
# of it (`pg_basebackup -R`, containers of this check's own) named together
# in a multi-host url with target_session_attrs=read-write. Under load from
# the loadgen container (wrk), every edit saved by a signed-in editor
# through the admin of one node:
#   1. node A, the publish leader, is killed with SIGKILL;
#   2. an edit through node B is published, by B, with no manual step;
#   3. node A starts again and becomes ready;
#   4. a full build switches the output to a new generation;
#   5. node B drains on SIGTERM (readiness off, requests finished, the
#      publish lock given up at once) and A publishes the next edit;
#   6. node B starts again; the primary is killed with SIGKILL and the
#      replica promoted (`pg_ctl promote`, the failover manager's step);
#      both nodes answer /_engine/alive throughout, come back ready on
#      /_engine/ready, the publish lock is taken again on the new primary,
#      and an edit through node B is published, with no step on the nodes.
# No published page may fail: every wrk request answered 2xx/3xx, no socket
# error, and the load still running when the drill ends. Pages the nodes
# render per request are counted and shown (they may answer 503 for a few
# seconds while the database switches).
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
PG1=wrought-bench-nodes-pg1
PG2=wrought-bench-nodes-pg2
NET=wrought-bench-nodes-net
PG_IMAGE=postgres:17
PA=24400
PB=24401
PORT=24480
DB1=24432
DB2=24433
SECONDS_LOAD="${HAMMERWRIGHT_NODES_SECONDS:-90}"
IN_SLICE="${HAMMERWRIGHT_NODES_SLICE:-}"
SLICE=hammerwright-sites.slice

fail() {
  echo "check-nodes: FAIL: $*" >&2
  exit 1
}
ok() { echo "  ok: $*"; }
# wait_for WHAT CMD...: until CMD succeeds, for at most 30 s.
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

# target/ is missing on a cold cache (no cargo build has run yet).
mkdir -p "$REPO/target"
WORK="$(mktemp -d "$REPO/target/check-nodes.XXXXXX")"
PIDA="" PIDB="" UNITS_RUN="" WATCH=""
remove_containers() {
  docker rm -f -v "$LOAD" "$DYN" "$CADDY" "$PG1" "$PG2" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
}
# The nodes' and containers' logs of the last run stay in $LOGS (the host
# workflow prints them when the check fails).
LOGS="$REPO/target/check-nodes-logs"
keep_logs() {
  rm -rf "$LOGS"
  mkdir -p "$LOGS"
  for f in a.log b.log load.txt dyn.txt alive.txt; do
    [ ! -f "$WORK/$f" ] || cp "$WORK/$f" "$LOGS/"
  done
  for c in "$CADDY" "$PG1" "$PG2" "$LOAD" "$DYN"; do
    docker logs "$c" >"$LOGS/$c.log" 2>&1 || rm -f "$LOGS/$c.log"
  done
  # As root (the host workflow), leave them to the checkout's owner.
  [ "$(id -u)" != 0 ] || chown -R "$(stat -c %u:%g "$REPO")" "$LOGS" 2>/dev/null || true
}
cleanup() {
  [ -z "$WATCH" ] || kill "$WATCH" 2>/dev/null || true
  keep_logs
  stop_pid "$PIDA"
  stop_pid "$PIDB"
  for u in $UNITS_RUN; do
    systemctl stop "$u" >/dev/null 2>&1 || true
  done
  remove_containers
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
remove_containers
for p in $PA $PB $PORT $DB1 $DB2; do require_free_port "$p"; done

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

# pg NAME SQL: one value from a query in a database container.
pg() { docker exec "$1" psql -U postgres -d hammerwright -tAqc "$2" 2>/dev/null; }
echo "== a primary and a streaming replica ($PG_IMAGE)"
docker network create "$NET" >/dev/null
docker run -d --name "$PG1" --network "$NET" -p "127.0.0.1:$DB1:5432" \
  -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=hammerwright "$PG_IMAGE" \
  -c wal_level=replica -c max_wal_senders=4 -c fsync=off >/dev/null
# The image's initdb step runs a temporary server first (Unix socket only);
# the real one starts after "init process complete".
wait_for "the primary to start" sh -c \
  "docker logs $PG1 2>&1 | grep -q 'init process complete' && docker exec $PG1 pg_isready -q -h 127.0.0.1"
docker exec "$PG1" sh -c 'echo "host replication all all trust" >>"$PGDATA/pg_hba.conf"'
pg "$PG1" "SELECT pg_reload_conf()" >/dev/null
docker run -d --name "$PG2" --network "$NET" -p "127.0.0.1:$DB2:5432" \
  --user postgres --entrypoint sh "$PG_IMAGE" -c \
  "until pg_basebackup -h $PG1 -U postgres -D /tmp/standby -R -X stream -c fast; do \
   rm -rf /tmp/standby; sleep 1; done; chmod 700 /tmp/standby; \
   exec postgres -D /tmp/standby -c hot_standby=on -c fsync=off" >/dev/null
wait_for "the replica to stream" sh -c "[ \"\$(docker exec $PG2 psql -U postgres -d hammerwright -tAqc 'SELECT pg_is_in_recovery()' 2>/dev/null)\" = t ]"
ok "the replica streams from the primary"
export ENGINE_DATABASE_URL="postgres://postgres@127.0.0.1:$DB1,127.0.0.1:$DB2/hammerwright?target_session_attrs=read-write"
# The accounts in a database of their own on the same pair, as a new site has.
export ENGINE_DATABASE_USERS_URL="postgres://postgres@127.0.0.1:$DB1,127.0.0.1:$DB2/hammerwright_users?target_session_attrs=read-write"
pg "$PG1" "CREATE DATABASE hammerwright_users" >/dev/null
export ENGINE_DATABASE_MAX_CONNECTIONS=4
export ENGINE_SECRET_KEY="nodes check site key, not a secret, 0123456789abcdef"
export ENGINE_DRAIN_SECONDS=3

SITE="$WORK/site"
cp -r examples/cms-site "$SITE"
"$ENGINE" migrate --site "$SITE" >/dev/null
"$ENGINE" content seed --site "$SITE" >/dev/null
# The edits are saved by a signed-in editor through a node's admin, as a
# person would; password sign-in is on for the check.
PW="nodes check editor password, long enough"
printf '%s\n' "$PW" | "$ENGINE" user create --site "$SITE" --email ed@example.org --role editor \
  --password-stdin >/dev/null
"$ENGINE" user passwords --site "$SITE" on --accept-risk >/dev/null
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
ready() { [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$1/_engine/ready")" = 200 ]; }
alive() { [ "$(curl -s -o /dev/null -m 2 -w '%{http_code}' "http://127.0.0.1:$1/_engine/alive")" = 200 ]; }
leads() { grep -q "Publish lock taken" "$WORK/$1.log"; }
# taken: how often the publish lock was taken, by both nodes so far.
taken() { cat "$WORK/a.log" "$WORK/b.log" 2>/dev/null | grep -c "Publish lock taken" || true; }
# lock_taken_after N: the lock was taken again since the count was N.
lock_taken_after() { [ "$(taken)" -gt "$1" ]; }
published() { cat "$SITE/public/index.html" "$SITE/public/articles/index.html" 2>/dev/null | grep -q "$1"; }
JAR="$WORK/jar"
csrf() { sed -n 's/.*name="_csrf" value="\([^"]*\)".*/\1/p' | head -1; }
# sign_in PORT: the editor signs in through that node (the session is in
# the database, so it holds on every node).
sign_in() {
  t="$(curl -s -c "$JAR" "http://127.0.0.1:$1/account/login/" | csrf)"
  curl -s -o /dev/null -b "$JAR" -c "$JAR" --data-urlencode "_csrf=$t" \
    --data-urlencode "email=ed@example.org" --data-urlencode "password=$PW" \
    --data-urlencode "next=/admin/" "http://127.0.0.1:$1/account/login/"
  [ -n "$(curl -s -b "$JAR" "http://127.0.0.1:$1/admin/content/article/1/" | csrf)" ] ||
    fail "the editor could not sign in through port $1"
}
# edit PORT TITLE: the editor saves and publishes article 1's title through that node's
# admin (the form's version, only the title sent; other fields are kept).
edit() {
  f="$(curl -s -b "$JAR" -c "$JAR" "http://127.0.0.1:$1/admin/content/article/1/")"
  t="$(printf '%s' "$f" | csrf)"
  v="$(printf '%s' "$f" | sed -n 's/.*name="_version" value="\([0-9]*\)".*/\1/p' | head -1)"
  [ -n "$t" ] && [ -n "$v" ] || fail "no edit form for article 1 through port $1"
  code="$(curl -s -o "$WORK/save.html" -w '%{http_code}' -b "$JAR" -c "$JAR" \
    --data-urlencode "_csrf=$t" --data-urlencode "_version=$v" --data-urlencode "title=$2" \
    --data-urlencode "_action=save_publish" \
    "http://127.0.0.1:$1/admin/content/article/1/")"
  case "$code" in
  2?? | 30?) ;;
  *) fail "saving through port $1 answered $code: $(grep -o '<p[^>]*class="[^"]*error[^"]*"[^>]*>[^<]*' "$WORK/save.html" | head -3)" ;;
  esac
}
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
sign_in $PB
ok "both nodes ready; A leads; the editor is signed in through B"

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
edit $PB "Published after node A died"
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
edit $PA "Published while node B drained"
wait_for "node A to publish the edit" published "Published while node B drained"
wait "$PIDB" 2>/dev/null || true
PIDB=""
ok "A leads again and published while B drained"

echo "== node B again"
start_node b $PB
PIDB=$STARTED
wait_for "node B to be ready again" ready $PB
ok "B is back and ready (a follower)"

echo "== SIGKILL the primary database, promote the replica"
# Liveness never depends on the database (D049): both nodes must answer
# /_engine/alive every time it is asked, from the kill until the end.
: >"$WORK/alive.txt"
(
  while :; do
    for p in $PA $PB; do alive "$p" || echo "$p $(date +%T.%N)" >>"$WORK/alive.txt"; done
    sleep 0.2
  done
) &
WATCH=$!
n="$(taken)"
docker kill "$PG1" >/dev/null
t0=$(date +%s)
# What Patroni or the operator does; nothing is done on the nodes.
docker exec --user postgres "$PG2" pg_ctl promote -D /tmp/standby >/dev/null
wait_for "the replica to take writes" sh -c "[ \"\$(docker exec $PG2 psql -U postgres -d hammerwright -tAqc 'SELECT pg_is_in_recovery()' 2>/dev/null)\" = f ]"
ok "the replica was promoted $(($(date +%s) - t0)) s after the kill"
wait_for "node A to be ready on the new primary" ready $PA
wait_for "node B to be ready on the new primary" ready $PB
wait_for "the publish lock to be taken on the new primary" lock_taken_after "$n"
edit $PB "Published after the primary died"
wait_for "the edit to be published on the new primary" published "Published after the primary died"
[ "$(pg "$PG2" "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted")" -ge 1 ] ||
  fail "no advisory lock held on the new primary"
ok "both ready, the lock taken again and an edit through B published $(($(date +%s) - t0)) s after the kill"
kill "$WATCH" 2>/dev/null || true
wait "$WATCH" 2>/dev/null || true
WATCH=""
[ ! -s "$WORK/alive.txt" ] || fail "/_engine/alive failed during the failover: $(head -n 5 "$WORK/alive.txt")"
ok "/_engine/alive answered on both nodes throughout"
grep -h "the primary is now" "$WORK/a.log" "$WORK/b.log" | head -n 2 | sed 's/^/  log: /'
docker inspect -f '{{.State.Running}}' "$LOAD" | grep -qx true ||
  fail "the load ended before the drill did; raise HAMMERWRIGHT_NODES_SECONDS (now $SECONDS_LOAD)"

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
