//! Remembers which folders changed, through fanotify, so a quick scan can skip all others without asking the disk.
//! Needs root. Without a live watcher a quick scan compares folder dates as usual.

use crate::{cache, system};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAGIC: &[u8; 8] = b"dbwatch2";
const HEADER_LEN: usize = 24; // MAGIC (8) + session_id (8) + disk count (4) + folder count (4)
const MAX_DIRTY: usize = 250_000;
const FLUSH: Duration = Duration::from_millis(250);
/// Fallback wait when talking to an older watcher without a control socket.
pub const SETTLE: Duration = Duration::from_millis(600);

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

fn sock_path(state: &Path) -> PathBuf {
    state.with_extension("sock")
}

fn random_session() -> u64 {
    let mut b = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    let v = u64::from_le_bytes(b);
    if v == 0 { 1 } else { v }
}

/// The kernel drops this lock when the watcher ends, however it ends. A process id could belong to another program by then.
fn lock(state: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(p) = state.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    }
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(state.with_extension("lock"))?;
    let l = whole_file();
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_OFD_SETLK, &l) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

fn whole_file() -> libc::flock {
    let mut l: libc::flock = unsafe { std::mem::zeroed() };
    l.l_type = libc::F_WRLCK as _;
    l
}

fn alive(state: &Path) -> bool {
    let Ok(f) = std::fs::File::open(state.with_extension("lock")) else { return false };
    let mut l = whole_file();
    unsafe { libc::fcntl(f.as_raw_fd(), libc::F_OFD_GETLK, &mut l) == 0 && l.l_type != libc::F_UNLCK as libc::c_short }
}

fn bind_sock(state: &Path) -> Option<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let p = sock_path(state);
    let _ = std::fs::remove_file(&p);
    let listener = UnixListener::bind(&p).ok()?;
    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(true);
    Some(listener)
}

/// Asks the live watcher to drain fanotify events and flush `watch.state` synchronously (~1 ms).
/// Falls back to `SETTLE` sleep if the control socket is absent (e.g. older watcher binary).
pub fn flush_now(state: &Path) {
    let p = sock_path(state);
    if let Ok(mut s) = UnixStream::connect(&p) {
        let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = s.set_write_timeout(Some(Duration::from_millis(200)));
        let mut ack = [0u8; 2];
        if s.read_exact(&mut ack).is_ok() {
            return;
        }
    }
    std::thread::sleep(SETTLE);
}

fn write_state(path: &Path, session_id: u64, disks: &[u64], dirty: &HashSet<(u64, u64)>) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("state.tmp");
    let _ = std::fs::remove_file(&tmp);
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let mut out = std::io::BufWriter::new(file);
    out.write_all(MAGIC)?;
    out.write_all(&session_id.to_le_bytes())?;
    out.write_all(&(disks.len() as u32).to_le_bytes())?;
    out.write_all(&(dirty.len() as u32).to_le_bytes())?;
    for d in disks {
        out.write_all(&d.to_le_bytes())?;
    }
    for &(dev, ino) in dirty {
        out.write_all(&dev.to_le_bytes())?;
        out.write_all(&ino.to_le_bytes())?;
    }
    out.flush()?;
    std::fs::rename(&tmp, path)
}

/// Snapshot of directories modified since the watcher session began.
pub struct DirtySet {
    disks: Vec<u64>,
    dirty: HashSet<(u64, u64)>,
}

impl DirtySet {
    /// Returns the live watcher's current session ID (0 if no live watcher is running).
    pub fn active_session(path: &Path) -> u64 {
        let Ok(data) = std::fs::read(path) else { return 0 };
        if data.len() < HEADER_LEN || &data[0..8] != MAGIC {
            return 0;
        }
        if alive(path) { u64::from_le_bytes(data[8..16].try_into().unwrap()) } else { 0 }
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
        let session_id = u64::from_le_bytes(data[8..16].try_into().ok()?);
        let disks = u32::from_le_bytes(data[16..20].try_into().ok()?) as usize;
        let count = u32::from_le_bytes(data[20..24].try_into().ok()?) as usize;
        if session_id != cache_watch_id || data.len() != HEADER_LEN + disks * 8 + count * 16 || !alive(path) {
            return None;
        }
        let mut nums = data[HEADER_LEN..].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b));
        let disks = nums.by_ref().take(disks).collect();
        let dirty = std::iter::from_fn(|| Some((nums.next()?, nums.next()?))).collect();
        Some(DirtySet { disks, dirty })
    }

    #[inline]
    pub fn is_dirty(&self, dev: u64, ino: u64) -> bool {
        self.dirty.contains(&(dev, ino))
    }

    /// A folder on a disk that is not watched never counts as unchanged.
    #[inline]
    pub fn is_clean(&self, dev: u64, ino: u64) -> bool {
        self.disks.contains(&dev) && !self.is_dirty(dev, ino)
    }
}

/// Starts the fanotify watcher on a detached background thread (best-effort, root only).
pub fn start_background() {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let path = state_path();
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

fn drain_events(
    fan_fd: libc::c_int,
    buf: &mut [u8],
    fsid_map: &HashMap<[i32; 2], OwnedFd>,
    dirty: &mut HashSet<(u64, u64)>,
    pending_flush: &mut bool,
    lost: &mut bool,
) {
    loop {
        let n = unsafe { libc::read(fan_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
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
                *lost = true;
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
                            let known = unsafe { libc::fstat(fd, &mut st) } == 0;
                            unsafe { libc::close(fd) };
                            // The folder around a changed file is reported too, the file itself is not needed.
                            if known && st.st_mode & libc::S_IFMT == libc::S_IFDIR {
                                *pending_flush |= dirty.insert((st.st_dev, st.st_ino));
                            }
                            *lost |= !known;
                        } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::ESTALE) {
                            // ESTALE: it is deleted already, and the folder around it is reported.
                            *lost = true;
                        }
                    }
                }
                info_off += ilen;
            }
            off += elen;
        }
    }
}

fn run_loop(state: &Path) -> Result<(), String> {
    let _lock = lock(state).map_err(|e| format!("another watcher runs already ({e})"))?;
    let flags = FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_FID | FAN_REPORT_DIR_FID;
    let event_flags = (libc::O_RDONLY | libc::O_CLOEXEC) as libc::c_uint;
    let raw_fd = unsafe { libc::syscall(libc::SYS_fanotify_init, flags, event_flags) } as libc::c_int;
    if raw_fd < 0 {
        return Err(format!("fanotify_init failed: {}", std::io::Error::last_os_error()));
    }
    let fan_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let sock = bind_sock(state);

    let mounts = system::mounts();
    let disks = system::disks(&mounts);
    let mask = FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR;
    let mut fsid_map: HashMap<[i32; 2], OwnedFd> = HashMap::new();
    let mut watched: Vec<u64> = Vec::new();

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
        let mfd = unsafe { OwnedFd::from_raw_fd(mfd) };
        let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(mfd.as_raw_fd(), &mut sfs) == 0 && libc::fstat(mfd.as_raw_fd(), &mut st) == 0 } {
            let fsid: [i32; 2] = unsafe { std::mem::transmute(sfs.f_fsid) };
            fsid_map.insert(fsid, mfd);
            watched.push(st.st_dev);
        }
    }

    if fsid_map.is_empty() {
        return Err("no filesystems could be marked for fanotify".into());
    }

    let mut session_id = random_session();
    let mut dirty: HashSet<(u64, u64)> = HashSet::new();
    let save = |session: u64, dirty: &HashSet<(u64, u64)>| {
        write_state(state, session, &watched, dirty).map_err(|e| format!("could not save the list of changes: {e}"))
    };
    save(session_id, &dirty)?;

    let mut buf = vec![0u8; 64 << 10];
    let mut pending_flush = false;
    let mut last_flush = Instant::now();

    loop {
        // Events were lost, or there are too many to keep. A new session makes the next scan compare dates instead.
        let mut lost = false;
        let timeout_ms = if pending_flush { FLUSH.as_millis() as libc::c_int } else { -1 };
        let mut pfds = [
            libc::pollfd { fd: fan_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: sock.as_ref().map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 },
        ];
        let nfds = if sock.is_some() { 2 } else { 1 };
        let pr = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
        if pr < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll failed: {e}"));
        }
        let flush_req = pr > 0 && nfds == 2 && (pfds[1].revents & libc::POLLIN) != 0;
        if (pr > 0 && (pfds[0].revents & libc::POLLIN) != 0) || flush_req {
            drain_events(fan_fd.as_raw_fd(), &mut buf, &fsid_map, &mut dirty, &mut pending_flush, &mut lost);
        }
        if lost || dirty.len() > MAX_DIRTY {
            session_id = random_session();
            dirty.clear();
            pending_flush = true;
        }
        if pending_flush && (lost || flush_req || pr == 0 || last_flush.elapsed() >= FLUSH) {
            // An outdated list would hide changes, so a watcher that cannot save it stops.
            save(session_id, &dirty)?;
            pending_flush = false;
            last_flush = Instant::now();
        }
        if flush_req && let Some(ref listener) = sock {
            while let Ok((mut client, _)) = listener.accept() {
                let _ = client.write_all(b"ok");
            }
        }
    }
}


#[cfg(test)]
pub(crate) fn acquire_lock_for_test(state_path: &Path) -> std::fs::File {
    lock(state_path).expect("acquire test watch lock")
}

#[cfg(test)]
pub(crate) fn write_state_for_test(state_path: &Path, session: u64, watched: &[u64], dirty: &[(u64, u64)]) {
    let d: HashSet<(u64, u64)> = dirty.iter().copied().collect();
    write_state(state_path, session, watched, &d).expect("write test watch state");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_counts_only_for_its_session_its_disks_and_a_live_watcher() {
        let p = std::env::temp_dir().join(format!("diskbroom-watch-{}.state", std::process::id()));
        let mut dirty = HashSet::new();
        dirty.insert((10, 200));
        dirty.insert((10, 300));
        write_state(&p, 777, &[10], &dirty).unwrap();
        assert_eq!(DirtySet::active_session(&p), 0);
        assert!(DirtySet::load(&p, 777).is_none());

        let held = lock(&p).unwrap();
        assert!(lock(&p).is_err());
        assert_eq!(DirtySet::active_session(&p), 777);
        let loaded = DirtySet::load(&p, 777).unwrap();
        assert!(!loaded.is_clean(10, 200) && !loaded.is_clean(10, 300));
        assert!(loaded.is_clean(10, 400));
        assert!(!loaded.is_clean(11, 400));
        assert!(DirtySet::load(&p, 778).is_none());
        assert!(DirtySet::load(&p, 0).is_none());

        drop(held);
        assert_eq!(DirtySet::active_session(&p), 0);
        assert!(DirtySet::load(&p, 777).is_none());
        std::fs::remove_file(p.with_extension("lock")).unwrap();
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn flush_now_acks_immediately_via_control_socket() {
        let p = std::env::temp_dir().join(format!("diskbroom-watch-sock-{}.state", std::process::id()));
        let listener = bind_sock(&p).unwrap();
        listener.set_nonblocking(false).unwrap();
        let h = std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            c.write_all(b"ok").unwrap();
        });
        let t0 = Instant::now();
        flush_now(&p);
        assert!(t0.elapsed() < Duration::from_millis(200));
        h.join().unwrap();
        let _ = std::fs::remove_file(sock_path(&p));
    }
}
