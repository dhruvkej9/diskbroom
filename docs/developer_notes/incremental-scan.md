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

## Where a change could hide

| Case | What catches it |
|---|---|
| A program holds a file open and writes | The kernel reports each write; files open for writing are also read from `/proc` |
| `truncate` by name, never opened | The watcher listens for `FAN_MODIFY` |
| Memory-mapped writes | Shared writable maps in `/proc/*/maps` |
| File changed through its other hard link | The event names the file itself, so folders with its other names are read again |
| Second name made, used and deleted between two scans | The event has no folder. The scan must meet the file, or it reads everything |
| Moved file with several names | The event names the moved file (`FAN_REPORT_TARGET_FID`) |
| Written through a name that is gone | The watcher checks that the file is where the event says |
| Writes in containers | Files in the upper folders of overlay mounts are always asked about |
| Events lost, or over 250,000 changes | New session: the scan compares dates |
| Watcher restarted or not running | The session does not match: the scan compares dates |
| A change while the watcher answers a scan | It takes the question first and reads the events after |
| Damaged cache file | Each record has a check. A bad record is read from the disk, a bad header means a full scan |
| Disk unmounted, mounted, or swapped for another | New session: the scan compares dates (see below) |

Known limit: opening a file only to read it is not reported, so the "used" date of a small file can be up to a day old, until the next full scan. Quick scans always had this limit for older files.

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
  S->>S: compare the dates of all folders
```

A disk can be changed on another computer and come back. The new session makes the next scan compare folder dates instead of trusting the list of changes. An `umount` in the very moment of a lookup can still say "busy". Trying again helps.

## Proof

`random_changes_keep_a_trusted_quick_walk_exact` runs a real watcher on a real disk. Each round makes up to 30 random changes (create, grow, truncate, move, link, delete, chmod, date changes, folder moves, writes to open files), then compares an incremental walk with a walk of everything: totals, ages, kinds, largest files, tree and dates. Every tenth round damages 20 random bytes of the cache first.

```sh
cargo test --release --no-run
sudo DISKBROOM_FUZZ_DIR=/mnt/test DISKBROOM_FUZZ_ROUNDS=300 DISKBROOM_FUZZ_SEED=1 target/release/.../diskbroom-... --ignored random_changes
```

Result: 6 seeds, each on tmpfs and ext4, 3,600 rounds and 54,980 random changes: no difference. In 91% to 93% of the rounds nothing had to fall back. The rest were the damaged caches and changes that the scan could not place, which it noticed.

It found five faults while this was built: a stale record after a change through another name, a name that came and went between two scans, writes through a deleted name, moves of a file with several names, and a watcher that answered a scan before it read the newest events. The last one was in earlier versions too.

## Cost

ARM server, 2.2 million files, 280,000 folders, warm:

| | Wall p50 | Best | CPU | Memory |
|---|---|---|---|---|
| v0.5.1 quick scan | 1.64 s | 1.30 s | 1.74 s | 40 MB |
| This version, incremental off | 1.78 s | 1.29 s | 1.79 s | 45 MB |
| Incremental on | 1.16 s | 0.69 s | 0.90 s | 54 MB |

21 scans each, taking turns on a busy server, so the best time and the CPU time say more than the median. Questions to the disk fall from 600,000 to 15,000. The rest is the walk over 280,000 cached folders and about 0.2 s to find open files in `/proc`. The cache file grows from 29 MB to 44 MB.

A watcher for incremental mode also hears of every single write (`FAN_MODIFY`), and that is not free. `bench/suite/writes.c`, 100 bytes per write:

| Watcher | One write | Make, write and delete a file |
|---|---|---|
| None | 0.63 us | 111 us |
| Without incremental mode | 0.61 us | 117 us |
| With incremental mode | 2.58 us | 65 to 120 us (noise) |

So the watcher asks for these events only when incremental mode is on as it starts. Restart it after turning the mode on or off. A scan does not trust single files when its watcher runs without them.
