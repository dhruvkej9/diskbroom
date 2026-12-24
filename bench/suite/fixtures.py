# fixtures.py DIR [big]: test folders. big adds 1M files and 3000 files of 1.1 MB (about 3.5 GB).
import os, sys
R = sys.argv[1]; big = 'big' in sys.argv[2:]; d = b"x" * 100
def files(p, n, data=d):
    os.makedirs(p, exist_ok=True)
    for i in range(n):
        with open(f"{p}/f{i:07}.txt", "wb") as f: f.write(data)
def once(name, make):
    # An empty folder may be a mount point made for it, such as a disk with enough inodes for a million files.
    p = f"{R}/{name}"
    if not os.path.exists(p):
        make(p)
    elif os.path.ismount(p) and os.listdir(p) in ([], ["lost+found"]):
        make(p + "/in")
os.makedirs(R, exist_ok=True)
once("empty", lambda p: os.makedirs(p))
once("flat", lambda p: files(p, 30000))
once("flat100k", lambda p: files(p, 100000))
once("wide", lambda p: [files(f"{p}/d{i}", 100) for i in range(300)])
def nested(p):
    for i in range(300): p += "/n"; files(p, 100)
once("nested", nested)
once("many", lambda p: [files(f"{p}/d{i}", 10) for i in range(3000)])
once("spread", lambda p: [files(f"{p}/d{i}", 150) for i in range(1000)])
def links(p):
    files(f"{p}/a", 200, b"y" * 3000000)
    os.makedirs(f"{p}/b")
    for i in range(200): os.link(f"{p}/a/f{i:07}.txt", f"{p}/b/l{i}")
    for i in range(50): os.link(f"{p}/a/f{i:07}.txt", f"{p}/a/again{i}")
once("links", links)
def sparse(p):
    os.makedirs(p)
    for i in range(500):
        with open(f"{p}/s{i}", "wb") as f: f.truncate((i + 1) << 24); f.seek(i * 4096); f.write(b"z" * 8192)
once("sparse", sparse)
def mixed(p):
    # Many equal small files beside a few large ones, the case where lists can tie.
    files(p, 5000)
    for i in range(400):
        with open(f"{p}/big{i}", "wb") as f: os.posix_fallocate(f.fileno(), 0, (1 << 20) + i * 4096)
once("mixed", mixed)
if big:
    once("million", lambda p: [files(f"{p}/d{i:04}", 1000) for i in range(1000)])
    def large(p):
        os.makedirs(p)
        for i in range(3000):
            with open(f"{p}/b{i:05}", "wb") as f: os.posix_fallocate(f.fileno(), 0, 1_150_000)
    once("large3000", large)
