//! Walks a disk once and collects everything the UI shows. Low memory: files are never kept, only totals.

use crate::rules::{How, Matcher, RULES, Rule};
use crate::system;
use serde_json::{Value, json};
use std::collections::{BinaryHeap, HashSet};
use std::cmp::Reverse;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

const DAY: i64 = 86400;
/// Age steps in days. A total exists for "older than" each of them.
pub const AGES: [i64; 4] = [7, 30, 90, 365];
const MB: u64 = 1 << 20;
const TOP_FILES: usize = 200;
const MAX_ITEMS: usize = 300;
pub const KINDS: [&str; 9] = ["Video & audio", "Images", "Archives", "Databases", "Logs", "Code & text", "Programs & libraries", "AI models", "Other"];

#[derive(Clone, Copy, Default)]
struct Sum {
    bytes: u64,
    files: u64,
    older: [u64; 4],
    newest: i64,
}

impl Sum {
    fn add(&mut self, o: &Sum) {
        self.bytes += o.bytes;
        self.files += o.files;
        for i in 0..4 {
            self.older[i] += o.older[i];
        }
        self.newest = self.newest.max(o.newest);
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
    fn sum_of(&self, bytes: u64, files: u64, at: i64) -> Sum {
        let age = self.now - at;
        let mut older = [0; 4];
        for (o, d) in older.iter_mut().zip(AGES) {
            if age > d * DAY {
                *o = bytes;
            }
        }
        // Files dated in the future would hide how old a folder is.
        Sum { bytes, files, older, newest: at.min(self.now) }
    }

    /// Totals of `dir`. Inside a `claimed` folder a rule already matched, so nested matches are skipped.
    fn walk(&self, dir: &Path, claimed: bool, depth: u32) -> (Sum, Vec<Node>) {
        let mut sum = Sum::default();
        let mut nodes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            self.errors.fetch_add(1, Relaxed);
            return (sum, nodes);
        };
        let mut subs = Vec::new();
        let mut kinds = [0u64; 9];
        // A mount point is skipped before it is touched: a sleeping network or Windows drive would stall the scan.
        let holds_mounts = self.mount_parents.contains(dir);
        for e in rd.flatten() {
            if holds_mounts && self.mounts.contains(&e.path()) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            let name = e.file_name();
            if m.is_dir() {
                subs.push((name, m.blocks() * 512));
                continue;
            }
            let mut size = m.blocks() * 512;
            if m.nlink() > 1 && m.is_file() && !self.links.lock().unwrap().insert((m.dev(), m.ino())) {
                size = 0;
            }
            let at = touched(&m);
            let one = self.sum_of(size, 1, at);
            sum.add(&one);
            let lossy = name.to_string_lossy();
            kinds[kind(&lossy)] += size;
            if size >= MB && m.is_file() {
                let path = dir.join(&name);
                if !claimed && let Some(rule) = self.matcher.find(&path).filter(|r| size >= r.min) {
                    self.hits.lock().unwrap().push(Hit { rule, path: path.clone(), sum: one });
                }
                let mut top = self.top.lock().unwrap();
                if top.len() < TOP_FILES || top.peek().is_some_and(|x| x.0.0 < size) {
                    top.push(Reverse((size, at, path)));
                    if top.len() > TOP_FILES {
                        top.pop();
                    }
                }
            }
            if size >= self.min_node {
                nodes.push(Node { name: lossy.into(), sum: one, dir: false, kids: vec![] });
            }
        }
        self.files.fetch_add(sum.files, Relaxed);
        self.bytes.fetch_add(sum.bytes, Relaxed);
        for (k, v) in self.kinds.iter().zip(kinds) {
            if v > 0 {
                k.fetch_add(v, Relaxed);
            }
        }

        // Build output says nothing about when a project was last used, so its dates stay out of `newest`.
        let mut outputs: Vec<Hit> = Vec::new();
        let next = AtomicUsize::new(0);
        let work = || {
            let (mut s, mut n, mut out) = (Sum::default(), Vec::new(), Vec::new());
            while let Some((name, own)) = subs.get(next.fetch_add(1, Relaxed)) {
                let path = dir.join(name);
                let rule = if claimed { None } else { self.matcher.find(&path) };
                // Worktrees do not claim: one that must stay can still hold a node_modules that may go.
                let (mut sub, kids) = self.walk(&path, claimed || rule.is_some_and(|r| !r.worktree), depth + 1);
                sub.bytes += own;
                let output = rule.is_some_and(|r| !r.beside.is_empty());
                s.add(&if output { Sum { newest: 0, ..sub } } else { sub });
                if sub.bytes >= self.min_node {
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
                h.sum.newest = sum.newest;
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
    let mut v = json!({"path": h.path.to_string_lossy(), "size": h.sum.bytes, "files": h.sum.files, "last": h.sum.newest});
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

pub fn run(threads: usize, emit: impl Fn(&Value) + Sync) {
    let start = Instant::now();
    let matcher = Matcher::load();
    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let used: u64 = disks.iter().map(|d| d.used).sum();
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
    };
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
                .spawn_scoped(s, || ctx.walk(&d.mount, false, 0))
                .map(|h| h.join().unwrap_or_default())
                .unwrap_or_default();
            done.store(true, Relaxed);
            ticker.thread().unpark();
            r
        });
        total.add(&sum);
        trees.push(Node { name: d.mount.to_string_lossy().into(), sum, dir: true, kids }.json());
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
            .take(MAX_ITEMS)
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
        fs::write(app.join("node_modules/x/big"), vec![1u8; 2 << 20]).unwrap();
        fs::hard_link(app.join("node_modules/x/big"), app.join("node_modules/x/same")).unwrap();
        let matcher = Matcher { homes: vec![root.to_str().unwrap().into()] };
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
        };
        fs::create_dir(app.join("mounted")).unwrap();
        fs::write(app.join("mounted/huge"), vec![1u8; 5 << 20]).unwrap();
        let (sum, nodes) = ctx.walk(&root, false, 0);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(sum.files, 3);
        assert!(sum.bytes >= 2 << 20 && sum.bytes < 3 << 20, "{}", sum.bytes);
        assert!(sum.older[3] >= 2 << 20);
        let hits = ctx.hits.into_inner().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule.id, "dev-node-modules");
        assert_eq!(&*nodes[0].name, "work");
        assert_eq!(ctx.spare.load(Relaxed), 3);
    }
}
