#!/bin/bash
# tools.sh DIR: downloads the tools that compete.py runs into DIR. Needs Debian or Ubuntu, and changes nothing outside DIR.
set -euo pipefail
case $(uname -m) in x86_64) rust=x86_64 go=amd64 ;; *) rust=aarch64 go=arm64 ;; esac
mkdir -p "$1/x/deb" "$1/lib" "$1/uri" && cd "$1/x"
get() { curl -fsSL "https://github.com/$1" | tar xz; }
get "bootandy/dust/releases/download/v1.2.8/dust-v1.2.8-$rust-unknown-linux-musl.tar.gz"
get "Byron/dua-cli/releases/download/v3.2.0/dua-v3.2.0-$rust-unknown-linux-musl.tar.gz"
get "dundee/gdu/releases/download/v6.0.0/gdu_linux_$go.tgz"
cp dust-v*/dust dua-v*/dua .. && cp "gdu_linux_$go" ../gdu
apt-get -q download ncdu duc qdirstat liburi-perl "$(apt-cache depends duc | sed -n 's/.*Depends: \(libtokyocabinet.*\)/\1/p')"
for d in *.deb; do dpkg -x "$d" deb; done
cp deb/usr/bin/{ncdu,duc,qdirstat-cache-writer} ..
cp -P deb/usr/lib/*/libtokyocabinet.so* ../lib/
cp -r deb/usr ../uri/
cd .. && rm -r x
