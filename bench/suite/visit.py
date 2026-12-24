# Read only. Writes visit.txt: the folders (D) and big files (F) a quick scan with stored subtree totals still has to ask for.
# Counts which folders a quick scan has to visit, under different rules.
import os, time, sys
sys.setrecursionlimit(6000)
now = time.time(); MB = 1 << 20; RECENT = 2 * 86400
v = os.statvfs('/'); MIN = max(MB, int((v.f_blocks - v.f_bfree) * v.f_frsize / 10000)); root = os.stat('/').st_dev
end = time.time() + 150
tot = dict(dirs=0, files=0, big=0, hard_small=0, recent_small=0, old=0)
vis = {'all folders (today)': 0, 'skip only fully quiet subtrees': 0, 'also cache small hardlinks and recent files': 0}
upper = {p.split('upperdir=')[1].split(',')[0] for p in open('/proc/self/mountinfo') if 'upperdir=' in p}
partial = False

def go(d, over):
    global partial
    over = over or d in upper
    mine = []; b = f = 0; big = hard = rec = False; subs = []
    if time.time() > end:
        partial = True
        return b, f, big, hard, rec
    try: it = list(os.scandir(d))
    except OSError: it = []
    tot['dirs'] += 1
    for e in it:
        try: s = e.stat(follow_symlinks=False)
        except OSError: continue
        if e.is_dir(follow_symlinks=False):
            if s.st_dev == root: subs.append(e.path)
            continue
        z = s.st_blocks * 512; b += z; f += 1; tot['files'] += 1
        if z >= MB: big = True; mine.append(e.name); tot['big'] += 1
        elif s.st_nlink > 1: hard = True; tot['hard_small'] += 1
        elif s.st_mtime >= now - RECENT: rec = True; tot['recent_small'] += 1
        else: tot['old'] += 1
    for p in subs:
        r = go(p, over); b += r[0]; f += r[1]; big |= r[2]; hard |= r[3]; rec |= r[4]
    node = b >= MIN or f >= 3000
    vis['all folders (today)'] += 1
    vis['skip only fully quiet subtrees'] += node or big or hard or rec
    vis['also cache small hardlinks and recent files'] += node or big or (over and rec)
    if node or big or (over and rec): out.append((d, mine))
    return b, f, big, hard, rec

out = []
t = time.time(); go('/', False)
print(tot); print(vis, 'min node MB', MIN >> 20, 'overlays', len(upper), 'PARTIAL' if partial else 'complete', '%.0fs' % (time.time() - t))

with open(sys.argv[1], 'wb') as o:
    for d, m in out:
        if '\n' in d: continue
        o.write(b'D' + os.fsencode(d) + b'\n' + b''.join(b'F' + os.fsencode(x) + b'\n' for x in m if '\n' not in x))
