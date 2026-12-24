//! Memory for scans. The allocator of musl lets only one thread in at a time, so a second scan thread hardly helps.
//! Here every thread keeps its own free blocks.
//!
//! Only `agent scan` and `agent folder` turn it on. They end within seconds, so small blocks are never given back to
//! the system. A process that lives on must not use it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const STEP: usize = 16;
/// Blocks of 16 bytes to 16 KB, each twice the one before. Anything larger goes to the system.
const CLASSES: usize = 11;
const CHUNK: usize = 64 << 10;

pub struct Pool;
static ON: AtomicBool = AtomicBool::new(false);

/// The free blocks of one thread: a linked list per class, and the unused rest of a chunk.
/// A block may be freed by another thread than the one that asked for it. It then changes owner.
struct Local {
    free: [*mut u8; CLASSES],
    next: *mut u8,
    left: usize,
    /// This thread already looked for blocks that an ended thread left behind.
    asked: bool,
}

// SAFETY: the blocks in it belong to nobody else, so any one thread can own them.
unsafe impl Send for Local {}

const EMPTY: Local = Local { free: [null_mut(); CLASSES], next: null_mut(), left: 0, asked: false };

thread_local! {
    // Const and without a destructor: reaching it never allocates, and works until the thread is gone.
    static LOCAL: UnsafeCell<Local> = const { UnsafeCell::new(EMPTY) };
}

/// Blocks of ended threads. More than this many hardly ever wait here: a scan runs four threads, and a few more that only wait.
static LEFT_BEHIND: Mutex<[Option<Local>; 16]> = Mutex::new([const { None }; 16]);

/// # Safety
/// Call it before the first extra thread starts. A thread that does not see the switch yet would hand a piece of a
/// chunk to the system.
pub unsafe fn turn_on() {
    ON.store(true, Relaxed);
}

/// Called by a scan thread as its last step, so that the next one can use its blocks.
pub fn leave() {
    LOCAL.with(|p| {
        // SAFETY: only this thread reaches its own `LOCAL`, and nothing below allocates.
        let p = unsafe { &mut *p.get() };
        // An empty list would only take the place of a full one.
        if p.next.is_null() && p.free.iter().all(|b| b.is_null()) {
            return;
        }
        if let Some(slot) = LEFT_BEHIND.lock().unwrap().iter_mut().find(|s| s.is_none()) {
            *slot = Some(std::mem::replace(p, Local { asked: true, ..EMPTY }));
        }
    });
}

/// The class of a block, or None when the system has to serve it.
#[inline]
fn class(l: &Layout) -> Option<usize> {
    (l.size() <= STEP << (CLASSES - 1) && l.align() <= STEP)
        .then(|| (l.size().max(STEP).next_power_of_two() / STEP).trailing_zeros() as usize)
}

#[inline]
fn layout(class: usize) -> Layout {
    // SAFETY: 16 is a power of two and the largest class is 16 KB.
    unsafe { Layout::from_size_align_unchecked(STEP << class, STEP) }
}

impl Local {
    /// # Safety
    /// `b` is a block of class `c` that nobody uses.
    #[inline]
    unsafe fn give(&mut self, b: *mut u8, c: usize) {
        // SAFETY: every block has room for a pointer and is aligned to 16.
        unsafe { *b.cast::<*mut u8>() = self.free[c] };
        self.free[c] = b;
    }

    #[inline]
    fn take(&mut self, c: usize) -> *mut u8 {
        let head = self.free[c];
        if head.is_null() {
            return self.cut(c);
        }
        // SAFETY: a block in the list holds the pointer to the next one.
        self.free[c] = unsafe { *head.cast::<*mut u8>() };
        head
    }

    /// Cuts a new block from the chunk. Null when the system has no memory left.
    fn cut(&mut self, c: usize) -> *mut u8 {
        let n = STEP << c;
        if self.left < n {
            if !self.asked {
                self.asked = true;
                let found = LEFT_BEHIND.lock().unwrap().iter_mut().find_map(Option::take);
                if let Some(found) = found {
                    self.adopt(found);
                    return self.take(c);
                }
            }
            // SAFETY: the size is not zero.
            let chunk = unsafe { System.alloc(Layout::from_size_align_unchecked(CHUNK, STEP)) };
            if chunk.is_null() {
                return chunk;
            }
            self.keep_rest();
            (self.next, self.left) = (chunk, CHUNK);
        }
        let out = self.next;
        // SAFETY: at least `n` bytes of the chunk are left.
        self.next = unsafe { out.add(n) };
        self.left -= n;
        out
    }

    /// Cuts what is left of the chunk into blocks, so that a new chunk does not waste it.
    fn keep_rest(&mut self) {
        for c in (0..CLASSES).rev() {
            let n = STEP << c;
            while self.left >= n {
                let b = self.next;
                // SAFETY: the block lies inside the rest of the chunk, which only this thread knows.
                unsafe {
                    self.next = b.add(n);
                    self.give(b, c);
                }
                self.left -= n;
            }
        }
    }

    fn adopt(&mut self, found: Local) {
        self.keep_rest();
        let mine = std::mem::replace(self, Local { asked: true, ..found });
        for (c, mut b) in mine.free.into_iter().enumerate() {
            while !b.is_null() {
                // SAFETY: the blocks of this list are free, and the next one is read before it is overwritten.
                unsafe {
                    let next = *b.cast::<*mut u8>();
                    self.give(b, c);
                    b = next;
                }
            }
        }
    }
}

// SAFETY: a block of a class is always as large as its class, whoever made it: `System` is asked for the rounded size
// too. So a block from before `turn_on` can join a list afterwards. The switch is never turned off.
unsafe impl GlobalAlloc for Pool {
    #[inline]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        match class(&l) {
            None => unsafe { System.alloc(l) },
            Some(c) if !ON.load(Relaxed) => unsafe { System.alloc(layout(c)) },
            Some(c) => LOCAL.with(|p| unsafe { (*p.get()).take(c) }),
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // The system knows which large blocks are zero already.
        if class(&l).is_none() {
            return unsafe { System.alloc_zeroed(l) };
        }
        let b = unsafe { self.alloc(l) };
        if !b.is_null() {
            unsafe { b.write_bytes(0, l.size()) };
        }
        b
    }

    #[inline]
    unsafe fn dealloc(&self, b: *mut u8, l: Layout) {
        match class(&l) {
            None => unsafe { System.dealloc(b, l) },
            Some(c) if !ON.load(Relaxed) => unsafe { System.dealloc(b, layout(c)) },
            Some(c) => LOCAL.with(|p| unsafe { (*p.get()).give(b, c) }),
        }
    }

    #[inline]
    unsafe fn realloc(&self, b: *mut u8, l: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller promises that `size` fits this alignment.
        let new = unsafe { Layout::from_size_align_unchecked(size, l.align()) };
        match (class(&l), class(&new)) {
            (None, None) => unsafe { System.realloc(b, l, size) },
            (Some(a), Some(c)) if a == c => b,
            _ => unsafe {
                let out = self.alloc(new);
                // Without memory the old block stays as it is.
                if !out.is_null() {
                    std::ptr::copy_nonoverlapping(b, out, l.size().min(size));
                    self.dealloc(b, l);
                }
                out
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the same random work with the switch off, then on. Blocks carry a pattern that must survive.
    fn work(seed: u64, steps: usize, got: &mut Vec<(usize, Layout, u8)>) {
        let mut x = seed;
        let mut rnd = |n: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % n
        };
        let whole = |b: usize, l: &Layout, mark: u8| unsafe { std::slice::from_raw_parts(b as *const u8, l.size()).iter().all(|v| *v == mark) };
        for i in 0..steps {
            let mark = i as u8 | 1;
            let most = [24, 300, 5000, 40_000][rnd(4)];
            let size = 1 + rnd(most);
            match rnd(5) {
                0 | 1 => {
                    let l = Layout::from_size_align(size, 1 << rnd(8)).unwrap();
                    let zero = rnd(2) == 0;
                    let b = unsafe { if zero { Pool.alloc_zeroed(l) } else { Pool.alloc(l) } };
                    assert!(!b.is_null() && (b as usize).is_multiple_of(l.align()));
                    assert!(!zero || whole(b.expose_provenance(), &l, 0));
                    unsafe { b.write_bytes(mark, l.size()) };
                    got.push((b.expose_provenance(), l, mark));
                }
                2 if !got.is_empty() => {
                    let i = rnd(got.len());
                    let (b, l, m) = got[i];
                    let b = unsafe { Pool.realloc(std::ptr::with_exposed_provenance_mut(b), l, size) };
                    let new = Layout::from_size_align(size, l.align()).unwrap();
                    assert!((b as usize).is_multiple_of(l.align()));
                    let both = Layout::from_size_align(size.min(l.size()), 1).unwrap();
                    assert!(whole(b.expose_provenance(), &both, m));
                    unsafe { b.write_bytes(m, size) };
                    got[i] = (b.expose_provenance(), new, m);
                }
                _ if !got.is_empty() => {
                    let (b, l, m) = got.swap_remove(rnd(got.len()));
                    assert!(whole(b, &l, m));
                    unsafe { Pool.dealloc(std::ptr::with_exposed_provenance_mut(b), l) };
                }
                _ => {}
            }
        }
    }

    // One test, because the switch counts for the whole process. Tests run with the system's allocator, so only the
    // blocks made here go through the pool.
    #[test]
    fn blocks_survive_the_switch_other_threads_and_ended_threads() {
        let steps = if cfg!(miri) { 150 } else { 20_000 };
        let mut kept = vec![];
        work(1, steps, &mut kept);
        unsafe { turn_on() };
        for round in 0..if cfg!(miri) { 2 } else { 6u64 } {
            // Every thread frees and resizes blocks that others made.
            let mut parts: Vec<Vec<_>> = vec![vec![], vec![], vec![], vec![]];
            for (i, b) in kept.drain(..).enumerate() {
                parts[i % 4].push(b);
            }
            let all: Vec<_> = parts
                .into_iter()
                .enumerate()
                .map(|(t, mut mine)| {
                    std::thread::spawn(move || {
                        work(round * 10 + t as u64 + 2, steps, &mut mine);
                        leave();
                        mine
                    })
                })
                .collect();
            kept = all.into_iter().flat_map(|h| h.join().unwrap()).collect();
            let mut spans: Vec<_> = kept.iter().map(|(b, l, _)| (*b, b + l.size())).collect();
            spans.sort();
            assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0), "two blocks share memory");
        }
        // Threads that end hand their chunks on, or each round would add at least four.
        assert!(LEFT_BEHIND.lock().unwrap().iter().flatten().count() <= 4);
        for (b, l, _) in kept {
            unsafe { Pool.dealloc(std::ptr::with_exposed_provenance_mut(b), l) };
        }
    }

    #[test]
    fn sizes_map_to_blocks_that_hold_them() {
        for size in 1..=CHUNK {
            let l = Layout::from_size_align(size, 16).unwrap();
            match class(&l) {
                Some(c) => assert!(layout(c).size() >= size && (c == 0 || layout(c - 1).size() < size)),
                None => assert!(size > 16 << 10),
            }
        }
        assert!(class(&Layout::from_size_align(64, 32).unwrap()).is_none());
    }
}
