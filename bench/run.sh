#!/bin/sh
# Usage: run.sh TREE BIN...   Warm cache, best of 7. Prints wall s, CPU s, peak RSS KB, binary bytes.
tree=$1; shift
for b in "$@"; do "$b" "$tree" >/dev/null 2>&1; done
for b in "$@"; do
  for _ in 1 2 3 4 5 6 7; do
    /usr/bin/time -f "%e %U %S %M" "$b" "$tree" 2>&1 >/dev/null | tail -1
  done | sort -n | head -1 | awk -v b="$(basename "$b")" -v s="$(stat -c %s "$b")" '{printf "%-8s wall=%s cpu=%.2f rss_kb=%s size=%s\n", b, $1, $2+$3, $4, s}'
done
