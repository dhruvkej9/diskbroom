# Changelog

## 0.8.0

- A disk can be unmounted while the watcher runs. The watcher notices disks that come, go or are swapped, and the next scan compares folder dates again.
- The watcher works in small batches and uses between a half and a seventh of the processor time it did, depending on the work. In incremental mode a small write now costs programs half as much extra. Numbers for databases, builds and logs: `docs/developer_notes/comparison.md`.
- Quick scans find open files with several threads, and keep the saved folder data as it is when little changed.
- Folders with many subfolders use all helper threads, up to 4, instead of 2.
- An unchanged answer of the web service is recognised before the file is read, not after.
- Folders by number of files: the folder that takes the most space is always pointed out when it is not the first.
- The watcher stops with an error when the system has no random numbers. Before, it could reuse a session number.
- Tests: a real watcher with disks that come and go, lost events, restarts, damaged caches and programs that write, on every change to the code. A test that did not run counts as failed.
- `bench/suite/compete.py` replaces `compete.sh`: random order, totals checked against `du`, failures and missing tools reported. The `bench` workflow runs it on GitHub's machines, with the released binary.

## 0.7.2

- Folders: the page starts with sizes each time. It used to remember "Number of files", where a folder with a few very large files is almost invisible.
- Folders by number of files also show the size, and point out the folder that takes the most space.
- `bench/suite/compete.sh` compares diskbroom with du, dust, dua, gdu, ncdu, duc and QDirStat.

## 0.7.1

- Quick scans use 17% less processor time in incremental mode: mount points and paths in use are looked up by their bytes, not part by part.

## 0.7.0

- Saved SSH passwords, key passphrases, sudo passwords and private keys are encrypted with XChaCha20-Poly1305 and a random 256-bit key in `~/.config/diskbroom/key`. Existing logins are converted at the first start. Details and limits: `docs/developer_notes/saved-logins.md`.
- A private key is handed to `ssh` through a file in memory and never written to disk.
- An SSH connection stays open for a minute after use, so the next request does not sign in again: 0.02 s instead of 0.4 s between two test servers. Traffic is compressed.
- Scan results, history and suggestions the browser already has are not sent again.
- The hub stops with an error when it cannot read its server list. Before, it started with an empty one.
- Going back to an older version: enter saved passwords and keys again there.

## 0.6.0

- Incremental scans, off by default: with the watcher running, a quick scan also takes unchanged small files from the cache. On a server with 2.2 million files this halves its processor time. `sudo touch /var/cache/diskbroom/incremental` turns it on. How it works and how it was tested: `docs/developer_notes/incremental-scan.md`.
- The watcher answers a scan only after it has read all changes from before the question. A change in the last instant could be missed.
- The saved folder data has checks. Damaged records are read again from the disk.
- The watcher needs Linux 5.17. On older kernels quick scans compare folder dates, as they do without it.

## 0.5.1

- Cleanup rules are found by the names in a path. Before, every folder was tried against all rules that end in a wildcard, which took half the processor time of a quick scan.

## 0.5.0

- A close look at a folder keeps only the entries it can show, instead of one entry per file. A folder of 30,000 files now takes 2.3 MB instead of 10.2 MB.
- Among entries with the same number of files, the larger ones are shown, and equal entries are ordered by name, so the same folder always gives the same list.
- Scans get small memory blocks from per-thread pools. musl's allocator let only one thread in at a time. A close look at 300 folders of 100 files takes 32 ms instead of 66 ms, a quick scan of the OCI test server 1.6 s instead of 2.6 s.
- Progress and size-per-kind counters are kept per thread.
- `bench/suite`: benchmark and comparison scripts.

## 0.4.2

- Old versions and backups, where the newest stays, are dated by their last change. A text search that opened files in every version made them all look used a moment ago.
- Scans open folders with `O_NOATIME`, so they no longer change access dates of folders they own or, as root, of any folder.
- A tool is no longer called unused because its files did not change for a month, when only change dates are known.
