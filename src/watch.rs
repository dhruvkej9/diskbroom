//! Linux fanotify filesystem watcher that tracks dirty directories with 0% idle CPU.
//! When active, repeat scans skip kernel stat syscalls on all clean folders and only re-read
//! directories that actually changed. Falls back silently to normal quick-scan if unavailable.

use crate::{cache, system};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAGIC: &[u8; 8] = b"dbwatch1";
const HEADER_LEN: usize = 25; // MAGIC (8) + pid (4) + session_id (8) + overflow (1) + count (4)

// Linux fanotify ABI constants (identical on x86_64 and aarch64).
const FAN_CLASS_NOTIF: libc::c_uint = 0x0000_0000;
const FAN_CLOEXEC: libc::c_uint = 0x0000_0001;
const FAN_NONBLOCK: libc::c_uint = 0x0000_0002;
const FAN_REPORT_FID: libc::c_uint = 0x0000_0200;
const FAN_REPORT_DIR_FID: libc::c_uint = 0x0000_0400;

const FAN_MARK_ADD: libc::c_uint = 0x0000_0001;
const FAN_MARK_FILESYSTEM: libc::c_uint = 0x0000_0100;

const FAN_ATTRIB: u64 = 0x0000_0004;
const FAN_CLOSE_WRITE: u64 = 0x0000_0008;
const FAN_MOVED_FROM: u64 = 0x0000_0040;
const FAN_MOVED_TO: u64 = 0x0000_0080;
const FAN_CREATE: u64 = 0x0000_0100;
const FAN_DELETE: u64 = 0x0000_0200;
const FAN_Q_OVERFLOW: u64 = 0x0000_4000;
const FAN_ONDIR: u64 = 0x4000_0000;

const FAN_EVENT_INFO_TYPE_FID: u8 = 1;
const FAN_EVENT_INFO_TYPE_DFID: u8 = 2;
const FAN_EVENT_INFO_TYPE_DFID_NAME: u8 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct FanotifyEventMetadata {
    event_len: u32,
    vers: u8,
    reserved: u8,
    metadata_len: u16,
    mask: u64,
    fd: i32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FanotifyEventInfoHeader {
    info_type: u8,
    pad: u8,
    len: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FanotifyEventInfoFid {
    hdr: FanotifyEventInfoHeader,
    fsid: [i32; 2],
    // Followed immediately by struct file_handle { handle_bytes: u32, handle_type: i32, f_handle: [u8] }
}

pub fn state_path() -> PathBuf {
    cache::dir().join("watch.state")
}

fn random_session() -> u64 {
    let mut b = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, &mut b);
    }
    let v = u64::from_le_bytes(b);
    if v == 0 { 1 } else { v }
}

fn pid_alive(pid: u32) -> bool {
    pid > 0 && unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || *libc::__errno_location() == libc::EPERM }
}

fn write_state(path: &Path, pid: u32, session_id: u64, overflow: bool, dirty: &HashSet<(u64, u64)>) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(p) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    }
    let tmp = path.with_extension("state.tmp");
    let _ = std::fs::remove_file(&tmp);
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let mut out = std::io::BufWriter::new(file);
    out.write_all(MAGIC)?;
    out.write_all(&pid.to_le_bytes())?;
    out.write_all(&session_id.to_le_bytes())?;
    out.write_all(&[u8::from(overflow)])?;
    let count = u32::try_from(dirty.len()).unwrap_or(u32::MAX);
    out.write_all(&count.to_le_bytes())?;
    for &(dev, ino) in dirty.iter().take(count as usize) {
        out.write_all(&dev.to_le_bytes())?;
        out.write_all(&ino.to_le_bytes())?;
    }
    out.flush()?;
    std::fs::rename(&tmp, path)
}

/// Snapshot of directories modified since the watcher session began.
pub struct DirtySet {
    dirty: HashSet<(u64, u64)>,
}

impl DirtySet {
    /// Returns the live watcher's current session ID (0 if no live watcher is running).
    pub fn active_session(path: &Path) -> u64 {
        let Ok(data) = std::fs::read(path) else { return 0 };
        if data.len() < HEADER_LEN || &data[0..8] != MAGIC {
            return 0;
        }
        let pid = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let session_id = u64::from_le_bytes(data[12..20].try_into().unwrap());
        let overflow = data[20] != 0;
        if overflow || session_id == 0 || !pid_alive(pid) {
            return 0;
        }
        session_id
    }

    /// Loads the dirty set if a live watcher matches `cache_watch_id`.
    pub fn load(path: &Path, cache_watch_id: u64) -> Option<Self> {
        if cache_watch_id == 0 {
            return None;
        }
        let data = std::fs::read(path).ok()?;
        if data.len() < HEADER_LEN || &data[0..8] != MAGIC {
            return None;
        }
        let pid = u32::from_le_bytes(data[8..12].try_into().ok()?);
        let session_id = u64::from_le_bytes(data[12..20].try_into().ok()?);
        let overflow = data[20] != 0;
        let count = u32::from_le_bytes(data[21..25].try_into().ok()?) as usize;
        if overflow || session_id != cache_watch_id || !pid_alive(pid) {
            return None;
        }
        if HEADER_LEN.checked_add(count.checked_mul(16)?)? != data.len() {
            return None;
        }
        let mut dirty = HashSet::with_capacity(count);
        for chunk in data[HEADER_LEN..].chunks_exact(16) {
            let dev = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
            let ino = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            dirty.insert((dev, ino));
        }
        Some(DirtySet { dirty })
    }

    #[inline]
    pub fn is_dirty(&self, dev: u64, ino: u64) -> bool {
        self.dirty.contains(&(dev, ino))
    }
}

/// Starts the fanotify watcher on a detached background thread (best-effort, root only).
pub fn start_background() {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let path = state_path();
    // Don't start a duplicate watcher if one is already alive.
    if DirtySet::active_session(&path) != 0 {
        return;
    }
    let _ = std::thread::Builder::new().name("diskbroom-watch".into()).spawn(move || {
        let _ = run_loop(&path);
    });
}

/// Runs the fanotify watcher in the foreground (`diskbroom agent watch`).
pub fn run() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("fanotify filesystem watch requires root".into());
    }
    run_loop(&state_path())
}

fn run_loop(state: &Path) -> Result<(), String> {
    let flags = FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_FID | FAN_REPORT_DIR_FID;
    let event_flags = (libc::O_RDONLY | libc::O_CLOEXEC) as libc::c_uint;
    let raw_fd = unsafe { libc::syscall(libc::SYS_fanotify_init, flags, event_flags) } as libc::c_int;
    if raw_fd < 0 {
        return Err(format!("fanotify_init failed: {}", std::io::Error::last_os_error()));
    }
    let fan_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    let mask = FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR;
    let mut fsid_map: HashMap<[i32; 2], OwnedFd> = HashMap::new();

    for d in &disks {
        let Ok(cpath) = CString::new(d.mount.as_os_str().as_bytes()) else { continue };
        let r = unsafe {
            libc::syscall(
                libc::SYS_fanotify_mark,
                fan_fd.as_raw_fd(),
                FAN_MARK_ADD | FAN_MARK_FILESYSTEM,
                mask,
                libc::AT_FDCWD,
                cpath.as_ptr(),
            )
        };
        if r != 0 {
            continue;
        }
        let mfd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if mfd < 0 {
            continue;
        }
        let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(mfd, &mut sfs) } == 0 {
            let fsid: [i32; 2] = unsafe { std::mem::transmute(sfs.f_fsid) };
            fsid_map.insert(fsid, unsafe { OwnedFd::from_raw_fd(mfd) });
        } else {
            unsafe { libc::close(mfd) };
        }
    }

    if fsid_map.is_empty() {
        return Err("no filesystems could be marked for fanotify".into());
    }

    let pid = std::process::id();
    let mut session_id = random_session();
    let mut dirty: HashSet<(u64, u64)> = HashSet::new();
    let _ = write_state(state, pid, session_id, false, &dirty);

    let mut buf = vec![0u8; 64 << 10];
    let mut pending_flush = false;
    let mut last_flush = Instant::now();

    loop {
        let timeout_ms = if pending_flush { 200 } else { -1 };
        let mut pfd = libc::pollfd { fd: fan_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let pr = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if pr < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll failed: {e}"));
        }
        if pr > 0 && (pfd.revents & libc::POLLIN) != 0 {
            loop {
                let n = unsafe { libc::read(fan_fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n <= 0 {
                    break;
                }
                let mut off = 0usize;
                let total = n as usize;
                while off + std::mem::size_of::<FanotifyEventMetadata>() <= total {
                    let meta = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const FanotifyEventMetadata) };
                    let elen = meta.event_len as usize;
                    if elen < std::mem::size_of::<FanotifyEventMetadata>() || off + elen > total {
                        break;
                    }
                    if (meta.mask & FAN_Q_OVERFLOW) != 0 {
                        // Rotate session_id so the next scan self-heals via normal quick-scan.
                        session_id = random_session();
                        dirty.clear();
                        pending_flush = true;
                        off += elen;
                        continue;
                    }
                    let mut info_off = off + meta.metadata_len as usize;
                    while info_off + std::mem::size_of::<FanotifyEventInfoHeader>() <= off + elen {
                        let hdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(info_off) as *const FanotifyEventInfoHeader) };
                        let ilen = hdr.len as usize;
                        if ilen < std::mem::size_of::<FanotifyEventInfoHeader>() || info_off + ilen > off + elen {
                            break;
                        }
                        if matches!(hdr.info_type, FAN_EVENT_INFO_TYPE_DFID | FAN_EVENT_INFO_TYPE_DFID_NAME | FAN_EVENT_INFO_TYPE_FID)
                            && ilen > std::mem::size_of::<FanotifyEventInfoFid>() + 8
                        {
                            let fid = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(info_off) as *const FanotifyEventInfoFid) };
                            if let Some(mfd) = fsid_map.get(&fid.fsid) {
                                let handle_ptr = unsafe { buf.as_ptr().add(info_off + std::mem::size_of::<FanotifyEventInfoFid>()) };
                                let fd = unsafe {
                                    libc::syscall(
                                        libc::SYS_open_by_handle_at,
                                        mfd.as_raw_fd(),
                                        handle_ptr,
                                        libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                                    )
                                } as libc::c_int;
                                if fd >= 0 {
                                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                                    if unsafe { libc::fstat(fd, &mut st) } == 0 {
                                        if dirty.insert((st.st_dev as u64, st.st_ino as u64)) {
                                            pending_flush = true;
                                        }
                                    }
                                    unsafe { libc::close(fd) };
                                }
                            }
                        }
                        info_off += ilen;
                    }
                    off += elen;
                }
            }
        }
        // Cap dirty set size to prevent unbounded growth on churn-heavy servers.
        if dirty.len() > 250_000 {
            session_id = random_session();
            dirty.clear();
            pending_flush = true;
        }
        if pending_flush && (pr == 0 || last_flush.elapsed() >= Duration::from_millis(200)) {
            let _ = write_state(state, pid, session_id, false, &dirty);
            pending_flush = false;
            last_flush = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_set_roundtrips_and_rejects_mismatched_session_or_overflow() {
        let p = std::env::temp_dir().join(format!("diskbroom-watch-{}.state", std::process::id()));
        let pid = std::process::id();
        let mut dirty = HashSet::new();
        dirty.insert((10, 200));
        dirty.insert((10, 300));
        write_state(&p, pid, 777, false, &dirty).unwrap();

        assert_eq!(DirtySet::active_session(&p), 777);
        let loaded = DirtySet::load(&p, 777).unwrap();
        assert!(loaded.is_dirty(10, 200));
        assert!(loaded.is_dirty(10, 300));
        assert!(!loaded.is_dirty(10, 400));
        assert!(DirtySet::load(&p, 778).is_none());
        assert!(DirtySet::load(&p, 0).is_none());

        write_state(&p, pid, 777, true, &dirty).unwrap();
        assert_eq!(DirtySet::active_session(&p), 0);
        assert!(DirtySet::load(&p, 777).is_none());
        let _ = std::fs::remove_file(&p);
    }
}
