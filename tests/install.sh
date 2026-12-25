#!/bin/bash
# install.sh DISKBROOM: installs, updates, breaks and removes diskbroom on this machine as a person and the timer do.
# Only for a machine that is thrown away: it needs systemd, sudo and an empty place for diskbroom. The releases come from
# a small server on this machine: `curl` is wrapped so that addresses on GitHub lead there. The programs are the given one
# with another version number and the test key written into it. Ends with "all passed".
# Conditions are run by eval.
# shellcheck disable=SC2016,SC2024,SC2034,SC2119,SC2120
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd); given=$(realpath "$1"); arch=$(uname -m)
[ ! -e /usr/local/bin/diskbroom ] || { echo "diskbroom is here already"; exit 1; }
[ ! -e /usr/local/bin/curl ] || { echo "a curl is in the way"; exit 1; }
[ "$(id -u)" != 0 ] || { echo "run this as a user with sudo"; exit 1; }
t=$(mktemp -d); chmod 755 "$t"; bad=0 n=0
ok() { n=$((n + 1)); echo "ok     $1"; }
no() { bad=$((bad + 1)); echo "FAILED $1: ${2:-}"; }
check() { local name=$1; shift; if "$@"; then ok "$name"; else no "$name" "$(tail -5 "$t/out")"; fi; }
has() { grep -q -e "$1" "$t/out"; }
bin=/usr/local/bin/diskbroom
runs() { $bin --version | grep -qx "diskbroom $1"; }
answers() { curl -fsS -m 3 http://127.0.0.1:7373/healthz | grep -q "\"version\":\"$1\""; }
up() { systemctl is-active --quiet diskbroom diskbroom-watch; }
installer() { bash -s -- "$@" < "$t/install.sh" > "$t/out" 2>&1; }
update() { sudo $bin update "$@" > "$t/out" 2>&1; }

real=$(command -v curl)
sudo tee /usr/local/bin/curl > /dev/null <<W
#!/bin/bash
a=()
for x in "\$@"; do
  x=\${x/https:\/\/github.com\/dhruvkej9\/diskbroom\/releases/http://127.0.0.1:7399}
  [ "\$x" = =https ] && x==http,https
  a+=("\$x")
done
exec $real "\${a[@]}"
W
sudo chmod 755 /usr/local/bin/curl
finish() {
  kill "$server" 2>/dev/null
  bash "$here/install.sh" --uninstall > /dev/null 2>&1
  sudo rm -rf /usr/local/bin/curl "$t"
}
trap finish EXIT

# A key of its own, written over the real one in the programs and the installer.
openssl genpkey -algorithm ed25519 -out "$t/key" 2>/dev/null
openssl pkey -in "$t/key" -pubout -out "$t/pub"
own=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/Cargo.toml" | head -1)
python3 - "$t" "$here" "$given" "$own" <<'P'
import subprocess, sys
t, here, given, own = sys.argv[1:]
pub = subprocess.run(["openssl", "pkey", "-in", t + "/key", "-pubout", "-outform", "DER"], capture_output=True, check=True).stdout[-32:]
real = open(here + "/src/release.pub", "rb").read()
raw = open(given, "rb").read()
assert raw.count(real) == 1, "the key is not in the program once"
raw = raw.replace(real, pub)
for v in ["9.0.0", "9.0.1", "9.0.2", "9.0.3"]:
    assert len(v) == len(own)
    b = raw.replace(own.encode(), v.encode())
    if v == "9.0.2":  # says its version, but ends at the first question from a browser, over a header with a line break
        assert b.count(b"default-src 'self'") == 1
        b = b.replace(b"default-src 'self'", b"default-src\n'self'")
    open(f"{t}/{v}", "wb").write(b)
old = open(here + "/install.sh").read()
begin, end = old.index("-----BEGIN PUBLIC KEY-----"), old.index("-----END PUBLIC KEY-----")
new = open(t + "/pub").read()
open(t + "/install.sh", "w").write(old[:begin] + new[: new.index("-----END")] + old[end:])
P
chmod 755 "$t"/9.*
check "the programs for this test have their own versions" [ "$("$t/9.0.0" --version) $("$t/9.0.3" --version)" = "diskbroom 9.0.0 diskbroom 9.0.3" ]
real_key=$(openssl pkey -pubin -in <(sed -n '/BEGIN PUBLIC/,/END PUBLIC/p' "$here/install.sh" | sed "s/^key='//; s/'\$//") -outform DER | tail -c 32 | sha256sum)
check "installer and program hold the same key" [ "$real_key" = "$(sha256sum < "$here/src/release.pub")" ]

# release VERSION: puts it on the server and makes it the latest.
release() {
  local d=$t/www/download/v$1; mkdir -p "$d"
  cp "$t/$1" "$d/diskbroom-linux-$arch"
  { echo "diskbroom v$1"; echo "commit test"; (cd "$d" && sha256sum "diskbroom-linux-$arch"); } > "$d/RELEASE"
  openssl pkeyutl -sign -inkey "$t/key" -rawin -in "$d/RELEASE" -out "$d/RELEASE.sig"
  echo "$1" > "$t/www/latest"
}
mkdir "$t/www"
cat > "$t/server.py" <<'P'
import http.server, os, sys
class H(http.server.SimpleHTTPRequestHandler):
    def send_head(self):
        if self.path == "/latest":
            self.send_response(302); self.send_header("Location", "/tag/v" + open("latest").read().strip()); self.end_headers(); return
        if self.path.startswith("/tag/"):
            self.send_response(200); self.end_headers(); return
        return super().send_head()
    def log_message(self, *a): pass
os.chdir(sys.argv[1]); http.server.ThreadingHTTPServer(("127.0.0.1", 7399), H).serve_forever()
P
serve() { python3 "$t/server.py" "$t/www" & server=$!; for _ in $(seq 50); do curl -fsS -o /dev/null http://127.0.0.1:7399/latest 2>/dev/null && return; sleep 0.1; done; }
serve

# The first installation, with nothing asked and nothing given.
release 9.0.0
installer; code=$?
check "a clean installation works" [ $code = 0 ]
check "the page and the watcher run" up
check "the page answers with its version" answers 9.0.0
check "it listens on this machine only" [ "$(ss -Hltn 'sport = :7373' | awk '{print $4}')" = 127.0.0.1:7373 ]
check "it wants a login" [ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:7373/api/state)" = 401 ]
check "the signature was checked" has "Signature and checksum are checked"
token=$($bin token)
check "no secret is printed" eval '! has "$token" && has "diskbroom token"'
check "nor logged" eval '! sudo journalctl -u "diskbroom*" --no-pager | grep -q "$token"'
check "updates are on" systemctl is-enabled --quiet diskbroom-update.timer
check "the timer is waiting" systemctl is-active --quiet diskbroom-update.timer
check "quick scans use the watcher" sudo test -e /var/cache/diskbroom/incremental
$bin status > "$t/out" 2>&1; code=$?
check "status says that all is well" eval '[ $code = 0 ] && has "web page.*answers.*9.0.0" && has "watcher.*running" && has "updates.*automatic"'
api() { curl -fsS -H "Authorization: Bearer $token" -H "X-Diskbroom: 1" -H "Content-Type: application/json" "http://127.0.0.1:7373/api/$1" "${@:2}"; }
api state > "$t/out"; check "the page knows it too" has '"auto":true'

# Again, over what is there. Settings and choices stay.
api servers -d '{"name":"mine","host":"192.0.2.1","user":"u","port":0,"auth":"agent"}' > /dev/null
before=$(sudo cat ~/.local/share/diskbroom/servers.json ~/.local/share/diskbroom/token ~/.config/diskbroom/key | sha256sum)
kept() { [ "$(sudo cat ~/.local/share/diskbroom/servers.json ~/.local/share/diskbroom/token ~/.config/diskbroom/key | sha256sum)" = "$before" ]; }
sudo sed -i 's/^CPUWeight=20/CPUWeight=33/' /etc/systemd/system/diskbroom.service
sudo $bin update off > "$t/out"; check "updates can be turned off" eval '! systemctl is-enabled --quiet diskbroom-update.timer'
sudo systemctl disable --quiet --now diskbroom-watch
# Older instructions said "sh".
sh < "$t/install.sh" > "$t/out" 2>&1; code=$?
check "a second installation works" [ $code = 0 ]
check "it keeps servers, token and key" kept
check "it keeps a changed service" grep -q CPUWeight=33 /etc/systemd/system/diskbroom.service
check "updates that somebody turned off stay off" eval '! systemctl is-enabled --quiet diskbroom-update.timer'
check "so does a watcher" eval '! systemctl is-active --quiet diskbroom-watch'
sudo $bin update on > "$t/out"; sudo systemctl enable --quiet --now diskbroom-watch
check "and both can come back" eval 'systemctl is-active --quiet diskbroom-update.timer && up'

# What the timer does, through its own service.
timer_run() { sudo systemctl start diskbroom-update > "$t/out" 2>&1; local c=$?; $bin status >> "$t/out" 2>&1; return $c; }
timer_run; check "without a new release nothing happens" eval 'runs 9.0.0 && has "is the newest version"'
release 9.0.1
python3 -c 'import time; time.sleep(6)' agent clean & job=$!
begun=$SECONDS; timer_run; code=$?
check "a new release is installed by itself" eval '[ $code = 0 ] && runs 9.0.1 && answers 9.0.1 && up'
check "after a running cleanup has ended" eval '[ $((SECONDS - begun)) -ge 5 ] && ! kill -0 $job 2>/dev/null'
check "it says so" has "updated from v9.0.0 to v9.0.1"
check "and settings stay" kept
check "nothing is left over" eval '! ls -A /usr/local/bin | grep -q "^\.diskbroom"'

# Nothing that is not right gets in.
release 9.0.3; d=$t/www/download/v9.0.3
echo x >> "$d/diskbroom-linux-$arch"; update; code=$?
check "a changed program is refused" eval '[ $code != 0 ] && has "does not match its checksum" && runs 9.0.1 && up'
installer; code=$?; check "also by the installer" eval '[ $code != 0 ] && has "does not match its checksum" && runs 9.0.1 && up'
release 9.0.3; (cd "$d" && echo x >> "diskbroom-linux-$arch" && { echo "diskbroom v9.0.3"; sha256sum "diskbroom-linux-$arch"; } > RELEASE); update; code=$?
check "so is a list that was changed with it" eval '[ $code != 0 ] && has "not signed" && runs 9.0.1'
installer; code=$?; check "by the installer too" eval '[ $code != 0 ] && has "not signed" && runs 9.0.1 && up'
cp "$t"/www/download/v9.0.1/* "$d/"; update; code=$?
check "an old signed release under a new name is refused" eval '[ $code != 0 ] && has "is not about v9.0.3" && runs 9.0.1'
installer; code=$?; check "by the installer as well" eval '[ $code != 0 ] && has "is not about v9.0.3" && runs 9.0.1'
rm "$d/RELEASE.sig"; update; code=$?
check "so is one without a signature" eval '[ $code != 0 ] && runs 9.0.1 && ! ls -A /usr/local/bin | grep -q "^\.diskbroom"'
echo 9.0.0 > "$t/www/latest"; update
check "an older release is not installed" eval 'has "is the newest version" && runs 9.0.1'

# A release that does not work here.
release 9.0.2; timer_run; code=$?
check "a release that does not work is taken back" eval '[ $code != 0 ] && runs 9.0.1 && answers 9.0.1 && up'
check "and the reason is there" has "v9.0.2 did not work here.*so v9.0.1 is back"
api state > "$t/out"; check "on the page too" has '"ok":false'
timer_run; check "it is not tried again" eval 'runs 9.0.1 && has "waiting for the one after it"'

# The power goes right after the program was replaced.
sudo ln $bin /usr/local/bin/.diskbroom.old; sudo install -m 755 "$t/9.0.2" /usr/local/bin/.diskbroom.new; sudo mv /usr/local/bin/.diskbroom.new $bin
echo '{"pending":{"from":"v9.0.1","to":"v9.0.2","units":["diskbroom-watch","diskbroom"]}}' | sudo tee /var/lib/diskbroom/update.json > /dev/null
sudo systemctl restart diskbroom diskbroom-watch; timer_run
check "the next run notices an update that was cut off" eval 'runs 9.0.1 && answers 9.0.1 && up'

# No network.
kill "$server"; wait "$server" 2>/dev/null
timer_run; code=$?; check "without a network the timer only tries later" eval '[ $code = 0 ] && has "could not ask GitHub" && runs 9.0.1 && up'
installer; code=$?; check "and the installer changes nothing" eval '[ $code != 0 ] && runs 9.0.1 && up'
serve
release 9.0.3; timer_run; check "the release after the bad one is installed" eval 'runs 9.0.3 && answers 9.0.3 && kept'

installer --uninstall; code=$?
check "removing works" eval '[ $code = 0 ] && [ ! -e $bin ] && ! systemctl list-unit-files --no-legend "diskbroom*" | grep -q .'
check "and keeps the settings" kept

# From 1.0.5 as its own installer left it: a page with settings, a login that is off, no watcher and no updates.
if [ -n "${2:-}" ]; then
  sudo install -m 755 "$2" $bin
  sudo tee /etc/systemd/system/diskbroom.service > /dev/null <<U
[Service]
User=$(id -un)
Environment=HOME=$HOME
ExecStart=$bin serve --listen 127.0.0.1:7373 --no-login --public-host disk.example.com
Restart=on-failure
[Install]
WantedBy=multi-user.target
U
  sudo systemctl daemon-reload; sudo systemctl enable --quiet --now diskbroom; sleep 1
  before_unit=$(sha256sum < /etc/systemd/system/diskbroom.service)
  installer; code=$?
  check "1.0.5 is upgraded with one command" eval '[ $code = 0 ] && runs 9.0.3 && answers 9.0.3 && up'
  check "its settings and its service stay" eval 'kept && [ "$before_unit" = "$(sha256sum < /etc/systemd/system/diskbroom.service)" ]'
  check "and it updates by itself from then on" systemctl is-active --quiet diskbroom-update.timer
  installer --uninstall
fi
installer --no-web; code=$?
check "a server without a page gets watcher and updates" eval '[ $code = 0 ] && [ ! -e /etc/systemd/system/diskbroom.service ] && systemctl is-active --quiet diskbroom-watch diskbroom-update.timer && $bin status > /dev/null'

echo "$n passed, $bad failed"
[ "$bad" = 0 ] && echo "all passed"
