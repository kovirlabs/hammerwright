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
#     a fail mode.
#
#   scripts/check-edge.sh
#
# No Docker, no database. Needs python3. Ports 18480 and 18481.
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh
EDGE_PORT=18480
NODE_PORT=18481
require_free_port "$EDGE_PORT"
require_free_port "$NODE_PORT"

cargo build -q -p engine-edge
BIN=target/debug/hammerwright-edge

WORK="target/check-edge"
rm -rf "$WORK"
mkdir -p "$WORK/www/_engine"
echo ok > "$WORK/www/_engine/ready"
echo page > "$WORK/www/index.html"

EDGE_PID=""
NODE_PID=""
cleanup() {
  stop_pid "$EDGE_PID"
  stop_pid "$NODE_PID"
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
echo "check-edge: ok"
