"""What run.py and merge.py share: the latency buckets (the generator's
stats.mjs writes them), totals, the ramp's knee and the summary table."""
import json

FLOOR_MS = 0.01
GROWTH = 1.02
SUMS = ("requests", "errors", "limited_429", "bytes")


def add(into, new):
    """Add one set of figures ({"site/scenario": {...}}) to another."""
    for key, s in new.items():
        t = into.setdefault(key, {k: 0 for k in SUMS} |
                            {"causes": {}, "counts": {}, "hist": {}, "times": {}})
        for k in SUMS:
            t[k] += s[k]
        for part in ("causes", "counts", "hist"):
            for k, n in s[part].items():
                t[part][k] = t[part].get(k, 0) + n
        for what, hist in s["times"].items():
            h = t["times"].setdefault(what, {})
            for k, n in hist.items():
                h[k] = h.get(k, 0) + n
    return into


def percentile(hist, q):
    """The latency in ms below which a share `q` of the answers came."""
    total = sum(hist.values())
    if not total:
        return None
    seen = 0
    for b in sorted(hist, key=int):
        seen += hist[b]
        if seen >= q * total:
            # The middle of the bucket.
            return round(FLOOR_MS * GROWTH ** (int(b) - 0.5), 3)


def total(keys):
    """Every scenario together."""
    out = {}
    for s in keys.values():
        add(out, {"all": s})
    return out["all"]


def figures(s, seconds):
    """The published figures of one scenario (or a total)."""
    asked = s["requests"] - s["limited_429"]
    out = {
        "requests": s["requests"],
        "per_second": round(s["requests"] / seconds, 2) if seconds else None,
        "errors": s["errors"],
        "error_rate": round(s["errors"] / asked, 6) if asked else 0.0,
        "limited_429": s["limited_429"],
        "bytes": s["bytes"],
    }
    for name, q in (("p50_ms", .5), ("p95_ms", .95), ("p99_ms", .99)):
        out[name] = percentile(s["hist"], q)
    out |= {"causes": s["causes"], "counts": s["counts"]}
    out["times_ms"] = {w: {"n": sum(h.values()), "p50": percentile(h, .5), "p95": percentile(h, .95)}
                       for w, h in s["times"].items()}
    return out


def finish_phase(phase):
    """Work out a phase's figures from its raw counts (kept as `raw`, so
    that results of several machines can be added up)."""
    phase["scenarios"] = {k: figures(s, phase["seconds"]) for k, s in sorted(phase["raw"].items())}
    phase["total"] = figures(total(phase["raw"]), phase["seconds"]) if phase["raw"] else None
    return phase


def knee(phases, rule):
    """The first ramp step whose p95 or error rate rose past the rule, and
    the last good one before it."""
    good = None
    base = None
    for p in phases:
        t = p["total"]
        if not t or t["p95_ms"] is None:
            return {"reason": "no answers", "at_visitors": p["visitors"], "good_visitors": good}
        base = base or t["p95_ms"]
        limit = max(rule["p95_factor"] * base, rule["p95_floor_ms"])
        reason = None
        if t["error_rate"] > rule["error_rate"]:
            reason = f"error rate {t['error_rate']:.2%} over {rule['error_rate']:.2%}"
        elif t["p95_ms"] > limit:
            reason = f"p95 {t['p95_ms']:.1f} ms over {limit:.1f} ms"
        if reason:
            return {"reason": reason, "at_visitors": p["visitors"], "good_visitors": good}
        good = p["visitors"]
    return {"reason": None, "at_visitors": None, "good_visitors": good}


def ms(x):
    return "n/a" if x is None else f"{x:.1f}" if x < 100 else f"{x:,.0f}"


def table(r):
    """The plain summary of one result (or of a merged one)."""
    rows = [("phase", "visitors", "scenario", "req/s", "p50 ms", "p95 ms", "p99 ms", "errors", "429", "requests")]
    for p in r["phases"]:
        for name, f in [*p["scenarios"].items(), ("all", p["total"])]:
            if f:
                rows.append((p["name"], p["visitors"], name, f"{f['per_second'] or 0:,.1f}", ms(f["p50_ms"]),
                             ms(f["p95_ms"]), ms(f["p99_ms"]), f"{f['error_rate']:.2%}",
                             f["limited_429"], f["requests"]))
    for w in r.get("wakes", []):
        warm = sorted(x for x in w["warm_ms"] if x is not None)
        rows.append((f"wake {w['cycle']}", 1, w["site"], "", f"pub {ms(w['published_ms'])}",
                     f"first {ms(w['first_ms'])}", f"warm {ms(warm[len(warm) // 2] if warm else None)}", "", "", ""))
    rows = [[str(c) for c in row] for row in rows]
    wide = [max(len(row[i]) for row in rows) for i in range(len(rows[0]))]
    lines = [f"{r['shape']}  {r['run']}  {r['started_at']}  machines: {len(r['machines'])}"]
    for i, row in enumerate(rows):
        lines.append("  ".join(c.ljust(w) if j in (0, 2) else c.rjust(w)
                               for j, (c, w) in enumerate(zip(row, wide))).rstrip())
        if i == 0:
            lines.append("  ".join("-" * w for w in wide))
    if r["shape"] == "ramp":
        k = r["knee"]
        lines.append(f"ramp: {k['reason'] or 'no rise seen'}; last good step: {k['good_visitors']} visitors")
    for p in r["phases"]:
        for name, f in p["scenarios"].items():
            extra = [f"{k} {n}" for k, n in sorted(f["counts"].items())]
            extra += [f"{w} p50 {ms(t['p50'])} ms" for w, t in f["times_ms"].items()]
            extra += [f"error {c!r} {n}" for c, n in sorted(f["causes"].items())]
            if extra:
                lines.append(f"{p['name']} {name}: " + ", ".join(extra))
    for h in r["hosts"]:
        if "absent" in h:
            lines.append(f"host ({h['role']}): no figures: {h['absent']}")
            continue
        e = h["energy"]
        energy = e["absent"] if "absent" in e else (
            f"{e['joules']:,.0f} J" + (f", {e['joules_per_1000_requests']:,.1f} J per 1000 requests"
                                       if e.get("joules_per_1000_requests") else ""))
        lines.append(f"host ({h['role']}): cpu mean {h['cpu_pct']['mean']}% max {h['cpu_pct']['max']}%, "
                     f"memory max {h['memory_mib']['max']:,} of {h['memory_mib']['total']:,} MiB, "
                     f"disk {h['disk']['read_mib']:,} MiB read {h['disk']['written_mib']:,} MiB written, energy: {energy}")
    for n in r.get("notes", []):
        lines.append(f"note: {n}")
    return "\n".join(lines)


def save(path, r):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(r, indent=1) + "\n", encoding="utf-8")
