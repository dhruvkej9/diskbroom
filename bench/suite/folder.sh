#!/bin/bash
# folder.sh FIXTURES RUNS BINARY...   a close look at every fixture, binaries taking turns
d=$1 n=$2; shift 2; here=$(cd "$(dirname "$0")" && pwd)
[ "$here/launch" -nt "$here/launch.c" ] || cc -O2 -o "$here/launch" "$here/launch.c" || exit
ask=$(mktemp)
for l in "$d"/*/; do
  l=${l%/}; echo "{\"path\":\"$l\"}" > "$ask"
  for b in "$@"; do printf '%-8s %-12s ' "${l##*/}" "${b##*/}"; "$here/launch" "$n" "$ask" "$b" agent folder; done
done
rm "$ask"
