//! Remembers which folders changed, through fanotify, so a quick scan can skip all others without asking the disk.
//! Needs root. Where one never ran, a quick scan compares folder dates.

use crate::ids::IdMap;
use crate::{cache, scan, system};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAGIC: &[u8; 8] = b"dbwatch3";
const HEADER_LEN: usize = 36; // MAGIC (8) + session_id (8) + stamp (8) + disk count (4) + folder count (4) + file count (4)
const ENTRY_LEN: usize = 24; // dev (8) + ino (8) + stamp (8)
/// Set in the stamp of a file that is not where its change was reported.
const ALONE: u64 = 1 << 63;
const MAX_DIRTY: usize = 250_000;
/// Milliseconds to leave events in the kernel after reading some. It joins equal ones, and programs that write a lot do
/// not wake the watcher each time. In a burst there is no pause, because the queue has an end.
const PAUSE: libc::c_int = 20;
const BURST: usize = 1000;
/// Fallback wait when talking to an older watcher without a control socket.
pub const SETTLE: Duration = Duration::from_millis(600);

// Linux fanotify ABI constants (identical on x86_64 and aarch64).
const FAN_CLASS_NOTIF: libc::c_uint = 0x0000_0000;
const FAN_CLOEXEC: libc::c_uint = 0x0000_0001;
const FAN_NONBLOCK: libc::c_uint = 0x0000_0002;
const FAN_REPORT_FID: libc::c_uint = 0x0000_0200;
const FAN_REPORT_DIR_FID: libc::c_uint = 0x0000_0400;
const FAN_REPORT_NAME: libc::c_uint = 0x0000_0800;
/// Also tells which file was moved. A move changes the dates of a file under all its names.
const FAN_REPORT_TARGET_FID: libc::c_uint = 0x0000_1000;

const FAN_MARK_ADD: libc::c_uint = 0x0000_0001;
const FAN_MARK_FLUSH: libc::c_uint = 0x0000_0080;
const FAN_MARK_FILESYSTEM: libc::c_uint = 0x0000_0100;
/// The kernel may forget such a mark when it needs memory. Then it only reports more than needed.
const FAN_MARK_EVICTABLE: libc::c_uint = 0x0000_0200;
/// Leaves out these events of one file, also after it was written to.
const FAN_MARK_IGNORE_SURV: libc::c_uint = 0x0000_0040 | 0x0000_0400;

const FAN_MODIFY: u64 = 0x0000_0002;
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

/// Odd when the watcher hears of every write. Without random numbers there is no watcher: an earlier session with the
/// same number would vouch for changes nobody saw.
fn random_session(every_write: bool) -> Result<u64, String> {
    let v = u64::from_ne_bytes(crate::vault::random().map_err(|e| format!("no random numbers: {e}"))?);
    Ok(if every_write { v | 1 } else { (v & !1).max(2) })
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

fn bind_sock(state: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let p = sock_path(state);
    let _ = std::fs::remove_file(&p);
    let listener = UnixListener::bind(&p)?;
    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Asks the live watcher to drain fanotify events and flush `watch.state` synchronously (~1 ms).
/// Falls back to `SETTLE` sleep if the control socket is absent (e.g. older watcher binary).
pub fn flush_now(state: &Path) -> bool {
    let p = sock_path(state);
    if let Ok(mut s) = UnixStream::connect(&p) {
        let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = s.set_write_timeout(Some(Duration::from_millis(200)));
        let mut ack = [0u8; 2];
        if s.read_exact(&mut ack).is_ok() {
            return true;
        }
    }
    std::thread::sleep(SETTLE);
    false
}

/// What changed since the watcher session began. Every change carries the number of the save it first appears in,
/// so a scan can tell what changed after the scan before it.
#[derive(Default)]
struct Changes {
    stamp: u64,
    /// Folders whose list of entries or whose files changed.
    dirs: HashMap<(u64, u64), u64>,
    /// Files that changed, by their own number. A file with several names changes in more than one folder.
    files: HashMap<(u64, u64), u64>,
    /// Files among them whose change came without a folder, or with one they are not in: they got or lost a name, or a
    /// program writes to them through a name that is gone. Nobody knows in which folder they lie, so a scan has to
    /// meet them. The handle tells later whether the file still exists.
    alone: HashMap<(u64, u64), ([i32; 2], Vec<u8>)>,
    /// Files that are written to all the time. Their next writes are not reported until a scan asks, because each
    /// report makes the writing program wait. The scan reads such a file anyway: it is in `files` already.
    muted: HashSet<(u64, u64)>,
}

/// More would only fill the memory of the kernel.
const MAX_MUTED: usize = 1000;

impl Changes {
    fn mute(&mut self, fan_fd: libc::c_int, id: (u64, u64), file: &OwnedFd) {
        if self.muted.len() >= MAX_MUTED || !self.muted.insert(id) {
            return;
        }
        let path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
        let how = FAN_MARK_ADD | FAN_MARK_EVICTABLE | FAN_MARK_IGNORE_SURV;
        // Without it, as on kernels before 6.0, all writes are reported.
        unsafe { libc::syscall(libc::SYS_fanotify_mark, fan_fd, how, FAN_MODIFY, libc::AT_FDCWD, path.as_ptr()) };
    }

    /// Hears of every write again. Comes after the events are read for a scan, because they can mute more files, and
    /// before the answer, so that a write is either on the disk when the scan looks, or reported for the next one.
    fn unmute(&mut self, fan_fd: libc::c_int) {
        if !self.muted.is_empty() {
            unsafe { libc::syscall(libc::SYS_fanotify_mark, fan_fd, FAN_MARK_FLUSH, 0u64, libc::AT_FDCWD, c"/".as_ptr()) };
            self.muted.clear();
        }
    }

    fn len(&self) -> usize {
        self.dirs.len() + self.files.len() + self.alone.len()
    }

    /// Deleted files cannot be met by a scan. True when there were some.
    fn forget_deleted(&mut self, disks: &mut Disks) -> bool {
        let before = self.alone.len();
        self.alone.retain(|id, (fsid, handle)| {
            // Without its disk nobody can say, so it stays.
            let Some(disk) = disks.get(*fsid) else { return true };
            let Some(st) = open_handle(disk, handle.as_ptr()).ok().and_then(|f| stat_fd(&f).ok()) else { return false };
            st.st_nlink > 0 && (st.st_dev, st.st_ino) == *id
        });
        self.alone.len() != before
    }
}

/// A way to each watched disk. An open folder would keep the disk from being unmounted, so it is open only while
/// events are read.
#[derive(Default)]
struct Disks {
    paths: HashMap<[i32; 2], PathBuf>,
    open: HashMap<[i32; 2], OwnedFd>,
}

impl Disks {
    fn get(&mut self, fsid: [i32; 2]) -> Option<&OwnedFd> {
        use std::collections::hash_map::Entry;
        match self.open.entry(fsid) {
            Entry::Occupied(e) => Some(e.into_mut()),
            Entry::Vacant(e) => {
                let (fd, found) = open_disk(self.paths.get(&fsid)?)?;
                // Another disk can be mounted there by now.
                (found == fsid).then(|| e.insert(fd) as &OwnedFd)
            }
        }
    }
}

fn open_disk(path: &Path) -> Option<(OwnedFd, [i32; 2])> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstatfs(fd.as_raw_fd(), &mut fs) } == 0).then(|| (fd, unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(fs.f_fsid) }))
}

/// How many disks the kernel watches for us. One that is unmounted drops out, also when it is mounted again.
fn marks(fan_fd: &OwnedFd) -> usize {
    let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fan_fd.as_raw_fd())).unwrap_or_default();
    text.lines().filter(|l| l.starts_with("fanotify sdev:")).count()
}

/// Opens what a file handle stands for, only to look at it. The error is `ESTALE` when it is deleted.
fn open_handle(disk: &OwnedFd, handle: *const u8) -> std::io::Result<OwnedFd> {
    let mut tries = 0;
    loop {
        let fd = unsafe { libc::syscall(libc::SYS_open_by_handle_at, disk.as_raw_fd(), handle, libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) } as libc::c_int;
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let e = std::io::Error::last_os_error();
        // ext4 also says "no memory" while the number of a deleted file is being given to a new one. A moment later it
        // says that the old file is gone.
        if e.raw_os_error() != Some(libc::ENOMEM) || tries == 50 {
            return Err(e);
        }
        tries += 1;
        std::thread::sleep(Duration::from_micros(20 * tries));
    }
}

fn stat_fd(fd: &OwnedFd) -> std::io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0 { Ok(st) } else { Err(std::io::Error::last_os_error()) }
}

/// The name that follows the file handle in a record about a folder.
fn name_after(handle: &[u8]) -> Option<&CStr> {
    let len = u32::from_ne_bytes(handle.get(..4)?.try_into().ok()?) as usize;
    CStr::from_bytes_until_nul(handle.get(8 + len..)?).ok()
}

fn holds(folder: &OwnedFd, name: &CStr, id: (u64, u64)) -> bool {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::fstatat(folder.as_raw_fd(), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) == 0 && (st.st_dev, st.st_ino) == id }
}

fn write_state(path: &Path, session_id: u64, disks: &[u64], c: &Changes) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("state.tmp");
    let _ = std::fs::remove_file(&tmp);
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let mut out = std::io::BufWriter::new(file);
    out.write_all(MAGIC)?;
    out.write_all(&session_id.to_le_bytes())?;
    out.write_all(&c.stamp.to_le_bytes())?;
    out.write_all(&(disks.len() as u32).to_le_bytes())?;
    out.write_all(&(c.dirs.len() as u32).to_le_bytes())?;
    out.write_all(&(c.files.len() as u32).to_le_bytes())?;
    for d in disks {
        out.write_all(&d.to_le_bytes())?;
    }
    for (i, (&(dev, ino), &stamp)) in c.dirs.iter().chain(&c.files).enumerate() {
        let alone = i >= c.dirs.len() && c.alone.contains_key(&(dev, ino));
        let stamp = stamp | if alone { ALONE } else { 0 };
        out.write_all(&dev.to_le_bytes())?;
        out.write_all(&ino.to_le_bytes())?;
        out.write_all(&stamp.to_le_bytes())?;
    }
    out.flush()?;
    std::fs::rename(&tmp, path)
}

/// Changes a scan has to look at: those since the scan that wrote the cache, or all of the session.
pub struct DirtySet {
    session: u64,
    disks: Vec<u64>,
    dirs: IdMap<u64>,
    files: IdMap<u64>,
    /// The number of the save this list comes from. The next scan only needs what came after it.
    pub stamp: u64,
    /// Changes up to this save were seen by an earlier scan.
    since: u64,
}

impl DirtySet {
    /// Returns the live watcher's current session ID (0 if no live watcher is running).
    pub fn active_session(path: &Path) -> u64 {
        use std::io::Read;
        let Ok(mut f) = std::fs::File::open(path) else { return 0 };
        let mut head = [0u8; HEADER_LEN];
        if f.read_exact(&mut head).is_err() || &head[0..8] != MAGIC {
            return 0;
        }
        if alive(path) { u64::from_le_bytes(head[8..16].try_into().unwrap()) } else { 0 }
    }

    /// Loads the list if a live watcher matches `cache_watch_id`. With `since`, changes up to that save count as seen.
    pub fn load(path: &Path, cache_watch_id: u64, since: u64) -> Option<Self> {
        if cache_watch_id == 0 {
            return None;
        }
        let data = std::fs::read(path).ok()?;
        if data.len() < HEADER_LEN || &data[0..8] != MAGIC {
            return None;
        }
        let num = |at: usize| u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
        let count = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let (session_id, stamp, disks, dirs, files) = (num(8), num(16), count(24), count(28), count(32));
        if session_id != cache_watch_id || data.len() != HEADER_LEN + disks * 8 + (dirs + files) * ENTRY_LEN || !alive(path) {
            return None;
        }
        // A list older than the cache cannot be: then nothing can be trusted to be seen.
        let since = if since <= stamp { since } else { 0 };
        let disk_list = (0..disks).map(|i| num(HEADER_LEN + i * 8)).collect();
        let entry = |i: usize| {
            let at = HEADER_LEN + disks * 8 + i * ENTRY_LEN;
            ((num(at), num(at + 8)), num(at + 16))
        };
        Some(DirtySet {
            session: session_id,
            disks: disk_list,
            // Of a long session most entries were seen by an earlier scan.
            dirs: (0..dirs).map(entry).filter(|e| e.1 > since).collect(),
            files: (dirs..dirs + files).map(entry).filter(|e| e.1 & !ALONE > since).collect(),
            stamp,
            since,
        })
    }

    /// These folders count as changed from now on.
    pub fn mark(&mut self, dirs: &[(u64, u64)]) {
        self.dirs.extend(dirs.iter().map(|&id| (id, u64::MAX)));
    }

    #[inline]
    pub fn is_dirty(&self, dev: u64, ino: u64) -> bool {
        self.dirs.get(&(dev, ino)).is_some_and(|&g| g > self.since)
    }

    /// The folders for which `is_dirty` holds.
    pub fn dirty_dirs(&self) -> impl Iterator<Item = (u64, u64)> {
        self.dirs.iter().filter(|&(_, &g)| g > self.since).map(|(&id, _)| id)
    }

    /// The files for which `file_changed` holds.
    pub fn changed_files(&self) -> impl Iterator<Item = (u64, u64)> {
        self.files.iter().filter(|&(_, &g)| g & !ALONE > self.since).map(|(&id, _)| id)
    }

    /// A file that changed under another name, or got another name.
    #[inline]
    pub fn file_changed(&self, dev: u64, ino: u64) -> bool {
        self.files.get(&(dev, ino)).is_some_and(|&g| g & !ALONE > self.since)
    }

    /// Files changed up to save `until` that a scan has to meet under all their names.
    pub fn alone(&self, until: u64) -> impl Iterator<Item = (u64, u64)> {
        let new = self.since + 1..=until;
        self.files.iter().filter(move |&(_, &g)| g & ALONE != 0 && new.contains(&(g & !ALONE))).map(|(&id, _)| id)
    }

    /// How much changed since the scan that wrote the cache.
    pub fn changes(&self) -> usize {
        self.dirs.values().chain(self.files.values()).filter(|&&g| g & !ALONE > self.since).count()
    }

    /// Whether the watcher hears of every write, so that single files can be trusted.
    pub fn every_write(&self) -> bool {
        self.session & 1 == 1
    }

    /// A folder on a disk that is not watched never counts as unchanged.
    #[inline]
    pub fn is_clean(&self, dev: u64, ino: u64) -> bool {
        self.watches(dev) && !self.is_dirty(dev, ino)
    }

    #[inline]
    pub fn watches(&self, dev: u64) -> bool {
        self.disks.contains(&dev)
    }
}

/// Starts the fanotify watcher on a detached background thread (best-effort, root only).
pub fn start_background() {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let path = state_path();
    let _ = std::thread::Builder::new().name("diskbroom-watch".into()).spawn(move || {
        let _ = keep_watching(&path, None);
    });
}

/// Runs the fanotify watcher in the foreground (`diskbroom agent watch`).
pub fn run() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("fanotify filesystem watch requires root".into());
    }
    keep_watching(&state_path(), None)
}

fn drain_events(
    fan_fd: libc::c_int,
    buf: &mut [u8],
    disks: &mut Disks,
    changes: &mut Changes,
    pending_flush: &mut bool,
    lost: &mut bool,
) -> usize {
    let mut events = 0;
    // Events come in runs from the same folder, and to look it up costs more than all the rest.
    let mut last: Option<(Vec<u8>, OwnedFd, (u64, u64))> = None;
    loop {
        let n = unsafe { libc::read(fan_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n <= 0 {
            return events;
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
            events += 1;
            let mut info_off = off + meta.metadata_len as usize;
            let (mut name, mut file) = (None, None);
            while info_off + std::mem::size_of::<FanotifyEventInfoHeader>() <= off + elen {
                let hdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(info_off) as *const FanotifyEventInfoHeader) };
                let ilen = hdr.len as usize;
                if ilen < std::mem::size_of::<FanotifyEventInfoHeader>() || info_off + ilen > off + elen {
                    break;
                }
                // What was only deleted is gone. If it has other names, the kernel reports a change of the file as well.
                let gone = hdr.info_type == FAN_EVENT_INFO_TYPE_FID && meta.mask & !FAN_ONDIR == FAN_DELETE;
                if !gone
                    && matches!(hdr.info_type, FAN_EVENT_INFO_TYPE_DFID | FAN_EVENT_INFO_TYPE_DFID_NAME | FAN_EVENT_INFO_TYPE_FID)
                    && ilen > std::mem::size_of::<FanotifyEventInfoFid>() + 8
                {
                    let fid = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(info_off) as *const FanotifyEventInfoFid) };
                    let handle = &buf[info_off + std::mem::size_of::<FanotifyEventInfoFid>()..info_off + ilen];
                    let len = 8 + u32::from_ne_bytes(handle[..4].try_into().unwrap()) as usize;
                    // The disk and the handle, without the name.
                    let key = &buf[info_off + 4..(info_off + 12 + len).min(info_off + ilen)];
                    if let Some((k, _, id)) = &last && k == key {
                        name = name_after(handle);
                        *pending_flush |= changes.dirs.insert(*id, changes.stamp) != Some(changes.stamp);
                    } else if let Some(disk) = disks.get(fid.fsid) {
                        match open_handle(disk, handle.as_ptr()).and_then(|fd| Ok((stat_fd(&fd)?, fd))) {
                            // The folder around a changed file is reported too. The file itself matters when it has
                            // more names: a change through one of them leaves the other folders as they were.
                            Ok((st, fd)) => {
                                let id = (st.st_dev, st.st_ino);
                                match st.st_mode & libc::S_IFMT {
                                    libc::S_IFDIR => {
                                        *pending_flush |= changes.dirs.insert(id, changes.stamp) != Some(changes.stamp);
                                        if hdr.info_type != FAN_EVENT_INFO_TYPE_FID {
                                            name = name_after(handle);
                                            last = Some((key.to_vec(), fd, id));
                                        }
                                    }
                                    libc::S_IFREG => {
                                        let before = changes.files.insert(id, changes.stamp);
                                        *pending_flush |= before != Some(changes.stamp);
                                        // Written to and still open, or written to again.
                                        if meta.mask & FAN_MODIFY != 0 && (meta.mask & FAN_CLOSE_WRITE == 0 || before.is_some()) {
                                            changes.mute(fan_fd, id, &fd);
                                        }
                                        file = Some((id, fid.fsid, handle));
                                    }
                                    _ => {}
                                }
                            }
                            // It is deleted already, and the folder around it is reported.
                            Err(e) if e.raw_os_error() == Some(libc::ESTALE) => {}
                            Err(e) => {
                                eprintln!("diskbroom: a change could not be looked up, the next scan reads everything: {e}");
                                *lost = true;
                            }
                        }
                    } else {
                        *lost = true;
                    }
                }
                info_off += ilen;
            }
            // The old name of a moved or deleted file is gone, as it should be.
            if meta.mask & !(FAN_MOVED_FROM | FAN_DELETE) != 0
                && let Some((id, fsid, handle)) = file
                && !name.is_some_and(|name| last.as_ref().is_some_and(|(_, folder, _)| holds(folder, name, id)))
            {
                changes.alone.insert(id, (fsid, handle.to_vec()));
            }
            off += elen;
        }
    }
}

/// Watches every disk, or only the one that holds `only`. Starts anew when a disk comes or goes: nobody saw what
/// happened to a disk while it was not mounted, and the new session makes the next scan read everything.
fn keep_watching(state: &Path, only: Option<&Path>) -> Result<(), String> {
    loop {
        run_loop(state, only)?;
    }
}

fn all_disks(only: Option<&Path>) -> Vec<PathBuf> {
    match only {
        Some(p) => vec![p.to_path_buf()],
        None => system::disks(&system::mounts()).into_iter().map(|d| d.mount).collect(),
    }
}

/// Returns without an error when the mounted disks changed.
fn run_loop(state: &Path, only: Option<&Path>) -> Result<(), String> {
    let _lock = lock(state).map_err(|e| format!("another watcher runs already ({e})"))?;
    let flags = FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_FID | FAN_REPORT_DIR_FID | FAN_REPORT_NAME | FAN_REPORT_TARGET_FID;
    let event_flags = (libc::O_RDONLY | libc::O_CLOEXEC) as libc::c_uint;
    let raw_fd = unsafe { libc::syscall(libc::SYS_fanotify_init, flags, event_flags) } as libc::c_int;
    if raw_fd < 0 {
        return Err(format!("fanotify_init failed: {}", std::io::Error::last_os_error()));
    }
    let fan_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    // Changes stay in memory until a scan asks for them here, so without it no scan could learn of them.
    let sock = bind_sock(state).map_err(|e| format!("scans could not ask for changes: {e}"))?;

    // The kernel reports a changed list of mounts once per change. Opened first, so no change is missed.
    let mount_list = std::fs::File::open("/proc/self/mountinfo").map_err(|e| format!("cannot follow mounts: {e}"))?;
    let mounted = all_disks(only);
    // MODIFY catches a file shortened by name with truncate(2), which is never opened, so never closed. It makes every
    // write a little slower for all programs, so only incremental scans get it.
    let every_write = only.is_some() || scan::incremental();
    let mask = FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR
        | if every_write { FAN_MODIFY } else { 0 };
    let mut disks = Disks::default();
    let mut watched: Vec<u64> = Vec::new();

    for d in &mounted {
        let Ok(cpath) = CString::new(d.as_os_str().as_bytes()) else { continue };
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
        if let Some((fd, fsid)) = open_disk(d) && let Ok(st) = stat_fd(&fd) {
            disks.paths.insert(fsid, d.clone());
            watched.push(st.st_dev);
        }
    }

    if disks.paths.is_empty() {
        return Err("no filesystems could be marked for fanotify".into());
    }
    let marked = marks(&fan_fd);
    let mut change = libc::pollfd { fd: mount_list.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
    if unsafe { libc::poll(&mut change, 1, 0) } != 0 {
        // A disk may have come or gone while they were counted.
        return Ok(());
    }

    let mut session_id = random_session(every_write)?;
    let mut changes = Changes::default();
    let save = |session: u64, c: &mut Changes| {
        write_state(state, session, &watched, c).map_err(|e| format!("could not save the list of changes: {e}"))?;
        // Changes from now on belong to the next save.
        c.stamp += 1;
        Ok::<(), String>(())
    };
    save(session_id, &mut changes)?;

    let mut buf = vec![0u8; 64 << 10];
    let mut pending_flush = false;
    let mut pause = false;

    loop {
        // Events were lost, or there are too many to keep. A new session makes the next scan read everything.
        let mut lost = false;
        let timeout_ms = if pause { PAUSE } else { -1 };
        let mut pfds = [
            libc::pollfd { fd: if pause { -1 } else { fan_fd.as_raw_fd() }, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: sock.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: mount_list.as_raw_fd(), events: libc::POLLPRI, revents: 0 },
        ];
        let pr = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if pr < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll failed: {e}"));
        }
        if pause && pr == 0 {
            pause = false;
            continue;
        }
        // Taken before the events are read: one that asks later may know of changes this round does not see.
        let mut asking = vec![];
        if pr > 0 && (pfds[1].revents & libc::POLLIN) != 0 {
            asking.extend(std::iter::from_fn(|| sock.accept().ok()));
        }
        let flush_req = !asking.is_empty();
        let moved = pr > 0 && pfds[2].revents != 0;
        if (flush_req || moved) && marks(&fan_fd) != marked || moved && all_disks(only) != mounted {
            return Ok(());
        }
        if (pr > 0 && (pfds[0].revents & libc::POLLIN) != 0) || flush_req {
            pause = drain_events(fan_fd.as_raw_fd(), &mut buf, &mut disks, &mut changes, &mut pending_flush, &mut lost) < BURST;
        }
        lost |= changes.len() > MAX_DIRTY;
        if lost {
            session_id = random_session(every_write)?;
            changes.unmute(fan_fd.as_raw_fd());
            changes = Changes::default();
            pending_flush = true;
        }
        if flush_req {
            changes.unmute(fan_fd.as_raw_fd());
            pending_flush |= changes.forget_deleted(&mut disks);
        }
        disks.open.clear();
        // A scan reads the list only after it was answered here. To write it at other times would wear the disk for
        // nobody. A new session is written at once: whoever still trusts the old one must see that it ended.
        if pending_flush && (lost || flush_req) {
            // An outdated list would hide changes, so a watcher that cannot save it stops.
            save(session_id, &mut changes)?;
            pending_flush = false;
        }
        for (mut client, _) in asking {
            let _ = client.write_all(b"ok");
        }
    }
}

/// Starts a watcher for the disk that holds `path`, for tests that need real events.
#[cfg(test)]
pub(crate) fn start_for_test(state: &Path, path: &Path) {
    let (state, path) = (state.to_path_buf(), path.to_path_buf());
    std::thread::spawn(move || keep_watching(&state, Some(&path)));
}

#[cfg(test)]
pub(crate) fn acquire_lock_for_test(state_path: &Path) -> std::fs::File {
    lock(state_path).expect("acquire test watch lock")
}

#[cfg(test)]
pub(crate) fn write_state_for_test(state_path: &Path, session: u64, watched: &[u64], stamp: u64, dirs: &[(u64, u64, u64)], files: &[(u64, u64, u64)]) {
    let list = |l: &[(u64, u64, u64)]| l.iter().map(|&(d, i, g)| ((d, i), g)).collect();
    let c = Changes { stamp, dirs: list(dirs), files: list(files), ..Default::default() };
    write_state(state_path, session, watched, &c).expect("write test watch state");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn the_list_counts_only_for_its_session_its_disks_and_a_live_watcher() {
        let p = std::env::temp_dir().join(format!("diskbroom-watch-{}.state", std::process::id()));
        write_state_for_test(&p, 777, &[10], 5, &[(10, 200, 1), (10, 300, 4)], &[(10, 500, 5)]);
        assert_eq!(DirtySet::active_session(&p), 0);
        assert!(DirtySet::load(&p, 777, 0).is_none());

        let held = lock(&p).unwrap();
        assert!(lock(&p).is_err());
        assert_eq!(DirtySet::active_session(&p), 777);
        let loaded = DirtySet::load(&p, 777, 0).unwrap();
        assert!(!loaded.is_clean(10, 200) && !loaded.is_clean(10, 300));
        assert!(loaded.is_clean(10, 400) && loaded.is_clean(10, 500));
        assert!(!loaded.is_clean(11, 400));
        assert!(loaded.file_changed(10, 500) && !loaded.file_changed(10, 200));
        assert_eq!(loaded.stamp, 5);
        // A scan after save 3 already saw what came before.
        let later = DirtySet::load(&p, 777, 3).unwrap();
        assert!(later.is_clean(10, 200) && !later.is_clean(10, 300) && later.file_changed(10, 500));
        let all_seen = DirtySet::load(&p, 777, 5).unwrap();
        assert!(all_seen.is_clean(10, 300) && !all_seen.file_changed(10, 500));
        // A cache from after this list cannot be: everything counts again.
        assert!(!DirtySet::load(&p, 777, 9).unwrap().is_clean(10, 200));
        assert!(DirtySet::load(&p, 778, 0).is_none());
        assert!(DirtySet::load(&p, 0, 0).is_none());

        write_state_for_test(&p, 777, &[10], 5, &[], &[(10, 500, 5 | ALONE), (10, 501, 2 | ALONE), (10, 502, 4)]);
        let lost = DirtySet::load(&p, 777, 3).unwrap();
        assert!(lost.file_changed(10, 500) && !lost.file_changed(10, 501));
        assert_eq!((lost.alone(5).collect::<Vec<_>>(), lost.alone(4).count()), (vec![(10, 500)], 0));

        drop(held);
        assert_eq!(DirtySet::active_session(&p), 0);
        assert!(DirtySet::load(&p, 777, 0).is_none());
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
        assert!(flush_now(&p));
        assert!(t0.elapsed() < Duration::from_millis(200));
        h.join().unwrap();
        let _ = std::fs::remove_file(sock_path(&p));
    }
}
