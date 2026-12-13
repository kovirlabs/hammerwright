#!/usr/bin/env python3
"""Simulated traffic for the proving ground: one command per run.

    python3 run.py --targets targets.json --shape ramp
    python3 run.py --targets targets.json --shape spike --visitors 100 --spike-factor 5
    python3 run.py --targets targets.json --shape soak --visitors 200 --duration 24h
    python3 run.py --targets targets.json --shape wake --idle 11m

It builds the generator's image, starts --containers of it, plays the shape,
writes results/<run>-<shape>-m<machine>.json and removes the containers,
also on failure or Ctrl-C. For several machines, give each one the same
options plus its own --machine 1/2, 2/2 and the same --start-at, and add the
files up with merge.py. README.md has the rest. Standard library only.
"""
import argparse
import datetime as dt
import ipaddress
import json
import queue
import secrets
import signal
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

import hoststats
import pglib

HERE = Path(__file__).resolve().parent
IMAGE = "wrought-bench-loadgen"
PRIVATE = [ipaddress.ip_network(n) for n in
           ("127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "::1/128", "fc00::/7", "fe80::/10")]
# Share of the visitors per scenario, among those a site has. Editors are
# not a share: one visitor per account in the targets file.
MIX = {"readers": 70, "members": 10, "senders": 10, "live": 10}
# Where a scenario finds its part of the targets file.
PART = {"members": "members", "senders": "form", "live": "live", "editors": "editors"}
# The engine's limits per network as it ships: [times, seconds]. One
# emailed sign-in is left spare, because the tenth's successor puts the
# whole network on hold (crates/engine-auth/src/signin.rs).
LIMITS = {"sign_ins": [9, 900], "sign_ups": [5, 3600], "forms": [10, 3600]}
KNEE = {"p95_factor": 3.0, "p95_floor_ms": 100.0, "error_rate": 0.01}


class Refused(SystemExit):
    def __init__(self, why):
        print(f"run.py: {why}", file=sys.stderr)
        super().__init__(2)


def seconds(text):
    unit = {"s": 1, "m": 60, "h": 3600, "d": 86400}.get(text[-1:])
    try:
        n = float(text[:-1]) * unit if unit else float(text)
    except ValueError:
        n = 0
    if n <= 0:
        raise argparse.ArgumentTypeError(f"not a duration: {text!r} (like 90, 90s, 20m, 24h)")
    return n


def span(text):
    a, _, b = text.partition("-")
    try:
        lo, hi = float(a), float(b or a)
    except ValueError:
        lo, hi = -1, -1
    if not 0 <= lo <= hi:
        raise argparse.ArgumentTypeError(f"not a range of seconds: {text!r} (like 1-5)")
    return [lo, hi]


def share(text):
    try:
        i, n = (int(x) for x in text.split("/"))
    except ValueError:
        i, n = 0, 0
    if not 1 <= i <= n:
        raise argparse.ArgumentTypeError(f"not a share: {text!r} (like 1/2)")
    return i, n


def clock(text):
    """HH:MM or HH:MM:SS in UTC (the next time it is that late), or a full ISO time."""
    now = dt.datetime.now(dt.timezone.utc)
    try:
        if "T" in text:
            at = dt.datetime.fromisoformat(text)
            return at if at.tzinfo else at.replace(tzinfo=dt.timezone.utc)
        at = dt.datetime.combine(now.date(), dt.time.fromisoformat(text), dt.timezone.utc)
        return at if at > now else at + dt.timedelta(days=1)
    except ValueError:
        raise argparse.ArgumentTypeError(f"not a time: {text!r} (like 14:30, UTC)") from None


def options(argv=None):
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--targets", required=True, type=Path)
    a.add_argument("--shape", required=True, choices=("ramp", "spike", "soak", "wake"))
    a.add_argument("--visitors", type=int, default=50,
                   help="visitors over all machines: the soak's number, the spike's base, the ramp's first step (50)")
    a.add_argument("--containers", type=int, default=1, help="containers on this machine (1)")
    a.add_argument("--machine", type=share, default=(1, 1), metavar="I/N", help="this machine's share (1/1)")
    a.add_argument("--start-at", type=clock, metavar="HH:MM[:SS]", help="start at this time, UTC")
    a.add_argument("--duration", type=seconds, default=86400, help="soak: how long (24h)")
    a.add_argument("--step", type=seconds, default=60, help="ramp and spike: length of a step (60s)")
    a.add_argument("--ramp-factor", type=float, default=1.5, help="ramp: visitors grow by this per step (1.5)")
    a.add_argument("--max-visitors", type=int, default=5000, help="ramp: stop here (5000)")
    a.add_argument("--p95-factor", type=float, default=KNEE["p95_factor"],
                   help="ramp: stop when p95 passes this many times the first step's (3)")
    a.add_argument("--p95-floor", type=float, default=KNEE["p95_floor_ms"], metavar="MS",
                   help="ramp: but never below this many ms (100)")
    a.add_argument("--error-rate", type=float, default=KNEE["error_rate"], help="ramp: or errors pass this (0.01)")
    a.add_argument("--spike-factor", type=float, default=5, help="spike: times the base visitors (5)")
    a.add_argument("--idle", type=seconds, default=660, help="wake: quiet time before each look (11m)")
    a.add_argument("--cycles", type=int, default=3, help="wake: how often (3)")
    a.add_argument("--think", type=span, default=[1, 5], metavar="A-B", help="seconds between a visitor's pages (1-5)")
    a.add_argument("--interval", type=seconds, default=None, help="seconds between reports (1; soak 10)")
    a.add_argument("--timeout", type=seconds, default=30, help="per request (30s)")
    a.add_argument("--sign-ins", type=int, default=None, help="at most this many emailed sign-ins per site in this run")
    a.add_argument("--unpaced", action="store_true", help="ignore the per-network limits and collect the refusals")
    a.add_argument("--allow-public-targets", action="store_true",
                   help="allow targets that are not loopback, private or .test: only sites you may load-test")
    a.add_argument("--memory", default="1g", help="memory limit per container (1g)")
    a.add_argument("--out", type=Path, default=HERE / "results")
    o = a.parse_args(argv)
    if o.visitors < 1 or o.containers < 1 or o.ramp_factor <= 1 or o.spike_factor <= 1 or o.cycles < 1:
        a.error("--visitors, --containers and --cycles start at 1; the factors must be above 1")
    if o.shape == "wake" and o.machine[1] != 1:
        a.error("wake runs from one machine: another one's requests would keep the sites awake")
    o.interval = o.interval or (10 if o.shape == "soak" else 1)
    return o


def address(url, public_ok):
    """The address to dial for `url`, refusing anything public."""
    u = urlsplit(url)
    if u.scheme not in ("http", "https") or not u.hostname or u.path not in ("", "/") or u.query or u.username:
        raise Refused(f"{url!r} is not a base URL like https://blog.hammerwright.test")
    try:
        found = socket.getaddrinfo(u.hostname, u.port or 0, type=socket.SOCK_STREAM)
    except OSError as e:
        raise Refused(f"cannot find {u.hostname}: {e} (a hosts file entry is missing?)") from None
    # IPv4 first: Docker's networks often have no IPv6.
    ips = sorted({ipaddress.ip_address(f[4][0].split("%")[0]) for f in found}, key=lambda i: (i.version, int(i)))
    if not public_ok and not u.hostname.endswith(".test"):
        for ip in ips:
            if not any(ip in n for n in PRIVATE if n.version == ip.version):
                raise Refused(f"{u.hostname} is {ip}: not loopback, a private address or a .test name "
                              "(--allow-public-targets, only for a site you may load-test)")
    return str(ips[0])


def load_targets(path, public_ok):
    t = json.loads(path.read_text(encoding="utf-8"))
    sites, notes, names = [], [], set()
    for s in t["sites"]:
        if not s.get("enabled", True):
            continue
        if s["name"] in names or "/" in s["name"]:
            raise Refused(f"site name {s['name']!r} is used twice or has a slash")
        names.add(s["name"])
        s.setdefault("paths", ["/"])
        s["connect"] = address(s["base"], public_ok)
        for k in s.get("limits", {}):
            if k not in LIMITS:
                raise Refused(f"{s['name']}: unknown limit {k!r} ({', '.join(LIMITS)})")
        if "bookings" in s:
            notes.append(f"{s['name']}: the bookings scenario is not written yet, so nobody books")
        sites.append(s)
    if not sites:
        raise Refused("no enabled site in the targets file")
    mail = None
    if t.get("mailpit"):
        mail = {"base": t["mailpit"], "connect": address(t["mailpit"], public_ok)}
    elif any("members" in s or "editors" in s for s in sites):
        raise Refused("members and editors sign in by emailed code: the targets file needs `mailpit`")
    ca = (path.parent / t["ca"]).read_text(encoding="utf-8") if t.get("ca") else None
    return sites, mail, ca, notes


def weights(sites):
    """The share of visitors per "site/scenario" (editors aside)."""
    out = {}
    for s in sites:
        mix = {k: w for k, w in (MIX | s.get("mix", {})).items() if w and (k not in PART or PART[k] in s)}
        for k, w in mix.items():
            if k not in MIX:
                raise Refused(f"{s['name']}: unknown scenario {k!r} in `mix`")
            out[f"{s['name']}/{k}"] = s.get("weight", 1) * w / sum(mix.values())
    return out


def allocate(total, shares):
    """Whole visitors per scenario: one each, the rest by share."""
    if total < len(shares):
        raise Refused(f"{total} visitors cannot play {len(shares)} scenarios: --visitors {len(shares)} or more")
    rest = total - len(shares)
    exact = {k: rest * w / sum(shares.values()) for k, w in shares.items()}
    out = {k: 1 + int(x) for k, x in exact.items()}
    for k in sorted(exact, key=lambda k: int(exact[k]) - exact[k])[:total - sum(out.values())]:
        out[k] += 1
    return out


def part(n, i, of, offset=0):
    """Share number `i` of `n` things split over `of`; `offset` moves the
    odd ones, so that one container does not get all of them."""
    return n // of + ((i - offset) % of < n % of)


def split_sign_ins(limits, accounts):
    """Keep part of the sign-ins for the editors (two each where there is
    room), or the members, who are more, would take them all."""
    n, window = limits.pop("sign_ins")
    kept = min(2 * accounts, n * 2 // 3)
    return limits | {"sign_ins": [n - kept, window], "editor_sign_ins": [kept, window]}


def read_used(o):
    """What earlier runs from this machine spent of the limits per network."""
    f = o.out / ".used.json"
    return json.loads(f.read_text()) if f.exists() else {}


def docker(*args, **kw):
    return subprocess.run(["docker", *args], capture_output=True, text=True, **kw)


class Crew:
    """This machine's containers."""

    def __init__(self, o):
        self.o, self.lines, self.procs, self.names = o, queue.Queue(), [], []
        self.alive, self.ending = set(), False
        desktop = docker("info", "-f", "{{.OperatingSystem}}")
        if desktop.returncode:
            raise Refused("Docker does not answer: " + desktop.stderr.strip())
        self.desktop = "Docker Desktop" in desktop.stdout
        built = docker("build", "-q", "-t", IMAGE, str(HERE))
        if built.returncode:
            raise Refused("the image does not build:\n" + built.stderr[-2000:])

    def start_all(self, run, sites, mail, ca):
        o = self.o
        used = read_used(o)
        i0, machines = o.machine[0] - 1, o.machine[1]
        for c in range(o.containers):
            shard, shards = i0 * o.containers + c, machines * o.containers
            mine = []
            for s in sites:
                limits = LIMITS | s.get("limits", {})
                emails = s.get("editors", {}).get("accounts", [])
                if o.sign_ins is not None:
                    limits["sign_ins"] = [o.sign_ins, 1e9]
                spent = dict(used.get(s["base"], {}))
                if o.sign_ins is not None:
                    spent = {"sign_ups": spent.get("sign_ups", []), "forms": spent.get("forms", [])}
                here = [e for x in range(o.containers) for e in emails[i0 * o.containers + x::shards]]
                limits = split_sign_ins(limits, len(here))
                budget = {k: [None if o.unpaced else part(n, c, o.containers), w] for k, (n, w) in limits.items()}
                site = s | {"connect": self.dial(s["connect"]), "budget": budget,
                            "used": {k: v[c::o.containers] for k, v in spent.items()}}
                if "form" in s:
                    site["form"] = {"min_seconds": 3} | s["form"]
                if "editors" in s:
                    site["editors"] = s["editors"] | {"accounts": emails[shard::shards]}
                mine.append(site)
            self.start(f"{IMAGE}-{run}-{c}", {
                "run": run, "container": shard, "sites": mine, "ca": ca,
                "mailpit": mail and mail | {"connect": self.dial(mail["connect"])},
                "think": o.think, "interval_ms": o.interval * 1000, "timeout_ms": o.timeout * 1000,
                "mail_wait_ms": 20000,
            })

    def dial(self, ip):
        # Docker Desktop runs containers in a VM: the machine itself has a
        # name there.
        return "host.docker.internal" if self.desktop and ipaddress.ip_address(ip).is_loopback else ip

    def start(self, name, cfg):
        # On Linux the host's network: no address translation to measure,
        # and loopback targets are reachable.
        net = [] if self.desktop else ["--network", "host"]
        p = subprocess.Popen(
            ["docker", "run", "--rm", "-i", "--init", "--name", name, *net, "--log-driver", "none", "--read-only",
             "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--memory", self.o.memory,
             "--ulimit", "nofile=65536:65536", IMAGE],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
            # Ctrl-C is for run.py, which then asks the containers to stop.
            **({"start_new_session": True} if sys.platform != "win32"
               else {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP}))
        c = len(self.procs)
        self.procs.append(p)
        self.names.append(name)
        self.alive.add(c)
        threading.Thread(target=self.read, args=(c, p), daemon=True).start()
        self.tell(c, cfg)

    def read(self, c, p):
        for line in p.stdout:
            self.lines.put((time.time(), c, json.loads(line)))
        self.lines.put((time.time(), c, None))

    def tell(self, c, order):
        try:
            self.procs[c].stdin.write(json.dumps(order) + "\n")
            self.procs[c].stdin.flush()
        except OSError:
            pass  # gone: its reader says so

    def close(self):
        self.ending = True
        for c, p in enumerate(self.procs):
            self.tell(c, {"stop": True})
            try:
                p.stdin.close()
            except OSError:
                pass
        for p in self.procs:
            try:
                p.wait(10)
            except subprocess.TimeoutExpired:
                # Docker may still be creating it: end the order first, or
                # the container appears after it was removed.
                p.kill()
        # A host with a busy disk can take minutes to answer.
        for _ in range(20):
            left = self.left()
            if left == []:
                return
            for name in left or self.names:
                try:
                    docker("rm", "-f", name, timeout=30)
                except subprocess.TimeoutExpired:
                    pass
            time.sleep(1)
        print("run.py: Docker did not remove: " + ", ".join(self.left() or self.names), file=sys.stderr)

    def left(self):
        """Which of this run's containers still exist (None: no answer)."""
        try:
            r = docker("ps", "-a", "--format", "{{.Names}}", timeout=30)
        except subprocess.TimeoutExpired:
            return None
        return None if r.returncode else [n for n in self.names if n in r.stdout.split()]


class Run:
    def __init__(self, o, sites, crew, run):
        self.o, self.sites, self.crew = o, sites, crew
        self.shares = weights(sites)
        self.phases, self.wakes, self.notes, self.ready, self.checks, self.probes = [], [], [], 0, [], []
        self.slots, self.waiting = {}, {}
        # Every count the run received, settling time included: a run's only
        # sign-up may come before its first phase counts (smoke.sh checks it).
        self.counts = {}
        self.width = max(o.interval, (o.duration if o.shape == "soak" else 0) / 500)
        self.result = {"version": 1, "run": run, "shape": o.shape}

    def pump(self, until, done=lambda: False):
        """Take in the containers' lines until a time, or until `done`."""
        while not done():
            left = until - time.time()
            if left <= 0:
                return
            try:
                at, c, m = self.crew.lines.get(timeout=min(left, 0.5))
            except queue.Empty:
                continue
            if m is None:
                self.crew.alive.discard(c)
                if not self.crew.ending:
                    self.notes.append(f"container {c} ended early at {stamp(at)}: its visitors are missing after that")
                    if not self.crew.alive:
                        raise RuntimeError("every container ended early")
            elif "keys" in m:
                self.figures(at, m)
            elif "probe" in m:
                self.probes.append(m["probe"])
            elif "check" in m:
                self.checks.append(m["check"])
            elif "ready" in m:
                self.ready += 1

    def figures(self, at, m):
        # By arrival less half an interval: Docker Desktop's VM has a clock
        # of its own.
        wide = m["interval"] / 1000
        mid = at - wide / 2
        for p in self.phases:
            if p["start"] <= mid < p["end"]:
                pglib.add(p["raw"], m["keys"])
                p["covered"] += wide
        for s in m["keys"].values():
            for c, n in s["counts"].items():
                self.counts[c] = self.counts.get(c, 0) + n
        slot = self.slots.setdefault(int(mid // self.width), {"raw": {}, "visitors": {}})
        pglib.add(slot["raw"], m["keys"])
        for k, n in m["visitors"].items():
            slot["visitors"][k] = max(n, slot["visitors"].get(k, 0))
        for k, n in m["waiting"].items():
            self.waiting[k] = max(n, self.waiting.get(k, 0))
        if m["used"]:
            self.spend(m["used"])

    def spend(self, used):
        """Remember what was spent of the per-network limits: the next run
        from this machine starts with what is left."""
        bases = {s["name"]: s["base"] for s in self.sites}
        all_ = read_used(self.o)
        for site, spent in used.items():
            for kind, at in spent:
                times = all_.setdefault(bases[site], {}).setdefault(kind, [])
                times[:] = [t for t in times if t > at - 3600_000] + [at]
        self.o.out.mkdir(parents=True, exist_ok=True)
        (self.o.out / ".used.json").write_text(json.dumps(all_))

    def set(self, visitors):
        i0, machines = self.o.machine[0] - 1, self.o.machine[1]
        n = self.o.containers
        counts = allocate(visitors, self.shares)
        for c in range(n):
            shard = i0 * n + c
            mine = {k: part(v, shard, machines * n, at) for at, (k, v) in enumerate(counts.items())}
            for s in self.sites:
                if "editors" in s:
                    mine[f"{s['name']}/editors"] = len(s["editors"]["accounts"][shard::machines * n])
            self.crew.tell(c, {"set": mine})

    def phase(self, name, visitors, length, settle):
        """Hold this many visitors; figures count after `settle` seconds."""
        self.set(visitors)
        now = time.time()
        p = {"name": name, "visitors": visitors, "start": now + settle, "end": now + length, "raw": {}, "covered": 0}
        self.phases.append(p)
        print(f"{stamp(now)} {name}: {visitors} visitors for {length:.0f} s", flush=True)
        # The last interval's line comes a moment after the end.
        self.pump(p["end"] + self.o.interval + 0.3)
        return self.sum_up(p)

    def sum_up(self, p):
        p["seconds"] = round(p["covered"] / max(1, self.o.containers), 1)
        return pglib.finish_phase(p)

    def ramp(self):
        rule = {"p95_factor": self.o.p95_factor, "p95_floor_ms": self.o.p95_floor, "error_rate": self.o.error_rate}
        self.result["knee_rule"] = rule
        n = self.o.visitors
        while n <= self.o.max_visitors:
            self.phase(f"step {len(self.phases) + 1}", n, self.o.step, self.o.step * 0.2)
            if pglib.knee(self.phases, rule)["reason"]:
                return
            n = max(n + 1, round(n * self.o.ramp_factor))
        self.notes.append(f"the ramp reached --max-visitors {self.o.max_visitors} without a rise")

    def spike(self):
        base = self.o.visitors
        self.phase("before", base, self.o.step, self.o.step * 0.2)
        # The jump itself is what a spike is about: nothing is left out.
        self.phase("spike", round(base * self.o.spike_factor), self.o.step, 0)
        self.phase("after", base, self.o.step, 0)

    def soak(self):
        self.phase("soak", self.o.visitors, self.o.duration, min(60, self.o.duration * 0.1))

    def wake(self):
        sites = [s for s in self.sites if "wake" in s]
        if not sites:
            raise Refused("no site in the targets file has `wake`")
        now = time.time()
        p = {"name": "wake", "visitors": 1, "start": now, "end": float("inf"), "raw": {}, "covered": 0}
        self.phases.append(p)
        for cycle in range(1, self.o.cycles + 1):
            print(f"{stamp()} cycle {cycle}: quiet for {self.o.idle:.0f} s", flush=True)
            self.pump(time.time() + self.o.idle)
            self.probes = []
            at = time.time()
            for s in sites:
                self.crew.tell(0, {"probe": {"site": s["name"], "warm": 5} | s["wake"]})
            self.pump(at + 600, lambda: len(self.probes) == len(sites))
            self.wakes += [{"cycle": cycle, "at": stamp(at)} | r for r in self.probes]
            if len(self.probes) < len(sites):
                self.notes.append(f"cycle {cycle}: {len(sites) - len(self.probes)} site(s) gave no answer")
        self.pump(time.time() + self.o.interval + 0.3)
        p["end"] = time.time()
        self.sum_up(p)

    def play(self):
        crew = self.crew
        self.pump(time.time() + 180, lambda: self.ready == self.o.containers)
        if self.ready < self.o.containers:
            raise RuntimeError("a container did not start")
        # One look from inside before anything long starts. In a wake
        # run the first quiet time comes after it.
        crew.tell(0, {"check": True})
        self.pump(time.time() + 90, lambda: self.checks)
        bad = {k: v for k, v in (self.checks or [{"containers": "no answer"}])[0].items() if v}
        if bad:
            raise RuntimeError("not reachable from a container: " + ", ".join(f"{k} ({v})" for k, v in bad.items()))
        if self.o.start_at:
            wait = self.o.start_at.timestamp()
            print(f"ready; starting at {stamp(wait)}", flush=True)
            if wait < time.time():
                self.notes.append("started late: --start-at had passed when the containers were ready")
            self.pump(wait)
        self.started = time.time()
        getattr(self, self.o.shape)()

    def timeline(self):
        out = []
        for k in sorted(self.slots):
            s = self.slots[k]
            if s["raw"]:
                f = pglib.figures(pglib.total(s["raw"]), self.width)
                out.append({"t": round(k * self.width, 1), "visitors": sum(s["visitors"].values())} |
                           {x: f[x] for x in ("requests", "errors", "limited_429", "p50_ms", "p95_ms", "p99_ms")})
        return out


def stamp(at=None):
    return dt.datetime.fromtimestamp(at or time.time(), dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def stopped(*_):
    raise KeyboardInterrupt


def main():
    o = options()
    sites, mail, ca, notes = load_targets(o.targets, o.allow_public_targets)
    if o.shape != "wake":
        allocate(o.visitors, weights(sites))
    run_id = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dt%H%M%S") + secrets.token_hex(2)
    signal.signal(signal.SIGTERM, stopped)
    local = any(ipaddress.ip_address(s["connect"]).is_loopback for s in sites)
    sampler = hoststats.Sampler(max(1, o.interval), "target" if local else "generator")
    crew, run, failed = None, None, None
    try:
        crew = Crew(o)
        crew.start_all(run_id, sites, mail, ca)
        run = Run(o, sites, crew, run_id)
        run.notes += notes
        sampler.start()
        run.play()
    except KeyboardInterrupt:
        failed = "interrupted"
    except RuntimeError as e:
        failed = str(e)
    finally:
        if crew:
            crew.close()
    if not run or not hasattr(run, "started"):
        raise Refused(failed or "nothing was started")
    ended = time.time()
    if failed:
        run.notes.append(f"incomplete: {failed}")
    for p in run.phases:
        if "total" not in p:
            p["end"] = min(p["end"], ended)
            run.sum_up(p)
        p.pop("covered")
    for k, n in sorted(run.waiting.items()):
        run.notes.append(f"up to {n} visitor(s) of {k} waited for room under a limit per network (README.md)")
    r = run.result | {
        "started_at": stamp(run.started), "start": run.started, "end": ended, "complete": not failed,
        "machines": [{"machine": o.machine[0], "of": o.machine[1], "containers": o.containers}],
        "options": {k: v for k, v in vars(o).items() if isinstance(v, (int, float, list, bool))},
        "sites": [{"name": s["name"], "base": s["base"]} for s in sites],
        "phases": run.phases, "wakes": run.wakes, "timeline": run.timeline(), "notes": run.notes,
        "counts": run.counts,
    }
    if o.shape == "ramp":
        r["knee"] = pglib.knee(run.phases, r["knee_rule"])
    asked = sum(p["total"]["requests"] for p in run.phases if p["total"])
    r["hosts"] = [hoststats.summarise(sampler.finish(), run.started, ended, asked)]
    out = o.out / f"{run_id}-{o.shape}-m{o.machine[0]}.json"
    pglib.save(out, r)
    print("\n" + pglib.table(r) + f"\nresults: {out}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
