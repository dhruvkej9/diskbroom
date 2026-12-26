# Close look: bounded lists and the scan allocator

Two changes make `agent folder` (the close look at one folder) and `agent scan` cheaper:

1. **Bounded lists.** A close look shows at most 300 entries per folder (40 one level down). The scan used to make a node for every file and sort them all at the end. Now each folder keeps only the entries that can still be shown.
2. **Scan allocator.** Release builds are static musl binaries. musl's `malloc` lets one thread in at a time and gives memory back to the kernel often, so the second scan thread mostly waited. Scans now get memory from small per-thread pools.

## Bounded lists

```mermaid
flowchart LR
  F[file or folder found] --> W{wants it?}
  W -- no --> X[dropped, no memory taken]
  W -- yes --> P[push to list]
  P --> T{list holds 2 x limit?}
  T -- yes --> S[select the best limit, keep the rest only if 1 MB or more]
  T -- no --> F
  S --> F
```

| Rule | Value |
|---|---|
| Kept per folder | the `limit` entries with the most files, plus every entry from 1 MB on |
| Shown | the `2 x limit` largest of those, largest first |
| Equal number of files | entries under 1 MB first (the larger ones are shown anyway), then the larger one, then the name |
| Equal size | by name, so the same folder always gives the same list |
| Memory per folder | at most `2 x limit` entries in the list and `3 x limit` in the 1 MB list |

The old code picked among entries with the same number of files in whatever order the sort left them, and two threads could change that order. A copy of the old code with the tie rule above gives byte-for-byte the same output as the new code on the test folders and on `/usr/bin`, `/usr/share`, `/usr/lib`, `/etc`, `/opt`, `/var/lib`, `/var/log` and two home folders (`bench/suite/same.py`). The unit test `a_bounded_list_equals_sorting_everything` compares 400 random lists with many equal entries against a full sort.

A normal scan has no limit, so its output does not change. Only a scan of everything writes the quick-scan cache, so a close look no longer keeps the names of live files.

Progress counters and the size per kind are now kept per thread and added up every 4,096 files, instead of four atomic additions per folder.

## Scan allocator (`src/pool.rs`)

```mermaid
flowchart TD
  A[alloc] --> C{16 B to 16 KB and alignment up to 16?}
  C -- no --> SYS[musl malloc]
  C -- yes --> ON{pool turned on?}
  ON -- no --> RS[musl malloc, size rounded up to the class]
  ON -- yes --> FL{free block of this class on this thread?}
  FL -- yes --> R[take it]
  FL -- no --> LB{blocks left by an ended thread?}
  LB -- yes --> AD[adopt them]
  LB -- no --> CH[cut from a 64 KB chunk]
```

| Question | Answer |
|---|---|
| Who uses it | only `agent scan` and `agent folder`, which end within seconds. The hub, the TUI, `agent watch` and `agent clean` use plain musl `malloc`, rounded up to the block class |
| When it turns on | first thing in those two commands, before any other thread starts (`unsafe fn turn_on`) |
| Alignment | blocks are 16 B to 16 KB, powers of two, cut from 16-aligned chunks, so each is aligned to 16. Anything that asks for more alignment or more than 16 KB goes to musl |
| Blocks made before it turned on | musl was asked for the rounded size, so such a block is as large as its class and can join a free list later |
| `realloc` | same class: same block. Other class: new block, copy, free the old one. If no memory is left, the old block stays valid and null is returned |
| `alloc_zeroed` | large blocks: musl, which knows zeroed pages. Small blocks: cleared by hand |
| Freed by another thread | goes to that thread's list. The block changes owner, which is fine because a block belongs to nobody while it is free |
| A thread ends | it hands its lists and the rest of its chunk to `LEFT_BEHIND` (16 slots). The next thread that runs out takes them, so ended helper threads do not keep chunks to themselves |
| Thread-local storage | `const` and without a destructor, so using it never allocates and works until the thread is gone |
| Out of memory | a failed chunk returns null and Rust's normal out-of-memory handling takes over |
| Memory given back | small blocks never go back to the kernel. That is the reason only short scan processes may turn it on |

Checks: `blocks_survive_the_switch_other_threads_and_ended_threads` runs 20,000 random allocations, frees, reallocs and zeroed allocations before and after the switch on 4 threads for 6 rounds, with blocks freed and resized by other threads than the ones that made them. It checks contents, alignment, that no two live blocks overlap, and that ended threads hand their memory on. The same test passed under Miri with 4 random schedules (`-Zmiri-many-seeds=0..4`, permissive provenance). The leak check is off there, because the pool never gives small blocks back by design.

## A look with saved data

`scan::folder` never writes the cache, so it needs only part of what a scan reads:

| Part | What it does |
|---|---|
| `cache::FolderRef` | checks a record like `Folder` does (checksum, then every field), but hands out names from the mapped file without copying them |
| `OpenFiles::writing_dirs` | reads only writable shared maps and files open for writing. Services, cron jobs and command lines matter for a cleanup, not for a look |
| `DirtySet::active_session` | reads the header of `watch.state`, not the whole list |
| `Best::wants` | turns a file from 1 MB on away without taking memory when it cannot be among the largest any more |

Both decoders must accept and refuse the same records: `folder_ref_matches_folder_decode_and_rejects_damage`.

## Measurements

OCI (arm64, 2 CPUs, warm cache), `bench/suite/folder.sh`, 41 runs per entry, two rounds, median in ms and peak memory of the process:

| Folder | v0.4.2 | bounded lists only | allocator only | both |
|---|---|---|---|---|
| flat, 30,000 files | 65 ms, 10.2 MB | 53-56 ms, 2.3 MB | 62-66 ms, 10.4 MB | **51.5 ms, 2.3 MB** |
| wide, 300 x 100 files | 66 ms, 8.1 MB | 49-73 ms, 4.1 MB | 33 ms, 8.7 MB | **32-35 ms, 5.1 MB** |
| nested, 300 levels | 63-99 ms, 3.1 MB | 60-62 ms, 3.4 MB | 54 ms, 3.5 MB | **52-56 ms, 3.5 MB** |
| many, 3,000 x 10 files | 86-90 ms, 10.3 MB | 89-96 ms, 4.5 MB | 48 ms, 10.1 MB | **44 ms, 5.6 MB** |
| CPU time, many | 140 ms | 95 ms | 82 ms | **77 ms** |

Whole OCI disk (2.16 million files), `agent scan`:

| Scan | v0.4.2 | v0.5.0 |
|---|---|---|
| full, warm | 7.6 s, CPU 9.5 s | 7.3 s, CPU 8.7 s |
| quick, with the watcher | 2.6 s, CPU 3.2 s | 1.6 s, CPU 2.7 s |

Nested got 0.4 MB larger: the allocator rounds blocks up to powers of two.

The kernel's share sets the floor. Asking the kernel about 30,000 files in one folder takes about 43 ms on this machine (`bench/suite/micro.c`), so the flat case cannot get much below 45 ms with `fstatat`.
