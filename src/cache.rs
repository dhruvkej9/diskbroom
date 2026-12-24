//! Remembers folders that did not change, so the next scan can skip their files.
//! Zero-copy mmap sorted binary format (dbcache5): instant startup, low RAM, raw passthrough for unchanged folders,
//! and optional big-file / hardlink records so watcher-backed scans can cache every folder with full-scan accuracy.

use std::io::{BufWriter, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"dbcache5";
const END: &[u8; 8] = b"complete";
const HEADER_LEN: usize = 24; // MAGIC (8) + full (8) + watch_id (8)
const FOOTER_LEN: usize = 20; // index_offset (8) + count (4) + END (8)
const INDEX_ENTRY_LEN: usize = 16; // key (8) + offset (4) + len (4)

/// Bit 0 of `Folder::flags`: folder held only small (< 1 MB), unlinked, 2+ day old files.
pub const QUIET_FLAG: u8 = 1;

/// A direct subfolder entry stored in the cache.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Sub {
    pub ino: u64,
    pub own: u64,
    pub name: Vec<u8>,
}

/// A direct regular file >= 1 MB (with nlink == 1), replayed on cache hit for top-files, tree nodes, and rules.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct BigFile {
    pub size: u64,
    pub at: i64,
    pub used: i64,
    pub name: Vec<u8>,
}

/// A direct hardlinked regular file (nlink > 1), excluded from static folder totals and deduplicated live on every scan.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct HardLink {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub at: i64,
    pub used: i64,
    pub kind: u8,
    pub name: Vec<u8>,
}

/// What the scan needs to know about the direct files of a folder, and its subfolders.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Folder {
    pub dev: u64,
    pub ino: u64,
    /// Modify and change time in nanoseconds. Both must match for the entry to count without a watcher.
    pub mtime: u64,
    pub ctime: u64,
    pub flags: u8,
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
    pub big: Vec<BigFile>,
    pub links: Vec<HardLink>,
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

impl Folder {
    pub fn encode_into(&self, o: &mut Vec<u8>) {
        o.clear();
        for v in [
            self.dev,
            self.ino,
            self.mtime,
            self.ctime,
            u64::from(self.flags),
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
        put(o, self.big.len() as u64);
        for bf in &self.big {
            put(o, bf.size / 512);
            put(o, bf.at.max(0) as u64);
            put(o, bf.used.max(0) as u64);
            put(o, bf.name.len() as u64);
            o.extend_from_slice(&bf.name);
        }
        put(o, self.links.len() as u64);
        for lk in &self.links {
            put(o, lk.dev);
            put(o, lk.ino);
            put(o, lk.size / 512);
            put(o, lk.at.max(0) as u64);
            put(o, lk.used.max(0) as u64);
            put(o, u64::from(lk.kind));
            put(o, lk.name.len() as u64);
            o.extend_from_slice(&lk.name);
        }
    }

    fn decode(mut b: &[u8]) -> Option<Folder> {
        let mut f = Folder {
            dev: take(&mut b)?,
            ino: take(&mut b)?,
            mtime: take(&mut b)?,
            ctime: take(&mut b)?,
            flags: take(&mut b)? as u8,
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
        f.subs.reserve(sub_count);
        for _ in 0..sub_count {
            let ino = take(&mut b)?;
            let own = take(&mut b)?.checked_mul(512)?;
            let nlen = take(&mut b)? as usize;
            let (name, rest) = b.split_at_checked(nlen)?;
            b = rest;
            f.subs.push(Sub { ino, own, name: name.to_vec() });
        }
        let big_count = take(&mut b)? as usize;
        if big_count > 1_000_000 {
            return None;
        }
        f.big.reserve(big_count);
        for _ in 0..big_count {
            let size = take(&mut b)?.checked_mul(512)?;
            let at = take(&mut b)? as i64;
            let used = take(&mut b)? as i64;
            let nlen = take(&mut b)? as usize;
            let (name, rest) = b.split_at_checked(nlen)?;
            b = rest;
            f.big.push(BigFile { size, at, used, name: name.to_vec() });
        }
        let link_count = take(&mut b)? as usize;
        if link_count > 1_000_000 {
            return None;
        }
        f.links.reserve(link_count);
        for _ in 0..link_count {
            let dev = take(&mut b)?;
            let ino = take(&mut b)?;
            let size = take(&mut b)?.checked_mul(512)?;
            let at = take(&mut b)? as i64;
            let used = take(&mut b)? as i64;
            let kind = take(&mut b)? as u8;
            let nlen = take(&mut b)? as usize;
            let (name, rest) = b.split_at_checked(nlen)?;
            b = rest;
            f.links.push(HardLink { dev, ino, size, at, used, kind, name: name.to_vec() });
        }
        if !b.is_empty() {
            return None;
        }
        Some(f)
    }
}

#[inline]
fn key(dev: u64, ino: u64) -> u64 {
    dev.rotate_left(40) ^ ino
}

/// Zero-copy read-only mmap of an earlier scan's folder cache.
pub struct Old {
    ptr: *const u8,
    len: usize,
    index_offset: usize,
    count: usize,
    /// When every file was last read.
    pub full: u64,
    /// Live fanotify watcher session ID active when this cache was written (0 if none).
    pub watch_id: u64,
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
        let mut old = Old { ptr: ptr as *const u8, len, index_offset: 0, count: 0, full: 0, watch_id: 0 };
        let (full, watch_id, index_offset, count) = {
            let data = old.bytes();
            if &data[0..8] != MAGIC || &data[len - 8..len] != END {
                return None;
            }
            let full = u64::from_le_bytes(data[8..16].try_into().ok()?);
            let watch_id = u64::from_le_bytes(data[16..24].try_into().ok()?);
            if full < since {
                return None;
            }
            let index_offset = u64::from_le_bytes(data[len - 20..len - 12].try_into().ok()?) as usize;
            let count = u32::from_le_bytes(data[len - 12..len - 8].try_into().ok()?) as usize;
            let index_bytes = count.checked_mul(INDEX_ENTRY_LEN)?;
            if index_offset < HEADER_LEN || index_offset.checked_add(index_bytes)?.checked_add(FOOTER_LEN)? != len {
                return None;
            }
            (full, watch_id, index_offset, count)
        };
        old.full = full;
        old.watch_id = watch_id;
        old.index_offset = index_offset;
        old.count = count;
        Some(old)
    }

    /// Binary searches the mmap'd index for `(dev, ino)` and returns `(Folder, raw_record_bytes)`.
    fn lookup(&self, dev: u64, ino: u64) -> Option<(Folder, &[u8])> {
        if self.count == 0 {
            return None;
        }
        let want = key(dev, ino);
        let (mut lo, mut hi) = (0usize, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.index_entry(mid).0 < want {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let data = self.bytes();
        let mut i = lo;
        while i < self.count {
            let (k, off, rlen) = self.index_entry(i);
            if k != want {
                break;
            }
            let start = off as usize;
            let end = start.checked_add(rlen as usize)?;
            if end <= self.index_offset {
                let raw = &data[start..end];
                if let Some(f) = Folder::decode(raw)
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

    pub fn get(&self, dev: u64, ino: u64, mtime: u64, ctime: u64) -> Option<(Folder, &[u8])> {
        let (f, raw) = self.lookup(dev, ino)?;
        ((f.mtime, f.ctime) == (mtime, ctime)).then_some((f, raw))
    }

    /// Used when the live fanotify watcher guarantees `(dev, ino)` has not changed.
    pub fn get_unchecked(&self, dev: u64, ino: u64) -> Option<(Folder, &[u8])> {
        self.lookup(dev, ino)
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
    pub fn create(path: &Path, full: u64, watch_id: u64) -> std::io::Result<New> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent().unwrap_or(path))?;
        let part = path.with_extension("part");
        let _ = std::fs::remove_file(&part);
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?;
        let mut out = BufWriter::with_capacity(64 << 10, file);
        out.write_all(MAGIC)?;
        out.write_all(&full.to_le_bytes())?;
        out.write_all(&watch_id.to_le_bytes())?;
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
        f.encode_into(&mut self.scratch);
        let len = self.scratch.len();
        let next = self.offset.checked_add(len as u64).ok_or_else(|| std::io::Error::other("cache too large"))?;
        if u32::try_from(next).is_err() || u32::try_from(len).is_err() {
            return Err(std::io::Error::other("cache too large"));
        }
        self.out.write_all(&self.scratch)?;
        self.index.push((key(f.dev, f.ino), self.offset as u32, len as u32));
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
        for (k, off, len) in &self.index {
            self.out.write_all(&k.to_le_bytes())?;
            self.out.write_all(&off.to_le_bytes())?;
            self.out.write_all(&len.to_le_bytes())?;
        }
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
            flags: QUIET_FLAG,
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
            big: vec![BigFile { size: 2 << 20, at: 1_800_000_000, used: 1_800_000_005, name: b"model.gguf".to_vec() }],
            links: vec![HardLink { dev: 66305, ino: 55, size: 4096, at: 1_800_000_000, used: 1_800_000_001, kind: 5, name: b"link.rs".to_vec() }],
        };
        let b = Folder { ino: 2, flags: 0, big: vec![], links: vec![], ..a.clone() };
        let mut n = New::create(&p, 100, 42).unwrap();
        n.add(&a).unwrap();
        n.add(&b).unwrap();
        n.finish().unwrap();
        let old = Old::load(&p, 100).unwrap();
        assert_eq!(old.watch_id, 42);
        let (got_a, raw_a) = old.get(66305, 9, u64::MAX, 7).unwrap();
        assert_eq!(got_a, a);
        assert_eq!(old.get(66305, 2, u64::MAX, 7).unwrap().0, b);
        assert_eq!(old.get_unchecked(66305, 9).unwrap().0, a);
        assert!(old.get(66305, 9, 1, 7).is_none());
        assert!(old.get(66305, 3, u64::MAX, 7).is_none());
        assert!(Old::load(&p, 101).is_none());

        let p2 = p.with_extension("p2");
        let mut n2 = New::create(&p2, 100, 42).unwrap();
        n2.add_raw(a.dev, a.ino, raw_a).unwrap();
        n2.finish().unwrap();
        let old2 = Old::load(&p2, 100).unwrap();
        assert_eq!(old2.get(66305, 9, u64::MAX, 7).unwrap().0, a);
        drop(old2);
        drop(old);

        let raw = std::fs::read(&p).unwrap();
        std::fs::write(&p, &raw[..raw.len() - 1]).unwrap();
        assert!(Old::load(&p, 0).is_none());
        std::fs::write(&p, [&raw[..20], END].concat()).unwrap();
        assert!(Old::load(&p, 0).is_none());
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
}
