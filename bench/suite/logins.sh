#!/bin/bash
# logins.sh DISKBROOM: signs in to a throwaway sshd in Docker with a password and a key, and checks that no secret is saved
# as plain text, also after a restart, a lost key file and an update from files without encryption.
set -u
KNOWN=~/.ssh/known_hosts; B=$1; W=$(mktemp -d /tmp/v7.XXXX); export HOME=$W XDG_CONFIG_HOME=$W/cfg; mkdir -p $W/d $W/.ssh
docker rm -f v7 >/dev/null 2>&1
docker run -d --name v7 -p 127.0.0.9:2299:22 debian:trixie-slim sh -c 'apt-get update -qq && apt-get install -yqq openssh-server sudo >/dev/null && useradd -m -s /bin/bash bob && echo "bob:p ä#1w" | chpasswd && adduser bob sudo && mkdir -p /run/sshd && exec /usr/sbin/sshd -D -e' >/dev/null
PW='p ä#1w'; ssh-keygen -q -t ed25519 -N 'phrase x' -f $W/k
for _ in $(seq 120); do ssh-keyscan -p 2299 127.0.0.9 2>/dev/null | rg -q ed25519 && break; sleep 1; done
docker exec v7 mkdir -p /home/bob/.ssh; docker cp -q $W/k.pub v7:/home/bob/.ssh/authorized_keys; docker exec v7 chown -R bob:bob /home/bob/.ssh; docker exec v7 chmod 700 /home/bob/.ssh
start() { $B serve --no-login --listen 127.0.0.1:7399 --data $W/d >$W/log 2>&1 & P=$!; for _ in $(seq 50); do curl -s -o /dev/null 127.0.0.1:7399/api/state && break; sleep .1; done; }
stop() { kill $P; wait $P 2>/dev/null; }
put() { curl -s -H 'X-Diskbroom: 1' -H 'content-type: application/json' -d "$1" 127.0.0.1:7399/api/servers; }
scan() { local t; t=$(date +%s%N); curl -s -H 'X-Diskbroom: 1' -H 'content-type: application/json' -d '{"full":true}' 127.0.0.1:7399/api/servers/$1/scan >/dev/null
 for _ in $(seq 400); do r=$(curl -s 127.0.0.1:7399/api/state | jq -r --arg i $1 '.servers[]|select(.id==$i)|[.status.phase,.status.error,.summary.root,.summary.host]|@tsv'); [[ $r == idle* ]] && break; sleep .05; done; echo "$2: $r ($(( ($(date +%s%N)-t)/1000000 )) ms)"; }
start
base='{"name":"x","host":"127.0.0.9","user":"bob","port":2299'
A=$(put "$(jq -nc --arg p "$PW" "$base,\"auth\":\"password\",\"secret\":\$p,\"sudo_password\":\$p}")" | jq -r .id); scan $A "password+sudo, first"; scan $A "password+sudo, reused"
K=$(put "$(jq -nc --rawfile k $W/k "$base,\"auth\":\"key\",\"key\":\$k,\"secret\":\"phrase x\"}")" | jq -r .id); scan $K "key+passphrase"; scan $K "key, reused"
X=$(put "$(jq -nc "$base,\"auth\":\"password\",\"secret\":\"wrong\"}")" | jq -r .id); scan $X "wrong password"
echo "key edit without key: $(put "$(jq -nc --arg i $K "$base,\"id\":\$i,\"auth\":\"key\"}")")"; scan $K "after edit"
echo "state leaks: $(curl -s 127.0.0.1:7399/api/state | rg -c 'phrase|PRIVATE|p ä')"
stop
echo "plaintext files: $(rg -l -uu -e 'phrase x' -e 'p ä' -e PRIVATE $W/d $W/cfg)"; jq -c '.[]|[.auth,(.secret|.[:24]),(.key|length)]' $W/d/servers.json; stat -c '%a %n' $W/cfg/diskbroom $W/cfg/diskbroom/key $W/d/servers.json
sleep 1; echo "processes with key open: $(pgrep -af 'ssh.*2299' | wc -l)"
start; scan $K "key, new hub"; scan $A "password, new hub"; stop
cp -r $W/d $W/d2; mv $W/cfg/diskbroom/key $W/key.bak
start; curl -s 127.0.0.1:7399/api/state | jq -c '[.servers[]|[.auth,.has_secret,.status.error]]'; stop; ls $W/d | tr '\n' ' '; echo
cp $W/key.bak $W/cfg/diskbroom/key; mv $W/d/servers.json.locked-* $W/d/servers.json; start; scan $K "key file back"; stop
# Files of an older version
rm -rf $W/d/keys; mkdir $W/d/keys; cp $W/k $W/d/keys/$K; chmod 600 $W/d/keys/$K
jq -n --arg i $K --arg a $A --arg p "$PW" '[{id:$i,name:"o",host:"127.0.0.9",user:"bob",port:2299,auth:"key",secret:"phrase x",key:"",sudo_password:""},{id:$a,name:"p",host:"127.0.0.9",user:"bob",port:2299,auth:"password",secret:$p,key:"",sudo_password:$p}]' > $W/d/servers.json
start; scan $K "old key file"; scan $A "old password"; stop; echo "plaintext after move: $(rg -l -uu -e 'phrase x' -e 'p ä' -e PRIVATE $W/d)"; ls -d $W/d/keys 2>&1
echo junk > $W/cfg/diskbroom/key; $B serve --no-login --listen 127.0.0.1:7399 --data $W/d; echo "damaged key: exit $?"
ssh-keygen -q -f "$KNOWN" -R "[127.0.0.9]:2299"; docker rm -f v7 >/dev/null; pkill -f 'ssh.*2299'; rm -rf $W
