//! Sets and maps keyed by disk and file number. A scan asks them several times per file, so the hash is a quick one.
//! The keys come from the kernel, not from a stranger, so nobody can pick them to collide.
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Mutex;

#[derive(Default)]
pub struct Quick(u64);

impl Hasher for Quick {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut b = [0; 8];
            b[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(b));
        }
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        let m = u128::from(self.0.rotate_left(29) ^ n ^ 0x9e37_79b9_7f4a_7c15) * 0xd6e8_feb8_6659_fd93;
        self.0 = m as u64 ^ (m >> 64) as u64;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub type Hash = BuildHasherDefault<Quick>;
pub type IdSet = HashSet<(u64, u64), Hash>;
pub type IdMap<V> = HashMap<(u64, u64), V, Hash>;

/// Hard-linked files met so far, in parts so that threads seldom wait for each other.
#[derive(Default)]
pub struct Links([Mutex<IdSet>; 32]);

impl Links {
    /// True the first time.
    pub fn first(&self, dev: u64, ino: u64) -> bool {
        self.0[ino as usize % self.0.len()].lock().unwrap().insert((dev, ino))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::BuildHasher;

    #[test]
    fn neighbours_spread_over_the_table() {
        let h = Hash::default();
        let low: HashSet<u64> = (0..4096u64).map(|i| h.hash_one((2049u64, i)) % 4096).collect();
        assert!(low.len() > 2300, "{} of 4096", low.len());
        let (a, b) = (h.hash_one((1u64, 2u64)), h.hash_one((2u64, 1u64)));
        assert_ne!(a, b);
    }

    #[test]
    fn a_link_is_first_once() {
        let l = Links::default();
        assert!(l.first(1, 7) && !l.first(1, 7) && l.first(2, 7) && l.first(1, 39));
    }
}
