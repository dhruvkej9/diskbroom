#!/bin/sh
# Installs or updates diskbroom as a systemd service on Ubuntu (x86_64 and arm64).
#   curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | sh
# Options (after `sh -s --`): --listen ADDR  --no-login  --public-host NAME  --uninstall
set -eu
# The closing brace at the end makes sure that nothing runs when only a part of this file arrived.
{

repo=https://github.com/dhruvkej9/diskbroom
bin=/usr/local/bin/diskbroom
unit=/etc/systemd/system/diskbroom.service
listen=127.0.0.1:7373
extra=
version=${DISKBROOM_VERSION:-latest}

die() { echo "diskbroom: $*" >&2; exit 1; }
root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }
need() { command -v "$1" >/dev/null || die "$1 is needed, install it first: apt-get install $1"; }
# The curl of Ubuntu 20.04 has no --retry-all-errors.
get() { for n in 1 2 3; do curl -fsSL --connect-timeout 15 "$@" && return; sleep "$n"; done; return 1; }
safe() { case $1 in '' | *[!A-Za-z0-9.:_-]*) die "bad value: $1" ;; esac; }

configured=
while [ $# -gt 0 ]; do
  case $1 in
    --listen) safe "${2:-}"; listen=$2; configured=1; shift ;;
    --no-login) extra="$extra --no-login"; configured=1 ;;
    --public-host) safe "${2:-}"; extra="$extra --public-host $2"; configured=1; shift ;;
    --uninstall)
      command -v systemctl >/dev/null || die "there is no systemd, remove $bin by hand"
      root systemctl disable --now diskbroom 2>/dev/null || true
      root rm -f "$unit" "$bin"
      root systemctl daemon-reload
      echo "Removed. Settings stay in ~/.local/share/diskbroom and ~/.config/diskbroom, delete both to forget them."
      exit 0 ;;
    *) die "unknown option $1" ;;
  esac
  shift
done

[ "$(uname -s)" = Linux ] || die "only Linux is supported"
[ -d /run/systemd/system ] || die "systemd is needed. In WSL, put systemd=true under [boot] in /etc/wsl.conf and run: wsl --shutdown"
case $(uname -m) in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) die "no build for $(uname -m)" ;;
esac

[ "$(id -u)" = 0 ] || need sudo
need curl
# Pin the version first: a release published between the two downloads would break the checksum.
if [ "$version" = latest ]; then version=$(get -I -o /dev/null -w '%{url_effective}' "$repo/releases/latest" | sed 's|.*/||'); fi
case $version in v[0-9]*) ;; *) die "could not find the latest release, is github.com reachable?" ;; esac
url=$repo/releases/download/$version
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "Downloading diskbroom ($version, $arch)"
get "$url/diskbroom-linux-$arch" -o "$tmp/diskbroom-linux-$arch" || die "could not download $url/diskbroom-linux-$arch"
get "$url/SHA256SUMS" -o "$tmp/SHA256SUMS" || die "could not download $url/SHA256SUMS"
(cd "$tmp" && sha256sum --check --ignore-missing --status SHA256SUMS) || die "the download does not match its checksum"
root install -m 755 "$tmp/diskbroom-linux-$arch" "$bin"

# The service runs as the person who installs it, so it can use their SSH keys and config.
# An update keeps that person, whoever runs it, because the servers and the token are theirs.
user=$(sed -n 's/^User=//p' "$unit" 2>/dev/null || true)
user=${user:-${SUDO_USER:-$(id -un)}}
home=$(getent passwd "$user" | cut -d: -f6)
if [ ! -f "$unit" ] || [ -n "$configured" ]; then
  root tee "$unit" >/dev/null <<UNIT
[Unit]
Description=diskbroom disk cleaner
After=network-online.target
Wants=network-online.target

[Service]
User=$user
Environment=HOME=$home
ExecStart=$bin serve --listen $listen$extra
Restart=on-failure
RestartSec=2
CPUWeight=20
IOWeight=20

[Install]
WantedBy=multi-user.target
UNIT
fi
root systemctl daemon-reload
root systemctl enable --quiet diskbroom
# A service that failed often is not started again without this.
root systemctl reset-failed diskbroom 2>/dev/null || true
root systemctl restart diskbroom
sleep 1
root systemctl is-active --quiet diskbroom || die "the service did not start, see: journalctl -u diskbroom"

listen=$(sed -n 's/^ExecStart=.*--listen \([^ ]*\).*/\1/p' "$unit")
echo
echo "Running at http://$listen"
if grep -q -e --no-login "$unit"; then
  echo "Login is off. Keep it behind a proxy that checks who you are."
else
  if [ "$(id -un)" = "$user" ]; then token=$(HOME=$home "$bin" token); else token=$(root runuser -u "$user" -- env HOME="$home" "$bin" token); fi
  echo "Access token: $token"
fi
if command -v tailscale >/dev/null; then
  echo "Open it from your other devices: sudo tailscale serve --bg --https=7373 http://$listen"
fi
}
