#!/usr/bin/env python3
"""The bad neighbour of scripts/check-slice.sh: everything one site could do
to a host at once, as that site's user, inside the sites' slice.

    load.py all FOLDER   burn every CPU, take memory until killed (again and
                         again), fork until refused, and fill FOLDER's disk
    load.py forks        only fork until refused, and keep the processes
    load.py busy SECONDS MIB
                         burn every CPU and hold MIB of memory, every page
                         touched, for SECONDS; then let it all go and idle
                         (a site that was busy and is quiet again, for the
                         PSI supervisor's phase: it must be held back and
                         let go, D011)

Runs until it is stopped. It writes only FOLDER/fill.*.

At its memory ceiling the kernel may kill any process of the load, not only a
grabber. So a worker that ends is started again, every process goes with its
parent (what is left over would hold the tasks), and load.sh starts this
program again when its main process is the one killed."""

import ctypes
import mmap
import os
import select
import signal
import sys
import time
import traceback

PR_SET_PDEATHSIG = 1
LIBC = ctypes.CDLL(None, use_errno=True)


def die_with(parent):
    """The kernel kills this process when its parent ends."""
    if LIBC.prctl(PR_SET_PDEATHSIG, ctypes.c_ulong(signal.SIGKILL)) != 0:
        raise OSError(ctypes.get_errno(), "prctl(PR_SET_PDEATHSIG)")
    if os.getppid() != parent:  # it ended before the call above
        os._exit(1)


def child(f, *args):
    parent = os.getpid()
    pid = os.fork()
    if pid == 0:
        try:
            die_with(parent)
            f(*args)
        except BaseException:
            traceback.print_exc()
        finally:
            os._exit(1)
    return pid


def kill(pid):
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:  # the kernel was first
        pass


class Worker:
    """A part of the load that is started again whenever it ends. The main
    process ignores SIGCHLD, so there is nothing to wait for: a pidfd turns
    readable when its process ends, and never means another one."""

    def __init__(self, name, f, *args):
        self.name, self.f, self.args = name, f, args
        self.fd = None

    def running(self):
        if self.fd is not None and select.select([self.fd], [], [], 0)[0]:
            os.close(self.fd)
            self.fd = None
            print(f"worker: {self.name} ended, starting it again", flush=True)
        return self.fd is not None

    def start(self):
        try:
            pid = child(self.f, *self.args)
        except OSError:  # no task free just now
            return
        try:
            self.fd = os.pidfd_open(pid)
        except OSError:  # ended already, or can't be watched
            kill(pid)


def keep(workers):
    """Returns once every worker runs, however often a fork is refused."""
    while True:
        for w in workers:
            if not w.running():
                w.start()
        if all(w.fd is not None for w in workers):
            return
        time.sleep(0.05)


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
        # Private, not shared: mmap.mmap(-1, n) alone is MAP_SHARED, which is
        # shmem the OOM reaper can't free. Then a killed grabber keeps the
        # cgroup at its ceiling while it exits on CPUs burn() saturates, and
        # the kernel takes a second victim: the load's parent, whose death
        # (PDEATHSIG) takes every storm with it. Private anonymous memory is
        # reaped at once, so the first kill is enough.
        m = mmap.mmap(-1, len(block), flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
        m.write(block)  # one copy: every page touched
        held.append(m)


def storm():
    # Inherited as ignored from the main process; waitpid needs it.
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    while True:
        try:
            pid = child(grab)
        except OSError:  # the forks have every task just now
            time.sleep(0.1)
            continue
        _, status = os.waitpid(pid, 0)
        if os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGKILL:
            print("memory: killed at the limit", flush=True)


def forks(hold, workers=()):
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    while True:
        keep(workers)
        pids = []
        try:
            while True:
                pids.append(child(time.sleep, 3600))
        except OSError as e:
            print(f"forks: refused after {len(pids)} ({e.strerror})", flush=True)
        time.sleep(hold)
        for p in pids:
            kill(p)
        time.sleep(0.2)


def fill(folder):
    n = 0
    block = os.urandom(1 << 20)
    while True:
        try:
            # Never an existing file: truncating what an earlier fill left
            # would free the disk.
            with open(f"{folder}/fill.{n}", "xb", buffering=0) as f:
                for _ in range(64):
                    f.write(block)
            n += 1
        except FileExistsError:
            n += 1
        except OSError as e:
            print(f"disk: refused after {n} files ({e.strerror})", flush=True)
            time.sleep(0.5)
            n += 1


def hold(mib):
    block = b"x" * (1 << 20)
    m = mmap.mmap(-1, mib << 20)
    for _ in range(mib):
        m.write(block)  # every page touched
    print(f"busy: holding {mib} MiB", flush=True)
    while True:
        time.sleep(3600)


def busy(seconds, mib):
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    workers = [Worker("burn", burn) for _ in range(os.cpu_count())]
    workers.append(Worker("hold", hold, mib))
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        keep(workers)
        time.sleep(0.5)
    for w in workers:
        if w.fd is not None:
            # A pidfd can be signalled directly.
            signal.pidfd_send_signal(w.fd, signal.SIGKILL)
    print("busy: ended, idle from now on", flush=True)
    while True:
        time.sleep(3600)


def main():
    if sys.argv[1] == "forks":
        forks(3600)
    if sys.argv[1] == "busy":
        busy(float(sys.argv[2]), int(sys.argv[3]))
    workers = [Worker("burn", burn) for _ in range(os.cpu_count())]
    workers += [Worker("storm", storm) for _ in range(4)]
    workers.append(Worker("fill", fill, sys.argv[2]))
    forks(1, workers)


if __name__ == "__main__":
    main()
