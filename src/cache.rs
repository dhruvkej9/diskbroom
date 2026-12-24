//! Remembers folders that did not change, so the next scan can skip their files.
//! One file per server, written while the scan walks. Numbers are packed, about 40 bytes per folder.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"dbcache3";
const END: &[u8; 8] = b"complete";

/// What the scan needs to know about the direct files of a folder, and the names of its subfolders.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Folder {
    pub dev: u64,
    pub ino: u64,
    /// Modify and change time in nanoseconds. Both must match for the entry to count.
    pub mtime: u64,
    pub ctime: u64,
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
    /// Subfolder names, each followed by a zero byte.
    pub subs: Vec<u8>,
}

fn put(out: &mut Vec<u8>, mut v: u64) {
    while v > 127 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
}

fn take(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = b.split_first()?;
        *b = rest;
        v |= u64::from(first & 127) << shift;
        if first & 128 == 0 {
            return Some(v);
        }
    }
    None
}

impl Folder {
    fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(48 + self.subs.len());
        for v in [self.dev, self.ino, self.mtime, self.ctime, self.files, self.bytes / 512, self.newest, self.used, self.idle, self.read] {
            put(&mut o, v);
        }
        // Mostly zero: every file in a quiet folder tends to be old.
        self.older.iter().for_each(|v| put(&mut o, (self.bytes - v) / 512));
        let used = self.kinds.iter().enumerate().filter(|(_, v)| **v > 0);
        put(&mut o, used.clone().map(|(i, _)| 1 << i).sum());
        used.for_each(|(_, v)| put(&mut o, v / 512));
        put(&mut o, self.subs.len() as u64);
        o.extend(&self.subs);
        o
    }

    fn decode(b: &mut &[u8]) -> Option<Folder> {
        let mut f = Folder { dev: take(b)?, ino: take(b)?, mtime: take(b)?, ctime: take(b)?, files: take(b)?, ..Default::default() };
        f.bytes = take(b)?.checked_mul(512)?;
        f.newest = take(b)?;
        f.used = take(b)?;
        f.idle = take(b)?;
        f.read = take(b)?;
        for o in &mut f.older {
            *o = f.bytes.checked_sub(take(b)?.checked_mul(512)?)?;
        }
        let used = take(b)?;
        for i in (0..9).filter(|i| used >> i & 1 == 1) {
            f.kinds[i] = take(b)?.checked_mul(512)?;
        }
        let len = take(b)? as usize;
        let (subs, rest) = b.split_at_checked(len)?;
        (f.subs, *b) = (subs.into(), rest);
        Some(f)
    }
}

fn key(dev: u64, ino: u64) -> u64 {
    dev.rotate_left(40) ^ ino
}

/// The folders of an earlier scan.
#[derive(Default)]
pub struct Old {
    data: Vec<u8>,
    index: Vec<(u64, u32)>,
    /// When every file was last read.
    pub full: u64,
}

impl Old {
    /// None when there is no file, it is damaged, or its last full scan is from before `since`.
    pub fn load(path: &Path, since: u64) -> Option<Old> {
        let data = std::fs::read(path).ok()?;
        let mut b = data.strip_prefix(MAGIC)?.strip_suffix(END)?;
        let full = take(&mut b)?;
        if full < since || u32::try_from(data.len()).is_err() {
            return None;
        }
        let mut index = Vec::new();
        while !b.is_empty() {
            let at = data.len() - END.len() - b.len();
            let f = Folder::decode(&mut b)?;
            index.push((key(f.dev, f.ino), at as u32));
        }
        index.sort_unstable();
        Some(Old { data, index, full })
    }

    pub fn get(&self, dev: u64, ino: u64, mtime: u64, ctime: u64) -> Option<Folder> {
        let i = self.index.binary_search_by_key(&key(dev, ino), |x| x.0).ok()?;
        let f = Folder::decode(&mut &self.data[self.index[i].1 as usize..])?;
        ((f.dev, f.ino, f.mtime, f.ctime) == (dev, ino, mtime, ctime)).then_some(f)
    }
}

/// The cache for the next scan. It replaces the old one only when the scan ends well.
pub struct New {
    out: BufWriter<std::fs::File>,
    part: PathBuf,
    path: PathBuf,
}

impl New {
    pub fn create(path: &Path, full: u64) -> std::io::Result<New> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent().unwrap_or(path))?;
        let part = path.with_extension("part");
        let _ = std::fs::remove_file(&part);
        let mut out = BufWriter::new(std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?);
        out.write_all(MAGIC)?;
        let mut head = Vec::new();
        put(&mut head, full);
        out.write_all(&head)?;
        Ok(New { out, part, path: path.into() })
    }

    pub fn add(&mut self, f: &Folder) -> std::io::Result<()> {
        self.out.write_all(&f.encode())
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.out.write_all(END)?;
        self.out.flush()?;
        std::fs::rename(&self.part, &self.path)
    }
}

/// Root keeps the file where no other user can change it.
pub fn path() -> PathBuf {
    let dir = if unsafe { libc::geteuid() } == 0 {
        "/var/cache".into()
    } else {
        let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or("/nonexistent".into())).join(".cache");
        std::env::var_os("XDG_CACHE_HOME").map_or_else(home, PathBuf::from)
    };
    dir.join("diskbroom/folders")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_folder_comes_back_and_damage_is_refused() {
        let p = std::env::temp_dir().join(format!("diskbroom-cache-{}/folders", std::process::id()));
        let a = Folder {
            dev: 66305, ino: 9, mtime: u64::MAX, ctime: 7, files: 3, bytes: 5120, older: [5120, 4096, 512, 0], newest: 1_800_000_000, used: 1_800_000_009, idle: 2, read: 1,
            kinds: [0, 512, 0, 0, 0, 0, 0, 0, 4608], subs: b"src\0a b\0".to_vec(),
        };
        let b = Folder { ino: 2, ..a.clone() };
        let mut n = New::create(&p, 100).unwrap();
        n.add(&a).unwrap();
        n.add(&b).unwrap();
        n.finish().unwrap();
        let old = Old::load(&p, 100).unwrap();
        assert_eq!(old.get(66305, 9, u64::MAX, 7), Some(a));
        assert_eq!(old.get(66305, 2, u64::MAX, 7), Some(b));
        assert_eq!(old.get(66305, 9, 1, 7), None);
        assert_eq!(old.get(66305, 3, u64::MAX, 7), None);
        assert!(Old::load(&p, 101).is_none());
        let raw = std::fs::read(&p).unwrap();
        std::fs::write(&p, &raw[..raw.len() - 1]).unwrap();
        assert!(Old::load(&p, 0).is_none());
        std::fs::write(&p, [&raw[..20], END].concat()).unwrap();
        assert!(Old::load(&p, 0).is_none());
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
}
