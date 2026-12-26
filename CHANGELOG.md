# Changelog

## 1.1.5

- Opening a folder on a server with a saved scan takes about 10-15% less time and CPU for small folders, and a few percent less for large ones. Names are used right where the saved scan is mapped, and only the parts of `/proc` that say which files are being written are read.
- A scan without saved data needs about 0.1 to 0.25 MB less memory. Results are the same.

## 1.1.4

- A scan needs less memory in a folder with very many subfolders: 6.9 MB instead of 8.7 MB for 30,000 empty ones. Results are the same.

## 1.1.3

- Scans of folders in which new sparse files lie between ordinary ones wait less too: up to 512 files in a row share one wait. Only the files without blocks are asked again.

## 1.1.2

- Scans wait less in folders with many new sparse files or files that are just being written. Such files have no blocks yet, so each was asked about again after 0.2 ms. Now up to 64 in a row share one wait. Every file is still asked again.

## 1.1.1

- Fixed: an open file whose own name ends in " (deleted)" did not count as in use, so a cleanup did not refuse it, and a quick scan did not know that it can still grow. Linux marks deleted files the same way. The number of names a file has left now decides.
- Fixed: the same for a quick scan and a file that a program holds through a deleted name while another name is left.
- When Linux gives no answer about a file that a program holds, it stays protected, and a quick scan reads its folder again.

## 1.1.0

- **Automatic updates.** A timer installs new stable releases, also for the watcher. The installed program checks an Ed25519 signature and the checksum, waits for a running scan or cleanup, and brings the old version back when the new one does not work. `sudo diskbroom update off` stops it, `diskbroom status` shows it, and so does the page.
- **One install command without questions or options.** It sets up the page on the local address with a login, the watcher with incremental mode, and automatic updates. **From an older version, run it once.** Settings, servers, token and changed services stay. It no longer prints the token: `diskbroom token` does.
- The clean up page starts with what can go: the safe part with **Select safe**, and what to check first with **See paths**. Smart pick is shown as a part of it. The bar with the selection is always there, also at zero.
- What has to be checked first is never selected for you any more, not even after you cleaned that kind before. Its paths are open in the question, and **Delete** works only after a tick.
- Fixed: the totals counted something inside a folder that can go twice, and the list of servers counted what you always keep.
- The lists of what to clean come before the folders with many files.
- The agent for the other CPU type is checked by its signature too.
- Releases carry GitHub's build attestation.
- Fixed: a hub that still ran after its program file was replaced could not scan its own machine.

## 1.0.5

- Fixed: the watcher wrote its whole list of changes to the disk up to four times a second while anything changed, 183 MB in 65 s in a test with 30,000 changed files. It keeps them in memory now and writes once per scan. In the same test it wrote nothing, and used a third of the processor time.
- Fixed: a quick scan read the whole disk again when a program had made linked copies of old files, as `cp -al` and package managers do, even after they were deleted. It now finds the few folders that hold these files and reads only them: 1.1 s instead of 29 s on ARM64 and 1.8 s instead of 64 s on x86-64 with a cold disk cache, for 2,000 such files.
- A quick scan does not wait for Docker, APT and snap any more. It shows their last answers, says how old they are and asks again in the background. It still waits after a cleanup with one of them, and in a full scan that was asked for.
- Fixed: a folder that got so many new names that its own list grew, usually by 4 KB, could count with its old size until the next full scan.
- Every scan says whether it was quick or full, why everything was read, and how long it took from the request to the answer, with the time to connect. The page, the terminal screen and the history show it. Before, a scan that had to start over reported only its second part.
- "Scan all" goes on with the other servers when one refuses, and running scans show their time.
- A connection to a server stays open for ten minutes instead of one.
- The first scan after the update reads everything once.
- There is no release 1.0.4. A test found the fault above before it was built.

## 1.0.3

- Quick scans in incremental mode are faster: 27 ms instead of 51 ms for a million files on a quiet x86-64 machine, 10 ms instead of 15 ms for 614,000 on ARM64, and 0.21 s instead of 0.26 s on a busy server with 2.25 million files. Results are the same. Small folders beside a large one are now taken together, and open files are looked up while the saved data loads.
- A quick scan stays quick after 10,000 temporary files were made and deleted.
- The first scan after the update reads everything once.
- Includes the changes of 1.0.2.

## 1.0.2

- Looking never changes an access date now, for no user and in no folder. What cannot be read that way is not read: folders and service files of others, when diskbroom runs without root on a disk that keeps access dates. Before, such a folder counted as read, as with `ls`.
- A close look at such a folder says why it stays closed and what to do: use sudo, or open a folder of your own.
- A scan without root starts at your home when the top of the disk is closed. The page and the terminal screen say that the result is not complete, how many folders stayed closed and on which disks. They say so too when root could not read a folder.
- Cleanups stop when it is not known what services and cron jobs use, because one of their files could not be read. The reason names the file. **Without root this is now the normal case**, so a cleanup needs sudo. A version is also kept when the versions next to it could not be read.
- A service file with text that is not valid UTF-8 is no longer ignored.

## 1.0.1

- Fixed: a small file with an old date that grew while the watcher was restarted, not running, or had lost events could keep its old size for up to a day, in totals and in cleanup suggestions. The next scan now reads everything, and the one after that is quick again.
- Fixed: a close look at a folder could show the old size of such a file even while the watcher ran. It also handles files that got a second name and files written through a memory mapping.
- Fixed: a scan in normal mode between two in incremental mode could hide a change from the second. A clock that was ahead can no longer make a saved scan last for longer than a day.
- Fixed: a program that has a file mapped whose name is not valid text lost the protection of its other mapped files.
- A cleanup is refused when a newer scan exists or when somebody else kept one of its items after it was picked. A running scan goes on then. Two taps on "Delete" send one request.
- The question before a cleanup lists every path. It closes when a newer scan arrives, and what was picked by hand has to be picked again.
- Reading service files, folders of old versions and probed folders leaves their access dates alone, as the scan does already. Linux allows that to root and to the owner. For other users a folder counts as read, as with `ls`, at most once a day.
- Nothing can be marked "always keep" while a cleanup runs, because it may already be gone.
- Fixed: two scans that end in the same second no longer show the result of the first.
- Fixed: a saved link to a disk that is no longer mounted showed the folders of another disk under its path.
- Fixed: a history that a full disk cut in the middle of a letter counted as empty. A first start on a full disk no longer blocks the next one.
- Folders up to about 4,000 levels deep can be deleted. Before, it ended at about 500.
- The first scan after the update reads everything once. Other programs that use `/api/servers/{id}/clean` have to send the `rev` of the scan they saw.

## 1.0.0

Scans:

- In incremental mode a quick scan takes unchanged folders with everything in them as one, and goes only where something changed. On a server with 2.2 million files it takes 0.21 s instead of 0.46 s.
- All four threads of a scan stay busy until its end. A folder deep in the tree gets help too, and so does one folder with thousands of files.
- A close look at many folders needs a third of the memory: 4.2 MB instead of 12.3 MB for 1,000 folders of 150 files.
- Finding open files takes less time: `/proc` is read with fewer questions, and Docker, snap and APT are asked during the walk.
- Fixed: a small file that a container writes through a memory mapping could keep its old size in a quick scan until the next day.
- Fixed: a Btrfs subvolume inside an unchanged folder could be counted as part of the disk around it.
- Only a real `package.json`, `Cargo.toml` and so on marks a project, not a symlink to one.
- Suggestions of the same size are always in the same order.

Cleanups:

- Files and folders that changed or became a symlink since the scan are refused.
- What is in use is read again after a cleanup command, such as `apt-get clean`, which can run for minutes.
- A cleanup that was cut short appears in the history.
- A damaged list of kept things stops a cleanup. Before, it counted as empty.

Web page and server:

- Sign out. The open folder is part of the address, so back and reload work. Keyboard focus and typed text survive updates of the page.
- One server that does not answer no longer holds up the others, and stuck connections are closed.
- Clearer messages for refused logins, lost connections and home folders mounted `noexec`.
- A full disk or a damaged file is reported. Nothing looks saved that is not.

Terminal screen:

- A cleanup starts only after its question was on screen for a moment, so typed or pasted text cannot confirm it. Afterwards the screen says what was freed, what stayed and why.
- The terminal is as it was after signals, a crash or a lost connection. `ctrl+z` and `fg` work.
- Dialogs scroll, a form with a mistake keeps what was typed, and `R` takes a server off the list.
- Chinese and emoji names line up. Control characters and marks that turn the writing direction show as `?`.
- Moving through 2,000 rows takes 0.9 ms per key instead of 2.8 ms.

Installer:

- An update keeps the user the service runs as. It works with the curl of Ubuntu 20.04 and never runs half a download.

Watcher:

- It stops listening to a file that is written to all the time, until the next scan. A long log without a buffer is written 29% slower than without a watcher, before 135%.
- Deleting many files costs half as much extra.
- Fixed: on ext4, many files deleted and made at the same time could make it start over, and the next quick scan then compared folder dates only.

Tests: the web service and the terminal screen are used like a person does on every change to the code (`tests/e2e.py`, `tests/tui.py`). The `fuzz` workflow runs 1,600 seeds of the random change test on tmpfs, ext4 and Btrfs.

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
