#!/usr/bin/env python3
"""Add up one run's results from several machines, and print any result.

    python3 merge.py results/A-m1.json results/B-m2.json --out merged.json
    python3 merge.py results/A-m1.json --host host.json     (hoststats.py's file)
    python3 merge.py results/A-m1.json                      (only prints the table)

Counts and latency histograms are added, so the percentiles are those of
all requests together, not an average of percentiles.
"""
import argparse
import json
import sys
from pathlib import Path

import hoststats
import pglib


def merge(results):
    first = results[0]
    if len(results) == 1:
        return first
    shapes = {r["shape"] for r in results}
    if len(shapes) != 1:
        sys.exit(f"merge.py: different shapes: {', '.join(sorted(shapes))}")
    shares = [(m["machine"], m["of"]) for r in results for m in r["machines"]]
    if len(set(shares)) != len(shares):
        sys.exit("merge.py: two results are from the same --machine share")
    out = {k: first[k] for k in ("version", "shape", "sites", "options")}
    out |= {
        "run": "+".join(r["run"] for r in results),
        "started_at": min(r["started_at"] for r in results),
        "start": min(r["start"] for r in results), "end": max(r["end"] for r in results),
        "complete": all(r["complete"] for r in results),
        "machines": [m for r in results for m in r["machines"]],
        "hosts": [h for r in results for h in r["hosts"]],
        "wakes": [w for r in results for w in r["wakes"]],
        "notes": [f"machine {r['machines'][0]['machine']}: {n}" for r in results for n in r["notes"]],
        # The timelines stay apart: the machines' clocks may differ.
        "timeline": {str(r["machines"][0]["machine"]): r["timeline"] for r in results},
        "phases": [],
        # Older results have no run total.
        "counts": {c: sum(r.get("counts", {}).get(c, 0) for r in results)
                   for c in sorted({c for r in results for c in r.get("counts", {})})},
    }
    apart = out["end"] - out["start"] - max(r["end"] - r["start"] for r in results)
    if apart > 5:
        out["notes"].append(f"the machines did not run at the same time ({apart:.0f} s apart): use --start-at")
    missing = {of for _, of in shares} != {len(shares)}
    if missing:
        out["notes"].append("a machine's share is missing from this merge")
    # Each machine ends its ramp by its own figures: only the steps that all
    # of them played carried the full number of visitors.
    for same in zip(*(r["phases"] for r in results)):
        if len({(p["name"], p["visitors"]) for p in same}) != 1:
            sys.exit(f"merge.py: the results differ at phase {same[0]['name']!r}: not one run")
        p = {k: same[0][k] for k in ("name", "visitors")} | {
            "start": min(p["start"] for p in same), "end": max(p["end"] for p in same),
            "seconds": max(p["seconds"] for p in same), "raw": {}}
        for q in same:
            pglib.add(p["raw"], q["raw"])
        out["phases"].append(pglib.finish_phase(p))
    if out["shape"] == "ramp":
        out["knee_rule"] = first["knee_rule"]
        out["knee"] = pglib.knee(out["phases"], first["knee_rule"])
        if not out["knee"]["reason"]:
            for r in results:
                if r["knee"]["reason"]:
                    out["notes"].append(f"machine {r['machines'][0]['machine']} alone saw a rise at "
                                        f"{r['knee']['at_visitors']} visitors: {r['knee']['reason']}")
    return out


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("results", nargs="+", type=Path)
    a.add_argument("--host", action="append", default=[], type=Path, help="a file of hoststats.py")
    a.add_argument("--out", type=Path)
    o = a.parse_args()
    r = merge([json.loads(p.read_text(encoding="utf-8")) for p in o.results])
    asked = sum(p["total"]["requests"] for p in r["phases"] if p["total"])
    for h in o.host:
        r["hosts"].append(hoststats.summarise(json.loads(h.read_text(encoding="utf-8")), r["start"], r["end"], asked))
    if o.out:
        pglib.save(o.out, r)
    print(pglib.table(r))


if __name__ == "__main__":
    main()
