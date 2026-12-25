//! Deletes what the user picked. Every request is checked again here, on the machine that owns the files.

use crate::rules::{self, How, Matcher};
use crate::system::{self, OpenFiles};
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::{CString, OsStr};
use std::io::{Error, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const DAY: i64 = 86400;

#[derive(Deserialize)]
pub struct Item {
    rule: String,
    #[serde(default)]
    path: PathBuf,
    #[serde(default)]
    days: i64,
    /// When the scan ran in which this was picked.
    #[serde(default)]
    seen: i64,
}

#[derive(Deserialize)]
pub struct Request {
    items: Vec<Item>,
}

fn cstr(s: &OsStr) -> Result<CString, Error> {
    CString::new(s.as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
}

fn check(r: i32) -> Result<i32, Error> {
    if r < 0 { Err(Error::last_os_error()) } else { Ok(r) }
}

fn open_dir(parent: i32, name: &OsStr) -> Result<OwnedFd, Error> {
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = check(unsafe { libc::openat(parent, cstr(name)?.as_ptr(), flags) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn stat(parent: i32, name: &OsStr) -> Result<libc::stat, Error> {
    let mut s: libc::stat = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstatat(parent, cstr(name)?.as_ptr(), &mut s, libc::AT_SYMLINK_NOFOLLOW) })?;
    Ok(s)
}

/// Opens the folder that holds `path` one step at a time. A symlink anywhere on the way is an error,
/// so nobody can swap a folder and point a root cleanup somewhere else.
fn open_parent(path: &Path) -> Result<OwnedFd, Error> {
    let mut fd = open_dir(libc::AT_FDCWD, OsStr::new("/"))?;
    for c in path.parent().ok_or(ErrorKind::InvalidInput)?.components() {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => fd = open_dir(fd.as_raw_fd(), n)?,
            _ => return Err(ErrorKind::InvalidInput.into()),
        }
    }
    Ok(fd)
}

struct Sweep<'a> {
    /// Only delete files last touched before this time.
    before: Option<i64>,
    /// Skip files that are open. Whole-path removals check this once up front instead.
    open: Option<&'a OpenFiles>,
    freed: u64,
    error: Option<String>,
}

impl Sweep<'_> {
    fn note(&mut self, path: &Path, e: Error) {
        if e.kind() != ErrorKind::NotFound {
            self.error.get_or_insert_with(|| format!("{}: {e}", path.display()));
        }
    }

    /// Deletes `name` inside the open folder `parent`. Returns true if it is gone.
    fn remove(&mut self, parent: i32, name: &OsStr, path: &Path) -> bool {
        let r = self.try_remove(parent, name, path);
        r.unwrap_or_else(|e| {
            self.note(path, e);
            false
        })
    }

    fn try_remove(&mut self, parent: i32, name: &OsStr, path: &Path) -> Result<bool, Error> {
        let s = stat(parent, name)?;
        let bytes = s.st_blocks as u64 * 512;
        if s.st_mode & libc::S_IFMT == libc::S_IFDIR {
            // Claude Code keeps its long-term notes next to old chats.
            if self.before.is_some() && name == "memory" {
                return Ok(false);
            }
            let fd = open_dir(parent, name)?;
            if !self.sweep(&fd, path, s.st_dev)? {
                return Ok(false);
            }
            check(unsafe { libc::unlinkat(parent, cstr(name)?.as_ptr(), libc::AT_REMOVEDIR) })?;
            self.freed += bytes;
            return Ok(true);
        }
        if self.before.is_some_and(|t| s.st_mtime.max(s.st_ctime) >= t) || self.open.is_some_and(|o| o.user_of(path).is_some()) {
            return Ok(false);
        }
        check(unsafe { libc::unlinkat(parent, cstr(name)?.as_ptr(), 0) })?;
        if s.st_nlink == 1 {
            self.freed += bytes;
        }
        Ok(true)
    }

    /// Empties an open folder. Returns true if it should go too: everything inside went and,
    /// with an age limit, there was something inside.
    fn sweep(&mut self, fd: &OwnedFd, path: &Path, dev: libc::dev_t) -> Result<bool, Error> {
        let raw = fd.as_raw_fd();
        let mut own: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(raw, &mut own) })?;
        if own.st_dev != dev {
            return Err(Error::other("another disk is mounted here"));
        }
        // Go's module cache is read-only, which stops its own owner from deleting it.
        if own.st_mode & 0o200 == 0 && self.before.is_none() {
            unsafe { libc::fchmod(raw, own.st_mode & 0o7777 | 0o700) };
        }
        let (mut all, mut any) = (true, false);
        for name in system::names(Path::new(&format!("/proc/self/fd/{raw}")))? {
            let child = path.join(&name);
            // A mount point must never be crossed, not even one from the same disk.
            let s = stat(raw, &name);
            if s.is_ok_and(|s| s.st_dev != dev) {
                self.note(&child, Error::other("another disk is mounted here"));
                all = false;
                continue;
            }
            any = true;
            all &= self.remove(raw, &name, &child);
        }
        Ok(all && (any || self.before.is_none()))
    }
}

struct Cleaner {
    matcher: Matcher,
    mounts: Vec<PathBuf>,
    /// Windows drives in WSL and network folders.
    foreign: Vec<PathBuf>,
    open: OpenFiles,
    now: i64,
}

impl Cleaner {
    fn clean(&self, it: &Item) -> Result<(u64, Option<String>), String> {
        let (path, custom) = (it.path.as_path(), it.rule == "custom");
        let rule = rules::find(&it.rule);
        if let Some(r) = rule.filter(|r| r.how == How::Command) {
            let free = || system::disks(&system::mounts()).iter().map(|d| d.total - d.used).sum::<u64>();
            let before = free();
            system::run_command(r.id)?;
            return Ok((free().saturating_sub(before), None));
        }
        if custom {
            if let Some(why) = rules::protected(path, &self.matcher.homes) {
                return Err(why.into());
            }
            if let Some(why) = self.open.holds(path) {
                return Err(why);
            }
        } else {
            let r = rule.ok_or("unknown rule")?;
            if !rules::plain(path) || !self.matcher.check(r, path) {
                return Err("this path no longer matches its rule".into());
            }
            let why = match r.how {
                How::Truncate => None,
                // Open files are skipped one by one.
                How::Older => self.open.unread.clone(),
                _ => self.open.blocks(r, path),
            };
            if let Some(why) = why {
                return Err(why);
            }
            if r.worktree {
                system::worktree_is_clean(path)?;
            }
            if r.keep_newest && self.is_newest(path) {
                return Err("newest version, kept".into());
            }
        }
        if self.foreign.iter().any(|m| path.starts_with(m)) {
            return Err("this is a Windows or network drive".into());
        }
        if self.mounts.iter().any(|m| m.starts_with(path)) {
            return Err("another disk is mounted here".into());
        }
        let how = rule.map_or(How::Remove, |r| r.how);
        let name = path.file_name().ok_or("bad path")?;
        let explain = |e: Error| match e.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => "a symlink is in the way".to_string(),
            Some(libc::ENOENT) if path.to_string_lossy().contains('\u{fffd}') => "its name is not valid text, so it can only be deleted by hand".to_string(),
            Some(libc::ENOENT) => "already gone".to_string(),
            _ => e.to_string(),
        };
        let parent = open_parent(path).map_err(explain)?;
        let top = stat(parent.as_raw_fd(), name).map_err(explain)?;
        if top.st_mode & libc::S_IFMT == libc::S_IFLNK {
            return Err("this is a symlink".into());
        }
        // A time ahead of the clock says nothing about before or after.
        if how == How::Remove && it.seen > 0 && top.st_ctime > it.seen && top.st_ctime <= self.now {
            return Err("changed after the scan, scan again to see what it is now".into());
        }
        let mut s = Sweep { before: None, open: None, freed: 0, error: None };
        match how {
            How::Truncate => {
                let flags = libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
                let c = cstr(name).map_err(explain)?;
                let fd = check(unsafe { libc::openat(parent.as_raw_fd(), c.as_ptr(), flags) }).map_err(explain)?;
                let f = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
                let m = f.metadata().map_err(explain)?;
                f.set_len(0).map_err(explain)?;
                s.freed = m.blocks() * 512;
            }
            How::Remove => {
                s.remove(parent.as_raw_fd(), name, path);
            }
            How::Empty | How::Older => {
                if how == How::Older {
                    if ![7, 30, 90].contains(&it.days) {
                        return Err("pick 7, 30 or 90 days".into());
                    }
                    s.before = Some(self.now - it.days * DAY);
                    s.open = Some(&self.open);
                }
                if top.st_mode & libc::S_IFMT == libc::S_IFDIR {
                    let fd = open_dir(parent.as_raw_fd(), name).map_err(explain)?;
                    s.sweep(&fd, path, top.st_dev).map_err(explain)?;
                } else {
                    s.remove(parent.as_raw_fd(), name, path);
                }
            }
            How::Command => unreachable!("handled above"),
        }
        Ok((s.freed, s.error))
    }

    /// Also true when a version could not be read, because then nobody knows.
    fn is_newest(&self, path: &Path) -> bool {
        let newest = |p: &Path| -> Result<i64, Error> {
            let own = std::fs::symlink_metadata(p).map_or(0, |m| m.mtime().max(m.ctime()));
            let inner = match system::names(p) {
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => vec![],
                r => r?,
            };
            let inner = inner.into_iter().filter_map(|n| std::fs::symlink_metadata(p.join(n)).ok());
            Ok(inner.map(|m| m.mtime().max(m.ctime())).fold(own, i64::max))
        };
        let newer = || -> Result<bool, Error> {
            let (mine, dir) = (newest(path)?, path.parent().ok_or(ErrorKind::InvalidInput)?);
            let mut newer = false;
            for p in system::names(dir)?.into_iter().map(|n| dir.join(n)).filter(|p| p != path) {
                newer |= newest(&p)? > mine;
            }
            Ok(newer)
        };
        !newer().unwrap_or(false)
    }
}

pub fn run(req: Request, emit: impl Fn(&Value)) {
    // Each level of folders keeps a file open, and the usual limit is 1024.
    // shortcut: about 4,000 levels, delete without open parents if deeper trees turn up.
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) } == 0 {
        l.rlim_cur = l.rlim_cur.max(l.rlim_max.min(4096));
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &l) };
    }
    let mounts = system::mounts();
    let mut c = Cleaner {
        matcher: Matcher::load(),
        foreign: mounts.iter().filter(|m| m.foreign()).map(|m| m.path.clone()).collect(),
        mounts: mounts.into_iter().map(|m| m.path).collect(),
        open: OpenFiles::load(false),
        now: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64),
    };
    let mut total = 0;
    for (i, it) in req.items.iter().enumerate() {
        emit(&json!({"t": "progress", "phase": format!("Cleaning {} of {}", i + 1, req.items.len()), "bytes": total}));
        let (freed, error) = match c.clean(it) {
            Ok(x) => x,
            Err(e) => (0, Some(e)),
        };
        total += freed;
        // A command can run for minutes. What is in use may be different by then.
        if it.path.as_os_str().is_empty() && i + 1 < req.items.len() {
            c.open = OpenFiles::load(false);
        }
        emit(&json!({"t": "item", "rule": it.rule, "path": it.path.to_string_lossy(), "freed": freed, "error": error}));
    }
    // Only these commands change what docker, apt and snap say.
    if req.items.iter().any(|i| i.path.as_os_str().is_empty()) {
        system::clear_probe_cache();
    }
    emit(&json!({"t": "cleaned", "freed": total}));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup(name: &str) -> (PathBuf, Cleaner) {
        let tmp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let home = tmp.join(format!("diskbroom-clean-{name}-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let matcher = Matcher::new(vec![home.to_str().unwrap().into()]);
        (home, Cleaner { matcher, mounts: vec![], foreign: vec![], open: OpenFiles::default(), now: 0 })
    }
    fn item(rule: &str, path: PathBuf, days: i64) -> Item {
        Item { rule: rule.into(), path, days, seen: 0 }
    }

    #[test]
    fn empties_a_cache_and_refuses_everything_else() {
        let (home, c) = setup("empty");
        let pip = home.join(".cache/pip");
        fs::create_dir_all(pip.join("a/b")).unwrap();
        fs::write(pip.join("a/b/f"), vec![1u8; 1 << 20]).unwrap();
        std::os::unix::fs::symlink("/etc", pip.join("link")).unwrap();
        let (freed, err) = c.clean(&item("dev-caches", pip.clone(), 0)).unwrap();
        assert!(freed >= 1 << 20 && err.is_none(), "{err:?}");
        assert_eq!(fs::read_dir(&pip).unwrap().count(), 0);
        assert!(Path::new("/etc/passwd").exists());
        for (r, p) in [("dev-caches", home.join("docs")), ("nope", pip.clone()), ("custom", home.clone()), ("custom", "/etc/hosts".into())] {
            assert!(c.clean(&item(r, p, 0)).is_err());
        }
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn nothing_goes_while_services_are_unknown() {
        let (home, mut c) = setup("unread");
        let (pip, logs) = (home.join(".cache/pip/f"), home.join(".claude/debug/p/f"));
        for f in [&pip, &logs] {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        }
        c.now = i64::MAX / 2;
        c.open.unread = Some("closed".into());
        let picks = [("dev-caches", ".cache/pip", 0), ("custom", ".cache/pip", 0), ("ai-logs", ".claude/debug", 7)];
        for (rule, path, days) in picks {
            assert_eq!(c.clean(&item(rule, home.join(path), days)), Err("closed".into()), "{rule}");
        }
        assert!(pip.exists() && logs.exists());
        c.open.unread = None;
        for (rule, path, days) in picks {
            assert!(c.clean(&item(rule, home.join(path), days)).is_ok(), "{rule}");
        }
        assert!(!pip.exists() && !logs.exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn never_follows_a_swapped_folder() {
        let (home, c) = setup("link");
        fs::create_dir_all(home.join("real/pip")).unwrap();
        fs::write(home.join("real/pip/keep"), "x").unwrap();
        std::os::unix::fs::symlink(home.join("real"), home.join(".cache")).unwrap();
        assert!(c.clean(&item("dev-caches", home.join(".cache/pip"), 0)).is_err());
        assert!(c.clean(&item("custom", home.join(".cache/pip/keep"), 0)).is_err());
        assert!(home.join("real/pip/keep").exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn only_an_older_version_can_go() {
        let (home, c) = setup("versions");
        let dir = home.join(".vscode-server/cli/servers");
        let put = |name: &str, days: u64| {
            fs::create_dir_all(dir.join(name)).unwrap();
            let f = fs::File::create(dir.join(name).join("log.txt")).unwrap();
            f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(days * 86400)).unwrap();
        };
        put("Stable-old", 1);
        put("Stable-new", 2);
        assert!(c.clean(&item("ai-versions", dir.join("Stable-new"), 0)).is_err());
        assert!(c.clean(&item("ai-versions", dir.join("Stable-old"), 0)).is_ok());
        assert!(dir.join("Stable-new").exists() && !dir.join("Stable-old").exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn age_limit_keeps_new_files_and_empty_folders() {
        let (home, mut c) = setup("older");
        let dir = home.join(".claude/projects");
        fs::create_dir_all(dir.join("p/empty")).unwrap();
        fs::create_dir_all(dir.join("p/memory")).unwrap();
        fs::write(dir.join("p/memory/MEMORY.md"), "x").unwrap();
        fs::write(dir.join("p/chat.jsonl"), "x").unwrap();
        let now = fs::metadata(dir.join("p/chat.jsonl")).unwrap().ctime();
        c.now = now + 5 * DAY;
        assert_eq!(c.clean(&item("ai-sessions", dir.clone(), 7)).unwrap().0, 0);
        assert!(dir.join("p/chat.jsonl").exists());
        assert!(c.clean(&item("ai-sessions", dir.clone(), 0)).is_err());
        c.now = now + 8 * DAY;
        assert!(c.clean(&item("ai-sessions", dir.clone(), 7)).unwrap().0 > 0);
        assert!(!dir.join("p/chat.jsonl").exists() && dir.join("p/empty").exists());
        assert!(dir.join("p/memory/MEMORY.md").exists());
        fs::remove_dir_all(&home).unwrap();
    }
}
