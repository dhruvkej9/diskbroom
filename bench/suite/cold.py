#!/usr/bin/env python3
"""Cold-cache benchmark (sync + drop_caches=3 before each run) across deep, 1,000x150, and 100k flat trees.

Usage: cold.py DISKBROOM TOOLS OUT.json FIXTURE_DIR [--rounds 7] [--seed 1] [--timeout 300]
       cold.py --self-test
"""
import argparse, datetime, json, os, platform, random, re, shutil, signal, statistics, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SAVED = "/var/cache/diskbroom"
COLUMNS = ["round", "place_in_round", "wall_ms", "cpu_ms", "faults", "switches", "peak_kb", "total", "minus_du"]


def pct(vals, p):
    if not vals:
        return None
    s = sorted(vals)
    k = (len(s) - 1) * p / 100.0
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def ensure_launch():
    exe = HERE / "launch"
    src = HERE / "launch.c"
    if not exe.exists() or exe.stat().st_mtime < src.stat().st_mtime:
        subprocess.run(["cc", "-O2", "-o", str(exe), str(src)], check=True)
    return exe


def ensure_fixtures(base):
    base = Path(base)
    base.mkdir(parents=True, exist_ok=True)
    trees = {}

    # 1. Deep tree: 300 levels x 100 files = 30,000 files
    deep = base / "deep"
    if not deep.exists():
        cur = deep
        for lv in range(300):
            cur = cur / f"l{lv:03d}"
            cur.mkdir(parents=True, exist_ok=True)
            for i in range(100):
                (cur / f"f{i:03d}").write_bytes(b"d" * 64)
    trees["deep"] = deep

    # 2. 1,000 folders with 150 files = 150,000 files
    dist = base / "dist150k"
    if not dist.exists():
        dist.mkdir(parents=True, exist_ok=True)
        for d in range(1000):
            sub = dist / f"d{d:04d}"
            sub.mkdir(exist_ok=True)
            for i in range(150):
                (sub / f"f{i:03d}").write_bytes(b"w" * 64)
    trees["dist150k"] = dist

    # 3. One folder with 100,000 files
    flat = base / "flat100k"
    if not flat.exists():
        flat.mkdir(parents=True, exist_ok=True)
        for i in range(100_000):
            (flat / f"f{i:06d}").write_bytes(b"f" * 64)
    trees["flat100k"] = flat

    return trees


def first_number(p):
    return int(re.search(r"\d+", p.read_text())[0])


def last_json(p):
    return json.loads(p.read_text().splitlines()[-1])


def tool_specs(broom, tools_dir, target):
    t = Path(tools_dir)
    specs = {
        "du": (["du", "-xs", "--block-size=1", str(target)], first_number),
        "diskbroom": ([broom, "agent", "folder"], lambda p: last_json(p)["node"]["s"]),
    }
    if (t / "gdu").exists():
        specs["gdu"] = ([str(t / "gdu"), "-x", "-n", "-s", "-p", "-c", "--no-prefix", str(target)], first_number)
    if (t / "ncdu").exists():
        specs["ncdu"] = ([str(t / "ncdu"), "-x", "-0", "-o", "/dev/null", str(target)], None)
    if (t / "dua").exists():
        specs["dua"] = (
            [str(t / "dua"), "-x", "-f", "bytes", "aggregate", str(target), "/dev/null"],
            lambda p: int(re.search(r"(\d+) +b +total", p.read_text())[1]),
        )
    if (t / "dust").exists():
        specs["dust"] = ([str(t / "dust"), "-x", "-P", "-c", "-b", "-d", "0", "-o", "b", str(target)], first_number)
    return specs


def drop_caches():
    os.sync()
    Path("/proc/sys/vm/drop_caches").write_text("3")


def run_once(launch_exe, cmd, ask_file, tmp, timeout=300):
    out_f = Path(tmp) / "out"
    err_f = Path(tmp) / "err"
    env = os.environ | {"LC_ALL": "C.UTF-8", "XDG_CACHE_HOME": str(Path(tmp) / "cache")}
    with open(out_f, "wb") as o, open(err_f, "wb") as e:
        p = subprocess.Popen([str(launch_exe), "once", str(ask_file), *cmd], stdout=o, stderr=e, env=env, start_new_session=True)
        try:
            p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            p.wait()
            return f"timed out after {timeout}s", out_f
    lines = err_f.read_text(errors="replace").splitlines()
    if not lines:
        return "no timing output", out_f
    try:
        wall, cpu, faults, switches, peak, own, status = map(float, lines[-1].split())
    except ValueError:
        return f"bad timing line: {lines[-1]}", out_f
    if status != 0:
        return f"exit {int(status)}", out_f
    return {"wall": wall, "cpu": cpu, "faults": int(faults), "switches": int(switches), "peak": int(peak), "own": int(own)}, out_f


def render_table(tree_name, tools_res):
    lines = [
        f"### Cold cache: `{tree_name}`",
        "",
        "| Tool | Median ms | p95 ms | Min-max ms | CPU median ms | Peak MB | Page faults |",
        "|---|---|---|---|---|---|---|",
    ]
    rows = []
    for name, data in tools_res.items():
        if data["status"] != "ok" or not data["runs"]:
            rows.append((1e18, f"| {name} | — | — | — | — | — | {data['status']} |"))
            continue
        walls = [r[2] for r in data["runs"]]
        cpus = [r[3] for r in data["runs"]]
        faults = [r[4] for r in data["runs"]]
        peaks = [r[6] for r in data["runs"]]
        med = statistics.median(walls)
        p95 = pct(walls, 95)
        rows.append((
            med,
            f"| {name} | {med:.1f} | {p95:.1f} | {min(walls):.1f}-{max(walls):.1f} | {statistics.median(cpus):.1f} | {max(peaks) / 1024:.1f} | {int(statistics.median(faults))} |",
        ))
    for _, line in sorted(rows, key=lambda x: x[0]):
        lines.append(line)
    return "\n".join(lines)


def self_test():
    exe = ensure_launch()
    with tempfile.TemporaryDirectory() as tmp:
        ask = Path(tmp) / "ask"
        ask.write_text("")
        res, out_f = run_once(exe, ["du", "-xs", "--block-size=1", tmp], ask, tmp, timeout=10)
        assert isinstance(res, dict) and res["wall"] >= 0, res
        assert first_number(out_f) >= 0
        assert abs(pct([10, 20, 30, 40, 50, 60, 70], 95) - 67.0) < 1e-6
        md = render_table("deep", {"du": {"status": "ok", "runs": [[1, 1, res["wall"], res["cpu"], res["faults"], res["switches"], res["peak"], 4096, 0]]}})
        assert "| du |" in md and "p95 ms" in md
    print("ok")
    return 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser(description="Cold-cache comparison across deep, dist150k, and flat100k.")
    ap.add_argument("diskbroom")
    ap.add_argument("tools")
    ap.add_argument("out")
    ap.add_argument("fixture_dir")
    ap.add_argument("--rounds", type=int, default=7)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=300)
    a = ap.parse_args()
    if os.geteuid() != 0:
        sys.exit("cold.py needs root for drop_caches=3")

    exe = ensure_launch()
    trees = ensure_fixtures(a.fixture_dir)
    rng = random.Random(a.seed)
    report = {
        "date": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cores": os.cpu_count(),
        "cache": "cold",
        "rounds": a.rounds,
        "seed": a.seed,
        "columns": COLUMNS,
        "trees": [],
    }

    with tempfile.TemporaryDirectory(dir="/dev/shm") as tmp:
        for tname, tpath in trees.items():
            ask = Path(tmp) / "ask"
            ask.write_text(json.dumps({"path": str(tpath)}) + "\n")
            specs = tool_specs(a.diskbroom, a.tools, tpath)
            names = list(specs)
            res_map = {n: {"status": "ok", "total": None, "runs": []} for n in names}
            du_total = None
            for rnd in range(1, a.rounds + 1):
                order = rng.sample(names, len(names))
                for place, name in enumerate(order, 1):
                    if res_map[name]["status"] != "ok":
                        continue
                    shutil.rmtree(Path(tmp) / "cache", ignore_errors=True)
                    (Path(tmp) / "cache").mkdir(parents=True, exist_ok=True)
                    drop_caches()
                    cmd, total_fn = specs[name]
                    r, out_f = run_once(exe, cmd, ask if name == "diskbroom" else "/dev/null", tmp, timeout=a.timeout)
                    if isinstance(r, str):
                        res_map[name]["status"] = r
                        continue
                    tot = total_fn(out_f) if total_fn else None
                    if name == "du" and tot is not None:
                        du_total = tot
                    if tot is not None:
                        res_map[name]["total"] = tot
                    minus = (tot - du_total) if (tot is not None and du_total is not None) else None
                    res_map[name]["runs"].append([rnd, place, round(r["wall"], 2), round(r["cpu"], 2), r["faults"], r["switches"], r["peak"], tot, minus])
            report["trees"].append({"name": tname, "path": str(tpath), "tools": res_map})
            print(render_table(tname, res_map))
            print()

    Path(a.out).parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(report, indent=1)
    text = re.sub(r"\[\s+(-?[\d.]+,[^\[\]]*?)\s+\]", lambda m: "[" + re.sub(r"\s+", " ", m.group(1)) + "]", text)
    Path(a.out).write_text(text + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
