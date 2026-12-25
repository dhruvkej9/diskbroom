#!/bin/bash
# Installs or updates diskbroom on Linux with systemd (made for Ubuntu, x86_64 and arm64). Asks nothing.
#   curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | bash
# Sets up: the web page on 127.0.0.1:7373 with a login, the folder watcher, and automatic updates.
# Options (after `bash -s --`):
#   --listen ADDR       another address for the web page
#   --no-login          no login, only behind a proxy that checks who you are; with --public-host NAME
#   --no-web            only the watcher and updates, for a server that another diskbroom scans
#   --no-watcher        no watcher: quick scans compare dates instead
#   --no-auto-update    no automatic updates
#   --uninstall         removes program and services, keeps settings
# What exists stays: settings, token, servers, and services that somebody changed or turned off.
set -eu
# The closing brace at the end makes sure that nothing runs when only a part of this file arrived.
{

repo=https://github.com/dhruvkej9/diskbroom
bin=/usr/local/bin/diskbroom
units=/etc/systemd/system
unit=$units/diskbroom.service
data=/var/lib/diskbroom
listen=127.0.0.1:7373
extra='' configured='' web=1 watcher=1 auto=1 mark=''
# A version that somebody asks for stays, so it gets no automatic updates.
version=${DISKBROOM_VERSION:-latest}
[ "$version" = latest ] || auto=
# The same key is in src/release.pub.
key='-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAZpXts72YyvfeZvfbgZA/tzKtJtyKEgmY2z9PmkKjupU=
-----END PUBLIC KEY-----'

die() { echo "diskbroom: $*" >&2; exit 1; }
root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }
need() { command -v "$1" >/dev/null || die "$1 is needed, install it first: sudo apt-get install -y $1"; }
# The curl of Ubuntu 20.04 has no --retry-all-errors.
get() { for n in 1 2 3; do curl -fsSL --proto '=https' --connect-timeout 15 "$@" && return; sleep "$n"; done; return 1; }
safe() { case $1 in '' | *[!A-Za-z0-9.:_-]*) die "bad value: $1" ;; esac; }
loaded() { [ -f "$units/$1" ]; }

while [ $# -gt 0 ]; do
  case $1 in
    --listen) safe "${2:-}"; listen=$2; configured=1; shift ;;
    --no-login) extra="$extra --no-login"; configured=1 ;;
    --public-host) safe "${2:-}"; extra="$extra --public-host $2"; configured=1; shift ;;
    --no-web) web= ;;
    --no-watcher) watcher= ;;
    --no-auto-update) auto= ;;
    --uninstall)
      command -v systemctl >/dev/null || die "there is no systemd, remove $bin by hand"
      root systemctl disable --now diskbroom-update.timer diskbroom-update diskbroom-watch diskbroom 2>/dev/null || true
      root rm -f "$unit" "$units/diskbroom-watch.service" "$units/diskbroom-update.service" "$units/diskbroom-update.timer" \
        "$bin" /usr/local/bin/.diskbroom.new /usr/local/bin/.diskbroom.old "$data/update.json" "$data/lock"
      root systemctl daemon-reload
      echo "Removed. Settings stay in ~/.local/share/diskbroom and ~/.config/diskbroom, scan data in /var/cache/diskbroom. Delete these to forget them."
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
if [ "$(id -u)" != 0 ]; then
  need sudo
  # Without a terminal sudo cannot ask, so this says it before anything is done.
  sudo -n true 2>/dev/null || { [ -r /dev/tty ] && sudo -v; } || die "root is needed: run this as root, or as a user with passwordless sudo"
fi
need curl

# Pin the version first: a release published between two downloads would not match.
if [ "$version" = latest ]; then version=$(get -I -o /dev/null -w '%{url_effective}' "$repo/releases/latest" | sed 's|.*/||') || true; fi
case $version in v[0-9]*) safe "$version" ;; *) die "could not find the latest release, is github.com reachable?" ;; esac
url=$repo/releases/download/$version
file=diskbroom-linux-$arch
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "Downloading diskbroom ($version, $arch)"
fetch() { get "$url/$1" -o "$tmp/$1" || die "could not download $url/$1. Nothing was changed."; }
fetch "$file"
case $version in
  v0.* | v1.0.*)
    # Releases from before signatures. Only somebody who asks for one gets here.
    fetch SHA256SUMS
    sums=SHA256SUMS
    ;;
  *)
    fetch RELEASE
    fetch RELEASE.sig
    sums=RELEASE
    [ "$(head -1 "$tmp/RELEASE")" = "diskbroom $version" ] || die "the signed list is not about $version. Nothing was changed."
    # Older ones cannot check this kind of signature.
    if [ "$(openssl version 2>/dev/null | sed -n 's/^OpenSSL \([0-9]*\).*/\1/p')" -ge 3 ] 2>/dev/null; then
      printf '%s\n' "$key" > "$tmp/key"
      openssl pkeyutl -verify -pubin -inkey "$tmp/key" -rawin -in "$tmp/RELEASE" -sigfile "$tmp/RELEASE.sig" >/dev/null 2>&1 || die "the release is not signed by diskbroom. Nothing was changed."
      echo "Signature and checksum are checked"
    else
      echo "Only the checksum is checked: the signature needs OpenSSL 3. Automatic updates check it by themselves."
    fi
    ;;
esac
want=$(sed -n "s/^\([0-9a-f]\{64\}\)  $file\$/\1/p" "$tmp/$sums")
[ "$(sha256sum < "$tmp/$file")" = "${want:-none}  -" ] || die "the download does not match its checksum. Nothing was changed."

# The automatic update holds this lock while it works. A cleanup must not be cut off in the middle.
root mkdir -p "$data"
root flock -w 60 "$data/lock" true || die "an update is running, try again in a minute. Nothing was changed."
if pgrep -f 'agent clean' >/dev/null; then die "a cleanup is running. Try again when it is done. Nothing was changed."; fi
root install -m 755 "$tmp/$file" /usr/local/bin/.diskbroom.new
root mv /usr/local/bin/.diskbroom.new "$bin"

# The service runs as the person who installs it, so it can use their SSH keys and config.
# An update keeps that person, whoever runs it, because the servers and the token are theirs.
user=$(sed -n 's/^User=//p' "$unit" 2>/dev/null || true)
user=${user:-${SUDO_USER:-$(id -un)}}
home=$(getent passwd "$user" | cut -d: -f6)
if [ -n "$web" ] && { ! loaded diskbroom.service || [ -n "$configured" ]; }; then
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
  root systemctl daemon-reload
  root systemctl enable --quiet diskbroom
fi

# The kernel tells the watcher which folders change, so quick scans read only those.
if [ -n "$watcher" ] && ! loaded diskbroom-watch.service; then
  root tee "$units/diskbroom-watch.service" >/dev/null <<UNIT
[Unit]
Description=diskbroom folder watcher, makes quick scans faster
After=local-fs.target

[Service]
ExecStart=$bin agent watch
Restart=on-failure
RestartSec=10
CPUWeight=20
IOWeight=20

[Install]
WantedBy=multi-user.target
UNIT
  root install -d -m 700 /var/cache/diskbroom
  mark=/var/cache/diskbroom/incremental
  if root test -e "$mark"; then mark=; else root touch "$mark"; fi
  root systemctl daemon-reload
  root systemctl enable --quiet diskbroom-watch
  new_watcher=1
fi

if [ -n "$auto" ]; then
  root tee "$units/diskbroom-update.service" >/dev/null <<UNIT
[Unit]
Description=diskbroom update, signed releases only
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=$bin update --auto
Nice=10
ProtectSystem=strict
ReadWritePaths=/usr/local/bin $data
ProtectHome=yes
PrivateTmp=yes
UNIT
  fresh=1
  if loaded diskbroom-update.timer; then fresh=; fi
  root tee "$units/diskbroom-update.timer" >/dev/null <<UNIT
[Unit]
Description=Looks for a new diskbroom release every 6 hours

[Timer]
OnCalendar=*-*-* 00/6:00:00
RandomizedDelaySec=2h
Persistent=true

[Install]
WantedBy=timers.target
UNIT
  root systemctl daemon-reload
  # Somebody who turned updates off keeps them off.
  if [ -n "$fresh" ]; then root systemctl enable --quiet --now diskbroom-update.timer; fi
elif loaded diskbroom-update.timer; then
  root systemctl disable --quiet --now diskbroom-update.timer
fi

root systemctl daemon-reload
for u in diskbroom-watch diskbroom; do
  loaded "$u.service" || continue
  [ "$(systemctl is-enabled "$u" 2>/dev/null)" = enabled ] || continue
  # A service that failed often is not started again without this.
  root systemctl reset-failed "$u" 2>/dev/null || true
  root systemctl restart "$u" || true
done

if [ -n "${new_watcher:-}" ]; then
  sleep 2
  if ! root systemctl is-active --quiet diskbroom-watch; then
    root systemctl disable --quiet --now diskbroom-watch 2>/dev/null || true
    root rm -f "$units/diskbroom-watch.service" ${mark:+"$mark"}
    root systemctl daemon-reload
    echo "The watcher does not run on this system, see: journalctl -u diskbroom-watch. Scans work without it."
  fi
fi

echo
if loaded diskbroom.service && [ "$(systemctl is-enabled diskbroom 2>/dev/null)" = enabled ]; then
  listen=$(sed -n 's/^ExecStart=.*--listen \([^ ]*\).*/\1/p' "$unit")
  listen=${listen:-127.0.0.1:7373}
  at=$(printf '%s' "$listen" | sed 's/^0\.0\.0\.0:/127.0.0.1:/; s/^\[::\]:/[::1]:/')
  for n in 1 2 3 4 5 6 7 8 9 10 end; do
    if curl -fsS -m 3 -o /dev/null "http://$at/" 2>/dev/null; then break; fi
    [ "$n" != end ] || die "the web page does not answer, see: journalctl -u diskbroom"
    sleep 1
  done
  echo "diskbroom $version runs at http://$listen"
  if grep -q -e --no-login "$unit"; then
    echo "Login is off. Keep it behind a proxy that checks who you are."
  elif [ "$(id -un)" = "$user" ]; then
    echo "To log in, show your access token with: diskbroom token"
  else
    echo "To log in, show the access token with: sudo -iu $user diskbroom token"
  fi
  if command -v tailscale >/dev/null; then echo "To open it on your other devices: sudo tailscale serve --bg --https=7373 http://$listen"; fi
else
  echo "diskbroom $version is installed"
fi
case $version in v0.* | v1.0.*) ;; *) echo "Health and updates: diskbroom status" ;; esac
}
