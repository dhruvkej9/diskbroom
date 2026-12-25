# Quick scans, last use and the close look

## Quick scan

```mermaid
flowchart TD
  A[Scan starts] --> B{Full scan in the last 24 h?}
  B -- no --> F[Read every folder]
  B -- yes --> Q[Walk the folders]
  Q --> C{Folder in the cache and unchanged?}
  C -- yes --> D[Take its totals, read its live files, visit subfolders]
  C -- no --> E[Read its files]
  D --> W[Write the new cache]
  E --> W
  F --> W
```

| Point | Value |
|---|---|
| File | `/var/cache/diskbroom/folders`, or `~/.cache/diskbroom/folders` without root |
| Kept per folder | Direct files only: count, bytes, ages, kinds, last use, subfolder list. Live files are left out of the totals and kept by name |
| Which folders | Every folder that did not change in the last 2 seconds |
| Live files | 1 MB or more, more than one hard link, or written to in the last 2 days. Every scan asks the disk for their size |
| Damaged or old file | Ignored, the scan reads everything |
| Command probes | `docker`, `apt`, `journal`, `snap` results are cached in `probes.json` for 5 minutes on quick scans and cleared after every cleanup |

A program can keep a log or database open and write to it for days. Its folder does not change, and the watcher hears nothing until the file is closed, or nothing at all when it lies in a container layer. That is why live files are always measured.

Two things wait for the next full scan, at most a day later. **Full scan** asks for one at once and also refreshes all command probes.

- A small file, not written to for 2 days, that grows in place. The watcher catches it once the file is closed.
- A small old file that gets a second hard link counts twice.

## The watcher

`sudo diskbroom agent watch` is optional. It asks the kernel (fanotify) which folders change, so a quick scan reads only those and does not even check the dates of the others. A hub that runs as root with this machine in its list starts it by itself.

```mermaid
flowchart LR
  K[Kernel events] --> W[Watcher]
  W -->|on-demand flush via watch.sock, or every 250 ms| S[(watch.state)]
  W -->|holds a lock while it lives| L[(watch.lock)]
  S --> Q[Quick scan]
  L --> Q
```

| Case | What the quick scan does |
|---|---|
| Watcher runs, folder not in the list | Takes it from the cache |
| Folder in the list | Reads all of it again |
| There never was a watcher | Compares dates |
| The watcher ended or does not answer | Reads everything |
| Watcher started again, events lost or over 250,000 changed folders | New session. The next scan reads everything |
| Disk the watcher does not cover | Compares dates |

- It needs root and Linux 5.17 or newer. Only one can run per machine.
- Before reading `watch.state`, a quick scan asks the watcher to flush pending kernel events synchronously over `watch.sock` (~1 ms), falling back to a 0.6 s wait only if an older watcher without `watch.sock` is running.
- Better run it as its own service than run a hub that faces the internet as root.

A scan can also trust the watcher for single files: see [incremental-scan.md](incremental-scan.md).

## Last use

Linux notes when a file is opened (`relatime`, at most once a day). That is better than the change time: a program that runs daily may not have changed for months.

| Case | What counts |
|---|---|
| Normal | The later of open and change time, shown as "used" |
| Disk mounted with `noatime` | Change time, shown as "changed" |
| Inside `.git` | Change time, because `git status` reads those files |
| 90% of the files unchanged for a month were opened in the last 7 days (at least 20 files) | Change time. A backup or a search read them, a program opens only some |
| Folders of old versions and backups, where the newest stays | Change time. A text search opens a part of every version. A version that is itself a file still counts by its open date |

A scan opens folders with `O_NOATIME`, so it leaves their access dates alone. Without root this works only for the user's own folders. Folders of others then get a new access date, as with `ls`, at most once a day: to skip them would leave nothing to scan, because `/` itself belongs to root. Service files are read the same way (`system::quiet`). Those dates never count as use, only the dates of files do.

## What is in use

`OpenFiles` collects open files, loaded libraries, working folders and absolute paths on command lines from `/proc`. It adds the paths named in systemd units and cron tables, because those programs may not run at the moment.

## Close look at one folder

`POST /api/servers/{id}/folder {"path": "/var/log"}` runs `agent folder`. It lists every item in the folder and one level below, with ages, kinds and the largest files. It uses the cache of the last scan for everything deeper.

- The path travels as JSON on standard input, never on the command line.
- It must be a real folder on a real disk: no symlinks, no `..`, no `/proc`, no Windows or network drive.
- The hub runs one look at a time. The page waits 200 ms and drops the request when somebody moves on.
