# same.py OLD NEW PATH...: both binaries look at each folder; every answer must be equal apart from timings.
# A full scan is compared too with "scan". Exit code 1 on any difference.
import json, subprocess, sys
old, new, *paths = sys.argv[1:]
def run(b, args, ask=""):
    out = subprocess.run(["sudo", "-n", b, "agent", *args], input=ask, capture_output=True, text=True, timeout=3600).stdout
    return json.loads(out.strip().split("\n")[-1])
def clean(v):
    for k in ("ms", "time"): v.pop(k, None)
    return v
def tie(a, b):
    """Two lists of folder entries that differ only in which of several equal entries made it into the list."""
    key = lambda l: sorted((k.get("s"), k.get("f", 1), k.get("m"), k.get("u")) for k in l)
    return isinstance(a, list) and isinstance(b, list) and a and isinstance(a[0], dict) and "n" in a[0] and key(a) == key(b)
ties = 0
def diff(a, b, at=""):
    global ties
    if at.endswith(".c") and tie(a, b) and [k["n"] for k in a] != [k["n"] for k in b]:
        ties += 1
        same = {k["n"] for k in a} & {k["n"] for k in b}
        a, b = [k for k in a if k["n"] in same], [k for k in b if k["n"] in same]
        a.sort(key=lambda k: k["n"]); b.sort(key=lambda k: k["n"])
    if type(a) != type(b): return [f"{at}: {str(a)[:80]} != {str(b)[:80]}"]
    if isinstance(a, dict):
        return [x for k in sorted(a.keys() | b.keys()) for x in diff(a.get(k), b.get(k), f"{at}.{k}")]
    if isinstance(a, list):
        out = [] if len(a) == len(b) else [f"{at}: {len(a)} != {len(b)} entries"]
        return out + [x for i, (p, q) in enumerate(zip(a, b)) for x in diff(p, q, f"{at}[{i}]")]
    return [] if a == b else [f"{at}: {a} != {b}"]
bad = 0
for p in paths:
    if p == "scan": x, y = clean(run(old, ["scan", "full"])), clean(run(new, ["scan", "full"]))
    else:
        ask = json.dumps({"path": p}); x, y = clean(run(old, ["folder"], ask)), clean(run(new, ["folder"], ask))
    d = diff(x, y); bad += bool(d)
    print(f"{p:50} {'same' if not d else f'{len(d)} differences'}{f'  ({ties} lists chose other equal entries)' if ties else ''}")
    ties = 0
    for l in d[:8]: print("   ", l)
sys.exit(1 if bad else 0)
