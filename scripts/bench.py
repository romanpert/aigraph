"""Benchmark aigraph on a repo: wall time, peak working set, and how busy the machine was.

    python scripts/bench.py <aigraph exe> <repo> <db path> [--runs 20] [--symbol NAME ...]
                            [--full 3] [--edit PATH ...]

`--edit` appends a comment to a file of the repo, times the update, and restores the file:
use a scratch clone. The peak is the kernel's own counter for the exited process
(PeakWorkingSetSize on Windows, ru_maxrss elsewhere); git children are not in it.
`cpu` is the whole machine over the measured interval, aigraph included; `other` is what
was in use by everything else (all cores = 100 %). The DB must be outside the repo.
"""
import argparse, ctypes, json, os, statistics, subprocess, sys, time

NT = os.name == "nt"
CORES = os.cpu_count()
if NT:
    from ctypes import wintypes

    class Mem(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
            (n, ctypes.c_size_t) for n in ("peak_ws", "ws", "a", "b", "c", "d", "pagefile", "peak_pagefile")]

    class Global(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("load", wintypes.DWORD)] + [
            (n, ctypes.c_ulonglong) for n in ("total", "avail", "a", "b", "c", "d", "e")]


def proc_stats(p):
    """Peak MB and CPU seconds of an exited child."""
    if not NT:
        import resource
        r = resource.getrusage(resource.RUSAGE_CHILDREN)
        return r.ru_maxrss / 1024, None
    c = Mem()
    c.cb = ctypes.sizeof(c)
    f = ctypes.WinDLL("psapi").GetProcessMemoryInfo
    f.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
    t = [ctypes.c_ulonglong() for _ in range(4)]
    g = ctypes.WinDLL("kernel32").GetProcessTimes
    g.argtypes = [wintypes.HANDLE] + [ctypes.c_void_p] * 4
    if not f(int(p._handle), ctypes.byref(c), c.cb) or not g(int(p._handle), *map(ctypes.byref, t)):
        raise ctypes.WinError()
    return c.peak_ws / 1e6, (t[2].value + t[3].value) / 1e7


def machine():
    """(busy, total) CPU time of the machine, in seconds summed over cores."""
    if not NT:
        v = [int(x) / os.sysconf("SC_CLK_TCK") for x in open("/proc/stat").readline().split()[1:9]]
        return sum(v) - v[3] - v[4], sum(v)
    i, k, u = (ctypes.c_ulonglong() for _ in range(3))
    ctypes.WinDLL("kernel32").GetSystemTimes(ctypes.byref(i), ctypes.byref(k), ctypes.byref(u))
    return (k.value + u.value - i.value) / 1e7, (k.value + u.value) / 1e7  # kernel includes idle


def free_gb():
    if not NT:
        return next(int(l.split()[1]) for l in open("/proc/meminfo") if l.startswith("MemAvailable")) / 1e6
    g = Global()
    g.cb = ctypes.sizeof(g)
    ctypes.WinDLL("kernel32").GlobalMemoryStatusEx(ctypes.byref(g))
    return g.avail / 1e9


class Series:
    """Several runs of one command, and the machine meanwhile."""

    def __init__(self, base, args, runs, before=None):
        self.ms, self.mb, self.bad, own = [], 0, [], 0.0
        free = free_gb()
        b0, t0 = machine()
        for i in range(runs):
            if before:
                before(i)
            t = time.perf_counter()
            p = subprocess.Popen(base + args, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            out, err = p.communicate()
            self.ms.append((time.perf_counter() - t) * 1000)
            mb, cpu = proc_stats(p)
            self.mb = max(self.mb, mb)
            own += cpu or 0
            if p.returncode:
                self.bad.append((p.returncode, out[:300], err[:300]))
            self.out = out
        b1, t1 = machine()
        total = max(t1 - t0, 1e-9)
        cpu = 100 * (b1 - b0) / total
        self.load = f"cpu {cpu:3.0f}% other {max(0, cpu - 100 * own / total):3.0f}%  free {free:4.1f} GB"

    def show(self, name):
        s = sorted(self.ms)
        print(f"{name:34} median {statistics.median(s):7.0f} ms  min {s[0]:7.0f}  max {s[-1]:7.0f}  n={len(s):<2} "
              f"peak {self.mb:4.0f} MB  {self.load}" + (f"  FAILED {len(self.bad)}: {self.bad[0]}" if self.bad else ""), flush=True)
        return None if self.bad else json.loads(self.out) if self.out[:1] == b"{" else None


def main():
    a = argparse.ArgumentParser()
    a.add_argument("exe"), a.add_argument("repo"), a.add_argument("db")
    a.add_argument("--runs", type=int, default=20)
    a.add_argument("--full", type=int, default=3)
    a.add_argument("--symbol", action="append", default=[])
    a.add_argument("--edit", action="append", default=[])
    a = a.parse_args()
    if os.path.abspath(a.db).startswith(os.path.abspath(a.repo) + os.sep):
        sys.exit("the DB must be outside the repo")
    base = [a.exe, "-C", a.repo, "--db", a.db]
    print(f"{CORES} logical cores")
    for _ in range(a.full):
        v = Series(base, ["index", "--full"], 1).show("index --full")
        if v:
            print("   ", json.dumps(v["ms"]))
    if a.full and v:
        print(json.dumps({k: v[k] for k in v if k not in ("ms",)}))
    # The process alone, to know the floor of this machine.
    Series(base, ["--version"], a.runs).show("--version (floor)")
    Series(base, ["update"], a.runs).show("update, nothing changed")
    for path in a.edit:
        full = os.path.join(a.repo, path)
        orig = open(full, "rb").read()
        mark = b"\n# bench %d\n" if path.endswith(".py") else b"\n// bench %d\n"
        try:
            v = Series(base, ["update"], a.runs, lambda i: open(full, "wb").write(orig + mark % i)).show(f"update, edited {path[-18:]}")
            if v:
                print("    parsed", v["files_parsed"], json.dumps(v["ms"]))
        finally:
            open(full, "wb").write(orig)
        Series(base, ["update"], 1).show("  (restored)")
    Series(base, ["query", "load pieces"], a.runs).show("query")
    for s in a.symbol:
        Series(base, ["context", s], a.runs).show(f"context {s[-24:]}")
        Series(base, ["impact", s], a.runs).show(f"impact {s[-24:]}")
    Series(base, ["routes", "--path", "/api/v1"], min(a.runs, 5)).show("routes")
    Series(base, ["detect-changes"], min(a.runs, 5)).show("detect-changes")
    Series(base, ["status"], min(a.runs, 5)).show("status")


main()
