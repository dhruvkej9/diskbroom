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
  if [ "${2:-}" = quick ] && [ "$(jq .quick <<< "$q")" != true ]; then echo "FAILED $1: not a quick scan"; exit 1; fi
  echo "ok $1 (quick: $(jq .quick <<< "$q"), $(jq .files <<< "$q") files)"
}

files "$root/data" 0 1900; files "$root/disk/x" 0 1900
start; scan full > /dev/null
same "nothing changed" quick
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
same "no watcher"
rm "$root/var/cache/diskbroom/watch.sock"; start; truncate -s 65000 "$root/data/d900/f1"
same "a new watcher"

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
