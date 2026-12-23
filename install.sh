#!/bin/sh
# Installs or updates diskbroom as a systemd service on Ubuntu (x86_64 and arm64).
#   curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | sh
# Options (after `sh -s --`): --listen ADDR  --no-login  --public-host NAME  --uninstall
set -eu

repo=https://github.com/dhruvkej9/diskbroom
bin=/usr/local/bin/diskbroom
unit=/etc/systemd/system/diskbroom.service
listen=127.0.0.1:7373
extra=
version=${DISKBROOM_VERSION:-latest}

die() { echo "diskbroom: $*" >&2; exit 1; }
root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }
safe() { case $1 in '' | *[!A-Za-z0-9.:_-]*) die "bad value: $1" ;; esac; }

configured=
while [ $# -gt 0 ]; do
  case $1 in
    --listen) safe "${2:-}"; listen=$2; configured=1; shift ;;
    --no-login) extra="$extra --no-login"; configured=1 ;;
    --public-host) safe "${2:-}"; extra="$extra --public-host $2"; configured=1; shift ;;
    --uninstall)
      root systemctl disable --now diskbroom 2>/dev/null || true
      root rm -f "$unit" "$bin"
      root systemctl daemon-reload
      echo "Removed. Settings stay in ~/.local/share/diskbroom, delete that folder to forget them."
      exit 0 ;;
    *) die "unknown option $1" ;;
  esac
  shift
done

[ "$(uname -s)" = Linux ] || die "only Linux is supported"
command -v systemctl >/dev/null || die "systemd is needed. In WSL, put systemd=true under [boot] in /etc/wsl.conf and run: wsl --shutdown"
case $(uname -m) in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) die "no build for $(uname -m)" ;;
esac

# Pin the version first: a release published between the two downloads would break the checksum.
if [ "$version" = latest ]; then version=$(curl -fsSLI --retry 4 --retry-all-errors -o /dev/null -w '%{url_effective}' "$repo/releases/latest" | sed 's|.*/||'); fi
case $version in v[0-9]*) ;; *) die "could not find the latest release" ;; esac
url=$repo/releases/download/$version
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "Downloading diskbroom ($version, $arch)"
curl -fsSL --retry 4 --retry-all-errors "$url/diskbroom-linux-$arch" -o "$tmp/diskbroom-linux-$arch"
curl -fsSL --retry 4 --retry-all-errors "$url/SHA256SUMS" -o "$tmp/SHA256SUMS"
(cd "$tmp" && sha256sum --check --ignore-missing --status SHA256SUMS) || die "the download does not match its checksum"
root install -m 755 "$tmp/diskbroom-linux-$arch" "$bin"

# The service runs as the person who installs it, so it can use their SSH keys and config.
user=${SUDO_USER:-$(id -un)}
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
CPUWeight=20
IOWeight=20

[Install]
WantedBy=multi-user.target
UNIT
fi
root systemctl daemon-reload
root systemctl enable --quiet diskbroom
root systemctl restart diskbroom
sleep 1
systemctl is-active --quiet diskbroom || die "the service did not start, see: journalctl -u diskbroom"

listen=$(sed -n 's/^ExecStart=.*--listen \([^ ]*\).*/\1/p' "$unit")
echo
echo "Running at http://$listen"
if grep -q -e --no-login "$unit"; then
  echo "Login is off. Keep it behind a proxy that checks who you are."
else
  if [ "$(id -un)" = "$user" ]; then token=$(HOME=$home "$bin" token); else token=$(runuser -u "$user" -- env HOME="$home" "$bin" token); fi
  echo "Access token: $token"
fi
if command -v tailscale >/dev/null; then
  echo "Open it from your other devices: sudo tailscale serve --bg --https=7373 http://$listen"
fi
