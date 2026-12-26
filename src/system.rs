//! Everything read from the running system: disks, open files, package tools, git.

use crate::ids::IdSet;
use crate::rules::Rule;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io::Read;
use std::ops::Bound;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const JOURNAL_KEEP: u64 = 200 << 20;
const DISK_FS: &[&str] = &["ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "vfat", "exfat", "ntfs3", "overlay", "wslfs", "lxfs"];
/// Folders of other machines and of Windows. They are never walked, counted or cleaned.
const FOREIGN_FS: &[&str] = &["9p", "drvfs", "virtiofs", "nfs", "nfs4", "cifs", "smb3", "fuse.sshfs", "fuse.rclone", "ceph", "glusterfs"];

pub struct Mount {
    pub path: PathBuf,
    dev: String,
    fs: String,
    source: String,
    whole: bool,
    noatime: bool,
}

#[derive(Serialize)]
pub struct Disk {
    pub mount: PathBuf,
    device: String,
    fs: String,
    pub total: u64,
    pub used: u64,
    avail: u64,
    inodes: u64,
    inodes_used: u64,
}

/// mountinfo writes space, tab, newline and backslash as octal.
fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_owned();
    }
    s.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\")
}

pub fn mounts() -> Vec<Mount> {
    parse_mounts(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

fn parse_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let (a, b) = l.split_once(" - ")?;
            let mut a = a.split(' ');
            let dev = a.nth(2)?.to_string();
            let whole = a.next()? == "/";
            let path = unescape(a.next()?).into();
            let noatime = a.next()?.split(',').any(|o| o == "noatime");
            let mut b = b.split(' ');
            let fs = b.next()?.to_string();
            let source = b.next()?.to_string();
            Some(Mount { path, dev, whole, noatime, fs, source })
        })
        .collect()
}

impl Mount {
    /// True for a Windows drive in WSL and for network folders.
    pub fn foreign(&self) -> bool {
        FOREIGN_FS.contains(&self.fs.as_str())
    }
}

pub fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
}

/// WSL adds every Windows program folder to PATH. Each lookup there is slow, so the agent drops them.
pub fn native_path(path: &str) -> String {
    path.split(':').filter(|p| !p.starts_with("/mnt/")).collect::<Vec<_>>().join(":")
}

/// Real disks only, each once even when it is bind-mounted in several places.
fn real(mounts: &[Mount]) -> Vec<&Mount> {
    let mut seen = HashSet::new();
    let mut picked: Vec<&Mount> = mounts
        .iter()
        .filter(|m| DISK_FS.contains(&m.fs.as_str()) && (m.fs != "overlay" || m.path == Path::new("/")))
        .filter(|m| m.whole || m.fs == "btrfs" || m.path == Path::new("/"))
        .collect();
    picked.sort_by_key(|m| m.path.components().count());
    picked.retain(|m| m.fs == "btrfs" && m.path != Path::new("/") || seen.insert(&m.dev));
    picked
}

/// Linux notes when a file is read, at most once a day, unless a disk is mounted with `noatime`.
pub fn tracks_use(mounts: &[Mount]) -> bool {
    real(mounts).iter().all(|m| !m.noatime)
}

pub fn disks(mounts: &[Mount]) -> Vec<Disk> {
    real(mounts)
        .iter()
        .filter_map(|m| {
            let c = CString::new(m.path.as_os_str().as_bytes()).ok()?;
            let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 || s.f_blocks == 0 {
                return None;
            }
            let unit = s.f_frsize as u64;
            Some(Disk {
                mount: m.path.clone(),
                device: m.source.clone(),
                fs: m.fs.clone(),
                total: s.f_blocks as u64 * unit,
                used: (s.f_blocks - s.f_bfree) as u64 * unit,
                avail: s.f_bavail as u64 * unit,
                inodes: s.f_files as u64,
                inodes_used: (s.f_files - s.f_ffree) as u64,
            })
        })
        .collect()
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().into()
}

pub fn os_name() -> String {
    let text = quiet_read("/etc/os-release").unwrap_or_default();
    let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("Linux");
    format!("{} · {}", name.trim_matches('"'), std::env::consts::ARCH)
}

/// Service files and cron tables, each with its owner's home. What they start may not run right now.
/// Also says why the list is not complete, if something is there that could not be read.
fn planned() -> (Vec<(String, String)>, Option<String>) {
    let mut unread = None;
    let mut miss = |p: &Path, e: std::io::Error| {
        // Nothing can be started from a file that is not there.
        if !matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)) {
            let why = if unsafe { libc::geteuid() } == 0 { e.to_string() } else { "only root can check it".into() };
            unread.get_or_insert_with(|| format!("a service may use this, {} could not be read: {why}", p.display()));
        }
    };
    // Without the list of users, their services are unknown.
    if let Err(e) = quiet(Path::new("/etc/passwd"), 0) {
        miss(Path::new("/etc/passwd"), e);
    }
    let mut dirs: Vec<_> = ["/etc/systemd/system", "/etc/cron.d", "/var/spool/cron/crontabs"].map(|d| (String::new(), PathBuf::from(d))).into();
    dirs.extend(crate::rules::Matcher::load().homes.into_iter().map(|h| (h.clone(), Path::new(&h).join(".config/systemd/user"))));
    let mut files = vec![(String::new(), PathBuf::from("/etc/crontab"))];
    for (home, dir) in dirs {
        match names(&dir) {
            Ok(all) => files.extend(all.into_iter().map(|n| (home.clone(), dir.join(n)))),
            Err(e) => miss(&dir, e),
        }
    }
    let mut texts = Vec::new();
    for (home, p) in files {
        let read = std::fs::metadata(&p).and_then(|m| match m.len() {
            _ if !m.is_file() => Ok(String::new()),
            0..=0xf_ffff => quiet_read(&p),
            _ => Err(std::io::Error::other("larger than 1 MB")),
        });
        match read {
            Ok(text) => texts.push((home, text)),
            Err(e) => miss(&p, e),
        }
    }
    (texts, unread)
}

/// Opens a file or folder so that reading it leaves its access date alone: to look for what can go is not use.
/// Linux promises that only to the owner and root, or when the disk is mounted without access dates. Otherwise this is
/// an `EPERM` error, and nothing was read.
pub fn quiet_open(path: &CStr, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    let open = |more| {
        let fd = unsafe { libc::open(path.as_ptr(), flags | libc::O_RDONLY | libc::O_CLOEXEC | more) };
        if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
    };
    let refused = match open(libc::O_NOATIME) {
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => e,
        r => return r,
    };
    // To open alone changes no date. The open file itself says how its disk is mounted.
    let fd = open(0)?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    let known = unsafe { libc::fstatvfs(fd.as_raw_fd(), &mut s) } == 0;
    if known && leaves_dates(s.f_flag, flags & libc::O_DIRECTORY != 0) { Ok(fd) } else { Err(refused) }
}

fn leaves_dates(mount: libc::c_ulong, dir: bool) -> bool {
    mount & libc::ST_NOATIME != 0 || dir && mount & libc::ST_NODIRATIME != 0
}

fn quiet(path: &Path, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    quiet_open(&CString::new(path.as_os_str().as_bytes())?, flags)
}

pub fn quiet_read(path: impl AsRef<Path>) -> std::io::Result<String> {
    let mut raw = Vec::new();
    std::fs::File::from(quiet(path.as_ref(), libc::O_NONBLOCK)?).read_to_end(&mut raw)?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// The names in a folder. `std::fs::read_dir` would change its access date.
pub fn names(dir: &Path) -> std::io::Result<Vec<OsString>> {
    let fd = quiet(dir, libc::O_DIRECTORY)?.into_raw_fd();
    let d = unsafe { libc::fdopendir(fd) };
    if d.is_null() {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    let mut all = Vec::new();
    let end = loop {
        // The end and an error look the same, except for the error number.
        unsafe { *libc::__errno_location() = 0 };
        let e = unsafe { libc::readdir(d) };
        if e.is_null() {
            break std::io::Error::last_os_error();
        }
        let name = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            all.push(OsStr::from_bytes(name).to_owned());
        }
    };
    unsafe { libc::closedir(d) };
    if end.raw_os_error() == Some(0) { Ok(all) } else { Err(end) }
}

/// Without doubled or trailing slashes, so that equal paths have equal bytes.
fn plain(p: impl AsRef<Path>) -> OsString {
    p.as_ref().components().collect::<PathBuf>().into()
}

/// An open folder of `/proc`. To ask for its entries one by one is much cheaper than with whole paths.
struct Dir(OwnedFd);

impl Dir {
    fn open(&self, name: &CStr, flags: libc::c_int) -> Option<OwnedFd> {
        let fd = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn dir(&self, name: &CStr) -> Option<Dir> {
        self.open(name, libc::O_RDONLY | libc::O_DIRECTORY).map(Dir)
    }

    fn read(&self, name: &CStr, buf: &mut Vec<u8>) -> bool {
        buf.clear();
        self.open(name, libc::O_RDONLY).is_some_and(|f| std::fs::File::from(f).read_to_end(buf).is_ok())
    }

    fn link<'b>(&self, name: &CStr, buf: &'b mut [u8]) -> Option<&'b Path> {
        let n = unsafe { libc::readlinkat(self.0.as_raw_fd(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        // A path that fills the buffer may be cut.
        let n = usize::try_from(n).ok().filter(|&n| n < buf.len())?;
        Some(Path::new(OsStr::from_bytes(&buf[..n])))
    }

    /// `flags`: 0 for the target of a link, AT_SYMLINK_NOFOLLOW for the link.
    fn stat(&self, name: &CStr, flags: libc::c_int) -> Option<libc::stat> {
        let mut st = std::mem::MaybeUninit::uninit();
        let r = unsafe { libc::fstatat(self.0.as_raw_fd(), name.as_ptr(), st.as_mut_ptr(), flags) };
        (r == 0).then(|| unsafe { st.assume_init() })
    }
}

/// Paths that running programs hold, plus deleted files that still take space.
/// Interns process names to avoid cloning thousands of Strings while scanning /proc/*/maps.
#[derive(Default)]
pub struct OpenFiles {
    names: Vec<String>,
    /// Ordered and compared by their bytes, which is much faster than part by part.
    paths: BTreeMap<OsString, u32>,
    pub ghosts: Vec<Value>,
    /// Disk and number of each ghost: several programs can hold the same one.
    ghost_ids: Vec<(u64, u64)>,
    /// Files open for writing or mapped for shared writing, by disk and number, and the folders they lie in.
    /// A path is as the program sees it, which can differ inside a container. The number is the same everywhere.
    pub writing: IdSet,
    pub writing_dirs: IdSet,
    /// Why some services are unknown. Then nothing counts as unused.
    pub unread: Option<String>,
}

impl OpenFiles {
    fn intern(&mut self, name: String) -> u32 {
        let id = self.names.len() as u32;
        self.names.push(name);
        id
    }

    /// Folders with files currently open for writing (or writable shared mappings).
    /// Lighter than `load(true)` for single-folder opens: skips services, cron, swap, and path maps.
    pub fn writing_dirs() -> IdSet {
        let me = std::process::id().to_string();
        let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten().map(|p| p.file_name().to_string_lossy().into_owned());
        let pids: Vec<String> = pids.filter(|p| p.bytes().all(|b| b.is_ascii_digit()) && *p != me).collect();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let next = &AtomicUsize::new(0);
        let mut out = IdSet::default();
        std::thread::scope(|s| {
            let parts: Vec<_> = (0..threads).map(|_| s.spawn(|| Self::writing_dirs_of(std::iter::from_fn(|| pids.get(next.fetch_add(1, Relaxed)))))).collect();
            for p in parts {
                out.extend(p.join().unwrap_or_default());
            }
        });
        out
    }

    fn writing_dirs_of<'p>(pids: impl Iterator<Item = &'p String>) -> IdSet {
        let mut dirs = IdSet::default();
        let mut buf = Vec::with_capacity(16 << 10);
        let mut path = vec![0; 8 << 10];
        for pid in pids {
            let Ok(dir) = std::fs::File::open(Path::new("/proc").join(pid)).map(|f| Dir(f.into())) else { continue };
            // Kernel threads have empty maps and hold no files.
            if !dir.read(c"maps", &mut buf) || buf.is_empty() {
                continue;
            }
            let mut last = OsStr::new("");
            for line in buf.split(|&b| b == b'\n') {
                let Some(i) = line.iter().position(|&b| b == b'/') else { continue };
                let (head, mpath) = (std::str::from_utf8(&line[..i]).unwrap_or(""), OsStr::from_bytes(&line[i..]));
                let mut f = head.split_ascii_whitespace().skip(1);
                if f.next().is_some_and(|p| p.contains('w') && p.ends_with('s'))
                    && let (Some((ma, mi)), Some(Ok(_ino))) = (f.nth(1).and_then(|d| d.split_once(':')), f.next().map(str::parse::<u64>))
                    && u32::from_str_radix(ma, 16).is_ok()
                    && u32::from_str_radix(mi, 16).is_ok()
                    && mpath != last
                {
                    dirs.extend(folder_of(pid, Path::new(mpath)));
                    last = mpath;
                }
            }
            let Some(fds) = dir.dir(c"fd") else { continue };
            for f in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
                let Ok(fd) = CString::new(f.file_name().into_encoded_bytes()) else { continue };
                if !fds.stat(&fd, libc::AT_SYMLINK_NOFOLLOW).is_none_or(|l| l.st_mode & 0o200 != 0) {
                    continue;
                }
                let Some(t) = fds.link(&fd, &mut path) else { continue };
                if !t.as_os_str().as_bytes().starts_with(b"/") {
                    continue;
                }
                let file = fds.stat(&fd, 0);
                if file.is_some_and(|m| m.st_nlink == 0) && t.as_os_str().as_bytes().ends_with(b" (deleted)") {
                    continue;
                }
                if file.is_none_or(|m| m.st_mode & libc::S_IFMT == libc::S_IFREG) {
                    dirs.extend(folder_of(pid, t));
                }
            }
        }
        dirs
    }

    /// `writing` also asks which files are open for writing. Only incremental scans need that.
    pub fn load(writing: bool) -> Self {
        let mut o = OpenFiles::default();
        let me = std::process::id().to_string();
        let swap_id = o.intern("swap".into());
        let svc_id = o.intern("a service or cron job".into());

        for l in std::fs::read_to_string("/proc/swaps").unwrap_or_default().lines().skip(1) {
            if let Some(p) = l.split_whitespace().next() {
                o.paths.insert(p.into(), swap_id);
            }
        }
        let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten().map(|p| p.file_name().to_string_lossy().into_owned());
        let pids: Vec<String> = pids.filter(|p| p.bytes().all(|b| b.is_ascii_digit()) && *p != me).collect();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let next = &AtomicUsize::new(0);
        let (texts, unread) = std::thread::scope(|s| {
            let texts = s.spawn(planned);
            // Kernel threads come first and cost nothing, so equal parts would leave most of the work to one thread.
            let parts: Vec<_> = (0..threads).map(|_| s.spawn(|| Self::of(std::iter::from_fn(|| pids.get(next.fetch_add(1, Relaxed))), writing))).collect();
            for p in parts {
                o.merge(p.join().unwrap_or_default());
            }
            texts.join().unwrap_or_else(|_| (vec![], Some("services could not be read".into())))
        });
        o.unread = unread;
        for (home, text) in texts {
            for t in text.replace("%h", &home).split(|c: char| c.is_whitespace() || "\"'=;,:|&<>()`".contains(c)) {
                let t = t.trim_end_matches('/');
                if t.starts_with('/') && t.matches('/').count() >= 2 {
                    o.paths.entry(plain(t)).or_insert(svc_id);
                }
            }
        }
        o
    }

    fn merge(&mut self, more: OpenFiles) {
        let first = self.names.len() as u32;
        self.names.extend(more.names);
        for (p, id) in more.paths {
            self.paths.entry(p).or_insert(first + id);
        }
        for (id, g) in more.ghost_ids.into_iter().zip(more.ghosts) {
            if !self.ghost_ids.contains(&id) {
                self.ghost_ids.push(id);
                self.ghosts.push(g);
            }
        }
        self.writing.extend(more.writing);
        self.writing_dirs.extend(more.writing_dirs);
    }

    /// What these processes hold.
    fn of<'p>(pids: impl Iterator<Item = &'p String>, writing: bool) -> Self {
        let mut o = OpenFiles::default();
        // Bytes, because a file can have a name that is no valid text.
        let mut buf = Vec::with_capacity(16 << 10);
        let mut path = vec![0; 8 << 10];
        for pid in pids {
            let Ok(dir) = std::fs::File::open(Path::new("/proc").join(pid)).map(|f| Dir(f.into())) else { continue };
            let name = if dir.read(c"comm", &mut buf) { String::from_utf8_lossy(&buf).trim().to_string() } else { String::new() };
            let name_id = o.intern(name.clone());

            let mut program = false;
            for l in [c"cwd", c"exe"] {
                if let Some(t) = dir.link(l, &mut path) {
                    o.paths.entry(t.into()).or_insert(name_id);
                    program = l == c"exe";
                }
            }
            // A script is closed once it is loaded, so its path is taken from the command line.
            let has_line = dir.read(c"cmdline", &mut buf);
            // The kernel's own threads have neither program nor command line, and hold no files.
            if !program && buf.is_empty() {
                continue;
            }
            if has_line {
                for a in buf.split(|&b| b == 0).filter(|a| a.starts_with(b"/") && a.len() < 400 && !a.iter().any(|b| b" \n".contains(b))) {
                    o.paths.entry(plain(OsStr::from_bytes(a))).or_insert(name_id);
                }
            }
            // Loaded libraries show up here, not among the open files.
            if dir.read(c"maps", &mut buf) {
                let mut last = OsStr::new("");
                for line in buf.split(|&b| b == b'\n') {
                    let Some(i) = line.iter().position(|&b| b == b'/') else { continue };
                    let (head, path) = (std::str::from_utf8(&line[..i]).unwrap_or(""), OsStr::from_bytes(&line[i..]));
                    // address, permissions, offset, device as major:minor in hex, file number
                    let mut f = head.split_ascii_whitespace().skip(1);
                    if writing
                        && f.next().is_some_and(|p| p.contains('w') && p.ends_with('s'))
                        && let (Some((ma, mi)), Some(Ok(ino))) = (f.nth(1).and_then(|d| d.split_once(':')), f.next().map(str::parse::<u64>))
                        && let (Ok(ma), Ok(mi)) = (u32::from_str_radix(ma, 16), u32::from_str_radix(mi, 16))
                    {
                        o.writing.insert((libc::makedev(ma, mi), ino));
                        if path != last {
                            o.writing_dirs.extend(folder_of(pid, Path::new(path)));
                        }
                    }
                    // A library has several lines in a row.
                    if path != last && !o.paths.contains_key(path) {
                        o.paths.insert(path.into(), name_id);
                    }
                    last = path;
                }
            }
            let Some(fds) = dir.dir(c"fd") else { continue };
            for f in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
                let Ok(fd) = CString::new(f.file_name().into_encoded_bytes()) else { continue };
                let Some(t) = fds.link(&fd, &mut path) else { continue };
                let text = t.to_string_lossy();
                if !text.starts_with('/') {
                    continue;
                }
                // The kernel adds this to the path of a deleted file, but a file can also be named so, and a deleted
                // name can have left another one. Only a file without any name is gone.
                let mut target = None;
                if let Some(gone) = text.strip_suffix(" (deleted)") {
                    target = fds.stat(&fd, 0);
                    if let Some(m) = target.filter(|m| m.st_nlink == 0) {
                        let size = m.st_blocks as u64 * 512;
                        let memory = ["/memfd:", "/dev/shm/", "/dev/zero", "/SYSV"].iter().any(|x| gone.starts_with(x));
                        if m.st_mode & libc::S_IFMT == libc::S_IFREG && !memory && size >= 10 << 20 && !o.ghost_ids.contains(&(m.st_dev, m.st_ino)) {
                            o.ghost_ids.push((m.st_dev, m.st_ino));
                            o.ghosts.push(json!({"path": gone, "size": size, "pid": pid, "process": name}));
                        }
                        continue;
                    }
                }
                // The link itself carries the open mode: write permission means open for writing.
                if writing && fds.stat(&fd, libc::AT_SYMLINK_NOFOLLOW).is_none_or(|l| l.st_mode & 0o200 != 0) {
                    let file = target.or_else(|| fds.stat(&fd, 0));
                    if let Some(m) = file.filter(|m| m.st_mode & libc::S_IFMT == libc::S_IFREG) {
                        o.writing.insert((m.st_dev, m.st_ino));
                    }
                    // Without an answer it counts as a file: a scan then looks at everything in its folder.
                    if file.is_none_or(|m| m.st_mode & libc::S_IFMT == libc::S_IFREG) {
                        o.writing_dirs.extend(folder_of(pid, t));
                    }
                }
                o.paths.entry(t.into()).or_insert(name_id);
            }
        }
        o
    }

    /// Name of a program that uses `path` or something inside it.
    pub fn user_of(&self, path: &Path) -> Option<&str> {
        let mut inside = plain(path);
        let mut id = self.paths.get(&inside);
        if id.is_none() {
            if inside != "/" {
                inside.push("/");
            }
            let next = self.paths.range::<OsStr, _>((Bound::Included(inside.as_os_str()), Bound::Unbounded)).next();
            id = next.filter(|(p, _)| p.as_bytes().starts_with(inside.as_bytes())).map(|(_, id)| id);
        }
        id.map(|&id| self.names[id as usize].as_str())
    }

    /// Why `path` must stay.
    pub fn holds(&self, path: &Path) -> Option<String> {
        self.user_of(path).map(|n| format!("in use by {n}")).or_else(|| self.unread.clone())
    }

    /// For build output the whole project counts: Node closes its source files right after loading them.
    pub fn blocks(&self, rule: &Rule, path: &Path) -> Option<String> {
        self.holds(if rule.beside.is_empty() { path } else { path.parent()? })
    }
}

/// Disk and number of the folder that holds `path`, looked up the way process `pid` sees it.
fn folder_of(pid: &str, path: &Path) -> Option<(u64, u64)> {
    let inside = path.parent()?.strip_prefix("/").ok()?;
    let m = std::fs::metadata(Path::new("/proc").join(pid).join("root").join(inside)).ok()?;
    Some((m.dev(), m.ino()))
}

/// Upper folders of overlay mounts, where containers write.
pub fn overlay_uppers() -> Vec<PathBuf> {
    let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    text.split([',', ' ', '\n'])
        .filter_map(|o| o.strip_prefix("upperdir="))
        .map(|p| PathBuf::from(unescape(p)))
        .collect()
}

/// Runs a tool with a time limit so that a hung daemon cannot stall a scan.
fn tool(secs: u32, args: &[&str]) -> Option<String> {
    let out = Command::new("timeout").arg(secs.to_string()).args(args).env("LC_ALL", "C").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // `apt-get --assume-no` always exits 1.
    (out.status.success() || args.contains(&"--assume-no")).then_some(text)
}

/// Reads sizes such as `1.5GB`, `523 MB` or `12kB`.
fn parse_size(s: &str) -> u64 {
    let s = s.trim().replace(',', "");
    let cut = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let n: f64 = s[..cut].parse().unwrap_or(0.0);
    let unit = s[cut..].trim_start().chars().next().unwrap_or('B');
    let mul = match unit.to_ascii_uppercase() {
        'K' => 1e3,
        'M' => 1e6,
        'G' => 1e9,
        'T' => 1e12,
        _ => 1.0,
    };
    (n * mul) as u64
}

fn dir_size(p: impl AsRef<Path>) -> u64 {
    let size = |p: PathBuf| std::fs::symlink_metadata(&p).map_or(0, |m| if m.is_dir() { dir_size(p) } else { m.blocks() * 512 });
    names(p.as_ref()).into_iter().flatten().map(|n| size(p.as_ref().join(n))).sum()
}

fn docker_df_from(text: &str, kind: &str) -> Option<(u64, String)> {
    let row: Value = text.lines().filter_map(|l| serde_json::from_str(l).ok()).find(|v: &Value| v["Type"] == kind)?;
    let (total, active) = (row["TotalCount"].as_str()?, row["Active"].as_str()?);
    // Docker also reports shared layers as reclaimable, even when every image is in use.
    let free = if total == active { 0 } else { parse_size(row["Reclaimable"].as_str()?) };
    Some((free, format!("{total} total, {active} in use")))
}

fn old_snaps() -> Vec<(String, String)> {
    let text = tool(20, &["snap", "list", "--all"]).unwrap_or_default();
    text.lines()
        .filter(|l| l.split_whitespace().last().is_some_and(|n| n.split(',').any(|x| x == "disabled")))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.to_string(), f.nth(1)?.to_string()))
        })
        .collect()
}

fn probe_val(pair: Option<(u64, String)>) -> Option<Value> {
    let (size, note) = pair?;
    (size >= 1 << 20).then(|| json!({"path": "", "size": size, "note": note}))
}

/// Runs all command probes in parallel and calls `docker system df` once instead of three times.
pub fn probe_all() -> HashMap<&'static str, Value> {
    let root = unsafe { libc::geteuid() } == 0;
    let mut out = HashMap::new();
    std::thread::scope(|s| {
        let h_docker_df = s.spawn(|| {
            let text = tool(30, &["docker", "system", "df", "--format", "{{json .}}"])?;
            let mut m = Vec::new();
            for (id, kind) in [("docker-builder", "Build Cache"), ("docker-containers", "Containers"), ("docker-images", "Images")] {
                if let Some(v) = probe_val(docker_df_from(&text, kind)) {
                    m.push((id, v));
                }
            }
            Some(m)
        });
        let h_dangling = s.spawn(|| {
            let text = tool(30, &["docker", "images", "-f", "dangling=true", "--format", "{{.Size}}"])?;
            let size: u64 = text.lines().map(parse_size).sum();
            probe_val(Some((size, format!("{} images, shared layers counted twice", text.lines().count()))))
        });
        let h_apt = s.spawn(|| {
            root.then(|| probe_val(Some((dir_size("/var/cache/apt/archives"), "/var/cache/apt/archives".into())))).flatten()
        });
        let h_journal = s.spawn(|| {
            root.then(|| probe_val(Some((dir_size("/var/log/journal").saturating_sub(JOURNAL_KEEP), "/var/log/journal".into())))).flatten()
        });
        let h_snap = s.spawn(|| {
            if !root {
                return None;
            }
            let snaps = old_snaps();
            let size: u64 = snaps
                .iter()
                .filter_map(|(n, r)| std::fs::metadata(format!("/var/lib/snapd/snaps/{n}_{r}.snap")).ok())
                .map(|m| m.blocks() * 512)
                .sum();
            probe_val(Some((size, snaps.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(", "))))
        });
        let h_autoremove = s.spawn(|| {
            if !root {
                return None;
            }
            let text = tool(40, &["apt-get", "--assume-no", "--purge", "autoremove"])?;
            let line = text.lines().find(|l| l.contains("disk space will be freed") || l.contains("Freed space:"))?;
            let at = line.find(|c: char| c.is_ascii_digit())?;
            let count = text.lines().find_map(|l| l.split_once(" to remove")?.0.split_whitespace().last());
            probe_val(Some((parse_size(&line[at..]), format!("packages to remove: {}", count.unwrap_or("?")))))
        });

        if let Ok(Some(list)) = h_docker_df.join() {
            for (id, v) in list {
                out.insert(id, v);
            }
        }
        for (id, res) in [
            ("docker-dangling", h_dangling.join()),
            ("sys-apt", h_apt.join()),
            ("sys-journal", h_journal.join()),
            ("sys-snap", h_snap.join()),
            ("sys-autoremove", h_autoremove.join()),
        ] {
            if let Ok(Some(v)) = res {
                out.insert(id, v);
            }
        }
    });
    out
}

const PROBE_TTL: u64 = 300;
/// Older answers are not used at all.
const PROBE_MAX: u64 = 86_400;
const PROBE_IDS: [&str; 8] = [
    "docker-builder",
    "docker-containers",
    "docker-images",
    "docker-dangling",
    "sys-apt",
    "sys-journal",
    "sys-snap",
    "sys-autoremove",
];

#[derive(Serialize, Deserialize)]
struct ProbeCache {
    time: u64,
    root: bool,
    probes: HashMap<String, Value>,
}

fn probe_cache_path() -> PathBuf {
    crate::cache::dir().join("probes.json")
}

/// Drops cached command probe results so the next scan reflects recent cleanups.
pub fn clear_probe_cache() {
    let _ = std::fs::remove_file(probe_cache_path());
}

fn load_probes(path: &Path) -> Option<ProbeCache> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Also says whether the answers are old enough to be asked for again.
fn probe_all_cached_at(
    path: &Path,
    fresh: bool,
    now: u64,
    root: bool,
    run: impl FnOnce() -> HashMap<&'static str, Value>,
) -> (HashMap<&'static str, Value>, bool) {
    if !fresh
        && let Some(c) = load_probes(path)
        && c.root == root
        && now >= c.time
        && now - c.time < PROBE_MAX
    {
        let age = now - c.time;
        let stale = age >= PROBE_TTL;
        let mut out = HashMap::with_capacity(c.probes.len());
        for (k, mut v) in c.probes {
            if let Some(&id) = PROBE_IDS.iter().find(|&&id| id == k) {
                if stale && let Some(note) = v["note"].as_str() {
                    let ago = if age < 7200 { format!("{} min", age / 60) } else { format!("{} h", age / 3600) };
                    v["note"] = format!("{note}, checked {ago} ago").into();
                }
                out.insert(id, v);
            }
        }
        return (out, stale);
    }
    let out = run();
    save_probes(path, now, root, &out);
    (out, false)
}

fn save_probes(path: &Path, now: u64, root: bool, out: &HashMap<&'static str, Value>) {
    let payload = ProbeCache {
        time: now,
        root,
        probes: out.iter().map(|(&k, v)| (k.to_string(), v.clone())).collect(),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Docker, apt and snap can take many seconds to answer. A quick scan does not wait for them when an answer from the
/// last day is there: it shows that one with its age and has them asked again in the background, for the next scan.
/// With `fresh`, or after one of their cleanups, it waits.
pub fn probe_all_cached(fresh: bool) -> HashMap<&'static str, Value> {
    let root = unsafe { libc::geteuid() } == 0;
    let (out, stale) = probe_all_cached_at(&probe_cache_path(), fresh, unix_now(), root, probe_all);
    if stale {
        let mut c = Command::new(crate::remote::own_exe());
        c.args(["agent", "probes"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // In a session of its own it outlives the connection of this scan.
        // SAFETY: setsid may be called between fork and exec.
        unsafe { c.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }) };
        let _ = c.spawn();
    }
    out
}

/// Asks the slow commands again and saves the answers, unless another process is at it.
pub fn refresh_probes() {
    let path = probe_cache_path();
    let Ok(lock) = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path.with_extension("lock")) else { return };
    let (Ok(()), Some(before)) = (lock.try_lock(), load_probes(&path)) else { return };
    // The one before may have just finished.
    if unix_now().saturating_sub(before.time) < PROBE_TTL {
        return;
    }
    let (now, out) = (unix_now(), probe_all());
    // After a cleanup these answers are too old. Then there is no file, or a newer one.
    if load_probes(&path).is_some_and(|c| c.time == before.time) {
        save_probes(&path, now, unsafe { libc::geteuid() } == 0, &out);
    }
}

pub fn run_command(id: &str) -> Result<(), String> {
    let keep = format!("--vacuum-size={JOURNAL_KEEP}");
    let args: Vec<&str> = match id {
        "docker-builder" => vec!["docker", "builder", "prune", "-af"],
        "docker-containers" => vec!["docker", "container", "prune", "-f"],
        "docker-images" => vec!["docker", "image", "prune", "-af"],
        "docker-dangling" => vec!["docker", "image", "prune", "-f"],
        "sys-apt" => vec!["apt-get", "clean"],
        "sys-journal" => vec!["journalctl", "--rotate", &keep],
        "sys-autoremove" => vec!["apt-get", "-y", "--purge", "autoremove"],
        "sys-snap" => {
            for (name, rev) in old_snaps() {
                exec(&["snap", "remove", &name, &format!("--revision={rev}")])?;
            }
            return Ok(());
        }
        _ => return Err("unknown command".into()),
    };
    exec(&args)
}

fn exec(args: &[&str]) -> Result<(), String> {
    let out = Command::new("timeout")
        .arg("900")
        .args(args)
        .envs([("LC_ALL", "C"), ("DEBIAN_FRONTEND", "noninteractive")])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.trim().lines().last().unwrap_or("command failed").chars().take(300).collect())
}

/// Ok only if git confirms that removing this worktree loses no work.
pub fn worktree_is_clean(path: &Path) -> Result<(), String> {
    let git = path.join(".git");
    let meta = std::fs::symlink_metadata(&git).map_err(|_| "not a git worktree")?;
    if !meta.is_file() {
        return Err("a full clone, not a worktree".into());
    }
    // Repo config can start programs, so git runs as the owner of the files, never as root.
    let run = |args: &[&str]| -> Result<String, String> {
        let mut c = Command::new("timeout");
        c.args(["20", "git", "--no-optional-locks", "-c", "core.fsmonitor=false", "-C"]).arg(path).args(args);
        c.env("GIT_TERMINAL_PROMPT", "0").env_remove("GIT_DIR");
        if unsafe { libc::geteuid() } == 0 {
            c.uid(meta.uid()).gid(meta.gid()).env("HOME", "/nonexistent");
        }
        let out = c.output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err("git could not check it".into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    if !run(&["status", "--porcelain"])?.is_empty() {
        return Err("has uncommitted changes".into());
    }
    if run(&["for-each-ref", "--contains", "HEAD", "--count=1"])?.is_empty() {
        return Err("has commits on no branch".into());
    }
    Ok(())
}

/// Lowest priority for CPU and disk, so that real work on the server always goes first.
pub fn be_nice() {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        let p: libc::sched_param = std::mem::zeroed();
        libc::sched_setscheduler(0, libc::SCHED_IDLE, &p);
        const IDLE_CLASS: i32 = 3 << 13;
        libc::syscall(libc::SYS_ioprio_set, 1, 0, IDLE_CLASS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_in_use_when_something_inside_it_is() {
        let mut o = OpenFiles { names: vec!["node".into()], ..Default::default() };
        o.paths.extend(["/a/b-c/x", "/a/b.d", "/srv//app/run.sh/", "/swap"].map(|p| (plain(p), 0)));
        for p in ["/", "/a", "/a/", "/a/b-c", "/a/b-c/x", "/a/b.d", "/srv/app", "/srv/app/run.sh", "/swap"] {
            assert_eq!(o.user_of(Path::new(p)), Some("node"), "{p}");
        }
        for p in ["/a/b", "/a/b-c/x/y", "/a/b-", "/sr", "/swa", "/z"] {
            assert_eq!(o.user_of(Path::new(p)), None, "{p}");
        }
    }

    #[test]
    fn what_cannot_be_read_without_a_trace_stays_closed() {
        for (mount, dir, ok) in [
            (libc::ST_NOATIME, false, true),
            (libc::ST_NOATIME, true, true),
            (libc::ST_NODIRATIME, true, true),
            (libc::ST_NODIRATIME, false, false),
            (libc::ST_NOSUID | libc::ST_NODEV, true, false),
        ] {
            assert_eq!(leaves_dates(mount, dir), ok, "{mount} {dir}");
        }
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::statvfs(c"/etc".as_ptr(), &mut s) }, 0);
        let mine = unsafe { libc::geteuid() } == std::fs::metadata("/etc").unwrap().uid() || unsafe { libc::geteuid() } == 0;
        let got = quiet_open(c"/etc", libc::O_DIRECTORY).map(|_| ()).map_err(|e| e.raw_os_error());
        assert_eq!(got, if mine || leaves_dates(s.f_flag, true) { Ok(()) } else { Err(Some(libc::EPERM)) });
    }

    #[test]
    fn a_mapped_file_with_an_odd_name_hides_no_other() {
        let d = std::env::temp_dir().join(format!("diskbroom-maps-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let odd = d.join(OsStr::from_bytes(b"odd\xff"));
        let files = [odd, d.join("plain")];
        // The kernel lists them by address. One before and one after shows that neither ends the list.
        let maps: Vec<_> = files.iter().chain(&files).map(|p| {
            std::fs::write(p, [0; 4096]).unwrap();
            let f = std::fs::OpenOptions::new().read(true).write(true).open(p).unwrap();
            unsafe { libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, f.as_raw_fd(), 0) }
        }).collect();
        let o = OpenFiles::of([std::process::id().to_string()].iter(), true);
        for p in &files {
            let m = std::fs::metadata(p).unwrap();
            assert!(o.user_of(p).is_some() && o.writing.contains(&(m.dev(), m.ino())), "{p:?}");
        }
        maps.into_iter().for_each(|m| assert_eq!(unsafe { libc::munmap(m, 4096) }, 0));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A program of its own that holds `files` as its first open files until it is dropped.
    struct Holder(std::process::Child);

    impl Holder {
        fn new(files: [std::fs::File; 2]) -> Self {
            let [a, b] = files;
            Holder(Command::new("sleep").arg("300").stdin(a).stdout(b).spawn().unwrap())
        }
        fn pid(&self) -> String {
            self.0.id().to_string()
        }
    }

    impl Drop for Holder {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn open(p: &Path, write: bool) -> std::fs::File {
        std::fs::OpenOptions::new().read(true).write(write).open(p).unwrap()
    }

    fn fixture(name: &str) -> PathBuf {
        let d = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("diskbroom-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_file_named_like_a_deleted_one_is_in_use() {
        let d = fixture("named");
        let p = d.join("real (deleted)");
        std::fs::write(&p, vec![1; 12 << 20]).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(100 * 86400);
        std::fs::File::open(&p).unwrap().set_times(std::fs::FileTimes::new().set_accessed(old)).unwrap();
        let (m, dir) = (std::fs::metadata(&p).unwrap(), std::fs::metadata(&d).unwrap());
        for write in [false, true] {
            let held = Holder::new([open(&p, write), open(&p, write)]);
            for writing in [false, true] {
                let o = OpenFiles::load(writing);
                let what = format!("open for writing: {write}, asked for writers: {writing}");
                assert_eq!((o.user_of(&p), o.user_of(&d), o.user_of(&d.join("real"))), (Some("sleep"), Some("sleep"), None), "{what}");
                assert_eq!(o.holds(&p).as_deref(), Some("in use by sleep"), "{what}");
                assert_eq!(o.writing.contains(&(m.dev(), m.ino())), write && writing, "{what}");
                assert_eq!(o.writing_dirs.contains(&(dir.dev(), dir.ino())), write && writing, "{what}");
                assert!(!o.ghost_ids.contains(&(m.dev(), m.ino())), "{what}");
            }
            drop(held);
            let o = OpenFiles::load(true);
            assert!(o.user_of(&p).is_none() && !o.writing.contains(&(m.dev(), m.ino())), "closed again");
        }
        let after = std::fs::metadata(&p).unwrap();
        assert_eq!((m.atime(), m.atime_nsec()), (after.atime(), after.atime_nsec()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_a_file_without_any_name_left_is_a_ghost() {
        let d = fixture("ghost");
        let (gone, one, two) = (d.join("gone (deleted)"), d.join("one"), d.join("in/two"));
        std::fs::create_dir_all(d.join("in")).unwrap();
        for p in [&gone, &one] {
            std::fs::write(p, vec![1; 12 << 20]).unwrap();
        }
        std::fs::hard_link(&one, &two).unwrap();
        let memory = unsafe { std::fs::File::from_raw_fd(libc::memfd_create(c"held".as_ptr(), libc::MFD_CLOEXEC)) };
        std::io::Write::write_all(&mut &memory, &vec![1; 12 << 20]).unwrap();
        let of = |f: std::io::Result<std::fs::Metadata>| f.map(|m| (m.dev(), m.ino())).unwrap();
        let (gone_id, linked, memory_id, dir) = (of(gone.metadata()), of(one.metadata()), of(memory.metadata()), of(d.metadata()));
        let held = [
            Holder::new([open(&gone, true), open(&gone, false)]),
            Holder::new([open(&gone, true), open(&one, true)]),
            Holder::new([memory.try_clone().unwrap(), memory]),
        ];
        std::fs::remove_file(&gone).unwrap();
        std::fs::remove_file(&one).unwrap();
        for writing in [false, true] {
            let o = OpenFiles::load(writing);
            let ghosts: Vec<_> = o.ghost_ids.iter().zip(&o.ghosts).filter(|(id, _)| [gone_id, linked, memory_id].contains(id)).collect();
            assert_eq!(ghosts.len(), 1, "{ghosts:?}");
            assert!(*ghosts[0].0 == gone_id && ghosts[0].1["path"] == gone.to_str().unwrap() && ghosts[0].1["size"].as_u64() >= Some(12 << 20), "{ghosts:?}");
            // The other name still shows this file, which can grow.
            assert_eq!((o.writing.contains(&linked), o.writing_dirs.contains(&dir)), (writing, writing));
            assert!(!o.writing.contains(&gone_id) && !o.writing.contains(&memory_id));
        }
        drop(held);
        assert!(!OpenFiles::load(true).ghost_ids.contains(&gone_id));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_asked_about_stays_protected() {
        let d = fixture("unasked");
        let files = [d.join("real (deleted)"), d.join("plain")];
        files.iter().for_each(|p| std::fs::write(p, "x").unwrap());
        let held = Holder::new(files.each_ref().map(|p| open(p, true)));
        let pid = held.pid();
        // From here on the kernel refuses this one call to this thread. Folders are looked up with another call.
        let o = std::thread::spawn(move || {
            let step = |code: u32, jt, jf, k| libc::sock_filter { code: code as u16, jt, jf, k };
            let mut steps = [
                step(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0),
                step(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, 0, 1, libc::SYS_newfstatat as u32),
                step(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ERRNO | libc::ESTALE as u32),
                step(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW),
            ];
            let filter = libc::sock_fprog { len: steps.len() as u16, filter: steps.as_mut_ptr() };
            unsafe {
                assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
                assert_eq!(libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &filter), 0);
            }
            assert!(Dir(std::fs::File::open("/").unwrap().into()).stat(c"etc", 0).is_none());
            OpenFiles::of([pid].iter(), true)
        });
        let o = o.join().unwrap();
        let dir = d.metadata().unwrap();
        assert!(files.iter().all(|p| o.user_of(p).is_some()) && o.ghosts.is_empty());
        assert!(o.writing_dirs.contains(&(dir.dev(), dir.ino())));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_held_file_is_seen_while_others_open_and_close() {
        let d = fixture("busy");
        let (p, other) = (d.join("real (deleted)"), d.join("other (deleted)"));
        [&p, &other].iter().for_each(|p| std::fs::write(p, vec![1; 12 << 20]).unwrap());
        let id = |p: &Path| p.metadata().map(|m| (m.dev(), m.ino())).unwrap();
        let script = r#"exec 3<>"$1"; while :; do exec 4<>"$2"; exec 4>&-; exec 4<"$1"; exec 4>&-; done"#;
        let busy = Holder(Command::new("sh").args(["-c", script, "sh"]).args([&p, &other]).spawn().unwrap());
        let sees = |o: &OpenFiles| o.user_of(&p).is_some() && o.writing.contains(&id(&p));
        let ready = (0..500).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            sees(&OpenFiles::of([busy.pid()].iter(), true))
        });
        assert!(ready);
        for _ in 0..2000 {
            let o = OpenFiles::of([busy.pid()].iter(), true);
            assert!(sees(&o) && o.ghosts.is_empty());
        }
        drop(busy);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn looking_leaves_access_dates_alone() {
        let d = std::env::temp_dir().join(format!("diskbroom-quiet-{}", std::process::id()));
        std::fs::create_dir_all(d.join("in")).unwrap();
        std::fs::write(d.join("in/a.service"), "ExecStart=/srv/run").unwrap();
        let all = [d.join("in/a.service"), d.join("in"), d.clone()];
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(100 * 86400);
        for p in &all {
            std::fs::File::open(p).unwrap().set_times(std::fs::FileTimes::new().set_accessed(old)).unwrap();
        }
        let dates = || all.each_ref().map(|p| std::fs::metadata(p).map(|m| (m.atime(), m.atime_nsec(), m.ctime(), m.ctime_nsec())).unwrap());
        let before = dates();
        assert_eq!((quiet_read(&all[0]).unwrap().as_str(), names(&d).unwrap()), ("ExecStart=/srv/run", vec!["in".into()]));
        assert!(dir_size(&d) > 0 && names(&all[0]).is_err());
        assert_eq!(before, dates());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1.5GB (50%)"), 1_500_000_000);
        assert_eq!(parse_size("523 MB"), 523_000_000);
        assert_eq!(parse_size("1,024 kB"), 1_024_000);
        assert_eq!(parse_size("0B"), 0);
    }

    #[test]
    fn wsl_counts_the_linux_disk_and_no_windows_drive() {
        let m = parse_mounts(
            "60 80 8:32 / / rw,relatime - ext4 /dev/sdc rw\n\
             61 60 0:27 / /mnt/wsl rw,relatime shared:1 - tmpfs none rw\n\
             62 60 0:29 / /usr/lib/wsl/drivers ro,nosuid - 9p drivers ro,aname=drivers;fmask=222\n\
             63 60 0:32 / /usr/lib/wsl/lib rw - overlay none rw,lowerdir=/gpu_lib\n\
             64 60 0:2 /init /init ro - rootfs rootfs rw\n\
             65 60 8:32 / /mnt/wslg/distro ro - ext4 /dev/sdc rw\n\
             66 60 0:70 / /mnt/c rw,noatime - 9p C:\\134 rw,aname=drvfs;path=C:\\134;uid=1000\n\
             67 60 0:71 / /mnt/my\\040disk rw,noatime - virtiofs drvfsaD rw\n",
        );
        let disks: Vec<_> = real(&m).iter().map(|m| m.path.to_str().unwrap()).collect();
        assert_eq!(disks, ["/"]);
        let foreign: Vec<_> = m.iter().filter(|m| m.foreign()).map(|m| m.path.to_str().unwrap()).collect();
        assert_eq!(foreign, ["/usr/lib/wsl/drivers", "/mnt/c", "/mnt/my disk"]);
        assert_eq!(native_path("/usr/bin:/mnt/c/Windows/System32:/snap/bin"), "/usr/bin:/snap/bin");
    }

    #[test]
    fn worktree_check_protects_unsaved_work() {
        let root = std::env::temp_dir().join(format!("diskbroom-git-{}", std::process::id()));
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let git = |dir: &str, args: &[&str]| {
            let ok = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"]).arg(root.join(dir)).args(args).output();
            assert!(ok.unwrap().status.success(), "{args:?}");
        };
        git("repo", &["init", "-q"]);
        git("repo", &["commit", "-q", "--allow-empty", "-m", "a"]);
        git("repo", &["worktree", "add", "-q", "--detach", "../wt"]);
        let wt = root.join("wt");
        assert_eq!(worktree_is_clean(&wt), Ok(()));
        std::fs::write(wt.join("new"), "x").unwrap();
        assert!(worktree_is_clean(&wt).unwrap_err().contains("uncommitted"));
        git("wt", &["add", "."]);
        git("wt", &["commit", "-q", "-m", "b"]);
        assert!(worktree_is_clean(&wt).unwrap_err().contains("no branch"));
        assert!(worktree_is_clean(&root.join("repo")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn probe_cache_reuses_fresh_results_and_invalidates() {
        let root = std::env::temp_dir().join(format!("diskbroom-probes-{}", std::process::id()));
        let path = root.join("probes.json");
        let _ = std::fs::remove_dir_all(&root);
        let mut calls = 0u32;
        let sample = |n: u32| {
            let mut m = HashMap::new();
            m.insert("sys-autoremove", json!({"path": "", "size": u64::from(n) * (2 << 20), "note": "ok"}));
            m
        };
        let r1 = probe_all_cached_at(&path, false, 1000, true, || {
            calls += 1;
            sample(calls)
        });
        assert_eq!(calls, 1);
        let r1 = r1.0;
        assert_eq!(r1["sys-autoremove"]["size"], 2 << 20);
        // Within TTL and same root flag: cache hit, closure does not run.
        let r2 = probe_all_cached_at(&path, false, 1200, true, || {
            calls += 1;
            sample(calls)
        });
        assert_eq!(calls, 1);
        assert!(!r2.1);
        let r2 = r2.0;
        assert_eq!(r2["sys-autoremove"]["size"], 2 << 20);
        // Different root flag: cache miss.
        let _ = probe_all_cached_at(&path, false, 1201, false, || {
            calls += 1;
            sample(calls)
        });
        assert_eq!(calls, 2);
        // Older: the saved answer with its age, and the wish to ask again.
        let (old, stale) = probe_all_cached_at(&path, false, 1201 + 7200, false, || unreachable!());
        assert!(stale && old["sys-autoremove"]["note"] == "ok, checked 2 h ago");
        // More than a day old: asked again.
        let _ = probe_all_cached_at(&path, false, 1201 + PROBE_MAX, false, || {
            calls += 1;
            sample(calls)
        });
        assert_eq!(calls, 3);
        // Explicit fresh=true: cache miss even within TTL.
        let _ = probe_all_cached_at(&path, true, 1610, false, || {
            calls += 1;
            sample(calls)
        });
        assert_eq!(calls, 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mountinfo_unescapes_spaces_and_excludes_tmpfs_with_space() {
        let text = "22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw
23 22 0:45 / /my\\040ram rw,nosuid - tmpfs tmpfs rw
24 22 8:2 / /my\\040disk rw,noatime - ext4 /dev/sdb1 rw
";
        let mounts = parse_mounts(text);
        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts[1].path, Path::new("/my ram"));
        assert_eq!(mounts[1].fs, "tmpfs");
        assert_eq!(mounts[2].path, Path::new("/my disk"));
        assert!(mounts[2].noatime);
        let real_paths: Vec<&Path> = real(&mounts).into_iter().map(|m| m.path.as_path()).collect();
        assert!(real_paths.contains(&Path::new("/")));
        assert!(real_paths.contains(&Path::new("/my disk")));
        assert!(!real_paths.contains(&Path::new("/my ram")));
    }
}
