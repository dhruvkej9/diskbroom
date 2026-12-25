# Looking leaves access dates alone

The access date of a file is how diskbroom and its users see what is still in use. So nothing that only looks may change one.

```mermaid
flowchart TD
  A[open with O_NOATIME] -->|works: owner or root| R[read]
  A -->|EPERM| B[open again, read nothing yet]
  B --> C{fstatvfs of the open file}
  C -->|noatime, or nodiratime for a folder| R
  C -->|anything else| X[close it: EPERM]
  X --> D{what was it?}
  D -->|folder asked for| E[error that says what to do]
  D -->|folder inside| F[counted in unreadable]
  D -->|top of a disk| G[only the own home is scanned, disk listed in closed]
  D -->|service or cron file| H[OpenFiles::unread: nothing may be cleaned]
```

`system::quiet_open` is the only way to read folders and files that are not diskbroom's own. To open changes no date, only to read does, so the second open is harmless. A successful first open costs no extra system call. Putting an old date back with `utimensat` is no option: it changes `ctime`.

| Who | Disk | Result |
|---|---|---|
| root | any | complete |
| Owner of the folder | any | complete |
| Somebody else | `noatime` | complete, as far as the permissions allow |
| Somebody else | `relatime` (normal) or `strictatime` | that folder stays closed |

## Cleanups

Service files and cron tables say what may start later. When one is there and cannot be read, for this or another reason, `OpenFiles::holds` returns that as the reason for every path. Files that are missing, and links to nothing, count as read. A file over 1 MB counts as not read. Emptying a log still works, because no service file is asked for it, and commands such as `apt-get clean` have their own rules.

Without root, `/etc/crontab` and the like belong to somebody else, so cleaning needs sudo there. Agents use `sudo -n` by themselves when it works.

## Limits

- Programs that diskbroom starts, such as `git status` in a worktree, `docker` or `systemctl`, read their own files in their own way.
- Without root the name of the system is just "Linux", because `/etc/os-release` belongs to root.

## Tests

`strict` in `tests/e2e.py` runs as a user, as root and with a refusal injected by `strace`, and compares access, change and status dates in nanoseconds. `tests/page.sh` and a unit test in `src/tui.rs` check the notes on both screens.
