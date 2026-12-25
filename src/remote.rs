//! Runs the agent on a server over the system's own `ssh`, so every key, alias, jump host and Tailscale login works.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Error, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub const ASKPASS_ENV: &str = "DISKBROOM_ASKPASS";
const RELEASES: &str = "https://github.com/dhruvkej9/diskbroom/releases/download";
const CANNOT_RUN: &str = "The agent was copied but cannot run there. Is the home folder mounted noexec?";
const NEED_AGENT: i32 = 97;

#[derive(Clone, Serialize, Deserialize, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// This machine, no ssh.
    Local,
    /// Whatever plain `ssh host` would do: config, agent, default keys, Tailscale SSH.
    #[default]
    Auto,
    Key,
    Password,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Server {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub auth: Auth,
    /// SSH password, or the passphrase of the key.
    #[serde(default)]
    pub secret: String,
    /// Private key text.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub sudo_password: String,
}

impl Server {
    pub fn validate(&self) -> Result<(), &'static str> {
        let plain = |s: &str| !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-:@%\\".contains(c));
        if self.name.trim().is_empty() || self.name.len() > 60 {
            return Err("Give the server a name of up to 60 characters.");
        }
        if self.auth != Auth::Local && (self.host.is_empty() || !plain(&self.host)) {
            return Err("The host may contain letters, digits, dots, dashes and colons.");
        }
        if !plain(&self.user) {
            return Err("The user name has characters that ssh does not accept.");
        }
        if [&self.secret, &self.sudo_password].iter().any(|s| s.contains(['\n', '\r', '\0'])) {
            return Err("Passwords cannot contain line breaks.");
        }
        Ok(())
    }
}

fn hash_file(p: &Path) -> Option<String> {
    let digest = Sha256::digest(std::fs::read(p).ok()?);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// The agent is this same program. The other CPU type comes from the matching GitHub release.
pub struct Agents {
    dir: PathBuf,
}

const ARCHES: [&str; 2] = ["x86_64", "aarch64"];

impl Agents {
    pub fn new(data: &Path) -> Self {
        Agents { dir: data.join("agents") }
    }

    fn path(&self, arch: &str) -> PathBuf {
        if arch == std::env::consts::ARCH {
            return "/proc/self/exe".into();
        }
        self.dir.join(format!("diskbroom-{}-{arch}", env!("CARGO_PKG_VERSION")))
    }

    async fn fetch(&self, arch: &str) -> Result<PathBuf, String> {
        let path = self.path(arch);
        if path.exists() {
            return Ok(path);
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let base = format!("{RELEASES}/v{}", env!("CARGO_PKG_VERSION"));
        let name = format!("diskbroom-linux-{arch}");
        let tmp = self.dir.join(format!(".{arch}.part"));
        let sums = Command::new("curl").args(["-fsSL", "--max-time", "60", &format!("{base}/SHA256SUMS")]).output().await;
        let sums = sums.map_err(|e| format!("curl: {e}"))?;
        let ok = Command::new("curl").args(["-fsSL", "--max-time", "300", "-o"]).arg(&tmp).arg(format!("{base}/{name}")).status().await;
        if !sums.status.success() || !ok.is_ok_and(|s| s.success()) {
            return Err(format!("Could not download the {arch} agent from {base}"));
        }
        let sums = String::from_utf8_lossy(&sums.stdout);
        let want = sums.lines().find_map(|l| l.strip_suffix(name.as_str()).map(|h| h.trim().to_string()));
        if want.is_none() || want != hash_file(&tmp) {
            return Err(format!("The downloaded {arch} agent does not match its checksum"));
        }
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(path)
    }
}

/// Where the open connection to a server waits. The name changes with the login, so a changed login is really tried.
/// Other users can see it in the process list. The random part keeps them from testing passwords against it.
fn shared(s: &Server, data: &Path) -> Option<String> {
    static SALT: OnceLock<Option<[u8; 16]>> = OnceLock::new();
    let salt = SALT.get_or_init(|| crate::vault::random().ok()).as_ref()?;
    let login = serde_json::to_vec(&(salt, &s.id, &s.host, &s.user, s.port, &s.auth, &s.secret, &s.key)).ok()?;
    let name: String = Sha256::digest(login)[..8].iter().map(|b| format!("{b:02x}")).collect();
    let path = format!("{}/{name}", data.join("ssh").to_str()?);
    // ssh gives up when the name of a socket is too long, and adds 17 characters of its own while it connects.
    // Spaces, quotes, % and $ mean something in this option.
    let plain = path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b));
    (path.len() < 90 && plain).then_some(path)
}

/// A file that exists only in memory and only while it is open, so no crash can leave a private key behind.
fn in_memory(text: &str) -> Result<std::fs::File, Error> {
    let fd = unsafe { libc::memfd_create(c"key".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    // ssh refuses a key that others may read.
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    f.write_all(text.as_bytes())?;
    Ok(f)
}

/// `ssh` ready to run `script` through sh on the server, whatever its login shell is. The file must stay open until
/// ssh has ended.
fn ssh(s: &Server, data: &Path, script: &str) -> Result<(Command, Option<std::fs::File>), String> {
    debug_assert!(!script.contains('\''));
    let mut key = None;
    let mut c = Command::new("ssh");
    c.args(["-T", "-o", "StrictHostKeyChecking=accept-new", "-o", "ConnectTimeout=12"]);
    c.args(["-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4"]);
    c.args(["-o", "Compression=yes"]);
    // Signing in takes most of a short request, so a connection stays open for ten minutes.
    if let Some(p) = shared(s, data) {
        c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=600"]).arg("-o").arg(format!("ControlPath={p}"));
    }
    if let Some(p) = s.port {
        c.args(["-p", &p.to_string()]);
    }
    if !s.user.is_empty() {
        c.args(["-l", &s.user]);
    }
    if s.auth == Auth::Key {
        let f = in_memory(&s.key).map_err(|e| format!("could not hand the key to ssh: {e}"))?;
        c.arg("-i").arg(format!("/proc/{}/fd/{}", std::process::id(), f.as_raw_fd())).args(["-o", "IdentitiesOnly=yes"]);
        key = Some(f);
    }
    if s.auth == Auth::Password {
        c.args(["-o", "PubkeyAuthentication=no", "-o", "PreferredAuthentications=password,keyboard-interactive"]);
    }
    if s.secret.is_empty() || matches!(s.auth, Auth::Auto | Auth::Local) {
        c.args(["-o", "BatchMode=yes"]);
    } else {
        c.args(["-o", "NumberOfPasswordPrompts=1"]);
        c.env("SSH_ASKPASS", std::env::current_exe().unwrap_or_default());
        c.env("SSH_ASKPASS_REQUIRE", "force").env("DISPLAY", ":0").env(ASKPASS_ENV, &s.secret);
    }
    c.arg("--").arg(&s.host).arg(format!("exec sh -c '{script}'"));
    Ok((c, key))
}

/// Uses sudo when it is there, because a normal user can neither see nor clean most of a disk.
fn launch(s: &Server, action: &str) -> String {
    let sudo = if s.sudo_password.is_empty() {
        "if [ \"$(id -u)\" != 0 ] && sudo -n true 2>/dev/null; then exec sudo -n \"$a\" agent ACTION; fi; exec \"$a\" agent ACTION"
    } else {
        "exec sudo -S -k -p \"\" \"$a\" agent ACTION"
    };
    sudo.replace("ACTION", action)
}

fn script(s: &Server, agents: &Agents, action: &str) -> String {
    // This program cannot change while it runs.
    static OWN: OnceLock<Option<String>> = OnceLock::new();
    let hash = |arch| {
        let own = arch == std::env::consts::ARCH;
        let h = if own { OWN.get_or_init(|| hash_file(&agents.path(arch))).clone() } else { hash_file(&agents.path(arch)) };
        h.unwrap_or_else(|| "missing".into())
    };
    format!(
        "case $(uname -m) in {} ) h={};; {} ) h={};; *) echo unsupported CPU: $(uname -m) >&2; exit 96;; esac; \
         a=\"${{XDG_CACHE_HOME:-$HOME/.cache}}/diskbroom/$h\"; [ -x \"$a\" ] || {{ uname -m; exit {NEED_AGENT}; }}; {}",
        ARCHES[0],
        hash(ARCHES[0]),
        ARCHES[1],
        hash(ARCHES[1]),
        launch(s, action)
    )
}

/// Starts the agent, sends it `input` and hands every line it prints to `on_line`.
pub async fn run(
    s: &Server,
    data: &Path,
    agents: &Agents,
    action: &str,
    input: &str,
    mut on_line: impl FnMut(String),
) -> Result<(), String> {
    for attempt in 0..2 {
        let (mut c, _key) = if s.auth == Auth::Local {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut c = Command::new("sh");
            c.arg("-c").arg(launch(s, action)).env("a", exe);
            (c, None)
        } else {
            ssh(s, data, &script(s, agents, action))?
        };
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start ssh: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let head = if s.sudo_password.is_empty() { String::new() } else { format!("{}\n", s.sudo_password) };
        let text = format!("{head}{input}\n");
        let mut first = String::new();
        let mut err = String::new();
        let (_, _, read) = tokio::join!(
            async move {
                let _ = stdin.write_all(text.as_bytes()).await;
                // Dropping stdin here tells the agent that the request is complete.
            },
            async {
                let mut buf = Vec::new();
                let _ = (&mut stderr).take(64 << 10).read_to_end(&mut buf).await;
                let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
                err = String::from_utf8_lossy(&buf).into_owned();
            },
            async {
                while let Some(l) = lines.next_line().await? {
                    if l.starts_with('{') { on_line(l) } else { first = l }
                }
                Ok::<_, std::io::Error>(())
            }
        );
        read.map_err(|e| e.to_string())?;
        let code = child.wait().await.map_err(|e| e.to_string())?.code();
        match code {
            Some(0) => return Ok(()),
            Some(NEED_AGENT) if attempt == 0 => upload(s, data, &agents.fetch(first.trim()).await?).await?,
            // Still not there after the copy.
            Some(NEED_AGENT) => break,
            _ => return Err(explain(&err, code)),
        }
    }
    Err(CANNOT_RUN.into())
}

async fn upload(s: &Server, data: &Path, bin: &Path) -> Result<(), String> {
    let hash = hash_file(bin).ok_or("agent file is missing")?;
    let script = format!(
        "umask 077; d=\"${{XDG_CACHE_HOME:-$HOME/.cache}}/diskbroom\"; mkdir -p \"$d\"; n=\"$d/.new.$$\"; \
         cat > \"$n\" && chmod 700 \"$n\" && mv \"$n\" \"$d/{hash}\" || {{ rm -f \"$n\"; exit 1; }}; \
         for f in \"$d\"/*; do [ \"$f\" = \"$d/{hash}\" ] || rm -f \"$f\"; done"
    );
    let (mut c, _key) = ssh(s, data, &script)?;
    c.stdin(std::fs::File::open(bin).map_err(|e| e.to_string())?).kill_on_drop(true);
    let out = c.output().await.map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(explain(&String::from_utf8_lossy(&out.stderr), out.status.code())) }
}

/// Turns ssh's words into something a person can act on. The original text stays at the end.
fn explain(err: &str, code: Option<i32>) -> String {
    let raw: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added")).collect();
    let raw = raw[raw.len().saturating_sub(3)..].join(" ");
    let hint = [
        ("REMOTE HOST IDENTIFICATION", "The server's host key changed. If you expected that, remove the old key with ssh-keygen -R."),
        ("Host key verification failed", "The server's host key is not the known one. If you expected that, remove the old key with ssh-keygen -R."),
        ("Permission denied", "The server did not accept this login. Check the user and the password, or the key and its passphrase."),
        ("incorrect password", "sudo did not accept the password."),
        ("Could not resolve", "This host name does not exist from here."),
        ("timed out", "The server did not answer in time."),
        ("Connection refused", "Nothing listens on that SSH port."),
        ("No route to host", "The server cannot be reached."),
    ];
    // Only ssh itself ends with 255. Later the same words are about files on the server.
    let hint = hint.iter().find(|(k, _)| err.contains(k) && (*k != "Permission denied" || code == Some(255))).map(|x| x.1);
    let hint = hint.or((code == Some(126) || err.contains("unable to execute")).then_some(CANNOT_RUN));
    match (hint, raw.is_empty()) {
        (Some(h), _) => format!("{h} ({raw})"),
        (None, false) => raw,
        (None, true) if code == Some(255) => "The connection to the server was lost.".into(),
        (None, true) => format!("The connection ended early (exit code {}).", code.map_or("none".into(), |c| c.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_cannot_smuggle_ssh_options() {
        let s = |host: &str, user: &str| Server { name: "x".into(), host: host.into(), user: user.into(), ..Default::default() };
        assert!(s("web-1.tail.ts.net", "ubuntu").validate().is_ok());
        for (h, u) in [("-oProxyCommand=id", ""), ("a b", ""), ("a;id", ""), ("", ""), ("ok", "-x"), ("ok", "a'b")] {
            assert!(s(h, u).validate().is_err(), "{h} {u}");
        }
    }

    #[test]
    fn a_changed_login_does_not_use_the_open_connection() {
        let s = Server { id: "1".into(), host: "a".into(), auth: Auth::Password, secret: "x".into(), ..Default::default() };
        let at = |s: &Server| shared(s, Path::new("/data")).unwrap();
        assert_eq!(at(&s), at(&s.clone()));
        assert_ne!(at(&s), at(&Server { secret: "y".into(), ..s.clone() }));
        assert_ne!(at(&s), at(&Server { user: "root".into(), ..s.clone() }));
        assert!(shared(&s, Path::new(&"/long".repeat(20))).is_none() && shared(&s, Path::new("/a b")).is_none());
    }

    #[test]
    fn scripts_survive_single_quoting() {
        let a = Agents::new(Path::new("/nonexistent"));
        for sudo_password in ["", "x"] {
            let s = Server { sudo_password: sudo_password.into(), ..Default::default() };
            assert!(!script(&s, &a, "scan").contains('\''));
        }
    }
}
