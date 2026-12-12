#!/usr/bin/env python3
"""CPU, memory, disk and energy of the Linux host it runs on.

run.py samples its own machine. When the sites are on another machine, run
this there during the run and add its file with merge.py --host:

    python3 hoststats.py --out host.json [--every 5] [--seconds 90000]

It stops at --seconds, or on Ctrl-C or SIGTERM, and writes the file then.
Energy is read from the processor's RAPL counters where the host exposes
them (usually readable by root only, rarely inside a VM or container).
"""
import argparse
import json
import os
import signal
import threading
import time
from pathlib import Path

RAPL = Path("/sys/class/powercap")


def _cpu():
    v = [int(x) for x in Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]]
    return sum(v), v[3] + v[4]  # all, idle (with waiting for the disk)


def _mem():
    m = {a: int(b.split()[0]) for a, b in
         (line.split(":") for line in Path("/proc/meminfo").read_text().splitlines())}
    return m["MemTotal"] / 1024, (m["MemTotal"] - m["MemAvailable"]) / 1024


def _disk():
    """Bytes read and written by the real disks (not partitions, loops or
    device-mapper layers, which would count the same bytes again)."""
    disks = {d.name for d in Path("/sys/block").iterdir() if (d / "device").exists()}
    read = written = 0
    for line in Path("/proc/diskstats").read_text().splitlines():
        f = line.split()
        if f[2] in disks:
            read += int(f[5]) * 512
            written += int(f[9]) * 512
    return read, written


class Energy:
    """Joules since the start, summed over the processor packages."""

    def __init__(self, root=RAPL):
        self.joules, self.last, self.absent = 0.0, {}, None
        # Packages only: `intel-rapl:0:1` is a part of `intel-rapl:0`.
        # AMD processors appear under the same names.
        self.zones = [z for z in sorted(root.glob("intel-rapl:*")) if z.name.count(":") == 1] \
            if root.is_dir() else []
        if not self.zones:
            self.absent = "this host exposes no RAPL counters"
            return
        try:
            self.read()
        except OSError as e:
            self.absent = f"RAPL counters not readable ({e.strerror}; they usually need root)"

    def read(self):
        if self.absent:
            return None
        for z in self.zones:
            now = int((z / "energy_uj").read_text())
            before = self.last.get(z, now)
            if now < before:  # the counter went round
                before -= int((z / "max_energy_range_uj").read_text())
            self.joules += (now - before) / 1e6
            self.last[z] = now
        return round(self.joules, 3)


class Sampler(threading.Thread):
    """Samples until `finish()`, which returns what hoststats.py writes."""

    def __init__(self, every, role):
        super().__init__(daemon=True)
        self.every, self.role = every, role
        self.rows, self.halt = [], threading.Event()
        self.supported = Path("/proc/diskstats").exists()
        self.energy = Energy() if self.supported else None
        self.total = _mem()[0] if self.supported else None

    def sample(self):
        busy = _cpu()
        read, written = _disk()
        self.rows.append([round(time.time(), 2), *busy, round(_mem()[1]), read, written, self.energy.read()])

    def run(self):
        while self.supported:
            self.sample()
            if self.halt.wait(self.every):
                return

    def finish(self):
        self.halt.set()
        if not self.supported:
            return {"role": self.role, "absent": "only a Linux host is sampled"}
        self.join()
        self.sample()
        return {"role": self.role, "cpus": os.cpu_count(), "memory_mib": round(self.total),
                "energy_absent": self.energy.absent, "rows": self.rows}


def summarise(raw, start, end, requests=None):
    """The figures of a sampled host between two times (epoch seconds)."""
    if "absent" in raw:
        return raw
    rows = [r for r in raw["rows"] if start - 1 <= r[0] <= end + 1]
    if len(rows) < 2:
        return {"role": raw["role"], "absent": "no samples during the run"}
    cpu = []
    for a, b in zip(rows, rows[1:]):
        if b[1] > a[1]:
            cpu.append(100 * (1 - (b[2] - a[2]) / (b[1] - a[1])))
    first, last = rows[0], rows[-1]
    mem = [r[3] for r in rows]
    energy = {"absent": raw["energy_absent"]} if raw["energy_absent"] else {
        "joules": round(last[6] - first[6], 1),
        "watts_mean": round((last[6] - first[6]) / (last[0] - first[0]), 1),
        "joules_per_1000_requests": round(1000 * (last[6] - first[6]) / requests, 2) if requests else None,
    }
    mean = 100 * (1 - (last[2] - first[2]) / (last[1] - first[1])) if last[1] > first[1] else 0
    return {
        "role": raw["role"], "cpus": raw["cpus"], "samples": len(rows),
        "cpu_pct": {"mean": round(mean, 1), "max": round(max(cpu, default=0), 1)},
        "memory_mib": {"total": raw["memory_mib"], "mean": round(sum(mem) / len(mem)), "max": max(mem)},
        "disk": {"read_mib": round((last[4] - first[4]) / 2**20, 1),
                 "written_mib": round((last[5] - first[5]) / 2**20, 1)},
        "energy": energy,
    }


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--out", required=True, type=Path)
    a.add_argument("--every", type=float, default=5)
    a.add_argument("--seconds", type=float, default=None)
    o = a.parse_args()
    over = threading.Event()
    for s in (signal.SIGINT, signal.SIGTERM):
        signal.signal(s, lambda *_: over.set())
    sampler = Sampler(o.every, "target")
    sampler.start()
    over.wait(o.seconds)
    o.out.write_text(json.dumps(sampler.finish()) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
