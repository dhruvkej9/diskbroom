# Updates and installation

## Who updates what

| Part | Updated by |
|---|---|
| Web page, terminal screen, watcher on a machine with an installation | `diskbroom-update.timer` on that machine |
| Agent on a server that the page scans | The page: it copies its own program there, named by its hash, whenever another version is asked for |
| Agent for the other CPU type | The page fetches the file of its own version from GitHub, with the same checks as an update |

A page and a watcher of different versions can meet when a server has its own watcher. The scan then falls back to reading more when it cannot use the saved data, see [incremental-scan.md](incremental-scan.md).

## One update

```mermaid
flowchart TD
  T[Timer, every 6 h with up to 2 h of chance] --> L{Lock free?}
  L -->|no| E[End, next time]
  L -->|yes| P{Did the last run stop<br/>right after the swap?}
  P -->|yes| H
  P -->|no| V{Newer release, not one<br/>that failed here before?}
  V -->|no| E
  V -->|yes| D[Download list, signature and program<br/>beside the old one]
  D --> C{Signed, about this version,<br/>checksum right, starts?}
  C -->|no| X[Delete it, say why]
  C -->|yes| W[Wait up to 30 min for scans and cleanups]
  W --> S[Note what is about to happen,<br/>keep the old program, rename the new one over it]
  S --> R[Restart the services that were running]
  R --> H{Services steady, and the page<br/>answers with the new version?}
  H -->|yes| O[Delete the old program]
  H -->|no| B[Old program back, restart, skip this version]
```

- "Latest" on GitHub leaves out drafts and pre-releases, and only names like `v1.2.3` count. A version that is not higher than the installed one is never installed.
- A job is a process `agent scan` or `agent clean` on this machine, also one that another machine started, or any job of the page (`busy` in `/healthz`).
- A service that was stopped before stays stopped.
- `/var/lib/diskbroom/update.json` holds the last result. Everybody can read it.
- The update service can only write to `/usr/local/bin` and `/var/lib/diskbroom`.

## What is trusted

The release job writes `RELEASE`: the version, the commit, the run, and the checksums. It signs this file with an Ed25519 key.

| Attack | What stops it |
|---|---|
| Changed file on GitHub or on the way | Checksum in the signed list |
| Changed list | Signature. The public key is in the program and in `install.sh` |
| Old signed release under a new name | The version is inside the signed list |
| Changed install script in the repository | Updates never run it |
| Stolen push access to a branch | The key is a secret of the `release` environment, which only version tags can use |

Limits:

- Whoever can push a version tag can publish a signed release. The signature proves that the release job made it, not that somebody read it.
- The first installation trusts GitHub and HTTPS for the script itself. The script checks the signature if the machine has OpenSSL 3 (Ubuntu 22.04 and later), else only the checksum.
- There is one key. If it gets lost, a release with a new key has to be installed by hand once.
- The check after an update sees that services run and answer. It does not see a wrong result of a scan.
- Rolling back needs settings that the older version can read. A release that changes their format must keep that in mind.

`gh attestation verify` checks a second, independent proof, made by GitHub for the same files.

## The installer

| Found on the machine | What it does |
|---|---|
| Nothing | Page on 127.0.0.1:7373 with login, watcher, incremental mode, timer |
| A page service | Leaves the unit as it is, unless an option for it is given |
| Watcher or timer that somebody turned off | Stays off |
| An older version | Adds what is missing. Settings are not touched |
| A running cleanup | Ends without a change |
| A kernel without what the watcher needs | Removes the watcher again and says so |

## Tests

`tests/install.sh` runs on both architectures in CI, on a machine that is thrown away: clean and repeated installation, upgrade from 1.0.5, the timer's service, a running cleanup, changed program, changed list, old release under a new name, missing signature, older release, a release that does not work, a power cut after the swap, no network, and removal. It uses the program that gets released, with another version number and a test key written over the real ones.
