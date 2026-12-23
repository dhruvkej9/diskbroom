#!/bin/sh
# Usage: run.sh BIN...   Best of 5, each in a pseudo terminal of 128 x 34.
for b in "$@"; do
  for _ in 1 2 3 4 5; do
    TERM=xterm-256color script -qec "stty cols 128 rows 34; /usr/bin/time -o /tmp/tui.time -f '%e %U %S %M' $b" /dev/null </dev/null >/dev/null 2>&1
    tail -1 /tmp/tui.time
  done | sort -n | head -1 | awk -v b="$(basename "$b")" -v s="$(stat -c %s "$b")" '{printf "%-10s wall=%s cpu=%.2f rss_kb=%s size=%s\n", b, $1, $2+$3, $4, s}'
done
