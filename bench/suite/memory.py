#!/usr/bin/env python3
"""Peak process-tree memory (PSS sampled every 5 ms + cgroup v2 memory.peak) across full, quick, and folder scans.

Usage: memory.py DISKBROOM TOOLS OUT.json DIR [--full-root /] [--rounds 5] [--seed 1] [--timeout 300]
       memory.py --self-test
"""
import argparse, datetime, json, os, platform, random, re, shutil, signal, statistics, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SAVED = "/var/cache/diskbroom"
SAMPLE_S = 0.005


def pct(vals, p):
    if not vals:
        return None
    s = sorted(vals)
    k = (len(s) - 1) * p / 100.0
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def read_smaps_pss_rss(pid):
    try:
        text = Path(f"/proc/{pid}/smaps_rollup").read_text()
    except OSError:
        return 0, 0
    pss = rss = 0
    for line in text.splitlines():
        if line.startswith("Pss:"):
            pss = int(line.split()[1])
        elif line.startswith("Rss:"):
            rss = int(line.split()[1])
    return pss, rss


def tree_pids(root_pid):
    """All PIDs in the process tree rooted at root_pid (by pgrp or PPid lineage)."""
    children = {}
    pgrp_match = set()
    try:
        entries = os.listdir("/proc")
    except OSError:
        return {root_pid}
    for name in entries:
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            stat = Path(f"/proc/{pid}/stat").read_text()
            rest = stat[stat.rfind(")") + 2 :].split()
            ppid = int(rest[1])
            pgrp = int(rest[2])
        except (OSError, IndexError, ValueError):
            continue
        children.setdefault(ppid, []).append(pid)
        if pgrp == root_pid:
            pgrp_match.add(pid)
    found = {root_pid} | pgrp_match
    stack = list(found)
    while stack:
        cur = stack.pop()
        for ch in children.get(cur, ()):
            if ch not in found:
                found.add(ch)
                stack.append(ch)
    return found


def tree_pss_rss(root_pid):
    """PSS and RSS of the tree, and the PSS of its first process alone."""
    parts = {pid: read_smaps_pss_rss(pid) for pid in tree_pids(root_pid)}
    return sum(p for p, _ in parts.values()), sum(r for _, r in parts.values()), parts[root_pid][0]


def cgroup_v2_base():
    cg = Path("/sys/fs/cgroup")
    if not (cg / "cgroup.controllers").exists():
        return None
    try:
        rel = ""
        for line in Path("/proc/self/cgroup").read_text().splitlines():
            if line.startswith("0::"):
                rel = line[3:].strip().lstrip("/")
                break
        base = cg / rel if rel else cg
        if os.access(base, os.W_OK):
            return base
        if os.access(cg, os.W_OK):
            return cg
    except OSError:
        pass
    return None


def run_sampled(cmd, stdin_bytes=b"", env=None, timeout=300, use_cgroup=True):
    """Run cmd in its own session, sampling process-tree PSS every 5 ms + cgroup v2 memory.peak if available."""
    cg_dir = None
    if use_cgroup:
        base = cgroup_v2_base()
        if base is not None:
            cand = base / f"diskbroom-mem-{os.getpid()}-{time.monotonic_ns()}"
            try:
                cand.mkdir()
                cg_dir = cand
            except OSError:
                cg_dir = None

    stdin_f = tempfile.TemporaryFile()
    if stdin_bytes:
        stdin_f.write(stdin_bytes)
        stdin_f.seek(0)
    t0 = time.monotonic()
    p = subprocess.Popen(
        cmd,
        stdin=stdin_f,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        env=env,
        start_new_session=True,
    )
    if cg_dir is not None:
        try:
            (cg_dir / "cgroup.procs").write_text(f"{p.pid}\n")
        except OSError:
            pass

    peak_pss = 0
    peak_rss = 0
    peak_own = 0
    samples = 0
    timed_out = False
    while p.poll() is None:
        pss, rss, own = tree_pss_rss(p.pid)
        peak_own = max(peak_own, own)
        if pss > peak_pss:
            peak_pss = pss
        if rss > peak_rss:
            peak_rss = rss
        samples += 1
        if time.monotonic() - t0 > timeout:
            timed_out = True
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except OSError:
                p.kill()
            break
        time.sleep(SAMPLE_S)
    rc = p.wait()
    wall_ms = (time.monotonic() - t0) * 1000.0
    stdin_f.close()

    cg_peak_kb = None
    if cg_dir is not None:
        peak_file = cg_dir / "memory.peak"
        if peak_file.exists():
            try:
                cg_peak_kb = int(peak_file.read_text().strip()) / 1024.0
            except (OSError, ValueError):
                cg_peak_kb = None
        try:
            cg_dir.rmdir()
        except OSError:
            pass

    if timed_out:
        return {"status": f"timed out after {timeout}s"}
    if rc != 0:
        return {"status": f"exit {rc}"}
    return {
        "status": "ok",
        "wall_ms": round(wall_ms, 2),
        "peak_pss_kb": peak_pss,
        "peak_rss_kb": peak_rss,
        "peak_own_pss_kb": peak_own,
        "cgroup_peak_kb": round(cg_peak_kb, 1) if cg_peak_kb is not None else None,
        "samples": samples,
    }


def tool_cmds(broom, tools_dir, target, mode):
    t = Path(tools_dir)
    out = {}
    if mode == "folder":
        out["diskbroom"] = ([broom, "agent", "folder"], (json.dumps({"path": target}) + "\n").encode())
    elif mode == "full":
        out["diskbroom"] = ([broom, "agent", "scan", "full"], b"")
    elif mode == "quick":
        out["diskbroom"] = ([broom, "agent", "scan"], b"")
    if mode in ("folder", "full"):
        out["du"] = (["du", "-xs", "--block-size=1", target], b"")
        if (t / "gdu").exists():
            out["gdu"] = ([str(t / "gdu"), "-x", "-n", "-s", "-p", "-c", "--no-prefix", target], b"")
        if (t / "ncdu").exists():
            out["ncdu"] = ([str(t / "ncdu"), "-x", "-0", "-o", "/dev/null", target], b"")
        if (t / "dua").exists():
            out["dua"] = ([str(t / "dua"), "-x", "-f", "bytes", "aggregate", target, "/dev/null"], b"")
        if (t / "dust").exists():
            out["dust"] = ([str(t / "dust"), "-x", "-P", "-c", "-b", "-d", "0", "-o", "b", target], b"")
    return out


def machine_info(broom, tools_dir):
    t = Path(tools_dir)
    ver_cmds = {
        "diskbroom": [broom, "--version"],
        "du": ["du", "--version"],
        "gdu": [str(t / "gdu"), "-v"],
        "ncdu": [str(t / "ncdu"), "-V"],
        "dua": [str(t / "dua"), "-V"],
        "dust": [str(t / "dust"), "-V"],
    }
    versions = {}
    for k, c in ver_cmds.items():
        if Path(c[0]).exists() or shutil.which(c[0]):
            try:
                r = subprocess.run(c, capture_output=True, text=True, timeout=10)
                m = re.search(r"\d+\.\d+(\.\d+)?", r.stdout + r.stderr)
                if m:
                    versions[k] = m.group(0)
            except Exception:
                pass
    cpu = ""
    try:
        out = subprocess.check_output(["lscpu"], text=True)
        m = re.search(r"Model name:\s+(.+)", out)
        if m:
            cpu = m.group(1).strip()
    except Exception:
        pass
    ram_gb = None
    try:
        m = re.search(r"MemTotal:\s+(\d+)", Path("/proc/meminfo").read_text())
        if m:
            ram_gb = round(int(m.group(1)) / 1048576.0, 1)
    except OSError:
        pass
    return {
        "date": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cpu": cpu,
        "cores": os.cpu_count(),
        "ram_gb": ram_gb,
        "versions": versions,
    }


def fresh_cache(tmp):
    cache = Path(tmp) / "cache"
    shutil.rmtree(cache, ignore_errors=True)
    cache.mkdir(parents=True, exist_ok=True)
    if os.geteuid() == 0:
        Path(SAVED).mkdir(parents=True, exist_ok=True)
        subprocess.run(["umount", SAVED], stderr=subprocess.DEVNULL)
        subprocess.run(["mount", "-t", "tmpfs", "tmpfs", SAVED], check=True)


def render_table(mode, target, results):
    lines = [
        f"### {mode} scan (`{target}`)",
        "",
        "| Tool | PSS median MB | PSS p95 MB | Without helper programs MB | Cgroup peak median MB | Wall median ms | Wall p95 ms |",
        "|---|---|---|---|---|---|---|",
    ]
    rows = []
    for name, data in results.items():
        ok = [r for r in data["runs"] if r.get("status") == "ok"]
        if not ok:
            rows.append((1e18, f"| {name} | — | — | — | — | — | {data['runs'][0].get('status', 'error') if data['runs'] else 'none'} |"))
            continue
        pss_m = statistics.median([r["peak_pss_kb"] / 1024.0 for r in ok])
        pss_95 = pct([r["peak_pss_kb"] / 1024.0 for r in ok], 95)
        own = statistics.median([r["peak_own_pss_kb"] / 1024.0 for r in ok])
        cgs = [r["cgroup_peak_kb"] / 1024.0 for r in ok if r.get("cgroup_peak_kb") is not None]
        cg_s = f"{statistics.median(cgs):.1f}" if cgs else "n/a"
        w_m = statistics.median([r["wall_ms"] for r in ok])
        w_95 = pct([r["wall_ms"] for r in ok], 95)
        rows.append((pss_m, f"| {name} | {pss_m:.1f} | {pss_95:.1f} | {own:.1f} | {cg_s} | {w_m:.1f} | {w_95:.1f} |"))
    for _, line in sorted(rows, key=lambda x: x[0]):
        lines.append(line)
    return "\n".join(lines)


def self_test():
    # Spawn a Python parent allocating ~12 MiB and a child allocating ~8 MiB for 0.15 s.
    code = (
        "import subprocess, sys, time\n"
        "a = bytearray(12 * 1024 * 1024)\n"
        "for i in range(0, len(a), 4096): a[i] = 1\n"
        "c = subprocess.Popen([sys.executable, '-c', "
        "'import time; b = bytearray(8*1024*1024);\\n"
        "for i in range(0, len(b), 4096): b[i] = 2\\n"
        "time.sleep(0.15)'])\n"
        "time.sleep(0.15)\n"
        "c.wait()\n"
    )
    res = run_sampled([sys.executable, "-c", code], timeout=10, use_cgroup=False)
    assert res["status"] == "ok", res
    assert res["samples"] >= 5, res
    assert res["peak_pss_kb"] >= 14000, f"expected >= 14 MiB tree PSS, got {res}"
    assert abs(pct([10, 20, 30, 40, 50], 95) - 48.0) < 1e-6
    md = render_table("folder", "/tmp", {"demo": {"runs": [res]}})
    assert "| demo |" in md and "PSS median MB" in md
    print("ok")
    return 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser(description="Measure process-tree peak PSS (5 ms) and cgroup v2 memory.peak.")
    ap.add_argument("diskbroom")
    ap.add_argument("tools")
    ap.add_argument("out")
    ap.add_argument("dir")
    ap.add_argument("--full-root", default="/")
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=300)
    a = ap.parse_args()

    if os.geteuid() == 0 and os.environ.get("DISKBROOM_MEM_PRIVATE") != "1":
        os.environ["DISKBROOM_MEM_PRIVATE"] = "1"
        os.execvp("unshare", ["unshare", "-m", "--propagation", "private", sys.executable, *sys.argv])

    rng = random.Random(a.seed)
    info = {
        **machine_info(a.diskbroom, a.tools),
        "sample_ms": int(SAMPLE_S * 1000),
        "rounds": a.rounds,
        "seed": a.seed,
        "cgroup_v2": cgroup_v2_base() is not None,
        "modes": {},
    }

    with tempfile.TemporaryDirectory() as tmp:
        env = os.environ | {"LC_ALL": "C.UTF-8", "XDG_CACHE_HOME": str(Path(tmp) / "cache")}
        for mode, target in [("folder", a.dir), ("full", a.full_root), ("quick", a.full_root)]:
            cmds = tool_cmds(a.diskbroom, a.tools, target, mode)
            names = list(cmds)
            mode_res = {n: {"runs": []} for n in names}
            if mode == "quick":
                # Seed cache with one full scan so quick scan exercises cached recall.
                fresh_cache(tmp)
                subprocess.run([a.diskbroom, "agent", "scan", "full"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env, timeout=a.timeout)
            for r in range(a.rounds):
                for name in rng.sample(names, len(names)):
                    if mode != "quick":
                        fresh_cache(tmp)
                    cmd, stdin_b = cmds[name]
                    res = run_sampled(cmd, stdin_bytes=stdin_b, env=env, timeout=a.timeout)
                    res["round"] = r + 1
                    mode_res[name]["runs"].append(res)
            info["modes"][mode] = {"target": target, "tools": mode_res}
            print(render_table(mode, target, mode_res))
            print()

    Path(a.out).parent.mkdir(parents=True, exist_ok=True)
    Path(a.out).write_text(json.dumps(info, indent=1) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
