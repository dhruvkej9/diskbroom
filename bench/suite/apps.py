#!/usr/bin/env python3
"""apps.py OUT.json ROUNDS BIN...: what a running watcher costs whole programs. Needs root, cc and tar.

Runs each workload on a fresh ext4 image with no watcher, and with the watcher of each BIN in normal and in incremental
mode. The order is new in every round. Reports the median wall time and the processor time the watcher used."""
import json, os, random, shutil, sqlite3, statistics, subprocess, sys, tempfile, time

if len(sys.argv) < 4 or os.geteuid():
    sys.exit(__doc__)
out, rounds, bins = sys.argv[1], int(sys.argv[2]), [os.path.realpath(b) for b in sys.argv[3:]]
tmp = tempfile.mkdtemp(dir=os.environ.get("TMP_BASE", "/var/tmp"))
disk = tmp + "/disk"


def sh(*cmd, **kw):
    subprocess.run(cmd, check=True, **kw)


def sources():
    """200 C files with a header each, and a tar of 20,000 small files in 400 folders."""
    os.makedirs(tmp + "/src")
    for i in range(200):
        with open(f"{tmp}/src/m{i}.c", "w") as f:
            f.write("#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n")
            f.writelines(f"int f{i}_{j}(int a) {{ return a * {j} + (int)strlen(\"{i}\"); }}\n" for j in range(40))
    for d in range(400):
        os.makedirs(f"{tmp}/tree/d{d}")
        for i in range(50):
            with open(f"{tmp}/tree/d{d}/f{i}", "w") as f:
                f.write("x" * (i * 80))
    sh("tar", "cf", tmp + "/tree.tar", "-C", tmp + "/tree", ".")


def database(d, sync, n):
    db = sqlite3.connect(d + "/db", isolation_level=None)
    db.execute("pragma journal_mode=wal")
    db.execute(f"pragma synchronous={sync}")
    db.execute("create table t(id integer primary key, v text)")
    for i in range(n):
        db.execute("insert into t(v) values(?)", ("v" * 100,))
    db.close()


def log(d):
    with open(d + "/log", "ab", buffering=0) as f:
        for _ in range(200_000):
            f.write(b"2026-01-01T00:00:00Z info request served in 3 ms, status 200, path /api/v1/items, bytes 5120\n")


def copy(d):
    block = b"x" * (1 << 20)
    with open(d + "/big", "wb", buffering=0) as f:
        for _ in range(400):
            f.write(block)


WORK = {
    "database, 2,000 synced commits": lambda d: database(d, "full", 2000),
    "database, 40,000 commits, no sync": lambda d: database(d, "off", 40_000),
    "log, 200,000 lines, no buffer": log,
    "unpack a tar of 20,000 files": lambda d: sh("tar", "xf", tmp + "/tree.tar", "-C", d),
    "delete 20,000 files": None,
    "compile 200 C files": lambda d: sh("sh", "-c", f"cd {d} && ls {tmp}/src/*.c | xargs -P4 -n1 cc -c -O1"),
    "write a 400 MB file": copy,
}


def ticks(pid):
    f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
    return (int(f[11]) + int(f[12])) * 1000 / os.sysconf("SC_CLK_TCK")


def measure(binary, incremental, results):
    watcher = None
    if binary:
        cache = tempfile.mkdtemp(dir=tmp)
        # A cache folder of its own, so that the watcher of the system is not disturbed.
        watcher = subprocess.Popen(["unshare", "-m", "sh", "-c", f"mount --bind {cache} /var/cache/diskbroom && exec {binary} agent watch"],
                                   env={**os.environ, "DISKBROOM_INCREMENTAL": str(int(incremental))})
        time.sleep(1)
        assert watcher.poll() is None and os.path.exists(cache + "/watch.sock"), "the watcher did not start"
    try:
        for name, work in WORK.items():
            d = disk + "/" + ("unpacked" if "20,000 files" in name else "w")
            os.makedirs(d, exist_ok=True)
            os.sync()
            before, start = watcher and ticks(watcher.pid), time.monotonic()
            work(d) if work else shutil.rmtree(d)
            wall = (time.monotonic() - start) * 1000
            time.sleep(.2)
            results.setdefault(name, []).append((wall, ticks(watcher.pid) - before if watcher else 0))
            if d.endswith("/w"):
                shutil.rmtree(d)
    finally:
        if watcher:
            watcher.kill()
            watcher.wait()


setups = {"no watcher": (None, False)}
for b in bins:
    version = subprocess.run([b, "--version"], capture_output=True, text=True, check=True).stdout.split()[-1]
    for inc in (False, True):
        setups[f"{version} {'incremental' if inc else 'normal'}"] = (b, inc)
assert len(setups) == 1 + 2 * len(bins), "two binaries have the same version"
all_results = {s: {} for s in setups}
os.makedirs("/var/cache/diskbroom", exist_ok=True)
try:
    sources()
    os.mkdir(disk)
    sh("truncate", "-s", "2G", tmp + "/img")
    sh("mkfs.ext4", "-q", tmp + "/img")
    sh("mount", "-o", "loop", tmp + "/img", disk)
    measure(None, False, {})  # Not counted: the first run waits for the disk to hand out space.
    for _ in range(rounds):
        for s in random.sample(list(setups), len(setups)):
            measure(*setups[s], all_results[s])
finally:
    subprocess.run(["umount", disk])
    shutil.rmtree(tmp)
report = {"cpus": os.cpu_count(), "kernel": os.uname().release, "arch": os.uname().machine, "rounds": rounds, "raw_wall_and_watcher_cpu_ms": all_results}
json.dump(report, open(out, "w"), indent=1)
for name in WORK:
    print(name)
    base = statistics.median(w for w, _ in all_results["no watcher"][name])
    for s, r in all_results.items():
        wall, cpu = (statistics.median(x[i] for x in r[name]) for i in (0, 1))
        print(f"  {s:20} {wall:8.0f} ms {100 * (wall / base - 1):+6.1f}%   watcher {cpu:6.0f} ms")
