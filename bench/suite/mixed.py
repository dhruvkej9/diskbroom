#!/usr/bin/env python3
"""60-second steady mixed workload benchmark: no watcher vs watcher normal vs watcher incremental.

Measures throughput and p50/p95/p99 latency for db commits, log writes, unpack, delete, and compile
at fixed rates, plus watcher CPU, watcher memory, lost events (session rotations), periodic quick
scan times (every 10 s), and final quick-vs-full parity.

Usage: mixed.py DISKBROOM OUT.json [--duration 60] [--scan-every 10] [--tmp-base /var/tmp]
       mixed.py --self-test
"""
import argparse, datetime, json, os, platform, shutil, sqlite3, statistics, struct, subprocess, sys, tarfile, tempfile, threading, time
from pathlib import Path

SAVED = "/var/cache/diskbroom"
WATCH_MAGIC = b"dbwatch3"


def pct(vals, p):
    if not vals:
        return None
    s = sorted(vals)
    k = (len(s) - 1) * p / 100.0
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def read_watch_session(state_path):
    try:
        raw = Path(state_path).read_bytes()
    except OSError:
        return None
    if len(raw) < 36 or raw[:8] != WATCH_MAGIC:
        return None
    session_id, stamp, disks, dirs, files = struct.unpack_from("<QQIII", raw, 8)
    return {"session_id": session_id, "stamp": stamp, "disks": disks, "dirs": dirs, "files": files}


def proc_cpu_ms(pid):
    try:
        stat = Path(f"/proc/{pid}/stat").read_text()
        f = stat[stat.rfind(")") + 2 :].split()
        return (int(f[11]) + int(f[12])) * 1000.0 / os.sysconf("SC_CLK_TCK")
    except (OSError, IndexError, ValueError):
        return 0.0


def proc_pss_rss_kb(pid):
    pss = rss = 0
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                pss = int(line.split()[1])
            elif line.startswith("Rss:"):
                rss = int(line.split()[1])
    except OSError:
        pass
    return pss, rss


def run_steady_workers(work_dir, duration_s, stop_evt):
    """Run 5 steady-rate workloads concurrently and return per-kind latency lists (ms)."""
    root = Path(work_dir)
    lat = {k: [] for k in ("db_commit", "log_write", "unpack", "delete", "compile")}
    unpack_q = []
    unpack_lock = threading.Lock()

    # Prepare tar bundle and C source once before timing.
    tar_src = root / "src_tar"
    tar_src.mkdir(parents=True, exist_ok=True)
    for i in range(15):
        (tar_src / f"f{i}.txt").write_bytes(b"x" * 2048)
    tar_path = root / "bundle.tar"
    with tarfile.open(tar_path, "w") as tf:
        for f in sorted(tar_src.iterdir()):
            tf.add(f, arcname=f.name)

    c_src = root / "unit.c"
    c_src.write_text("int add(int a, int b) { return a + b * 3 + 7; }\n")
    cc_bin = shutil.which("cc") or shutil.which("gcc")

    def pace(interval_s, fn, key):
        nxt = time.monotonic()
        i = 0
        while not stop_evt.is_set():
            t0 = time.monotonic()
            ok = fn(i)
            dt = (time.monotonic() - t0) * 1000.0
            if ok:
                lat[key].append(dt)
            i += 1
            nxt += interval_s
            rem = nxt - time.monotonic()
            if rem > 0:
                stop_evt.wait(rem)
            elif rem < -interval_s * 2:
                nxt = time.monotonic()

    # 1. SQLite commits (40/s)
    db_path = root / "app.db"
    con = sqlite3.connect(db_path, check_same_thread=False)
    con.execute("PRAGMA journal_mode=WAL")
    con.execute("PRAGMA synchronous=NORMAL")
    con.execute("CREATE TABLE IF NOT EXISTS t (k INTEGER PRIMARY KEY, v TEXT)")
    con.commit()

    def do_db(i):
        con.execute("INSERT INTO t(v) VALUES (?)", (f"row-{i}",))
        con.commit()
        return True

    # 2. Unbuffered log writes (400/s)
    log_dir = root / "logs"
    log_dir.mkdir(exist_ok=True)
    log_fd = os.open(log_dir / "app.log", os.O_CREAT | os.O_WRONLY | os.O_APPEND, 0o644)
    line_bytes = (b"2026-12-24 INFO request processed status=200 latency=1.2ms " + b"a" * 180 + b"\n")

    def do_log(_i):
        os.write(log_fd, line_bytes)
        return True

    # 3. Unpack (5/s)
    unpack_base = root / "unpacked"
    unpack_base.mkdir(exist_ok=True)

    def do_unpack(i):
        dst = unpack_base / f"u{i}"
        dst.mkdir(exist_ok=True)
        with tarfile.open(tar_path, "r") as tf:
            tf.extractall(dst)
        with unpack_lock:
            unpack_q.append(dst)
        return True

    # 4. Delete (5/s)
    def do_delete(_i):
        with unpack_lock:
            dst = unpack_q.pop(0) if unpack_q else None
        if dst is None:
            return False
        shutil.rmtree(dst, ignore_errors=True)
        return True

    # 5. Compile (4/s)
    obj_dir = root / "objs"
    obj_dir.mkdir(exist_ok=True)

    def do_compile(i):
        if not cc_bin:
            return False
        out_o = obj_dir / f"u{i % 16}.o"
        r = subprocess.run([cc_bin, "-O0", "-c", str(c_src), "-o", str(out_o)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return r.returncode == 0

    threads = [
        threading.Thread(target=pace, args=(1.0 / 40.0, do_db, "db_commit"), daemon=True),
        threading.Thread(target=pace, args=(1.0 / 400.0, do_log, "log_write"), daemon=True),
        threading.Thread(target=pace, args=(1.0 / 5.0, do_unpack, "unpack"), daemon=True),
        threading.Thread(target=pace, args=(1.0 / 5.0, do_delete, "delete"), daemon=True),
        threading.Thread(target=pace, args=(1.0 / 4.0, do_compile, "compile"), daemon=True),
    ]
    for th in threads:
        th.start()
    time.sleep(duration_s)
    stop_evt.set()
    for th in threads:
        th.join(timeout=10)
    os.close(log_fd)
    con.close()
    return lat


def run_scan_total(broom, cache_dir, target_mount, full=False):
    cmd = ["unshare", "-m", "sh", "-c", f'mount --bind "$1" {SAVED} && exec "$2" agent scan' + (" full" if full else ""), "_", str(cache_dir), str(broom)]
    t0 = time.monotonic()
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=180)
    wall_ms = (time.monotonic() - t0) * 1000.0
    if r.returncode != 0:
        return {"ok": False, "wall_ms": round(wall_ms, 2), "error": r.stderr.strip()[:200]}
    last = json.loads(r.stdout.splitlines()[-1])
    total = None
    for tr in last.get("trees", []):
        if tr.get("n") == target_mount:
            total = tr.get("s")
            break
    return {"ok": True, "wall_ms": round(wall_ms, 2), "total_bytes": total, "quick": last.get("quick")}


def summarize_latencies(lat, duration_s):
    out = {}
    for k, vals in lat.items():
        if not vals:
            out[k] = {"ops": 0, "ops_per_s": 0.0, "p50_ms": None, "p95_ms": None, "p99_ms": None}
        else:
            out[k] = {
                "ops": len(vals),
                "ops_per_s": round(len(vals) / max(duration_s, 0.001), 2),
                "p50_ms": round(pct(vals, 50), 3),
                "p95_ms": round(pct(vals, 95), 3),
                "p99_ms": round(pct(vals, 99), 3),
            }
    return out


def run_mode(broom, mount_dir, duration_s, scan_every_s, mode, tmp_base):
    cache_dir = Path(tempfile.mkdtemp(dir=tmp_base, prefix=f"db-cache-{mode}-"))
    work_dir = Path(mount_dir) / f"work-{mode}"
    shutil.rmtree(work_dir, ignore_errors=True)
    work_dir.mkdir(parents=True, exist_ok=True)
    watcher = None
    try:
        if mode != "no_watcher":
            inc = "1" if mode == "watcher_incremental" else "0"
            env = os.environ | {"DISKBROOM_INCREMENTAL": inc}
            watcher = subprocess.Popen(
                ["unshare", "-m", "sh", "-c", f'mount --bind "$1" {SAVED} && exec "$2" agent watch', "_", str(cache_dir), str(broom)],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline and not (cache_dir / "watch.sock").exists():
                time.sleep(0.05)
            assert watcher.poll() is None and (cache_dir / "watch.sock").exists(), f"watcher failed to start for {mode}"

        # Warm cache with a full scan before the timed mixed window.
        run_scan_total(broom, cache_dir, str(mount_dir), full=True)
        os.sync()

        w_pid = watcher.pid if watcher else None
        cpu_before = proc_cpu_ms(w_pid) if w_pid else 0.0
        state_path = cache_dir / "watch.state"
        init_st = read_watch_session(state_path)
        last_sid = init_st["session_id"] if init_st else None
        lost_events = 0
        w_pss = []
        w_rss = []
        quick_scans = []
        stop_evt = threading.Event()

        def monitor():
            nonlocal last_sid, lost_events
            next_scan = time.monotonic() + scan_every_s
            while not stop_evt.is_set():
                if w_pid:
                    p, r = proc_pss_rss_kb(w_pid)
                    if p > 0:
                        w_pss.append(p)
                    if r > 0:
                        w_rss.append(r)
                    st = read_watch_session(state_path)
                    if st and last_sid is not None and st["session_id"] != last_sid:
                        lost_events += 1
                        last_sid = st["session_id"]
                    elif st and last_sid is None:
                        last_sid = st["session_id"]
                if time.monotonic() >= next_scan and not stop_evt.is_set():
                    qs = run_scan_total(broom, cache_dir, str(mount_dir), full=False)
                    quick_scans.append(qs)
                    next_scan = time.monotonic() + scan_every_s
                stop_evt.wait(0.5)

        mon_t = threading.Thread(target=monitor, daemon=True)
        mon_t.start()
        lat = run_steady_workers(work_dir, duration_s, stop_evt)
        mon_t.join(timeout=30)
        os.sync()
        time.sleep(0.2)
        cpu_ms = round(proc_cpu_ms(w_pid) - cpu_before, 1) if w_pid else 0.0

        # Final parity check: quick scan vs full scan after workload settles.
        final_quick = run_scan_total(broom, cache_dir, str(mount_dir), full=False)
        final_full = run_scan_total(broom, cache_dir, str(mount_dir), full=True)
        equals_full = (
            final_quick.get("ok")
            and final_full.get("ok")
            and final_quick.get("total_bytes") == final_full.get("total_bytes")
        )

        return {
            "mode": mode,
            "duration_s": duration_s,
            "workloads": summarize_latencies(lat, duration_s),
            "watcher_cpu_ms": cpu_ms,
            "watcher_pss_peak_mb": round(max(w_pss) / 1024.0, 2) if w_pss else 0.0,
            "watcher_rss_peak_mb": round(max(w_rss) / 1024.0, 2) if w_rss else 0.0,
            "lost_events": lost_events,
            "quick_scans": quick_scans,
            "quick_scan_median_ms": round(statistics.median([q["wall_ms"] for q in quick_scans if q.get("ok")]), 1) if any(q.get("ok") for q in quick_scans) else None,
            "quick_scan_p95_ms": round(pct([q["wall_ms"] for q in quick_scans if q.get("ok")], 95), 1) if any(q.get("ok") for q in quick_scans) else None,
            "final_quick": final_quick,
            "final_full": final_full,
            "final_quick_equals_full": bool(equals_full),
        }
    finally:
        if watcher:
            watcher.kill()
            watcher.wait()
        shutil.rmtree(work_dir, ignore_errors=True)
        shutil.rmtree(cache_dir, ignore_errors=True)


def render_tables(modes):
    lines = [
        "### Mixed workload summary",
        "",
        "| Mode | Watcher CPU ms | Watcher PSS peak MB | Lost events | Quick scan median ms | Quick scan p95 ms | Final quick == full |",
        "|---|---|---|---|---|---|---|",
    ]
    for m in modes:
        qm = f"{m['quick_scan_median_ms']:.1f}" if m["quick_scan_median_ms"] is not None else "—"
        q95 = f"{m['quick_scan_p95_ms']:.1f}" if m["quick_scan_p95_ms"] is not None else "—"
        lines.append(
            f"| {m['mode']} | {m['watcher_cpu_ms']:.1f} | {m['watcher_pss_peak_mb']:.2f} | {m['lost_events']} | {qm} | {q95} | {'yes' if m['final_quick_equals_full'] else 'NO'} |"
        )
    lines.extend([
        "",
        "### Per-workload throughput and latency",
        "",
        "| Mode | Workload | Ops/s | p50 ms | p95 ms | p99 ms |",
        "|---|---|---|---|---|---|",
    ])
    for m in modes:
        for w, s in m["workloads"].items():
            p50 = f"{s['p50_ms']:.2f}" if s["p50_ms"] is not None else "—"
            p95 = f"{s['p95_ms']:.2f}" if s["p95_ms"] is not None else "—"
            p99 = f"{s['p99_ms']:.2f}" if s["p99_ms"] is not None else "—"
            lines.append(f"| {m['mode']} | {w} | {s['ops_per_s']:.1f} | {p50} | {p95} | {p99} |")
    return "\n".join(lines)


def self_test():
    with tempfile.TemporaryDirectory() as tmp:
        # Test watch.state parser.
        st = Path(tmp) / "watch.state"
        st.write_bytes(WATCH_MAGIC + struct.pack("<QQIII", 12345, 7, 1, 2, 3))
        parsed = read_watch_session(st)
        assert parsed == {"session_id": 12345, "stamp": 7, "disks": 1, "dirs": 2, "files": 3}, parsed
        # Test 1.5s steady workers dry run.
        stop = threading.Event()
        lat = run_steady_workers(tmp, 1.5, stop)
        summary = summarize_latencies(lat, 1.5)
        for k in ("db_commit", "log_write", "unpack", "delete"):
            assert summary[k]["ops"] > 0, f"{k} had 0 ops: {summary}"
        md = render_tables([{
            "mode": "no_watcher",
            "watcher_cpu_ms": 0.0,
            "watcher_pss_peak_mb": 0.0,
            "lost_events": 0,
            "quick_scan_median_ms": 12.3,
            "quick_scan_p95_ms": 15.6,
            "final_quick_equals_full": True,
            "workloads": summary,
        }])
        assert "| no_watcher |" in md and "db_commit" in md
    print("ok")
    return 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser(description="60 s steady mixed workload benchmark with watcher comparison.")
    ap.add_argument("diskbroom")
    ap.add_argument("out")
    ap.add_argument("--duration", type=int, default=60)
    ap.add_argument("--scan-every", type=int, default=10)
    ap.add_argument("--tmp-base", default=os.environ.get("TMP_BASE", "/var/tmp"))
    a = ap.parse_args()
    if os.geteuid() != 0:
        sys.exit("mixed.py needs root for loopback ext4 and fanotify watcher")

    tmp = tempfile.mkdtemp(dir=a.tmp_base, prefix="diskbroom-mixed-")
    img = os.path.join(tmp, "disk.img")
    mnt = os.path.join(tmp, "mnt")
    os.mkdir(mnt)
    Path(SAVED).mkdir(parents=True, exist_ok=True)
    try:
        subprocess.run(["truncate", "-s", "2G", img], check=True)
        subprocess.run(["mkfs.ext4", "-q", img], check=True)
        subprocess.run(["mount", "-o", "loop", img, mnt], check=True)
        modes = []
        for mode in ("no_watcher", "watcher_normal", "watcher_incremental"):
            modes.append(run_mode(a.diskbroom, mnt, a.duration, a.scan_every, mode, tmp))
        report = {
            "date": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
            "kernel": platform.release(),
            "arch": platform.machine(),
            "cores": os.cpu_count(),
            "duration_s": a.duration,
            "scan_every_s": a.scan_every,
            "modes": modes,
        }
        Path(a.out).parent.mkdir(parents=True, exist_ok=True)
        Path(a.out).write_text(json.dumps(report, indent=1) + "\n")
        print(render_tables(modes))
    finally:
        subprocess.run(["umount", mnt], stderr=subprocess.DEVNULL)
        shutil.rmtree(tmp, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
