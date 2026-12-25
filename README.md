<div align="center">

<img src="ui/icon.svg" width="72" alt="">

# diskbroom

**Clean up what coding agents leave behind, on all your servers, from one small web page or your terminal.**

[Install](#install) · [What it finds](#what-it-finds) · [How it stays safe](#how-it-stays-safe) · [Compared with other tools](#compared-with-other-tools) · [Benchmarks](#benchmarks)

</div>

![The clean up page: what can go, split into safe items and items to check first](docs/img/clean.png)

Coding agents leave worktrees, transcripts, old versions, browsers and model files everywhere. Package managers and Docker add the rest. diskbroom scans your servers over SSH, names what each pile is, says if it is safe to remove, and removes what you pick.

- **Learns how you use each server.** Smart pick suggests what fits: how full the disk is, which tools are in use, what you cleaned or skipped before.
- **Web page and terminal screen** on the same data.
- **One binary, about 3.5 MB.** No database, no runtime, nothing to install on the servers you manage.
- **Any SSH login.** SSH config aliases, agents, keys, passwords, jump hosts and Tailscale SSH.
- **Light.** The service uses about 4 MB of memory. A scan runs at the lowest CPU and disk priority.
- **Works on phones, tablets and desktops**, in light and dark.

<sub>Screenshots show demo data.</sub>

## Install

Paste this on an Ubuntu machine, x86_64 or arm64:

```sh
curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | bash
```

That is all. It asks nothing, except maybe your sudo password. Then:

1. Run `diskbroom token` and copy the token.
2. Open `http://127.0.0.1:7373` and paste it. From your other devices, with Tailscale: `sudo tailscale serve --bg --https=7373 http://127.0.0.1:7373`
3. Press **Scan**. Nothing is deleted until you look at a list and confirm.

To clean other machines too, press **Add server**. Machines from your SSH config (with its `Include` files) and your tailnet are listed for one-tap adding. You can also paste an SSH config from another computer. The page connects as the user who ran the installer, so if `ssh myserver` works for that user, it works here.

**What you get**

| Default | Why | Leave it out |
|---|---|---|
| Web page on `127.0.0.1` only, with a login | Nobody else can reach it until you decide so | `--listen ADDR` |
| [Folder watcher](docs/developer_notes/incremental-scan.md) | Quick scans take well under a second, also on big servers | `--no-watcher` |
| Automatic updates to stable releases | Fixes arrive without work | `--no-auto-update` |

Options go after `| bash -s --`. `diskbroom status` shows what runs and what the last update did.

### Updates

Every 6 hours a systemd timer asks GitHub for a newer stable release. The installed program does the update itself: no script is downloaded. It checks an Ed25519 signature and the checksum, waits for a running scan or cleanup, swaps the program in one step and restarts the services. If they do not work after that, the old version comes back and the bad one is skipped. The page, the terminal screen and `diskbroom status` say what happened.

```sh
sudo diskbroom update        # now
sudo diskbroom update off    # no automatic updates, "on" brings them back
```

The page sends its own version to the servers it scans, so they need no update. [How it works](docs/developer_notes/updates-and-install.md).

**You have a version before 1.1?** Run the install command above once. It adds the watcher and automatic updates. Your servers, saved logins, token, settings and changed service files stay.

<details>
<summary>For AI agents and scripts</summary>

Needs root or passwordless sudo, systemd, curl and access to github.com. It never waits for input without a terminal, can be run again at any time, and ends with 0 only when the page answers.

```sh
curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | bash
diskbroom status                             # ends with 0 when everything installed works
curl -fsS http://127.0.0.1:7373/healthz      # {"busy":false,"version":"1.1.0"}, needs no login
```

- `diskbroom token` prints a secret. Do not run it in a log or a chat; tell the person to run it. The installer does not print it.
- Do not start a cleanup for somebody. Scans only read.
- A server that is only scanned from elsewhere: `| bash -s -- --no-web` installs watcher and updates without a page. This is optional.
- A fixed version: `| DISKBROOM_VERSION=v1.1.0 bash`. It gets no automatic updates.
- Check a download by hand: `gh attestation verify diskbroom-linux-x86_64 -R dhruvkej9/diskbroom` shows the commit and the workflow that built it.

</details>

<details>
<summary>Behind a reverse proxy, Cloudflare Tunnel, or without systemd</summary>

Any HTTPS proxy in front of `127.0.0.1:7373` works with the normal token login.

If the proxy already signs people in (Cloudflare Access, Authelia, oauth2-proxy), turn off the second login:

```sh
curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | bash -s -- --no-login --public-host disk.example.com
```

`--no-login` only starts on a loopback address and only answers for the host names you list. With Cloudflare Tunnel, also let the tunnel check the Access token:

```yaml
- hostname: disk.example.com
  service: http://127.0.0.1:7373
  originRequest:
    access: { required: true, teamName: your-team, audTag: ["your-application-aud"] }
```

Without systemd, download a binary from [Releases](https://github.com/dhruvkej9/diskbroom/releases) and run `diskbroom`. `diskbroom --help` lists the options. Such a copy does not update itself.

</details>

Uninstall, with timer and watcher; settings stay: `curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | bash -s -- --uninstall`

## In the terminal

```sh
diskbroom tui                     # on the machine it is installed on
ssh -t myserver diskbroom tui     # or over SSH
```

![The terminal screen with the smart pick for one server](docs/img/tui.png)

It shows the same servers, scans and suggestions as the web page, because both use the same local API. If the service is not running, it starts one for as long as the screen is open. 

| Mouse | Keyboard |
|---|---|
| Click tabs, servers, path parts, key hints and dialog buttons | `tab`, `1`-`6`, `[` `]` |
| Click a box to select, drag over boxes to select many, right click anywhere on a row | `space`, `shift`+arrows for a range, `ctrl+a` for the whole list |
| Click the arrow, or a selected row again, to open it | `enter`, `backspace` goes up |
| Wheel, or drag the scrollbar | arrows, `j` `k`, page keys, `ctrl+d` `ctrl+u` |
| | `/` filters the list, `o` orders folders by size or number of files, `?` lists all keys |
| | `n` adds a server, `R` takes one off the list, `ctrl+z` goes back to the shell until `fg` |

Nothing is deleted without a `y` to a question that was on screen for a moment, so a typed or pasted word cannot answer it. After a cleanup the screen says what was freed and why something stayed.

## Smart pick

Each suggestion has a score and says why it is there:

| Signal | Effect |
|---|---|
| Disk fullness | Below 70% only clear cases are selected, above 85% everything safe |
| Last use | The longer nobody opened it, the higher. Used today counts against it. When a backup or search has read a whole folder, its last change counts instead |
| No rule fits | Big folders and files that were not opened for 30 days are listed too, never preselected |
| Tools in use | Data of a tool that was idle for a month ranks higher than data of one you use daily |
| Your past cleanups | What you clean often ranks higher, what you keep leaving out ranks lower |
| Growing back | A cache that refilled within a week ranks lower, because cleaning it gains little |
| **Keep** | One click, and that path is never suggested or deleted on this server. Paths with the word `important`, `keep` or `precious` in a name are not suggested either |

It also shows how fast the disk fills and when it will be full. Everything is computed on your machine with fixed rules. No data leaves it and no AI service is involved. Items marked **Check first** are never selected for you.

## What it finds

| Group | Examples |
|---|---|
| **AI agents** | Git worktrees, chat transcripts, logs, background jobs and old versions of Claude Code, Codex, Cursor, Gemini, OpenCode, OpenClaw, Hermes, T3 Code, Copilot, Qwen, Cline, Roo, Kilo, Kimi, Grok, Kiro, Goose, Amp, OpenHands, Droid and about 30 more, build output inside agent scratch folders, Playwright and Puppeteer browsers |
| **AI models** | Hugging Face, Ollama, LM Studio, Whisper, Torch, llama.cpp |
| **Developer** | npm, pnpm, yarn, Bun, pip, uv, Go, Cargo, Gradle, Maven, NuGet caches, `node_modules`, virtual environments, `target`, `.next` and similar |
| **Containers** | Docker build cache, untagged and unused images, stopped containers, container logs. Volumes are never touched |
| **System** | Journal, rotated and oversized logs, APT cache, old kernels, old snaps, crash dumps, old temp files, trash, AppImages and installers |
| **Too many files** | Loose screenshots, scripts and logs lying in a home folder, picked by kind or age, and the folders with the most files |

The rules name the folders each tool uses on every machine, so nothing has to be set up for yours.

Charts and the folder map work for **any folder**: tap to zoom in, tap the middle to zoom out, or type a path. Opening a folder reads everything in it, however small. Both can measure size or number of files. There are also the 200 largest files, deleted files that a program still holds open, and warnings for disks that run out of space or file slots.

| Folder map | Charts | Phone |
|---|---|---|
| ![Folder map](docs/img/folders.png) | ![Charts](docs/img/charts.png) | ![Phone layout](docs/img/phone.png) |

## WSL

diskbroom works in WSL 2 with systemd turned on. Windows drives such as `/mnt/c` are not walked, not counted and refused by the cleaner, so a scan stays fast and only shows your Linux disk. The same goes for network folders (NFS, SMB, sshfs).

Linux reuses the space you free. Windows only gets it back when the virtual disk is compacted: run `wsl --shutdown`, then `compact vdisk` in `diskpart`.

## How it stays safe

- A scan only reads, and leaves even the access dates alone. Nothing is deleted until you select it and confirm.
- What has to be checked first is listed path by path, and **Delete** only works after you tick that you looked.
- **Safe** means the data comes back by itself or has no further use. Everything else is marked **Check first**.
- The server checks every item again right before deleting. Paths that no longer match their rule are refused, and so are files and folders that changed or became a symlink since the scan.
- Files and projects used by a running program, a systemd service or a cron job are left alone. If a service or cron file cannot be read, nothing is cleaned. That is why cleaning needs root or sudo.
- Folders that may belong to an installed program carry a warning.
- Agent worktrees are only offered if git shows no uncommitted changes and no commits outside a branch.
- Symlinks are never followed. Each disk is scanned on its own, and Windows and network drives not at all.
- System folders, home folders, SSH and GPG keys cannot be deleted, not even by hand.
- Each cleanup is written to the server's history with every path.

Deleting is permanent. Keep backups of what matters.

**Who can do what:** whoever can open the page can delete files on every server you added, usually as root through sudo. Keep it on localhost, your tailnet or behind a login. SSH passwords, sudo passwords and pasted keys are saved with 256-bit authenticated encryption (XChaCha20-Poly1305). The key is in `~/.config/diskbroom/key`: keep it out of backups of `~/.local/share/diskbroom`. Somebody who already runs programs as your user or root can still read both, so prefer SSH config, an agent or Tailscale SSH, which need no stored secret. [More about saved logins](docs/developer_notes/saved-logins.md).

## Compared with other tools

There are very good disk tools already. diskbroom is for one case they do not focus on: **leftovers of coding agents, on several servers, from one web page**.

| | diskbroom | [SquirrelDisk](https://github.com/adileo/squirreldisk) | [dfdu](https://github.com/jordond/dfdu) | [gdu](https://github.com/dundee/gdu) | [dua](https://github.com/Byron/dua-cli) | [ncdu](https://dev.yorhel.nl/ncdu) |
|---|---|---|---|---|---|---|
| Made for | Servers, agent leftovers | Desktops | Terminal and desktop | Terminal | Terminal | Terminal |
| Interface | Web page, terminal | Desktop app, command line | Terminal, desktop app | Terminal, local web page | Terminal | Terminal |
| Several servers in one view | Yes | One at a time, over SSH | One at a time, over SSH | No | No | No |
| Suggests what can go | Yes, with agent rules, last use and git checks | No | Yes, and you can add rules | No | Yes, build output and package folders | No |
| Opens the last scan at once | Yes | Not stated | Yes | With a saved database | From a saved file | From a saved file |
| Trash instead of deleting | **No** | Yes | Yes | Yes | Yes | No |
| Systems | Ubuntu | macOS, Windows, Linux | macOS, Windows, Linux | Linux, macOS, Windows, BSD | Linux, macOS, Windows, BSD | Linux, BSD, macOS |

<sub>From each project's own documentation, December 2026. Corrections are welcome.</sub>

**Pick another tool** for a laptop or cloud storage (SquirrelDisk), duplicate files, custom rules or "what grew since last week" (dfdu), looking inside archives (gdu), or one quick look in a terminal (gdu, dua, ncdu).

## Benchmarks

The size of a folder, files already in memory, median of 5 to 15 runs in random order. Released binary 1.0.0 on GitHub's x86-64 machine with 4 CPUs:

| ms, lower is better | 30K files in one folder | 3,000 small folders | `/usr`, 747K | 1M files | Whole disk, 2.5M | Peak memory |
|---|---:|---:|---:|---:|---:|---:|
| **diskbroom** | **20** | **30** | **663** | **568** | **1,763** | 9.4 MB |
| gdu | 83 | 48 | 1,038 | 851 | 2,673 | 46 MB |
| dua | 46 | 42 | 1,439 | 1,337 | 3,934 | 11.6 MB |
| du | 67 | 89 | 2,428 | 1,888 | 6,247 | 32 MB |
| ncdu | 61 | 89 | 2,441 | 1,991 | 6,416 | **4.2 MB** |
| dust | 77 | 79 | 2,624 | 2,266 | 6,562 | 639 MB |

All totals were checked against `du`. The lead comes from using all CPUs; the total CPU time is close to that of `du`. [ARM64, cold disks, duc, QDirStat, the cost of the watcher and every single run](docs/developer_notes/comparison.md).

Real servers in use, version 1.0.0, with the watcher and incremental mode:

| Machine | Files | Full scan | Quick scan |
|---|---:|---:|---:|
| arm64, 2 CPUs | 2.2 million | 11 to 23 s | 0.21 s, best 0.19 s |
| x86_64, 2 CPUs | 958,000 | 49 s | 0.44 to 0.62 s |

With a cold cache the disk decides: version 0.4 needed 173 s for 2.2 million files on a cloud disk.

A quick scan reuses what the last one knew about folders that did not change. The page always opens the last scan at once, in about 15 ms. When the saved data is over a day old, or when you ask for it, the scan reads everything again. A small old file that grows without its folder changing is only noticed then. The watcher, which the installer sets up, lets the kernel report changed folders and catches those files too ([details](docs/developer_notes/quick-scan-and-last-use.md)). The quick scans above ran with it and with [incremental mode](docs/developer_notes/incremental-scan.md).

The web service used 3.7 MB, of which 0.5 MB is its own data and the rest is the program file. The terminal screen used 4.2 MB and no measurable CPU time while idle.

Peak memory is that of diskbroom itself. To size old packages it asks `apt-get`, which takes about 75 MB for a moment.

**Under load:** with all 4 CPUs busy, a fixed workload finished 154,000 and 150,000 loops while scans ran nonstop, against 149,000 without them (better of two runs). The scan yields: it took 9.5 s instead of 1.2 s.

**Why Rust:** the same walk (505,000 files and folders, one thread, warm cache, best of 7) in five languages. Sources are in [`bench/`](bench).

| Language | Time | Peak memory | Binary |
|---|---:|---:|---:|
| Zig 0.17.1 | 0.50 s | 0.7 MB | 234 KB |
| C (gcc) | 0.51 s | 1.5 MB | 16 KB |
| Rust | 0.53 s | 2.0 MB | 299 KB |
| [Blood](https://github.com/anomalyco/blood) 0.0.20 | 0.54 s | 1.6 MB | 125 KB |
| C++ (`std::filesystem`) | 0.82 s | 3.8 MB | 18 KB |

The kernel does nearly all of the work, so four of the five are within 10%. Rust adds memory safety in a program that deletes files as root, and mature HTTP libraries. C and C++ link libc dynamically, which keeps their files small.

## Develop

```sh
cargo test
sudo python3 tests/e2e.py target/x86_64-unknown-linux-musl/release/diskbroom   # static build, about 10 s
cargo run -- --data /tmp/diskbroom   # then: cargo run -- token --data /tmp/diskbroom
```

[`src/rules.rs`](src/rules.rs) holds every cleanup rule. Adding one is a few lines, pull requests are welcome. [`docs/developer_notes`](docs/developer_notes/architecture.md) explains the design.

MIT license.
