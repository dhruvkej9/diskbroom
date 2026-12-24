#!/usr/bin/env python3
"""tui.py DISKBROOM [TEST...]: uses the terminal screen the way a person does, in a small system of its own on a disk image.
Needs root and a static binary."""
import fcntl, os, pty, re, select, shutil, signal, struct, subprocess, sys, tempfile, termios, time, unicodedata

MB = 1 << 20
UP, DOWN, RIGHT, LEFT, ESC, ENTER = "\x1b[A", "\x1b[B", "\x1b[C", "\x1b[D", "\x1b", "\r"

# Stands in for ssh, so slow, refusing and dying servers need no network.
SSH = r"""#!/bin/sh
for a; do host=$last; last=$a; done
case $host in
  refuse) echo "ssh: connect to host refuse port 22: Connection refused" >&2; exit 255;;
  slow) exec sleep 100;;
  secret) [ "$($SSH_ASKPASS)" = "pass word" ] || { echo "u@secret: Permission denied (publickey,password)." >&2; exit 255; };;
  dies) echo '{"t":"progress","files":1234,"bytes":1,"used":9}'; sleep 1; echo "Connection to dies closed by remote host." >&2; exit 255;;
esac
unset DISKBROOM_ASKPASS; export HOME=/srv/$host; mkdir -p $HOME; exec sh -c "$last"
"""


class Term:
    """A terminal: runs a program and keeps what its screen shows. Only knows what the program may use."""

    def __init__(self, root, args, size=(100, 30), env=()):
        self.w, self.h = size
        self.modes, self.odd, self.colors, self.raw, self.buf = set(), [], set(), 0, b""
        self.cells, self.shell, self.x, self.y = {}, {}, 0, 0
        self.master, self.slave = pty.openpty()
        self.resize(*size, tell=False)
        self.before = termios.tcgetattr(self.slave)
        self.pid = os.fork()
        if not self.pid:
            os.setsid()
            fcntl.ioctl(self.slave, termios.TIOCSCTTY, 0)
            for n in range(3):
                os.dup2(self.slave, n)
            os.closerange(3, 100)
            os.chroot(root)
            os.chdir("/")
            os.execve(args[0], args, {"HOME": "/root", "PATH": "/bin", "TERM": "xterm-256color", **dict(env)})

    def resize(self, w, h, tell=True):
        self.w, self.h = w, h
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", h, w, 0, 0))

    def feed(self, data):
        self.raw += len(data)
        self.buf += data
        while self.buf:
            if self.buf[0] == 27:
                m = re.match(rb"\x1b\[([?<>=]?)([\d;:]*)([ -/]*[@-~])", self.buf)
                if not m:
                    if len(self.buf) > 30 or len(self.buf) > 1 and self.buf[1] != 91:
                        self.odd.append(self.buf[:12])
                        self.buf = self.buf[1:]
                        continue
                    return
                self.buf = self.buf[m.end():]
                self.control(m[1].decode(), m[2].decode(), m[3].decode())
                continue
            n = 1 if self.buf[0] < 0x80 else 2 if self.buf[0] < 0xE0 else 3 if self.buf[0] < 0xF0 else 4
            if len(self.buf) < n:
                return
            c, self.buf = self.buf[:n].decode("utf-8", "replace"), self.buf[n:]
            if c == "\n":
                self.y += 1
            elif c == "\r":
                self.x = 0
            elif unicodedata.category(c) == "Cc":
                self.odd.append(c)
            elif unicodedata.combining(c) or c in "\u200d\ufe0f":
                pass
            else:
                wide = 2 if unicodedata.east_asian_width(c) in "WF" else 1
                self.cells[self.y, self.x] = c
                if wide == 2:
                    self.cells[self.y, self.x + 1] = ""
                self.x += wide

    def control(self, private, args, end):
        n = [int(a or 0) for a in re.split("[;:]", args)]
        if end == "H":
            self.y, self.x = max(n[0], 1) - 1, max(n[1] if len(n) > 1 else 1, 1) - 1
        elif end == "J":
            self.cells = {}
        elif end == "m":
            self.colors.update(args.split(";") if args not in ("0", "39", "49", "59", "39;49") and n[0] in (38, 48) else [])
        elif private == "?" and end in "hl":
            (self.modes.add if end == "h" else self.modes.discard)(args)
            if args == "1049":
                self.cells, self.shell = ({}, self.cells) if end == "h" else (self.shell, {})
        else:
            self.odd.append(private + args + end)

    def pump(self, wait):
        """Reads what comes within `wait` seconds. False when nothing came."""
        if not select.select([self.master], [], [], wait)[0]:
            return False
        self.feed(os.read(self.master, 65536))
        return True

    def settle(self, quiet=0.05):
        while self.pump(quiet):
            pass
        return self

    def text(self):
        return "\n".join("".join(self.cells.get((y, x), " ") for x in range(self.w)).rstrip() for y in range(self.h))

    def send(self, keys):
        os.write(self.master, keys.encode() if isinstance(keys, str) else keys)
        return self

    def type(self, *keys):
        for k in keys:
            self.send(k).settle()
        return self

    def wait(self, want, seconds=10, gone=False):
        end = time.time() + seconds
        while (want in self.text()) == gone:
            if time.time() > end:
                raise AssertionError(f"{'still' if gone else 'no'} {want!r} on the screen:\n{self.text()}")
            self.pump(0.05)
        return self.settle()

    def spot(self, text):
        for y in range(self.h):
            row = [self.cells.get((y, x), " ") for x in range(self.w)]
            at = "".join(row).find(text)
            if at >= 0:
                x = 0
                while len("".join(row[:x])) < at:
                    x += 1
                return x, y
        raise AssertionError(f"no {text!r} on the screen:\n{self.text()}")

    def mouse(self, button, x, y, end="M"):
        return self.send(f"\x1b[<{button};{x + 1};{y + 1}{end}")

    def click(self, text, dx=0, button=0):
        x, y = self.spot(text)
        self.mouse(button, x + dx, y).mouse(button, x + dx, y, "m")
        return self.settle()

    def cpu(self):
        f = open(f"/proc/{self.pid}/stat").read().rsplit(")", 1)[1].split()
        return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")

    def rss(self):
        return int(re.search(r"VmHWM:\s+(\d+)", open(f"/proc/{self.pid}/status").read())[1]) / 1024

    def end(self, seconds=5):
        """Waits until the program ended and returns its status."""
        end = time.time() + seconds
        while time.time() < end:
            self.pump(0.02)
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.settle(0.05)
                self.pid = None
                return status
        raise AssertionError("the program did not end:\n" + self.text())

    def restored(self):
        now = termios.tcgetattr(self.slave)
        assert now == self.before, "the terminal modes are not restored"
        left = self.modes - {"25"}
        assert not left and "25" in self.modes, f"left on: {left}, cursor {'25' in self.modes}"

    def close(self):
        if self.pid:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        os.close(self.master)
        os.close(self.slave)


def put(path, size, days=0):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(os.urandom(4096) * (size // 4096))
    if days:
        os.utime(path, (time.time() - days * 86400,) * 2)


def system(root, binary):
    """A little Ubuntu with things to clean, on a disk of its own."""
    for d in ("bin", "etc", "proc", "dev", "tmp", "data", "srv", "root/.ssh", "home/u"):
        os.makedirs(f"{root}/{d}")
    subprocess.run(["mount", "-t", "proc", "proc", f"{root}/proc"], check=True)
    os.mknod(f"{root}/dev/null", 0o666 | 0o020000, os.makedev(1, 3))
    os.mknod(f"{root}/dev/tty", 0o666 | 0o020000, os.makedev(5, 0))
    os.mknod(f"{root}/dev/urandom", 0o666 | 0o020000, os.makedev(1, 9))
    shutil.copy(binary, f"{root}/bin/diskbroom")
    libs = set()
    for tool in ("sh", "id", "uname", "cat", "mkdir", "mv", "chmod", "rm", "sleep"):
        shutil.copy(shutil.which(tool), f"{root}/bin/{tool}")
        libs.update(re.findall(r"(/\S+)", subprocess.run(["ldd", shutil.which(tool)], capture_output=True, text=True).stdout))
    for lib in libs:
        os.makedirs(root + os.path.dirname(lib), exist_ok=True)
        shutil.copy(lib, root + lib)
    open(f"{root}/bin/ssh", "w").write(SSH)
    os.chmod(f"{root}/bin/ssh", 0o755)
    open(f"{root}/etc/passwd", "w").write("root:x:0:0::/root:/bin/sh\nu:x:1000:1000::/home/u:/bin/sh\n")
    open(f"{root}/root/.ssh/config", "w").write("".join(f"Host {h}\n" for h in ["lab", "refuse"] + [f"node{i}" for i in range(20)]))
    home = f"{root}/home/u"
    put(f"{home}/.npm/_cacache/a", 6 * MB)
    put(f"{home}/.cache/pip/b", 4 * MB)
    put(f"{home}/.cache/uv/busy", 3 * MB)
    put(f"{home}/.claude/debug/old", 5 * MB, 60)
    put(f"{home}/.claude/debug/new", 2 * MB)
    put(f"{home}/app/node_modules/x", 7 * MB)
    put(f"{home}/app/package-lock.json", 4096)
    for name in ("文件夹文件夹", "👩‍💻 emoji", "red\x1b[31m\x1b]0;evil\x07", "two\nlines", "flip\u202egpj", "x" * 200):
        put(f"{root}/data/{name}/big", 2 * MB)
    put(os.fsencode(root) + b"/data/bad\xff\xfe/big", 2 * MB)
    put(f"{root}/data/keep me/file", 3 * MB)


def start(root, *args, **more):
    return Term(root, ["/bin/diskbroom", "tui", *args], **more)


def views(root):
    """Every view and dialog at every size, with hostile file names."""
    t = start(root)
    t.wait("scanned")
    for tab, want in [("1", "worth cleaning"), ("2", "node_modules"), ("3", "largest first"), ("4", "/data/"), ("5", "What can go"), ("6", "Scan, ")]:
        t.send(tab).wait(want)
    t.send("3").wait("home").click("data", 1).type(ENTER).wait("/data").wait("reading", gone=True)
    for name in ("文件夹文件夹", "👩💻 emoji", "red?[31m?]0;evil?", "two?lines", "flip?gpj", "keep me"):
        t.wait(name)
    right = {len("".join(t.cells.get((y, x), " ") for x in range(t.w)).rstrip()) for y in range(9, 14)}
    assert len({x for (y, x), c in t.cells.items() if c == "B" and 9 < y < 18}) == 1, f"sizes are not in one column {right}\n{t.text()}"
    for size in [(200, 60), (80, 24), (60, 15), (40, 12), (20, 5), (1, 1), (100, 30)]:
        t.resize(*size)
        t.settle()
        t.type(*"12345", "?", ESC, "n", ESC, "R", ESC, "6")
        t.wait("larger" if size == (20, 5) else "" if size == (1, 1) else "Scan, ")
    # What does not fit is reached by scrolling.
    t.resize(80, 24)
    t.type("?", *[DOWN] * 12).wait("ctrl+z").type(ESC, "n").wait("Known servers").type(*[UP] * 1).wait("node19").type(ESC)
    t.type("q")
    assert t.end() == 0
    return t


def cleaning(root):
    home = root + "/home/u"
    t = start(root)
    t.wait("scanned").type("2").wait("Package manager").type(ENTER).wait("in use by").type("a").wait("10.5 MB selected")
    # Neither typing nor pasting a word with "cy" in it, nor a hasty answer, deletes anything.
    t.send("cy").wait("There is no trash").type("Y").wait("There is no trash").type(ESC).wait("There is no trash", gone=True)
    t.send("\x1b[200~cycy\x1b[201~").settle(0.6)
    t.type("c").wait("There is no trash").settle(0.5).type("\x19", ENTER).wait("There is no trash", gone=True)
    t.resize(20, 5)
    t.wait("larger").type("c").settle(0.5).type("y")
    t.resize(100, 30)
    t.wait("10.5 MB selected")
    assert os.path.exists(home + "/.npm/_cacache/a")
    t.type("c").wait("There is no trash").wait("2 items").settle(0.5).type("y").wait("Freed 10.5 MB.")
    assert not os.listdir(home + "/.npm/_cacache") and not os.listdir(home + "/.cache/pip") and os.path.exists(home + "/.cache/uv/busy")
    t.wait("1 Smart").wait("scanned just now").wait("Scanning", gone=True).type("6").wait("Cleaned 2 items")
    # A folder picked by hand, with a name that needs care, next to one that is in use by now.
    t.type("3").wait("largest first").click("data", 1).type(ENTER).wait("reading", gone=True)
    t.type("/", "red", ENTER).wait("1 found").type(" ", ESC, "/", "two", ENTER, " ", ESC).wait("4.20 MB selected, 2 items")
    busy = open(root + "/data/two\nlines/big")
    t.type("c").wait("red?[31m").settle(0.5).type("y").wait("1 of 2 not fully removed: in use by")
    assert not os.path.exists(root + "/data/red\x1b[31m\x1b]0;evil\x07") and os.path.exists(root + "/data/two\nlines/big")
    busy.close()
    t.wait("Scanning", gone=True).type("6").wait("of 2 not fully").type("3")
    # What is always kept cannot be selected, and nor can the folder around it.
    t.wait("/data").type("/", "keep me", ENTER, "p").wait("Kept.").type(" ").wait("always keep something").type(ESC)
    t.type("q")
    assert t.end() == 0
    return t


def servers(root):
    def add(t, name, host, *more):
        t.type("n").wait("Add a server").type(*more, DOWN, name, DOWN, host)

    t = start(root)
    t.wait("scanned")
    add(t, "far", "a b")
    t.type(ENTER).wait("may contain letters").type("\x15", "refuse", ENTER).wait("Server added").wait("far").wait("Nothing listens on that SSH port")
    # From the SSH config, with an agent of an older version on the server.
    put(f"{root}/srv/lab/.cache/diskbroom/old", 4096)
    t.type("n").wait("lab  SSH").click("lab  SSH").type(ENTER).wait("Server added").wait("lab  Linux", 20)
    assert len(os.listdir(f"{root}/srv/lab/.cache/diskbroom")) == 1, "the old agent is replaced"
    add(t, "pw", "secret", RIGHT)
    t.type(DOWN, DOWN, DOWN).send("\x1b[200~wrong\x1b[201~").settle().type(ENTER).wait("did not accept this login")
    assert "wrong" not in t.text()
    add(t, "pw2", "secret", RIGHT)
    t.type(DOWN, DOWN, DOWN, "pass word", ENTER).wait("pw2  Linux", 20)
    add(t, "gone", "dies")
    t.type(ENTER).wait("1234 files").wait("closed by remote host")
    add(t, "slow", "slow")
    t.type(ENTER).wait("Connecting")
    for size in [(20, 5), (200, 60), (60, 15), (100, 30)]:
        t.resize(*size)
        t.type("n", ESC)
    t.wait("Connecting").type("q").wait("Leave now?").type(ESC, "s").wait("Stopped.").wait("Connecting", gone=True)
    assert "▌ slow" in t.text()
    t.type("R").wait("off the list").settle(0.5).type("y").wait("slow is off the list").wait("▌ slow", gone=True)
    t.resize(80, 24)
    t.wait("/6]").type("]").type("[").wait("scanned" if "scanned" in t.text() else "/6]")
    t.type("q")
    assert t.end() == 0
    assert len(__import__("json").load(open(root + "/root/.local/share/diskbroom/servers.json"))) == 6
    return t


def mouse(root):
    t = start(root)
    t.wait("scanned").click("2 Clean").wait("Package manager").click("Package manager", -4).wait("/home/u/.cache/uv").click("▾").wait("/home/u/.cache/uv", gone=True)
    t.click("□").wait("selected").click("□", button=2).click("[ Clean ]").wait("There is no trash").click("[ esc go back ]").wait("There is no trash", gone=True)
    t.click("3 Folders").wait("largest first").click("data", 1).click("data", 1).wait("..").wait("reading", gone=True)
    t.click("data  largest").click("largest first").wait("/data  most files first")
    x, y = t.spot("/data")
    t.mouse(0, x, y).settle().wait("home")
    # While a filter is typed, a click on a key hint is that key and not a letter.
    t.type("/", "ho").wait("Filter ho").click("? help").wait("switch view").mouse(65, 50, 10).settle().mouse(0, 0, 0).settle().wait("switch view", gone=True)
    t.click("5 Charts").wait("Used space").click("q quit")
    assert t.end() == 0
    return t


def endings(root):
    """However it ends, the terminal is as it was."""
    for how in ("q", "\x03", signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        t = start(root).wait("scanned")
        t.send(how) if isinstance(how, str) else os.kill(t.pid, how)
        status = t.end()
        assert os.waitstatus_to_exitcode(status) == (0 if isinstance(how, str) else 128 + how), (how, status)
        t.restored()
        t.close()
    # The terminal is closed.
    t = start(root).wait("scanned")
    os.close(t.master)
    os.close(t.slave)
    for _ in range(100):
        pid, status = os.waitpid(t.pid, os.WNOHANG)
        if pid:
            break
        time.sleep(0.05)
    assert pid and os.waitstatus_to_exitcode(status) == 128 + signal.SIGHUP, status
    # From a shell with job control: ctrl+z, back with fg, resized in between.
    t = Term(root, ["/bin/sh", "-i"], env={"PS1": "shell> "}.items()).wait("shell>")
    t.send("diskbroom tui\r").wait("scanned").send("\x1a").wait("Stopped").send("echo we are $((40+2))\r").wait("we are 42")
    assert not t.modes - {"25", "2004"}, t.modes
    t.resize(90, 28)
    t.send("fg\r").wait("scanned").type("2").wait("node_modules").type("q").wait("shell>")
    assert not t.modes - {"25", "2004"}, t.modes
    t.send("exit\r")
    t.end()
    t.close()
    t = start(root, env={"TERM": "dumb"}.items())
    assert t.end() != 0 and not t.modes
    t.close()
    out = subprocess.run([shutil.which("chroot"), root, "/bin/diskbroom", "tui"], env={"HOME": "/root", "PATH": "/bin"}, capture_output=True, text=True)
    assert out.returncode and "needs a terminal" in out.stderr and not out.stdout
    t = start(root, env={"NO_COLOR": "1"}.items()).wait("scanned").type("2").wait("node_modules")
    assert not t.colors, t.colors
    return t


def quiet(root):
    """Nobody touches it, so it does nothing. Thousands of rows cost no more than a few."""
    t = start(root).wait("scanned").settle(0.5)
    cpu, raw = t.cpu(), t.raw
    t.settle(3)
    assert t.raw == raw and t.cpu() - cpu <= 0.01, f"idle: {t.raw - raw} bytes, {t.cpu() - cpu} s"
    raw = t.raw
    t.type("4").wait("/data").settle()
    for name, key in [("cursor", DOWN)] * 5:
        raw = t.raw
        t.type(key)
        assert t.raw - raw < 2500, f"one row down wrote {t.raw - raw} bytes"
    return t


def main():
    tmp = tempfile.mkdtemp(prefix="diskbroom-tui-")
    root = tmp + "/root"
    os.mkdir(root)
    begin = time.time()
    try:
        subprocess.run(["truncate", "-s", "300M", tmp + "/disk"], check=True)
        subprocess.run(["mkfs.ext4", "-q", tmp + "/disk"], check=True)
        subprocess.run(["mount", "-o", "loop", tmp + "/disk", root], check=True)
        system(root, sys.argv[1])
        with open(root + "/home/u/.cache/uv/busy"):
            t = start(root).wait("Press s to scan").send("s").wait("scanned just now")
            t.close()
            for test in [t for t in (views, mouse, cleaning, servers, endings, quiet) if t.__name__ in sys.argv[2:] or not sys.argv[2:]]:
                t = test(root)
                assert not t.odd, f"strange output: {t.odd}"
                t.close()
                print(f"ok {test.__name__} ({time.time() - begin:.0f} s)", flush=True)
    finally:
        subprocess.run(["umount", "-R", "-l", root])
        shutil.rmtree(tmp)
    print("all passed")


if __name__ == "__main__":
    if os.geteuid():
        sys.exit("needs root")
    if "INSIDE" not in os.environ:
        os.execvpe("unshare", ["unshare", "--mount", "--propagation", "private", sys.executable, "-B", *sys.argv], {**os.environ, "INSIDE": "1"})
    main()
