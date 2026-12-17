#!/bin/sh
# The edge binary under a small flood (DECISIONS.md, "Edge binary
# foundation"). A local hammerwright-edge in front of a stand-in engine node
# (python's http.server); one client floods, and the check fails unless:
#   - the flood gets at most its burst plus the refill through, the rest 429
#     with Retry-After, and the node sees exactly the requests that passed;
#   - a quiet client is served all the while (limits are per client);
#   - a denied network and a dot-segment path never reach the node;
#   - a per-key limit holds for a client that changes address;
#   - with the node gone the edge answers at once (502/503), and stays up;
#   - --check-config accepts deploy/edge.toml and refuses a rule without
#     a fail mode;
#   - two doors sharing counts ([cluster]): a client alternating between
#     them gets about one limit through, not two; with one door killed, the
#     other's /_edge/status shows the peer lost and the closed rule divided;
#     a key file readable by others is refused;
#   - in front of two real engine nodes (`engine serve`, cms preset, on a
#     database of its own on the test PostgreSQL), the edge routes on
#     /_engine/ready and probes /_engine/alive (D049): a node draining on
#     SIGTERM shows as "alive, not ready" in /_edge/status and gets no
#     traffic; with the other node killed the edge answers 503 while the
#     draining node still answers directly (readiness routes, liveness
#     never does); once the drained node exits it shows as "down".
#
#   scripts/check-edge.sh
#
# Needs python3 and curl. The real-node part starts the test PostgreSQL
# (scripts/lib.sh; or HAMMERWRIGHT_PG_URL names a server) and builds the
# engine (cms preset) unless HAMMERWRIGHT_ENGINE names a binary.
# Ports 18480 to 18490.
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh
EDGE_PORT=18480
NODE_PORT=18481
# Two doors: HTTP, cluster UDP, and door A's status listener.
A_PORT=18482
B_PORT=18483
A_UDP=18484
B_UDP=18485
A_STATUS=18486
# Two real engine nodes, and an edge (with its status) in front of them.
RA_PORT=18487
RB_PORT=18488
R_EDGE=18489
R_STATUS=18490
for p in "$EDGE_PORT" "$NODE_PORT" "$A_PORT" "$B_PORT" "$A_STATUS" \
  "$RA_PORT" "$RB_PORT" "$R_EDGE" "$R_STATUS"; do
  require_free_port "$p"
done

cargo build -q -p engine-edge
BIN=target/debug/hammerwright-edge

WORK="target/check-edge"
rm -rf "$WORK"
mkdir -p "$WORK/www/_engine"
echo ok > "$WORK/www/_engine/ready"
echo page > "$WORK/www/index.html"

EDGE_PID=""
NODE_PID=""
A_PID=""
B_PID=""
RA_PID=""
RB_PID=""
R_EDGE_PID=""
CHECK_DBS=""
cleanup() {
  stop_pid "$EDGE_PID"
  stop_pid "$NODE_PID"
  stop_pid "$A_PID"
  stop_pid "$B_PID"
  stop_pid "$R_EDGE_PID"
  # The real nodes drain for 30 s on SIGTERM: kill them outright.
  for p in $RA_PID $RB_PID; do kill -9 "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; done
  drop_check_dbs
}
trap cleanup EXIT INT TERM
fail() { echo "check-edge: FAIL: $*" >&2; exit 1; }

# --check-config
"$BIN" --config deploy/edge.toml --check-config >/dev/null || fail "deploy/edge.toml refused"
cat > "$WORK/nofail.toml" <<EOF
[listen]
addr = "127.0.0.1:$EDGE_PORT"
[upstream]
nodes = ["127.0.0.1:$NODE_PORT"]
[[rule]]
kind = "rate_ip"
per_second = 1
burst = 1
EOF
if out=$("$BIN" --config "$WORK/nofail.toml" --check-config 2>&1); then
  fail "a rule without a fail mode was accepted"
fi
echo "$out" | grep -q "has no fail mode" || fail "unclear refusal: $out"
if "$BIN" --config "$WORK/nofail.toml" 2>/dev/null; then
  fail "the edge started on a rule without a fail mode"
fi

# The flood test's config: the flood's addresses come in X-Forwarded-For,
# believed from loopback, so one machine plays several clients.
cat > "$WORK/edge.toml" <<EOF
[listen]
addr = "127.0.0.1:$EDGE_PORT"
[forwarded]
trusted_proxies = ["127.0.0.1"]
[upstream]
nodes = ["127.0.0.1:$NODE_PORT"]
health_interval_ms = 200
eject_after = 3
eject_ms = 1000
[[rule]]
kind = "limits"
fail = "closed"
max_connections = 256
[[rule]]
kind = "sanity"
fail = "closed"
[[rule]]
kind = "ip"
fail = "closed"
deny = ["192.0.2.0/24"]
[[rule]]
kind = "rate_ip"
fail = "open"
per_second = 5
burst = 20
[[rule]]
kind = "rate_key"
fail = "open"
header = "x-api-key"
per_second = 2
burst = 5
EOF

# The stand-in node: http.server with a real listen backlog (its default of
# 5 drops connections the flood's passed requests open at once).
python3 -u - "$NODE_PORT" "$WORK/www" >"$WORK/node.log" 2>&1 <<'PY' &
import functools, http.server, sys
class Server(http.server.ThreadingHTTPServer):
    request_queue_size = 256
    daemon_threads = True
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[2])
Server(("127.0.0.1", int(sys.argv[1])), handler).serve_forever()
PY
NODE_PID=$!
"$BIN" --config "$WORK/edge.toml" >"$WORK/edge.log" 2>&1 &
EDGE_PID=$!

python3 - "$EDGE_PORT" "$WORK/node.log" <<'PY' || { tail -n 20 "$WORK/edge.log" >&2; exit 1; }
import socket, sys, threading, time, urllib.request, urllib.error

port, log = int(sys.argv[1]), sys.argv[2]
base = f"http://127.0.0.1:{port}"

def get(path="/index.html", xff="203.0.113.9", key=None):
    req = urllib.request.Request(base + path, headers={"X-Forwarded-For": xff})
    if key:
        req.add_header("X-Api-Key", key)
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, r.headers
    except urllib.error.HTTPError as e:
        return e.code, e.headers

def node_hits(marker):
    with open(log) as f:
        return sum(1 for l in f if marker in l and "/_engine/ready" not in l)

def check(cond, msg):
    if not cond:
        print(f"check-edge: FAIL: {msg}", file=sys.stderr)
        sys.exit(1)

# Wait for the edge and the node.
for _ in range(100):
    try:
        if get(xff="198.51.100.200")[0] == 200:
            break
    except OSError:
        pass
    time.sleep(0.1)
else:
    check(False, "the edge never served")

# The flood: one client, 400 requests from 20 threads.
codes, lock = [], threading.Lock()
def worker(n):
    for _ in range(n):
        c, h = get(path="/index.html?flood")
        with lock:
            codes.append((c, h.get("Retry-After")))
t0 = time.monotonic()
ts = [threading.Thread(target=worker, args=(20,)) for _ in range(20)]
for t in ts: t.start()
# A quiet client during the flood.
time.sleep(0.05)
quiet = [get(path="/index.html?quiet", xff="198.51.100.7")[0] for _ in range(3)]
for t in ts: t.join()
elapsed = time.monotonic() - t0
ok = sum(1 for c, _ in codes if c == 200)
limited = [r for c, r in codes if c == 429]
allowed = 20 + 5 * elapsed + 1
print(f"check-edge: flood {len(codes)} requests in {elapsed:.2f}s: {ok} passed "
      f"(at most {allowed:.0f}), {len(limited)} limited")
check(ok + len(limited) == len(codes), f"unexpected statuses {sorted(set(c for c, _ in codes))}")
check(20 <= ok <= allowed, f"{ok} flood requests passed, limit {allowed:.0f}")
check(all(r for r in limited), "a 429 without Retry-After")
check(quiet == [200, 200, 200], f"quiet client got {quiet}")
time.sleep(0.2)
check(node_hits("?flood") == ok, f"node saw {node_hits('?flood')} flood requests, edge passed {ok}")

# Denied network and a dot-segment path never reach the node.
check(get(path="/index.html?denied", xff="192.0.2.5")[0] == 403, "denied network served")
s = socket.create_connection(("127.0.0.1", port))
s.sendall(b"GET /a/../index.html?dots HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
status = s.recv(64).split(b" ")[1]
s.close()
check(status == b"400", f"dot segments got {status!r}")
check(node_hits("?denied") == 0 and node_hits("?dots") == 0, "a refused request reached the node")

# A per-key limit follows the key across addresses.
keyed = [get(path="/index.html?key", xff=f"198.51.100.{20 + i}", key="k1")[0] for i in range(8)]
check(keyed[:5] == [200] * 5 and 429 in keyed[5:], f"per-key limit: {keyed}")
print("check-edge: limits hold, the node saw only what passed")
PY

# The node goes away: the edge answers at once and stays up.
stop_pid "$NODE_PID"
NODE_PID=""
python3 - "$EDGE_PORT" <<'PY'
import sys, time, urllib.request, urllib.error
base = f"http://127.0.0.1:{sys.argv[1]}"
codes = []
t0 = time.monotonic()
for i in range(10):
    req = urllib.request.Request(base + "/", headers={"X-Forwarded-For": f"198.51.100.{100 + i}"})
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            codes.append(r.status)
    except urllib.error.HTTPError as e:
        codes.append(e.code)
took = time.monotonic() - t0
if any(c not in (502, 503) for c in codes) or took > 5:
    print(f"check-edge: FAIL: with the node gone: {codes} in {took:.2f}s", file=sys.stderr)
    sys.exit(1)
print(f"check-edge: node gone: {codes} in {took:.2f}s")
PY
kill -0 "$EDGE_PID" 2>/dev/null || fail "the edge exited"
stop_pid "$EDGE_PID"
EDGE_PID=""

# Two doors sharing counts: rate_ip open, rate_key closed.
door() { # name http-port udp-port peer-udp-port status-line
  cat > "$WORK/door-$1.toml" <<EOF
[listen]
addr = "127.0.0.1:$2"
$5
[forwarded]
trusted_proxies = ["127.0.0.1"]
[upstream]
nodes = ["127.0.0.1:$NODE_PORT"]
health_interval_ms = 200
[cluster]
bind = "127.0.0.1:$3"
peers = ["127.0.0.1:$4"]
key_file = "$WORK/cluster.key"
interval_ms = 20
peer_timeout_ms = 300
[[rule]]
kind = "rate_ip"
fail = "open"
per_second = 5
burst = 20
[[rule]]
kind = "rate_key"
fail = "closed"
header = "x-api-key"
per_second = 2
burst = 6
EOF
}
door a "$A_PORT" "$A_UDP" "$B_UDP" "status = \"127.0.0.1:$A_STATUS\""
door b "$B_PORT" "$B_UDP" "$A_UDP" ""
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$WORK/cluster.key"
chmod 644 "$WORK/cluster.key"
if out=$("$BIN" --config "$WORK/door-a.toml" --check-config 2>&1); then
  fail "a key file readable by others was accepted"
fi
echo "$out" | grep -q "0600" || fail "unclear key refusal: $out"
chmod 600 "$WORK/cluster.key"
"$BIN" --config "$WORK/door-a.toml" --check-config >/dev/null || fail "door a's config refused"

python3 -u - "$NODE_PORT" "$WORK/www" >>"$WORK/node.log" 2>&1 <<'PY' &
import functools, http.server, sys
class Server(http.server.ThreadingHTTPServer):
    request_queue_size = 256
    daemon_threads = True
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[2])
Server(("127.0.0.1", int(sys.argv[1])), handler).serve_forever()
PY
NODE_PID=$!
"$BIN" --config "$WORK/door-a.toml" >"$WORK/door-a.log" 2>&1 &
A_PID=$!
"$BIN" --config "$WORK/door-b.toml" >"$WORK/door-b.log" 2>&1 &
B_PID=$!

python3 - "$A_PORT" "$B_PORT" "$A_STATUS" <<'PY' || { tail -n 20 "$WORK/door-a.log" "$WORK/door-b.log" >&2; exit 1; }
import json, sys, time, urllib.request, urllib.error
a, b, st = (int(x) for x in sys.argv[1:])
def get(port, xff):
    req = urllib.request.Request(f"http://127.0.0.1:{port}/index.html?doors",
                                 headers={"X-Forwarded-For": xff})
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status
    except urllib.error.HTTPError as e:
        return e.code
def status():
    with urllib.request.urlopen(f"http://127.0.0.1:{st}/_edge/status", timeout=5) as r:
        return json.load(r)
def check(cond, msg):
    if not cond:
        print(f"check-edge: FAIL: {msg}", file=sys.stderr)
        sys.exit(1)
for _ in range(100):
    try:
        if (get(a, "198.51.100.250") == 200 and get(b, "198.51.100.250") == 200
                and status()["lost_peers"] == 0):
            break
    except OSError:
        pass
    time.sleep(0.1)
else:
    check(False, "the two doors never served and heard each other")
s = status()
check(s["doors"] == 2 and [r["mode"] for r in s["rules"]] == ["shared", "shared"], f"status: {s}")
# One client alternating between the doors, 200 requests, paced at one
# per `interval_ms` (20 ms): a steady client, not one that sends its whole
# burst at both doors within one sync round (that passes once per door by
# design; DECISIONS.md, "Rate-limit counts shared between front doors").
#
# The bound. A door admits while burst + per_second * t - (its own takes)
# - (the takes its peer has reported) >= 1, and a debit may take the level
# below zero, so nothing reported is forgotten. Hence, at the last admit,
#   ok <= burst + per_second * elapsed + (peer's takes not yet reported).
# While the peer is up (heard within peer_timeout_ms; every door sends at
# least one datagram per interval), its unreported takes are those of at
# most peer_timeout_ms + interval_ms = 320 ms. The pace (a sleep of
# `interval_ms` after each request, so never faster on catch-up) gives one
# door a request at most every 2 * 20 ms: at most 320 / 40 + 1 = 9 in that
# window. Two unshared doors would each admit one limit (2 x 40 here,
# about 4 s), well over the bound (about 40 + 9), which the check asserts.
INTERVAL_MS, PEER_TIMEOUT_MS, BURST, PER_SECOND, N = 20, 300, 20, 5, 200
t0 = time.monotonic()
codes = []
for i in range(N):
    codes.append(get(a if i % 2 == 0 else b, "203.0.113.50"))
    time.sleep(INTERVAL_MS / 1000)
elapsed = time.monotonic() - t0
ok = codes.count(200)
limit = int(BURST + PER_SECOND * elapsed)
unreported = (PEER_TIMEOUT_MS + INTERVAL_MS) // (2 * INTERVAL_MS) + 1
bound = limit + unreported
unshared = 2 * min(N // 2, limit)
s = status()
check(s["lost_peers"] == 0, f"a peer was lost during the run, the bound does not hold: {s}")
check(unshared > bound + 10, f"the check cannot tell shared from unshared: {unshared} vs {bound}")
check(ok <= bound, f"{ok} passed over two doors; one limit is {limit} (+{unreported} unreported), "
      f"two unshared doors would pass {unshared}")
check(ok >= 20, f"only {ok} passed")
print(f"check-edge: two doors let {ok} of {N} through (one limit: {limit} in {elapsed:.2f}s; bound {bound}, unshared {unshared})")
PY

stop_pid "$B_PID"
B_PID=""
python3 - "$A_STATUS" <<'PY'
import json, sys, time, urllib.request
time.sleep(0.6)
with urllib.request.urlopen(f"http://127.0.0.1:{sys.argv[1]}/_edge/status", timeout=5) as r:
    s = json.load(r)
modes = [(r["mode"], r["burst"]) for r in s["rules"]]
if s["lost_peers"] != 1 or modes != [("open", 20), ("divided", 3)] or s["cluster"]["peers"][0]["up"]:
    print(f"check-edge: FAIL: with door b gone: {s}", file=sys.stderr)
    sys.exit(1)
print(f"check-edge: door b gone: door a shows {modes}")
PY
kill -0 "$A_PID" 2>/dev/null || fail "door a exited"
stop_pid "$A_PID"
A_PID=""
stop_pid "$B_PID"
B_PID=""

# ---- In front of real engine nodes (D049) ----
E="${HAMMERWRIGHT_ENGINE:-}"
if [ -z "$E" ]; then
  echo "== building the engine (cms preset)"
  cargo build -q -p engine-cli --features cms
  E="$PWD/target/debug/engine"
fi
[ -x "$E" ] || fail "no engine binary at $E"
S="$PWD/$WORK/site"
mkdir -p "$S"
(cd examples/cms-site && tar --exclude=./public --exclude=./data --exclude='./.public*' -cf - .) |
  (cd "$S" && tar -xf -)
check_pg_ready
check_db edge
ENGINE_DATABASE_URL=$CHECK_DB_URL
ENGINE_DATABASE_MAX_CONNECTIONS=4
ENGINE_SECRET_KEY="edge check site key, not a secret, 0123456789abcdef"
# Long enough for the steps below to run while node A drains.
ENGINE_DRAIN_SECONDS=30
export ENGINE_DATABASE_URL ENGINE_DATABASE_MAX_CONNECTIONS ENGINE_SECRET_KEY ENGINE_DRAIN_SECONDS
"$E" migrate --site "$S" >/dev/null
"$E" content seed --site "$S" >/dev/null
"$E" build --site "$S" >/dev/null
"$E" serve --site "$S" --port "$RA_PORT" --no-workers >"$WORK/node-a.log" 2>&1 &
RA_PID=$!

code() { curl -s -o /dev/null -m 5 -w '%{http_code}' "$1" || true; }
# wait_for SECONDS WHAT COMMAND...: until the command succeeds.
wait_for() {
  t=$(($1 * 10))
  what=$2
  shift 2
  until "$@"; do
    t=$((t - 1))
    if [ "$t" -le 0 ]; then
      tail -n 15 "$WORK"/node-a.log "$WORK"/node-b.log "$WORK"/real-edge.log >&2 2>/dev/null || true
      fail "$what"
    fi
    sleep 0.1
  done
}
ready() { [ "$(code "http://127.0.0.1:$1/_engine/ready")" = 200 ]; }
wait_for 60 "node a never became ready" ready "$RA_PORT"
# One at a time: a node's start sets up the site's run folder.
"$E" serve --site "$S" --port "$RB_PORT" --no-workers >"$WORK/node-b.log" 2>&1 &
RB_PID=$!
wait_for 60 "node b never became ready" ready "$RB_PORT"

# The default paths: health_path /_engine/ready routes, alive_path
# /_engine/alive names a node that is up but not ready.
cat >"$WORK/real-edge.toml" <<TOML
[listen]
addr = "127.0.0.1:$R_EDGE"
status = "127.0.0.1:$R_STATUS"

[upstream]
nodes = ["127.0.0.1:$RA_PORT", "127.0.0.1:$RB_PORT"]
health_interval_ms = 200
health_timeout_ms = 1000
TOML
"$BIN" --config "$WORK/real-edge.toml" --check-config >/dev/null || fail "--check-config refused the real-node config"
"$BIN" --config "$WORK/real-edge.toml" >"$WORK/real-edge.log" 2>&1 &
R_EDGE_PID=$!

# state INDEX: node INDEX's state in /_edge/status.
state() {
  curl -s -m 5 "http://127.0.0.1:$R_STATUS/_edge/status" 2>/dev/null |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["nodes"][int(sys.argv[1])]["state"])' "$1" \
      2>/dev/null || true
}
is_state() { [ "$(state "$1")" = "$2" ]; }
# all_ok N URL: N requests, every one 200.
all_ok() {
  i=0
  while [ "$i" -lt "$1" ]; do
    c=$(code "$2")
    [ "$c" = 200 ] || fail "request $i to $2 answered $c"
    i=$((i + 1))
  done
}
wait_for 10 "the edge never named node a ready" is_state 0 ready
wait_for 10 "the edge never named node b ready" is_state 1 ready
all_ok 20 "http://127.0.0.1:$R_EDGE/"

# Node A drains: alive, not ready. The edge stops sending it traffic and
# names its state; the site keeps answering through B.
kill -TERM "$RA_PID"
wait_for 10 "the edge never named draining node a \"alive, not ready\"" is_state 0 "alive, not ready"
[ "$(code "http://127.0.0.1:$RA_PORT/_engine/alive")" = 200 ] || fail "draining node a is not alive"
[ "$(code "http://127.0.0.1:$RA_PORT/_engine/ready")" = 503 ] || fail "draining node a still says ready"
all_ok 20 "http://127.0.0.1:$R_EDGE/"

# Node B dies. A is alive and still answers pages directly, but it is not
# ready, so the edge has no node to route to: 503, never a page from A.
kill -9 "$RB_PID"
wait "$RB_PID" 2>/dev/null || true
RB_PID=""
wait_for 10 "the edge never named killed node b down" is_state 1 down
[ "$(code "http://127.0.0.1:$RA_PORT/")" = 200 ] || fail "draining node a stopped answering pages directly"
c=$(code "http://127.0.0.1:$R_EDGE/")
[ "$c" = 503 ] || fail "with no node ready the edge answered $c (it must route on readiness only)"

# A's drain ends and it exits: down.
gone() { ! kill -0 "$RA_PID" 2>/dev/null; }
wait_for 45 "drained node a never exited" gone
wait "$RA_PID" 2>/dev/null || true
RA_PID=""
wait_for 10 "the edge never named exited node a down" is_state 0 down
kill -0 "$R_EDGE_PID" 2>/dev/null || fail "the edge in front of the real nodes exited"
grep -q "alive, not ready" "$WORK/real-edge.log" || fail "the edge did not log node a's state change"
echo "check-edge: real nodes: draining node alive, not ready (no traffic); none ready: 503; exited: down"
echo "check-edge: ok"
