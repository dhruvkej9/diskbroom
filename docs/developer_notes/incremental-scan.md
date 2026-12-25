# Incremental scan

A quick scan already skips folders that did not change, but it still asks the disk about every "live" file: files of 1 MB and more, files with several names, and files written to in the last 2 days. On a developer machine that is most of the work: 600,000 questions on the ARM test server.

Incremental mode takes small live files from the cache too, when the watcher can vouch for them.

It is **off by default**. Turn it on for a machine with a file next to the cache (`DISKBROOM_INCREMENTAL=1` or `=0` overrides it):

```sh
sudo touch /var/cache/diskbroom/incremental
sudo systemctl restart diskbroom-watch   # or however the watcher runs
```

The next full scan stores what incremental scans need, so the gain starts after it.

It needs the watcher (`sudo diskbroom agent watch`), root and Linux 5.17. Without them the scan works as before.

## How it decides

```mermaid
flowchart TD
  A[Folder] --> B{Changed since the last scan,<br/>or a program writes to a file in it?}
  B -->|yes| R[Read it again]
  B -->|no| C{Damaged record, or a live file in it<br/>changed under another name?}
  C -->|yes| R
  C -->|no| D[Take folder and small live files from the cache]
  D --> E[Ask the disk about files of 1 MB and more]
  R --> F{All changed files met,<br/>under all their names?}
  E --> F
  F -->|yes| G[Done]
  F -->|no| H[Read everything]
```

Every save of the watcher has a number, and every change carries the number of its save. The cache keeps the number it was made at, so the next scan looks only at later changes.

## Whole folders at once

Most of a disk does not change between two scans. For a folder with subfolders the cache also holds one record for everything below it, made during the last scan that wrote the cache. When nothing below can have changed, the scan takes that record and does not look at the subfolders.

```mermaid
flowchart TD
  A[Folder] --> B{Changed itself, or anything below it?}
  B -->|yes| W[Go through it, subfolder by subfolder]
  B -->|no| C{Leads to a mount point, a container's upper folder<br/>or a file open for writing?}
  C -->|yes| W
  C -->|no| D{Same path, same rules, same home folders,<br/>nothing inside large enough for the list?}
  D -->|no| W
  D -->|yes| E[Take the record for all of it]
```

| Question | Answer |
|---|---|
| How does the scan know that nothing below changed? | Each saved folder knows its parent. Before the walk, the scan goes up from every changed folder and marks all folders on the way |
| A moved folder | The kernel reports the moved folder itself, and both folders around it |
| Files of 1 MB and more | They are asked about in every scan, so a folder with one is never taken as a whole. The folders beside it are |
| Ages ("not used for 30 days") | Saved as they were, as in the records of single folders. They can lag by a day at most, because everything is read anew once a day |
| Files with several names | The record lists them, up to 4,096. Which name counts is decided anew in every scan. If one of them changed, the folder is gone through |
| Cleanup rules | A folder in which a rule matches is not taken as a whole. Records made with other rules or other home folders do not count |
| Btrfs subvolumes | A subfolder on another device is always asked about |
| Damaged records | Every record has a check. When a damaged one lies on the way up from a change, no record of a whole folder is used |

## Where a change could hide

| Case | What catches it |
|---|---|
| A program holds a file open and writes | The kernel reports each write; files open for writing are also read from `/proc` |
| `truncate` by name, never opened | The watcher listens for `FAN_MODIFY` |
| Memory-mapped writes | Shared writable maps in `/proc/*/maps`. The folder is looked up through `/proc/PID/root`, because a container knows it under another path |
| A project file such as `Cargo.toml` that is a symlink, and its target comes or goes | Only real files mark a project |
| File changed through its other hard link | The event names the file itself, so folders with its other names are read again |
| Second name made, used and deleted between two scans | The event has no folder. The scan must meet the file, or it reads everything |
| Moved file with several names | The event names the moved file (`FAN_REPORT_TARGET_FID`) |
| Written through a name that is gone | The watcher checks that the file is where the event says |
| Writes in containers | Files in the upper folders of overlay mounts are always asked about |
| Events lost, or over 250,000 changes | New session: the next scan reads everything |
| Watcher restarted, not running or without an answer | The session does not match or cannot be trusted: the next scan reads everything |
| A close look at one folder | Follows the same rules, also for files with several names and mapped files |
| A scan in normal mode in between | It does not look at every change, so the next scan in incremental mode does |
| The clock was ahead during a scan | A saved scan with a date in the future is not used |
| A change while the watcher answers a scan | It takes the question first and reads the events after |
| Damaged cache file | Each record has a check. A bad record is read from the disk, a bad header means a full scan |
| Disk unmounted, mounted, or swapped for another | New session: the next scan reads everything (see below) |

Known limits:

- Opening a file only to read it is not reported, so the "used" date of a small file can be up to a day old, until the next full scan. Quick scans always had this limit for older files.
- On a machine that never ran a watcher, and on a disk that the watcher cannot cover, a scan compares dates. It misses a small file with an older date that grew in place, until the file changes again or the next full scan, at most a day.
- ext4 reports too few blocks, often 0, for a new file in the instant in which it writes it to the disk. `du` sees the same. A scan asks a second time when a new file seems to have no blocks, which leaves very little of this. What is left lasts until the file changes or the next full scan.

## When the watcher lost track

```mermaid
flowchart TD
  A[Saved scan, less than a day old] --> B{Same watcher session as now, and it answered?}
  B -->|yes| C[Quick scan: only what changed]
  B -->|no| D{Did a watcher run then, or does one run now?}
  D -->|yes| E[Read everything, save it under the new session]
  D -->|no| F[Compare dates]
  E --> C
```

Only one scan pays for it: the next one is quick again. The rule is in `Known::load` in `src/scan.rs`.

## Disks that come and go

A watch on a disk does not keep it busy, but an open folder on it does. So the watcher opens a disk only for the moment in which it looks up the folders of a batch of changes, and lets go right after. `umount` works while the watcher runs.

```mermaid
sequenceDiagram
  participant K as Kernel
  participant W as Watcher
  participant S as Quick scan
  K->>W: the list of mounts changed
  W->>W: other disks, or a lost watch?
  W->>W: start a new session, watch the disks that are there now
  S->>W: anything changed since session A?
  W-->>S: this is session B
  S->>S: read everything
```

A disk can be changed on another computer and come back. The new session makes the next scan read everything. Dates of folders are not enough: a file that grew in place leaves them as they were. An `umount` in the very moment of a lookup can still say "busy". Trying again helps.

## Proof

`random_changes_keep_a_trusted_quick_walk_exact` runs a real watcher on a real disk. Each round makes up to 30 random changes (create, grow, truncate, move, link, delete, chmod, date changes, folder moves, writes to open files), then compares an incremental walk with a walk of everything: totals, ages, kinds, largest files, tree and dates. Every tenth round damages 20 random bytes of the cache first.

```sh
cargo test --release --no-run
sudo DISKBROOM_FUZZ_DIR=/mnt/test DISKBROOM_FUZZ_ROUNDS=300 DISKBROOM_FUZZ_SEED=1 target/release/.../diskbroom-... --ignored random_changes
```

The `fuzz` workflow runs it with 1,600 seeds of 150 rounds: 400 each on tmpfs, ext4 and Btrfs (x86-64) and on ext4 (ARM64). In 1.0.0 no quick walk differed from the walk of everything.

It found seven faults while this was built: a stale record after a change through another name, a name that came and went between two scans, writes through a deleted name, moves of a file with several names, a watcher that answered a scan before it read the newest events, a file that stayed unheard after a scan because the watcher stopped listening to it a moment before, and a session that ended for no reason when ext4 gave the number of a deleted file to a new one.

`tests/watcher.sh` covers what random changes cannot: unmounting, swapped disks, lost events, a watcher that is killed, small old files that grow while no watcher runs, damaged caches and a program that writes during the scan. It uses two small disk images in a view of the system of its own. Both tests run on every change to the code, on x86-64 and ARM64, and count as failed when they did not run.

## Cost

ARM server, 2.2 million files, 280,000 folders, warm, incremental mode on, 12 scans each, taking turns:

| | Best | Median | CPU, median |
|---|---|---|---|
| 0.7.2 | 0.50 s | 0.58 s | 0.76 s |
| 0.8.0 | 0.37 s | 0.46 s | 0.68 s |
| 1.0.0 | 0.20 s | 0.21 s | 0.36 s |

### Where the time goes

One quick scan of 0.20 s:

| Step | Time |
|---|---|
| Load rules, mounts and the cache, ask the watcher | 4 ms |
| Find files that programs have open (`/proc`) | 72 ms |
| Mark the folders above every change | 1 ms |
| Go through what is left, ask about 15,000 large files | 125 ms |
| Write the cache | 0 ms with fewer than 2,000 changes, else about 30 ms |
| Build the suggestions | 2 ms |

Programs that ask Docker, snap and APT run next to the walk. Reading `/proc/PID/maps` is most of the second step. The newer `PROCMAP_QUERY` call was tried and saved 4 ms of 63.

### Where the memory goes

| Peak of a quick scan, MB | 0.7.2 | 0.8.0 | 1.0.0 |
|---|---|---|---|
| Resident (RSS) | 54.1 | 50.2 | 61.7 |
| of that, the cache file, shown directly from the disk cache | 44.4 | 43.6 | 54.2 |
| of that, own memory | 9.8 | 6.0 | 7.8 |

The cache file is read in place, not copied. The kernel can drop those pages at any time without writing anything, so only the last row takes memory from other programs. A full scan has no such file, which is why it looks smaller.

### What programs pay

A watcher for incremental mode also hears of every single write (`FAN_MODIFY`). It reads events in batches, 20 ms apart. `bench/suite/writes.c`, 100 bytes per write, on a fresh ext4 image:

| Watcher | One write | Make, write and delete a file |
|---|---|---|
| None | 0.57 us | 19.4 us |
| 0.7.2, normal | 0.60 us | 49.3 us |
| 0.7.2, incremental | 2.20 us | 36.8 us |
| 0.8.0, normal | 0.61 us | 25.5 us |
| 0.8.0, incremental | 1.21 us | 25.3 us |

The watcher used about a seventh of the processor time in this test. Whole programs, such as a database or a compiler: [comparison](comparison.md#what-the-watcher-costs).

The watcher asks for single writes only when incremental mode is on as it starts. Restart it after turning the mode on or off. A scan does not trust single files when its watcher runs without them.
