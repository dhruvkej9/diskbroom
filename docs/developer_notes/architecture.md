# Architecture

One Rust binary plays two roles: the **hub** (web page and API) and the **agent** (scan and clean on a server).

```mermaid
flowchart LR
  B[Browser] -->|HTTPS, waits on /api/events| H[Hub]
  T[diskbroom tui] -->|same API over loopback| H
  H -->|sh| L[Agent on this machine]
  H -->|system ssh| A[Agent on a server]
  H --- D[(~/.local/share/diskbroom)]
  G[GitHub release] -.->|agent for the other CPU type| H
```

## Files

| File | Job |
|---|---|
| `src/main.rs` | Command line, picks the role |
| `src/hub.rs` | HTTP API, login, server list, job state |
| `src/remote.rs` | Builds the `ssh` command, copies the agent, explains errors |
| `src/vault.rs` | Encrypts saved passwords and private keys |
| `src/update.rs` | Updates of the installed program, `diskbroom status` |
| `src/smart.rs` | Suggestions, growth and forecast |
| `src/tui.rs` | Terminal screen |
| `src/scan.rs` | Walks the disks and builds the result |
| `src/cache.rs` | Remembers quiet folders, so the next scan is quick |
| `src/watch.rs` | Notes which folders change, so a quick scan can skip the rest |
| `src/ids.rs` | Fast sets of file numbers, and which name of a file counts |
| `src/pool.rs` | Memory for short scans, by thread |
| `src/rules.rs` | All cleanup rules and the protected paths |
| `src/clean.rs` | Deletes, with every check done again |
| `src/system.rs` | Mounts, open files, Docker, apt, snap, git |
| `ui/` | Plain HTML, CSS and JavaScript, compiled into the binary |

## A scan

```mermaid
sequenceDiagram
  participant H as Hub
  participant S as Server
  H->>S: ssh: run ~/.cache/diskbroom/<sha256>
  alt agent missing
    S-->>H: exit 97 and CPU type
    H->>S: copy the matching binary, retry
  end
  S-->>H: progress lines (JSON)
  S-->>H: one result line (JSON)
  H->>H: save the result, keep a small summary in memory
```

- The agent file name is its SHA-256, so a new version replaces the old one by itself.
- Two to four threads, by the number of CPUs, `SCHED_IDLE`, idle I/O class.
- Memory stays low because files are only added to totals. Folders below 0.01% of the used space (at least 1 MB) with fewer than 3,000 files are folded into "Smaller items".
- The folder tree in the result ends at level 48, because JSON readers stop at 128 nested levels. Deeper folders still count in the totals.
- The age of a file is the later of its modify and change time. Unpacked archives keep modify times from years ago.
- Hard links count once. Mount points are skipped before they are touched, each disk is walked on its own. Windows drives in WSL (9p, drvfs, virtiofs) and network folders are not in the list of disks at all.

## A cleanup

| Kind | What happens |
|---|---|
| `Remove` | The path goes |
| `Empty` | The content goes, the folder stays |
| `Older` | Files untouched for 7, 30 or 90 days go, open files stay |
| `Truncate` | A live log is cut to zero bytes |
| `Command` | A fixed command runs, such as `apt-get clean` |

The browser sends only a rule name, a path and a number of days. The agent decides what the rule does. It opens each parent folder step by step with `O_NOFOLLOW` and deletes relative to that open folder, so swapping a folder for a symlink cannot redirect a cleanup.

Refused as well: a path that is itself a symlink, one that is not written plainly (`..`, `//`), and, for `Remove`, a file or folder that changed after the scan it was picked from. The hub adds the time of that scan to each item. For a folder, only a change of its own list of names or permissions counts, not one deeper inside.

While a cleanup runs, the hub writes each finished item to `scans/<id>.cleaning`. When it was stopped in between, the next start moves these to the history.

A new scan starts after each cleanup, so the page always shows measured numbers.

## Login

| Mode | Check |
|---|---|
| Default | Random 128-bit token, then an `HttpOnly`, `SameSite=Strict` cookie |
| `--no-login` | Loopback address only, `Host` must be listed with `--public-host` |

A connection on which nothing moves for 150 seconds is closed. An empty token file is replaced by a new token, a damaged server list or list of kept things stops the hub or the cleanup instead of counting as empty.

Both modes need the `X-Diskbroom` header on every change, which other websites cannot send.

## Known limits

- Saved logins are encrypted, but the hub can open them by itself, so its own user and root can too. See [saved logins](saved-logins.md).
- File names that are not valid UTF-8 are shown but cannot be cleaned by hand.
- Each rule lists its 300 largest matches, loose home files 2,000.
- See [quick scans and last use](quick-scan-and-last-use.md) for the limits of both.
