#!/usr/bin/env python3
"""The control room's acceptance (spec v0.9, "The control room: the
capsule"; D010, D026), driven by scripts/check-control-room.sh against a
running `engine serve` and the control room (`engine control-room serve`,
the capsule) on its loopback door. Standard library only.

  enrol    the operator registers a software passkey through the setup
           link `engine control-room operator add` printed (the room's own
           store, never the site's).
  flood    while the public site is flooded past capacity (wrk through
           relay.py, so the flood comes from 127.0.0.3, an address of its
           own) and two compartments are failing (fault injection), the
           operator signs in to the room within 5 s, switches the site to
           published-files-only, blocks the flood's source and brings the
           compartments back. Every step is timed; every cutting lever
           opens the site's preview and is re-checked with a fresh passkey.
  dbdown   with the site's database stopped, the room still signs in with
           a passkey (its own store); a break-glass link from the host's
           shell signs in once, the panel answers from the site's memory, a
           lever is pulled with the printed code (and recorded on the
           site's host), `engine control status` answers; once the database
           is back the host's record is replayed into the audit log.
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
SITE_NAME = ENV["SITE_NAME"]  # the site's name in the room
ROOM_STATE = ENV["ROOM_STATE"]  # the room's state folder
PUBLIC = ENV["PUBLIC"]  # http://127.0.0.1:PORT
CONTROL = ENV["CONTROL"]  # http://127.0.0.1:PORT, the room's loopback door
ORIGIN = ENV["CONTROL_ORIGIN"]  # http://localhost:PORT, the room's origin
KEY = ENV["OPERATOR_KEY"]  # the operator's software passkey (engine control softkey)
SIGN_IN_BUDGET = float(ENV.get("SIGN_IN_BUDGET_S", "5"))
LEVER_BUDGET = float(ENV.get("LEVER_BUDGET_S", "5"))
PANEL = f"/site/{SITE_NAME}/"


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


class Browser:
    """Cookies by hand, and the room's Origin on every post (the room
    refuses posts from anywhere else)."""

    def __init__(self, base):
        self.base = base
        self.cookies = {}

    def req(self, method, path, form=None, timeout=10):
        data = None
        headers = {}
        if form is not None:
            data = urllib.parse.urlencode(form).encode()
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            headers["Origin"] = ORIGIN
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


def fail(msg):
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def check(cond, msg):
    if not cond:
        fail(msg)


def engine(*args):
    r = subprocess.run([ENGINE, *args, "--site", SITE], capture_output=True, text=True, timeout=60)
    return r.returncode, r.stdout + r.stderr


def room(*args):
    r = subprocess.run([ENGINE, "control-room", "--state", ROOM_STATE, *args],
                       capture_output=True, text=True, timeout=60)
    return r.returncode, r.stdout + r.stderr


def text(html):
    return re.sub(r"\s+", " ", re.sub(r"<[^>]+>", "", html)).strip()


def readings(b):
    """The site's panel in the room, read as an operator reads it."""
    s, _, body = b.get(PANEL)
    check(s == 200 and "Compartments" in body, f"the panel: {s} {text(body)[:300]}")

    def dd(dt):
        m = re.search(r"<dt[^>]*>" + re.escape(dt) + r"</dt><dd>(.*?)</dd>", body)
        check(m, f"no {dt!r} on the panel")
        return m.group(1)

    shed = dd("Shedding")
    level = re.search(r'<meter [^>]*value="([\d.]+)"', shed)
    comps = {
        m.group(1): text(m.group(2))
        for m in re.finditer(r"<small>\((\w+), priority [^)]*\)</small>: <span class=\"\w+\">(.*?)</span>", body)
    }
    return {
        "compartments": comps,
        "shed": float(level.group(1)) if level else 0.0,
        "shed_text": text(shed),
        "turned": text(dd("Turned away so far")),
        "db": text(dd("Database")),
        "mode": text(dd("Mode")),
    }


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


def softkey(verb, options, *args):
    """The operator's software passkey (fault-injection debug builds only)
    answering `options` (the JSON a browser would hand to navigator.credentials)."""
    r = subprocess.run(
        [ENGINE, "control", "--site", SITE, "softkey", verb, KEY, *args],
        input=options, capture_output=True, text=True, timeout=30,
    )
    check(r.returncode == 0, f"softkey {verb}: {r.stdout}{r.stderr}")
    return r.stdout.strip()


def options(b, purpose, **extra):
    """The room's own passkey challenge (`control` for its door, `confirm`
    for a lever's re-check, `setup` for a setup link)."""
    return b.post("/passkey/", {"purpose": purpose, **extra})


def sign_in(b):
    """The door: a fresh passkey assertion answering the room's challenge."""
    s, _, body = b.get("/")
    check(s == 200 and 'data-passkey="control"' in body, f"sign-in page: {s}")
    s, _, opts = options(b, "control")
    if s != 200:
        return s, opts
    s, _, body = b.post("/login/", {"credential": softkey("sign", opts)})
    return s, body


def lever(b, fields, confirm=None, code=None):
    """A lever as the panel pulls it: the site's preview first, then the
    apply, re-checked with a fresh passkey (`confirm`) or the break-glass
    code (`code`) when it cuts service."""
    form = {"site": SITE_NAME, **fields}
    s, _, body = b.post("/lever/", {**form, "go": "preview"})
    check(s == 200 and "What it does" in body, f"preview of {fields}: {s} {text(body)[:300]}")
    if confirm:
        s, _, opts = options(b, "confirm")
        check(s == 200, f"confirm options: {s} {opts[:300]}")
        form["credential"] = softkey("sign", opts)
    if code:
        form["code"] = code
    s, _, body = b.post("/lever/", {**form, "go": "apply"})
    check(s == 200 and 'role="status"' in body, f"lever {fields}: {s} {text(body)[:300]}")
    return text(body)


def timed(label, budget, f):
    t = time.monotonic()
    out = f()
    dt = time.monotonic() - t
    print(f"  {label}: {dt:.2f} s (budget {budget:.0f} s)")
    check(dt <= budget, f"{label} took {dt:.2f} s, over {budget} s")
    return out, dt


def enrol():
    code, out = room("operator", "add", "operator")
    check(code == 0, f"operator add: {out}")
    link = re.search(r"(https?://\S+/setup/\S+)", out)
    check(link, f"no setup link: {out}")
    token = link.group(1).rsplit("/", 1)[1]
    b = Browser(CONTROL)
    s, _, body = b.get(f"/setup/{token}")
    check(s == 200, f"setup page: {s}")
    s, _, opts = options(b, "setup", token=token)
    check(s == 200, f"setup options: {s} {opts[:300]}")
    s, _, body = b.post(f"/setup/{token}", {"credential": softkey("create", opts, ORIGIN)})
    check(s == 303, f"setup: {s} {text(body)[:300]}")
    s, _, _ = Browser(CONTROL).post(f"/setup/{token}", {"credential": "{}"})
    check(s == 403, f"a second use of the setup link: {s}")
    print("  the operator registered a software passkey in the room's own store")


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
    (s, body), t_sign = timed("operator signs in (the control room)", SIGN_IN_BUDGET, lambda: sign_in(op))
    check(s == 303, f"sign-in: {s} {text(body)[:300]}")
    s, _, body = op.get("/")
    check(s == 200 and PANEL in body, "the room's home page after sign-in names the site")
    r = readings(op)
    states = {c: r["compartments"].get(c) for c in ("search", "api")}
    print(f"  compartments: {states}; shedding {r['shed_text']}; turned away: {r['turned']}")
    check(all(v == "degraded" for v in states.values()), f"two compartments failing: {states}")
    overloaded = r["shed"] >= 1 or max(probes) >= 0.25
    print(f"  past capacity: shedding level {r['shed']:.0f}, slowest probe {max(probes) * 1000:.0f} ms")
    check(overloaded, "the flood did not overload the engine (no shedding, probes fast)")

    _, t_files = timed(
        "switch to published-files-only",
        LEVER_BUDGET,
        lambda: lever(op, {"lever": "mode", "mode": "files-only"}, confirm=True),
    )
    s, _ = public_get("/search/?q=iron")
    check(s == 404, f"files-only: a request page answered {s}")
    s, _ = public_get("/about/")
    check(s == 200, f"files-only: a published page answered {s}")

    before = readings(op)["turned"]
    _, t_block = timed(
        f"block the flood's source ({source})",
        LEVER_BUDGET,
        lambda: lever(op, {"lever": "block", "net": source}, confirm=True),
    )
    time.sleep(1.5)
    after = readings(op)["turned"]
    print(f"  turned away: {before} -> {after}")
    check(int(after.split(" ")[0]) > int(before.split(" ")[0]), "the flood is not being blocked")
    s, _ = public_get("/about/")
    check(s == 200, f"another address after the block: {s}")

    # The cause is fixed (the faults removed); the operator brings both
    # compartments back at once instead of waiting for the breakers' trials.
    for f in faults:
        engine("control", "fault", f.split(":")[0], "clear")

    def bring_back():
        for f in faults:
            lever(op, {"lever": "bring-back", "compartment": f.split(":")[0]})
        return readings(op)

    r, t_back = timed("bring the two compartments back", LEVER_BUDGET, bring_back)
    states = {f.split(":")[0]: r["compartments"].get(f.split(":")[0]) for f in faults}
    check(all(v == "up" for v in states.values()), f"compartments back: {states}")
    total = t_sign + t_files + t_block + t_back
    print(f"  all four steps: {total:.2f} s")
    # Leave the site as it was for the next part.
    lever(op, {"lever": "mode", "mode": "normal"})
    lever(op, {"lever": "unblock", "net": source})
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
    # The room's passkeys are in its own store: the site's database is not
    # needed to sign in (D010; the in-site door could not, and pointed to
    # break-glass).
    op = Browser(CONTROL)
    s, body = sign_in(op)
    check(s == 303, f"a passkey sign-in to the room with the site's database down: {s} {text(body)[:300]}")
    r = readings(op)
    check(r["db"].startswith("down"), f"the panel should show the database down: {r['db']}")
    print(f"  passkey sign-in to the room with the database down; database reading: {r['db']}")
    # Break-glass from the host's shell: a link and a code, used once.
    code, out = room("break-glass")
    check(code == 0, f"engine control-room break-glass: {out}")
    link = re.search(r"https?://[^/\s]+(/break-glass/\S+)", out)
    confirm = re.search(r"Confirmation code[^:]*: (\d{8})", out)
    check(link and confirm, f"no link or code: {out}")
    path = link.group(1)
    b = Browser(CONTROL)
    t = time.monotonic()
    s, _, body = b.get(path)
    check(s == 200, f"break-glass page: {s}")
    s, _, body = b.post(path, {})
    check(s == 303, f"break-glass sign-in: {s} {text(body)[:300]}")
    r = readings(b)
    dt = time.monotonic() - t
    print(f"  break-glass sign-in and panel: {dt:.2f} s; database reading: {r['db']}")
    check(r["db"].startswith("down"), "the panel should show the database down")
    # A second use of the same link is refused.
    s, _, _ = Browser(CONTROL).post(path, {})
    check(s == 403, f"a second use of the link: {s}")
    # A break-glass session cannot confirm with a passkey, only the code;
    # a wrong code is refused.
    s, _, body = b.post("/lever/", {"site": SITE_NAME, "lever": "shed", "level": "1", "go": "apply", "code": "00000000"})
    check(s == 403 and "Not done" in body, f"a wrong confirmation code: {s}")
    # A dangerous lever, confirmed with the code; recorded on the host.
    lever(b, {"lever": "shed", "level": "1"}, code=confirm.group(1))
    check(os.path.exists(os.path.join(SITE, ".engine/control-audit.jsonl")), "no host record of the lever")
    lever(b, {"lever": "shed", "level": "0"})
    code, out = engine("control", "status")
    check(code == 0 and "database: down" in out, f"engine control status: {out}")
    print("  engine control status answers with the database down")
    # The room's own audit log has the break-glass sign-in and the levers.
    with open(os.path.join(ROOM_STATE, "audit.jsonl")) as f:
        audit = [json.loads(line) for line in f if line.strip()]
    flat = [json.dumps(a) for a in audit]
    check(any("break-glass" in a and "sign-in" in a for a in flat), "no break-glass sign-in in the room's audit log")
    check(any("\"lever\"" in a and SITE_NAME in a for a in flat), "no lever in the room's audit log")
    print(f"  the room's audit log: {len(audit)} entries")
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
    {"enrol": enrol, "flood": flood, "dbdown": dbdown, "replayed": replayed}[sys.argv[1]]()
