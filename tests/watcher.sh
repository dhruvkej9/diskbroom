#!/bin/bash
# watcher.sh DISKBROOM: runs a real watcher and real scans in a small system of its own, made of two disk images, and
# checks after each kind of trouble that a quick scan says the same as a full one. Needs root and a static binary.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "needs root" >&2; exit 1; }
if [ -z "${INSIDE:-}" ]; then INSIDE=1 exec unshare --mount --propagation private "$0" "$@"; fi
bin=$(realpath "$1") tmp=$(mktemp -d) root=$tmp/root pid=
trap '[ -z "$pid" ] || { kill -9 "$pid"; wait "$pid"; } 2>/dev/null || true; umount -R -l "$root"; rm -rf --one-file-system "$tmp"' EXIT
mkdir "$root"
for i in a b; do truncate -s 400M "$tmp/$i.img"; mkfs.ext4 -q "$tmp/$i.img"; done
mount -o loop "$tmp/a.img" "$root"
mkdir -p "$root"/{proc,disk,data,etc,var/cache/diskbroom}
mount -t proc proc "$root/proc"
mount -t tmpfs tmpfs "$root/var/cache/diskbroom"
mount -o loop "$tmp/b.img" "$root/disk"
cp "$bin" "$root/diskbroom"
touch "$root/var/cache/diskbroom/incremental"
state=$root/var/cache/diskbroom/watch.state

files() { # DIR FROM TO: small files in folders of 100
  for i in $(seq "$2" 100 "$3"); do mkdir -p "$1/d$i"; for j in $(seq 0 99); do echo "$i $j" > "$1/d$i/f$j"; done; done
}
session() { od -An -tx8 -j8 -N8 "$state" | tr -d ' '; }
start() {
  chroot "$root" /diskbroom agent watch & pid=$!
  for _ in $(seq 100); do [ -S "$root/var/cache/diskbroom/watch.sock" ] && return; sleep .05; done
  echo "the watcher did not start"; exit 1
}
scan() { chroot "$root" /diskbroom agent scan "$@" | tail -1; }
facts() { jq -S '[.files, [.trees[] | [recurse(.c[]?) | [.n, .s, .f]]], .groups, .top]'; }
same() { # NAME [quick]: with "quick" the scan must not have fallen back to reading everything
  local q f; q=$(scan); f=$(scan full)
  if ! diff <(facts <<< "$q") <(facts <<< "$f") > "$tmp/diff"; then echo "FAILED $1"; head -40 "$tmp/diff"; exit 1; fi
  if [ "${2:-}" = quick ] && [ "$(jq .quick <<< "$q")" != true ]; then echo "FAILED $1: not a quick scan, $(jq .why <<< "$q")"; exit 1; fi
  if [ "${2:-}" != quick ] && [ -n "${2:-}" ] && [ "$(jq -r .why <<< "$q")" != "$2" ]; then echo "FAILED $1: the reason is $(jq .why <<< "$q")"; exit 1; fi
  echo "ok $1 (quick: $(jq .quick <<< "$q"), $(jq .files <<< "$q") files)"
}

# Small files that are older than any scan: nothing but the watcher, or a scan of everything, notices when one grows.
home=$root/data/home/u
echo "u:x:1000:1000::/data/home/u:/bin/sh" > "$root/etc/passwd"
for d in .cache/pip/a .vscode-server/bin/old .vscode-server/bin/new; do
  mkdir -p "$home/$d"; for i in $(seq 40); do head -c 60000 /dev/zero > "$home/$d/f$i"; done
done
find "$home" -exec touch -h -d "200 days ago" {} +; touch -d "100 days ago" "$home/.vscode-server/bin/new"
grow() { # FILE: 200 KB more, with the old date and no trace in the folder around it
  local before; before=$(stat -c '%y %z' "$(dirname "$1")")
  head -c 200000 /dev/zero >> "$1"; touch -d "200 days ago" "$1"
  [ "$(stat -c '%y %z' "$(dirname "$1")")" = "$before" ] || { echo "FAILED: the folder changed too"; exit 1; }
}
grow_all() { for d in .cache/pip/a .vscode-server/bin/old .vscode-server/bin/new; do grow "$home/$d/$1"; done; grow "$root/data/quiet/$1"; }
mkdir "$root/data/quiet"; for i in $(seq 9); do echo "$i" > "$root/data/quiet/f$i"; done
find "$root/data/quiet" -exec touch -d "200 days ago" {} +
look() { chroot "$root" /diskbroom agent folder <<< "{\"path\":\"$1\"}" | tail -1 | jq .ages.total; }
close() { # NAME PATH: a close look has to say the same as one without anything saved
  local seen real; seen=$(look "$2"); mv "$root/var/cache/diskbroom/folders" "$tmp/folders"; real=$(look "$2"); mv "$tmp/folders" "$root/var/cache/diskbroom/folders"
  if [ "$seen" != "$real" ] || [ "$real" -le 0 ]; then echo "FAILED: $1: $seen, the disk has $real"; exit 1; fi
  echo "ok $1"
}

files "$root/data" 0 1900; files "$root/disk/x" 0 1900
start; scan full > /dev/null
same "nothing changed" quick
for id in dev-caches ai-versions; do scan | jq -e --arg id "$id" '.groups[] | select(.id == $id)' > /dev/null || { echo "FAILED: no $id to compare"; exit 1; }; done
scan | jq -e '[.groups[].items[] | select(.blocked)] | length > 0' > /dev/null || { echo "FAILED: nothing protected to compare"; exit 1; }
echo more >> "$root/data/d0/f1"; truncate -s 90000 "$root/disk/x/d0/f1"; ln "$root/disk/x/d100/f1" "$root/disk/x/d200/link"
same "grown, truncated and linked files" quick

# The watcher stops listening to a file that changes all the time, but only until the next scan.
often() { python3 -c 'import os, sys, time
for i in range(int(sys.argv[2])): os.truncate(sys.argv[1], int(sys.argv[3]) + i * 5000); time.sleep(.04)' "$@"; }
often "$root/disk/x/d300/f2" 10 10000
same "a file that changes all the time" quick
often "$root/disk/x/d300/f2" 1 200000
same "the same file after the scan" quick
often "$root/disk/x/d300/f2" 10 300000

# A write through a mapping tells the watcher nothing, and a container knows the file under another path.
truncate -s 500000 "$root/data/d1000/map"; touch -d "200 days ago" "$root/data/d1000/map"; sync "$root/data/d1000"
mkdir "$tmp/inside" "$tmp/turn"
# shellcheck disable=SC2016
unshare --mount sh -c 'mount --bind "$1" "$2" && exec python3 -c "$4" "$2/map" "$3"' _ "$root/data/d1000" "$tmp/inside" "$tmp/turn" '
import mmap, os, sys, time
with open(sys.argv[1], "r+b") as f: m = mmap.mmap(f.fileno(), 0)
open(sys.argv[2] + "/ready", "w").close()
while not os.path.exists(sys.argv[2] + "/go"): time.sleep(.02)
m[:] = b"x" * len(m); m.flush()
open(sys.argv[2] + "/done", "w").close()
time.sleep(60)' & mapper=$!
turn() { for _ in $(seq 200); do [ -e "$tmp/turn/$1" ] && return; sleep .05; done; echo "FAILED: no $1"; exit 1; }
turn ready; sleep 3; scan full > /dev/null
touch "$tmp/turn/go"; turn "done"
same "a mapped file written from inside a container" quick
kill "$mapper"; wait "$mapper" 2> /dev/null || true

before=$(session)
echo x > "$root/disk/x/d300/f1"
umount "$root/disk" || { echo "FAILED: a watched disk cannot be unmounted"; exit 1; }
echo "ok unmounted while watched"
same "a disk is gone"
mkdir "$tmp/away"; mount -o loop "$tmp/b.img" "$tmp/away"
rm -r "$tmp/away/x/d400"; truncate -s 50000 "$tmp/away/x/d500/f1"; files "$tmp/away/new" 0 100
umount "$tmp/away"; mount -o loop "$tmp/b.img" "$root/disk"
same "a disk is back, changed elsewhere"
[ "$(session)" != "$before" ] || { echo "FAILED: the session outlived the disk"; exit 1; }
echo y >> "$root/disk/new/d0/f1"
same "changes on the disk that came back" quick
umount "$root/disk"; mount -o loop "$tmp/b.img" "$root/disk"; truncate -s 70000 "$root/disk/x/d600/f1"
same "unmounted and mounted in one go"

before=$(session)
kill -STOP "$pid"; files "$root/data/flood" 0 19900; truncate -s 80000 "$root/data/d700/f1"; kill -CONT "$pid"
same "more events than the kernel keeps"
[ "$(session)" != "$before" ] || { echo "FAILED: lost events went unnoticed"; exit 1; }

kill -9 "$pid"; wait "$pid" 2> /dev/null || true
truncate -s 60000 "$root/data/d800/f1"
same "no watcher" "the watcher is not running"
rm "$root/var/cache/diskbroom/watch.sock"; start; truncate -s 65000 "$root/data/d900/f1"
same "a new watcher" "the watcher started after the last scan"

scan full > /dev/null
grow_all f1
close "a close look at old files that grew" /data/home
same "old files that grew while watched" quick
stop() { kill -9 "$pid"; wait "$pid" 2> /dev/null || true; rm "$root/var/cache/diskbroom/watch.sock"; }
stop; grow_all f2; start
same "old files that grew between two watchers"
same "the scan after that" quick
stop; grow_all f3
same "old files that grew after the watcher ended"
same "without a watcher" quick
start; grow_all f4
same "old files that grew before a new watcher was asked"
same "the scan after that one" quick

# The large file keeps the folder from being taken as one, so its small subfolders have totals of their own.
for d in a b c d; do mkdir -p "$home/mix/$d/in"; for i in $(seq 30); do head -c 9000 /dev/zero > "$home/mix/$d/in/f$i"; done; done
head -c 3000000 /dev/zero > "$home/mix/large"; ln "$home/mix/a/in/f1" "$home/mix/b/in/link"
find "$home/mix" -exec touch -h -d "200 days ago" {} +
exec 7>> "$home/mix/d/in/f1"; sleep 3; scan full > /dev/null
same "small folders beside a large file" quick
grow "$home/mix/a/in/f2"; same "a small file there that grew after the scan" quick
grow "$home/mix/b/in/link"; same "a file there that grew through its other name" quick
scan full > /dev/null; head -c 400000 /dev/zero >&7; same "a file there that grew through an open handle" quick
scan full > /dev/null; python3 -c 'import os; os.ftruncate(7, 100)'; same "the same file cut through that handle" quick
exec 7>&-
scan full > /dev/null; mv "$home/mix/c" "$home/.cache/pip/moved"; mv "$home/.cache/pip/a" "$home/mix/was-cache"
same "folders moved into a rule and out of one" quick
scan full > /dev/null; mv "$home/mix/b" "$home/mix/c"; mv "$home/mix/a" "$home/mix/b"
same "folders that took the name of another" quick
stop; truncate -s 700000 "$home/mix/d/in/f3"; touch -d "200 days ago" "$home/mix/d/in/f3"; start
same "a small file there that grew without a watcher"
mv "$home/.cache/pip/moved" "$home/mix/a"; mv "$home/mix/was-cache" "$home/.cache/pip/a"; scan full > /dev/null

# A file can really be named like a deleted one. The second one here is deleted, but has another name left.
odd="$home/mix/d/in/real (deleted)"; head -c 9000 /dev/zero > "$odd"
mkdir "$home/mix/left"; for i in $(seq 30); do head -c 9000 /dev/zero > "$home/mix/left/f$i"; done
head -c 9000 /dev/zero > "$home/mix/a/in/linked"; ln "$home/mix/a/in/linked" "$home/mix/left/linked"
find "$home/mix" -exec touch -h -d "200 days ago" {} +
python3 -c 'import os, sys, time
files = [open(p, "r+b") for p in sys.argv[2:]]
for f in files: os.ftruncate(f.fileno(), 500000); os.utime(f.fileno(), (1, 1))
os.unlink(sys.argv[3])
open(sys.argv[1] + "/ready3", "w").close()
while not os.path.exists(sys.argv[1] + "/go3"): time.sleep(.02)
for f in files: os.pwrite(f.fileno(), b"x" * 400000, 0); os.utime(f.fileno(), (1, 1)); os.fsync(f.fileno())
open(sys.argv[1] + "/done3", "w").close(); time.sleep(60)' "$tmp/turn" "$odd" "$home/mix/a/in/linked" & holder=$!
turn ready3; sleep 3; scan full > /dev/null; touch "$tmp/turn/go3"; turn done3
same "an open file named like a deleted one" quick
close "a close look at that file" "${home#"$root"}"
kill "$holder"; wait "$holder" 2> /dev/null || true
same "the same file, closed" quick
rm -r "$odd" "$home/mix/left"; scan full > /dev/null

# New files without blocks, more than share one wait, beside others. Some get blocks later, with an old date.
mkdir "$home/holes"; for i in $(seq 200); do truncate -s 100000 "$home/holes/s$i"; done
for i in $(seq 20); do echo "$i" > "$home/holes/f$i"; ln "$home/holes/s$i" "$home/holes/link$i"; done
same "new files without blocks" quick
for i in 1 64 65 199; do printf %09000d 1 | dd of="$home/holes/s$i" conv=notrunc status=none; touch -d "200 days ago" "$home/holes/s$i"; done
same "some of them got blocks" quick
rm -r "$home/holes"; scan full > /dev/null

# The other names of these files lie in folders that look unchanged. All of them stay below 1 MB: in larger folders the
# name that is met first gets the size, and with several threads that is not always the same one.
for d in calm calm2; do mkdir "$home/$d"; for i in $(seq 40); do echo "$i" > "$home/$d/f$i"; done; find "$home/$d" -exec touch -d "200 days ago" {} +; done
sleep 3; scan full > /dev/null; mkdir -p "$home/names/deep"; cp -al "$home/calm" "$home/names/deep/a"
close "a close look at files with a second name" /data/home
[ "$(scan | jq '.again // 0')" -gt 0 ] || { echo "FAILED: nothing was looked for"; exit 1; }
same "files with a second name" quick
scan full > /dev/null; cp -al "$home/calm2" "$home/names/gone"; rm -r "$home/names/gone"
again=$(scan | jq '.again // 0'); [ "$again" -gt 0 ] || { echo "FAILED: the second look was not needed"; exit 1; }
[ "$(scan | jq .again)" = null ] || { echo "FAILED: every scan looks twice"; exit 1; }
same "a second name that came and went" quick
grow "$home/calm2/f7"; same "one of these files that grew after that" quick
scan full > /dev/null; cp -al "$home/calm" "$home/names/deep/b"
rm "$root/var/cache/diskbroom/incremental"; scan > /dev/null; touch "$root/var/cache/diskbroom/incremental"
same "a scan in normal mode in between"
truncate -s 500000 "$home/names/map"; touch -d "200 days ago" "$home/names/map"; sync "$home/names"
python3 -c 'import mmap, os, sys, time
with open(sys.argv[1], "r+b") as f: m = mmap.mmap(f.fileno(), 0)
open(sys.argv[2] + "/ready2", "w").close()
while not os.path.exists(sys.argv[2] + "/go2"): time.sleep(.02)
m[:] = b"x" * len(m); m.flush()
open(sys.argv[2] + "/done2", "w").close(); time.sleep(60)' "$home/names/map" "$tmp/turn" & mapper=$!
turn ready2; scan full > /dev/null; touch "$tmp/turn/go2"; turn done2
close "a close look at a mapped file" "${home#"$root"}"
kill "$mapper"; wait "$mapper" 2> /dev/null || true

before=$(session)
kill -STOP "$pid"; files "$root/data/flood2" 0 19900; grow_all f5; kill -CONT "$pid"
same "old files that grew among lost events"
[ "$(session)" != "$before" ] || { echo "FAILED: lost events went unnoticed"; exit 1; }
same "the scan after lost events" quick

# A folder with more names gets larger itself. Its size is in the record of the folder around it, which did not change.
sleep 3; scan full > /dev/null
for i in $(seq 5000); do : > "$root/data/d$((i % 19 * 100))/names$i"; done; scan > /dev/null
same "folders that grew by their own list of names" quick
rm "$root/data"/*/names*

# The list of changes stays in memory until a scan asks for it.
written() { sync -f "$state"; awk '/^write_bytes/ {print $2}' "/proc/$pid/io"; }
for i in $(seq 5000); do : > "$root/data/d$((i % 19 * 100))/many$i"; done; scan > /dev/null
saved=$(stat -c '%i %Y' "$state") before=$(written)
for i in $(seq 40); do echo "$i" >> "$root/data/quiet/busy$((i % 5))"; echo "$i" > "$root/data/quiet/new$i"; sleep .1; done
[ "$(stat -c '%i %Y' "$state") $(written)" = "$saved $before" ] || { echo "FAILED: the watcher wrote without a question"; exit 1; }
echo "ok changes without a scan write nothing"
same "the scan after that long silence" quick
[ "$(stat -c '%i %Y' "$state")" != "$saved" ] || { echo "FAILED: a scan got an old list"; exit 1; }
rm "$root/data"/*/many*
mv "${state%.state}.sock" "$state.away"; echo x >> "$root/data/d0/f9"
same "a watcher that cannot be asked" "the watcher did not answer"
mv "$state.away" "${state%.state}.sock"
same "the same watcher, asked again" quick

scan full > /dev/null
cache=$root/var/cache/diskbroom/folders size=$(stat -c %s "$root/var/cache/diskbroom/folders")
for _ in $(seq 200); do printf '\377' | dd of="$cache" bs=1 seek=$((40 + RANDOM * RANDOM % (size - 60))) conv=notrunc status=none; done
same "a damaged cache"
truncate -s $((size / 2)) "$cache"
same "half a cache"

( trap 'exit 0' TERM; n=0; while :; do n=$((n + 1)); echo "$n" >> "$root/data/d$((n % 19 * 100))/f$((n % 100))"; mv "$root/data/d0/f5" "$root/data/d0/f5b"; mv "$root/data/d0/f5b" "$root/data/d0/f5"; done ) & writer=$!
for _ in 1 2 3 4 5; do scan > /dev/null; done
kill "$writer"; wait "$writer" || true
same "after scans with a program writing" quick
echo "all passed"
