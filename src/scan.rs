//! Walks a disk once and collects everything the UI shows. Low memory: files are never kept, only totals.

use crate::cache::{self, Folder};
use crate::rules::{How, Matcher, RULES, Rule};
use crate::system;
use serde_json::{Value, json};
use std::collections::{BinaryHeap, HashSet};
use std::cmp::Reverse;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirEntryExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

const DAY: i64 = 86400;
/// Age steps in days. A total exists for "older than" each of them.
pub const AGES: [i64; 4] = [7, 30, 90, 365];
const MB: u64 = 1 << 20;
/// Folders with a file touched since then are always read in full.
const QUIET: i64 = 2 * DAY;
const TOP_FILES: usize = 200;
const MAX_ITEMS: usize = 300;
const MAX_LOOSE: usize = 2000;
/// A folder with this many files is shown however small it is.
const CROWD: u64 = 3000;
pub const KINDS: [&str; 9] = ["Video & audio", "Images", "Archives", "Databases", "Logs", "Code & text", "Programs & libraries", "AI models", "Other"];

#[derive(Clone, Copy, Default)]
struct Sum {
    bytes: u64,
    files: u64,
    older: [u64; 4],
    /// Last change of a file.
    newest: i64,
    /// Last time a file was opened or changed.
    used: i64,
    /// Files unchanged for a month, and how many of them were opened lately.
    idle: u64,
    read: u64,
}

impl Sum {
    fn add(&mut self, o: &Sum) {
        self.bytes += o.bytes;
        self.files += o.files;
        for i in 0..4 {
            self.older[i] += o.older[i];
        }
        self.newest = self.newest.max(o.newest);
        self.used = self.used.max(o.used);
        self.idle += o.idle;
        self.read += o.read;
    }

    /// A program opens some of its files. A backup or a search opens all of them, which says nothing about use.
    fn swept(&self) -> bool {
        self.idle >= 20 && self.read * 10 >= self.idle * 9
    }
}

struct Node {
    name: Box<str>,
    sum: Sum,
    dir: bool,
    kids: Vec<Node>,
}

impl Node {
    fn json(&self) -> Value {
        // Age step that holds the middle byte. One fresh file must not make an old folder look new.
        let age = self.sum.older.iter().filter(|o| **o * 2 > self.sum.bytes).count();
        let mut v = json!({"n": &*self.name, "s": self.sum.bytes, "m": self.sum.newest, "a": age});
        if !self.sum.swept() {
            v["u"] = json!(self.sum.used);
        }
        if self.dir {
            v["f"] = json!(self.sum.files);
            let mut kids: Vec<&Node> = self.kids.iter().collect();
            kids.sort_by_key(|k| Reverse(k.sum.bytes));
            v["c"] = kids.iter().map(|k| k.json()).collect();
        }
        v
    }
}

struct Hit {
    rule: &'static Rule,
    path: PathBuf,
    sum: Sum,
}

struct Ctx<'a> {
    now: i64,
    matcher: &'a Matcher,
    mounts: HashSet<PathBuf>,
    mount_parents: HashSet<PathBuf>,
    min_node: u64,
    spare: AtomicIsize,
    files: AtomicU64,
    bytes: AtomicU64,
    errors: AtomicU64,
    links: Mutex<HashSet<(u64, u64)>>,
    hits: Mutex<Vec<Hit>>,
    top: Mutex<BinaryHeap<Reverse<(u64, i64, PathBuf)>>>,
    kinds: [AtomicU64; 9],
    /// How many levels list everything in them, for the close look at one folder. 0 in a normal scan.
    detail: u32,
    old: Option<cache::Old>,
    new: Mutex<Option<cache::New>>,
}

fn nanos(s: i64, n: i64) -> u64 {
    (s as u64).wrapping_mul(1_000_000_000).wrapping_add(n as u64)
}

/// Unpacked archives keep old mtimes, so the change time counts as well.
fn touched(m: &std::fs::Metadata) -> i64 {
    m.mtime().max(m.ctime())
}

fn kind(name: &str) -> usize {
    let ext = name.rsplit_once('.').map_or("", |x| x.1);
    match ext.to_ascii_lowercase().as_str() {
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "mp3" | "flac" | "wav" | "m4a" | "ogg" | "opus" => 0,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "heic" | "tiff" | "psd" | "svg" | "ico" => 1,
        "zip" | "gz" | "tgz" | "xz" | "zst" | "bz2" | "7z" | "rar" | "tar" | "iso" | "deb" | "rpm" | "snap" | "apk" | "whl" | "jar" | "img" | "qcow2" => 2,
        "db" | "sqlite" | "sqlite3" | "sql" | "dump" | "wal" | "mdb" | "ldb" | "sst" | "parquet" => 3,
        "log" | "jsonl" | "journal" | "out" | "trace" => 4,
        "js" | "ts" | "tsx" | "jsx" | "mjs" | "cjs" | "map" | "py" | "rs" | "go" | "c" | "h" | "cc" | "cpp" | "hpp" | "java" | "rb" | "php"
        | "html" | "css" | "json" | "md" | "txt" | "xml" | "yml" | "yaml" | "toml" | "csv" | "pdf" | "pack" | "idx" => 5,
        "so" | "a" | "o" | "exe" | "dll" | "pyc" | "rlib" | "rmeta" | "wasm" | "node" | "class" | "ko" | "bin" => 6,
        "gguf" | "safetensors" | "pt" | "pth" | "onnx" | "ckpt" | "ggml" | "tflite" => 7,
        _ if name.contains(".so.") => 6,
        _ => 8,
    }
}

impl Ctx<'_> {
    fn sum_of(&self, bytes: u64, files: u64, at: i64, used: i64) -> Sum {
        let age = self.now - at;
        let mut older = [0; 4];
        for (o, d) in older.iter_mut().zip(AGES) {
            if age > d * DAY {
                *o = bytes;
            }
        }
        // Files dated in the future would hide how old a folder is.
        let idle = u64::from(age > 30 * DAY);
        let read = idle * u64::from(self.now - used < 7 * DAY);
        Sum { bytes, files, older, newest: at.min(self.now), used: used.max(at).min(self.now), idle, read }
    }

    /// Folders that hold only small files nobody touched lately can be skipped next time.
    // shortcut: a small old file that grows in place is missed until the next full scan, which runs once a day.
    fn remember(&self, m: &std::fs::Metadata, sum: &Sum, kinds: [u64; 9], subs: &[(OsString, u64, std::fs::Metadata)]) {
        let mut new = self.new.lock().unwrap();
        let Some(n) = new.as_mut() else { return };
        let f = Folder {
            dev: m.dev(),
            ino: m.ino(),
            mtime: nanos(m.mtime(), m.mtime_nsec()),
            ctime: nanos(m.ctime(), m.ctime_nsec()),
            files: sum.files,
            bytes: sum.bytes,
            older: sum.older,
            newest: sum.newest.max(0) as u64,
            used: sum.used.max(0) as u64,
            idle: sum.idle,
            read: sum.read,
            kinds,
            subs: subs.iter().flat_map(|s| [s.0.as_bytes(), b"\0"].concat()).collect(),
        };
        if n.add(&f).is_err() {
            *new = None;
        }
    }

    /// Subfolders and totals of a folder that did not change since the last scan.
    fn recall(&self, dir: &Path, m: &std::fs::Metadata, sum: &mut Sum, kinds: &mut [u64; 9]) -> Option<Vec<(OsString, u64, std::fs::Metadata)>> {
        let f = self.old.as_ref()?.get(m.dev(), m.ino(), nanos(m.mtime(), m.mtime_nsec()), nanos(m.ctime(), m.ctime_nsec()))?;
        *sum = Sum { bytes: f.bytes, files: f.files, older: f.older, newest: f.newest as i64, used: f.used as i64, idle: f.idle, read: f.read };
        *kinds = f.kinds;
        let holds_mounts = self.mount_parents.contains(dir);
        let mut subs = Vec::new();
        for name in f.subs.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            let path = dir.join(OsStr::from_bytes(name));
            if holds_mounts && self.mounts.contains(&path) {
                continue;
            }
            if let Ok(m) = std::fs::symlink_metadata(&path) && m.is_dir() {
                subs.push((OsStr::from_bytes(name).into(), m.blocks() * 512, m));
            }
        }
        Some(subs)
    }

    /// Totals of `dir`. Inside a `claimed` folder a rule already matched, so nested matches are skipped.
    fn walk(&self, dir: &Path, meta: &std::fs::Metadata, claimed: bool, depth: u32) -> (Sum, Vec<Node>) {
        let mut sum = Sum::default();
        let mut nodes = Vec::new();
        let mut kinds = [0u64; 9];
        let home = !claimed && depth < 4 && self.matcher.homes.iter().any(|h| Path::new(h) == dir);
        let listed = depth < self.detail || home;
        let recalled = if listed { None } else { self.recall(dir, meta, &mut sum, &mut kinds) };
        let known = recalled.is_some();
        let mut subs = recalled.unwrap_or_default();
        // A folder that changed a moment ago may change again with the same time stamp.
        let mut quiet = known || touched(meta) < self.now - 2;
        let mut rd = None;
        if !known {
            rd = std::fs::read_dir(dir).ok();
            if rd.is_none() {
                self.errors.fetch_add(1, Relaxed);
                return (sum, nodes);
            }
        }
        // A mount point is skipped before it is touched: a sleeping network or Windows drive would stall the scan.
        let holds_mounts = self.mount_parents.contains(dir);
        let in_git = dir.components().any(|c| c.as_os_str() == ".git");
        let mut rd = rd.into_iter().flatten().flatten().peekable();
        while rd.peek().is_some() {
            // Asked in the order the disk stores them, a cold disk answers much faster.
            let mut batch: Vec<_> = rd.by_ref().take(1024).collect();
            batch.sort_unstable_by_key(|e| e.ino());
            for e in batch {
                if holds_mounts && self.mounts.contains(&e.path()) {
                    continue;
                }
                let Ok(m) = e.metadata() else { continue };
                let name = e.file_name();
                if m.is_dir() {
                    subs.push((name, m.blocks() * 512, m));
                    continue;
                }
                let mut size = m.blocks() * 512;
                if m.nlink() > 1 && m.is_file() && !self.links.lock().unwrap().insert((m.dev(), m.ino())) {
                    size = 0;
                }
                let at = touched(&m);
                quiet &= size < MB && (m.nlink() == 1 || !m.is_file()) && at < self.now - QUIET;
                let lossy = name.to_string_lossy();
                // `git status` reads these files, also when this program runs it.
                let used = if in_git || lossy.starts_with(".git") { at } else { m.atime() };
                let mut one = self.sum_of(size, 1, at, used);
                if in_git {
                    (one.idle, one.read) = (0, 0);
                }
                sum.add(&one);
                if home && size < MB && self.matcher.check(self.matcher.loose, &dir.join(&name)) {
                    self.hits.lock().unwrap().push(Hit { rule: self.matcher.loose, path: dir.join(&name), sum: one });
                }
                kinds[kind(&lossy)] += size;
                if size >= MB && m.is_file() {
                    let path = dir.join(&name);
                    if !claimed && let Some(rule) = self.matcher.find(&path).filter(|r| size >= r.min) {
                        self.hits.lock().unwrap().push(Hit { rule, path: path.clone(), sum: one });
                    }
                    let mut top = self.top.lock().unwrap();
                    if top.len() < TOP_FILES || top.peek().is_some_and(|x| x.0.0 < size) {
                        top.push(Reverse((size, one.used, path)));
                        if top.len() > TOP_FILES {
                            top.pop();
                        }
                    }
                }
                if size >= self.min_node && (depth < self.detail || self.detail == 0) {
                    nodes.push(Node { name: lossy.into(), sum: one, dir: false, kids: vec![] });
                }
            }
        }
        if quiet && !holds_mounts {
            self.remember(meta, &sum, kinds, &subs);
        }
        self.files.fetch_add(sum.files, Relaxed);
        self.bytes.fetch_add(sum.bytes, Relaxed);
        for (k, v) in self.kinds.iter().zip(kinds) {
            if v > 0 {
                k.fetch_add(v, Relaxed);
            }
        }

        // Build output says nothing about when a project was last used, so its dates stay out.
        let mut outputs: Vec<Hit> = Vec::new();
        let next = AtomicUsize::new(0);
        let work = || {
            let (mut s, mut n, mut out) = (Sum::default(), Vec::new(), Vec::new());
            while let Some((name, own, meta)) = subs.get(next.fetch_add(1, Relaxed)) {
                let path = dir.join(name);
                let rule = if claimed { None } else { self.matcher.find(&path) };
                // Worktrees do not claim: one that must stay can still hold a node_modules that may go.
                let (mut sub, kids) = self.walk(&path, meta, claimed || rule.is_some_and(|r| !r.worktree), depth + 1);
                sub.bytes += own;
                if sub.swept() {
                    sub.used = sub.newest;
                }
                let output = rule.is_some_and(|r| !r.beside.is_empty());
                s.add(&if output { Sum { newest: 0, used: 0, idle: 0, read: 0, ..sub } } else { sub });
                if (sub.bytes >= self.min_node || sub.files >= CROWD) && (depth < self.detail || self.detail == 0) {
                    n.push(Node { name: name.to_string_lossy().into(), sum: sub, dir: true, kids });
                }
                if let Some(rule) = rule.filter(|r| sub.bytes >= r.min) {
                    let hit = Hit { rule, path, sum: sub };
                    if output { out.push(hit) } else { self.hits.lock().unwrap().push(hit) }
                }
            }
            (s, n, out)
        };
        // A helper thread joins only near the top of the tree, where it stays busy for a while.
        let help = depth < 6
            && subs.len() > 1
            && self.spare.try_update(Relaxed, Relaxed, |n| (n > 0).then_some(n - 1)).is_ok();
        let mut parts = Vec::with_capacity(2);
        if help {
            std::thread::scope(|sc| {
                let h = std::thread::Builder::new().stack_size(32 << 20).spawn_scoped(sc, || {
                    let part = work();
                    self.spare.fetch_add(1, Relaxed);
                    part
                });
                parts.push(work());
                parts.extend(h.ok().and_then(|h| h.join().ok()));
            });
        } else {
            parts.push(work());
        }
        for (s, n, out) in parts {
            sum.add(&s);
            nodes.extend(n);
            outputs.extend(out);
        }
        if !outputs.is_empty() {
            let mut hits = self.hits.lock().unwrap();
            for mut h in outputs {
                (h.sum.newest, h.sum.used) = (sum.newest, sum.used);
                hits.push(h);
            }
        }
        (sum, nodes)
    }
}

fn newest_sibling(hits: &[&Hit], path: &Path) -> bool {
    let mine = hits.iter().find(|h| h.path == path).map_or(0, |h| h.sum.newest);
    !hits.iter().any(|h| h.path.parent() == path.parent() && h.path != path && h.sum.newest > mine)
}

fn item(h: &Hit, open: &system::OpenFiles, siblings: &[&Hit]) -> Value {
    let r = h.rule;
    let mut v = json!({"path": h.path.to_string_lossy(), "size": h.sum.bytes, "files": h.sum.files, "last": h.sum.used});
    if r.id == "home-loose" {
        v["changed"] = json!(h.sum.newest);
    }
    if h.sum.swept() {
        v["swept"] = json!(true);
    }
    if r.how == How::Older {
        v["older"] = json!(h.sum.older[..3]);
        return v;
    }
    if r.how == How::Truncate {
        return v;
    }
    if r.keep_newest && newest_sibling(siblings, &h.path) {
        v["blocked"] = json!("newest version, kept");
    } else if let Some(why) = open.blocks(r, &h.path) {
        v["blocked"] = json!(why);
    } else if r.worktree && let Err(why) = system::worktree_is_clean(&h.path) {
        v["blocked"] = json!(why);
    }
    v
}

/// Reads only what changed when a full scan from the last day is there, unless `full` is asked for.
pub fn run(threads: usize, full: bool, emit: impl Fn(&Value) + Sync) {
    let start = Instant::now();
    let matcher = Matcher::load();
    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let used: u64 = disks.iter().map(|d| d.used).sum();
    let cache_path = cache::path();
    let old = if full { None } else { cache::Old::load(&cache_path, (now - DAY) as u64) };
    let full_time = old.as_ref().map_or(now as u64, |o| o.full);
    let mut ctx = Ctx {
        now,
        matcher: &matcher,
        mounts: mounts.iter().map(|m| m.path.clone()).collect(),
        mount_parents: mounts.iter().filter_map(|m| Some(m.path.parent()?.into())).collect(),
        min_node: MB,
        spare: AtomicIsize::new(threads as isize - 1),
        files: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        errors: AtomicU64::new(0),
        links: Mutex::default(),
        hits: Mutex::default(),
        top: Mutex::default(),
        kinds: Default::default(),
        detail: 0,
        old,
        new: Mutex::new(cache::New::create(&cache_path, full_time).ok()),
    };
    let quick = ctx.old.is_some();
    let mut trees = Vec::new();
    let mut total = Sum::default();
    for d in &disks {
        ctx.min_node = (d.used / 10_000).max(MB);
        let done = AtomicBool::new(false);
        let ctx = &ctx;
        let (sum, kids) = std::thread::scope(|s| {
            let ticker = s.spawn(|| {
                while !done.load(Relaxed) {
                    emit(&json!({"t": "progress", "files": ctx.files.load(Relaxed), "bytes": ctx.bytes.load(Relaxed), "used": used}));
                    std::thread::park_timeout(Duration::from_millis(500));
                }
            });
            let r = std::thread::Builder::new()
                .stack_size(32 << 20)
                .spawn_scoped(s, || Some(ctx.walk(&d.mount, &std::fs::symlink_metadata(&d.mount).ok()?, false, 0)))
                .ok()
                .and_then(|h| h.join().ok()?)
                .unwrap_or_default();
            done.store(true, Relaxed);
            ticker.thread().unpark();
            r
        });
        total.add(&sum);
        trees.push(Node { name: d.mount.to_string_lossy().into(), sum, dir: true, kids }.json());
    }
    if let Some(n) = ctx.new.lock().unwrap().take() {
        let _ = n.finish();
    }
    emit(&json!({"t": "progress", "phase": "Checking what is in use", "files": ctx.files.load(Relaxed), "bytes": ctx.bytes.load(Relaxed), "used": used}));

    let open = system::OpenFiles::load();
    let hits = ctx.hits.into_inner().unwrap();
    let mut groups = Vec::new();
    let mut free_worktrees: Vec<PathBuf> = Vec::new();
    // Worktree rules come first in the table, so nested matches can be dropped below.
    for rule in RULES {
        let mut mine: Vec<&Hit> = hits.iter().filter(|h| std::ptr::eq(h.rule, rule)).collect();
        if rule.how == How::Command {
            if let Some(v) = system::probe(rule.id) {
                groups.push(group(rule, vec![v]));
            }
            continue;
        }
        mine.sort_by_key(|h| Reverse(h.sum.bytes));
        let items: Vec<Value> = mine
            .iter()
            .take(if rule.id == "home-loose" { MAX_LOOSE } else { MAX_ITEMS })
            .filter_map(|h| {
                if free_worktrees.iter().any(|w| h.path.starts_with(w)) {
                    return None;
                }
                let v = item(h, &open, &mine);
                if rule.worktree && v.get("blocked").is_none() {
                    free_worktrees.push(h.path.clone());
                }
                Some(v)
            })
            .collect();
        if !items.is_empty() {
            groups.push(group(rule, items));
        }
    }
    let mut top: Vec<_> = ctx.top.into_inner().unwrap().into_vec();
    top.sort();
    let top: Vec<Value> = top.iter().map(|Reverse((s, m, p))| json!({"path": p.to_string_lossy(), "size": s, "last": m})).collect();
    let kinds: Vec<Value> = KINDS.iter().zip(&ctx.kinds).map(|(k, v)| json!({"name": k, "size": v.load(Relaxed)})).collect();
    let disks = system::disks(&mounts);
    emit(&json!({
        "t": "result",
        "host": system::hostname(),
        "os": system::os_name(),
        "wsl": system::is_wsl(),
        "root": unsafe { libc::geteuid() } == 0,
        "time": now,
        "quick": quick,
        "tracks_use": system::tracks_use(&mounts),
        "ms": start.elapsed().as_millis() as u64,
        "files": total.files,
        "unreadable": ctx.errors.load(Relaxed),
        "disks": disks,
        "ages": {"total": total.bytes, "older": total.older},
        "kinds": kinds,
        "groups": groups,
        "top": top,
        "ghosts": open.ghosts,
        "trees": trees,
    }));
}

/// Most entries shown per folder in a close look. The rest is summed up by the page.
const MAX_KIDS: usize = 300;
const MAX_KIDS_BELOW: usize = 40;

/// A close look at one folder: everything in it and one level further down, whatever its size.
pub fn folder(threads: usize, path: &Path, emit: impl Fn(&Value) + Sync) -> Result<(), String> {
    let plain = path.is_absolute() && std::fs::canonicalize(path).is_ok_and(|p| p == path);
    let meta = std::fs::symlink_metadata(path).ok().filter(|m| plain && m.is_dir()).ok_or("This folder is not there any more.")?;
    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    // Windows drives, network folders and /proc are no disks of this server.
    let on = mounts.iter().filter(|m| path.starts_with(&m.path)).max_by_key(|m| m.path.components().count());
    if !on.is_some_and(|m| disks.iter().any(|d| d.mount == m.path)) {
        return Err("This folder is not on a disk of this server.".into());
    }
    let start = Instant::now();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let matcher = Matcher::new(vec![]);
    let ctx = Ctx {
        now,
        matcher: &matcher,
        mounts: mounts.iter().map(|m| m.path.clone()).collect(),
        mount_parents: mounts.iter().filter_map(|m| Some(m.path.parent()?.into())).collect(),
        min_node: 1,
        spare: AtomicIsize::new(threads as isize - 1),
        files: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        errors: AtomicU64::new(0),
        links: Mutex::default(),
        hits: Mutex::default(),
        top: Mutex::default(),
        kinds: Default::default(),
        detail: 2,
        old: cache::Old::load(&cache::path(), (now - DAY) as u64),
        new: Mutex::default(),
    };
    // A deep tree needs more stack than the main thread has.
    let (sum, mut kids) = std::thread::scope(|s| {
        let walk = std::thread::Builder::new().stack_size(32 << 20).spawn_scoped(s, || ctx.walk(path, &meta, true, 0));
        walk.ok().and_then(|h| h.join().ok())
    })
    .ok_or("The folder could not be read.")?;
    let largest = |v: &mut Vec<Node>, n: usize| {
        v.sort_by_key(|k| Reverse(k.sum.files));
        let more = v.split_off(n.min(v.len()));
        v.extend(more.into_iter().filter(|k| k.sum.bytes >= MB));
        v.sort_by_key(|k| Reverse(k.sum.bytes));
        v.truncate(2 * n);
    };
    largest(&mut kids, MAX_KIDS);
    kids.iter_mut().for_each(|k| largest(&mut k.kids, MAX_KIDS_BELOW));
    let mut top = ctx.top.into_inner().unwrap().into_vec();
    top.sort();
    let top: Vec<Value> = top.iter().take(20).map(|Reverse((s, m, p))| json!({"path": p.to_string_lossy(), "size": s, "last": m})).collect();
    let kinds: Vec<Value> = KINDS.iter().zip(&ctx.kinds).map(|(k, v)| json!({"name": k, "size": v.load(Relaxed)})).collect();
    emit(&json!({
        "t": "folder",
        "path": path.to_string_lossy(),
        "time": now,
        "ms": start.elapsed().as_millis() as u64,
        "unreadable": ctx.errors.load(Relaxed),
        "ages": {"total": sum.bytes, "older": sum.older},
        "kinds": kinds,
        "top": top,
        "node": Node { name: path.file_name().map_or("/".into(), |n| n.to_string_lossy().into()), sum, dir: true, kids }.json(),
    }));
    Ok(())
}

fn group(r: &Rule, items: Vec<Value>) -> Value {
    json!({"id": r.id, "cat": r.cat, "title": r.title, "why": r.why, "safe": r.safe, "how": r.how.name(), "items": items})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn walk_counts_links_once_and_finds_project_output() {
        let root = std::env::temp_dir().join(format!("diskbroom-scan-{}", std::process::id()));
        let app = root.join("work/app");
        fs::create_dir_all(app.join("node_modules/x/node_modules")).unwrap();
        fs::write(app.join("package-lock.json"), "{}").unwrap();
        for f in ["shot.png", ".profile"] {
            fs::write(root.join(f), "x").unwrap();
        }
        fs::write(app.join("node_modules/x/big"), vec![1u8; 2 << 20]).unwrap();
        fs::hard_link(app.join("node_modules/x/big"), app.join("node_modules/x/same")).unwrap();
        let matcher = Matcher::new(vec![root.to_str().unwrap().into()]);
        let ctx = Ctx {
            now: i64::MAX / 2,
            matcher: &matcher,
            mounts: HashSet::from([app.join("mounted")]),
            mount_parents: HashSet::from([app.clone()]),
            min_node: MB,
            spare: AtomicIsize::new(3),
            files: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            links: Mutex::default(),
            hits: Mutex::default(),
            top: Mutex::default(),
            kinds: Default::default(),
            detail: 0,
            old: None,
            new: Mutex::default(),
        };
        fs::create_dir(app.join("mounted")).unwrap();
        fs::write(app.join("mounted/huge"), vec![1u8; 5 << 20]).unwrap();
        let (sum, nodes) = ctx.walk(&root, &fs::metadata(&root).unwrap(), false, 0);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(sum.files, 5);
        assert!(sum.bytes >= 2 << 20 && sum.bytes < 3 << 20, "{}", sum.bytes);
        assert!(sum.older[3] >= 2 << 20);
        let hits = ctx.hits.into_inner().unwrap();
        let found: Vec<_> = hits.iter().map(|h| (h.rule.id, h.path.file_name().unwrap().to_str().unwrap())).collect();
        assert_eq!(found, [("home-loose", "shot.png"), ("dev-node-modules", "node_modules")]);
        assert_eq!(&*nodes[0].name, "work");
        assert_eq!(ctx.spare.load(Relaxed), 3);
    }

    #[test]
    fn a_quick_walk_gives_the_same_totals_and_sees_changes() {
        let root = std::env::temp_dir().join(format!("diskbroom-quick-{}", std::process::id()));
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/one.rs"), vec![1u8; 9000]).unwrap();
        fs::write(root.join("a/b/two.log"), vec![1u8; 5000]).unwrap();
        fs::write(root.join("big"), vec![1u8; 2 << 20]).unwrap();
        let (cache_path, matcher) = (root.join("cache/folders"), Matcher::new(vec![]));
        // Ten days from now, so everything here counts as quiet.
        let now = fs::metadata(&root).unwrap().mtime() + 10 * DAY;
        let go = || {
            let old = cache::Old::load(&cache_path, 0);
            let ctx = Ctx {
                now,
                matcher: &matcher,
                mounts: HashSet::from([root.join("cache")]),
                mount_parents: HashSet::from([root.clone()]),
                min_node: MB,
                spare: AtomicIsize::new(0),
                files: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                errors: AtomicU64::new(0),
                links: Mutex::default(),
                hits: Mutex::default(),
                top: Mutex::default(),
                kinds: Default::default(),
                detail: 0,
                old,
                new: Mutex::new(cache::New::create(&cache_path, 1).ok()),
            };
            let (s, _) = ctx.walk(&root, &fs::metadata(&root).unwrap(), false, 0);
            ctx.new.lock().unwrap().take().unwrap().finish().unwrap();
            (s.bytes, s.files, s.older, s.newest, s.used, ctx.kinds.map(|k| k.into_inner()))
        };
        let first = go();
        assert_eq!(first.1, 3);
        let m = fs::metadata(root.join("a/b")).unwrap();
        let at = |s, n| nanos(s, n);
        let old = cache::Old::load(&cache_path, 0).unwrap();
        assert_eq!(old.get(m.dev(), m.ino(), at(m.mtime(), m.mtime_nsec()), at(m.ctime(), m.ctime_nsec())).unwrap().files, 1);
        assert_eq!(go(), first);
        fs::write(root.join("a/b/three"), "x").unwrap();
        assert_eq!(go().1, 4);
        fs::remove_dir_all(root.join("a/b")).unwrap();
        assert_eq!(go().1, 2);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_backup_run_is_not_use() {
        let files = |idle, read| Sum { idle, read, ..Default::default() };
        assert!(files(28_000, 28_000).swept() && files(100, 95).swept());
        assert!(!files(10_000, 2_200).swept() && !files(1, 1).swept());
    }

    #[test]
    fn a_close_look_lists_small_things_two_levels_deep() {
        // Not in the temp folder, which can be a memory disk.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/look-{}", std::process::id()));
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::write(root.join("a/b/c/deep"), vec![1u8; 9000]).unwrap();
        fs::write(root.join("small"), "x").unwrap();
        let out = Mutex::new(Value::Null);
        let r = folder(2, &root, |v| *out.lock().unwrap() = v.clone());
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        let bad = [root.join("link"), root.join("gone"), "/proc".into(), "a".into()].map(|p| folder(1, &p, |_| ()).is_err());
        fs::remove_dir_all(&root).unwrap();
        r.unwrap();
        let v = out.into_inner().unwrap();
        assert_eq!(v["node"]["f"], 2);
        assert_eq!((&v["node"]["c"][0]["n"], &v["node"]["c"][1]["n"]), (&json!("a"), &json!("small")));
        assert_eq!(v["node"]["c"][0]["c"][0]["n"], "b");
        assert_eq!(v["node"]["c"][0]["c"][0]["c"], json!([]));
        assert_eq!(bad, [true; 4]);
    }
}
