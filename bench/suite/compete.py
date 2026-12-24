#!/usr/bin/env python3
"""The size of a folder with diskbroom and with other tools: time, CPU, memory, and whether the totals agree with du.

compete.py DISKBROOM TOOLS OUT.json DIR...   TOOLS is a folder with dust, dua, gdu, ncdu, duc, qdirstat-cache-writer,
and, when the system lacks them, lib/ (libtokyocabinet for duc) and uri/usr/share/perl5 (URI::Escape for QDirStat).

Reads only. Run it as root, so that every tool can read every folder. Root gets a private view of the mounts, where
data saved by earlier diskbroom scans is hidden and, for DIR /, all other disks are unmounted. Nobody else sees that.
"""
import argparse, collections, datetime, json, os, platform, random, re, shutil, signal, statistics, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SAVED = "/var/cache/diskbroom"
COLUMNS = ["round", "place_in_round", "wall_ms", "cpu_ms", "faults", "switches", "peak_kb", "total", "minus_du"]


def last_json(p):
    return json.loads(p.read_text().splitlines()[-1])


def first_number(p):
    return int(re.search(r"\d+", p.read_text())[0])


def ncdu_total(p):
    """Adds up an export, a file with several names once."""
    total, seen = 0, set()
    with open(p, errors="replace") as f:
        for line in f:
            size = re.search(r'"dsize":(\d+)', line)
            if not size:
                continue
            if '"hlnkc":true' in line or '"nlink":' in line:
                ino = re.search(r'"ino":(\d+)', line)[1]
                if ino in seen:
                    continue
                seen.add(ino)
            total += int(size[1])
    return total


def qdirstat_total(p):
    """Adds up a cache file. It has lengths, and disk blocks only for sparse files."""
    total = 0
    with open(p, errors="replace") as f:
        for line in f:
            # A name can look like any other field, so the line is read from its end.
            m = re.search(r"\t(\d+)\t0x[0-9a-f]+((?:\t(?:blocks|links): \d+)*)$", line)
            if m and line[0] != "#":
                more = dict(re.findall(r"(\w+): (\d+)", m[2]))
                size = int(more["blocks"]) * 512 if "blocks" in more else int(m[1])
                total += size / int(more.get("links", 1))
    return round(total)


def tools(broom, folder, tmp, d):
    """name: (version command, command, how to get its total). The last one gets the file with the output."""
    t, out = Path(folder), tmp / "made"
    env = {"LD_LIBRARY_PATH": f"{t}/lib"}
    all_ = {
        "diskbroom": ([broom, "--version"], [broom, "agent", "folder"], lambda p: last_json(p)["node"]["s"]),
        "du": (["du", "--version"], ["du", "-xs", "--block-size=1", d], first_number),
        "dust": ([t / "dust", "-V"], [t / "dust", "-x", "-P", "-c", "-b", "-d", "0", "-o", "b", d], first_number),
        # With one folder dua lists what is in it. A second input makes it print one line for each input.
        "dua": ([t / "dua", "-V"], [t / "dua", "-x", "-f", "bytes", "aggregate", d, "/dev/null"],
                lambda p: int(re.search(r"(\d+) +b +total", p.read_text())[1])),
        "gdu": ([t / "gdu", "-v"], [t / "gdu", "-x", "-n", "-s", "-p", "-c", "--no-prefix", d], first_number),
        "ncdu": ([t / "ncdu", "-V"], [t / "ncdu", "-x", "-0", "-o", "/dev/null", d], None),
        "duc": ([t / "duc", "--version"], [t / "duc", "index", "-x", "-H", "-d", out, d],
                lambda p: int(subprocess.run([t / "duc", "info", "-b", "-d", out], env=os.environ | env, check=True,
                                             capture_output=True, text=True).stdout.splitlines()[-1].split()[4])),
        "qdirstat": (None, [t / "qdirstat-cache-writer", d, out], lambda p: qdirstat_total(out)),
    }
    if d == "/":
        all_["scan full"] = (None, [broom, "agent", "scan", "full"], lambda p: next(
            x for x in last_json(p)["trees"] if x["n"] == "/")["s"])
    return all_


def run(command, ask, tmp, mode="once", limit=300):
    """One run. Returns its numbers, or a text that says why it failed."""
    env = os.environ | {"LC_ALL": "C.UTF-8", "XDG_CACHE_HOME": str(tmp / "cache")}
    if Path(command[0]).name == "duc":
        env["LD_LIBRARY_PATH"] = f"{Path(command[0]).parent}/lib"
    if Path(command[0]).name == "qdirstat-cache-writer":
        env["PERL5LIB"] = f"{Path(command[0]).parent}/uri/usr/share/perl5"
    with open(tmp / "out", "wb") as o, open(tmp / "err", "wb") as e:
        p = subprocess.Popen([HERE / "launch", mode, ask, *command], stdout=o, stderr=e, env=env, start_new_session=True)
        try:
            p.wait(limit)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            p.wait()
            return f"stopped after {limit} s"
    *said, numbers = (tmp / "err").read_text(errors="replace").strip().splitlines()
    wall, cpu, faults, switches, peak, own, status = map(float, numbers.split())
    if status:
        return f"exit {status:.0f}: " + (" ".join(said).strip()[-160:] or "no message")
    return {"wall": wall, "cpu": cpu, "faults": int(faults), "switches": int(switches), "peak": int(peak), "own": int(own)}


def fresh(tmp):
    """Nothing saved from one run may help the next."""
    (tmp / "made").unlink(missing_ok=True)
    shutil.rmtree(tmp / "cache", ignore_errors=True)
    if os.geteuid() == 0:
        subprocess.run(["umount", SAVED], stderr=subprocess.DEVNULL)
        subprocess.run(["mount", "-t", "tmpfs", "none", SAVED], check=True)


def attempt(name, tool, ask, tmp, mode, a):
    fresh(tmp)
    if a.cold:
        os.sync()
        Path("/proc/sys/vm/drop_caches").write_text("3")
    r = run(tool[1], ask, tmp, mode, a.timeout)
    if isinstance(r, str):
        return r
    try:
        if name == "ncdu" and mode == "peak":
            # ncdu shows a total only on its screen. An export has it, but writing one takes time, so timed runs do without.
            made = run([x if x != "/dev/null" else tmp / "made" for x in tool[1]], ask, tmp, "once", a.timeout)
            if isinstance(made, str):
                return made
            r["total"] = ncdu_total(tmp / "made")
        elif tool[2]:
            r["total"] = tool[2](tmp / "out")
    except Exception as e:
        return f"no total: {type(e).__name__} {e}"
    if name == "scan full":
        r["trees"] = len(last_json(tmp / "out")["trees"])
    return r


def lengths(top):
    """The lengths of all files and folders on one filesystem, a file with several names shared between them.
    Files with holes count by their blocks, as in a QDirStat cache file."""
    first = os.lstat(top)
    total, todo = first.st_size, [top]
    while todo:
        try:
            with os.scandir(todo.pop()) as found:
                for x in found:
                    s = x.stat(follow_symlinks=False)
                    if s.st_dev == first.st_dev:
                        folder = x.is_dir(follow_symlinks=False)
                        holes = 0 < s.st_blocks * 512 < s.st_size
                        total += (s.st_blocks * 512 if holes else s.st_size) / (1 if folder else s.st_nlink)
                        if folder:
                            todo.append(x.path)
        except FileNotFoundError:
            pass  # gone since it was listed
    return round(total)


def why(diff, root, shorter, slack):
    """The reason for a difference from du, when the numbers prove one. slack is what files in use may change."""
    if diff == 0:
        return "yes"
    if diff == -root:
        return "yes, without the block of the folder itself"
    if abs(diff) <= slack:
        return "yes, within 0.1% on a disk in use"
    if abs(diff - shorter) <= slack:
        return "no, adds up file lengths"
    return "no, UNEXPLAINED"


def compare(d, a, tmp, rng):
    ask = tmp / "ask"
    ask.write_text(json.dumps({"path": d}))
    number = lambda *flags: int(subprocess.run(["du", "-xs", *flags, d], capture_output=True, text=True, check=not a.live).stdout.split()[0])
    all_, state, notes = tools(a.diskbroom, a.tools, tmp, d), {}, []
    missing = [n for n, t in all_.items() if not shutil.which(t[1][0])]
    names = [n for n in all_ if n not in missing]
    runs, failed, own = collections.defaultdict(list), {}, {}
    for turn in range(a.rounds + 1):  # turn 0 warms up and is not timed
        order = rng.sample(names, len(names))
        got = {}
        for place, n in enumerate(order):
            if n in failed:
                continue
            r = attempt(n, all_[n], ask, tmp, "once" if turn else "peak", a)
            if isinstance(r, str):
                failed[n] = r
            else:
                got[n] = r | {"place": place}
        ref = got.get("du", {}).get("total")
        for n, r in got.items():
            diff = r["total"] - ref if ref is not None and "total" in r else None
            if turn == 0:
                own[n] = r["own"]
                state[n] = [r.get("total"), diff]
                if r.get("trees", 1) > 1:
                    notes.append(f"COVERAGE DIFFERS: {n} walked {r['trees']} disks, the others one")
            else:
                runs[n].append([turn, r["place"], round(r["wall"], 2), round(r["cpu"], 2), r["faults"], r["switches"], r["peak"], r.get("total"), diff])
        print(f"{d} round {turn}/{a.rounds}", file=sys.stderr, flush=True)
    root = os.lstat(d).st_blocks * 512
    blocks = number("--block-size=1")
    shorter = lengths(d) - blocks
    slack = blocks // 1000 if a.live else 0
    result = {}
    for n in all_:
        if n in missing:
            result[n] = {"status": "not installed"}
        elif n in failed:
            result[n] = {"status": "FAILED", "reason": failed[n].replace(str(tmp), "TMP").replace(a.tools, "TOOLS")}
        else:
            diffs = [r[-1] for r in runs[n] if r[-1] is not None] or [x for x in state[n][1:] if x is not None]
            diff = round(statistics.median(diffs)) if diffs else None
            result[n] = {"status": "ok", "total": state[n][0], "minus_du": diff,
                         "agrees": why(diff, root, shorter, slack) if diffs else "du failed", "own_peak_kb": own[n], "runs": runs[n]}
    kind = subprocess.run(["findmnt", "-no", "FSTYPE", "-T", d], capture_output=True, text=True).stdout.strip()
    return {"name": "/" if d == "/" else Path(d).name, "filesystem": kind, "inodes": number("--inodes"), "folder_block": root,
            "lengths_minus_blocks": shorter, "notes": notes, "tools": result}


def table(t):
    rows = []
    for n, r in t["tools"].items():
        if r["status"] != "ok":
            rows.append((1e18, f"| {n} | {r['status']} {r.get('reason', '')} | | | | | | | |"))
            continue
        col = lambda i: [x[i] for x in r["runs"]]
        m = statistics.median
        rows.append((m(col(2)), f"| {n} | {m(col(2)):.1f} | {min(col(2)):.1f}-{max(col(2)):.1f} | {m(col(3)):.1f} | {max(col(6)) / 1024:.1f} "
                     f"| {m(col(4)):.0f} | {m(col(5)):.0f} | {r['minus_du']} | {r['agrees']} |"))
    head = f"\n{t['name']}: {t['inodes']} files and folders, {t['filesystem']}\n" + "".join(x + "\n" for x in t["notes"])
    return head + ("\n| Tool | Median ms | Min-max | CPU ms | Peak MB | Page faults | Switches | Bytes minus du | Agrees with du |\n"
                   "|---|---|---|---|---|---|---|---|---|\n") + "\n".join(x for _, x in sorted(rows))


def machine(a):
    cpu = re.search(r"Model name: *(.*)", subprocess.run(["lscpu"], capture_output=True, text=True).stdout)
    ram = int(re.search(r"MemTotal: *(\d+)", Path("/proc/meminfo").read_text())[1]) / 1048576
    versions = {}
    for n, (ask, _, _) in tools(a.diskbroom, a.tools, Path("/nonexistent"), "").items():
        if ask and shutil.which(ask[0]):
            env = os.environ | ({"LD_LIBRARY_PATH": f"{a.tools}/lib"} if n == "duc" else {})
            r = subprocess.run(ask, capture_output=True, text=True, env=env, stdin=subprocess.DEVNULL)
            versions[n] = re.search(r"\d+\.\d+(\.\d+)?", r.stdout + r.stderr)[0]
    return {"date": datetime.date.today().isoformat(), "kernel": platform.release(), "arch": platform.machine(), "cpu": cpu and cpu[1],
            "cores": os.cpu_count(), "ram_gb": round(ram, 1), "versions": versions}


def private_view(a):
    """Runs this script again with its own mounts, then hides saved scans and, for /, unmounts the other disks."""
    if os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt"):
        os.execvp("unshare", ["unshare", "-m", "--propagation", "private", sys.executable, *sys.argv])
    os.makedirs(SAVED, exist_ok=True)
    if "/" in a.dirs:
        for line in reversed(Path("/proc/self/mounts").read_text().splitlines()):
            source, where = line.split()[:2]
            if source.startswith("/dev/") and where != "/":
                subprocess.run(["umount", "-l", where.encode().decode("unicode_escape")], check=True)


def self_test():
    with tempfile.TemporaryDirectory() as t:
        tmp = Path(t)
        ask = tmp / "ask"
        ask.write_text("hello")
        assert run(["cat"], ask, tmp)["peak"] > 0 and (tmp / "out").read_text() == "hello"
        assert run(["false"], ask, tmp).startswith("exit 1")
        assert run(["/no/such"], ask, tmp).startswith("exit 127")
        assert run(["sleep", "9"], ask, tmp, limit=0.2).startswith("stopped")
        (tmp / "n").write_text('[{"name":"a","dsize":4096},\n{"name":"b","dsize":8,"ino":5,"hlnkc":true},\n{"name":"c","dsize":8,"ino":5,"hlnkc":true}]')
        assert ncdu_total(tmp / "n") == 4104
        (tmp / "q").write_text("# x\nD /a\t100\t0x1\nF\tb\t7000\t0x1\tblocks: 8\nF\tc\t50\t0x1\tlinks: 2\nF\t0xd\t50\t0x1\tlinks: 2\n")
        assert qdirstat_total(tmp / "q") == 100 + 4096 + 50
        assert why(-4096, 4096, 9, 0).startswith("yes") and "UNEXPLAINED" in why(1, 4096, 9, 0)
    print("ok")


def main():
    launch = HERE / "launch"
    if not launch.exists() or launch.stat().st_mtime < (HERE / "launch.c").stat().st_mtime:
        subprocess.run(["cc", "-O2", "-o", launch, HERE / "launch.c"], check=True)
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("diskbroom"), p.add_argument("tools"), p.add_argument("out"), p.add_argument("dirs", nargs="+", metavar="DIR")
    p.add_argument("--rounds", type=int, default=15)
    p.add_argument("--seed", type=int, default=int(time.time()), help="for the order of the tools, new in every round")
    p.add_argument("--timeout", type=float, default=300, help="seconds for one run")
    p.add_argument("--cold", action="store_true", help="empty the disk cache before each run (root, slows the whole machine)")
    p.add_argument("--live", action="store_true", help="the folder changes during the runs, so totals may differ a little")
    a = p.parse_args()
    a.diskbroom, a.tools = os.path.realpath(a.diskbroom), os.path.realpath(a.tools)
    a.dirs = [os.path.realpath(d) for d in a.dirs]
    if os.geteuid() == 0:
        private_view(a)
    elif a.cold:
        sys.exit("--cold needs root")
    print("seed", a.seed)
    info = machine(a) | {"cache": "cold" if a.cold else "warm", "live": a.live, "rounds": a.rounds, "seed": a.seed, "columns": COLUMNS, "trees": []}
    rng = random.Random(a.seed)
    with tempfile.TemporaryDirectory(dir="/dev/shm") as t:
        for d in a.dirs:
            info["trees"].append(compare(d, a, Path(t), rng))
            print(table(info["trees"][-1]), flush=True)
    # One line for each run keeps the file short and readable.
    text = re.sub(r"\[\s+(-?[\d.]+,[^\[\]]*?)\s+\]", lambda m: "[" + re.sub(r"\s+", " ", m[1]) + "]", json.dumps(info, indent=1))
    Path(a.out).write_text(text + "\n")


if __name__ == "__main__":
    main()
