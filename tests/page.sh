#!/bin/bash
# page.sh [CHROME]: runs the real ui/app.js in Chrome with an invented server, see page.html. Ends with "all passed".
set -euo pipefail
cd "$(dirname "$0")"
chrome=${1:-$(command -v google-chrome chromium chromium-browser | head -1)}
home=$(mktemp -d); trap 'rm -rf "$home"' EXIT
out=$(timeout 60 "$chrome" --headless=new --no-sandbox --disable-gpu --user-data-dir="$home" --virtual-time-budget=60000 --dump-dom "file://$PWD/page.html" 2>"$home/log") || { cat "$home/log"; exit 1; }
sed -n '/^RESULT$/,/^END$/p' <<< "$out" | sed '1d;$d'
grep -q '^all passed$' <<< "$out" || { echo "FAILED"; exit 1; }
