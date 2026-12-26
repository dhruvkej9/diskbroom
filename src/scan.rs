//! Walks a disk once and collects everything the UI shows. Low memory: files are never kept, only totals.
//! Uses raw Linux openat/getdents64/fstatat syscalls, mmap folder cache, and optional fanotify dirty tracking.

use crate::cache::{self, Folder, FolderRef, Link, Live, Sub};
use crate::ids::{Hash, IdMap, IdSet, Links};
use crate::pool;
use crate::rules::{How, Matcher, RULES, Rule};
use crate::system::{self, Disk};
use crate::watch;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ffi::{CString, OsStr, OsString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

const DAY: i64 = 86400;
/// Age steps in days. A total exists for "older than" each of them.
pub const AGES: [i64; 4] = [7, 30, 90, 365];
const MB: u64 = 1 << 20;
/// A file written to since then may still be growing.
const QUIET: i64 = 2 * DAY;
const TOP_FILES: usize = 200;
const MAX_ITEMS: usize = 300;
const MAX_LOOSE: usize = 2000;
/// A folder with this many files is shown however small it is.
const CROWD: u64 = 3000;
/// Changes that are not worth writing the saved data again for.
const FEW: usize = 2000;
/// Folders below this level are only counted. JSON readers stop at 128 levels and a folder takes two.
const DEEPEST: u32 = 48;
/// How many files in a row can share one wait for their blocks.
const RETRY_BATCH: usize = 512;
/// Buffer size for getdents64 per worker thread.
const DENT_BUF: usize = 64 << 10;
/// A path can hold 2,000 nested folders. Only the part that is used takes memory.
const STACK: usize = 64 << 20;
pub const KINDS: [&str; 9] = ["Video & audio", "Images", "Archives", "Databases", "Logs", "Code & text", "Programs & libraries", "AI models", "Other"];

#[derive(Clone, Copy)]
struct Stat {
    dev: u64,
    ino: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
    atime: i64,
    blocks: u64,
    nlink: u64,
    mode: u32,
    size: u64,
}

impl Stat {
    fn from_live(dev: u64, l: &Live) -> Self {
        Self { dev, ino: l.ino, mtime: l.mtime, mtime_nsec: 0, ctime: l.ctime, ctime_nsec: 0, atime: l.atime, blocks: l.blocks, nlink: l.nlink, mode: l.mode, size: l.blocks * 512 }
    }

    // The link count is 32 bits wide on arm64 and 64 on x86_64.
    #[allow(clippy::unnecessary_cast)]
    #[inline]
    fn from_libc(st: &libc::stat) -> Self {
        Self {
            dev: st.st_dev,
            ino: st.st_ino,
            mtime: st.st_mtime,
            mtime_nsec: st.st_mtime_nsec,
            ctime: st.st_ctime,
            ctime_nsec: st.st_ctime_nsec,
            atime: st.st_atime,
            blocks: st.st_blocks.max(0) as u64,
            nlink: st.st_nlink as u64,
            mode: st.st_mode,
            size: st.st_size.max(0) as u64,
        }
    }

    #[inline]
    fn is_dir(&self) -> bool {
        (self.mode & libc::S_IFMT) == libc::S_IFDIR
    }

    #[inline]
    fn is_file(&self) -> bool {
        (self.mode & libc::S_IFMT) == libc::S_IFREG
    }

    /// A file with more names than this one.
    #[inline]
    fn is_linked(&self) -> bool {
        self.nlink > 1 && self.is_file()
    }

    #[inline]
    fn touched(&self) -> i64 {
        self.mtime.max(self.ctime)
    }

    #[inline]
    fn own_bytes(&self) -> u64 {
        self.blocks * 512
    }
}

#[inline]
fn lstat_raw(cptr: *const libc::c_char) -> Option<Stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::lstat(cptr, &mut st) };
    (r == 0).then(|| Stat::from_libc(&st))
}

#[inline]
fn lstat_path(path: &Path) -> Option<Stat> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() < 512 && !bytes.contains(&0) {
        let mut buf = [0u8; 512];
        buf[..bytes.len()].copy_from_slice(bytes);
        return lstat_raw(buf.as_ptr().cast());
    }
    let cpath = CString::new(bytes).ok()?;
    lstat_raw(cpath.as_ptr())
}

#[inline]
fn lstat_join(dir: &Path, name: &[u8]) -> Option<Stat> {
    let db = dir.as_os_str().as_bytes();
    let sep = usize::from(!db.ends_with(b"/"));
    let total = db.len() + sep + name.len();
    if total < 512 && !db.contains(&0) && !name.contains(&0) {
        let mut buf = [0u8; 512];
        buf[..db.len()].copy_from_slice(db);
        if sep == 1 {
            buf[db.len()] = b'/';
        }
        buf[db.len() + sep..total].copy_from_slice(name);
        return lstat_raw(buf.as_ptr().cast());
    }
    lstat_path(&dir.join(OsStr::from_bytes(name)))
}

#[inline]
fn fstatat_raw(dirfd: libc::c_int, name_ptr: *const libc::c_char) -> Option<Stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::fstatat(dirfd, name_ptr, &mut st, libc::AT_SYMLINK_NOFOLLOW) };
    (r == 0).then(|| Stat::from_libc(&st))
}

fn open_dir(dir: &Path) -> std::io::Result<OwnedFd> {
    system::quiet_open(&CString::new(dir.as_os_str().as_bytes())?, libc::O_DIRECTORY | libc::O_NOFOLLOW)
}

/// Where in the tree a file lies.
#[derive(Clone, Copy)]
struct Place {
    /// A rule matched here or further up, so nested matches are skipped.
    claimed: bool,
    home: bool,
    in_git: bool,
    depth: u32,
    /// The path is the one this folder had when the cache was written.
    same: bool,
    /// `Stirred::paths` may name something in here.
    reached: bool,
}

impl Place {
    fn top(claimed: bool, in_git: bool) -> Self {
        Self { claimed, home: false, in_git, depth: 0, same: true, reached: true }
    }

    fn bits(self) -> u64 {
        u64::from(self.in_git) | u64::from(self.claimed) << 1
    }
}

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

impl From<&Folder> for Sum {
    fn from(f: &Folder) -> Self {
        Sum {
            bytes: f.bytes,
            files: f.files,
            older: f.older,
            newest: f.newest as i64,
            used: f.used as i64,
            idle: f.idle,
            read: f.read,
        }
    }
}

impl From<&FolderRef<'_>> for Sum {
    fn from(f: &FolderRef<'_>) -> Self {
        Sum {
            bytes: f.bytes,
            files: f.files,
            older: f.older,
            newest: f.newest as i64,
            used: f.used as i64,
            idle: f.idle,
            read: f.read,
        }
    }
}

impl Sum {
    #[inline]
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
    #[inline]
    fn swept(&self) -> bool {
        self.idle >= 20 && self.read * 10 >= self.idle * 9
    }
}

/// The part of a `Sum` that is shown. A scan keeps thousands of nodes, so they are small.
#[derive(Clone, Copy)]
struct Shown {
    bytes: u64,
    files: u64,
    newest: i64,
    /// None when the dates say nothing about use.
    used: Option<i64>,
    /// How many of the `AGES` more than half of the bytes have passed.
    age: u8,
}

impl From<Sum> for Shown {
    fn from(s: Sum) -> Self {
        let age = s.older.iter().filter(|o| **o * 2 > s.bytes).count() as u8;
        Self { bytes: s.bytes, files: s.files, newest: s.newest, used: (!s.swept()).then_some(s.used), age }
    }
}

struct Node {
    name: Box<str>,
    sum: Shown,
    dir: bool,
    kids: Vec<Node>,
}

impl Node {
    fn sort_kids(&mut self) {
        self.kids.sort_unstable_by(by_size);
        for k in &mut self.kids {
            if k.dir {
                k.sort_kids();
            }
        }
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = 4 + usize::from(self.sum.used.is_some()) + if self.dir { 2 } else { 0 };
        let mut map = serializer.serialize_map(Some(len))?;
        map.serialize_entry("n", &*self.name)?;
        map.serialize_entry("s", &self.sum.bytes)?;
        map.serialize_entry("m", &self.sum.newest)?;
        map.serialize_entry("a", &self.sum.age)?;
        if let Some(used) = self.sum.used {
            map.serialize_entry("u", &used)?;
        }
        if self.dir {
            map.serialize_entry("f", &self.sum.files)?;
            map.serialize_entry("c", &self.kids)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct AgesOut {
    total: u64,
    older: [u64; 4],
}

#[derive(Serialize)]
struct KindOut {
    name: &'static str,
    size: u64,
}

#[derive(Serialize)]
struct TopOut {
    path: String,
    size: u64,
    last: i64,
}

#[derive(Serialize)]
pub struct ProgressOut<'a> {
    t: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'a str>,
    files: u64,
    bytes: u64,
    used: u64,
}

#[derive(Serialize)]
pub struct ResultOut {
    t: &'static str,
    host: String,
    os: String,
    wsl: bool,
    root: bool,
    time: i64,
    quick: bool,
    /// Why everything was read, when it was not a quick scan.
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
    /// Folders that were read once more, because a file in them changed under another name.
    #[serde(skip_serializing_if = "is_zero")]
    again: usize,
    tracks_use: bool,
    ms: u64,
    files: u64,
    unreadable: u64,
    /// Disks this user may not read from the top. Only their own home was read there, if it lies on them.
    closed: Vec<PathBuf>,
    disks: Vec<Disk>,
    ages: AgesOut,
    kinds: Vec<KindOut>,
    groups: Vec<Value>,
    top: Vec<TopOut>,
    ghosts: Vec<Value>,
    trees: Vec<Node>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Serialize)]
pub struct FolderOut {
    t: &'static str,
    path: String,
    time: i64,
    ms: u64,
    unreadable: u64,
    ages: AgesOut,
    kinds: Vec<KindOut>,
    top: Vec<TopOut>,
    node: Node,
}

/// Output messages emitted during scans; serialized directly without building an intermediate JSON DOM.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Out<'a> {
    Progress(ProgressOut<'a>),
    Result(ResultOut),
    Folder(FolderOut),
}

struct Hit {
    rule: &'static Rule,
    path: PathBuf,
    dir: bool,
    sum: Sum,
}

/// Keep only the identity and timestamps needed after enumerating a directory.
/// A wide tree can have thousands of these records waiting for recursion.
#[derive(Clone, Copy)]
struct DirMeta {
    dev: u64,
    ino: u64,
    mtime: u64,
    ctime: u64,
    touched: i64,
}

impl From<Stat> for DirMeta {
    fn from(m: Stat) -> Self {
        Self { dev: m.dev, ino: m.ino, mtime: nanos(m.mtime, m.mtime_nsec), ctime: nanos(m.ctime, m.ctime_nsec), touched: m.touched() }
    }
}

struct SubEntry {
    name: OsString,
    ino: u64,
    own: u64,
    meta: Option<DirMeta>,
    /// It had this name when the cache was written.
    same: bool,
}

impl SubEntry {
    /// `dev` is the disk of the folder around it.
    fn saved(&self, dev: u64) -> Sub {
        Sub { ino: if self.meta.is_some_and(|c| c.dev != dev) { 0 } else { self.ino }, own: self.own, name: self.name.as_bytes().to_vec() }
    }
}

/// Largest first. Names decide between equals, so the same folder always gives the same list.
fn by_size(a: &Node, b: &Node) -> Ordering {
    b.sum.bytes.cmp(&a.sum.bytes).then_with(|| a.name.cmp(&b.name))
}

/// The nodes of one folder that can still be shown. Without a limit that is all of them.
///
/// A close look shows the `limit` nodes with the most files, plus everything from 1 MB on, and of those the
/// `2 * limit` largest. A folder can hold millions of files, so the others are dropped on the way.
struct Best {
    limit: usize,
    /// The first `full` are the best so far, the worst of them last. New ones follow.
    list: Vec<Node>,
    full: usize,
    /// From 1 MB on, but with too few files for `list`.
    large: Vec<Node>,
    /// When non-zero, `large[large_full - 1]` is the worst of the kept `2 * limit` large nodes.
    large_full: usize,
}

impl Best {
    fn new(limit: usize) -> Self {
        Self { limit, list: Vec::new(), full: 0, large: Vec::new(), large_full: 0 }
    }

    /// Among nodes with as many files, those below 1 MB come first: the larger ones are shown anyway.
    fn rank(bytes: u64, files: u64, name: &[u8]) -> (Reverse<u64>, bool, Reverse<u64>, &[u8]) {
        (Reverse(files), bytes >= MB, Reverse(bytes), name)
    }

    fn rank_of(node: &Node) -> (Reverse<u64>, bool, Reverse<u64>, &[u8]) {
        Self::rank(node.sum.bytes, node.sum.files, node.name.as_bytes())
    }

    /// False when the node cannot be shown any more. Most files end here, before any memory is taken for them.
    #[inline]
    fn wants(&self, bytes: u64, files: u64, name: &[u8]) -> bool {
        if self.full == 0 {
            return true;
        }
        if Self::rank(bytes, files, name) < Self::rank_of(&self.list[self.full - 1]) {
            return true;
        }
        if bytes < MB {
            return false;
        }
        if self.large_full == 0 {
            return true;
        }
        let worst = &self.large[self.large_full - 1];
        (Reverse(bytes), name) < (Reverse(worst.sum.bytes), worst.name.as_bytes())
    }

    #[inline]
    fn push(&mut self, node: Node) {
        self.list.push(node);
        if self.list.len() >= self.limit.saturating_add(self.limit / 4) {
            self.trim();
        }
    }

    fn trim(&mut self) {
        let n = self.limit;
        if self.list.len() <= n {
            return;
        }
        self.list.select_nth_unstable_by(n - 1, |a, b| Self::rank_of(a).cmp(&Self::rank_of(b)));
        self.full = n;
        self.large.extend(self.list.drain(n..).filter(|k| k.sum.bytes >= MB));
        if self.large.len() >= 2 * n {
            self.large.select_nth_unstable_by(2 * n - 1, by_size);
            self.large.truncate(2 * n);
            self.large_full = 2 * n;
        }
    }

    /// The same nodes stay as if all of them had been pushed into one list.
    fn merge(&mut self, other: Best) {
        for node in other.list.into_iter().chain(other.large) {
            self.push(node);
        }
    }

    fn finish(mut self) -> Vec<Node> {
        if self.limit != usize::MAX {
            self.trim();
            self.list.append(&mut self.large);
            self.list.sort_unstable_by(by_size);
            self.list.truncate(2 * self.limit);
            self.list.shrink_to_fit();
        }
        self.list
    }
}

struct Worker {
    /// Sizes per kind, and progress not reported yet.
    kinds: [u64; 9],
    seen: (u64, u64),
    dent_buf: Vec<u8>,
    entries: Vec<(u64, usize, usize)>,
    retry_buf: Vec<Option<Stat>>,
    hits: Vec<Hit>,
    top: BinaryHeap<Reverse<(u64, i64, PathBuf)>>,
}

impl Worker {
    fn new() -> Self {
        Self {
            kinds: [0; 9],
            seen: (0, 0),
            dent_buf: Vec::new(),
            entries: Vec::new(),
            retry_buf: Vec::new(),
            hits: Vec::new(),
            top: BinaryHeap::new(),
        }
    }

    #[inline]
    fn record_top(&mut self, size: u64, used: i64, path: PathBuf) {
        if self.top.len() < TOP_FILES || self.top.peek().is_some_and(|x| x.0.0 < size) {
            self.top.push(Reverse((size, used, path)));
            if self.top.len() > TOP_FILES {
                self.top.pop();
            }
        }
    }

    fn merge(&mut self, other: Worker) {
        self.hits.extend(other.hits);
        for (a, b) in self.kinds.iter_mut().zip(other.kinds) {
            *a += b;
        }
        for Reverse((s, u, p)) in other.top {
            self.record_top(s, u, p);
        }
    }
}

/// Work that more threads can join.
trait Boss: Sync {
    /// Starts one helper where work is left, if possible high up in the tree: large pieces need few threads.
    fn call(&self) -> bool;
}

struct Team<'s, 'e, T, R, L> {
    ctx: &'e Ctx<'e>,
    scope: &'s std::thread::Scope<'s, 'e>,
    up: Option<&'e dyn Boss>,
    run: &'e R,
    left: &'e L,
    /// Helpers that were started and have not taken anything yet.
    coming: &'e AtomicUsize,
    done: &'e Mutex<Vec<(T, Worker)>>,
}

impl<T: Send, R: Fn(&mut Worker, Option<&dyn Boss>) -> T + Sync, L: Fn() -> usize + Sync> Boss for Team<'_, '_, T, R, L> {
    fn call(&self) -> bool {
        if self.up.is_some_and(Boss::call) {
            return true;
        }
        if (self.left)() <= self.coming.load(Relaxed) || self.ctx.spare.try_update(Relaxed, Relaxed, |n| (n > 0).then_some(n - 1)).is_err() {
            return false;
        }
        self.coming.fetch_add(1, Relaxed);
        let Self { ctx, scope, up, run, left, coming, done } = *self;
        let help = move || {
            coming.fetch_sub(1, Relaxed);
            let mut w = Worker::new();
            let part = run(&mut w, Some(&Team { ctx, scope, up, run, left, coming, done }));
            ctx.report(&mut w);
            // It can wait long for the others, and nobody needs its buffers any more.
            (w.dent_buf, w.entries) = (vec![], vec![]);
            done.lock().unwrap().push((part, w));
            ctx.spare.fetch_add(1, Relaxed);
            pool::leave();
        };
        let started = std::thread::Builder::new().stack_size(STACK).spawn_scoped(scope, help).is_ok();
        if !started {
            coming.fetch_sub(1, Relaxed);
            ctx.spare.fetch_add(1, Relaxed);
        }
        started
    }
}

/// What a folder with all its subfolders needs, so that the next scan can take it as one.
#[derive(Default)]
struct Whole {
    /// Files with several names. Which of the names counts is only known during a scan.
    links: Vec<Link>,
    /// What those files added to the totals in this scan.
    linked: Sum,
    /// Without `linked`.
    kinds: [u64; 9],
    /// The most bytes a folder inside can have, if all its links count there. It must stay too small to be listed.
    largest: u64,
    /// There are subfolders. Without any there is nothing to save.
    deep: bool,
}

/// A folder with more links than this is walked as usual.
const MAX_LINKS: usize = 4096;

impl Whole {
    /// `counted` is what the file added to the totals: nothing if it was met before under another name.
    fn link(&mut self, name: &[u8], m: &Stat, counted: Sum) {
        let kind = kind(name);
        self.kinds[kind] += counted.bytes;
        self.linked.add(&counted);
        // Fits: these files are below 1 MB.
        self.links.push(Link { ino: m.ino, touched: m.touched().clamp(0, u32::MAX.into()) as u32, blocks: m.blocks as u16, kind: kind as u16 });
    }

    fn join(&mut self, mut other: Whole) {
        self.links.append(&mut other.links);
        self.linked.add(&other.linked);
        self.kinds = std::array::from_fn(|i| self.kinds[i] + other.kinds[i]);
        self.largest = self.largest.max(other.largest);
        self.deep = true;
    }

    /// The most bytes this folder can have.
    fn most(&self, sum: &Sum) -> u64 {
        sum.bytes - self.linked.bytes + self.links.iter().map(|l| u64::from(l.blocks) * 512).sum::<u64>()
    }
}

/// Folders that must not be taken as one with their subfolders, because something inside changed or may change.
struct Stirred {
    ids: IdSet,
    /// Files that changed, or that a program has open for writing.
    files: IdSet,
    paths: HashSet<OsString, Hash>,
}

impl Stirred {
    /// `inside` are paths that a scan has to reach. None when the saved data is damaged where it matters.
    fn new<'p>(old: &cache::Old, dirty: &watch::DirtySet, (writing, writing_dirs): (&IdSet, &IdSet), inside: impl Iterator<Item = &'p Path>) -> Option<Stirred> {
        let (mut ids, mut paths) = (IdSet::default(), HashSet::default());
        for (dev, mut ino) in dirty.dirty_dirs().chain(writing_dirs.iter().copied()) {
            // Up as the folders lay when the cache was written. One that was moved leaves a changed folder at both ends.
            while ids.insert((dev, ino)) {
                match old.get_unchecked(dev, ino, false) {
                    Some((f, _)) => ino = f.parent,
                    None if old.lists(dev, ino) => return None,
                    None => break,
                }
            }
        }
        for p in inside {
            for a in p.ancestors() {
                if !paths.insert(a.into()) {
                    break;
                }
            }
        }
        Some(Stirred { ids, files: dirty.changed_files().chain(writing.iter().copied()).collect(), paths })
    }
}

/// What one thread found in a folder.
struct Found {
    subs: Vec<SubEntry>,
    live: Vec<Live>,
    /// Numbers of the files that are not live.
    calm_files: Vec<u64>,
    linked: Whole,
    plain: bool,
    /// Everything was read.
    whole: bool,
    /// Live files, and the others, which the next scan need not ask about.
    sum: Sum,
    kinds: [u64; 9],
    calm: Sum,
    calm_kinds: [u64; 9],
    nodes: Best,
}

impl Found {
    fn new(nodes: Best) -> Self {
        Self {
            subs: Vec::new(),
            live: Vec::new(),
            calm_files: Vec::new(),
            linked: Whole::default(),
            plain: true,
            whole: true,
            sum: Sum::default(),
            kinds: [0; 9],
            calm: Sum::default(),
            calm_kinds: [0; 9],
            nodes,
        }
    }

    fn merge(&mut self, o: Found) {
        self.subs.extend(o.subs);
        self.live.extend(o.live);
        self.calm_files.extend(o.calm_files);
        self.linked.join(o.linked);
        self.linked.deep = false;
        self.plain &= o.plain;
        self.whole &= o.whole;
        self.sum.add(&o.sum);
        self.calm.add(&o.calm);
        for i in 0..9 {
            self.kinds[i] += o.kinds[i];
            self.calm_kinds[i] += o.calm_kinds[i];
        }
        self.nodes.merge(o.nodes);
    }
}

struct Recalled<'o> {
    subs: Vec<SubEntry>,
    raw: Cow<'o, [u8]>,
    own: Option<Whole>,
}

struct Ctx<'a> {
    now: i64,
    matcher: &'a Matcher,
    mounts: HashSet<OsString, Hash>,
    mount_parents: HashSet<OsString, Hash>,
    min_node: u64,
    spare: AtomicIsize,
    files: AtomicU64,
    bytes: AtomicU64,
    errors: AtomicU64,
    links: Links,
    /// How many levels list everything in them, for the close look at one folder. 0 in a normal scan.
    detail: u32,
    old: Option<cache::Old>,
    dirty: Option<watch::DirtySet>,
    new: Mutex<Option<cache::New>>,
    /// Incremental mode: unchanged files are taken from the cache too, where the watcher vouches for them.
    trust: bool,
    /// Keep the dates and sizes of live files for the next incremental scan. Without it they get only their names.
    details: bool,
    /// Folders that hold a file some program has open for writing. It can grow without a word to the watcher.
    writing: IdSet,
    /// The same files by disk and number, for programs that see other paths, such as those in containers.
    writing_files: IdSet,
    /// Upper folders of container file systems. Writes there do not reach the watcher.
    uppers: Vec<PathBuf>,
    /// Files that changed: how many names they have, and how many of them this scan met.
    met: Mutex<IdMap<(u64, u64)>>,
    /// Set when folders without changes may be taken together with all their subfolders.
    stirred: Option<Stirred>,
}

#[inline]
fn nanos(s: i64, n: i64) -> u64 {
    (s as u64).wrapping_mul(1_000_000_000).wrapping_add(n as u64)
}

/// Zero-allocation file kind classifier from raw filename bytes.
#[inline]
fn kind(name: &[u8]) -> usize {
    if let Some(dot) = name.iter().rposition(|&b| b == b'.') {
        let ext = &name[dot + 1..];
        if !ext.is_empty() && ext.len() <= 16 {
            let mut low = [0u8; 16];
            for (d, &s) in low.iter_mut().zip(ext.iter()) {
                *d = s.to_ascii_lowercase();
            }
            let k = match &low[..ext.len()] {
                b"mp4" | b"mkv" | b"webm" | b"mov" | b"avi" | b"mp3" | b"flac" | b"wav" | b"m4a" | b"ogg" | b"opus" => 0,
                b"png" | b"jpg" | b"jpeg" | b"gif" | b"webp" | b"avif" | b"heic" | b"tiff" | b"psd" | b"svg" | b"ico" => 1,
                b"zip" | b"gz" | b"tgz" | b"xz" | b"zst" | b"bz2" | b"7z" | b"rar" | b"tar" | b"iso" | b"deb" | b"rpm"
                | b"snap" | b"apk" | b"whl" | b"jar" | b"img" | b"qcow2" => 2,
                b"db" | b"sqlite" | b"sqlite3" | b"sql" | b"dump" | b"wal" | b"mdb" | b"ldb" | b"sst" | b"parquet" => 3,
                b"log" | b"jsonl" | b"journal" | b"out" | b"trace" => 4,
                b"js" | b"ts" | b"tsx" | b"jsx" | b"mjs" | b"cjs" | b"map" | b"py" | b"rs" | b"go" | b"c" | b"h"
                | b"cc" | b"cpp" | b"hpp" | b"java" | b"rb" | b"php" | b"html" | b"css" | b"json" | b"md" | b"txt"
                | b"xml" | b"yml" | b"yaml" | b"toml" | b"csv" | b"pdf" | b"pack" | b"idx" => 5,
                b"so" | b"a" | b"o" | b"exe" | b"dll" | b"pyc" | b"rlib" | b"rmeta" | b"wasm" | b"node" | b"class"
                | b"ko" | b"bin" => 6,
                b"gguf" | b"safetensors" | b"pt" | b"pth" | b"onnx" | b"ckpt" | b"ggml" | b"tflite" => 7,
                _ => 8,
            };
            if k != 8 {
                return k;
            }
        }
    }
    if name.windows(4).any(|w| w == b".so.") { 6 } else { 8 }
}

impl Ctx<'_> {
    #[inline]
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

    /// Adds one file to the totals and to the lists it belongs in. Returns what it added.
    #[allow(clippy::too_many_arguments)]
    fn file(
        &self,
        dir: &Path,
        name: &[u8],
        m: &Stat,
        at: Place,
        sum: &mut Sum,
        kinds: &mut [u64; 9],
        nodes: &mut Best,
        worker: &mut Worker,
    ) -> Sum {
        let os_name = OsStr::from_bytes(name);
        let is_file = m.is_file();
        let mut size = m.own_bytes();
        if m.is_linked() && !self.links.first(m.dev, m.ino) {
            size = 0;
        }
        if self.trust && is_file && self.dirty.as_ref().is_some_and(|d| d.file_changed(m.dev, m.ino)) {
            self.met.lock().unwrap().entry((m.dev, m.ino)).or_insert((m.nlink, 0)).1 += 1;
        }
        let touched = m.touched();
        // `git status` reads these files, also when this program runs it.
        let used = if at.in_git || name.starts_with(b".git") { touched } else { m.atime };
        let mut one = self.sum_of(size, 1, touched, used);
        if at.in_git {
            (one.idle, one.read) = (0, 0);
        }
        sum.add(&one);
        kinds[kind(name)] += size;
        if at.home && size < MB {
            let path = dir.join(os_name);
            if self.matcher.check_known(self.matcher.loose, &path, Some(is_file)) {
                worker.hits.push(Hit { rule: self.matcher.loose, path, dir: false, sum: one });
            }
        }
        if size >= self.min_node && (at.depth < self.detail || self.detail == 0) && nodes.wants(size, 1, name) {
            nodes.push(Node { name: os_name.to_string_lossy().into(), sum: one.into(), dir: false, kids: vec![] });
        }
        if size >= MB && is_file {
            let want_top = worker.top.len() < TOP_FILES || worker.top.peek().is_some_and(|x| x.0.0 < size);
            if !at.claimed || want_top {
                let path = dir.join(os_name);
                if !at.claimed
                    && let Some(rule) = self.matcher.find_known(&path, Some(true)).filter(|r| size >= r.min)
                {
                    worker.hits.push(Hit { rule, path: path.clone(), dir: false, sum: one });
                }
                if want_top {
                    worker.record_top(size, one.used, path);
                }
            }
        }
        one
    }

    fn report(&self, w: &mut Worker) {
        let (files, bytes) = std::mem::take(&mut w.seen);
        self.files.fetch_add(files, Relaxed);
        self.bytes.fetch_add(bytes, Relaxed);
    }

    /// Files a scan must always ask the disk about: a program can hold one open and write to it,
    /// or change it through another name, and neither shows on its folder.
    fn is_live(&self, m: &Stat) -> bool {
        m.own_bytes() >= MB || m.is_linked() || m.mtime >= self.now - QUIET
    }

    /// Changed files with names in folders that were taken from the cache. They count there as they were.
    fn missed_changes(&self, watch_path: &Path) -> IdSet {
        let met = self.met.lock().unwrap();
        let mut missed: IdSet = met.iter().filter(|(_, (names, met))| met < names).map(|(&id, _)| id).collect();
        let (true, Some(old), Some(dirty)) = (self.trust, &self.old, &self.dirty) else { return missed };
        let unmet: IdSet = dirty.alone(dirty.stamp).filter(|id| !met.contains_key(id)).collect();
        // Most of them are temporary files that were deleted during the scan. The watcher knows which still exist. One
        // that changed again since then is left to the next scan.
        if !unmet.is_empty() {
            match watch::flush_now(watch_path).then(|| watch::DirtySet::load(watch_path, old.watch_id, old.stamp)).flatten() {
                Some(d) => missed.extend(d.alone(dirty.stamp).filter(|id| unmet.contains(id))),
                None => missed.extend(unmet),
            }
        }
        missed
    }

    /// Compares bytes, because comparing paths part by part is slow and this runs for every folder.
    fn in_upper(&self, dir: &Path) -> bool {
        let dir = dir.as_os_str().as_bytes();
        self.uppers.iter().any(|u| dir.strip_prefix(u.as_os_str().as_bytes()).is_some_and(|r| r.is_empty() || r[0] == b'/'))
    }

    /// Lets the next scan skip this folder, except for its `live` files.
    #[allow(clippy::too_many_arguments)]
    fn remember(&self, m: &DirMeta, parent: u64, plain: bool, sum: &Sum, kinds: [u64; 9], subs: &[SubEntry], live: Vec<Live>, calm: Vec<u64>) {
        let mut new = self.new.lock().unwrap();
        let Some(n) = new.as_mut() else { return };
        let f = Folder {
            dev: m.dev,
            ino: m.ino,
            mtime: m.mtime,
            ctime: m.ctime,
            parent,
            plain,
            files: sum.files,
            bytes: sum.bytes,
            older: sum.older,
            newest: sum.newest.max(0) as u64,
            used: sum.used.max(0) as u64,
            idle: sum.idle,
            read: sum.read,
            kinds,
            // A subvolume is another disk, which the record does not name. With number 0 it is always asked about.
            subs: subs.iter().map(|s| s.saved(m.dev)).collect(),
            live,
            links: vec![],
            calm: cache::pack(calm),
        };
        if n.add(&f).is_err() {
            *new = None;
        }
    }

    /// The dates and the parent of the record hold what else has to be the same when it is used. With `others` the totals
    /// are those of the subfolders without these.
    fn remember_whole(&self, dev: u64, ino: u64, at: Place, sum: &Sum, whole: Whole, others: Option<Vec<Sub>>) {
        let mut new = self.new.lock().unwrap();
        let Some(n) = new.as_mut().filter(|_| whole.deep) else { return };
        let f = Folder {
            dev,
            ino,
            mtime: at.bits(),
            ctime: whole.largest,
            parent: self.matcher.mark,
            files: sum.files,
            bytes: sum.bytes - whole.linked.bytes,
            older: std::array::from_fn(|i| sum.older[i] - whole.linked.older[i]),
            newest: sum.newest.max(0) as u64,
            used: sum.used.max(0) as u64,
            idle: sum.idle,
            read: sum.read,
            kinds: whole.kinds,
            links: whole.links,
            plain: others.is_some(),
            subs: others.unwrap_or_default(),
            ..Folder::default()
        };
        if n.add_whole(&f).is_err() {
            *new = None;
        }
    }

    /// A folder with links is saved only where the folder around it cannot be taken as one, or each link would be saved
    /// once per level. Without links that was done already.
    fn remember_links(&self, dev: u64, ino: u64, at: Place, sum: &Sum, whole: Whole) {
        if !whole.links.is_empty() {
            self.remember_whole(dev, ino, at, sum, whole, None);
        }
    }

    fn remember_raw(&self, dev: u64, ino: u64, raw: &[u8]) {
        let mut new = self.new.lock().unwrap();
        let Some(n) = new.as_mut() else { return };
        if n.add_raw(dev, ino, raw).is_err() {
            *new = None;
        }
    }

    /// Subfolders and totals of a folder that did not change since the last scan.
    /// Its live files are read again.
    #[allow(clippy::too_many_arguments)]
    fn recall<'o>(
        &'o self,
        dir: &Path,
        dev: u64,
        ino: u64,
        parent: u64,
        meta: Option<&DirMeta>,
        holds_mounts: bool,
        at: Place,
        sum: &mut Sum,
        kinds: &mut [u64; 9],
        nodes: &mut Best,
        worker: &mut Worker,
    ) -> Option<Recalled<'o>> {
        let old = self.old.as_ref()?;
        // A file that grew in place leaves no trace in the dates of its folder.
        if self.dirty.as_ref().is_some_and(|d| d.is_dirty(dev, ino)) {
            return None;
        }
        let clean = |ino| self.dirty.as_ref().is_some_and(|d| d.is_clean(dev, ino));
        // In incremental mode a live file is asked about only when it is large, or lies where writes do not reach the
        // watcher.
        let trusted = self.trust && self.dirty.as_ref().is_some_and(|d| d.watches(dev)) && !self.in_upper(dir);
        // Rules look at the path. Under a rule that was met already they do not count any more.
        let whole = if trusted
            && (at.claimed || at.same)
            && let Some(s) = &self.stirred
            && !s.ids.contains(&(dev, ino))
            && !at.reached
        {
            old.whole(dev, ino).filter(|w| {
                w.mtime == at.bits() && w.parent == self.matcher.mark && w.ctime < self.min_node && !w.links.iter().any(|l| s.files.contains(&(dev, l.ino)))
            })
        } else {
            None
        };
        // A look at one folder saves nothing, so the names are used right where the cache file is mapped.
        if self.detail > 0 && !self.trust && whole.is_none() {
            let (f, raw) = match meta {
                Some(m) => old.get_ref(m.dev, m.ino, m.mtime, m.ctime)?,
                None => old.get_unchecked_ref(dev, ino)?,
            };
            let dirfd = if f.live_count >= 3 { Some(open_dir(dir).ok()?) } else { None };
            sum.add(&Sum::from(&f));
            for (k, v) in kinds.iter_mut().zip(f.kinds) {
                *k += v;
            }
            for l in f.live() {
                let found = match &dirfd {
                    Some(fd) => {
                        if l.name.len() < 256 && !l.name.contains(&0) {
                            let mut nbuf = [0u8; 256];
                            nbuf[..l.name.len()].copy_from_slice(l.name);
                            fstatat_raw(fd.as_raw_fd(), nbuf.as_ptr().cast())
                        } else {
                            CString::new(l.name).ok().and_then(|c| fstatat_raw(fd.as_raw_fd(), c.as_ptr()))
                        }
                    }
                    None => lstat_join(dir, l.name),
                };
                if let Some(m) = found.filter(|m| !m.is_dir()) {
                    self.file(dir, l.name, &m, at, sum, kinds, nodes, worker);
                }
            }
            let mut subs = Vec::with_capacity(f.sub_count);
            for s in f.subs() {
                if s.name.is_empty() {
                    continue;
                }
                let os_name = OsStr::from_bytes(s.name);
                if holds_mounts && self.mounts.contains(dir.join(os_name).as_os_str()) {
                    continue;
                }
                if s.ino != 0 && clean(ino) && clean(s.ino) {
                    subs.push(SubEntry { name: os_name.into(), ino: s.ino, own: s.own, meta: None, same: true });
                } else if let Some(cm) = lstat_join(dir, s.name) && cm.is_dir() {
                    subs.push(SubEntry { name: os_name.into(), ino: cm.ino, own: cm.own_bytes(), meta: Some(cm.into()), same: cm.ino == s.ino });
                }
            }
            return Some(Recalled { subs, raw: Cow::Borrowed(raw), own: None });
        }
        // With its dates at hand they are compared as well: a new folder can get the number of a deleted one.
        let (mut f, raw) = match meta {
            Some(m) => old.get(m.dev, m.ino, m.mtime, m.ctime, whole.is_none())?,
            None => old.get_unchecked(dev, ino, whole.is_none())?,
        };
        // A file changed through another name, or by a program that still has it open. The record of this folder must
        // be made anew, or the next scan would trust the old values.
        let stale = |ino| self.writing_files.contains(&(dev, ino)) || self.dirty.as_ref().is_some_and(|d| d.file_changed(dev, ino));
        if trusted && f.live.iter().any(|l| stale(l.ino)) {
            return None;
        }
        if let Some(w) = &whole {
            (*sum, *kinds) = (Sum::from(w), w.kinds);
            for l in w.links.iter().filter(|l| self.links.first(dev, l.ino)) {
                let one = self.sum_of(u64::from(l.blocks) * 512, 0, l.touched.into(), 0);
                sum.bytes += one.bytes;
                sum.older = std::array::from_fn(|i| sum.older[i] + one.older[i]);
                kinds[usize::from(l.kind).min(8)] += one.bytes;
            }
            if !w.plain {
                return Some(Recalled { subs: vec![], raw: Cow::Borrowed(raw), own: None });
            }
        }
        let ask = |l: &Live| !trusted || l.ino == 0 || l.blocks * 512 >= MB;
        // To open the folder pays off from the third file on.
        let dirfd = if f.live.iter().filter(|l| ask(l)).nth(2).is_some() { Some(open_dir(dir).ok()?) } else { None };
        // A scan that takes totals of several folders saves nothing.
        let saves = whole.is_none();
        let mut outdated = f.parent != parent;
        f.parent = parent;
        sum.add(&Sum::from(&f));
        for (k, v) in kinds.iter_mut().zip(f.kinds) {
            *k += v;
        }
        let mut own = (f.plain && self.details && whole.is_none()).then(Whole::default);
        // The totals of the others are in already.
        if let Some(w) = whole {
            f.subs = w.subs;
        }
        for l in &f.live {
            let found = match &dirfd {
                _ if !ask(l) => Some(Stat::from_live(dev, l)),
                Some(fd) => CString::new(l.name.as_slice()).ok().and_then(|c| fstatat_raw(fd.as_raw_fd(), c.as_ptr())),
                None => lstat_path(&dir.join(OsStr::from_bytes(&l.name))),
            };
            if let Some(m) = found.filter(|m| !m.is_dir()) {
                let added = self.file(dir, &l.name, &m, at, sum, kinds, nodes, worker);
                if m.size.max(m.own_bytes()) >= MB {
                    own = None;
                } else if let Some(own) = own.as_mut().filter(|_| m.is_linked()) {
                    own.link(&l.name, &m, added);
                }
            }
        }
        let mut subs = Vec::with_capacity(f.subs.len());
        for s in &mut f.subs {
            if s.name.is_empty() {
                continue;
            }
            let os_name = OsStr::from_bytes(&s.name);
            if holds_mounts && self.mounts.contains(dir.join(os_name).as_os_str()) {
                continue;
            }
            if s.ino != 0 && clean(ino) && clean(s.ino) {
                // The disk is not asked at all here.
                subs.push(SubEntry { name: os_name.into(), ino: s.ino, own: s.own, meta: None, same: true });
            } else {
                let path = dir.join(os_name);
                if let Some(cm) = lstat_path(&path) && cm.is_dir() {
                    // The list of names in a subfolder can grow, and only this record says how large it is.
                    if s.ino == cm.ino && s.own != cm.own_bytes() {
                        (s.own, outdated) = (cm.own_bytes(), true);
                    }
                    subs.push(SubEntry { name: os_name.into(), ino: cm.ino, own: cm.own_bytes(), meta: Some(cm.into()), same: cm.ino == s.ino });
                }
            }
        }
        let raw = if outdated && saves {
            f.calm = cache::calm_of(raw)?;
            let mut anew = Vec::new();
            f.encode_into(&mut anew);
            Cow::Owned(anew)
        } else {
            Cow::Borrowed(raw)
        };
        Some(Recalled { subs, raw, own })
    }

    /// Runs `run` here, and in helpers while a thread is free and work is `left`. Returns what each of them found.
    fn share<T: Send>(
        &self,
        up: Option<&dyn Boss>,
        worker: &mut Worker,
        left: impl Fn() -> usize + Sync,
        run: impl Fn(&mut Worker, Option<&dyn Boss>) -> T + Sync,
    ) -> Vec<T> {
        let (coming, done) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
        let mine = std::thread::scope(|scope| {
            let team = Team { ctx: self, scope, up, run: &run, left: &left, coming: &coming, done: &done };
            let mine = run(worker, Some(&team));
            // While this thread waits for its helpers, another one can work.
            self.spare.fetch_add(1, Relaxed);
            mine
        });
        self.spare.fetch_sub(1, Relaxed);
        let mut all = vec![mine];
        for (part, w) in done.into_inner().unwrap() {
            all.push(part);
            worker.merge(w);
        }
        all
    }

    fn call_helpers(&self, boss: Option<&dyn Boss>) {
        while self.spare.load(Relaxed) > 0 {
            if !boss.is_some_and(Boss::call) {
                return;
            }
        }
    }

    /// Reads the next names of a folder into the buffers of `worker`. Returns how many bytes the kernel wrote: 0 at the
    /// end, less after an error.
    fn next_names(dirfd: libc::c_int, worker: &mut Worker) -> libc::c_long {
        let Worker { dent_buf, entries, .. } = worker;
        if dent_buf.len() < DENT_BUF {
            dent_buf.reserve_exact(DENT_BUF - dent_buf.len());
            // SAFETY: getdents64 writes `0..nread` and only `0..nread` is read below.
            unsafe { dent_buf.set_len(DENT_BUF) };
        }
        let nread = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                dirfd,
                dent_buf.as_mut_ptr(),
                dent_buf.len(),
            )
        };
        if nread <= 0 {
            return nread;
        }
        let nread = nread as usize;
        entries.clear();
        let mut pos = 0usize;
        while pos + 19 <= nread {
            let base = unsafe { dent_buf.as_ptr().add(pos) };
            let d_ino = unsafe { std::ptr::read_unaligned(base as *const u64) };
            let d_reclen = unsafe { std::ptr::read_unaligned(base.add(16) as *const u16) } as usize;
            if d_reclen < 19 || pos + d_reclen > nread {
                break;
            }
            let name_start = pos + 19;
            let max_end = pos + d_reclen;
            let name_len = dent_buf[name_start..max_end]
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(max_end - name_start);
            let name = &dent_buf[name_start..name_start + name_len];
            if name != b"." && name != b".." && !name.is_empty() {
                entries.push((d_ino, name_start, name_len));
            }
            pos += d_reclen;
        }

        // Asked in the order the disk stores them, a cold disk answers much faster.
        entries.sort_unstable_by_key(|e| e.0);
        nread as libc::c_long
    }

    /// ext4 leaves out blocks for an instant while it writes a new file to the disk. Sparse files look the same.
    #[inline]
    fn may_lack_blocks(&self, m: &Stat) -> bool {
        m.is_file() && m.blocks == 0 && m.size >= 4096 && m.touched() > self.now - 60
    }

    /// A run of regular files shares one wait even if only some need a retry.
    /// Keep the first answer for ordinary files. Stop after the first missing or
    /// non-regular entry and return that answer too, preserving iteration order.
    #[cold]
    #[inline(never)]
    fn ask_again_into(&self, dirfd: libc::c_int, names: &[u8], entries: &[(u64, usize, usize)], first: Stat, buf: &mut Vec<Option<Stat>>) {
        let ask = |e: &(u64, usize, usize)| fstatat_raw(dirfd, names[e.1..].as_ptr().cast());
        buf.clear();
        buf.push(Some(first));
        for e in entries.iter().take(RETRY_BATCH).skip(1) {
            let m = ask(e);
            buf.push(m);
            if !m.is_some_and(|m| m.is_file()) {
                break;
            }
        }
        std::thread::sleep(Duration::from_micros(200));
        for (e, m) in entries.iter().zip(buf.iter_mut()) {
            if m.is_some_and(|m| self.may_lack_blocks(&m)) {
                *m = ask(e).or(*m);
            }
        }
    }

    #[cfg(test)]
    fn ask_again(&self, dirfd: libc::c_int, names: &[u8], entries: &[(u64, usize, usize)], first: Stat) -> Vec<Option<Stat>> {
        let mut buf = Vec::new();
        self.ask_again_into(dirfd, names, entries, first, &mut buf);
        buf
    }

    /// Totals of `dir`.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        dir: &Path,
        dev: u64,
        ino: u64,
        parent: u64,
        mut meta: Option<DirMeta>,
        mut at: Place,
        worker: &mut Worker,
        boss: Option<&dyn Boss>,
    ) -> (Sum, Vec<Node>, Option<Whole>) {
        let Place { claimed, in_git, depth, .. } = at;
        let mut sum = Sum::default();
        let limit = match (self.detail, depth) {
            (0, _) => usize::MAX,
            (_, 0) => MAX_KIDS,
            _ => MAX_KIDS_BELOW,
        };
        let mut nodes = Best::new(limit);
        let mut kinds = [0u64; 9];
        let home = !claimed && depth < 4 && self.matcher.homes.iter().any(|h| Path::new(h) == dir);
        let listed = depth < self.detail || home;
        // A mount point is skipped before it is touched: a sleeping network or Windows drive would stall the scan.
        at.reached = at.reached && self.stirred.as_ref().is_none_or(|s| s.paths.contains(dir.as_os_str()));
        let holds_mounts = at.reached && self.mount_parents.contains(dir.as_os_str());

        let watch_clean = !listed && self.dirty.as_ref().is_some_and(|d| d.is_clean(dev, ino));
        if !watch_clean && meta.is_none() {
            meta = lstat_path(dir).map(DirMeta::from);
            if meta.is_none() {
                return (sum, nodes.finish(), None);
            }
        }

        at.home = home;
        // A file open for writing can grow while its folder and the watcher stay quiet.
        let recalled = if listed || self.writing.contains(&(dev, ino)) {
            None
        } else {
            self.recall(
                dir,
                dev,
                ino,
                parent,
                meta.as_ref(),
                holds_mounts,
                at,
                &mut sum,
                &mut kinds,
                &mut nodes,
                worker,
            )
        };

        // Set when the next scan can take the files of this folder for granted.
        let own: Option<Whole>;
        let mut subs = if let Some(r) = recalled {
            if !holds_mounts {
                self.remember_raw(dev, ino, &r.raw);
            }
            own = r.own.filter(|_| !holds_mounts);
            r.subs
        } else {
            let m = match meta {
                Some(m) => m,
                None => match lstat_path(dir).map(DirMeta::from) {
                    Some(m) => m,
                    None => return (sum, nodes.finish(), None),
                },
            };
            // A folder that changed a moment ago may change again with the same time stamp.
            let quiet = m.touched < self.now - 2;
            // The names the subfolders had when the cache was written.
            let had: HashSet<(u64, Vec<u8>), Hash> = match &self.old {
                Some(old) if self.stirred.is_some() && at.same && !claimed => {
                    old.get_unchecked(dev, ino, true).map(|(f, _)| f.subs.into_iter().map(|s| (s.ino, s.name)).collect()).unwrap_or_default()
                }
                _ => HashSet::default(),
            };
            let fd = match open_dir(dir) {
                Ok(fd) => fd,
                Err(e) => {
                    // A folder that is gone by now leaves no gap.
                    self.errors.fetch_add(u64::from(e.kind() != std::io::ErrorKind::NotFound), Relaxed);
                    return (sum, nodes.finish(), None);
                }
            };
            let dirfd = fd.as_raw_fd();
            // Only a scan of everything writes the cache.
            let caches = self.detail == 0;
            let filled = Self::next_names(dirfd, worker);
            // One thread takes one buffer of names at a time, and the kernel hands out each name once.
            let (more, turns) = (AtomicBool::new(true), AtomicUsize::new(0));
            let read = |worker: &mut Worker, boss: Option<&dyn Boss>| {
                let mut found = Found::new(Best::new(limit));
                // Threads that ask through one descriptor would all count its users in the same place.
                let own = boss.map(|_| unsafe { libc::openat(dirfd, c".".as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) });
                let own = own.filter(|fd| *fd >= 0).map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
                let askfd = own.as_ref().map_or(dirfd, AsRawFd::as_raw_fd);
                loop {
                    if worker.entries.is_empty() {
                        match Self::next_names(dirfd, worker) {
                            0 => break,
                            1.. => continue,
                            _ => {
                                // Half a folder must not be remembered as the whole one.
                                found.whole = false;
                                self.errors.fetch_add(1, Relaxed);
                                break;
                            }
                        }
                    }
                    self.call_helpers(boss);
                    // Taken out while files are added to the worker.
                    let (dent_buf, mut entries) = (std::mem::take(&mut worker.dent_buf), std::mem::take(&mut worker.entries));
                    // Every thread starts in another part of the disk, or all would wait for the same blocks.
                    let start = entries.len() / 4 * (turns.fetch_add(1, Relaxed) % 4);
                    entries.rotate_left(start);
                    // What was asked ahead of its turn, in the order of the names.
                    let mut ahead_pos = 0usize;
                    let mut ahead_len = 0usize;
                    for (i, &(_, name_start, name_len)) in entries.iter().enumerate() {
                        let name_bytes = &dent_buf[name_start..name_start + name_len];
                        let os_name = OsStr::from_bytes(name_bytes);
                        if holds_mounts && self.mounts.contains(dir.join(os_name).as_os_str()) {
                            continue;
                        }
                        // d_name in getdents64 is NUL-terminated right inside dent_buf.
                        let cname_ptr = unsafe { dent_buf.as_ptr().add(name_start) as *const libc::c_char };
                        let cm = if ahead_pos < ahead_len {
                            let known = worker.retry_buf[ahead_pos];
                            ahead_pos += 1;
                            known
                        } else {
                            match fstatat_raw(askfd, cname_ptr) {
                                Some(m) if self.may_lack_blocks(&m) => {
                                    // A mount point must not be asked about, so nothing is asked ahead beside one.
                                    let end = if holds_mounts { i + 1 } else { entries.len() };
                                    self.ask_again_into(askfd, &dent_buf, &entries[i..end], m, &mut worker.retry_buf);
                                    ahead_len = worker.retry_buf.len();
                                    ahead_pos = 1;
                                    worker.retry_buf.first().copied().flatten()
                                }
                                first => first,
                            }
                        };
                        let Some(cm) = cm else { continue };
                        if cm.is_dir() {
                            found.subs.push(SubEntry {
                                name: os_name.into(),
                                ino: cm.ino,
                                own: cm.own_bytes(),
                                meta: Some(cm.into()),
                                // The watcher reports a renamed folder as changed itself.
                                same: self.dirty.as_ref().is_some_and(|d| d.is_clean(cm.dev, cm.ino)) || (!had.is_empty() && had.contains(&(cm.ino, name_bytes.to_vec()))),
                            });
                            continue;
                        }
                        found.plain &= cm.size.max(cm.own_bytes()) < MB;
                        if self.is_live(&cm) {
                            if caches {
                                let name = name_bytes.to_vec();
                                found.live.push(if self.details {
                                    Live { name, ino: cm.ino, mode: cm.mode, nlink: cm.nlink, blocks: cm.blocks, mtime: cm.mtime, ctime: cm.ctime, atime: cm.atime }
                                } else {
                                    Live { name, ..Live::default() }
                                });
                            }
                            let added = self.file(dir, name_bytes, &cm, at, &mut found.sum, &mut found.kinds, &mut found.nodes, worker);
                            if self.details && found.plain && cm.is_linked() {
                                found.linked.link(name_bytes, &cm, added);
                            }
                        } else {
                            if caches && self.details {
                                found.calm_files.push(cm.ino);
                            }
                            self.file(dir, name_bytes, &cm, at, &mut found.calm, &mut found.calm_kinds, &mut found.nodes, worker);
                        }
                    }
                    entries.clear();
                    (worker.dent_buf, worker.entries) = (dent_buf, entries);
                }
                more.store(false, Relaxed);
                found
            };
            // A buffer that is not nearly full holds all names.
            let mut parts = if filled > DENT_BUF as libc::c_long / 2 {
                self.share(boss, worker, || if more.load(Relaxed) { usize::MAX } else { 0 }, read)
            } else {
                vec![read(worker, None)]
            };
            let mut found = parts.swap_remove(0);
            parts.into_iter().for_each(|p| found.merge(p));
            // Close dirfd before recursing so open FDs never grow with tree depth.
            drop(fd);

            nodes = found.nodes;
            (sum, kinds) = (found.sum, found.kinds);
            sum.add(&found.calm);
            for (k, v) in kinds.iter_mut().zip(found.calm_kinds) {
                *k += v;
            }
            let saved = caches && quiet && found.whole && !holds_mounts;
            own = (saved && found.plain && self.details).then_some(found.linked);
            if saved {
                self.remember(&m, parent, found.plain, &found.calm, found.calm_kinds, &found.subs, found.live, found.calm_files);
            }
            found.subs
        };

        for (k, v) in worker.kinds.iter_mut().zip(kinds) {
            *k += v;
        }
        // Reported in larger steps, or the threads would wait for each other here.
        worker.seen.0 += sum.files;
        worker.seen.1 += sum.bytes;
        if worker.seen.0 > 4096 {
            self.report(worker);
        }

        // Build output says nothing about when a project was last used, so its dates stay out.
        let mut outputs: Vec<Hit> = Vec::new();
        let next = AtomicUsize::new(0);
        // One list for all threads. With one each, all of them together would keep far more than is shown.
        let nodes = Mutex::new(nodes);
        let mut whole = own.filter(|_| !home);
        if let Some(w) = &mut whole {
            w.kinds = std::array::from_fn(|i| kinds[i] - w.kinds[i]);
        }
        let links = AtomicUsize::new(whole.as_ref().map_or(0, |w| w.links.len()));
        let apart = AtomicBool::new(whole.is_none());
        let run_subs = |w: &mut Worker, boss: Option<&dyn Boss>| {
            let (mut s, mut out, mut parts) = (Sum::default(), Vec::new(), Vec::new());
            let mut path = dir.to_path_buf();
            loop {
                let i = next.fetch_add(1, Relaxed);
                let Some(sub_ent) = subs.get(i) else { break };
                self.call_helpers(boss);
                path.push(&sub_ent.name);
                let rule = if claimed { None } else { self.matcher.find_known(&path, Some(false)) };
                let child_dev = sub_ent.meta.map_or(dev, |m| m.dev);
                // Worktrees do not claim: one that must stay can still hold a node_modules that may go.
                let child_at = Place {
                    claimed: claimed || rule.is_some_and(|r| !r.worktree),
                    in_git: in_git || sub_ent.name.as_bytes() == b".git",
                    depth: depth + 1,
                    same: at.same && sub_ent.same,
                    ..at
                };
                let (mut sub, kids, sub_whole) = self.walk(&path, child_dev, sub_ent.ino, ino, sub_ent.meta, child_at, w, boss);
                if let Some(mut part) = sub_whole {
                    part.largest = part.largest.max(part.most(&sub) + sub_ent.own);
                    let many = links.fetch_add(part.links.len(), Relaxed) + part.links.len() > MAX_LINKS;
                    let listed = rule.is_some() || part.largest >= self.min_node || sub.files >= CROWD || child_dev != dev;
                    if many || listed {
                        apart.store(true, Relaxed);
                    }
                    if many || listed {
                        self.remember_links(child_dev, sub_ent.ino, child_at, &sub, part);
                    } else {
                        parts.push((i, child_at, sub, part));
                    }
                } else {
                    apart.store(true, Relaxed);
                }
                sub.bytes += sub_ent.own;
                if sub.swept() {
                    sub.used = sub.newest;
                }
                let output = rule.is_some_and(|r| !r.beside.is_empty());
                s.add(&if output { Sum { newest: 0, used: 0, idle: 0, read: 0, ..sub } } else { sub });
                if (sub.bytes >= self.min_node || sub.files >= CROWD)
                    && (depth < self.detail || self.detail == 0)
                {
                    let mut nodes = nodes.lock().unwrap();
                    if nodes.wants(sub.bytes, sub.files, sub_ent.name.as_bytes()) {
                        nodes.push(Node { name: sub_ent.name.to_string_lossy().into(), sum: sub.into(), dir: true, kids });
                    }
                }
                if let Some(rule) = rule.filter(|r| sub.bytes >= r.min) {
                    let hit = Hit { rule, path: path.clone(), dir: true, sum: sub };
                    if output { out.push(hit) } else { w.hits.push(hit) }
                }
                path.pop();
            }
            (s, out, parts)
        };

        let parts = if subs.len() > 1 {
            self.share(boss, worker, || subs.len().saturating_sub(next.load(Relaxed)), run_subs)
        } else {
            vec![run_subs(worker, boss)]
        };
        let mut wholes = Vec::new();
        for (s, out, more) in parts {
            wholes.extend(more);
            sum.add(&s);
            outputs.extend(out);
        }
        if apart.into_inner() {
            whole = None;
            // One record for all that need no look of their own. With a single one nothing is saved. Those with links stay
            // out: the name that is met first gets the size, so the order has to stay as it is.
            let (linked, simple): (Vec<_>, Vec<_>) = wholes.into_iter().partition(|x| !x.3.links.is_empty());
            if simple.len() > 1 && self.details && !home && !holds_mounts {
                let (mut s, mut rest, mut inside) = (Sum::default(), Whole::default(), vec![false; subs.len()]);
                for (i, _, sub, part) in simple {
                    let mut sub = sub;
                    sub.bytes += subs[i].own;
                    if sub.swept() {
                        sub.used = sub.newest;
                    }
                    s.add(&sub);
                    rest.join(part);
                    inside[i] = true;
                }
                let others = subs.iter().zip(inside).filter(|(_, inside)| !inside).map(|(s, _)| s.saved(dev)).collect();
                self.remember_whole(dev, ino, at, &s, rest, Some(others));
            }
            for (i, at, sum, part) in linked {
                self.remember_links(dev, subs[i].ino, at, &sum, part);
            }
        } else if let Some(w) = &mut whole {
            wholes.into_iter().for_each(|x| w.join(x.3));
            if w.links.is_empty() {
                self.remember_whole(dev, ino, at, &sum, Whole { links: vec![], ..*w }, None);
            }
        }
        let nodes = if depth >= DEEPEST { Best::new(1) } else { nodes.into_inner().unwrap() };
        // Release subs memory before returning up the recursion.
        subs.clear();

        if !outputs.is_empty() {
            for mut h in outputs {
                (h.sum.newest, h.sum.used) = (sum.newest, sum.used);
                worker.hits.push(h);
            }
        }
        (sum, nodes.finish(), whole)
    }
}

fn newest_sibling(hits: &[&Hit], path: &Path) -> bool {
    let mine = hits.iter().find(|h| h.path == path).map_or(0, |h| h.sum.newest);
    !hits.iter().any(|h| h.path.parent() == path.parent() && h.path != path && h.sum.newest > mine)
}

fn item(h: &Hit, open: &system::OpenFiles, siblings: &[&Hit]) -> Value {
    let r = h.rule;
    // A text search opens part of every version, and then all of them look used. A version that is itself a
    // file, not a folder, keeps its open date.
    let by_change = h.sum.swept() || (r.keep_newest && h.dir);
    let last = if by_change { h.sum.newest } else { h.sum.used };
    let mut v = json!({"path": h.path.to_string_lossy(), "size": h.sum.bytes, "files": h.sum.files, "last": last});
    if r.id == "home-loose" {
        v["changed"] = json!(h.sum.newest);
    }
    if by_change {
        v["swept"] = json!(true);
    }
    if r.how == How::Older {
        v["older"] = json!(h.sum.older[..3]);
        if let Some(why) = &open.unread {
            v["blocked"] = json!(why);
        }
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

/// Incremental mode takes unchanged live files from the cache as well. It is off unless `DISKBROOM_INCREMENTAL=1` is
/// set, or a file named `incremental` lies next to the cache, which also works for scans started over SSH or sudo.
pub fn incremental() -> bool {
    match std::env::var_os("DISKBROOM_INCREMENTAL") {
        Some(v) => v == "1",
        None => cache::dir().join("incremental").exists(),
    }
}

/// What a scan may take over from the one before it.
struct Known {
    old: Option<cache::Old>,
    dirty: Option<watch::DirtySet>,
    watch_id: u64,
    flushed: bool,
    /// Why there is no `old`.
    why: Option<&'static str>,
}

impl Known {
    /// Without `old`, everything is read from the disk. With no watcher, then or now, only dates are compared.
    /// Everything is read when a watcher should have followed the changes since
    /// the last scan and did not, all of them or up to now: a small old file that grew in that time shows nowhere else.
    fn load(now: i64, trust: bool, full: Option<&'static str>) -> Known {
        let watch_path = watch::state_path();
        let old = match full {
            Some(why) => Err(why),
            None => cache::Old::load(&cache::path(), 0).ok_or("there was no saved scan to start from"),
        };
        let old = old.and_then(|o| if o.full < (now - DAY) as u64 { Err("the last full scan was more than a day ago") } else { Ok(o) });
        let watch_id = watch::DirtySet::active_session(&watch_path);
        // Changes still on their way to the list would be missed. A busy machine can need more than one try.
        let flushed = watch_id != 0 && (0..3).any(|_| watch::flush_now(&watch_path));
        // Without incremental mode every change of the session counts, as it always did.
        let dirty = old.as_ref().ok().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, if trust { o.stamp } else { 0 }));
        let old = old.and_then(|o| match (&dirty, o.watch_id) {
            // A clock that was ahead must not make a scan last longer than a day.
            _ if o.full > now as u64 => Err("the clock was set back"),
            (Some(_), _) if flushed => Ok(o),
            (Some(_), _) => Err("the watcher did not answer"),
            (None, 0) if watch_id == 0 => Ok(o),
            (None, 0) => Err("the watcher started after the last scan"),
            (None, _) if watch_id == 0 => Err("the watcher is not running"),
            (None, _) => Err("the watcher started again, or lost changes"),
        });
        let (old, why) = old.map_or_else(|why| (None, Some(why)), |o| (Some(o), None));
        Known { dirty: dirty.filter(|_| old.is_some()), old, watch_id, flushed, why }
    }
}

/// Reads only what changed when a full scan from the last day is there, unless `full` is asked for.
pub fn run(threads: usize, full: bool, emit: impl Fn(&Out<'_>) + Sync) -> Result<(), String> {
    let plan = Plan {
        start: Instant::now(),
        full: full.then_some("it was asked for"),
        again: vec![],
        // Mostly they wait for other programs, so they run next to the walk.
        probes: std::thread::spawn(move || system::probe_all_cached(full)),
    };
    run_with(threads, plan, incremental(), MAX_AGAIN, &emit)
}

struct Plan {
    /// Stays the same when a scan has to look twice, so the time it reports is all of it.
    start: Instant,
    /// Why the cache must not be used.
    full: Option<&'static str>,
    /// Folders to read although nothing says that they changed.
    again: Vec<(u64, u64)>,
    probes: std::thread::JoinHandle<HashMap<&'static str, Value>>,
}

/// More would be a machine that changes faster than it can be looked at.
const MAX_AGAIN: usize = 2;

fn run_with(threads: usize, mut plan: Plan, trust: bool, tries: usize, emit: &(impl Fn(&Out<'_>) + Sync)) -> Result<(), String> {
    let matcher = Matcher::load();
    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let used: u64 = disks.iter().map(|d| d.used).sum();
    let cache_path = cache::path();
    let watch_path = watch::state_path();
    // Programs that write files are needed before the walk in incremental mode. Finding them takes longest, so it starts
    // first. A file opened after that is no loss: its program still has it open in the next scan, or closed it, which the
    // watcher reports.
    let early = (trust && plan.full.is_none()).then(|| std::thread::spawn(|| system::OpenFiles::load(true)));
    let Known { old, mut dirty, watch_id, flushed, why } = Known::load(now, trust, plan.full);
    if let Some(d) = &mut dirty {
        d.mark(&plan.again);
    }
    let details = trust;
    let trust = trust && flushed && dirty.as_ref().is_some_and(watch::DirtySet::every_write);
    // A walk of everything has seen all changes saved so far, so the next scan needs only later ones.
    let stamp = match &dirty {
        Some(d) if trust => d.stamp,
        // This scan does not look at every change, so the next one in incremental mode has to.
        Some(_) => old.as_ref().map_or(0, |o| o.stamp),
        None if flushed => watch::DirtySet::load(&watch_path, watch_id, 0).map_or(0, |d| d.stamp),
        None => 0,
    };
    let early = early.filter(|_| trust).map(|t| t.join().unwrap_or_else(|_| system::OpenFiles::load(true)));
    // With few changes the saved data stays as it is, and the next scan sees these changes once more. That saves writing
    // all of it for a few folders. What had to be looked for is saved, or every scan would look for it.
    let keep = plan.again.is_empty()
        && details == old.as_ref().is_some_and(|o| o.watch_id & 1 == 1) && dirty.as_ref().is_some_and(|d| d.changes() < FEW);
    let full_time = old.as_ref().map_or(now as u64, |o| o.full);
    let mut ctx = Ctx {
        now,
        matcher: &matcher,
        mounts: mounts.iter().map(|m| m.path.clone().into()).collect(),
        mount_parents: mounts.iter().filter_map(|m| Some(m.path.parent()?.into())).collect(),
        min_node: MB,
        spare: AtomicIsize::new(threads as isize - 1),
        files: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        errors: AtomicU64::new(0),
        links: Links::default(),
        detail: 0,
        old,
        dirty,
        new: Mutex::new(if keep { None } else { cache::New::create(&cache_path, full_time, watch_id, stamp).ok() }),
        trust,
        details,
        writing: early.as_ref().map(|o| o.writing_dirs.clone()).unwrap_or_default(),
        uppers: if trust { system::overlay_uppers() } else { vec![] },
        writing_files: early.as_ref().map(|o| o.writing.clone()).unwrap_or_default(),
        met: Mutex::default(),
        stirred: None,
    };
    if keep && ctx.trust && let (Some(old), Some(dirty)) = (&ctx.old, &ctx.dirty) {
        let inside = ctx.mounts.iter().map(Path::new).chain(ctx.uppers.iter().map(PathBuf::as_path));
        ctx.stirred = Stirred::new(old, dirty, (&ctx.writing_files, &ctx.writing), inside);
    }
    let quick = ctx.old.is_some();
    let (mut trees, mut closed, mut homes) = (Vec::new(), Vec::new(), 0);
    let mut total = Sum::default();
    let mut root_worker = Worker::new();
    for d in &disks {
        ctx.min_node = (d.used / 10_000).max(MB);
        let done = AtomicBool::new(false);
        let ctx = &ctx;
        // Without root the top of a disk is often closed, but not the home on it.
        let mut home = None;
        if open_dir(&d.mount).is_err() {
            closed.push(d.mount.clone());
            home = matcher.homes.iter().map(Path::new).find(|h| open_dir(h).is_ok() && on_disk(&mounts, h) == Some(&d.mount));
        }
        let top = home.unwrap_or(&d.mount);
        let (sum, kids, mut w) = std::thread::scope(|s| {
            let ticker = s.spawn(|| {
                while !done.load(Relaxed) {
                    emit(&Out::Progress(ProgressOut {
                        t: "progress",
                        phase: None,
                        files: ctx.files.load(Relaxed),
                        bytes: ctx.bytes.load(Relaxed),
                        used,
                    }));
                    std::thread::park_timeout(Duration::from_millis(500));
                }
            });
            let r = std::thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(s, || {
                    let mut w = Worker::new();
                    let m = lstat_path(top)?;
                    let (sum, kids, _) = ctx.walk(top, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut w, None);
                    Some((sum, kids, w))
                })
                .ok()
                .and_then(|h| h.join().ok()?)
                .unwrap_or_else(|| (Sum::default(), Vec::new(), Worker::new()));
            done.store(true, Relaxed);
            ticker.thread().unpark();
            r
        });
        ctx.report(&mut w);
        total.add(&sum);
        root_worker.merge(w);
        let node = |name: &OsStr, kids| Node { name: name.to_string_lossy().into(), sum: sum.into(), dir: true, kids };
        let kids = match home {
            Some(h) => {
                ctx.errors.fetch_add(1, Relaxed);
                homes += 1;
                // The folders on the way hold only what was read of them.
                h.strip_prefix(&d.mount).into_iter().flatten().rev().fold(kids, |kids, n| vec![node(n, kids)])
            }
            None => kids,
        };
        let mut node = node(d.mount.as_os_str(), kids);
        node.sort_kids();
        trees.push(node);
    }
    if !disks.is_empty() && closed.len() == disks.len() && homes == 0 {
        return Err(format!("Nothing could be read: every disk belongs to somebody else, and reading it would change when its folders were last used. {HINT}"));
    }
    let missed = ctx.missed_changes(&watch_path);
    if !missed.is_empty() {
        let note = |phase: &str| {
            emit(&Out::Progress(ProgressOut { t: "progress", phase: Some(phase), files: ctx.files.load(Relaxed), bytes: ctx.bytes.load(Relaxed), used }));
        };
        // The folders that hold these files are read, and nothing else. If that does not help either, everything is.
        match ctx.old.as_ref().filter(|_| tries > 0).and_then(|o| o.holders(&missed)) {
            Some(dirs) => {
                note(&format!("Reading {} folders again, files in them got another name", dirs.len()));
                plan.again.extend(dirs);
            }
            None => {
                note("Reading everything, a changed file was not found");
                plan.full = Some("a changed file was not found in the folders that changed");
            }
        }
        drop(ctx);
        return run_with(threads, plan, details, tries.saturating_sub(1), emit);
    }
    if let Some(n) = ctx.new.lock().unwrap().take() {
        let _ = n.finish();
    }
    emit(&Out::Progress(ProgressOut {
        t: "progress",
        phase: Some("Checking what is in use"),
        files: ctx.files.load(Relaxed),
        bytes: ctx.bytes.load(Relaxed),
        used,
    }));

    let open = early.unwrap_or_else(|| system::OpenFiles::load(false));
    let mut probes = plan.probes.join().unwrap_or_default();

    let hits = root_worker.hits;
    let mut groups = Vec::new();
    let mut free_worktrees: Vec<PathBuf> = Vec::new();
    // Worktree rules come first in the table, so nested matches can be dropped below.
    for rule in RULES {
        if rule.how == How::Command {
            if let Some(v) = probes.remove(rule.id) {
                groups.push(group(rule, vec![v]));
            }
            continue;
        }
        let mut mine: Vec<&Hit> = hits.iter().filter(|h| std::ptr::eq(h.rule, rule)).collect();
        mine.sort_unstable_by_key(|h| (Reverse(h.sum.bytes), &h.path));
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
    let mut top: Vec<_> = root_worker.top.into_vec();
    top.sort_unstable();
    let top: Vec<TopOut> = top
        .into_iter()
        .map(|Reverse((size, last, p))| TopOut { path: p.to_string_lossy().into_owned(), size, last })
        .collect();
    let kinds: Vec<KindOut> = KINDS.iter().zip(root_worker.kinds).map(|(&name, size)| KindOut { name, size }).collect();
    let disks = system::disks(&mounts);
    emit(&Out::Result(ResultOut {
        t: "result",
        host: system::hostname(),
        os: system::os_name(),
        wsl: system::is_wsl(),
        root: unsafe { libc::geteuid() } == 0,
        time: now,
        quick,
        why,
        again: if quick { plan.again.len() } else { 0 },
        tracks_use: system::tracks_use(&mounts),
        ms: plan.start.elapsed().as_millis() as u64,
        files: total.files,
        unreadable: ctx.errors.load(Relaxed),
        closed,
        disks,
        ages: AgesOut { total: total.bytes, older: total.older },
        kinds,
        groups,
        top,
        ghosts: open.ghosts,
        trees,
    }));
    Ok(())
}

const HINT: &str = "Allow passwordless sudo or add a sudo password for this server, or open a folder of your own.";

/// The mount that `path` lies on.
fn on_disk<'a>(mounts: &'a [system::Mount], path: &Path) -> Option<&'a PathBuf> {
    mounts.iter().filter(|m| path.starts_with(&m.path)).max_by_key(|m| m.path.components().count()).map(|m| &m.path)
}

/// Most entries shown per folder in a close look. The rest is summed up by the page.
const MAX_KIDS: usize = 300;
const MAX_KIDS_BELOW: usize = 40;

/// A close look at one folder: everything in it and one level further down, whatever its size.
pub fn folder(threads: usize, path: &Path, emit: impl Fn(&Out<'_>) + Sync) -> Result<(), String> {
    let plain = path.is_absolute() && std::fs::canonicalize(path).is_ok_and(|p| p == path);
    let meta = lstat_path(path).filter(|m| plain && m.is_dir()).ok_or("This folder is not there any more.")?;
    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    // Windows drives, network folders and /proc are no disks of this server.
    if !on_disk(&mounts, path).is_some_and(|m| disks.iter().any(|d| d.mount == *m)) {
        return Err("This folder is not on a disk of this server.".into());
    }
    if let Err(e) = open_dir(path) {
        return Err(match e.raw_os_error() {
            Some(libc::EPERM) => format!("This folder belongs to somebody else, and reading it would change when it was last used. {HINT}"),
            Some(libc::EACCES) => format!("This user may not open this folder. {HINT}"),
            _ => format!("This folder could not be read: {e}"),
        });
    }
    let start = Instant::now();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let matcher = Matcher::new(vec![]);
    let exact = incremental();
    let Known { mut old, dirty, .. } = Known::load(now, exact, None);
    // A file with a new name somewhere else can have its other names in folders that look unchanged.
    if exact && dirty.as_ref().is_some_and(|d| d.alone(d.stamp).next().is_some()) {
        old = None;
    }
    // The watcher does not hear of writes to mapped files.
    let writing = if exact && old.is_some() { system::OpenFiles::writing_dirs() } else { IdSet::default() };
    let ctx = Ctx {
        now,
        matcher: &matcher,
        mounts: mounts.iter().map(|m| m.path.clone().into()).collect(),
        mount_parents: mounts.iter().filter_map(|m| Some(m.path.parent()?.into())).collect(),
        min_node: 1,
        spare: AtomicIsize::new(threads as isize - 1),
        files: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        errors: AtomicU64::new(0),
        links: Links::default(),
        detail: 2,
        old,
        dirty,
        new: Mutex::default(),
        trust: false,
        details: false,
        writing,
        writing_files: IdSet::default(),
        uppers: vec![],
        met: Mutex::default(),
        stirred: None,
    };
    let in_git = path.components().any(|c| c.as_os_str() == ".git");
    // A deep tree needs more stack than the main thread has.
    let (sum, kids, worker) = std::thread::scope(|s| {
        let walk = std::thread::Builder::new().stack_size(STACK).spawn_scoped(s, || {
            let mut w = Worker::new();
            let (sum, kids, _) = ctx.walk(path, meta.dev, meta.ino, 0, Some(meta.into()), Place::top(true, in_git), &mut w, None);
            (sum, kids, w)
        });
        walk.ok().and_then(|h| h.join().ok())
    })
    .ok_or("The folder could not be read.")?;
    let mut top = worker.top.into_vec();
    top.sort_unstable();
    let top: Vec<TopOut> = top
        .into_iter()
        .take(20)
        .map(|Reverse((size, last, p))| TopOut { path: p.to_string_lossy().into_owned(), size, last })
        .collect();
    let kinds: Vec<KindOut> = KINDS.iter().zip(worker.kinds).map(|(&name, size)| KindOut { name, size }).collect();
    let mut node = Node { name: path.file_name().map_or("/".into(), |n| n.to_string_lossy().into()), sum: sum.into(), dir: true, kids };
    node.sort_kids();
    emit(&Out::Folder(FolderOut {
        t: "folder",
        path: path.to_string_lossy().into_owned(),
        time: now,
        ms: start.elapsed().as_millis() as u64,
        unreadable: ctx.errors.load(Relaxed),
        ages: AgesOut { total: sum.bytes, older: sum.older },
        kinds,
        top,
        node,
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
    use std::os::unix::fs::MetadataExt;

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
            mounts: HashSet::from_iter([app.join("mounted").into()]),
            mount_parents: HashSet::from_iter([app.clone().into()]),
            min_node: MB,
            spare: AtomicIsize::new(3),
            files: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            links: Links::default(),
            detail: 0,
            old: None,
            dirty: None,
            new: Mutex::default(),
            trust: false,
            details: false,
            writing: IdSet::default(),
            writing_files: IdSet::default(),
            uppers: vec![],
            met: Mutex::default(),
                stirred: None,
        };
        fs::create_dir(app.join("mounted")).unwrap();
        fs::write(app.join("mounted/huge"), vec![1u8; 5 << 20]).unwrap();
        let mut w = Worker::new();
        let m = lstat_path(&root).unwrap();
        let (sum, nodes, _) = ctx.walk(&root, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut w, None);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(sum.files, 5);
        assert!(sum.bytes >= 2 << 20 && sum.bytes < 3 << 20, "{}", sum.bytes);
        assert!(sum.older[3] >= 2 << 20);
        let found: Vec<_> = w.hits.iter().map(|h| (h.rule.id, h.path.file_name().unwrap().to_str().unwrap())).collect();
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
        let far = root.join(vec!["d"; 80].join("/"));
        fs::create_dir_all(&far).unwrap();
        fs::write(far.join("big"), vec![1u8; 2 << 20]).unwrap();
        let (cache_path, matcher) = (root.join("cache/folders"), Matcher::new(vec![]));
        // Ten days from now, so everything here counts as quiet.
        let now = fs::metadata(&root).unwrap().mtime() + 10 * DAY;
        let go = || {
            let old = cache::Old::load(&cache_path, 0);
            let ctx = Ctx {
                now,
                matcher: &matcher,
                mounts: HashSet::from_iter([root.join("cache").into()]),
                mount_parents: HashSet::from_iter([root.clone().into()]),
                min_node: MB,
                spare: AtomicIsize::new(0),
                files: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                errors: AtomicU64::new(0),
                links: Links::default(),
                detail: 0,
                old,
                dirty: None,
                new: Mutex::new(cache::New::create(&cache_path, 1, 0, 0).ok()),
                trust: false,
                details: false,
                writing: IdSet::default(),
                writing_files: IdSet::default(),
                uppers: vec![],
                met: Mutex::default(),
                stirred: None,
            };
            let mut w = Worker::new();
            let m = lstat_path(&root).unwrap();
            let (s, nodes, _) = ctx.walk(&root, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut w, None);
            assert_eq!(nodes.len(), 1);
            serde_json::from_str::<Value>(&serde_json::to_string(&json!({"trees": [{"c": nodes}]})).unwrap()).unwrap();
            ctx.new.lock().unwrap().take().unwrap().finish().unwrap();
            (s.bytes, s.files, s.older, s.newest, s.used, w.kinds)
        };
        let first = go();
        assert_eq!(first.1, 3);
        let m = fs::metadata(root.join("a/b")).unwrap();
        let at = |s, n| nanos(s, n);
        let old = cache::Old::load(&cache_path, 0).unwrap();
        assert_eq!(old.get(m.dev(), m.ino(), at(m.mtime(), m.mtime_nsec()), at(m.ctime(), m.ctime_nsec()), true).unwrap().0.files, 1);
        assert_eq!(go(), first);
        fs::write(root.join("a/b/three"), "x").unwrap();
        assert_eq!(go().1, 4);
        fs::remove_dir_all(root.join("a/b")).unwrap();
        assert_eq!(go().1, 2);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn four_threads_find_the_same_as_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/share-{}", std::process::id()));
        // One folder that needs several buffers of names, and small ones on many levels.
        let mut dirs = vec![root.join("tree/flat")];
        for i in 0..6 {
            for depth in 1..12 {
                dirs.push(root.join(format!("tree/s{i}")).join(vec!["d"; depth].join("/")).join("leaf"));
            }
        }
        for (i, d) in dirs.iter().enumerate() {
            fs::create_dir_all(d).unwrap();
            for f in 0..if i == 0 { 7000 } else { 5 } {
                fs::write(d.join(format!("{f:05}-a-name-of-some-length.txt")), vec![1u8; f % 9 * 700]).unwrap();
            }
            fs::hard_link(d.join("00004-a-name-of-some-length.txt"), d.join("again.rs")).unwrap();
        }
        fs::create_dir(root.join("tree/flat/sub")).unwrap();
        fs::write(root.join("tree/flat/large.mp4"), vec![1u8; 2 << 20]).unwrap();
        let tree = root.join("tree");
        let m = lstat_path(&tree).unwrap();
        let matcher = Matcher::new(vec![]);
        let saved = root.join("folders");
        let scan = |spare: isize| {
            let ctx = Ctx {
                now: m.mtime + 10 * DAY,
                matcher: &matcher,
                mounts: HashSet::default(),
                mount_parents: HashSet::default(),
                min_node: 30_000,
                spare: AtomicIsize::new(spare),
                files: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                errors: AtomicU64::new(0),
                links: Links::default(),
                detail: 0,
                old: None,
                dirty: None,
                new: Mutex::new(cache::New::create(&saved, 1, 0, 0).ok()),
                trust: false,
                details: true,
                writing: IdSet::default(),
                writing_files: IdSet::default(),
                uppers: vec![],
                met: Mutex::default(),
                stirred: None,
            };
            let mut w = Worker::new();
            let (sum, kids, _) = ctx.walk(&tree, m.dev, m.ino, 0, Some(m.into()), Place::top(true, false), &mut w, None);
            assert_eq!(ctx.spare.load(Relaxed), spare);
            ctx.new.lock().unwrap().take().unwrap().finish().unwrap();
            let old = cache::Old::load(&saved, 0).unwrap();
            let mut records = vec![];
            for d in dirs.iter().flat_map(|d| d.ancestors().take_while(|d| d.starts_with(&tree))) {
                let m = lstat_path(d).unwrap();
                let mut f = old.get_unchecked(m.dev, m.ino, true).unwrap().0;
                f.subs.sort_by(|a, b| a.name.cmp(&b.name));
                f.live.sort_by(|a, b| a.name.cmp(&b.name));
                records.push((f, old.whole(m.dev, m.ino)));
            }
            let mut top: Vec<_> = w.top.into_iter().map(|x| x.0).collect();
            top.sort();
            let mut node = Node { name: "".into(), sum: sum.into(), dir: true, kids };
            node.sort_kids();
            (serde_json::to_string(&node).unwrap(), (sum.bytes, sum.files, sum.older, sum.idle, sum.read), w.kinds, top, records)
        };
        let look = |threads| {
            let out = Mutex::new(Value::Null);
            folder(threads, &tree, |v| *out.lock().unwrap() = serde_json::to_value(v).unwrap()).unwrap();
            let mut v = out.into_inner().unwrap();
            for k in ["ms", "time"] {
                v[k].take();
            }
            v
        };
        let (one, close) = (scan(0), look(1));
        for _ in 0..10 {
            assert!(scan(3) == one);
            assert_eq!(look(4), close);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_very_deep_tree_is_read_to_the_end() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/deep-{}", std::process::id()));
        let deep = root.join(vec!["d"; 1900].join("/"));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f"), "x").unwrap();
        let out = Mutex::new(Value::Null);
        let r = folder(1, &root, |v| *out.lock().unwrap() = serde_json::to_value(v).unwrap());
        // The standard library keeps every level open while it deletes, which are too many here.
        std::process::Command::new("rm").arg("-rf").arg(&root).status().unwrap();
        r.unwrap();
        assert_eq!(out.into_inner().unwrap()["node"]["f"], 1);
    }

    #[test]
    fn a_bounded_list_equals_sorting_everything() {
        let mut x = 7u64;
        let mut rnd = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        for _ in 0..400 {
            let limit = 1 + rnd(12) as usize;
            let mut all: Vec<Node> = (0..rnd(200))
                .map(|i| {
                    // Few different values, so that many are equal.
                    let bytes = rnd(4) * 4096 + rnd(3) / 2 * (MB + rnd(3) * 4096);
                    let sum = Sum { files: rnd(4), bytes, ..Default::default() };
                    Node { name: format!("n{i}").into(), sum: sum.into(), dir: false, kids: vec![] }
                })
                .collect();
            let mut best = Best::new(limit);
            for n in &all {
                if best.wants(n.sum.bytes, n.sum.files, n.name.as_bytes()) {
                    best.push(Node { name: n.name.clone(), sum: n.sum, dir: false, kids: vec![] });
                }
                assert!(best.list.len() <= 2 * limit && best.large.len() <= 3 * limit);
            }
            let got: Vec<_> = best.finish().into_iter().map(|n| n.name).collect();
            all.sort_by(|a, b| {
                let rank = |k: &Node| (Reverse(k.sum.files), k.sum.bytes >= MB, Reverse(k.sum.bytes));
                rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
            });
            let rest = all.split_off(limit.min(all.len()));
            all.extend(rest.into_iter().filter(|k| k.sum.bytes >= MB));
            all.sort_by(by_size);
            all.truncate(2 * limit);
            assert_eq!(got, all.into_iter().map(|n| n.name).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_backup_run_is_not_use() {
        let files = |idle, read| Sum { idle, read, ..Default::default() };
        assert!(files(28_000, 28_000).swept() && files(100, 95).swept());
        assert!(!files(10_000, 2_200).swept() && !files(1, 1).swept());
    }

    #[test]
    fn a_search_does_not_make_an_old_version_look_used() {
        let matcher = Matcher::new(vec!["/home/u".into()]);
        let last = |path: &str, files, dir: bool| {
            let rule = matcher.find_known(Path::new(path), Some(!dir)).unwrap();
            let sum = Sum { files, newest: 100, used: 900, idle: 100, read: 25, ..Default::default() };
            let hit = Hit { rule, path: path.into(), dir, sum };
            let v = item(&hit, &system::OpenFiles::default(), &[&hit]);
            (v["last"].as_i64().unwrap(), v["swept"] == json!(true))
        };
        assert_eq!(last("/home/u/.vscode-server/cli/servers/Stable-abc", 3000, true), (100, true));
        assert_eq!(last("/home/u/.local/share/cursor-agent/versions/1", 1, true), (100, true));
        assert_eq!(last("/home/u/.local/share/claude/versions/2.1.0", 1, false), (900, false));
        assert_eq!(last("/home/u/.npm/_cacache", 3000, true), (900, false));
    }

    #[test]
    fn the_newest_version_stays_whatever_was_read_last() {
        let matcher = Matcher::new(vec!["/home/u".into()]);
        let hit = |name: &str, newest, used| {
            let path = PathBuf::from(format!("/home/u/.vscode-server/cli/servers/Stable-{name}"));
            let rule = matcher.find_known(&path, Some(false)).unwrap();
            Hit { rule, path, dir: true, sum: Sum { files: 9, newest, used, ..Default::default() } }
        };
        let (old, new) = (hit("old", 100, 900), hit("new", 200, 300));
        let blocked = |h: &Hit| item(h, &system::OpenFiles::default(), &[&old, &new])["blocked"].clone();
        assert_eq!((blocked(&old), blocked(&new)), (Value::Null, json!("newest version, kept")));
    }

    #[test]
    fn reading_a_folder_leaves_its_access_date() {
        let root = std::env::temp_dir().join(format!("diskbroom-atime-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        fs::File::open(&root).unwrap().set_times(fs::FileTimes::new().set_accessed(old)).unwrap();
        let r = folder(1, &root, |_| ());
        let seen = fs::metadata(&root).unwrap().atime();
        fs::remove_dir_all(&root).unwrap();
        r.unwrap();
        assert_eq!(seen, 1_000_000);
    }

    #[test]
    fn kind_classifies_extensions_and_versioned_shared_libs() {
        assert_eq!(kind(b"movie.MKV"), 0);
        assert_eq!(kind(b"photo.WebP"), 1);
        assert_eq!(kind(b"archive.tar.gz"), 2);
        assert_eq!(kind(b"data.sqlite3"), 3);
        assert_eq!(kind(b"app.log"), 4);
        assert_eq!(kind(b"main.rs"), 5);
        assert_eq!(kind(b"libfoo.so.1.2"), 6);
        assert_eq!(kind(b"model.safetensors"), 7);
        assert_eq!(kind(b"README"), 8);
    }

    #[test]
    fn a_close_look_lists_small_things_two_levels_deep() {
        // Not in the temp folder, which can be a memory disk.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/look-{}", std::process::id()));
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::write(root.join("a/b/c/deep"), vec![1u8; 9000]).unwrap();
        fs::write(root.join("small"), "x").unwrap();
        let out = Mutex::new(Value::Null);
        let r = folder(2, &root, |v| *out.lock().unwrap() = serde_json::to_value(v).unwrap());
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

    #[test]
    fn a_watched_quick_walk_sees_open_files_grow_and_new_links() {
        let root = std::env::temp_dir().join(format!("diskbroom-wcache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bigdir")).unwrap();
        fs::create_dir_all(root.join("link_a")).unwrap();
        fs::create_dir_all(root.join("link_b")).unwrap();
        fs::create_dir_all(root.join("recent")).unwrap();
        fs::write(root.join("bigdir/huge.log"), vec![1u8; 2 << 20]).unwrap();
        fs::write(root.join("link_a/shared.bin"), vec![2u8; 2 << 20]).unwrap();
        fs::hard_link(root.join("link_a/shared.bin"), root.join("link_b/shared.bin")).unwrap();
        fs::write(root.join("recent/fresh.txt"), vec![3u8; 8192]).unwrap();
        let (cache_path, watch_path, matcher) = (
            root.join("cache/folders"),
            root.join("cache/watch.state"),
            Matcher::new(vec![]),
        );
        let root_meta = fs::metadata(&root).unwrap();
        let dev = root_meta.dev();
        let now = root_meta.mtime() + 60; // recent/fresh.txt is only 60s old (not quiet), but settled (> 2s)
        let session = 777u64;
        // Write a valid watcher state covering `dev` with zero dirty folders, holding its lock.
        fs::create_dir_all(watch_path.parent().unwrap()).unwrap();
        let _lock = watch::acquire_lock_for_test(&watch_path);
        watch::write_state_for_test(&watch_path, session, &[dev], 1, &[], &[]);

        let run_once = |use_old: bool| {
            let old = use_old.then(|| cache::Old::load(&cache_path, 0)).flatten();
            let dirty = old.as_ref().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, 0));
            let ctx = Ctx {
                now,
                matcher: &matcher,
                mounts: HashSet::from_iter([root.join("cache").into()]),
                mount_parents: HashSet::from_iter([root.clone().into()]),
                min_node: MB,
                spare: AtomicIsize::new(0),
                files: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                errors: AtomicU64::new(0),
                links: Links::default(),
                detail: 0,
                old,
                dirty,
                new: Mutex::new(cache::New::create(&cache_path, 1, session, 0).ok()),
                trust: false,
                details: false,
                writing: IdSet::default(),
                writing_files: IdSet::default(),
                uppers: vec![],
                met: Mutex::default(),
                stirred: None,
            };
            let mut w = Worker::new();
            let m = lstat_path(&root).unwrap();
            let (s, _nodes, _) = ctx.walk(&root, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut w, None);
            ctx.new.lock().unwrap().take().unwrap().finish().unwrap();
            let mut top: Vec<_> = w.top.into_vec().into_iter().map(|Reverse((sz, _, p))| (sz, p)).collect();
            top.sort();
            (s.bytes, s.files, s.older, w.kinds, top)
        };

        let full = run_once(false);
        assert_eq!(full.1, 4);
        // All of these come from the cache.
        let cached = cache::Old::load(&cache_path, 0).unwrap();
        for sub in ["bigdir", "link_a", "link_b", "recent"] {
            let m = fs::metadata(root.join(sub)).unwrap();
            assert_eq!(cached.get_unchecked(m.dev(), m.ino(), true).expect(sub).0.live.len(), 1);
        }
        let quick = run_once(true);
        assert_eq!(quick, full);
        // A program that keeps a file open changes nothing on its folder.
        for f in ["bigdir/huge.log", "recent/fresh.txt"] {
            std::io::Write::write_all(&mut fs::OpenOptions::new().append(true).open(root.join(f)).unwrap(), &vec![5u8; 3 << 20]).unwrap();
        }
        let grown = run_once(true);
        assert!(grown.0 >= full.0 + (6 << 20));
        assert_eq!(grown, run_once(false));

        let recent_ino = fs::metadata(root.join("recent")).unwrap().ino();
        fs::write(root.join("recent/added.txt"), vec![4u8; 4096]).unwrap();
        watch::write_state_for_test(&watch_path, session, &[dev], 2, &[(dev, recent_ino, 2)], &[]);
        let after_change = run_once(true);
        assert_eq!(after_change.1, 5);
        assert!(after_change.0 > grown.0);

        fs::remove_dir_all(&root).unwrap();
    }

    fn blank(matcher: &Matcher, now: i64) -> Ctx<'_> {
        Ctx {
            now,
            matcher,
            mounts: HashSet::default(),
            mount_parents: HashSet::default(),
            min_node: MB,
            spare: AtomicIsize::new(0),
            files: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            links: Links::default(),
            detail: 0,
            trust: false,
            details: true,
            old: None,
            dirty: None,
            new: Mutex::new(None),
            writing: IdSet::default(),
            writing_files: IdSet::default(),
            uppers: vec![],
            met: Mutex::default(),
            stirred: None,
        }
    }

    #[test]
    fn many_deleted_files_cost_no_full_scan_but_one_that_lives_does() {
        let state = std::env::temp_dir().join(format!("diskbroom-unmet-{}.state", std::process::id()));
        let _lock = watch::acquire_lock_for_test(&state);
        let sock = std::os::unix::net::UnixListener::bind(state.with_extension("sock")).unwrap();
        std::thread::spawn(move || sock.incoming().flatten().for_each(|mut c| drop(std::io::Write::write_all(&mut c, b"ok"))));
        let matcher = Matcher::new(vec![]);
        const ALONE: u64 = 1 << 63;
        for n in [0, 1, 10_000] {
            for lives in [false, true] {
                let file = |i| (1, i, 5 | ALONE);
                let (gone, met): (Vec<_>, Vec<_>) = ((0..n).map(|i| file(100 + i)).collect(), (0..n).map(|i| file(1_000_000 + i)).collect());
                let live: Vec<_> = lives.then_some(file(99)).into_iter().chain(met.iter().copied()).collect();
                let all = [&gone[..], &live].concat();
                watch::write_state_for_test(&state, 777, &[1], 5, &[], &all);
                let dir = state.with_extension("cache");
                cache::New::create(&dir, 1, 777, 1).unwrap().finish().unwrap();
                let ctx = Ctx { trust: true, old: cache::Old::load(&dir, 0), dirty: watch::DirtySet::load(&state, 777, 1), ..blank(&matcher, 0) };
                assert!(ctx.old.is_some() && ctx.dirty.is_some());
                ctx.met.lock().unwrap().extend(met.iter().map(|a| ((a.0, a.1), (1, 1))));
                // The watcher drops the deleted ones.
                watch::write_state_for_test(&state, 777, &[1], 6, &[], &live);
                let start = Instant::now();
                assert_eq!(!ctx.missed_changes(&state).is_empty(), lives, "{n} deleted");
                eprintln!("{n} deleted, one lives: {lives}: {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
                // When all of them live, all are looked for.
                watch::write_state_for_test(&state, 777, &[1], 6, &[], &all);
                assert_eq!(!ctx.missed_changes(&state).is_empty(), lives || n > 0);
                // A walk that met them needs no second look.
                ctx.met.lock().unwrap().extend(all.iter().map(|a| ((a.0, a.1), (1, 1))));
                assert!(ctx.missed_changes(&state).is_empty());
                let _ = fs::remove_file(&dir);
            }
        }
        let _ = fs::remove_file(state.with_extension("sock"));
        let _ = fs::remove_file(&state);
    }

    #[test]
    fn small_folders_beside_a_listed_one_are_taken_from_one_record() {
        let root = std::env::temp_dir().join(format!("diskbroom-rest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let top = root.join("top");
        for d in ["a/in", "b", "c", "listed"] {
            fs::create_dir_all(top.join(d)).unwrap();
            fs::write(top.join(d).join("f"), vec![1u8; 9000]).unwrap();
        }
        fs::write(top.join("listed/large"), vec![1u8; 2 << 20]).unwrap();
        fs::hard_link(top.join("c/f"), top.join("listed/link")).unwrap();
        unsafe { libc::sync() };
        let (cache_path, watch_path) = (root.join("state/folders"), root.join("state/watch.state"));
        fs::create_dir_all(root.join("state")).unwrap();
        let _lock = watch::acquire_lock_for_test(&watch_path);
        let id = |p: &str| fs::metadata(top.join(p)).map(|m| (m.dev(), m.ino())).unwrap();
        let (dev, ino) = id("");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + 60;
        let matcher = Matcher::new(vec![]);
        let walk_once = |trust: bool, save: bool, dirs: &[(u64, u64, u64)], files: &[(u64, u64, u64)]| {
            watch::write_state_for_test(&watch_path, 777, &[dev], 9, dirs, files);
            let old = trust.then(|| cache::Old::load(&cache_path, 0)).flatten();
            let dirty = old.as_ref().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, o.stamp));
            let mut ctx = Ctx {
                trust: dirty.is_some() || save,
                old,
                dirty,
                new: Mutex::new(save.then(|| cache::New::create(&cache_path, 1, 777, 1).ok()).flatten()),
                ..blank(&matcher, now)
            };
            if let (Some(old), Some(dirty)) = (&ctx.old, &ctx.dirty) {
                ctx.stirred = Stirred::new(old, dirty, (&ctx.writing_files, &ctx.writing), std::iter::empty());
            }
            let mut w = Worker::new();
            let m = lstat_path(&top).unwrap();
            let (s, kids, _) = ctx.walk(&top, m.dev, m.ino, 0, Some(m.into()), Place::top(true, false), &mut w, None);
            if let Some(n) = ctx.new.lock().unwrap().take() {
                n.finish().unwrap();
            }
            (json!([s.bytes, s.files, s.older, s.newest, s.used, s.idle, s.read, w.kinds]), s.bytes, kids.len())
        };
        let first = walk_once(false, true, &[], &[]);
        let saved = cache::Old::load(&cache_path, 0).unwrap();
        let rest = saved.whole(dev, ino).expect("no record");
        assert!(rest.plain);
        // The one with a link stays out.
        let mut others: Vec<_> = rest.subs.iter().map(|s| s.name.as_slice()).collect();
        others.sort_unstable();
        assert_eq!(others, [b"c".as_slice(), b"listed"]);
        assert_eq!(walk_once(true, false, &[], &[]), first);
        // Nobody reported this change, so the old size shows that the record was used.
        fs::write(top.join("b/f"), vec![1u8; 200_000]).unwrap();
        unsafe { libc::sync() };
        assert_eq!(walk_once(true, false, &[], &[]), first);
        let full = walk_once(false, false, &[], &[]);
        assert_eq!(full.1, first.1 + 200_000u64.next_multiple_of(4096) - 9000u64.next_multiple_of(4096));
        let b = id("b");
        assert_eq!(walk_once(true, false, &[(b.0, b.1, 5)], &[]), full);
        // Through its name in the listed folder, a file grows that lies in another one as well.
        fs::write(top.join("listed/link"), vec![1u8; 300_000]).unwrap();
        unsafe { libc::sync() };
        let (l, f, full) = (id("listed"), id("c/f"), walk_once(false, false, &[], &[]));
        let quick = walk_once(true, false, &[(b.0, b.1, 5), (l.0, l.1, 6)], &[(f.0, f.1, 6)]);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(quick, full);
    }

    #[test]
    fn symlinked_marker_file_keeps_whole_quick_walk_exact() {
        let root = std::env::temp_dir().join(format!("diskbroom-symmark-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let work = home.join("work");
        let proj = work.join("proj");
        let target = proj.join("target");
        let outside = root.join("outside");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(proj.join("old.rs"), vec![1u8; 4096]).unwrap();
        fs::write(target.join("build.o"), vec![2u8; 16384]).unwrap();
        // Backdate old.rs so target/build.o is strictly newer.
        let old_ts = |path: &Path, days: i64| {
            let now_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
            let t = libc::timespec { tv_sec: now_s - days * DAY, tv_nsec: 0 };
            let c = CString::new(path.as_os_str().as_bytes()).unwrap();
            unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [t, t].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        };
        old_ts(&proj.join("old.rs"), 100);
        old_ts(&target.join("build.o"), -1);
        // Dangling symlink Cargo.toml -> outside/Cargo.toml (does not exist yet).
        std::os::unix::fs::symlink(outside.join("Cargo.toml"), proj.join("Cargo.toml")).unwrap();
        old_ts(&proj.join("Cargo.toml"), 100);

        let (cache_path, watch_path) = (root.join("state/folders"), root.join("state/watch.state"));
        fs::create_dir_all(watch_path.parent().unwrap()).unwrap();
        let dev = fs::metadata(&root).unwrap().dev();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + 60;
        let session = 777u64;
        let _lock = watch::acquire_lock_for_test(&watch_path);
        watch::write_state_for_test(&watch_path, session, &[dev], 1, &[], &[]);
        let matcher = Matcher::new(vec![home.to_str().unwrap().into()]);

        let walk_once = |trust: bool, save: bool| {
            let old = trust.then(|| cache::Old::load(&cache_path, 0)).flatten();
            let dirty = old.as_ref().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, o.stamp));
            let mut ctx = Ctx {
                trust: trust && dirty.is_some(),
                old,
                dirty,
                new: Mutex::new((trust && save).then(|| cache::New::create(&cache_path, 1, session, 1).ok()).flatten()),
                ..blank(&matcher, now)
            };
            if ctx.trust && !save && let (Some(old), Some(dirty)) = (&ctx.old, &ctx.dirty) {
                ctx.stirred = Stirred::new(old, dirty, (&ctx.writing_files, &ctx.writing), std::iter::empty());
            }
            let mut w = Worker::new();
            let m = lstat_path(&home).unwrap();
            let (s, _, _) = ctx.walk(&home, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut w, None);
            if let Some(n) = ctx.new.lock().unwrap().take() {
                n.finish().unwrap();
            }
            (s.bytes, s.files, s.newest, s.used)
        };

        // Scan 1: populates cache + Whole for `work`.
        walk_once(true, true);
        let cached = cache::Old::load(&cache_path, 0).unwrap();
        let wm = fs::metadata(&work).unwrap();
        assert!(cached.whole(wm.dev(), wm.ino()).is_some(), "work should be cached as Whole");

        // Create the symlink target outside `work`; neither `work` nor `proj` is dirty.
        fs::write(outside.join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();

        let quick = walk_once(true, false);
        let full = walk_once(false, false);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(quick, full, "quick scan diverged from full scan when symlinked Cargo.toml target appeared");
    }

    #[test]
    fn corrupt_truncated_and_old_dbcache6_fall_back_safely() {
        let root = std::env::temp_dir().join(format!("diskbroom-corrupt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tree = root.join("tree");
        let sub = tree.join("a/b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("f.txt"), vec![1u8; 8192]).unwrap();
        let (cache_path, watch_path) = (root.join("state/folders"), root.join("state/watch.state"));
        fs::create_dir_all(watch_path.parent().unwrap()).unwrap();
        let dev = fs::metadata(&root).unwrap().dev();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + 60;
        let session = 777u64;
        let _lock = watch::acquire_lock_for_test(&watch_path);
        watch::write_state_for_test(&watch_path, session, &[dev], 1, &[], &[]);
        let matcher = Matcher::new(vec![]);

        let run = |trust: bool, save: bool| {
            let old = trust.then(|| cache::Old::load(&cache_path, 0)).flatten();
            let dirty = old.as_ref().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, o.stamp));
            let mut ctx = Ctx {
                trust: trust && dirty.is_some(),
                old,
                dirty,
                new: Mutex::new((trust && save).then(|| cache::New::create(&cache_path, 1, session, 1).ok()).flatten()),
                ..blank(&matcher, now)
            };
            if ctx.trust && !save && let (Some(old), Some(dirty)) = (&ctx.old, &ctx.dirty) {
                ctx.stirred = Stirred::new(old, dirty, (&ctx.writing_files, &ctx.writing), std::iter::empty());
            }
            let mut w = Worker::new();
            let m = lstat_path(&tree).unwrap();
            let (s, _, _) = ctx.walk(&tree, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut w, None);
            if let Some(n) = ctx.new.lock().unwrap().take() {
                n.finish().unwrap();
            }
            (s.bytes, s.files)
        };

        let expected = run(true, true);
        let good = fs::read(&cache_path).unwrap();

        // 1. Old dbcache6 format must be rejected.
        let mut old_fmt = good.clone();
        old_fmt[..8].copy_from_slice(b"dbcache6");
        fs::write(&cache_path, &old_fmt).unwrap();
        assert!(cache::Old::load(&cache_path, 0).is_none());
        assert_eq!(run(true, false), expected);

        // 2. Truncated at various lengths.
        for cut in [0usize, 1, 7, 32, 59, good.len() / 2, good.len() - 1] {
            fs::write(&cache_path, &good[..cut]).unwrap();
            assert!(cache::Old::load(&cache_path, 0).is_none(), "cut {cut} should fail load");
            assert_eq!(run(true, false), expected);
        }

        // 3. Flipped byte in header, record, index, and footer.
        for pos in [0, 10, 40, good.len() / 2, good.len() - 12, good.len() - 1] {
            let mut bad = good.clone();
            bad[pos] ^= 0x5a;
            fs::write(&cache_path, &bad).unwrap();
            assert_eq!(run(true, false), expected, "flip at {pos} broke parity");
        }

        let _ = fs::remove_dir_all(&root);
    }

    fn sparse(p: &Path) {
        fs::File::create(p).unwrap().set_len(MB).unwrap();
    }

    /// Bytes and files in `dir` without its subfolders, asked one by one.
    fn one_by_one(dir: &Path) -> (u64, u64) {
        let mut seen = HashSet::new();
        let files = fs::read_dir(dir).unwrap().map(|e| fs::symlink_metadata(e.unwrap().path()).unwrap()).filter(|m| !m.is_dir());
        files.fold((0, 0), |(b, n), m| (b + if m.nlink() == 1 || seen.insert(m.ino()) { m.blocks() * 512 } else { 0 }, n + 1))
    }

    #[test]
    fn files_that_may_lack_blocks_share_a_wait_and_none_is_lost() {
        let root = std::env::temp_dir().join(format!("diskbroom-sparse-{}", std::process::id()));
        let matcher = Matcher::new(vec![]);
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        for n in [1, 63, 64, 65, 129, 500, 511, 512, 513, 1025] {
            for mixed in [false, true] {
                let _ = fs::remove_dir_all(&root);
                fs::create_dir_all(&root).unwrap();
                for i in 0..n {
                    sparse(&root.join(format!("s{i}")));
                    if mixed && i % 7 == 3 {
                        fs::write(root.join(format!("f{i}")), vec![1; 5000 + i]).unwrap();
                        fs::create_dir(root.join(format!("d{i}"))).unwrap();
                        fs::write(root.join(format!("d{i}/in")), [1; 10]).unwrap();
                        std::os::unix::fs::symlink("/etc/passwd", root.join(format!("l{i}"))).unwrap();
                        fs::hard_link(root.join(format!("f{i}")), root.join(format!("h{i}"))).unwrap();
                        fs::hard_link(root.join(format!("s{i}")), root.join(format!("z{i}"))).unwrap();
                    }
                }
                let ctx = blank(&matcher, now());
                let (mut w, fd) = (Worker::new(), open_dir(&root).unwrap());
                let mut names = 0;
                while Ctx::next_names(fd.as_raw_fd(), &mut w) > 0 {
                    names += w.entries.len();
                    let ask = |e: &(u64, usize, usize)| fstatat_raw(fd.as_raw_fd(), w.dent_buf[e.1..].as_ptr().cast()).unwrap();
                    let mut at = 0;
                    while at < w.entries.len() {
                        let first = ask(&w.entries[at]);
                        if !ctx.may_lack_blocks(&first) {
                            at += 1;
                            continue;
                        }
                        let row = w.entries[at..].iter().take_while(|e| ask(e).is_file()).count();
                        let got = ctx.ask_again(fd.as_raw_fd(), &w.dent_buf, &w.entries[at..], first);
                        assert_eq!(got.len(), if row >= RETRY_BATCH { RETRY_BATCH } else { (row + 1).min(w.entries.len() - at) }, "{row} of {n}");
                        assert!(got.iter().zip(&w.entries[at..]).all(|(m, e)| m.unwrap().ino == e.0));
                        at += got.len();
                    }
                }
                assert_eq!(names, fs::read_dir(&root).unwrap().count());
                let m = lstat_path(&root).unwrap();
                let (sum, ..) = ctx.walk(&root, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut Worker::new(), None);
                let (mut bytes, mut files) = one_by_one(&root);
                for d in fs::read_dir(&root).unwrap().map(|e| e.unwrap()).filter(|e| e.file_type().unwrap().is_dir()) {
                    let (b, f) = one_by_one(&d.path());
                    (bytes, files) = (bytes + b + d.metadata().unwrap().blocks() * 512, files + f);
                }
                assert_eq!((sum.bytes, sum.files), (bytes, files), "{n} {mixed}");
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_second_look_takes_what_lies_there_now() {
        let root = std::env::temp_dir().join(format!("diskbroom-second-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let names = ["grown", "file", "folder", "link", "gone", "same"];
        let (mut buf, mut entries) = (vec![], vec![]);
        for n in names {
            sparse(&root.join(n));
            entries.push((0, buf.len(), n.len()));
            buf.extend([n.as_bytes(), b"\0"].concat());
        }
        let first = names.map(|n| lstat_path(&root.join(n)).unwrap());
        fs::write(root.join("grown"), vec![1; 9000]).unwrap();
        fs::write(root.join("new"), vec![1; 5000]).unwrap();
        fs::rename(root.join("new"), root.join("file")).unwrap();
        for n in ["folder", "link", "gone"] {
            fs::remove_file(root.join(n)).unwrap();
        }
        fs::create_dir(root.join("folder")).unwrap();
        std::os::unix::fs::symlink("same", root.join("link")).unwrap();
        let (matcher, fd) = (Matcher::new(vec![]), open_dir(&root).unwrap());
        let ctx = blank(&matcher, first[0].touched());
        let look = |i: usize| ctx.ask_again(fd.as_raw_fd(), &buf, &entries[i..=i], first[i])[0].unwrap();
        for (i, n) in names.iter().enumerate().filter(|(_, n)| **n != "gone") {
            let (got, real) = (look(i), lstat_path(&root.join(n)).unwrap());
            assert_eq!((got.ino, got.mode, got.blocks, got.size), (real.ino, real.mode, real.blocks, real.size), "{n}");
        }
        assert!(look(0).ino == first[0].ino && look(0).blocks > 0 && look(2).is_dir() && !look(3).is_file());
        // One that is gone counts as it was a moment ago, one that was gone at the first look does not count.
        assert_eq!((look(4).ino, look(4).blocks), (first[4].ino, 0));
        let row = ctx.ask_again(fd.as_raw_fd(), &buf, &[entries[5], entries[4], entries[0]], first[5]);
        assert!(row.len() == 2 && row[1].is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn files_that_grow_and_change_during_a_walk_do_no_harm() {
        let root = std::env::temp_dir().join(format!("diskbroom-moving-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let place = |i: usize| root.join(format!("s{i}"));
        (0..200).for_each(|i| sparse(&place(i)));
        let matcher = Matcher::new(vec![]);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let walk = || {
            let m = lstat_path(&root).unwrap();
            blank(&matcher, now).walk(&root, m.dev, m.ino, 0, Some(m.into()), Place::top(false, false), &mut Worker::new(), None).0
        };
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in (0..).take_while(|_| !stop.load(Relaxed)) {
                    let p = place(i % 100);
                    match i % 3 {
                        0 => fs::write(&p, vec![1; 8192]).unwrap(),
                        1 => sparse(&p),
                        _ => {
                            // Takes the place of the old one without a moment in which there is none.
                            sparse(&root.join("next"));
                            fs::rename(root.join("next"), &p).unwrap();
                        }
                    }
                }
            });
            let sums: Vec<_> = (0..200).map(|_| walk()).collect();
            stop.store(true, Relaxed);
            assert!(sums.iter().all(|s| (100..=202).contains(&s.files) && s.bytes <= 202 * 8192));
        });
        let sum = walk();
        assert_eq!((sum.bytes, sum.files), one_by_one(&root));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cross_dev_sub_is_not_folded_into_whole_on_clean_recall() {
        let root = std::env::temp_dir().join(format!("diskbroom-subvol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let parent = root.join("parent");
        let subvol = parent.join("subvol");
        fs::create_dir_all(&subvol).unwrap();
        fs::write(subvol.join("a.bin"), vec![1u8; 4096]).unwrap();
        let pm = lstat_path(&parent).unwrap();
        let sm = lstat_path(&subvol).unwrap();
        let fake_subvol_dev = pm.dev.wrapping_add(999);
        let (cache_path, watch_path) = (root.join("state/folders"), root.join("state/watch.state"));
        fs::create_dir_all(watch_path.parent().unwrap()).unwrap();
        let session = 777u64;
        let _lock = watch::acquire_lock_for_test(&watch_path);
        // Watcher watches pm.dev (btrfs root), NOT synthetic fake_subvol_dev.
        watch::write_state_for_test(&watch_path, session, &[pm.dev], 1, &[], &[]);

        // Write a cache entry as produced by remember() when subvol had cm.dev == fake_subvol_dev != pm.dev.
        let matcher = Matcher::new(vec![]);
        let now = pm.mtime + 60;
        let ctx_save = Ctx {
            new: Mutex::new(cache::New::create(&cache_path, 1, session, 1).ok()),
            ..blank(&matcher, now)
        };
        let mut fake_sm = sm;
        fake_sm.dev = fake_subvol_dev;
        let sub_entry = SubEntry { name: OsString::from("subvol"), ino: sm.ino, own: sm.own_bytes(), meta: Some(fake_sm.into()), same: true };
        ctx_save.remember(&pm.into(), 0, true, &Sum::default(), [0; 9], &[sub_entry], vec![], vec![]);
        ctx_save.new.lock().unwrap().take().unwrap().finish().unwrap();

        // Now recall `parent` when watcher reports pm.dev clean.
        // For a cross-dev child (like an unmounted btrfs subvolume), recall MUST NOT skip lstat (meta: None),
        // because walk() assumes `meta.map_or(dev, |m| m.dev)` and would treat subvol as being on parent's dev!
        let old = cache::Old::load(&cache_path, 0);
        let dirty = old.as_ref().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, o.stamp));
        let ctx_read = Ctx {
            trust: true,
            old,
            dirty,
            ..blank(&matcher, now)
        };
        let mut sum = Sum::default();
        let mut kinds = [0u64; 9];
        let mut nodes = Best::new(10);
        let mut w = Worker::new();
        // One nanosecond is enough to tell a changed folder.
        for changed in [Stat { mtime_nsec: pm.mtime_nsec ^ 1, ..pm }, Stat { ctime_nsec: pm.ctime_nsec ^ 1, ..pm }] {
            assert!(ctx_read.recall(&parent, pm.dev, pm.ino, 0, Some(&changed.into()), false, Place::top(false, false), &mut sum, &mut kinds, &mut nodes, &mut w).is_none());
        }
        let rec = ctx_read.recall(&parent, pm.dev, pm.ino, 0, Some(&pm.into()), false, Place::top(false, false), &mut sum, &mut kinds, &mut nodes, &mut w).unwrap();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(rec.subs.len(), 1);
        assert!(rec.subs[0].meta.is_some(), "cross-dev child (e.g. btrfs subvolume) must be lstat'd so child_dev is not silently set to parent dev");
    }

    /// Random changes under a real watcher. After each round a trusted quick walk must equal a walk of everything.
    /// Needs root for the watcher: `sudo -E cargo test --release -- --ignored random_changes`.
    /// `DISKBROOM_FUZZ_DIR` picks the disk, `DISKBROOM_FUZZ_ROUNDS` the length.
    #[test]
    #[ignore]
    fn random_changes_keep_a_trusted_quick_walk_exact() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(unsafe { libc::geteuid() }, 0, "the watcher needs root");
        let base = std::env::var_os("DISKBROOM_FUZZ_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let rounds: usize = std::env::var("DISKBROOM_FUZZ_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
        let seed: u64 = std::env::var("DISKBROOM_FUZZ_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(7);
        let root = base.join(format!("diskbroom-fuzz-{}", std::process::id()));
        let tree = root.join("t");
        fs::create_dir_all(&tree).unwrap();
        // On another disk, because the walk does not meet these files.
        let state = std::env::temp_dir().join(format!("diskbroom-fuzz-state-{}", std::process::id()));
        fs::create_dir_all(&state).unwrap();
        let (cache_path, watch_path) = (state.join("folders"), state.join("watch.state"));
        watch::start_for_test(&watch_path, &tree);
        while watch::DirtySet::active_session(&watch_path) == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut x = seed;
        let mut rnd = move |n: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % n.max(1)
        };
        // Odd seeds take folders as a whole, under a rule or in a home with projects.
        let (wholes, claimed, home) = (seed % 2 == 1, seed % 4 == 1, seed % 4 == 3);
        let folder_name = |made: usize| match made % 7 {
            i @ 0..5 if home => ["node_modules", "target", ".next", ".cache", ".git"][i].to_string(),
            _ => format!("s{made}"),
        };
        let old_time = |p: &Path, days: i64| {
            let t = libc::timespec { tv_sec: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 - days * DAY - DAY / 2, tv_nsec: 0 };
            let c = CString::new(p.as_os_str().as_bytes()).unwrap();
            unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [t, t].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        };
        // Everything under the tree, read fresh each time, so the changes stay valid.
        let list = |want_dirs: bool| {
            let mut out = vec![];
            let mut todo = vec![tree.clone()];
            while let Some(d) = todo.pop() {
                for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                    let p = e.path();
                    if e.file_type().unwrap().is_dir() {
                        todo.push(p.clone());
                        if want_dirs {
                            out.push(p);
                        }
                    } else if !want_dirs {
                        out.push(p);
                    }
                }
            }
            out.sort();
            out
        };
        let matcher = Matcher::new(if home { vec![tree.to_str().unwrap().into()] } else { vec![] });
        let sizes = |files: &[PathBuf]| -> Vec<_> { files.iter().map(|p| fs::symlink_metadata(p).map(|m| (p.clone(), m.ino(), m.blocks(), m.size())).ok()).collect() };
        // Lists every folder, to find the one that differs.
        let fine = std::cell::Cell::new(false);
        // How often a second look at a few folders was enough.
        let rescued = std::cell::Cell::new(0);
        let walk_try = |trust: bool, now: i64, save: bool, again: &mut Vec<(u64, u64)>| {
            // Until a new file is on the disk, ext4 can report too few blocks.
            if trust {
                unsafe { libc::syncfs(fs::File::open(&tree).unwrap().as_raw_fd()) };
            }
            let old = trust.then(|| cache::Old::load(&cache_path, 0)).flatten();
            // A busy machine can need more than one try.
            let flushed = (0..20).any(|_| watch::flush_now(&watch_path));
            assert!(flushed, "the watcher did not answer");
            let since = old.as_ref().map_or(0, |o| o.stamp);
            let mut dirty = old.as_ref().and_then(|o| watch::DirtySet::load(&watch_path, o.watch_id, since));
            if let Some(d) = &mut dirty {
                d.mark(again);
            }
            let session = watch::DirtySet::active_session(&watch_path);
            let stamp = watch::DirtySet::load(&watch_path, session, 0).map_or(0, |d| d.stamp);
            let open = trust.then(|| system::OpenFiles::load(true));
            let mut ctx = Ctx {
                now,
                matcher: &matcher,
                mounts: HashSet::default(),
                mount_parents: HashSet::default(),
                // A folder that has to be listed is never taken as a whole.
                min_node: if wholes && !fine.get() { MB } else { 1 },
                spare: AtomicIsize::new(0),
                files: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                errors: AtomicU64::new(0),
                links: Links::default(),
                detail: 0,
                trust: trust && dirty.is_some(),
                details: true,
                old,
                dirty,
                new: Mutex::new((trust && save).then(|| cache::New::create(&cache_path, 1, session, stamp).ok()).flatten()),
                writing: open.as_ref().map(|o| o.writing_dirs.clone()).unwrap_or_default(),
                writing_files: open.as_ref().map(|o| o.writing.clone()).unwrap_or_default(),
                uppers: vec![],
                met: Mutex::default(),
                stirred: None,
            };
            if wholes && !fine.get() && ctx.trust && !save && again.is_empty() && let (Some(old), Some(dirty)) = (&ctx.old, &ctx.dirty) {
                ctx.stirred = Stirred::new(old, dirty, (&ctx.writing_files, &ctx.writing), std::iter::empty());
            }
            let only_dates = ctx.old.is_some() && ctx.dirty.is_none();
            let mut w = Worker::new();
            let m = lstat_path(&tree).unwrap();
            let (s, kids, _) = ctx.walk(&tree, m.dev, m.ino, 0, Some(m.into()), Place::top(claimed, false), &mut w, None);
            let missed = ctx.missed_changes(&watch_path);
            if !missed.is_empty() && again.is_empty() && let Some(dirs) = ctx.old.as_ref().and_then(|o| o.holders(&missed)) {
                *again = dirs;
                return None;
            }
            rescued.set(rescued.get() + usize::from(missed.is_empty() && !again.is_empty()));
            let fallback = !missed.is_empty() || only_dates;
            if let Some(n) = ctx.new.lock().unwrap().take() {
                n.finish().unwrap();
            }
            let mut node = Node { name: "t".into(), sum: s.into(), dir: true, kids };
            // Real scans never list small files, and the cache does not name them.
            fn only_listed(n: &mut Node) {
                n.kids.retain(|k| k.dir || k.sum.bytes >= MB);
                n.kids.iter_mut().for_each(only_listed);
            }
            only_listed(&mut node);
            node.sort_kids();
            let mut top: Vec<_> = w.top.into_vec().into_iter().map(|Reverse(t)| t).collect();
            top.sort();
            let mut hits: Vec<_> = w.hits.iter().map(|h| format!("{} {}", h.rule.id, h.path.display())).collect();
            hits.sort();
            let state = json!({
                "sum": [s.bytes, s.files, s.older, s.newest, s.used, s.idle, s.read],
                "kinds": w.kinds, "top": top, "hits": hits, "tree": serde_json::to_value(&node).unwrap(),
                "errors": ctx.errors.load(Relaxed),
            });
            Some((state, fallback, ctx.trust))
        };
        let walk_once = |trust: bool, now: i64, save: bool| {
            let mut again = vec![];
            walk_try(trust, now, save, &mut again).or_else(|| walk_try(trust, now, save, &mut again)).unwrap()
        };
        let mut open: Vec<fs::File> = vec![];
        let mut made = 0usize;
        let mut log: Vec<String> = vec![];
        for i in 0..40 {
            let d = tree.join(format!("d{}", i % 8));
            fs::create_dir_all(&d).unwrap();
            let p = d.join(format!("f{i}.txt"));
            fs::write(&p, vec![1u8; rnd(20_000)]).unwrap();
            if i % 2 == 0 {
                old_time(&p, 40);
            }
        }
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        walk_once(true, now() + 10, true);
        let mut at_save = sizes(&list(false));
        let (mut trusted_rounds, mut fallbacks, mut changes) = (0, 0, 0);
        for round in 0..rounds {
            for _ in 0..1 + rnd(30) {
                let files = list(false);
                let dirs = list(true);
                let any_dir = |r: usize| if dirs.is_empty() || r == 0 { tree.clone() } else { dirs[r % dirs.len()].clone() };
                let pick = files.get(rnd(files.len().max(1))).cloned();
                let dir = any_dir(rnd(dirs.len() + 1));
                made += 1;
                changes += 1;
                let size = if rnd(15) == 0 { (1 << 20) + rnd(1 << 20) } else { rnd(30_000) };
                let what = rnd(20);
                log.push(format!("{round}: {what} file {pick:?} folder {dir:?} number {made} inode {:?}", pick.as_ref().map(|p| fs::symlink_metadata(p).unwrap().ino())));
                match (what, pick) {
                    (0 | 1, _) | (_, None) => {
                        let markers = ["package.json", "package-lock.json", "yarn.lock", "pnpm-lock.yaml", "Cargo.toml"];
                        let p = dir.join(if home && rnd(3) == 0 { markers[rnd(markers.len())].into() } else { format!("n{made}.{}", ["txt", "log", "png", "bin", "db"][rnd(5)]) });
                        fs::write(&p, vec![2u8; size]).unwrap();
                        if rnd(2) == 0 {
                            old_time(&p, 1 + rnd(400) as i64);
                        }
                    }
                    (2, Some(f)) => {
                        // Grows a file and dates it back, so nothing but its size changes.
                        let back = fs::symlink_metadata(&f).unwrap().mtime();
                        fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(&vec![3u8; size]).unwrap();
                        if rnd(2) == 0 {
                            let t = libc::timespec { tv_sec: back, tv_nsec: 0 };
                            let c = CString::new(f.as_os_str().as_bytes()).unwrap();
                            unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [t, t].as_ptr(), 0) };
                        }
                    }
                    (3, Some(f)) => {
                        // By name, without opening it.
                        let c = CString::new(f.as_os_str().as_bytes()).unwrap();
                        unsafe { libc::truncate(c.as_ptr(), (rnd(4096)) as i64) };
                    }
                    (4, Some(f)) => {
                        let _ = fs::rename(&f, dir.join(format!("m{made}")));
                    }
                    (5, Some(f)) => {
                        let other = dir.join(format!("h{made}"));
                        let _ = fs::hard_link(&f, &other);
                        if rnd(2) == 0 {
                            // Leaves a changed file in a folder that looks unchanged.
                            let _ = fs::remove_file(other);
                        }
                    }
                    (6 | 7, Some(f)) => {
                        let _ = fs::remove_file(&f);
                    }
                    (8, Some(f)) => {
                        let _ = fs::set_permissions(&f, fs::Permissions::from_mode([0o600, 0o644, 0o400][rnd(3)]));
                    }
                    (9, Some(f)) => old_time(&f, rnd(400) as i64),
                    (10, _) => fs::create_dir_all(dir.join(folder_name(made))).unwrap(),
                    (11, _) if dir != tree => {
                        // Moves a folder somewhere that is not inside it.
                        let to = any_dir(rnd(dirs.len() + 1));
                        if !to.starts_with(&dir) {
                            let _ = fs::rename(&dir, to.join(folder_name(made)));
                        }
                    }
                    (12, _) if dir != tree && rnd(3) == 0 => {
                        let _ = fs::remove_dir_all(&dir);
                    }
                    (13, Some(f)) => {
                        // Kept open and written to, as a log is.
                        if let Ok(mut h) = fs::OpenOptions::new().append(true).open(&f) {
                            h.write_all(&vec![4u8; size]).unwrap();
                            open.push(h);
                        }
                    }
                    (15, _) if dirs.len() >= 2 => {
                        // Swap two sibling folders' names in place.
                        let a = &dirs[rnd(dirs.len())];
                        if let Some(pa) = a.parent()
                            && let Some(b) = dirs.iter().find(|d| d != &a && d.parent() == Some(pa))
                        {
                            let tmp = pa.join(format!("swap_tmp_{made}"));
                            if fs::rename(a, &tmp).is_ok() {
                                if fs::rename(b, a).is_ok() {
                                    let _ = fs::rename(&tmp, b);
                                } else {
                                    let _ = fs::rename(&tmp, a);
                                }
                            }
                        }
                    }
                    (16, _) if dir != tree => {
                        // Rename folder in place to a rule name or chained move across two destinations.
                        if let Some(parent) = dir.parent() {
                            let step1 = parent.join(folder_name(made));
                            if fs::rename(&dir, &step1).is_ok() {
                                let to = any_dir(rnd(dirs.len() + 1));
                                if !to.starts_with(&step1) && to != step1 {
                                    let _ = fs::rename(&step1, to.join(folder_name(made + 1)));
                                }
                            }
                        }
                    }
                    (17, Some(f)) => {
                        // Grow and write a small file via MAP_SHARED mmap.
                        if let Ok(h) = fs::OpenOptions::new().read(true).write(true).open(&f) {
                            let new_len = (h.metadata().map(|m| m.len()).unwrap_or(0) + 4096).min(256 * 1024);
                            if h.set_len(new_len).is_ok() && new_len > 0 {
                                let ptr = unsafe {
                                    libc::mmap(
                                        std::ptr::null_mut(),
                                        new_len as usize,
                                        libc::PROT_READ | libc::PROT_WRITE,
                                        libc::MAP_SHARED,
                                        h.as_raw_fd(),
                                        0,
                                    )
                                };
                                if ptr != libc::MAP_FAILED {
                                    unsafe {
                                        *(ptr as *mut u8).add(new_len as usize - 1) = (made & 0xff) as u8;
                                        libc::munmap(ptr, new_len as usize);
                                    }
                                }
                            }
                        }
                    }
                    // Not often: when such a file changes, the folders of its other names have to be found.
                    (18, Some(f)) if made.is_multiple_of(4) => {
                        let other = dirs.iter().find(|d| f.parent() != Some(d.as_path()));
                        if let Some(d) = other {
                            let _ = fs::hard_link(&f, d.join(format!("ext_hl_{made}")));
                        }
                    }
                    // New files without blocks. Some get one later, through one of the other changes.
                    (19, _) if made.is_multiple_of(4) => {
                        for i in 0..1 + rnd(70) {
                            sparse(&dir.join(format!("z{made}-{i}")));
                        }
                    }
                    (_, _) => {
                        for h in &mut open {
                            h.write_all(&vec![5u8; 1 + rnd(9000)]).unwrap();
                        }
                        if rnd(3) == 0 && !open.is_empty() {
                            open.swap_remove(rnd(open.len()));
                        }
                    }
                }
            }
            if round % 10 == 9 && cache_path.exists() {
                // Damage on the disk: flipped bytes, truncated cache, or old dbcache6 format.
                let mut raw = fs::read(&cache_path).unwrap();
                match (round / 10) % 3 {
                    0 => {
                        for _ in 0..20 {
                            let i = rnd(raw.len() / (1 + (round / 30) % 2));
                            raw[i] ^= 1 << rnd(8);
                        }
                    }
                    1 => {
                        let cut = rnd(raw.len().max(1));
                        raw.truncate(cut);
                    }
                    _ => {
                        if raw.len() >= 8 {
                            raw[..8].copy_from_slice(b"dbcache6");
                        }
                    }
                }
                fs::remove_file(&cache_path).unwrap();
                fs::write(&cache_path, raw).unwrap();
            }
            // Later than it is, or folders changed a moment ago would never be cached.
            let t = now() + 10;
            let save = rnd(3) == 0;
            let (quick, fallback, trusted) = walk_once(true, t, save);
            if fallback {
                // The quick walk gave up on its result, or the watcher began anew and the walk only compared dates. The
                // next one starts from a walk of everything.
                fallbacks += 1;
                fs::remove_file(&cache_path).unwrap();
                walk_once(true, t, true);
                at_save = sizes(&list(false));
                continue;
            }
            let after_quick = sizes(&list(false));
            let (full, _, _) = walk_once(false, t, false);
            if quick != full {
                // Tells a wrong answer from a file system that changed its mind between the two walks.
                let after_full = sizes(&list(false));
                for (a, b) in after_quick.iter().zip(&after_full).filter(|(a, b)| a != b) {
                    eprintln!("changed by itself: {a:?} {b:?}");
                }
                let again = walk_once(true, t, false).0;
                eprintln!("a second quick walk: like the first {}, like the full one {}", again == quick, again == full);
                fine.set(true);
                let (each, every) = (walk_once(true, t, false).0, walk_once(false, t, false).0);
                let mut todo = vec![(&each["tree"], &every["tree"], tree.clone())];
                while let Some((a, b, at)) = todo.pop() {
                    if a["s"] != b["s"] {
                        eprintln!("folder {at:?} quick {} full {}", a["s"], b["s"]);
                        after_full.iter().flatten().filter(|f| f.0.parent() == Some(&at)).for_each(|f| eprintln!("  now {f:?}"));
                        at_save.iter().flatten().filter(|f| f.0.parent() == Some(&at)).for_each(|f| eprintln!("  at the last save {f:?}"));
                    }
                    for x in a["c"].as_array().into_iter().flatten() {
                        if let Some(y) = b["c"].as_array().into_iter().flatten().find(|y| y["n"] == x["n"]) {
                            todo.push((x, y, at.join(x["n"].as_str().unwrap())));
                        }
                    }
                }
                // The deepest folder that differs, what lies in it, and what happened to it.
                let (mut q, mut f, mut at) = (&quick["tree"], &full["tree"], tree.clone());
                while let Some((a, b)) = q["c"].as_array().into_iter().flatten().zip(f["c"].as_array().into_iter().flatten()).find(|(a, b)| a["n"] == b["n"] && a != b) {
                    (q, f) = (a, b);
                    at.push(a["n"].as_str().unwrap());
                }
                let inside: Vec<_> = fs::read_dir(&at).into_iter().flatten().flatten().map(|e| (e.path(), e.metadata().unwrap())).collect();
                let inodes: Vec<_> = inside.iter().map(|(_, m)| format!("Some({})", m.ino())).collect();
                for (p, m) in &inside {
                    eprintln!("{p:?} inode {} names {} blocks {} mtime {} ctime {}", m.ino(), m.nlink(), m.blocks(), m.mtime(), m.ctime());
                }
                for l in log.iter().filter(|l| inodes.iter().any(|i| l.contains(i)) || l.contains(at.to_str().unwrap())) {
                    eprintln!("{l}");
                }
                panic!("round {round} differs in {at:?}\nquick {q}\nfull {f}\nsums {} {}", quick["sum"], full["sum"]);
            }
            if save {
                at_save = after_quick;
            }
            trusted_rounds += usize::from(trusted);
        }
        eprintln!("{rounds} rounds, {changes} changes, {trusted_rounds} trusted, {fallbacks} fell back to a full walk, {} looked twice at some folders", rescued.get());
        assert!(trusted_rounds * 3 > rounds, "the watcher vouched too rarely");
        drop(open);
        // The watcher still writes there until the test program ends.
        let _ = fs::remove_dir_all(&state);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn best_wants_70k_large_250_char_names_matches_exact_sort() {
        let mut best = Best::new(MAX_KIDS_BELOW); // limit = 40, keeps 2 * 40 = 80 rows
        let mut all: Vec<Node> = Vec::with_capacity(70_000);
        // Deterministic pseudo-random order of 70,000 files >= 1 MB with 250-char names (including identical sizes)
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let pad = "a".repeat(238);
        for i in 0..70_000u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let bytes = MB + ((x >> 40) % 64) * 4096;
            let name = format!("f{i:06}_{pad}.bin");
            assert_eq!(name.len(), 250);
            let sum = Sum { bytes, files: 1, ..Default::default() };
            let node = Node { name: name.into_boxed_str(), sum: sum.into(), dir: false, kids: vec![] };
            if best.wants(bytes, 1, node.name.as_bytes()) {
                best.push(Node { name: node.name.clone(), sum: node.sum, dir: false, kids: vec![] });
            }
            all.push(node);
        }
        let got = best.finish();
        all.sort_unstable_by(by_size);
        all.truncate(2 * MAX_KIDS_BELOW);
        assert_eq!(got.len(), 80);
        for (a, b) in got.iter().zip(all.iter()) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.sum.bytes, b.sum.bytes);
            assert_eq!(a.sum.files, b.sum.files);
        }
    }
}
