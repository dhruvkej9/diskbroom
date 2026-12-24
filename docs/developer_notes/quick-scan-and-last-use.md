# Quick scans, last use and the close look

## Quick scan

```mermaid
flowchart TD
  A[Scan starts] --> B{Full scan in the last 24 h?}
  B -- no --> F[Read every folder]
  B -- yes --> Q[Walk the folders]
  Q --> C{Folder in the cache with the same inode, mtime and ctime?}
  C -- yes --> D[Take its totals, visit only its subfolders]
  C -- no --> E[Read its files]
  D --> W[Write the new cache]
  E --> W
  F --> W
```

| Point | Value |
|---|---|
| File | `/var/cache/diskbroom/folders`, or `~/.cache/diskbroom/folders` without root |
| Kept per folder | Direct files only: count, bytes, ages, kinds, last use, subfolder names. About 40 bytes |
| Which folders | "Quiet" ones: every file below 1 MB, one hard link, untouched for 2 days |
| Damaged or old file | Ignored, the scan reads everything |

Large files are never remembered, so growing logs and databases are always measured. A small old file that grows in place is missed until the next full scan, at most a day later. **Full scan** asks for one at once.

## Last use

Linux notes when a file is opened (`relatime`, at most once a day). That is better than the change time: a program that runs daily may not have changed for months.

| Case | What counts |
|---|---|
| Normal | The later of open and change time, shown as "used" |
| Disk mounted with `noatime` | Change time, shown as "changed" |
| Inside `.git` | Change time, because `git status` reads those files |
| 90% of the files unchanged for a month were opened in the last 7 days (at least 20 files) | Change time. A backup or a search read them, a program opens only some |

## What is in use

`OpenFiles` collects open files, loaded libraries, working folders and absolute paths on command lines from `/proc`. It adds the paths named in systemd units and cron tables, because those programs may not run at the moment.

## Close look at one folder

`POST /api/servers/{id}/folder {"path": "/var/log"}` runs `agent folder`. It lists every item in the folder and one level below, with ages, kinds and the largest files. It uses the cache of the last scan for everything deeper.

- The path travels as JSON on standard input, never on the command line.
- It must be a real folder on a real disk: no symlinks, no `..`, no `/proc`, no Windows or network drive.
- The hub runs one look at a time. The page waits 200 ms and drops the request when somebody moves on.
