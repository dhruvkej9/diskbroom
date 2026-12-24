#!/bin/bash
# compete.sh DISKBROOM TOOLS RUNS DIR...   the size of each folder with diskbroom and with other tools, warm.
# TOOLS is a folder with the programs dust, dua, gdu, ncdu, duc and qdirstat-cache-writer. Missing ones are left out.
# COLD=1 empties the disk cache before each run (root only) and prints wall times alone.
b=$1 t=$2 n=$3; shift 3; here=$(cd "$(dirname "$0")" && pwd); tmp=$(mktemp -d)
[ -x "$here/launch" ] || cc -O2 -o "$here/launch" "$here/launch.c"
run() {
  local name=$1; shift
  [ -x "$(command -v "$1")" ] || return
  printf '%-10s %-10s ' "${d##*/}/" "$name"
  if [ -n "$COLD" ]; then
    for _ in $(seq "$n"); do
      sync; echo 3 > /proc/sys/vm/drop_caches
      s=$(date +%s%N); "$@" < "$tmp/ask" > /dev/null 2>&1; echo $((($(date +%s%N) - s) / 1000000))
    done | sort -n | awk '{w[NR]=$1} END {print "p50", w[int((NR+1)/2)], "ms  best", w[1], "ms"}'
  else
    "$here/launch" "$n" "$tmp/ask" "$@"
  fi
}
for d in "$@"; do
  d=$(realpath "$d"); echo "{\"path\":\"$d\"}" > "$tmp/ask"
  run diskbroom "$b" agent folder
  # The whole disk with cleanup suggestions, programs in use and history: more than the others do.
  [ "$d" = / ] && run scan-full "$b" agent scan full
  [ "$d" = / ] && run scan-quick "$b" agent scan
  run du du -xs "$d"
  run dust "$t/dust" -x -P -d 1 "$d"
  run dua "$t/dua" -x aggregate "$d" /dev/null
  run gdu "$t/gdu" -x -n -p -c "$d"
  run ncdu "$t/ncdu" -x -0 -o /dev/null "$d"
  run duc "$t/duc" index -x -d "$tmp/duc.db" "$d"
  run qdirstat "$t/qdirstat-cache-writer" "$d" "$tmp/qdirstat.cache.gz"
done
rm -r "$tmp"
