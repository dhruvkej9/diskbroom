# Incremental scan

A quick scan already skips folders that did not change, but it still asks the disk about every "live" file: files of 1 MB and more, files with several names, and files written to in the last 2 days. On a developer machine that is most of the work: 600,000 questions on the ARM test server.

Incremental mode takes small live files from the cache too, when the watcher can vouch for them.

install.sh turns it on together with the watcher. The program alone leaves it **off**. The switch is a file next to the cache (`DISKBROOM_INCREMENTAL=1` or `=0` overrides it):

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
  F -->|no| I{Does the cache name the folders<br/>that hold the missing files?}
  I -->|yes, at most twice| J[Mark these folders as changed<br/>and walk again]
  J --> F
  I -->|no| H[Read everything]
```

Some changes come without a folder: the kernel reports a file that got or lost a name, but not where its other names are. A program that makes a linked copy of a tree and deletes it again (`cp -al`, package managers) leaves thousands of such files in folders that look unchanged. Each folder record therefore lists the numbers of its small files, about two bytes each. When a file was not met, `Old::holders` in `src/cache.rs` finds its folder there, and the scan reads that folder and no other. The second walk is checked like the first. Its result is saved, so the next scan starts clean.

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

### Small folders beside a large one

A folder with a file of 1 MB, or with a cleanup suggestion somewhere below, is never taken as a whole. It often has many small subfolders beside the one that matters. They share one more record: their totals together, and the names of the subfolders that are not in it. The scan adds the totals and visits only the others.

```mermaid
flowchart LR
  P[Folder] --> S["One record:<br/>all small subfolders"]
  P --> L[Subfolder with a large file]
  P --> R[Subfolder with a suggestion]
  P --> H[Subfolder with files that have several names]
```

It counts only under the conditions for a whole folder: nothing below the folder changed, in none of its subfolders. A change anywhere below means that each subfolder is looked at on its own. Subfolders with files that have several names stay out, because the name that is met first gets the size, and the shared record would change the order.

## Where a change could hide

| Case | What catches it |
|---|---|
| A program holds a file open and writes | The kernel reports each write; files open for writing are also read from `/proc` |
| An open file is really named `x (deleted)`, or its name was deleted and another is left | `/proc` shows both like a deleted file. Only one with no names left (`st_nlink` 0) is taken as gone |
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
- ext4 reports too few blocks, often 0, for a new file in the instant in which it writes it to the disk. `du` sees the same. A scan asks a second time when a new file seems to have no blocks (up to 512 consecutive regular files share one wait of 0.2 ms, and only recent candidates with zero blocks are checked again), which leaves very little of this. What is left lasts until the file changes or the next full scan.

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

The result names the reason, and the page, the terminal screen and the history show it:

| Reason | When |
|---|---|
| it was asked for | `agent scan full` |
| there was no saved scan to start from | First scan, a damaged file, or a new version of the format |
| the last full scan was more than a day ago | Once a day |
| the clock was set back | The saved scan is from the future |
| the watcher is not running | It ran during the last scan |
| the watcher started after the last scan | Nobody followed the changes in between |
| the watcher started again, or lost changes | Another session: restart, other disks, a full event queue, more than 250,000 changes |
| the watcher did not answer | Three tries of half a second each |
| a changed file was not found in the folders that changed | Neither the walk nor the cache knows where it lies |

The time shown runs from the request to the answer, on the clock of the hub: connecting, every walk and all waiting. The part that the server did not need itself is named when it is over a second.

## What the watcher writes

Changes stay in memory. The list goes to the disk in two cases only:

```mermaid
sequenceDiagram
  participant K as Kernel
  participant W as Watcher
  participant D as watch.state
  participant S as Scan
  K->>W: changes, all day
  Note over W: kept in memory, at most 250,000
  S->>W: connects to watch.sock
  W->>K: reads what is still queued
  W->>D: new file, renamed over the old one
  W-->>S: ok
  S->>D: reads the list
  K->>W: events were lost, or a disk came or went
  W->>D: a new, empty session at once
```

| Question | Answer |
|---|---|
| A scan that gets no answer | Does not use the list. It reads everything |
| The watcher crashes or is killed | Its lock is gone, so its list counts for nothing. The next watcher starts a new session |
| The list cannot be written | The watcher ends without an answer |
| It cannot listen for questions | It does not start |
| A change during the answer | Gets the next number, so the next scan sees it |
| Agents from 1.0.1 on with this watcher, and this agent with an older watcher | Work, because they use the list only after the answer |
| Agents up to 1.0.0 with this watcher | If the watcher needs over half a second to answer, they go on with an old list. Update both together |
| Why not in `/run`, in memory | Other versions look for the file here, and one small file per scan does not matter |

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

The `fuzz` workflow runs it with 1,600 seeds of 150 rounds: 400 each on tmpfs, ext4 and Btrfs (x86-64) and on ext4 (ARM64). In 1.0.3 no quick walk differed from the walk of everything.

It found seven faults while this was built: a stale record after a change through another name, a name that came and went between two scans, writes through a deleted name, moves of a file with several names, a watcher that answered a scan before it read the newest events, a file that stayed unheard after a scan because the watcher stopped listening to it a moment before, and a session that ended for no reason when ext4 gave the number of a deleted file to a new one.

`tests/watcher.sh` covers what random changes cannot: unmounting, swapped disks, lost events, a watcher that is killed, small old files that grow while no watcher runs, folders moved into a rule and out of one, a file cut or grown through a handle opened before the scan, damaged caches and a program that writes during the scan. It uses two small disk images in a view of the system of its own. Both tests run on every change to the code, on x86-64 and ARM64, and count as failed when they did not run.

## Cost

ARM server, 2.2 million files, 280,000 folders, warm, incremental mode on, 12 scans each, taking turns:

| | Best | Median | CPU, median |
|---|---|---|---|
| 0.7.2 | 0.50 s | 0.58 s | 0.76 s |
| 0.8.0 | 0.37 s | 0.46 s | 0.68 s |
| 1.0.0 | 0.20 s | 0.21 s | 0.36 s |

The same server on 2026-12-25, busier and with 2.25 million files, 16 pairs in random order:

| | Best | Median | 95th percentile | CPU, median | Peak memory |
|---|---|---|---|---|---|
| 1.0.2 | 0.248 s | 0.259 s | 0.439 s | 0.39 s | 71.4 MB |
| 1.0.3 | 0.202 s | 0.213 s | 0.364 s | 0.33 s | 63.8 MB |

These times include `sudo` and the start of the program, about 15 ms. The scan itself has a median of 0.198 s. 1.0.3 was faster in all 16 pairs, with the same files and bytes.

### Where the time goes

One quick scan of 0.20 s in 1.0.3:

| Step | Time |
|---|---|
| Load rules, mounts and the cache, ask the watcher, and at the same time find files that programs have open (`/proc`) | 89 ms |
| Mark the folders above every change | 1 ms |
| Go through what is left, 34,000 of 280,000 folders, and ask about 11,000 large files | 95 ms |
| Ask the watcher whether all changed files were met | 15 ms |
| Write the cache | 0 ms with fewer than 2,000 changes, else about 30 ms |
| Build the suggestions | 3 ms |

Programs that ask Docker, snap and APT run next to the walk. Reading `/proc/PID/maps` is most of the second step. The newer `PROCMAP_QUERY` call was tried twice and saved nothing worth it.

| Change in 1.0.3 | Effect |
|---|---|
| One record for small folders beside a large one | 75,000 visited folders become 34,000, about 40 ms |
| Entries of the watcher's list that an earlier scan saw are skipped while loading | about 8 ms and 6 MB after a day with 88,000 changes |
| Open files are found while the cache loads and the watcher answers | about 7 ms |
| Deleted temporary files are looked up in a set | 0.7 ms instead of 27 ms with 10,000 of them, nothing otherwise |

Tried, measured and left out: buffers made only when needed, one path buffer for all subfolders, and handing out subfolders in fours. None was faster than chance on both processors. Two threads instead of four need 18% less processor time on x86-64, where two virtual cores share a real one, but take 40% to 60% longer.

A quick scan and a full one agree on all totals and on what is protected. When folders in different suggestions share files under several names, such as Python environments made by `uv`, the size goes to the folder that is met first, and with several threads that can change from scan to scan. `du` counts such files once too, for the first folder.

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

### What 1.0.5 changed

GitHub runners with 4 processors, 1.0.3 against 1.0.5, medians:

| | x86-64, 1.0.3 | x86-64, 1.0.5 | ARM64, 1.0.3 | ARM64, 1.0.5 |
|---|---|---|---|---|
| Quick scan, nothing special | 22.8 ms | 24.2 ms | 9.2 ms | 9.3 ms |
| Quick scan, answers of Docker and APT over 5 minutes old | 445 ms | 55 ms | 493 ms | 22 ms |
| 2,000 old files got a second name and lost it, warm | 1,476 ms | 382 ms | 365 ms | 160 ms |
| The same with a cold disk cache | 64.4 s | 1.8 s | 29.4 s | 1.1 s |
| Watcher, written in 65 s with 30,000 changes in the list | 183 MB | 0 | 183 MB | 0 |
| Watcher, processor time in these 65 s | 690 ms | 200 ms | 560 ms | 145 ms |
| Watcher, memory (RSS) | 3.8 MB | 3.9 MB | 3.6 MB | 3.7 MB |
| Watcher, time to answer a scan | 2.3 ms | 2.4 ms | 1.9 ms | 2.3 ms |

A scan makes the watcher write its list once, 0.7 MB in this test. The numbers of the small files make the saved scan 2% larger, 56.2 MB instead of 54.9 MB for 2.2 million files.

Two servers in use, "Scan all" pressed 20 times, from the request to the answer: 0.27 s in the middle on both, 0.53 s and 0.41 s at the 95th percentile. The scan alone took 0.23 s and 0.17 s.

More threads were tried for full scans with a cold disk cache on ARM64: 4, 8, 16 and 32 all took 32 s, because the disk allows only so many reads, and with a warm cache 16 took 25% longer than 4. It stays at 4.
