#!/usr/bin/env python3
"""e2e.py DISKBROOM: uses the web service the way a browser does, in a small system of its own made of disk images.

Checks login, saved data, scans, what a cleanup removes and what it refuses, a killed service, damaged files and a full
disk. Needs root and a static binary. Nothing outside its own temporary folder is touched.
"""
import http.client, json, os, shutil, signal, subprocess, sys, tempfile, threading, time

ROOT, failed = "", []
HOME = "/home/u"
DAY = 86400
# Names a browser, JSON or a shell could trip over.
ODD = ["<img src=x onerror=alert(1)>.png", "a\"b'c`$(id).log", "two\nlines.txt", "\u202egnp.exe \u05e9\u05dc\u05d5\u05dd.txt", "x" * 250 + ".txt"]


def check(name, ok, detail=""):
    print(("ok     " if ok else "FAILED ") + name + ("" if ok else f": {str(detail)[:600]}"), flush=True)
    if not ok:
        failed.append(name)


def real(path):
    return ROOT + path


def sh(*args, **kw):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kw).stdout


def put(path, data=b"x", days=0):
    """Writes a file. `days` back is only seen by programs that look at the change date of the content."""
    p = real(path) if isinstance(path, str) else os.fsencode(ROOT) + path
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(data)
    if days:
        os.utime(p, (time.time() - days * DAY,) * 2)
    return p


def program(name):
    """Copies a program and its libraries into the small system."""
    src = shutil.which(name)
    out = subprocess.run(["ldd", src], capture_output=True, text=True).stdout
    for lib in [src] + [w for line in out.splitlines() for w in line.split() if w.startswith("/")]:
        dst = real("/bin/" + name if lib == src else lib)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if not os.path.exists(dst):
            shutil.copy(os.path.realpath(lib), dst)


class Hub:
    def __init__(self, *args, data=HOME + "/.local/share/diskbroom", wait=True):
        self.data, self.cookie = data, None
        self.log = open(real("/hub.log"), "a+b")
        self.at = self.log.seek(0, 2)
        env = {"HOME": HOME, "PATH": "/bin", "LC_ALL": "C"}
        cmd = ["chroot", ROOT, "/diskbroom", "--listen", "127.0.0.1:0", "--data", data, *args]
        self.p = subprocess.Popen(cmd, env={**env, "PATH": os.environ["PATH"]}, stdout=self.log, stderr=self.log)
        self.port = None
        for _ in range(200):
            text = self.said()
            if " on http://127.0.0.1:" in text:
                self.port = int(text.split(" on http://127.0.0.1:")[1].split()[0])
                break
            if self.p.poll() is not None:
                break
            time.sleep(0.02)
        assert self.port or not wait, self.said()
        if self.port and "--no-login" not in args:
            self.token = open(real(data + "/token")).read()

    def said(self):
        self.log.flush()
        with open(real("/hub.log"), "rb") as f:
            f.seek(self.at)
            return f.read().decode(errors="replace")

    def raw(self, method, path, body=None, headers=None):
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=20)
        c.request(method, path, body, headers or {})
        r = c.getresponse()
        return r.status, r.headers, r.read()

    def api(self, path, body=None, method=None):
        head = {"X-Diskbroom": "1", "Content-Type": "application/json", "Authorization": "Bearer " + getattr(self, "token", "")}
        data = None if body is None else json.dumps(body)
        status, _, text = self.raw(method or ("GET" if body is None else "POST"), "/api/" + path, data, head)
        return status, json.loads(text)

    def server(self, i=0):
        return self.api("state")[1]["servers"][i]

    def idle(self, sid):
        for _ in range(600):
            s = next(s for s in self.api("state")[1]["servers"] if s["id"] == sid)
            if s["status"]["phase"] == "idle":
                return s
            time.sleep(0.05)
        raise AssertionError("still busy after 30 s")

    def scan(self, sid):
        assert self.api(f"servers/{sid}/scan", {})[0] == 200
        s = self.idle(sid)
        assert not s["status"]["error"], s
        return self.api(f"servers/{sid}/scan")[1]

    def rev(self, sid):
        return (next(s for s in self.api("state")[1]["servers"] if s["id"] == sid)["summary"] or {}).get("rev")

    def clean(self, sid, *items):
        """Cleans and returns what the history says about each item, in order."""
        items = [{"rule": r, "path": p, "days": d} for r, p, d in items]
        status, v = self.api(f"servers/{sid}/clean", {"items": items, "rev": self.rev(sid)})
        if status != 200:
            return [v["error"]]
        self.idle(sid)
        last = [h for h in self.api(f"servers/{sid}/history")[1] if h["t"] == "clean"][-1]
        assert not last["error"] and len(last["items"]) == len(items), last
        return [i["error"] for i in last["items"]]

    def stop(self, sig=signal.SIGTERM):
        self.p.send_signal(sig)
        return self.p.wait(10)


def login(hub):
    routes = [("GET", p) for p in ["state", "events", "discover", "servers/x/scan", "servers/x/history", "servers/x/plan", "nothing"]]
    routes += [("POST", p) for p in ["servers", "logout", "servers/x/scan", "servers/x/folder", "servers/x/clean", "servers/x/cancel", "servers/x/keep"]]
    routes += [("DELETE", "servers/x")]
    head = {"X-Diskbroom": "1", "Content-Type": "application/json"}
    got = {f"{m} {p}": hub.raw(m, "/api/" + p, "{}" if m == "POST" else None, head)[0] for m, p in routes}
    check("every route needs a login", set(got.values()) == {401}, got)
    status, headers, page = hub.raw("GET", "/")
    check("the page itself loads and forbids foreign scripts", status == 200 and "default-src 'self'" in headers["content-security-policy"], status)
    bearer = {"Authorization": "Bearer " + hub.token, "Content-Type": "application/json"}
    check("a change without the page's own header is refused", hub.raw("POST", "/api/servers/x/scan", "{}", bearer)[0] == 403)
    for bad in ["", "x", None, 5]:
        check(f"token {bad!r} is refused", hub.raw("POST", "/api/login", json.dumps({"token": bad}), head)[0] == 401)
    status, headers, _ = hub.raw("POST", "/api/login", json.dumps({"token": hub.token}), head)
    cookie = headers["set-cookie"] or ""
    check("the cookie is out of reach of scripts and other sites", status == 200 and "HttpOnly" in cookie and "SameSite=Strict" in cookie and hub.token not in cookie, cookie)
    check("the cookie signs in", hub.raw("GET", "/api/state", None, {"Cookie": cookie.split(";")[0]})[0] == 200)
    cookie = hub.raw("POST", "/api/logout", "{}", {**head, "Cookie": cookie.split(";")[0]})[1]["set-cookie"] or ""
    check("signing out takes the cookie away", "diskbroom=;" in cookie and "Max-Age=0" in cookie, cookie)
    odd = {
        "not JSON": ("POST", "servers", "{"), "wrong type": ("POST", "servers", '{"name": 5}'), "no route": ("GET", "nothing", None),
        "wrong method": ("PUT", "state", "{}"),
        "too large": ("POST", "login", '"' + "x" * 9000 + '"'),
    }
    for name, (method, path, body) in odd.items():
        status, headers, text = hub.raw(method, "/api/" + path, body, {**bearer, "X-Diskbroom": "1"})
        check(f"{name}: an error in words", 400 <= status < 500 and "json" in (headers["content-type"] or "") and json.loads(text).get("error"), (status, text))


def no_login(data):
    head = {"X-Diskbroom": "1", "Content-Type": "application/json"}
    hub = Hub("--no-login", "--public-host", "disk.example.com", data=data)
    ask = lambda host: hub.raw("GET", "/api/state", None, {**head, "Host": host})[0]
    got = [ask(h) for h in ["localhost", "disk.example.com", "evil.example", "disk.example.com.evil.example", "169.254.1.1:80"]]
    check("without a login only known host names are answered", got == [200, 200, 403, 403, 403], got)
    hub.stop()
    p = subprocess.run(["chroot", ROOT, "/diskbroom", "--no-login", "--listen", "0.0.0.0:0", "--data", data], capture_output=True, text=True, timeout=10)
    check("without a login other machines cannot connect", p.returncode and "loopback" in p.stderr, p.stderr)


def secrets(hub):
    word = "s3cr3t-w0rd"
    s = {"id": "", "name": "far", "host": "192.0.2.1", "user": "me", "port": 22, "auth": "password", "secret": word, "sudo_password": word + "2", "key": ""}
    status, v = hub.api("servers", s)
    check("a server with a password is saved", status == 200, v)
    s["id"] = v.get("id", "")
    saved = open(real(hub.data + "/servers.json")).read()
    check("no answer, file or log shows a password", word not in json.dumps(hub.api("state")[1]) + saved + hub.said())
    status, v = hub.api("servers", {**s, "secret": "", "sudo_password": "", "host": "192.0.2.2"})
    check("a saved password does not go to another host", status == 400, v)
    for name, change in {"option as host": {"host": "-oProxyCommand=id"}, "line break": {"secret": "a\nb"}, "no name": {"name": " "}, "public key": {"auth": "key", "key": "ssh-ed25519 AAAA"}}.items():
        check(f"{name} is refused", hub.api("servers", {**s, "id": "", **change})[0] == 400)
    check("removing a server works", hub.api("servers/" + s["id"], method="DELETE")[0] == 200 and len(hub.api("state")[1]["servers"]) == 1)
    modes = {}
    for d, _, files in os.walk(real(hub.data)):
        modes.update({os.path.join(d, f): oct(os.stat(os.path.join(d, f)).st_mode & 0o777) for f in files})
    modes[HOME + "/.config/diskbroom/key"] = oct(os.stat(real(HOME + "/.config/diskbroom/key")).st_mode & 0o777)
    check("saved data is readable by its owner only", set(modes.values()) == {"0o600"}, modes)


def several(hub, sid):
    """One server answers, one hangs, one refuses. A program named ssh stands for the other two."""
    program("sleep")
    put("/bin/ssh", b"""#!/bin/sh
while [ "$1" != -- ]; do shift; done
echo "$2" >> /ssh.log
[ "$2" = refuses ] && { echo "connect to host: Connection refused" >&2; exit 255; }
while [ ! -e /go ]; do sleep .05; done
exec /diskbroom agent scan
""")
    os.chmod(real("/bin/ssh"), 0o755)
    ids = {n: hub.api("servers", {"id": "", "name": n, "host": n, "auth": "auto"})[1]["id"] for n in ["slow", "refuses"]}
    now = lambda i: next(s for s in hub.api("state")[1]["servers"] if s["id"] == i)
    # The slow one first: nobody may wait for it.
    asked = [hub.api(f"servers/{i}/scan", {})[0] for i in [ids["slow"], ids["refuses"], sid]]
    here, refuses, slow = hub.idle(sid), hub.idle(ids["refuses"]), now(ids["slow"])
    check("one server that hangs holds up no other", asked == [200] * 3 and not here["status"]["error"] and here["summary"], asked)
    check("all were asked before the slow one answered", sorted(open(real("/ssh.log")).read().split()) == ["refuses", "slow"] and slow["status"]["phase"] == "scan" and slow["elapsed"] > 0, slow)
    check("an error stays with its server", "Nothing listens" in (refuses["status"]["error"] or "") and not slow["status"]["error"], refuses["status"])
    time.sleep(1)
    put("/go")
    slow = hub.idle(ids["slow"])
    m = slow["summary"]
    check("the time shown counts the wait to connect", m and m["total_ms"] >= m["ms"] + 1000, m)
    v = hub.api(f"servers/{ids['slow']}/scan")[1]
    check("the saved scan and the history keep it", v["total_ms"] == m["total_ms"] == hub.api(f"servers/{ids['slow']}/history")[1][-1]["total_ms"])
    hub.api(f"servers/{sid}/scan", {"full": True})
    m = hub.idle(sid)["summary"]
    check("a full scan says why", not m["quick"] and m["why"] == "it was asked for", m)
    hub.scan(sid)
    m = hub.server()["summary"]
    check("a quick one needs no reason", m["quick"] and not m["why"], m)
    for i in ids.values():
        hub.api("servers/" + i, method="DELETE")
    os.remove(real("/bin/ssh"))


def fill():
    mb = b"\1" * (2 << 20)
    put(HOME + "/.cache/pip/a/b", mb)
    os.symlink("/etc", real(HOME + "/.cache/pip/link"))
    put(HOME + "/.npm/_cacache/x", mb)
    put(HOME + "/.cache/uv/x", mb)
    put(HOME + "/work/app/package-lock.json")
    put(HOME + "/work/app/node_modules/a/i.js", mb)
    put(HOME + "/work/kept/package-lock.json")
    put(HOME + "/work/kept/node_modules/a/i.js", mb)
    put(HOME + "/.vscode-server/bin/old/x", mb, 9)
    os.utime(real(HOME + "/.vscode-server/bin/old"), (time.time() - 9 * DAY,) * 2)
    time.sleep(1.1)  # The newest version is told by its change date, in seconds.
    put(HOME + "/.vscode-server/bin/new/x", mb)
    put(HOME + "/.claude/projects/p/new.jsonl", mb)
    put("/var/log/big.log", b"\1" * (55 << 20))
    put("/etc/precious")
    put(HOME + "/.ssh/id")
    for n in ["picked.bin", "changed.bin", "swapped.bin", "held.bin", "held (deleted)", "video.bin"]:
        put(f"{HOME}/work/{n}", mb)
    for n in ODD:
        put(f"{HOME}/{n}")
    put(os.fsencode(HOME) + b"/bad\xff\xfe.txt")


def cleaning(hub, sid):
    scan = hub.scan(sid)
    items = {g["id"]: [i["path"] for i in g["items"]] for g in scan["groups"]}
    loose = {os.path.basename(p) for p in items.get("home-loose", [])}
    check("odd names arrive as they are", set(ODD) <= loose, loose)
    check("the scan names what can go", {"dev-caches", "dev-node-modules", "ai-versions", "ai-sessions", "sys-live-logs"} <= set(items), items.keys())
    work = HOME + "/work"

    r = hub.clean(sid, ("dev-caches", HOME + "/.cache/pip", 0), ("custom", work + "/picked.bin", 0), ("sys-live-logs", "/var/log/big.log", 0), *[("home-loose", f"{HOME}/{n}", 0) for n in ODD])
    left = os.listdir(real(HOME + "/.cache/pip")), os.path.getsize(real("/var/log/big.log")), os.path.exists(real(work + "/picked.bin")), [n for n in ODD if os.path.exists(real(f"{HOME}/{n}"))]
    check("what was picked is gone", left == ([], 0, False, []) and not any(r), (left, r))
    check("a link inside a cache does not reach its target", os.path.exists(real("/etc/precious")))
    check("the history adds up", hub.api(f"servers/{sid}/history")[1][-2]["freed"] >= 59 << 20)
    check("a new scan follows", hub.server()["summary"]["time"] >= scan["time"] and not hub.server()["gone"])

    outside = put("/data/outside")
    os.rename(real(work + "/swapped.bin"), real(work + "/was.bin"))
    os.symlink("/data/outside", real(work + "/swapped.bin"))
    os.rename(real(HOME + "/.npm"), real("/srv/npm"))
    os.symlink("/srv/npm", real(HOME + "/.npm"))
    os.rename(real(HOME + "/.cache/uv"), real("/srv/uv"))
    os.symlink("/srv/uv", real(HOME + "/.cache/uv"))
    time.sleep(1.1)
    put(work + "/changed.bin", b"\2" * (3 << 20))
    os.makedirs(real(work + "/disk/in"), exist_ok=True)
    sh("mount", "--bind", real("/data"), real(work + "/disk/in"))
    held = subprocess.Popen(["chroot", ROOT, "/bin/sh", "-c", f"exec 3<{work}/held.bin 4<>'{work}/held (deleted)'; echo; read x"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    held.stdout.readline()
    refuse = {
        "a system path": ("custom", "/etc/precious", 0), "a home": ("custom", HOME, 0), "the root": ("custom", "/", 0),
        "login keys": ("custom", HOME + "/.ssh/id", 0), "a way up": ("custom", work + "/../.ssh/id", 0),
        "a way up by rule": ("dev-node-modules", work + "/x/../app/node_modules", 0), "a doubled slash": ("dev-node-modules", work + "//app/node_modules", 0),
        "a relative path": ("custom", "work/video.bin", 0), "an unknown rule": ("nope", work + "/video.bin", 0),
        "a path of another rule": ("dev-caches", work + "/video.bin", 0), "a file that became a link": ("custom", work + "/swapped.bin", 0),
        "a cache that became a link": ("dev-caches", HOME + "/.cache/uv", 0), "a folder on the way that became a link": ("dev-caches", HOME + "/.npm/_cacache", 0),
        "a file changed since the scan": ("custom", work + "/changed.bin", 0), "a folder with a disk in it": ("custom", work + "/disk", 0),
        "a file in use": ("custom", work + "/held.bin", 0), "a file in use named like a deleted one": ("custom", work + "/held (deleted)", 0), "the newest version": ("ai-versions", HOME + "/.vscode-server/bin/new", 0),
        "a strange age": ("ai-sessions", HOME + "/.claude/projects", 1), "something that is gone": ("custom", work + "/nothing", 0),
    }
    r = hub.clean(sid, *refuse.values(), ("custom", work + "/video.bin", 0), ("ai-versions", HOME + "/.vscode-server/bin/old", 0), ("ai-sessions", HOME + "/.claude/projects", 7))
    for name, why in zip(refuse, r):
        check(f"{name} is refused", why, r)
    stay = [real(p) for p in ["/etc/precious", HOME + "/.ssh/id", work + "/app/node_modules/a/i.js", work + "/changed.bin", work + "/held.bin", work + "/held (deleted)", HOME + "/.vscode-server/bin/new/x", HOME + "/.claude/projects/p/new.jsonl", "/srv/uv/x", "/srv/npm/_cacache/x"]] + [outside]
    check("nothing refused was touched", all(map(os.path.exists, stay)) and os.path.islink(real(work + "/swapped.bin")) and os.path.islink(real(HOME + "/.cache/uv")), [p for p in stay if not os.path.exists(p)])
    check("the rest of that cleanup went on", not os.path.exists(real(work + "/video.bin")) and not os.path.exists(real(HOME + "/.vscode-server/bin/old")), r)
    held.communicate(b"\n", timeout=5)
    sh("umount", real(work + "/disk/in"))

    at = os.open(real(work), os.O_RDONLY)
    for _ in range(3500):
        os.mkdir("d", dir_fd=at)
        at, up = os.open("d", os.O_RDONLY, dir_fd=at), at
        os.close(up)
    os.close(at)
    hub.scan(sid)
    r = hub.clean(sid, ("custom", work + "/d", 0))
    check("a folder 3,500 levels deep can go", r == [None] and not os.path.exists(real(work + "/d")), r)

    can = lambda: (lambda m: m["safe"] + m["review"])(hub.server()["summary"])
    items = [(g["id"], i) for g in hub.scan(sid)["groups"] for i in g["items"] if i["path"] and not i.get("blocked") and not i.get("older")]
    alone = [(r, i) for r, i in items if not any(o is not i and (o["path"] + "/").startswith(i["path"] + "/") or (i["path"] + "/").startswith(o["path"] + "/") and o is not i for _, o in items)]
    before, (rule, i) = can(), alone[0]
    hub.api(f"servers/{sid}/keep", {"rule": rule, "path": i["path"], "on": True})
    less = can()
    hub.api(f"servers/{sid}/keep", {"rule": rule, "path": i["path"], "on": False})
    check("what is always kept does not count in the list of servers", before - less == i["size"] and can() == before, (before, less, can(), i))
    status, _, text = hub.raw("GET", "/healthz")
    check("health needs no login and names no server", status == 200 and set(json.loads(text)) == {"version", "busy"}, text)

    kept = work + "/kept/node_modules"
    check("keeping works", hub.api(f"servers/{sid}/keep", {"rule": "dev-node-modules", "path": kept, "on": True})[0] == 200)
    for name, path in {"it": kept, "its folder": work + "/kept", "something in it": kept + "/a"}.items():
        r = hub.clean(sid, ("custom", path, 0))
        check(f"what is kept cannot go: {name}", "always keep" in (r[0] or "") and os.path.exists(real(kept + "/a/i.js")), r)
    check("letting go works", hub.api(f"servers/{sid}/keep", {"rule": "", "path": kept, "on": False})[1]["keep"] == [] and not any(hub.clean(sid, ("dev-node-modules", kept, 0))))


def dates(hub, sid):
    """Looking is not use: no scan and no close look may change an access date."""
    put("/etc/systemd/system/job.service", b"[Service]\nExecStart=/home/u/work/run.sh\n")
    put(HOME + "/.config/systemd/user/own.service", b"[Service]\nExecStart=%h/run.sh\n")
    put("/etc/cron.d/job", b"0 0 * * * root /srv/job\n")
    put("/etc/crontab", b"")
    old, seen = time.time() - 100 * DAY, {}
    for base in ["/etc", HOME]:
        for d, _, names in os.walk(real(base)):
            if "/.local/share/diskbroom" not in d and "/.cache" not in d:
                seen.update((os.path.join(d, n), 0) for n in names + ["."])
    for p in seen:
        os.utime(p, (old, os.lstat(p).st_mtime), follow_symlinks=False)
    state = lambda: {p: (os.lstat(p).st_atime_ns, os.lstat(p).st_ctime_ns) for p in seen}
    # A folder that is read here gets its date changed here. Nothing is listed between the two.
    before = state()
    for full in [True, False]:
        hub.api(f"servers/{sid}/scan", {"full": full})
        assert not hub.idle(sid)["status"]["error"]
        now = state()
        check(f"a {'full' if full else 'quick'} scan leaves {len(seen)} access dates alone", now == before, [(p, before[p], now[p]) for p in seen if now[p] != before[p]][:5])
    status, look = hub.api(f"servers/{sid}/folder", {"path": HOME + "/work"})
    now = state()
    check("a close look does too", status == 200 and look["ages"]["total"] > 0 and now == before, [p for p in seen if now[p] != before[p]][:5])


def agent(action, ask="", uid=0, home=HOME, wrap=(), at="/diskbroom"):
    """Runs the agent as somebody and returns its last line, or what it complained about."""
    def enter():
        # The program `chroot` would read /etc/passwd, and only the agent may touch anything here.
        if at == "/diskbroom":
            os.chroot(ROOT)
            os.chdir("/")
        os.setgroups([])
        os.setgid(uid)
        os.setuid(uid)
    out = subprocess.run([*wrap, at, "agent", *action.split()], input=ask + "\n", capture_output=True, text=True, timeout=60, env={"HOME": home, "PATH": os.environ["PATH"]}, preexec_fn=enter)
    lines = [l for l in out.stdout.splitlines() if l.startswith("{")]
    return json.loads(lines[-1]) if lines and not out.returncode else {"exit": out.returncode, "error": out.stderr.strip()}


def strict(binary):
    """What cannot be read without changing its access date is not read, and the result says so."""
    uid, old, size = 1001, time.time() - 100 * DAY, 3 << 20
    home, mine, other = "/home/v", "/home/v/mine", "/home/v/mine/other"
    put(home + "/.cache/pip/used/f", b"\1" * size)
    put(mine + "/f", b"\1" * size)
    put(other + "/deep/f", b"\1" * size)
    put("/data/theirs/f", b"\1" * size)
    put("/etc/cron.d/pip", b"0 0 * * * v /home/v/.cache/pip/used/f\n")
    users = open(real("/etc/passwd")).read()
    open(real("/etc/passwd"), "w").write(users + f"v:x:{uid}:{uid}::{home}:/bin/sh\n")
    sh("chown", "-R", f"{uid}:{uid}", real(home))
    sh("chown", "-R", "0:0", real(other))
    sh("chmod", "755", real("/etc/cron.d"), real(other), real(other + "/deep"))
    seen = []
    for base in ["/etc", home, "/data/theirs"]:
        seen += [os.path.join(d, n) for d, _, names in os.walk(real(base)) for n in names + ["."] if "/.cache/diskbroom" not in d and (d, n) != (real(home + "/.cache"), ".")]
    seen += [real("/"), real("/home"), real("/data")]
    for p in seen:
        os.utime(p, (old, os.lstat(p).st_mtime), follow_symlinks=False)
    state = lambda: {p: (os.lstat(p).st_atime_ns, os.lstat(p).st_mtime_ns, os.lstat(p).st_ctime_ns) for p in seen}
    before = state()
    same = lambda name: check(name, state() == before, [p for p, s in state().items() if s != before[p]][:5])
    look = lambda path, **kw: agent("folder", json.dumps({"path": path}), **kw)
    clean = lambda **kw: agent("clean", json.dumps({"items": [{"rule": "dev-caches", "path": home + "/.cache/pip"}]}), **kw)

    for path in ["/", "/data/theirs", other]:
        v = look(path, uid=uid, home=home)
        check(f"without root, a close look at {path} says what to do", "node" not in v and "sudo" in v["error"], v)
    v = look(mine, uid=uid, home=home)
    check("a folder with one closed folder in it is marked as incomplete", v.get("unreadable") == 1 and size <= v["node"]["s"] < 2 * size, v)
    scan = agent("scan full", uid=uid, home=home)
    check("without root, the home is read and the rest is named", scan.get("closed") == ["/", "/data"] and scan["unreadable"] >= 3 and 2 * size <= scan["ages"]["total"] < 3 * size, scan)
    top = scan["trees"][0]
    check("its folders have their real place", [top["n"], top["c"][0]["n"], top["c"][0]["c"][0]["n"]] == ["/", "home", "v"] and top["c"][0]["c"][0]["s"] == top["s"], top)
    items = [i for g in scan["groups"] if g["id"] == "dev-caches" for i in g["items"]]
    check("a cache is kept while service files are closed", len(items) == 1 and "only root" in items[0].get("blocked", ""), items)
    check("nothing readable is an error, not an empty result", "sudo" in agent("scan full", uid=1002, home="/home/none").get("error", ""))
    same(f"no scan without root changes one of {len(seen)} access dates")
    v = clean(uid=uid, home=home)
    check("and a cleanup removes nothing then", v.get("freed") == 0 and os.path.exists(real(home + "/.cache/pip/used/f")), v)
    same("nor does a cleanup that is refused")

    v = look(mine)
    check("root reads all of it", v["unreadable"] == 0 and 2 * size <= v["node"]["s"] < 3 * size, v)
    scan = agent("scan full")
    items = [i for g in scan["groups"] if g["id"] == "dev-caches" for i in g["items"] if i["path"].startswith(home)]
    check("a scan by root is complete and names the service", not scan["closed"] and scan["unreadable"] == 0 and items[0].get("blocked", "").startswith("in use by a service"), (scan["closed"], scan["unreadable"], items))
    same("a scan by root changes no access date either")

    if not shutil.which("strace"):
        print("not run: refused access dates by strace, which is not installed")
    else:
        # Even the owner is refused once here, as some disks and sandboxes do.
        wrap = ["strace", "-f", "-qq", "-o", "/dev/null", "-P", real(mine), "-e", "trace=open,openat", "-e", "inject=open,openat:error=EPERM:when=1"]
        v = look(real(mine), wrap=wrap, at=binary, home=real(home))
        check("a refusal by the system reads nothing", "node" not in v and "sudo" in v["error"], v)
        same("and changes nothing")

    sh("mount", "-o", "remount,noatime", ROOT)
    v = look(other, uid=uid, home=home)
    check("on a disk without access dates others may read too", v.get("unreadable") == 0 and v["node"]["s"] >= size, v)
    sh("mount", "-o", "remount,relatime", ROOT)
    open(real("/etc/passwd"), "w").write(users)
    sh("rm", "-r", real(home), real("/data/theirs"), real("/etc/cron.d/pip"))


def two_people(hub, sid):
    """One confirms a selection while another one changes what it was based on."""
    path = HOME + "/work/two/fixture.bin"
    put(path, b"\1" * (2 << 20))
    for i in range(2000):
        put(f"{HOME}/work/two/many/{i % 50}/{i}")
    clean = lambda rev, p=path: hub.api(f"servers/{sid}/clean", {"items": [{"rule": "custom", "path": p, "days": 0}], "rev": rev})
    cleanups = lambda: len([h for h in hub.api(f"servers/{sid}/history")[1] if h["t"] == "clean"])
    revs, times = [], []
    for _ in range(4):
        hub.scan(sid)
        revs.append(hub.rev(sid))
        times.append(next(s for s in hub.api("state")[1]["servers"] if s["id"] == sid)["summary"]["time"])
    check(f"every scan has a name of its own (4 scans in {len(set(times))} different seconds)", len(set(revs)) == 4 and hub.rev(sid) == revs[-1], revs)
    before = cleanups()
    for name, rev in {"an older scan": revs[0], "no scan": None, "a strange scan": 5}.items():
        status, v = clean(rev)
        check(f"a selection from {name} is refused", status == 409 and "newer scan" in v["error"], (status, v))
    hub.api(f"servers/{sid}/scan", {"full": True})
    status = clean(revs[0])[0]
    now = hub.idle(sid)
    check("and it does not stop a running scan", status == 409 and not now["status"]["error"] and now["summary"]["rev"] not in revs, (status, now["status"]))
    seen = hub.rev(sid)
    hub.api(f"servers/{sid}/keep", {"rule": "", "path": path, "on": True})
    hub.api(f"servers/{sid}/scan", {"full": True})
    status, v = clean(seen)
    now = hub.idle(sid)
    check("what somebody else keeps meanwhile stays, and the scan goes on", status >= 400 and not now["status"]["error"] and now["summary"]["rev"] != seen, (status, v))
    hub.api(f"servers/{sid}/keep", {"rule": "", "path": path, "on": False})
    check("none of these started a cleanup", cleanups() == before and os.path.getsize(real(path)) == 2 << 20 and hub.server()["status"]["phase"] == "idle")
    rev, got = hub.rev(sid), []
    both = [threading.Thread(target=lambda: got.append(clean(rev)[0])) for _ in range(6)]
    for t in both:
        t.start()
    for t in both:
        t.join()
    hub.idle(sid)
    check("the same question sent six times runs once", sorted(got) == [200] + [409] * 5 and cleanups() == before + 1 and not os.path.exists(real(path)), got)
    check("sent again after a lost answer it is refused", clean(rev)[0] == 409 and cleanups() == before + 1)


def killed(hub, sid):
    """Many small items, so that the service can be killed among them."""
    big = [f"{HOME}/work/many/d{i}" for i in range(300)]
    for d in big:
        for j in range(20):
            put(f"{d}/{j}", b"")
    # What is newer than the scan is refused.
    hub.scan(sid)
    hub.api(f"servers/{sid}/clean", {"items": [{"rule": "custom", "path": d} for d in big], "rev": hub.rev(sid)})
    status, v = hub.api(f"servers/{sid}/keep", {"rule": "", "path": big[-1], "on": True})
    check("nothing can be kept while a cleanup runs", status == 409, v)
    end = time.time() + 20
    while os.path.exists(real(big[20])) and time.time() < end:
        time.sleep(0.001)
    hub.stop(signal.SIGKILL)
    time.sleep(0.3)
    gone = {d for d in big if not os.path.exists(real(d))}
    hub = Hub()
    last = hub.api(f"servers/{sid}/history")[1][-1]
    said = {i["path"] for i in last.get("items", [])}
    check(f"a killed cleanup is in the history ({len(gone)} of 300)", last["t"] == "clean" and last.get("error") and 20 < len(gone) < 300 and len(gone - said) < 50, (last["t"], last.get("error"), len(gone), len(gone - said)))
    check("and the service scans again", hub.scan(sid)["files"] > 0)
    return hub


def damaged(hub, sid):
    names = ["servers.json", "token", f"scans/{sid}.json", f"scans/{sid}.history", f"scans/{sid}.keep"]
    check("SIGTERM ends it well", hub.stop() == 0)
    files = {n: real(f"{hub.data}/{n}") for n in names}
    open(files[names[2]], "w").write('{"t":"result","files":')
    with open(files[names[3]], "a") as f:
        f.write('{"t":"clean","ti')
    with open(files[names[3]], "ab") as f:
        f.write(b"\xc3")
    open(files[names[4]], "w").write("[")
    hub = Hub()
    check("a damaged scan counts as none", hub.server()["summary"] is None)
    before = len(hub.api(f"servers/{sid}/history")[1])
    hub.scan(sid)
    check("history goes on after a torn line", len(hub.api(f"servers/{sid}/history")[1]) == before + 1)
    r = hub.clean(sid, ("custom", HOME + "/work/was.bin", 0))
    check("a damaged list of kept things stops cleanups", "is damaged" in (r[0] or "") and os.path.exists(real(HOME + "/work/was.bin")), r)
    os.remove(files[names[4]])
    hub.stop()
    open(files["token"], "w").close()
    hub = Hub()
    check("an empty token file does not open the door", hub.api("state")[0] == 200 and len(hub.token) == 32 and hub.raw("POST", "/api/login", '{"token":""}', {"X-Diskbroom": "1", "Content-Type": "application/json"})[0] == 401)
    hub.stop()
    whole = open(files["servers.json"]).read()
    open(files["servers.json"], "w").write(whole[:20])
    hub = Hub(wait=False)
    check("a damaged server list is named and left alone", hub.p.wait(5) != 0 and "servers.json" in hub.said() and open(files["servers.json"]).read() == whole[:20], hub.said())
    open(files["servers.json"], "w").write(whole)


def full_disk():
    os.makedirs(real("/small"), exist_ok=True)
    sh("mount", "-t", "tmpfs", "-o", "size=1M", "tmpfs", real("/small"))
    hub = Hub(data="/small/d")
    put(HOME + "/work/last.bin", b"\1" * (2 << 20))
    hub.scan(hub.server()["id"])
    before = open(real("/small/d/servers.json")).read()
    with open(real("/small/filler"), "wb", 0) as f:
        try:
            while True:
                f.write(b"\1" * 4096)
        except OSError:
            pass
    sid = hub.server()["id"]
    status, v = hub.api("servers", {"name": "new", "host": "h"})
    check("a full disk: a new server is refused in words", status == 500 and "could not save" in v["error"], v)
    check("a full disk: it is not shown as saved", len(hub.api("state")[1]["servers"]) == 1)
    check("a full disk: removing a server is undone", hub.api(f"servers/{sid}", method="DELETE")[0] == 500 and len(hub.api("state")[1]["servers"]) == 1)
    check("a full disk: cleaning still works", hub.api(f"servers/{sid}/clean", {"items": [{"rule": "custom", "path": HOME + "/work/last.bin"}], "rev": hub.rev(sid)})[0] == 200 and "could not save" in (hub.idle(sid)["status"]["error"] or "") and not os.path.exists(real(HOME + "/work/last.bin")), hub.server()["status"])
    os.remove(real("/small/filler"))
    check("a full disk: the old list is whole", open(real("/small/d/servers.json")).read() == before and not [n for n in os.listdir(real("/small/d")) if n.endswith(".tmp")], os.listdir(real("/small/d")))
    hub.scan(sid)
    hub.stop()


def inside(binary):
    for n, size in [("a", "400M"), ("b", "100M")]:
        sh("truncate", "-s", size, f"{ROOT}.{n}")
        sh("mkfs.ext4", "-q", f"{ROOT}.{n}")
    sh("mount", "-o", "loop", ROOT + ".a", ROOT)
    for d in ["proc", "etc", "tmp", "data", "srv", "dev", HOME[1:]]:
        os.makedirs(f"{ROOT}/{d}")
    sh("mount", "-o", "loop", ROOT + ".b", real("/data"))
    sh("mount", "-t", "proc", "proc", real("/proc"))
    put("/dev/null", b"")
    open(real("/etc/passwd"), "w").write(f"root:x:0:0::/root:/bin/sh\nu:x:1000:1000::{HOME}:/bin/sh\n")
    shutil.copy(binary, real("/diskbroom"))
    program("sh")
    fill()
    hub = Hub()
    sid = hub.server()["id"]
    login(hub)
    secrets(hub)
    no_login("/data/open")
    several(hub, sid)
    cleaning(hub, sid)
    dates(hub, sid)
    strict(binary)
    two_people(hub, sid)
    hub = killed(hub, sid)
    damaged(hub, sid)
    full_disk()


if __name__ == "__main__":
    if len(sys.argv) == 2:
        if os.geteuid():
            sys.exit("needs root")
        tmp = tempfile.mkdtemp(prefix="diskbroom-e2e-")
        os.mkdir(tmp + "/root")
        try:
            # Mounts and programs of the test end with it, whatever happens.
            own = ["unshare", "--mount", "--pid", "--fork", "--kill-child", "--propagation", "private"]
            code = subprocess.run([*own, sys.executable, os.path.abspath(__file__), os.path.abspath(sys.argv[1]), tmp + "/root"], timeout=120).returncode
        finally:
            shutil.rmtree(tmp)
        sys.exit(code)
    ROOT = sys.argv[2]
    start = time.time()
    inside(sys.argv[1])
    print(f"FAILED {len(failed)}: {', '.join(failed)}" if failed else "all passed", f"in {time.time() - start:.0f} s")
    sys.exit(bool(failed))
