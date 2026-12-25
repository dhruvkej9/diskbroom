//! The web page and its JSON API. Holds only small summaries in memory; full scans stay on disk.

use crate::remote::{self, Agents, Auth, Server};
use crate::smart;
use crate::vault::{self, Vault};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Error, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::AbortHandle;

/// File in the data folder that says where the running hub listens.
pub const ADDRESS: &str = "address";
const SHUT: &str = "The saved login does not open with this key file. Enter the password or key again.";
const ASSET_ETAG: &str = concat!("\"", env!("CARGO_PKG_VERSION"), "\"");

#[derive(Clone)]
pub struct Config {
    pub listen: String,
    pub data: PathBuf,
    pub login: bool,
    pub hosts: Vec<String>,
}

#[derive(Default, Clone, Serialize)]
struct Status {
    /// idle, scan or clean
    phase: &'static str,
    note: String,
    files: u64,
    bytes: u64,
    used: u64,
    error: Option<String>,
    /// When the job was handed out. The clock of the server does not matter for it.
    #[serde(skip)]
    begun: Option<Instant>,
}

#[derive(Default)]
struct Entry {
    server: Server,
    status: Status,
    summary: Option<Value>,
    /// The answer of `/api/servers/{id}/plan` and its mark, until a scan or a keep changes it.
    plan: Option<(String, Bytes)>,
    job: Option<AbortHandle>,
    /// Paths removed since the last scan, `rule:<id>` for commands.
    gone: Vec<String>,
    looking: Arc<tokio::sync::Mutex<()>>,
}

struct Hub {
    cfg: Config,
    token: String,
    vault: Vault,
    agents: Agents,
    list: Mutex<Vec<Entry>>,
    seq: AtomicU64,
    events: broadcast::Sender<u64>,
}
type App = Arc<Hub>;

struct Fail(StatusCode, String);
impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}
fn busy() -> Fail {
    Fail(StatusCode::CONFLICT, "A cleanup finishes what it started.".into())
}
fn bad(msg: impl Into<String>) -> Fail {
    Fail(StatusCode::BAD_REQUEST, msg.into())
}
impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, format!("could not save: {e}"))
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random_hex() -> Result<String, Error> {
    Ok(vault::hex(&vault::random::<16>()?))
}

/// Replaces a file in one step, readable by this user only.
fn save(path: &Path, data: &[u8]) -> Result<(), Error> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let write = || {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    // Half a file must not take the last space of a full disk.
    write().inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

pub fn token(data: &Path) -> Result<String, Error> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(data)?;
    let path = data.join("token");
    // An empty token would let everybody in.
    if let Some(t) = std::fs::read_to_string(&path).ok().filter(|t| !t.trim().is_empty()) {
        return Ok(t.trim().into());
    }
    let t = random_hex()?;
    save(&path, t.as_bytes())?;
    Ok(t)
}

#[derive(Deserialize)]
struct ScanFile {
    host: String,
    os: String,
    root: bool,
    time: u64,
    ms: u64,
    files: u64,
    #[serde(default)]
    quick: bool,
    /// Why everything was read.
    #[serde(default)]
    why: String,
    /// Folders that were read a second time.
    #[serde(default)]
    again: u64,
    /// From the request to the answer, with the time to connect. The hub adds it.
    #[serde(default)]
    total_ms: Option<u64>,
    disks: Vec<DiskSum>,
    groups: Vec<smart::Group>,
}
#[derive(Deserialize, Serialize)]
struct DiskSum {
    mount: String,
    total: u64,
    used: u64,
    avail: u64,
    inodes: u64,
    inodes_used: u64,
}
/// Totals for the server list, and the bytes of each rule for the history.
fn summarize(raw: &str, keep: &[String]) -> Option<(Value, Value)> {
    let s: ScanFile = serde_json::from_str(raw).ok()?;
    let sum = smart::totals(&s.groups, keep);
    let sizes = json!(smart::sizes(&s.groups));
    let summary = json!({
        "host": s.host, "os": s.os, "root": s.root, "time": s.time, "ms": s.ms, "files": s.files, "quick": s.quick,
        "why": s.why, "again": s.again, "total_ms": s.total_ms.unwrap_or(s.ms),
        // Names this result. Two scans can end in the same second.
        "rev": random_hex().ok()?,
        "disks": s.disks, "safe": sum.safe, "review": sum.all - sum.safe, "cats": sum.cats,
    });
    Some((summary, sizes))
}

fn item_key(v: &Value) -> String {
    smart::keep_key(v["rule"].as_str().unwrap_or(""), v["path"].as_str().unwrap_or(""))
}

impl Hub {
    fn notify(&self) {
        let next = self.seq.fetch_add(1, Relaxed) + 1;
        let _ = self.events.send(next);
    }

    fn scan_path(&self, id: &str) -> PathBuf {
        self.cfg.data.join("scans").join(format!("{id}.json"))
    }
    fn history_path(&self, id: &str) -> PathBuf {
        self.cfg.data.join("scans").join(format!("{id}.history"))
    }

    fn keep_path(&self, id: &str) -> PathBuf {
        self.cfg.data.join("scans").join(format!("{id}.keep"))
    }
    /// A damaged list is an error, so that nothing on it can be deleted.
    fn keep(&self, id: &str) -> Result<Vec<String>, Fail> {
        let path = self.keep_path(id);
        let list = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            r => r.and_then(|b| Ok(serde_json::from_slice(&b)?)),
        };
        list.map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, format!("The list of what you always keep is damaged, repair or remove {}: {e}", path.display())))
    }
    /// What a running cleanup has done so far, one item per line.
    fn cleaning_path(&self, id: &str) -> PathBuf {
        self.cfg.data.join("scans").join(format!("{id}.cleaning"))
    }
    fn history(&self, id: &str) -> Vec<Value> {
        // A full disk can cut a line inside a letter.
        let text = std::fs::read(self.history_path(id)).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut v: Vec<Value> = text.lines().rev().filter_map(|l| serde_json::from_str(l).ok()).take(300).collect();
        v.reverse();
        v
    }

    fn save_servers(&self, list: &[Entry]) -> Result<(), Error> {
        let servers = list.iter().map(|e| self.vault.lock(&e.server)).collect::<Result<Vec<_>, Error>>()?;
        save(&self.cfg.data.join("servers.json"), &serde_json::to_vec_pretty(&servers)?)
    }

    fn with<T>(&self, id: &str, f: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        self.list.lock().unwrap().iter_mut().find(|e| e.server.id == id).map(f)
    }

    fn log(&self, id: &str, v: &Value) -> bool {
        let path = self.history_path(id);
        // A full disk can cut off the last line.
        let torn = std::fs::read(&path).is_ok_and(|b| b.last().is_some_and(|c| *c != b'\n'));
        let f = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path);
        let saved = f.and_then(|mut f| f.write_all(format!("{}{v}\n", if torn { "\n" } else { "" }).as_bytes()));
        if let Err(e) = &saved {
            eprintln!("diskbroom: history not saved: {e}");
        }
        saved.is_ok()
    }

    /// Moves a cleanup that ended together with the hub to the history. Returns what it removed.
    fn cut_short(&self, id: &str) -> Vec<String> {
        let path = self.cleaning_path(id);
        let Ok(text) = std::fs::read(&path) else { return vec![] };
        let text = String::from_utf8_lossy(&text);
        let items: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let time = std::fs::metadata(&path).map_or(0, |m| m.mtime());
        let freed: u64 = items.iter().filter_map(|i| i["freed"].as_u64()).sum();
        let why = "diskbroom was stopped during this cleanup. What came next in the list can be gone too.";
        if self.log(id, &json!({"t": "clean", "time": time, "freed": freed, "items": items, "error": why})) {
            let _ = std::fs::remove_file(path);
        }
        items.iter().filter(|i| i["error"].is_null()).map(item_key).collect()
    }

    fn progress(&self, id: &str, line: &str) {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            phase: String,
            files: u64,
            bytes: u64,
            used: u64,
        }
        let p: P = serde_json::from_str(line).unwrap_or_default();
        self.with(id, |e| {
            e.status = Status { phase: e.status.phase, note: p.phase, files: p.files, bytes: p.bytes, used: p.used, error: None, begun: e.status.begun }
        });
        self.notify();
    }

    async fn scan(&self, s: &Server, full: bool) -> Result<(), String> {
        let (mut result, begun) = (String::new(), Instant::now());
        self.with(&s.id, |e| e.status.begun = Some(begun));
        remote::run(s, &self.cfg.data, &self.agents, if full { "scan full" } else { "scan" }, "", |l| {
            if l.starts_with("{\"t\":\"progress\"") || l.contains("\"t\":\"progress\"") && l.len() < 400 {
                self.progress(&s.id, &l)
            } else {
                result = l
            }
        })
        .await?;
        let result = result.replacen('{', &format!("{{\"total_ms\":{},", begun.elapsed().as_millis()), 1);
        let (summary, groups) = summarize(&result, &self.keep(&s.id).unwrap_or_default()).ok_or("The server sent an incomplete scan.")?;
        save(&self.scan_path(&s.id), result.as_bytes()).map_err(|e| format!("could not save the scan: {e}"))?;
        let used: u64 = summary["disks"].as_array().into_iter().flatten().filter_map(|d| d["used"].as_u64()).sum();
        let total: u64 = summary["disks"].as_array().into_iter().flatten().filter_map(|d| d["total"].as_u64()).sum();
        let find = json!({"t": "scan", "time": now(), "used": used, "total": total, "files": summary["files"], "ms": summary["ms"],
            "total_ms": summary["total_ms"], "quick": summary["quick"], "why": summary["why"], "groups": groups});
        self.log(&s.id, &find);
        self.with(&s.id, |e| {
            e.summary = Some(summary);
            e.gone.clear();
            e.plan = None;
        });
        self.notify();
        Ok(())
    }

    async fn clean(&self, s: &Server, items: &Value) -> Result<(), String> {
        let mut done = Vec::new();
        let mut freed = 0;
        let path = self.cleaning_path(&s.id);
        let mut notes = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path).ok();
        let r = remote::run(s, &self.cfg.data, &self.agents, "clean", &json!({"items": items}).to_string(), |l| {
            let v: Value = serde_json::from_str(&l).unwrap_or_default();
            match v["t"].as_str() {
                Some("item") => {
                    freed += v["freed"].as_u64().unwrap_or(0);
                    let item = json!({"rule": v["rule"], "path": v["path"], "freed": v["freed"], "error": v["error"]});
                    if let Some(f) = &mut notes {
                        let _ = f.write_all(format!("{item}\n").as_bytes());
                    }
                    if v["error"].is_null() {
                        self.with(&s.id, |e| e.gone.push(item_key(&v)));
                        self.notify();
                    }
                    done.push(item);
                }
                Some("progress") => self.progress(&s.id, &l),
                _ => {}
            }
        })
        .await;
        // Written even after a lost connection, so the log always shows what is gone.
        if self.log(&s.id, &json!({"t": "clean", "time": now(), "freed": freed, "items": done, "error": r.as_ref().err()})) {
            let _ = std::fs::remove_file(path);
        }
        r
    }

    /// Starts a scan, or a cleanup with the items somebody confirmed and the `rev` of the scan they saw.
    fn start(self: &App, id: &str, mut clean: Option<Value>, full: bool) -> Result<(), Fail> {
        let hub = self.clone();
        let mut list = self.list.lock().unwrap();
        let e = list.iter_mut().find(|e| e.server.id == id).ok_or(Fail(StatusCode::NOT_FOUND, "unknown server".into()))?;
        // Checked before anything changes, and under the lock that a new scan and a new "always keep" need too.
        if let Some(c) = &clean {
            if c["rev"].as_str().is_none_or(|r| e.summary.as_ref().is_none_or(|s| s["rev"] != r)) {
                return Err(Fail(StatusCode::CONFLICT, "There is a newer scan. Look at the selection again.".into()));
            }
            let (kept, text) = (self.keep(id)?, |i: &Value, k: &str| i[k].as_str().unwrap_or("").to_string());
            if let Some(i) = c["items"].as_array().into_iter().flatten().find(|i| smart::is_kept(&kept, &text(i, "rule"), &text(i, "path"))) {
                return Err(bad(format!("You marked this as always keep: {}", smart::keep_key(&text(i, "rule"), &text(i, "path")))));
            }
        }
        let mut items = clean.as_mut().map(|c| c["items"].take());
        // A cleanup does not wait for a scan. A new scan follows it anyway.
        if e.status.phase == "scan" && items.is_some() && let Some(j) = e.job.take() {
            j.abort();
        }
        if e.job.is_some() {
            return Err(Fail(StatusCode::CONFLICT, "This server is already busy.".into()));
        }
        e.status = Status { phase: if items.is_some() { "clean" } else { "scan" }, note: "Connecting".into(), ..Default::default() };
        // The server refuses what changed after the scan it was picked from.
        if let (Some(items), Some(time)) = (items.as_mut().and_then(Value::as_array_mut), e.summary.as_ref().map(|s| &s["time"])) {
            items.iter_mut().filter_map(Value::as_object_mut).for_each(|i| drop(i.insert("seen".into(), time.clone())));
        }
        let s = e.server.clone();
        let task = tokio::spawn(async move {
            let mut r = Ok(());
            if let Some(items) = items {
                r = hub.clean(&s, &items).await;
                hub.with(&s.id, |e| {
                    e.status = Status { phase: "scan", note: "Connecting".into(), ..Default::default() };
                    // A question that was answered counts once, also when its answer got lost and it is sent again.
                    if let (Some(s), Ok(rev)) = (&mut e.summary, random_hex()) {
                        s["rev"] = rev.into();
                    }
                });
                hub.notify();
            }
            let scan = hub.scan(&s, full).await;
            r = r.and(scan);
            hub.with(&s.id, |e| {
                e.status = Status { phase: "idle", error: r.err(), ..Default::default() };
                e.job = None;
            });
            hub.notify();
        });
        e.job = Some(task.abort_handle());
        drop(list);
        self.notify();
        Ok(())
    }
}

fn cookie_value(token: &str) -> String {
    Sha256::digest(format!("diskbroom cookie {token}")).iter().map(|b| format!("{b:02x}")).collect()
}

/// Compares hashes, so timing tells nothing about the secret.
fn same(a: &str, b: &str) -> bool {
    Sha256::digest(a) == Sha256::digest(b)
}

fn logged_in(hub: &Hub, h: &HeaderMap) -> bool {
    let get = |n| h.get(n).and_then(|v| v.to_str().ok()).unwrap_or("");
    if get(header::AUTHORIZATION).strip_prefix("Bearer ").is_some_and(|t| same(t, &hub.token)) {
        return true;
    }
    let want = cookie_value(&hub.token);
    get(header::COOKIE).split(';').filter_map(|c| c.trim().strip_prefix("diskbroom=")).any(|c| same(c, &want))
}

fn host_name(h: &HeaderMap) -> &str {
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

async fn guard(State(hub): State<App>, req: Request, next: Next) -> Response {
    let h = req.headers();
    // Without a login, a strange host name means another website points its DNS here to use this page.
    if !hub.cfg.login {
        let name = host_name(h);
        if !["localhost", "127.0.0.1", "[::1]"].contains(&name) && !hub.cfg.hosts.iter().any(|x| x == name) {
            return Fail(StatusCode::FORBIDDEN, "unknown host name, see --public-host".into()).into_response();
        }
    }
    let api = req.uri().path().starts_with("/api/");
    // Other websites cannot add this header, so they cannot trigger changes from a visitor's browser.
    if api && req.method() != Method::GET && !h.contains_key("x-diskbroom") {
        return Fail(StatusCode::FORBIDDEN, "missing X-Diskbroom header".into()).into_response();
    }
    if hub.cfg.login && api && req.uri().path() != "/api/login" && !logged_in(&hub, h) {
        return Fail(StatusCode::UNAUTHORIZED, "login needed".into()).into_response();
    }
    let mut r = next.run(req).await;
    // The page shows the words of an error, so refusals of the web server itself get some too.
    if api && r.status().is_client_error() && r.headers().get(header::CONTENT_TYPE).is_none_or(|t| t != "application/json") {
        let why = match r.status() {
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => "There is nothing at this address.",
            StatusCode::PAYLOAD_TOO_LARGE => "This request is too large.",
            _ => "This request cannot be read.",
        };
        r = Fail(r.status(), why.into()).into_response();
    }
    let out = r.headers_mut();
    for (k, v) in [
        ("content-security-policy", "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        out.insert(k, v.parse().unwrap());
    }
    if api && !out.contains_key(header::ETAG) {
        out.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    r
}

async fn login(State(hub): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Result<Response, Fail> {
    if !same(v["token"].as_str().unwrap_or("").trim(), &hub.token) {
        tokio::time::sleep(Duration::from_millis(700)).await;
        return Err(Fail(StatusCode::UNAUTHORIZED, "That token is not right. Run `diskbroom token` on the host to see it.".into()));
    }
    let https = h.get("x-forwarded-proto").is_some_and(|p| p == "https");
    let c = format!(
        "diskbroom={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict{}",
        cookie_value(&hub.token),
        if https { "; Secure" } else { "" }
    );
    Ok(([(header::SET_COOKIE, c)], Json(json!({}))).into_response())
}

async fn logout() -> Response {
    ([(header::SET_COOKIE, "diskbroom=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict")], Json(json!({}))).into_response()
}

async fn state(State(hub): State<App>) -> Json<Value> {
    let seq = hub.seq.load(Relaxed);
    let list = hub.list.lock().unwrap();
    let servers: Vec<Value> = list
        .iter()
        .map(|e| {
            let s = &e.server;
            json!({
                "id": s.id, "name": s.name, "host": s.host, "user": s.user, "port": s.port, "auth": s.auth,
                "has_secret": !s.secret.is_empty(), "has_sudo_password": !s.sudo_password.is_empty(),
                "status": e.status, "elapsed": e.status.begun.map(|b| b.elapsed().as_millis() as u64), "summary": e.summary, "gone": e.gone,
            })
        })
        .collect();
    Json(json!({"version": env!("CARGO_PKG_VERSION"), "login": hub.cfg.login, "seq": seq, "update": crate::update::state(), "servers": servers}))
}

/// For the updater and other programs on this machine. It needs no login and tells nothing about the servers.
async fn healthz(State(hub): State<App>) -> Json<Value> {
    let busy = hub.list.lock().unwrap().iter().any(|e| e.job.is_some());
    Json(json!({"version": crate::update::version(), "busy": busy}))
}

/// Long-poll endpoint: returns immediately when hub state changed since `since`, or after 25s.
async fn events(State(hub): State<App>, uri: Uri) -> Json<Value> {
    let since = uri
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("since=")))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let cur = hub.seq.load(Relaxed);
    if cur != since {
        return Json(json!({"seq": cur, "changed": true}));
    }
    let mut rx = hub.events.subscribe();
    let cur = hub.seq.load(Relaxed);
    if cur != since {
        return Json(json!({"seq": cur, "changed": true}));
    }
    let changed = tokio::time::timeout(Duration::from_secs(25), rx.recv()).await.is_ok();
    Json(json!({"seq": hub.seq.load(Relaxed), "changed": changed}))
}

/// Adds a server, or changes it when `id` is known. Empty secrets keep the stored ones.
async fn put_server(State(hub): State<App>, Json(mut s): Json<Server>) -> Result<Json<Value>, Fail> {
    s.name = s.name.trim().into();
    s.host = s.host.trim().into();
    s.user = s.user.trim().into();
    s.validate().map_err(bad)?;
    let mut list = hub.list.lock().unwrap();
    let old = list.iter().position(|e| e.server.id == s.id && !s.id.is_empty());
    if old.is_none() {
        s.id = random_hex()?;
    }
    let key = std::mem::take(&mut s.key).replace("\r\n", "\n");
    if s.auth == Auth::Key {
        if !key.trim().is_empty() {
            if !key.contains("PRIVATE KEY") {
                return Err(bad("Paste the private key, the file without .pub."));
            }
            s.key = format!("{}\n", key.trim());
        } else if let Some(i) = old.filter(|&i| !list[i].server.key.is_empty()) {
            s.key = list[i].server.key.clone();
        } else {
            return Err(bad("Paste the private key for this server."));
        }
    }
    if let Some(i) = old {
        let prev = &list[i].server;
        // A stored password must not be sent to a different machine or account.
        let same_login = (&prev.host, &prev.user, prev.port, &prev.auth) == (&s.host, &s.user, s.port, &s.auth);
        if s.secret.is_empty() && same_login {
            s.secret = prev.secret.clone();
        }
        if s.sudo_password.is_empty() && same_login {
            s.sudo_password = prev.sudo_password.clone();
        }
    }
    if s.auth == Auth::Password && s.secret.is_empty() {
        return Err(bad("Enter the SSH password."));
    }
    let id = s.id.clone();
    let moved = old.is_some_and(|i| {
        let prev = &list[i].server;
        (&prev.host, prev.port, prev.auth == Auth::Local) != (&s.host, s.port, s.auth == Auth::Local)
    });
    if moved && old.is_some_and(|i| list[i].status.phase == "clean") {
        return Err(busy());
    }
    let prev = match old {
        Some(i) => Some(std::mem::replace(&mut list[i].server, s)),
        None => {
            list.push(Entry { server: s, status: Status { phase: "idle", ..Default::default() }, ..Default::default() });
            None
        }
    };
    if let Err(e) = hub.save_servers(&list) {
        match (old, prev) {
            (Some(i), Some(s)) => list[i].server = s,
            _ => drop(list.pop()),
        }
        return Err(e.into());
    }
    if let Some(e) = old.map(|i| &mut list[i]) {
        e.status.error = None;
        // The last scan shows another machine now. Nothing must be picked from it.
        if moved {
            if let Some(j) = e.job.take() {
                j.abort();
            }
            (e.status, e.summary, e.plan) = (Status { phase: "idle", ..Default::default() }, None, None);
            e.gone.clear();
            let _ = std::fs::remove_file(hub.scan_path(&id));
        }
    }
    drop(list);
    hub.notify();
    Ok(Json(json!({"id": id})))
}

async fn delete_server(State(hub): State<App>, UrlPath(id): UrlPath<String>) -> Result<Json<Value>, Fail> {
    let mut list = hub.list.lock().unwrap();
    let i = list.iter().position(|e| e.server.id == id).ok_or(Fail(StatusCode::NOT_FOUND, "unknown server".into()))?;
    if list[i].status.phase == "clean" {
        return Err(busy());
    }
    let e = list.remove(i);
    if let Err(why) = hub.save_servers(&list) {
        list.insert(i, e);
        return Err(why.into());
    }
    if let Some(j) = e.job {
        j.abort();
    }
    drop(list);
    for p in [hub.scan_path(&id), hub.history_path(&id), hub.keep_path(&id), hub.cleaning_path(&id)] {
        let _ = std::fs::remove_file(p);
    }
    hub.notify();
    Ok(Json(json!({})))
}

async fn scan(State(hub): State<App>, UrlPath(id): UrlPath<String>, Json(v): Json<Value>) -> Result<Json<Value>, Fail> {
    hub.start(&id, None, v["full"] == true)?;
    Ok(Json(json!({})))
}

/// A close look at one folder, read from the server when somebody opens it.
async fn folder(State(hub): State<App>, UrlPath(id): UrlPath<String>, Json(v): Json<Value>) -> Result<Response, Fail> {
    let (s, looking) = hub.with(&id, |e| (e.server.clone(), e.looking.clone())).ok_or(Fail(StatusCode::NOT_FOUND, "unknown server".into()))?;
    // One at a time: tapping fast through folders must not pile up work on a server.
    let _turn = looking.lock().await;
    let mut found = String::new();
    let ask = json!({"path": v["path"]}).to_string();
    let read = remote::run(&s, &hub.cfg.data, &hub.agents, "folder", &ask, |l| found = l);
    tokio::time::timeout(Duration::from_secs(100), read).await.map_err(|_| bad("This folder takes too long to read."))?.map_err(bad)?;
    if found.is_empty() {
        return Err(bad("The server sent no answer."));
    }
    Ok(([(header::CONTENT_TYPE, "application/json")], found).into_response())
}

async fn clean(State(hub): State<App>, UrlPath(id): UrlPath<String>, Json(v): Json<Value>) -> Result<Json<Value>, Fail> {
    if v["items"].as_array().is_none_or(|a| a.is_empty()) {
        return Err(bad("Nothing selected."));
    }
    hub.start(&id, Some(v), false)?;
    Ok(Json(json!({})))
}

async fn cancel(State(hub): State<App>, UrlPath(id): UrlPath<String>) -> Result<Json<Value>, Fail> {
    let res = hub
        .with(&id, |e| {
            if e.status.phase == "clean" {
                return Err(busy());
            }
            if let Some(j) = e.job.take() {
                j.abort();
                e.status = Status { phase: "idle", ..Default::default() };
            }
            Ok(Json(json!({})))
        })
        .unwrap_or(Err(Fail(StatusCode::NOT_FOUND, "unknown server".into())));
    if res.is_ok() {
        hub.notify();
    }
    res
}

/// Large answers carry a mark. A browser that still has the same answer gets only "not modified", and `body` is not even
/// read. It has to ask every time, so nobody sees an old answer or one from before signing out.
fn tagged(h: &HeaderMap, tag: String, body: impl FnOnce() -> Result<Bytes, Fail>) -> Result<Response, Fail> {
    // A proxy that compresses turns the mark into a weak one.
    let known = h.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim_start_matches("W/") == tag);
    let head = [(header::CONTENT_TYPE, "application/json".to_string()), (header::CACHE_CONTROL, "private, no-cache".into()), (header::ETAG, tag)];
    Ok(if known { (StatusCode::NOT_MODIFIED, head).into_response() } else { (head, body()?).into_response() })
}

/// A mark that changes with every save of a file and everything added to it. Another version of this program can
/// answer differently from the same file.
fn file_tag(path: &Path) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    Some(format!("\"{}-{:x}-{:x}-{:x}.{:x}\"", env!("CARGO_PKG_VERSION"), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

async fn result(State(hub): State<App>, UrlPath(id): UrlPath<String>, h: HeaderMap) -> Result<Response, Fail> {
    let none = || Fail(StatusCode::NOT_FOUND, "not scanned yet".into());
    hub.with(&id, |_| ()).ok_or_else(none)?;
    let path = hub.scan_path(&id);
    // The mark is taken first: a scan saved in between is then sent under an old mark, and simply sent again.
    tagged(&h, file_tag(&path).ok_or_else(none)?, || Ok(std::fs::read(&path).map_err(|_| none())?.into()))
}

async fn history(State(hub): State<App>, UrlPath(id): UrlPath<String>, h: HeaderMap) -> Result<Response, Fail> {
    hub.with(&id, |_| ()).ok_or_else(|| bad("unknown server"))?;
    let tag = file_tag(&hub.history_path(&id)).unwrap_or_else(|| "\"none\"".into());
    tagged(&h, tag, || Ok(json!(hub.history(&id)).to_string().into()))
}

async fn plan(State(hub): State<App>, UrlPath(id): UrlPath<String>, h: HeaderMap) -> Result<Response, Fail> {
    let none = || Fail(StatusCode::NOT_FOUND, "not scanned yet".into());
    if let Some((tag, body)) = hub.with(&id, |e| e.plan.clone()).ok_or_else(none)? {
        return tagged(&h, tag, || Ok(body));
    }
    let raw = std::fs::read(hub.scan_path(&id)).map_err(|_| none())?;
    let scan: smart::Scan = serde_json::from_slice(&raw)
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, format!("The saved scan cannot be read, scan again: {e}")))?;
    let body = Bytes::from(serde_json::to_string(&smart::plan(&scan, &hub.history(&id), hub.keep(&id).unwrap_or_default())).map_err(|_| none())?);
    let tag = format!("\"{}\"", vault::hex(&Sha256::digest(&body)[..12]));
    hub.with(&id, |e| e.plan = Some((tag.clone(), body.clone())));
    tagged(&h, tag, || Ok(body))
}

#[derive(Deserialize)]
struct Keep {
    rule: String,
    path: String,
    on: bool,
}

/// Marks something as "always keep", or takes the mark away.
async fn keep(State(hub): State<App>, UrlPath(id): UrlPath<String>, Json(k): Json<Keep>) -> Result<Json<Value>, Fail> {
    // Held to the end, so two changes at once cannot lose one.
    let mut servers = hub.list.lock().unwrap();
    let Some(entry) = servers.iter_mut().find(|e| e.server.id == id) else {
        return Err(Fail(StatusCode::NOT_FOUND, "unknown server".into()));
    };
    // The running cleanup may already be at this item, so nothing can be promised.
    if entry.status.phase == "clean" {
        return Err(Fail(StatusCode::CONFLICT, "A cleanup is running. Try again when it is done.".into()));
    }
    let (key, mut list) = (smart::keep_key(&k.rule, &k.path), hub.keep(&id)?);
    list.retain(|x| *x != key);
    if k.on {
        list.push(key);
    }
    save(&hub.keep_path(&id), json!(list).to_string().as_bytes())?;
    entry.plan = None;
    // The totals leave out what is kept. It is still the same scan, so its name stays.
    if let Some((new, _)) = std::fs::read_to_string(hub.scan_path(&id)).ok().and_then(|t| summarize(&t, &list))
        && let Some(s) = &mut entry.summary
    {
        for k in ["safe", "review", "cats"] {
            s[k] = new[k].clone();
        }
    }
    drop(servers);
    hub.notify();
    Ok(Json(json!({"keep": list})))
}

/// Machines this host already knows, to fill the "add server" form with one click.
async fn discover() -> Json<Value> {
    let mut found = Vec::new();
    let run = tokio::process::Command::new("tailscale").args(["status", "--json"]).kill_on_drop(true).output();
    if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(4), run).await {
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        for p in v["Peer"].as_object().into_iter().flat_map(|m| m.values()).filter(|p| p["OS"] == "linux") {
            let dns = p["DNSName"].as_str().unwrap_or("").trim_end_matches('.');
            let ip = p["TailscaleIPs"][0].as_str().unwrap_or("");
            let host = if dns.is_empty() { ip } else { dns };
            if !host.is_empty() {
                found.push(json!({"from": "Tailscale", "name": p["HostName"], "host": host, "online": p["Online"]}));
            }
        }
    }
    let ssh = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".ssh");
    let mut hosts = Vec::new();
    ssh_hosts(&ssh, &ssh.join("config"), 0, &mut hosts);
    hosts.retain(|h| h["as"] != "git");
    hosts.append(&mut found);
    Json(json!(hosts))
}

/// Host names in an SSH config and the files it includes. ssh itself reads the rest, such as user and key.
fn ssh_hosts(ssh: &Path, file: &Path, depth: u8, out: &mut Vec<Value>) {
    let mut open: Vec<usize> = vec![];
    for l in std::fs::read_to_string(file).unwrap_or_default().lines() {
        let l = l.trim().split(" #").next().unwrap_or("").replacen('=', " ", 1);
        let mut w = l.split_whitespace().map(|w| w.trim_matches('"'));
        match w.next().unwrap_or("").to_ascii_lowercase().as_str() {
            "host" => {
                open.clear();
                for h in w.filter(|h| !h.contains(['*', '?', '!']) && !h.contains("github") && !h.contains("gitlab")) {
                    if !out.iter().any(|v| v["host"] == h) {
                        open.push(out.len());
                        out.push(json!({"from": "SSH config", "name": h, "host": h, "online": true}));
                    }
                }
            }
            "match" => open.clear(),
            k @ ("hostname" | "user") => {
                let v = w.next().unwrap_or("");
                open.iter().for_each(|i| out[*i][if k == "user" { "as" } else { "at" }] = json!(v));
            }
            "include" if depth < 4 => {
                for p in w {
                    let p = p.strip_prefix("~/.ssh/").map_or_else(|| ssh.join(p), |r| ssh.join(r));
                    let (dir, name) = (p.parent().unwrap_or(ssh), p.file_name().unwrap_or_default().to_string_lossy());
                    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten()
                        .filter(|e| crate::rules::glob(&name, &e.file_name().to_string_lossy())).map(|e| e.path()).collect();
                    files.sort();
                    files.iter().for_each(|f| ssh_hosts(ssh, f, depth + 1, out));
                }
            }
            _ => {}
        }
    }
}

/// A proxy or browser may hold on to old files, so each release loads them from a new address.
fn index() -> String {
    include_str!("../ui/index.html").replace("VERSION", env!("CARGO_PKG_VERSION"))
}

fn asset(h: &HeaderMap, kind: &'static str, body: impl IntoResponse) -> Response {
    if h.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v == ASSET_ETAG) {
        return (
            StatusCode::NOT_MODIFIED,
            [(header::ETAG, ASSET_ETAG), (header::CACHE_CONTROL, "no-cache")],
        )
            .into_response();
    }
    (
        [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache"), (header::ETAG, ASSET_ETAG)],
        body,
    )
        .into_response()
}

fn load(cfg: Config) -> Result<App, Error> {
    let token = token(&cfg.data)?;
    // Left over when a hub was killed.
    let _ = std::fs::remove_dir_all(cfg.data.join("ssh"));
    for d in ["scans", "agents", "ssh"] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(cfg.data.join(d))?;
    }
    let vault = Vault::open()?;
    let path = cfg.data.join("servers.json");
    let mut servers: Vec<Server> = match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| Error::other(format!("{} is damaged: {e}", path.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            vec![Server { id: random_hex()?, name: crate::system::hostname(), auth: Auth::Local, ..Default::default() }]
        }
        Err(e) => return Err(e),
    };
    let old_keys = cfg.data.join("keys");
    let mut shut = vec![];
    for s in &mut servers {
        if !vault.unlock(s) {
            shut.push(s.id.clone());
        }
        // Versions before 0.7 kept each private key in a file of its own, unencrypted.
        if let (Auth::Key, true, Ok(k)) = (&s.auth, s.key.is_empty(), std::fs::read_to_string(old_keys.join(&s.id))) {
            s.key = k;
        }
    }
    if !shut.is_empty() {
        // Saving drops what does not open. The copy still opens when the right key file is back.
        std::fs::copy(&path, cfg.data.join(format!("servers.json.locked-{}", now())))?;
    }
    let (events, _) = broadcast::channel(32);
    let hub = Hub {
        agents: Agents::new(&cfg.data),
        cfg,
        token,
        vault,
        list: Mutex::default(),
        seq: AtomicU64::new(1),
        events,
    };
    let list: Vec<Entry> = servers
        .into_iter()
        .map(|server| Entry {
            summary: std::fs::read_to_string(hub.scan_path(&server.id)).ok().and_then(|t| Some(summarize(&t, &hub.keep(&server.id).unwrap_or_default())?.0)),
            status: Status { phase: "idle", error: shut.contains(&server.id).then(|| SHUT.into()), ..Default::default() },
            gone: hub.cut_short(&server.id),
            server,
            ..Default::default()
        })
        .collect();
    hub.save_servers(&list)?;
    for e in &list {
        let _ = std::fs::remove_file(old_keys.join(&e.server.id));
    }
    let _ = std::fs::remove_dir(old_keys);
    *hub.list.lock().unwrap() = list;
    Ok(Arc::new(hub))
}

/// Longer than any answer takes.
const IDLE: Duration = Duration::from_secs(150);

/// A connection that ends when nothing moved for a while, so lost phones and stuck readers do not pile up.
struct Idle {
    io: TcpStream,
    end: Pin<Box<tokio::time::Sleep>>,
}
impl Idle {
    fn limit<T>(&mut self, cx: &mut Context, r: Poll<Result<T, Error>>) -> Poll<Result<T, Error>> {
        if r.is_ready() {
            self.end.as_mut().reset(tokio::time::Instant::now() + IDLE);
            return r;
        }
        self.end.as_mut().poll(cx).map(|_| Err(std::io::ErrorKind::TimedOut.into()))
    }
}
impl AsyncRead for Idle {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context, buf: &mut ReadBuf) -> Poll<Result<(), Error>> {
        let r = Pin::new(&mut self.io).poll_read(cx, buf);
        self.limit(cx, r)
    }
}
impl AsyncWrite for Idle {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context, buf: &[u8]) -> Poll<Result<usize, Error>> {
        let r = Pin::new(&mut self.io).poll_write(cx, buf);
        self.limit(cx, r)
    }
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context, bufs: &[std::io::IoSlice]) -> Poll<Result<usize, Error>> {
        let r = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.limit(cx, r)
    }
    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Result<(), Error>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Result<(), Error>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
struct Door(TcpListener);
impl axum::serve::Listener for Door {
    type Io = Idle;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Idle, SocketAddr) {
        let (io, from) = axum::serve::Listener::accept(&mut self.0).await;
        (Idle { io, end: Box::pin(tokio::time::sleep(IDLE)) }, from)
    }
    fn local_addr(&self) -> Result<SocketAddr, Error> {
        self.0.local_addr()
    }
}

/// Runs until it is stopped. `ready` gets the address when this runs inside the terminal screen.
pub fn serve(cfg: Config, ready: Option<std::sync::mpsc::Sender<SocketAddr>>) -> Result<(), Error> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let listener = TcpListener::bind(&cfg.listen).await.map_err(|e| Error::new(e.kind(), format!("cannot listen on {}: {e}", cfg.listen)))?;
        let addr = listener.local_addr()?;
        if !cfg.login && !addr.ip().is_loopback() {
            return Err(Error::other("--no-login only works on a loopback address such as 127.0.0.1"));
        }
        let hub = load(cfg)?;
        if hub.list.lock().unwrap().iter().any(|e| e.server.auth == Auth::Local) {
            crate::watch::start_background();
        }
        match ready {
            Some(tx) => drop(tx.send(addr)),
            None => {
                save(&hub.cfg.data.join(ADDRESS), addr.to_string().as_bytes())?;
                println!("diskbroom {} on http://{addr}", env!("CARGO_PKG_VERSION"));
            }
        }
        let app = Router::new()
            .route("/", get(|h: HeaderMap| async move { asset(&h, "text/html; charset=utf-8", index()) }))
            .route("/app.js", get(|h: HeaderMap| async move { asset(&h, "text/javascript; charset=utf-8", include_str!("../ui/app.js")) }))
            .route("/style.css", get(|h: HeaderMap| async move { asset(&h, "text/css; charset=utf-8", include_str!("../ui/style.css")) }))
            .route("/icon.svg", get(|h: HeaderMap| async move { asset(&h, "image/svg+xml", include_str!("../ui/icon.svg")) }))
            .route("/healthz", get(healthz))
            .route("/api/login", post(login).layer(DefaultBodyLimit::max(4 << 10)))
            .route("/api/logout", post(logout))
            .route("/api/state", get(state))
            .route("/api/events", get(events))
            .route("/api/discover", get(discover))
            .route("/api/servers", post(put_server))
            .route("/api/servers/{id}", axum::routing::delete(delete_server))
            .route("/api/servers/{id}/scan", get(result).post(scan))
            .route("/api/servers/{id}/folder", post(folder))
            .route("/api/servers/{id}/clean", post(clean).layer(DefaultBodyLimit::max(16 << 20)))
            .route("/api/servers/{id}/cancel", post(cancel))
            .route("/api/servers/{id}/history", get(history))
            .route("/api/servers/{id}/plan", get(plan))
            .route("/api/servers/{id}/keep", post(keep))
            .layer(middleware::from_fn_with_state(hub.clone(), guard))
            .with_state(hub);
        let stop = async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        };
        tokio::select! { r = axum::serve(Door(listener), app) => r, _ = stop => Ok(()) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_the_browser_has_is_not_sent_again() {
        let p = std::env::temp_dir().join(format!("diskbroom-tag-{}", std::process::id()));
        save(&p, b"{}").unwrap();
        let ask = |sent: &str| {
            let h = HeaderMap::from_iter([(header::IF_NONE_MATCH, sent.parse().unwrap())]);
            let read = std::cell::Cell::new(false);
            let r = tagged(&h, file_tag(&p).unwrap(), || {
                read.set(true);
                Ok("{}".into())
            });
            let status = r.ok().unwrap().status();
            assert_eq!(read.get(), status == StatusCode::OK);
            status
        };
        let tag = file_tag(&p).unwrap();
        assert_eq!((ask("\"x\""), ask(&tag), ask(&format!("W/{tag}"))), (StatusCode::OK, StatusCode::NOT_MODIFIED, StatusCode::NOT_MODIFIED));
        // Saved again with the same length.
        save(&p, b"[]").unwrap();
        assert_eq!(ask(&tag), StatusCode::OK);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn summary_counts_only_what_can_be_cleaned() {
        let raw = r#"{"t":"result","host":"h","os":"o","root":true,"time":1,"ms":2,"files":3,"trees":[{"n":"/"}],"disks":[],
          "groups":[{"id":"a","title":"","cat":"ai","safe":false,"items":[{"path":"/a","size":10,"older":[9,5,1]}]},
                    {"id":"b","title":"","cat":"dev","safe":true,"items":[{"path":"/b","size":7},{"path":"/c","size":100,"blocked":"in use"}]}]}"#;
        let (s, sizes) = summarize(raw, &[]).unwrap();
        assert_eq!((s["safe"].as_u64(), s["review"].as_u64()), (Some(7), Some(5)));
        assert_eq!(s["cats"]["ai"], 5);
        assert_eq!(sizes, json!({"a": 10, "b": 7}));
        assert!(summarize("{", &[]).is_none());
    }

    #[test]
    fn reads_hosts_from_ssh_config_and_its_includes() {
        let d = std::env::temp_dir().join(format!("diskbroom-ssh-{}", std::process::id()));
        std::fs::create_dir_all(d.join("conf.d")).unwrap();
        std::fs::write(d.join("config"), "Include conf.d/*.conf\nHost web db # x\n  HostName=10.0.0.1\n User root\nHost *\n User nobody\nHost web\n").unwrap();
        std::fs::write(d.join("conf.d/a.conf"), "host \"lab\"\n").unwrap();
        std::fs::write(d.join("conf.d/a.bak"), "Host old\n").unwrap();
        let mut out = vec![];
        ssh_hosts(&d, &d.join("config"), 0, &mut out);
        std::fs::remove_dir_all(&d).unwrap();
        let names: Vec<_> = out.iter().map(|v| v["host"].as_str().unwrap()).collect();
        assert_eq!(names, ["lab", "web", "db"]);
        assert_eq!((&out[1]["at"], &out[1]["as"], &out[0]["as"]), (&json!("10.0.0.1"), &json!("root"), &Value::Null));
    }

    #[test]
    fn host_header_forms() {
        let h = |v: &str| HeaderMap::from_iter([(header::HOST, v.parse().unwrap())]);
        assert_eq!(host_name(&h("a.b:80")), "a.b");
        assert_eq!(host_name(&h("[::1]:80")), "[::1]");
        assert_eq!(host_name(&h("[::1]")), "[::1]");
        assert_eq!(host_name(&h("a.b")), "a.b");
    }
}
