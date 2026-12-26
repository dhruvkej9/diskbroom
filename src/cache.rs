//! Remembers folders that did not change, so the next scan can skip their files.
//! Zero-copy mmap sorted binary format (dbcachea): instant startup, low RAM, raw passthrough for unchanged folders.

use crate::ids::IdSet;
use std::io::{BufWriter, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"dbcachea";
const END: &[u8; 8] = b"complete";
const HEADER_LEN: usize = 36; // MAGIC (8) + full (8) + watch_id (8) + stamp (8) + check (4)
const FOOTER_LEN: usize = 24; // index check (4) + index_offset (8) + count (4) + END (8)
const INDEX_ENTRY_LEN: usize = 16; // key (8) + offset (4) + len (4)

/// A direct subfolder entry stored in the cache.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Sub {
    pub ino: u64,
    pub own: u64,
    pub name: Vec<u8>,
}

/// A file that every scan may have to ask the disk about, with what the disk said last time.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Live {
    pub name: Vec<u8>,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u64,
    pub blocks: u64,
    pub mtime: i64,
    pub ctime: i64,
    pub atime: i64,
}

/// A small file with several names, in the record of a folder that is taken with all its subfolders. A server can have
/// hundreds of thousands, so they are 16 bytes each and read as they are.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Link {
    pub ino: u64,
    /// Last change in seconds.
    pub touched: u32,
    pub blocks: u16,
    pub kind: u16,
}

/// What the scan needs to know about the direct files of a folder, and its subfolders.
/// The totals leave out the files in `live`.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Folder {
    pub dev: u64,
    pub ino: u64,
    /// Modify and change time in nanoseconds. Both must match for the entry to count.
    pub mtime: u64,
    pub ctime: u64,
    /// Number of the folder around it, 0 for the top of a disk.
    pub parent: u64,
    /// Every file is below 1 MB and has only one name.
    pub plain: bool,
    pub files: u64,
    pub bytes: u64,
    pub older: [u64; 4],
    pub newest: u64,
    /// Last time a file was opened or changed.
    pub used: u64,
    /// Files unchanged for a month, and how many of them were opened lately.
    pub idle: u64,
    pub read: u64,
    pub kinds: [u64; 9],
    pub subs: Vec<Sub>,
    /// Files left out of the totals, because they may change without their folder changing.
    pub live: Vec<Live>,
    /// Left out of the totals too, because only one name of each file counts.
    pub links: Vec<Link>,
    /// The numbers of the files in the totals, see `pack`. They tell where a file lies whose change came without a folder.
    /// Reading a folder leaves it empty: few need it, and to copy it takes time. `calm_of` gets it.
    pub calm: Vec<u8>,
}

/// `calm` of a record that was read before, so it is known to be whole.
pub fn calm_of(raw: &[u8]) -> Option<Vec<u8>> {
    let mut b = raw.get(4..)?;
    let (_, _, len) = (take(&mut b)?, take(&mut b)?, take(&mut b)?);
    b.get(..len as usize).map(<[u8]>::to_vec)
}

/// Sorted numbers as the steps between them, about two bytes each.
pub fn pack(mut inos: Vec<u64>) -> Vec<u8> {
    inos.sort_unstable();
    let (mut out, mut last) = (Vec::with_capacity(inos.len() * 2 + 4), 0);
    for i in inos {
        put(&mut out, i - last);
        last = i;
    }
    out
}

#[inline]
fn put(out: &mut Vec<u8>, mut v: u64) {
    while v > 127 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn take(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0u32;
    while shift < 64 {
        let (&first, rest) = b.split_first()?;
        *b = rest;
        v |= u64::from(first & 127) << shift;
        if first & 128 == 0 {
            return Some(v);
        }
        shift += 7;
    }
    None
}

/// Finds damage on the disk. It does not protect against somebody who changes the file on purpose.
#[inline]
fn check(b: &[u8]) -> [u8; 4] {
    let (words, rest) = b.as_chunks::<8>();
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    let mut h = b.len() as u64;
    for w in words.iter().chain([&last]) {
        h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 32;
    }
    (h as u32).to_le_bytes()
}

impl Folder {
    /// The first 4 bytes are the check of the others.
    pub fn encode_into(&self, o: &mut Vec<u8>) {
        o.clear();
        o.extend_from_slice(&[0; 4]);
        for v in [self.dev, self.ino, self.calm.len() as u64] {
            put(o, v);
        }
        o.extend_from_slice(&self.calm);
        for v in [
            self.mtime,
            self.ctime,
            self.parent,
            u64::from(self.plain),
            self.files,
            self.bytes / 512,
            self.newest,
            self.used,
            self.idle,
            self.read,
        ] {
            put(o, v);
        }
        // Mostly zero: every file in a quiet folder tends to be old.
        for v in self.older {
            put(o, self.bytes.saturating_sub(v) / 512);
        }
        let mut mask = 0u64;
        for (i, &v) in self.kinds.iter().enumerate() {
            if v > 0 {
                mask |= 1 << i;
            }
        }
        put(o, mask);
        for &v in &self.kinds {
            if v > 0 {
                put(o, v / 512);
            }
        }
        put(o, self.subs.len() as u64);
        for s in &self.subs {
            put(o, s.ino);
            put(o, s.own / 512);
            put(o, s.name.len() as u64);
            o.extend_from_slice(&s.name);
        }
        put(o, self.live.len() as u64);
        for l in &self.live {
            put(o, l.name.len() as u64);
            o.extend_from_slice(&l.name);
            for v in [l.ino, u64::from(l.mode), l.nlink, l.blocks, l.mtime.max(0) as u64, l.ctime.max(0) as u64, l.atime.max(0) as u64] {
                put(o, v);
            }
        }
        put(o, self.links.len() as u64);
        for l in &self.links {
            o.extend_from_slice(&l.ino.to_le_bytes());
            o.extend_from_slice(&l.touched.to_le_bytes());
            o.extend_from_slice(&l.blocks.to_le_bytes());
            o.extend_from_slice(&l.kind.to_le_bytes());
        }
        let sum = check(&o[4..]);
        o[..4].copy_from_slice(&sum);
    }

    /// `calm` is left out, see there. Without `subs` the names of the subfolders are too, because to copy them takes most of the time.
    fn decode(raw: &[u8], subs: bool) -> Option<Folder> {
        let (sum, mut b) = raw.split_first_chunk::<4>()?;
        if check(b) != *sum {
            return None;
        }
        let (dev, ino, len) = (take(&mut b)?, take(&mut b)?, take(&mut b)? as usize);
        b = b.split_at_checked(len)?.1;
        let mut f = Folder {
            dev,
            ino,
            mtime: take(&mut b)?,
            ctime: take(&mut b)?,
            parent: take(&mut b)?,
            plain: take(&mut b)? == 1,
            files: take(&mut b)?,
            ..Default::default()
        };
        f.bytes = take(&mut b)?.checked_mul(512)?;
        f.newest = take(&mut b)?;
        f.used = take(&mut b)?;
        f.idle = take(&mut b)?;
        f.read = take(&mut b)?;
        for o in &mut f.older {
            *o = f.bytes.checked_sub(take(&mut b)?.checked_mul(512)?)?;
        }
        let used = take(&mut b)?;
        for (i, k) in f.kinds.iter_mut().enumerate() {
            if (used >> i) & 1 == 1 {
                *k = take(&mut b)?.checked_mul(512)?;
            }
        }
        let sub_count = take(&mut b)? as usize;
        if sub_count > 1_000_000 {
            return None;
        }
        if subs {
            f.subs.reserve(sub_count);
        }
        for _ in 0..sub_count {
            let ino = take(&mut b)?;
            let own = take(&mut b)?.checked_mul(512)?;
            let nlen = take(&mut b)? as usize;
            let (name, rest) = b.split_at_checked(nlen)?;
            b = rest;
            if subs {
                f.subs.push(Sub { ino, own, name: name.to_vec() });
            }
        }
        for _ in 0..take(&mut b)? {
            let len = take(&mut b)? as usize;
            let (name, rest) = b.split_at_checked(len)?;
            b = rest;
            let (ino, mode, nlink, blocks) = (take(&mut b)?, u32::try_from(take(&mut b)?).ok()?, take(&mut b)?, take(&mut b)?);
            let mut time = || take(&mut b).and_then(|v| i64::try_from(v).ok());
            let (mtime, ctime, atime) = (time()?, time()?, time()?);
            f.live.push(Live { name: name.to_vec(), ino, mode, nlink, blocks, mtime, ctime, atime });
        }
        let count = take(&mut b)?;
        let (links, []) = b.as_chunks::<16>() else { return None };
        if links.len() as u64 != count {
            return None;
        }
        let part = |l: &[u8; 16], at: usize, n: usize| l[at..at + n].iter().rev().fold(0, |v, &x| v << 8 | u64::from(x));
        f.links = links.iter().map(|l| Link { ino: part(l, 0, 8), touched: part(l, 8, 4) as u32, blocks: part(l, 12, 2) as u16, kind: part(l, 14, 2) as u16 }).collect();
        Some(f)
    }
}

/// Borrowed subfolder entry pointing directly into the mmap'd cache.
pub struct SubRef<'a> {
    pub ino: u64,
    pub own: u64,
    pub name: &'a [u8],
}

/// Borrowed live file name pointing directly into the mmap'd cache.
pub struct LiveRef<'a> {
    pub name: &'a [u8],
}

/// Zero-copy view of a validated cache record for read-only folder opens.
pub struct FolderRef<'a> {
    pub dev: u64,
    pub ino: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub bytes: u64,
    pub files: u64,
    pub newest: u64,
    pub used: u64,
    pub idle: u64,
    pub read: u64,
    pub older: [u64; 4],
    pub kinds: [u64; 9],
    pub sub_count: usize,
    subs_bytes: &'a [u8],
    pub live_count: usize,
    live_bytes: &'a [u8],
}

pub struct SubIter<'a> {
    left: usize,
    b: &'a [u8],
}

impl<'a> Iterator for SubIter<'a> {
    type Item = SubRef<'a>;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let ino = take(&mut self.b)?;
        let own = take(&mut self.b)?.checked_mul(512)?;
        let nlen = take(&mut self.b)? as usize;
        let (name, rest) = self.b.split_at_checked(nlen)?;
        self.b = rest;
        Some(SubRef { ino, own, name })
    }
}

pub struct LiveIter<'a> {
    left: usize,
    b: &'a [u8],
}

impl<'a> Iterator for LiveIter<'a> {
    type Item = LiveRef<'a>;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let len = take(&mut self.b)? as usize;
        let (name, rest) = self.b.split_at_checked(len)?;
        self.b = rest;
        for _ in 0..7 {
            take(&mut self.b)?;
        }
        Some(LiveRef { name })
    }
}

impl<'a> FolderRef<'a> {
    #[inline]
    pub fn subs(&self) -> SubIter<'a> {
        SubIter { left: self.sub_count, b: self.subs_bytes }
    }

    #[inline]
    pub fn live(&self) -> LiveIter<'a> {
        LiveIter { left: self.live_count, b: self.live_bytes }
    }

    /// Validates checksum and structure without allocating any Vecs.
    fn decode(raw: &'a [u8]) -> Option<Self> {
        let (sum, mut b) = raw.split_first_chunk::<4>()?;
        if check(b) != *sum {
            return None;
        }
        let (dev, ino, len) = (take(&mut b)?, take(&mut b)?, take(&mut b)? as usize);
        b = b.split_at_checked(len)?.1;
        let mtime = take(&mut b)?;
        let ctime = take(&mut b)?;
        let _parent = take(&mut b)?;
        let _plain = take(&mut b)?;
        let files = take(&mut b)?;
        let bytes = take(&mut b)?.checked_mul(512)?;
        let newest = take(&mut b)?;
        let used = take(&mut b)?;
        let idle = take(&mut b)?;
        let read = take(&mut b)?;
        let mut older = [0u64; 4];
        for o in &mut older {
            *o = bytes.checked_sub(take(&mut b)?.checked_mul(512)?)?;
        }
        let used_kinds = take(&mut b)?;
        let mut kinds = [0u64; 9];
        for (i, k) in kinds.iter_mut().enumerate() {
            if (used_kinds >> i) & 1 == 1 {
                *k = take(&mut b)?.checked_mul(512)?;
            }
        }
        let sub_count = take(&mut b)? as usize;
        if sub_count > 1_000_000 {
            return None;
        }
        let subs_start = b;
        for _ in 0..sub_count {
            let _ino = take(&mut b)?;
            let _own = take(&mut b)?.checked_mul(512)?;
            let nlen = take(&mut b)? as usize;
            b = b.split_at_checked(nlen)?.1;
        }
        let subs_bytes = &subs_start[..subs_start.len() - b.len()];
        let live_count = take(&mut b)? as usize;
        let live_start = b;
        for _ in 0..live_count {
            let len = take(&mut b)? as usize;
            b = b.split_at_checked(len)?.1;
            let (_ino, _mode, _nlink, _blocks) = (take(&mut b)?, u32::try_from(take(&mut b)?).ok()?, take(&mut b)?, take(&mut b)?);
            let mut time = || take(&mut b).and_then(|v| i64::try_from(v).ok());
            let (_mtime, _ctime, _atime) = (time()?, time()?, time()?);
        }
        let live_bytes = &live_start[..live_start.len() - b.len()];
        let count = take(&mut b)?;
        let (links, []) = b.as_chunks::<16>() else { return None };
        if links.len() as u64 != count {
            return None;
        }
        Some(FolderRef { dev, ino, mtime, ctime, bytes, files, newest, used, idle, read, older, kinds, sub_count, subs_bytes, live_count, live_bytes })
    }
}

#[inline]
fn key(dev: u64, ino: u64) -> u64 {
    dev.rotate_left(40) ^ ino
}

/// Turns the key of a folder into the key of its totals with all subfolders.
const WHOLE: u64 = 1 << 63;

/// 64 entries are a quarter of a page.
const STEP: usize = 64;

/// Zero-copy read-only mmap of an earlier scan's folder cache.
pub struct Old {
    ptr: *const u8,
    len: usize,
    index_offset: usize,
    count: usize,
    /// Every `STEP`th key of the index, so that a search touches few of its pages.
    keys: Vec<u64>,
    /// When every file was last read.
    pub full: u64,
    /// Live fanotify watcher session ID active when this cache was written (0 if none).
    pub watch_id: u64,
    /// The watcher's save that the scan writing this cache had read. Later changes are new to it.
    pub stamp: u64,
}

// SAFETY: The mmap is PROT_READ | MAP_PRIVATE and immutable until Drop.
unsafe impl Send for Old {}
unsafe impl Sync for Old {}

impl Drop for Old {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
        }
    }
}

impl Old {
    #[inline]
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    #[inline]
    fn index_entry(&self, i: usize) -> (u64, u32, u32) {
        let base = self.index_offset + i * INDEX_ENTRY_LEN;
        let b = &self.bytes()[base..base + INDEX_ENTRY_LEN];
        let k = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let off = u32::from_le_bytes(b[8..12].try_into().unwrap());
        let rlen = u32::from_le_bytes(b[12..16].try_into().unwrap());
        (k, off, rlen)
    }

    /// None when there is no file, it is damaged, or its last full scan is from before `since`.
    pub fn load(path: &Path, since: u64) -> Option<Old> {
        let file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < (HEADER_LEN + FOOTER_LEN) as u64 || u32::try_from(len).is_err() {
            return None;
        }
        let len = len as usize;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        let mut old = Old { ptr: ptr as *const u8, len, index_offset: 0, count: 0, keys: Vec::new(), full: 0, watch_id: 0, stamp: 0 };
        let (full, watch_id, stamp, index_offset, count) = {
            let data = old.bytes();
            if &data[0..8] != MAGIC || &data[len - 8..len] != END || data[32..36] != check(&data[..32]) {
                return None;
            }
            let full = u64::from_le_bytes(data[8..16].try_into().ok()?);
            let watch_id = u64::from_le_bytes(data[16..24].try_into().ok()?);
            let stamp = u64::from_le_bytes(data[24..32].try_into().ok()?);
            if full < since {
                return None;
            }
            let index_offset = u64::from_le_bytes(data[len - 20..len - 12].try_into().ok()?) as usize;
            let count = u32::from_le_bytes(data[len - 12..len - 8].try_into().ok()?) as usize;
            let index_bytes = count.checked_mul(INDEX_ENTRY_LEN)?;
            if index_offset < HEADER_LEN || index_offset.checked_add(index_bytes)?.checked_add(FOOTER_LEN)? != len {
                return None;
            }
            if data[len - 24..len - 20] != check(&data[index_offset..len - FOOTER_LEN]) {
                return None;
            }
            (full, watch_id, stamp, index_offset, count)
        };
        old.stamp = stamp;
        old.full = full;
        old.watch_id = watch_id;
        old.index_offset = index_offset;
        old.count = count;
        old.keys = (0..count).step_by(STEP).map(|i| old.index_entry(i).0).collect();
        Some(old)
    }

    fn first(&self, want: u64) -> usize {
        let at = self.keys.partition_point(|&k| k < want);
        let (mut lo, mut hi) = (at.saturating_sub(1) * STEP, (at * STEP).min(self.count));
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.index_entry(mid).0 < want {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Whether the index names this folder. Its record may still be damaged.
    pub fn lists(&self, dev: u64, ino: u64) -> bool {
        let want = key(dev, ino);
        let i = self.first(want);
        i < self.count && self.index_entry(i).0 == want
    }

    /// Binary searches the mmap'd index for `want` and returns `(Folder, raw_record_bytes)`.
    fn lookup(&self, dev: u64, ino: u64, want: u64, subs: bool) -> Option<(Folder, &[u8])> {
        let data = self.bytes();
        let mut i = self.first(want);
        while i < self.count {
            let (k, off, rlen) = self.index_entry(i);
            if k != want {
                break;
            }
            let start = off as usize;
            let end = start.checked_add(rlen as usize)?;
            if end <= self.index_offset {
                let raw = &data[start..end];
                if let Some(f) = Folder::decode(raw, subs)
                    && f.dev == dev
                    && f.ino == ino
                {
                    return Some((f, raw));
                }
            }
            i += 1;
        }
        None
    }

    /// The folders whose totals hold these files. None when one of them is in no folder here. Reads all records, so it is
    /// only for the rare scan that did not meet a changed file. A damaged record names too few or wrong folders, and the
    /// scan after this still misses the file then.
    pub fn holders(&self, files: &IdSet) -> Option<Vec<(u64, u64)>> {
        let (mut found, mut dirs) = (IdSet::default(), Vec::new());
        for i in 0..self.count {
            let (_, off, len) = self.index_entry(i);
            let Some(mut b) = self.bytes().get(off as usize + 4..(off as usize).saturating_add(len as usize)) else { continue };
            let (Some(dev), Some(ino), Some(len)) = (take(&mut b), take(&mut b), take(&mut b)) else { continue };
            let Some(mut calm) = b.get(..len as usize) else { continue };
            let (mut at, before) = (0u64, found.len());
            while let Some(step) = take(&mut calm) {
                at = at.wrapping_add(step);
                if files.contains(&(dev, at)) {
                    found.insert((dev, at));
                }
            }
            if found.len() > before {
                dirs.push((dev, ino));
            }
        }
        (found.len() == files.len()).then_some(dirs)
    }

    pub fn get(&self, dev: u64, ino: u64, mtime: u64, ctime: u64, subs: bool) -> Option<(Folder, &[u8])> {
        let (f, raw) = self.lookup(dev, ino, key(dev, ino), subs)?;
        ((f.mtime, f.ctime) == (mtime, ctime)).then_some((f, raw))
    }

    /// Used when the live fanotify watcher guarantees `(dev, ino)` has not changed.
    pub fn get_unchecked(&self, dev: u64, ino: u64, subs: bool) -> Option<(Folder, &[u8])> {
        self.lookup(dev, ino, key(dev, ino), subs)
    }

    fn lookup_ref(&self, dev: u64, ino: u64, want: u64) -> Option<(FolderRef<'_>, &[u8])> {
        let data = self.bytes();
        let mut i = self.first(want);
        while i < self.count {
            let (k, off, rlen) = self.index_entry(i);
            if k != want {
                break;
            }
            let start = off as usize;
            let end = start.checked_add(rlen as usize)?;
            if end <= self.index_offset {
                let raw = &data[start..end];
                if let Some(f) = FolderRef::decode(raw)
                    && f.dev == dev
                    && f.ino == ino
                {
                    return Some((f, raw));
                }
            }
            i += 1;
        }
        None
    }

    pub fn get_ref(&self, dev: u64, ino: u64, mtime: u64, ctime: u64) -> Option<(FolderRef<'_>, &[u8])> {
        let (f, raw) = self.lookup_ref(dev, ino, key(dev, ino))?;
        ((f.mtime, f.ctime) == (mtime, ctime)).then_some((f, raw))
    }

    pub fn get_unchecked_ref(&self, dev: u64, ino: u64) -> Option<(FolderRef<'_>, &[u8])> {
        self.lookup_ref(dev, ino, key(dev, ino))
    }

    /// Totals of the folder with everything below it, if a scan could vouch for them. With `plain` they are the totals
    /// of its subfolders alone, without those in `subs`. See `New::add_whole`.
    pub fn whole(&self, dev: u64, ino: u64) -> Option<Folder> {
        self.lookup(dev, ino, key(dev, ino) ^ WHOLE, true).map(|(f, _)| f)
    }
}

/// The cache for the next scan. Replaces the old one atomically only when the scan finishes.
pub struct New {
    out: BufWriter<std::fs::File>,
    offset: u64,
    index: Vec<(u64, u32, u32)>,
    scratch: Vec<u8>,
    part: PathBuf,
    path: PathBuf,
}

impl New {
    pub fn create(path: &Path, full: u64, watch_id: u64, stamp: u64) -> std::io::Result<New> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent().unwrap_or(path))?;
        let part = path.with_extension("part");
        let _ = std::fs::remove_file(&part);
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?;
        let mut out = BufWriter::with_capacity(64 << 10, file);
        let head = [*MAGIC, full.to_le_bytes(), watch_id.to_le_bytes(), stamp.to_le_bytes()].concat();
        out.write_all(&head)?;
        out.write_all(&check(&head))?;
        Ok(New {
            out,
            offset: HEADER_LEN as u64,
            index: Vec::with_capacity(4096),
            scratch: Vec::with_capacity(256),
            part,
            path: path.into(),
        })
    }

    pub fn add(&mut self, f: &Folder) -> std::io::Result<()> {
        self.add_as(key(f.dev, f.ino), f)
    }

    /// Totals of a folder with everything below it. They have no dates of their own to compare.
    pub fn add_whole(&mut self, f: &Folder) -> std::io::Result<()> {
        self.add_as(key(f.dev, f.ino) ^ WHOLE, f)
    }

    fn add_as(&mut self, key: u64, f: &Folder) -> std::io::Result<()> {
        f.encode_into(&mut self.scratch);
        let len = self.scratch.len();
        let next = self.offset.checked_add(len as u64).ok_or_else(|| std::io::Error::other("cache too large"))?;
        if u32::try_from(next).is_err() || u32::try_from(len).is_err() {
            return Err(std::io::Error::other("cache too large"));
        }
        self.out.write_all(&self.scratch)?;
        self.index.push((key, self.offset as u32, len as u32));
        self.offset = next;
        Ok(())
    }

    /// Writes raw encoded bytes verbatim from `Old` without decoding or re-encoding.
    pub fn add_raw(&mut self, dev: u64, ino: u64, raw: &[u8]) -> std::io::Result<()> {
        let len = raw.len();
        let next = self.offset.checked_add(len as u64).ok_or_else(|| std::io::Error::other("cache too large"))?;
        if u32::try_from(next).is_err() || u32::try_from(len).is_err() {
            return Err(std::io::Error::other("cache too large"));
        }
        self.out.write_all(raw)?;
        self.index.push((key(dev, ino), self.offset as u32, len as u32));
        self.offset = next;
        Ok(())
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.index.sort_unstable_by_key(|e| e.0);
        let index_offset = self.offset;
        let count = u32::try_from(self.index.len()).map_err(|_| std::io::Error::other("too many folders"))?;
        let final_len = index_offset
            .checked_add(self.index.len() as u64 * INDEX_ENTRY_LEN as u64)
            .and_then(|v| v.checked_add(FOOTER_LEN as u64))
            .ok_or_else(|| std::io::Error::other("cache too large"))?;
        if u32::try_from(final_len).is_err() {
            return Err(std::io::Error::other("cache too large"));
        }
        let mut index = Vec::with_capacity(self.index.len() * INDEX_ENTRY_LEN);
        for (k, off, len) in std::mem::take(&mut self.index) {
            index.extend_from_slice(&k.to_le_bytes());
            index.extend_from_slice(&off.to_le_bytes());
            index.extend_from_slice(&len.to_le_bytes());
        }
        self.out.write_all(&index)?;
        self.out.write_all(&check(&index))?;
        self.out.write_all(&index_offset.to_le_bytes())?;
        self.out.write_all(&count.to_le_bytes())?;
        self.out.write_all(END)?;
        self.out.flush()?;
        std::fs::rename(&self.part, &self.path)
    }
}

/// Root keeps the file where no other user can change it.
pub fn dir() -> PathBuf {
    let base = if unsafe { libc::geteuid() } == 0 {
        "/var/cache".into()
    } else {
        let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or("/nonexistent".into())).join(".cache");
        std::env::var_os("XDG_CACHE_HOME").map_or_else(home, PathBuf::from)
    };
    base.join("diskbroom")
}

pub fn path() -> PathBuf {
    dir().join("folders")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_folder_comes_back_and_damage_is_refused() {
        let p = std::env::temp_dir().join(format!("diskbroom-cache-{}/folders", std::process::id()));
        let a = Folder {
            dev: 66305,
            ino: 9,
            mtime: u64::MAX,
            ctime: 7,
            parent: 5,
            plain: true,
            files: 3,
            bytes: 5120,
            older: [5120, 4096, 512, 0],
            newest: 1_800_000_000,
            used: 1_800_000_009,
            idle: 2,
            read: 1,
            kinds: [0, 512, 0, 0, 0, 0, 0, 0, 4608],
            subs: vec![
                Sub { ino: 101, own: 4096, name: b"src".to_vec() },
                Sub { ino: 102, own: 4096, name: b"a b".to_vec() },
            ],
            live: vec![
                Live { name: b"model.gguf".to_vec(), ino: 77, mode: 0o100644, nlink: 1, blocks: 4096, mtime: 1_800_000_000, ctime: 1_800_000_001, atime: 1_800_000_002 },
                Live { name: b"link.rs".to_vec(), ino: 78, mode: 0o120777, nlink: 3, blocks: 8, mtime: 0, ctime: 5, atime: 9 },
            ],
            links: vec![Link { ino: u64::MAX, touched: 1_800_000_003, blocks: 2047, kind: 8 }, Link { ino: 5, ..Default::default() }],
            calm: pack(vec![9_000_000_000, 12, 700]),
        };
        let b = Folder { ino: 2, live: vec![], calm: vec![], ..a.clone() };
        let mut n = New::create(&p, 100, 42, 6).unwrap();
        n.add(&a).unwrap();
        n.add(&b).unwrap();
        n.finish().unwrap();
        let old = Old::load(&p, 100).unwrap();
        assert_eq!((old.watch_id, old.stamp), (42, 6));
        let (got_a, raw_a) = old.get(66305, 9, u64::MAX, 7, true).unwrap();
        assert_eq!(calm_of(raw_a).unwrap(), a.calm);
        let a = Folder { calm: vec![], ..a };
        assert_eq!(got_a, a);
        assert_eq!(old.get(66305, 2, u64::MAX, 7, true).unwrap().0, b);
        assert_eq!(old.get_unchecked(66305, 9, true).unwrap().0, a);
        assert!(old.get(66305, 9, 1, 7, true).is_none());
        assert!(old.get(66305, 3, u64::MAX, 7, true).is_none());
        let holders = |inos: &[u64]| old.holders(&inos.iter().map(|&i| (66305, i)).collect());
        assert_eq!(holders(&[12, 9_000_000_000]).unwrap().len(), 1);
        assert!(holders(&[12, 13]).is_none() && old.holders(&[(1, 12)].into_iter().collect()).is_none());
        assert!(Old::load(&p, 101).is_none());

        let p2 = p.with_extension("p2");
        let mut n2 = New::create(&p2, 100, 42, 6).unwrap();
        n2.add_raw(a.dev, a.ino, raw_a).unwrap();
        n2.finish().unwrap();
        let old2 = Old::load(&p2, 100).unwrap();
        assert_eq!(old2.get(66305, 9, u64::MAX, 7, true).unwrap().0, a);
        drop(old2);
        drop(old);

        let raw = std::fs::read(&p).unwrap();
        std::fs::write(&p, &raw[..raw.len() - 1]).unwrap();
        assert!(Old::load(&p, 0).is_none());
        std::fs::write(&p, [&raw[..20], END].concat()).unwrap();
        assert!(Old::load(&p, 0).is_none());
        // Whatever byte is damaged, a folder is either as it was or read again.
        for i in 0..raw.len() {
            let mut bad = raw.clone();
            bad[i] ^= 1 << (i % 8);
            std::fs::write(&p, &bad).unwrap();
            let Some(old) = Old::load(&p, 0) else { continue };
            assert_eq!((old.full, old.watch_id, old.stamp), (100, 42, 6));
            for want in [&a, &b] {
                assert!(old.get_unchecked(want.dev, want.ino, true).is_none_or(|(f, _)| f == *want), "byte {i}");
            }
        }
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    #[test]
    fn folder_ref_matches_folder_decode_and_rejects_damage() {
        let dir = std::env::temp_dir().join(format!("db-cache-ref-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("folders");
        let mut w = New::create(&path, 123, 0, 0).unwrap();
        let f = Folder {
            dev: 7,
            ino: 99,
            mtime: 1000,
            ctime: 2000,
            parent: 1,
            plain: true,
            files: 42,
            bytes: 8192,
            newest: 500,
            used: 600,
            idle: 3,
            read: 1,
            older: [4096, 2048, 1024, 512],
            kinds: [512, 1024, 0, 0, 2048, 0, 0, 0, 4608],
            subs: vec![Sub { ino: 101, own: 4096, name: b"alpha".to_vec() }, Sub { ino: 102, own: 8192, name: b"beta".to_vec() }],
            live: vec![Live { name: b"big.bin".to_vec(), ino: 201, mode: 0o100644, nlink: 1, blocks: 4096, mtime: 10, ctime: 11, atime: 12 }],
            calm: vec![1, 2, 3],
            links: vec![Link { ino: 401, touched: 99, blocks: 8, kind: 2 }],
        };
        w.add(&f).unwrap();
        w.finish().unwrap();

        let old = Old::load(&path, 0).unwrap();
        let (owned, _) = old.get(7, 99, 1000, 2000, true).unwrap();
        let (borrowed, _) = old.get_ref(7, 99, 1000, 2000).unwrap();
        assert_eq!(borrowed.bytes, owned.bytes);
        assert_eq!(borrowed.files, owned.files);
        assert_eq!(borrowed.older, owned.older);
        assert_eq!(borrowed.kinds, owned.kinds);
        let subs: Vec<(u64, u64, &[u8])> = borrowed.subs().map(|s| (s.ino, s.own, s.name)).collect();
        let exp_subs: Vec<(u64, u64, &[u8])> = owned.subs.iter().map(|s| (s.ino, s.own, s.name.as_slice())).collect();
        assert_eq!(subs, exp_subs);
        let live: Vec<&[u8]> = borrowed.live().map(|l| l.name).collect();
        let exp_live: Vec<&[u8]> = owned.live.iter().map(|l| l.name.as_slice()).collect();
        assert_eq!(live, exp_live);

        // Flip a byte in the record and ensure FolderRef rejects it
        let mut raw = std::fs::read(&path).unwrap();
        raw[HEADER_LEN + 10] ^= 0xff;
        std::fs::write(&path, &raw).unwrap();
        let damaged = Old::load(&path, 0).unwrap();
        assert!(damaged.get_ref(7, 99, 1000, 2000).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
