#!/usr/bin/env python3
"""The control room's acceptance (spec v0.9, "The control room: the
capsule"), driven by scripts/check-control-room.sh against a running
`engine serve`. Standard library only.

  flood    while the public site is flooded past capacity (wrk through
           relay.py, so the flood comes from 127.0.0.3, an address of its
           own) and two compartments are failing (fault injection), an
           operator signs in within 5 s, switches the site to
           published-files-only, blocks the flood's source and brings the
           compartments back. Every step is timed.
  dbdown   with the database stopped, a break-glass link signs in, the
           panel answers from memory, a lever is pulled (and recorded on
           the host), `engine control status` answers; once the database is
           back the host's record is replayed into the audit log.
"""

import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

ENV = os.environ
ENGINE = ENV["ENGINE"]
SITE = ENV["SITE"]
PUBLIC = ENV["PUBLIC"]  # http://127.0.0.1:PORT
CONTROL = ENV["CONTROL"]  # http://127.0.0.1:PORT
EMAIL = ENV["OPERATOR_EMAIL"]
KEY = ENV["OPERATOR_KEY"]  # the operator's software passkey (engine control softkey)
SIGN_IN_BUDGET = float(ENV.get("SIGN_IN_BUDGET_S", "5"))
LEVER_BUDGET = float(ENV.get("LEVER_BUDGET_S", "5"))


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


class Browser:
    """Cookies by hand: the site's cookies are `__Host-` and `Secure`,
    which http.cookiejar would not send over plain http."""

    def __init__(self, base):
        self.base = base
        self.cookies = {}

    def req(self, method, path, form=None, timeout=10):
        data = None
        headers = {}
        if form is not None:
            data = urllib.parse.urlencode(form).encode()
            headers["Content-Type"] = "application/x-www-form-urlencoded"
        if self.cookies:
            headers["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.cookies.items())
        r = urllib.request.Request(self.base + path, data=data, headers=headers, method=method)
        try:
            resp = OPENER.open(r, timeout=timeout)
        except urllib.error.HTTPError as e:
            resp = e
        for h in resp.headers.get_all("Set-Cookie") or []:
            kv = h.split(";", 1)[0]
            k, _, v = kv.partition("=")
            if v and "Max-Age=0" not in h:
                self.cookies[k.strip()] = v.strip()
            else:
                self.cookies.pop(k.strip(), None)
        body = resp.read().decode("utf-8", "replace")
        return resp.status, resp.headers, body

    def get(self, path, timeout=10):
        return self.req("GET", path, timeout=timeout)

    def post(self, path, form, timeout=10):
        return self.req("POST", path, form, timeout=timeout)


def csrf(body):
    m = re.search(r'name="_csrf" value="([^"]+)"', body)
    if not m:
        fail("no CSRF token on the page")
    return m.group(1)


def fail(msg):
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def check(cond, msg):
    if not cond:
        fail(msg)


def engine(*args):
    r = subprocess.run([ENGINE, *args, "--site", SITE], capture_output=True, text=True, timeout=60)
    return r.returncode, r.stdout + r.stderr


def readings(b):
    s, _, body = b.get("/admin/control/readings.json")
    check(s == 200, f"readings.json: {s}")
    return json.loads(body)


def public_get(path, timeout=10):
    t = time.monotonic()
    try:
        with urllib.request.urlopen(PUBLIC + path, timeout=timeout) as r:
            r.read()
            s = r.status
    except urllib.error.HTTPError as e:
        s = e.code
    except Exception:
        s = 0
    return s, time.monotonic() - t


def passkey(options):
    """The operator's software passkey answering `options` (the JSON a
    browser would hand to navigator.credentials.get)."""
    r = subprocess.run(
        [ENGINE, "control", "--site", SITE, "softkey", "sign", KEY],
        input=options, capture_output=True, text=True, timeout=30,
    )
    check(r.returncode == 0, f"softkey sign: {r.stdout}{r.stderr}")
    return r.stdout.strip()


def options(b, token, purpose):
    """The control room's own passkey challenge (`control` for its door,
    `confirm` for a lever's re-check)."""
    return b.post("/admin/control/passkey/", {"_csrf": token, "purpose": purpose})


def sign_in(b):
    """The door: a fresh passkey assertion answering its own challenge."""
    s, _, body = b.get("/admin/control/login/")
    check(s == 200, f"sign-in page: {s}")
    token = csrf(body)
    s, _, opts = options(b, token, "control")
    if s != 200:
        return s, opts
    s, h, body = b.post("/admin/control/login/", {"_csrf": token, "credential": passkey(opts)})
    return s, body


def reassert(b):
    """A lever's re-check: a fresh `confirm` challenge, signed."""
    s, _, body = b.get("/admin/control/")
    check(s == 200, f"panel: {s}")
    s, _, opts = options(b, csrf(body), "confirm")
    check(s == 200, f"confirm options: {s} {opts[:300]}")
    return passkey(opts)


def lever(b, fields, confirm):
    s, _, body = b.get("/admin/control/")
    check(s == 200, f"panel: {s}")
    form = {"_csrf": csrf(body), "go": "apply", "confirm": confirm, **fields}
    s, h, body = b.post("/admin/control/lever/", form)
    loc = h.get("Location", "")
    check(s == 303 and "error=" not in loc, f"lever {fields}: {s} {loc} {body[:300]}")
    return urllib.parse.unquote_plus(loc.split("notice=", 1)[-1])


def timed(label, budget, f):
    t = time.monotonic()
    out = f()
    dt = time.monotonic() - t
    print(f"  {label}: {dt:.2f} s (budget {budget:.0f} s)")
    check(dt <= budget, f"{label} took {dt:.2f} s, over {budget} s")
    return out, dt


def flood():
    faults = ENV.get("FAULTS", "search:panic,api:panic").split(",")
    source = ENV["FLOOD_SOURCE"]
    print("== spec box 1: flooded, two compartments failing")
    # Two compartments fail (the fault-injection hooks, over the control
    # socket of this debug build).
    for f in faults:
        c, fault = f.split(":")
        code, out = engine("control", "fault", c, fault)
        check(code == 0, f"injecting {f}: {out}")
    for _ in range(8):
        public_get("/search/?q=iron")
        public_get("/api/v1/")
    # The flood is running (started by the shell script): past capacity
    # means a standing queue, so the engine sheds (or requests wait long).
    time.sleep(3)
    probes = [public_get(f"/articles/flattening-a-plane-sole/?probe={i}", 30)[1] for i in range(3)]
    print(f"  a page rendered per request under the flood: {max(probes) * 1000:.0f} ms (slowest of 3)")

    op = Browser(CONTROL)
    (s, body), t_sign = timed("operator signs in (control listener)", SIGN_IN_BUDGET, lambda: sign_in(op))
    check(s == 303, f"sign-in: {s} {body[:300]}")
    s, _, body = op.get("/admin/control/")
    check(s == 200 and "Compartments" in body, "the panel after sign-in")
    r = readings(op)
    states = {c: r["l"].get(c) for c in ("search", "api")}
    print(f"  compartments: {states}; shedding {r['r']['shed']}; {r['r']['g.rps']}")
    check(all(v == "degraded" for v in states.values()), f"two compartments failing: {states}")
    overloaded = r["m"].get("shed", 0) >= 1 or max(probes) >= 0.25
    print(f"  past capacity: shedding level {r['m'].get('shed')}, slowest probe {max(probes) * 1000:.0f} ms")
    check(overloaded, "the flood did not overload the engine (no shedding, probes fast)")

    _, t_files = timed(
        "switch to published-files-only",
        LEVER_BUDGET,
        lambda: lever(op, {"lever": "mode", "mode": "files-only"}, reassert(op)),
    )
    s, _ = public_get("/search/?q=iron")
    check(s == 404, f"files-only: a request page answered {s}")
    s, _ = public_get("/about/")
    check(s == 200, f"files-only: a published page answered {s}")

    before = readings(op)["r"]["turned"]
    _, t_block = timed(
        f"block the flood's source ({source})",
        LEVER_BUDGET,
        lambda: lever(op, {"lever": "block", "net": source}, reassert(op)),
    )
    time.sleep(1.5)
    after = readings(op)["r"]["turned"]
    blocked = int(after.split(" ")[0])
    print(f"  turned away: {before} -> {after}")
    check(blocked > int(before.split(" ")[0]), "the flood is not being blocked")
    s, _ = public_get("/about/")
    check(s == 200, f"another address after the block: {s}")

    # The cause is fixed (the faults removed); the operator brings both
    # compartments back at once instead of waiting for the breakers' trials.
    for f in faults:
        engine("control", "fault", f.split(":")[0], "clear")

    def bring_back():
        for f in faults:
            lever(op, {"lever": "bring-back", "compartment": f.split(":")[0]}, "")
        return readings(op)

    r, t_back = timed("bring the two compartments back", LEVER_BUDGET, bring_back)
    states = {f.split(":")[0]: r["l"].get(f.split(":")[0]) for f in faults}
    check(all(v == "up" for v in states.values()), f"compartments back: {states}")
    total = t_sign + t_files + t_block + t_back
    print(f"  all four steps: {total:.2f} s")
    # Leave the site as it was for the next part.
    lever(op, {"lever": "mode", "mode": "normal"}, "")
    lever(op, {"lever": "unblock", "net": source}, "")
    print("spec box 1: PASS")


def dbdown():
    print("== spec box 2: break-glass with the database stopped")
    # The engine has noticed (its health says degraded).
    t0 = time.monotonic()
    while True:
        try:
            with urllib.request.urlopen(PUBLIC + "/_engine/health?check", timeout=5) as r:
                st = json.loads(r.read())["status"]
        except urllib.error.HTTPError as e:
            st = json.loads(e.read() or b"{}").get("status", "?")
        except Exception:
            st = "?"
        if st == "degraded":
            break
        check(time.monotonic() - t0 < 60, "the engine did not notice the database stop")
        time.sleep(0.5)
    print(f"  the engine sees the database down ({time.monotonic() - t0:.1f} s)")
    # A passkey cannot be checked now: neither a challenge nor an answer.
    b = Browser(CONTROL)
    s, body = sign_in(b)
    check(s != 303, "a passkey sign-in worked with the database down?")
    check("break-glass" in body, "the passkey options should point to break-glass")
    s, _, page = b.get("/admin/control/login/")
    stale = json.dumps({"publicKey": {"challenge": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                                      "rpId": "unused", "allowCredentials": []}})
    s, _, body = b.post("/admin/control/login/", {"_csrf": csrf(page), "credential": passkey(stale)})
    check(s != 303, "a passkey answer signed in with the database down?")
    check("break-glass" in body, "the sign-in page should point to break-glass")
    # Break-glass from the shell.
    code, out = engine("admin", "break-glass")
    check(code == 0, f"engine admin break-glass: {out}")
    link = re.search(r"(http://\S+/admin/control/break-glass/\?token=\S+)", out).group(1)
    confirm = re.search(r"Confirmation code[^:]*: (\d{8})", out).group(1)
    path = link.split("://", 1)[1]
    path = path[path.index("/"):]
    t = time.monotonic()
    s, _, body = b.get(path)
    check(s == 200, f"break-glass page: {s}")
    s, h, body = b.post("/admin/control/break-glass/", {"_csrf": csrf(body), "token": re.search(r'name="token" value="([^"]+)"', body).group(1)})
    check(s == 303, f"break-glass sign-in: {s} {body[:300]}")
    s, _, body = b.get("/admin/control/")
    dt = time.monotonic() - t
    check(s == 200, f"panel with the database down: {s}")
    r = readings(b)
    print(f"  break-glass sign-in and panel: {dt:.2f} s; database reading: {r['r']['db.state']}")
    check(r["r"]["db.state"].startswith("down"), "the panel should show the database down")
    # A second use of the same link is refused.
    b2 = Browser(CONTROL)
    s, _, body = b2.get(path)
    s, _, _ = b2.post("/admin/control/break-glass/", {"_csrf": csrf(body), "token": re.search(r'name="token" value="([^"]+)"', body).group(1)})
    check(s == 403, f"a second use of the link: {s}")
    # A dangerous lever, confirmed with the code; recorded on the host.
    lever(b, {"lever": "shed", "level": "1"}, confirm)
    check(os.path.exists(os.path.join(SITE, ".engine/control-audit.jsonl")), "no host record of the lever")
    lever(b, {"lever": "shed", "level": "0"}, "")
    code, out = engine("control", "status")
    check(code == 0 and "database: down" in out, f"engine control status: {out}")
    print("  engine control status answers with the database down")
    print("spec box 2: PASS")


def replayed():
    print("== the host's record is replayed once the database is back")
    t0 = time.monotonic()
    path = os.path.join(SITE, ".engine/control-audit.jsonl")
    while os.path.exists(path) or os.path.exists(path + ".replaying"):
        check(time.monotonic() - t0 < 90, "the host's audit record was not replayed")
        time.sleep(1)
    print(f"  replayed in {time.monotonic() - t0:.1f} s")


if __name__ == "__main__":
    {"flood": flood, "dbdown": dbdown, "replayed": replayed}[sys.argv[1]]()
