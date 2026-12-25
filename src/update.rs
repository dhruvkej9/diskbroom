//! Updates the copy that install.sh put in place, checked by a signature and taken back when it does not start.
//! Everything runs from the installed program. No script is downloaded.

use crate::vault::hex;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RELEASES: &str = "https://github.com/dhruvkej9/diskbroom/releases";
/// The other half is a secret of the release job. install.sh holds the same key.
static KEY: [u8; 32] = *include_bytes!("release.pub");
/// The version of this program. It is read from memory, not built into the code, so that tests/install.sh can give a
/// finished program another one. The key is read the same way.
pub fn version() -> &'static str {
    std::hint::black_box(env!("CARGO_PKG_VERSION"))
}
fn own() -> String {
    format!("v{}", version())
}

const BIN: &str = "/usr/local/bin/diskbroom";
/// On the same disk as the program, so that one rename puts it in place.
const NEW: &str = "/usr/local/bin/.diskbroom.new";
const OLD: &str = "/usr/local/bin/.diskbroom.old";
const DIR: &str = "/var/lib/diskbroom";
const TIMER: &str = "diskbroom-update.timer";
const UNITS: [&str; 2] = ["diskbroom-watch", "diskbroom"];
/// How long an update waits for a running scan or cleanup before it leaves it to the next try.
const PATIENCE: Duration = Duration::from_secs(1800);
const START: Duration = Duration::from_secs(40);

/// What the last run left behind, readable by everybody.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Note {
    time: u64,
    ok: bool,
    text: String,
    /// A version that did not start here. It is not tried again by itself.
    skip: String,
    pending: Option<Pending>,
}
/// Written before the program is replaced, so that a power cut in between is noticed by the next run.
#[derive(Serialize, Deserialize, Clone)]
struct Pending {
    from: String,
    to: String,
    units: Vec<String>,
}

fn note() -> Note {
    fs::read(note_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn note_path() -> PathBuf {
    Path::new(DIR).join("update.json")
}
fn save(n: &Note) -> Result<(), String> {
    let tmp = Path::new(DIR).join("update.tmp");
    let write = || {
        let _ = fs::remove_file(&tmp);
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&tmp)?;
        f.write_all(&serde_json::to_vec(n)?)?;
        f.sync_all()?;
        fs::rename(&tmp, note_path())?;
        fs::File::open(DIR)?.sync_all()
    };
    write().map_err(|e: std::io::Error| format!("could not write to {DIR}: {e}"))
}

/// Only finished releases such as v1.2.3 have a number here.
fn number(v: &str) -> Option<(u64, u64, u64)> {
    let mut n = v.strip_prefix('v')?.split('.').map(|p| if p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None });
    match (n.next()??, n.next()??, n.next()??, n.next()) {
        (a, b, c, None) => Some((a, b, c)),
        _ => None,
    }
}

/// The checksum of one file of a release, if the list was signed by the release job and is about this version.
fn signed_sum(key: &[u8; 32], list: &[u8], sig: &[u8], version: &str, file: &str) -> Result<String, String> {
    let sig = Signature::from_slice(sig).map_err(|_| "the signature of the release is damaged")?;
    let key = VerifyingKey::from_bytes(key).map_err(|_| "the built-in key is damaged")?;
    key.verify_strict(list, &sig).map_err(|_| "the release is not signed by diskbroom")?;
    let text = std::str::from_utf8(list).map_err(|_| "the list of the release cannot be read")?;
    // An old signed list must not pass as a new release.
    if text.lines().next() != Some(&format!("diskbroom {version}")) {
        return Err(format!("the signed list is not about {version}"));
    }
    let sum = text.lines().find_map(|l| l.split_once("  ").filter(|(_, n)| *n == file)).map(|(s, _)| s.to_string());
    sum.ok_or_else(|| format!("{version} has no {file}"))
}

fn curl(more: &[&str]) -> Result<Vec<u8>, String> {
    let fixed = ["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "15", "--max-time", "300", "--max-filesize", "100000000", "--retry", "2"];
    let out = Command::new("curl").args(fixed).args(more).output().map_err(|e| format!("curl: {e}"))?;
    if out.status.success() { Ok(out.stdout) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Fetches the program of a release to `to`. It is there only if signature and checksum are right.
pub fn download(version: &str, arch: &str, to: &Path) -> Result<(), String> {
    let (base, file) = (format!("{RELEASES}/download/{version}"), format!("diskbroom-linux-{arch}"));
    let get = |name: &str| curl(&[&format!("{base}/{name}")]).map_err(|e| format!("could not download {name} of {version}: {e}"));
    let want = signed_sum(std::hint::black_box(&KEY), &get("RELEASE")?, &get("RELEASE.sig")?, version, &file)?;
    let _ = fs::remove_file(to);
    let path = to.to_str().ok_or("bad path")?;
    let r = curl(&["-o", path, &format!("{base}/{file}")]).map_err(|e| format!("could not download {file} of {version}: {e}")).and_then(|_| {
        let got = fs::read(to).map_err(|e| e.to_string())?;
        if hex(&Sha256::digest(got)) == want { Ok(()) } else { Err(format!("{file} of {version} does not match its checksum")) }
    });
    r.inspect_err(|_| drop(fs::remove_file(to)))
}

fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new("systemctl").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}
/// The process of a running service.
fn main_pid(unit: &str) -> Option<String> {
    let v = systemctl(&["show", unit, "--property=ActiveState,MainPID"])?;
    let pid = v.lines().find_map(|l| l.strip_prefix("MainPID="))?.to_string();
    (v.lines().any(|l| l == "ActiveState=active") && pid != "0").then_some(pid)
}

/// Where the service listens, as its unit says.
fn address() -> SocketAddr {
    let line = systemctl(&["show", "diskbroom", "--property=ExecStart", "--value"]).unwrap_or_default();
    listen(&line)
}
fn listen(line: &str) -> SocketAddr {
    let mut words = line.split_whitespace().skip_while(|w| *w != "--listen");
    let named = words.nth(1).and_then(|a| a.to_socket_addrs().ok()?.next());
    let mut a = named.unwrap_or((Ipv4Addr::LOCALHOST, 7373).into());
    if a.ip().is_unspecified() {
        a.set_ip(if a.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() });
    }
    a
}
/// The answer of `/healthz`: version, and whether a scan or cleanup runs.
fn hub() -> Option<Value> {
    let mut c = TcpStream::connect_timeout(&address(), Duration::from_secs(3)).ok()?;
    c.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(c, "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").ok()?;
    let mut out = String::new();
    c.take(64 << 10).read_to_string(&mut out).ok()?;
    serde_json::from_str(out.split_once("\r\n\r\n")?.1).ok()
}

/// A scan or cleanup of this machine, also one that another machine started here, or any job of the web page.
fn busy() -> bool {
    let agent = |p: &Path| {
        let line = fs::read(p.join("cmdline")).unwrap_or_default();
        let words: Vec<&[u8]> = line.split(|b| *b == 0).collect();
        words.windows(2).any(|w| w[0] == b"agent" && (w[1] == b"scan" || w[1] == b"clean"))
    };
    fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| e.file_name().as_encoded_bytes()[0].is_ascii_digit() && agent(&e.path()))
        || hub().is_some_and(|v| v["busy"] == true)
}

/// Waits until the services run steadily and the web page answers with this version.
fn healthy(version: &str, units: &[String]) -> Result<(), String> {
    let (end, mut before, mut steady) = (Instant::now() + START, vec![], 0);
    loop {
        let pids: Vec<Option<String>> = units.iter().map(|u| main_pid(u)).collect();
        let problem = if let Some(i) = pids.iter().position(Option::is_none) {
            Some(format!("{} does not run", units[i]))
        } else if units.iter().any(|u| u == "diskbroom") && hub().is_none_or(|v| v["version"] != version[1..]) {
            Some("the web page does not answer".into())
        } else {
            None
        };
        steady = if problem.is_none() && pids == before { steady + 1 } else { 0 };
        before = pids;
        if steady >= 3 {
            return Ok(());
        }
        if Instant::now() > end {
            return Err(problem.unwrap_or("a service keeps restarting".into()));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn restart(units: &[String]) {
    for u in units {
        systemctl(&["reset-failed", u]);
        systemctl(&["restart", u]);
    }
}

/// Checks a version that was just put in place, and brings the old one back if it does not work.
fn settle(n: &mut Note, p: Pending) -> Result<String, String> {
    let done = |n: &mut Note| {
        n.pending = None;
        save(n)
    };
    match healthy(&p.to, &p.units) {
        Ok(()) => {
            done(n)?;
            let _ = fs::remove_file(OLD);
            Ok(format!("updated from {} to {}", p.from, p.to))
        }
        Err(why) => {
            fs::rename(OLD, BIN).map_err(|e| format!("{} does not work ({why}) and {} could not be brought back: {e}", p.to, p.from))?;
            restart(&p.units);
            n.skip = p.to.clone();
            done(n)?;
            let back = healthy(&p.from, &p.units).map_or_else(|e| format!(", but {e}"), |()| String::new());
            Err(format!("{} did not work here ({why}), so {} is back{back}", p.to, p.from))
        }
    }
}

fn newest() -> Result<String, String> {
    let url = curl(&["-I", "-o", "/dev/null", "-w", "%{url_effective}", &format!("{RELEASES}/latest")])?;
    let url = String::from_utf8_lossy(&url);
    let v = url.rsplit('/').next().unwrap_or("");
    number(v).map(|_| v.to_string()).ok_or_else(|| "GitHub named no release".into())
}

fn update(n: &mut Note, auto: bool) -> Result<String, String> {
    if let Some(p) = n.pending.clone() {
        // The power went before the new program was in place.
        if p.from == own() {
            n.pending = None;
            save(n)?;
        } else {
            return settle(n, p);
        }
    }
    let to = match newest() {
        Ok(v) => v,
        Err(e) if auto => return Ok(format!("could not ask GitHub, the next try follows ({e})")),
        Err(e) => return Err(format!("could not ask GitHub: {e}")),
    };
    if number(&to) <= number(&own()) {
        return Ok(format!("{} is the newest version", own()));
    }
    if auto && n.skip == to {
        return Ok(format!("{to} did not work here before, waiting for the one after it"));
    }
    println!("Downloading {to}");
    download(&to, std::env::consts::ARCH, Path::new(NEW))?;
    let ready = fs::set_permissions(NEW, fs::Permissions::from_mode(0o755)).and_then(|()| fs::File::open(NEW)?.sync_all());
    ready.map_err(|e| format!("could not store {to}: {e}"))?;
    let said = Command::new(NEW).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if said.as_deref().ok() != Some(&format!("diskbroom {}", &to[1..])) {
        return Err(format!("{to} does not run on this machine"));
    }
    let begun = Instant::now();
    while busy() {
        if begun.elapsed() > PATIENCE {
            return Ok(format!("{to} is ready, but a scan or cleanup still runs, so the next try installs it"));
        }
        if begun.elapsed() < Duration::from_secs(1) {
            println!("Waiting for a running scan or cleanup");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    // A service that somebody stopped stays stopped.
    let units: Vec<String> = UNITS.iter().filter(|u| main_pid(u).is_some()).map(|u| u.to_string()).collect();
    let p = Pending { from: own(), to: to.clone(), units };
    let _ = fs::remove_file(OLD);
    fs::hard_link(BIN, OLD).map_err(|e| format!("could not keep a copy of {}: {e}", own()))?;
    n.pending = Some(p.clone());
    save(n)?;
    fs::rename(NEW, BIN).map_err(|e| format!("could not put {to} in place: {e}"))?;
    restart(&p.units);
    settle(n, p)
}

/// `diskbroom update`, what the timer runs with `--auto`, and the switch for it.
pub fn run(args: &[String]) -> Result<(), String> {
    let how = args.first().map_or("", String::as_str);
    if !["", "--auto", "on", "off"].contains(&how) || args.len() > 1 {
        return Err("use: diskbroom update [on|off]".into());
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err(format!("this needs root: sudo diskbroom {}", ["update", how].join(" ").trim_end()));
    }
    if let "on" | "off" = how {
        let verb = if how == "on" { "enable" } else { "disable" };
        systemctl(&[verb, "--now", TIMER]).ok_or("the timer is not installed. Run the install command from the README once")?;
        println!("Automatic updates are {how}.");
        return Ok(());
    }
    if std::env::current_exe().ok().as_deref() != Some(Path::new(BIN)) {
        return Err(format!("only {BIN}, as the installer puts it there, updates itself"));
    }
    let make = || {
        fs::DirBuilder::new().recursive(true).mode(0o755).create(DIR)?;
        fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(Path::new(DIR).join("lock"))
    };
    let lock = make().map_err(|e| format!("could not write to {DIR}: {e}"))?;
    lock.try_lock().map_err(|_| "another update or installation is running")?;
    let mut n = note();
    let r = update(&mut n, how == "--auto");
    let _ = fs::remove_file(NEW);
    n.time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (n.ok, n.text) = (r.is_ok(), r.as_ref().map_or_else(Clone::clone, Clone::clone));
    save(&n)?;
    println!("{}", r?);
    Ok(())
}

/// For the page: `auto` is null where the installer set up no timer.
pub fn state() -> Value {
    let unit = |p: &str| Path::new("/etc/systemd/system").join(p).exists();
    let auto = unit(TIMER).then(|| unit(&format!("timers.target.wants/{TIMER}")));
    let n = note();
    serde_json::json!({"auto": auto, "time": n.time, "ok": n.ok, "text": n.text})
}

/// `diskbroom status`: false when something that is installed does not work.
pub fn status() -> bool {
    println!("diskbroom    {}", version());
    let mut good = true;
    let mut line = |unit: &str, name: &str, answer: &dyn Fn() -> Option<String>| {
        let there = systemctl(&["show", unit, "--property=LoadState", "--value"]).is_some_and(|s| s == "loaded");
        let off = !there || main_pid(unit).is_none() && systemctl(&["is-enabled", unit]).is_none();
        let text = if off { Some(if there { "turned off" } else { "not installed" }.to_string()) } else { main_pid(unit).and_then(|_| answer()) };
        good &= text.is_some();
        println!("{name:<12} {}", text.unwrap_or(format!("NOT WORKING, see: journalctl -u {unit}")));
    };
    line("diskbroom", "web page", &|| hub().map(|v| format!("answers at http://{}, version {}", address(), v["version"].as_str().unwrap_or("?"))));
    line("diskbroom-watch", "watcher", &|| Some("running".into()));
    let (s, n) = (state(), note());
    let auto = match s["auto"].as_bool() {
        Some(true) => "automatic (sudo diskbroom update off stops them)",
        Some(false) => "off (sudo diskbroom update on starts them)",
        None => "not set up",
    };
    println!("{:<12} {auto}", "updates");
    if n.time > 0 {
        let ago = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()).saturating_sub(n.time) / 60;
        println!("{:<12} {}, {ago} min ago", "last check", n.text);
    }
    good
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn only_a_signed_list_of_the_asked_version_counts() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let list = b"diskbroom v1.2.3\ncommit abc\naa11  diskbroom-linux-x86_64\nbb22  diskbroom-linux-aarch64\n";
        let (sig, open) = (key.sign(list).to_bytes(), key.verifying_key().to_bytes());
        let ask = |list: &[u8], sig: &[u8], v: &str, f: &str| signed_sum(&open, list, sig, v, f);
        assert_eq!(ask(list, &sig, "v1.2.3", "diskbroom-linux-x86_64").as_deref(), Ok("aa11"));
        assert!(ask(list, &sig, "v1.2.4", "diskbroom-linux-x86_64").unwrap_err().contains("not about"));
        assert!(ask(list, &sig, "v1.2.3", "diskbroom-linux-riscv64").is_err());
        assert!(ask(&list.to_ascii_uppercase(), &sig, "v1.2.3", "diskbroom-linux-x86_64").unwrap_err().contains("not signed"));
        assert!(ask(list, &sig[..63], "v1.2.3", "diskbroom-linux-x86_64").is_err());
        assert!(signed_sum(&KEY, list, &sig, "v1.2.3", "diskbroom-linux-x86_64").unwrap_err().contains("not signed"));
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(number("v1.10.0") > number("v1.9.9") && number(&own()).is_some());
        for v in ["1.2.3", "v1.2", "v1.2.3.4", "v1.2.3-rc1", "v1.2.+3", "v1..3", "latest"] {
            assert_eq!(number(v), None, "{v}");
        }
    }

    #[test]
    fn finds_the_address_in_the_unit() {
        let at = |s: &str| listen(&format!("{{ path=/x ; argv[]=/x serve {s} --no-login ; ignore_errors=no }}")).to_string();
        assert_eq!(at("--listen 127.0.0.1:99"), "127.0.0.1:99");
        assert_eq!(at("--listen 0.0.0.0:80"), "127.0.0.1:80");
        assert_eq!(at("--listen [::]:80"), "[::1]:80");
        assert_eq!(at(""), "127.0.0.1:7373");
    }
}
