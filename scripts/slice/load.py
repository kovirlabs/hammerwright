#!/usr/bin/env python3
"""The bad neighbour of scripts/check-slice.sh: everything one site could do
to a host at once, as that site's user, inside the sites' slice.

    load.py all FOLDER   burn every CPU, take memory until killed (again and
                         again), fork until refused, and fill FOLDER's disk
    load.py forks        only fork until refused, and keep the processes

Runs until it is stopped. It writes only FOLDER/fill.*."""

import mmap
import os
import signal
import sys
import time


def child(f, *args):
    pid = os.fork()
    if pid == 0:
        try:
            f(*args)
        finally:
            os._exit(0)
    return pid


def burn():
    while True:
        pass


def grab():
    # The kernel should take this one, not the load's parent or a site.
    with open("/proc/self/oom_score_adj", "w") as f:
        f.write("1000")
    block = b"x" * (16 << 20)
    held = []
    while True:
        m = mmap.mmap(-1, len(block))
        m.write(block)  # one copy: every page touched
        held.append(m)


def storm():
    while True:
        try:
            pid = child(grab)
        except OSError:  # the forks have every task just now
            time.sleep(0.1)
            continue
        _, status = os.waitpid(pid, 0)
        if os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGKILL:
            print("memory: killed at the limit", flush=True)


def forks(hold):
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    while True:
        pids = []
        try:
            while True:
                pids.append(child(time.sleep, 3600))
        except OSError as e:
            print(f"forks: refused after {len(pids)} ({e.strerror})", flush=True)
        time.sleep(hold)
        for p in pids:
            os.kill(p, signal.SIGKILL)
        time.sleep(0.2)


def fill(folder):
    n = 0
    block = os.urandom(1 << 20)
    while True:
        try:
            with open(f"{folder}/fill.{n}", "wb", buffering=0) as f:
                for _ in range(64):
                    f.write(block)
            n += 1
        except OSError as e:
            print(f"disk: refused after {n} files ({e.strerror})", flush=True)
            time.sleep(0.5)
            n += 1


def main():
    if sys.argv[1] == "forks":
        forks(3600)
    for _ in range(os.cpu_count()):
        child(burn)
    for _ in range(4):
        child(storm)
    child(fill, sys.argv[2])
    forks(1)


main()
