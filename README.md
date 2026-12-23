<div align="center">

<img src="ui/icon.svg" width="72" alt="">

# diskbroom

**See what fills your servers' disks, then clean it from one small web page.**

[Install](#install) · [What it finds](#what-it-finds) · [How it stays safe](#how-it-stays-safe) · [Benchmarks](#benchmarks)

</div>

![The clean up page: 46.6 GB can go, split into safe items and items to check first](docs/img/clean.png)

Coding agents leave worktrees, transcripts, old versions, browsers and model files everywhere. Package managers and Docker add the rest. diskbroom scans your servers over SSH, names what each pile is, says if it is safe to remove, and removes what you pick.

- **One binary, about 1.5 MB.** No database, no runtime, nothing to install on the servers you manage.
- **Any SSH login.** SSH config aliases, agents, keys, passwords, jump hosts and Tailscale SSH.
- **Light.** The service uses about 2 MB of memory. A scan runs at the lowest CPU and disk priority.
- **Works on phones, tablets and desktops**, in light and dark.

<sub>Screenshots show demo data.</sub>

## Install

On Ubuntu, x86_64 or arm64:

```sh
curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | sh
```

The installer checks the download, starts a systemd service on `127.0.0.1:7373` and prints your access token. Run it again to update.

Open it from your other devices with Tailscale:

```sh
sudo tailscale serve --bg --https=7373 http://127.0.0.1:7373
```

Then press **Add server**. Machines from your tailnet and SSH config are listed for one-click adding. The page connects as the user who ran the installer, so if `ssh myserver` works for that user, it works here.

<details>
<summary>Behind a reverse proxy, Cloudflare Tunnel, or without systemd</summary>

Any HTTPS proxy in front of `127.0.0.1:7373` works with the normal token login.

If the proxy already signs people in (Cloudflare Access, Authelia, oauth2-proxy), turn off the second login:

```sh
curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | sh -s -- --no-login --public-host disk.example.com
```

`--no-login` only starts on a loopback address and only answers for the host names you list. With Cloudflare Tunnel, also let the tunnel check the Access token:

```yaml
- hostname: disk.example.com
  service: http://127.0.0.1:7373
  originRequest:
    access: { required: true, teamName: your-team, audTag: ["your-application-aud"] }
```

Without systemd, download a binary from [Releases](https://github.com/dhruvkej9/diskbroom/releases) and run `diskbroom`. `diskbroom --help` lists the options.

Uninstall: `curl -fsSL https://raw.githubusercontent.com/dhruvkej9/diskbroom/main/install.sh | sh -s -- --uninstall`

</details>

## What it finds

| Group | Examples |
|---|---|
| **AI agents** | Git worktrees, chat transcripts and debug logs of Claude Code, Codex, Cursor, Gemini, OpenCode, Copilot, Hermes and others, old agent and editor versions, Playwright and Puppeteer browsers |
| **AI models** | Hugging Face, Ollama, LM Studio, Whisper, Torch, llama.cpp |
| **Developer** | npm, pnpm, yarn, Bun, pip, uv, Go, Cargo, Gradle, Maven, NuGet caches, `node_modules`, virtual environments, `target`, `.next` and similar |
| **Containers** | Docker build cache, untagged and unused images, stopped containers, container logs. Volumes are never touched |
| **System** | Journal, rotated and oversized logs, APT cache, old kernels, old snaps, crash dumps, old temp files, trash |

It also shows a folder map colored by age, the 200 largest files, big folders nobody touched for 90 days, deleted files that a program still holds open, and warnings for disks that run out of space or file slots.

| Folder map | Charts | Phone |
|---|---|---|
| ![Folder map colored by age](docs/img/folders.png) | ![Charts](docs/img/charts.png) | ![Phone layout](docs/img/phone.png) |

## How it stays safe

- A scan only reads. Nothing is deleted until you select it and confirm.
- **Safe** means the data comes back by itself or has no further use. Everything else is marked **Check first**.
- The server checks every item again right before deleting. Paths that no longer match their rule are refused.
- Files and projects used by a running program are left alone.
- Agent worktrees are only offered if git shows no uncommitted changes and no commits outside a branch.
- Symlinks are never followed and other mounted disks are never entered.
- System folders, home folders, SSH and GPG keys cannot be deleted, not even by hand.
- Each cleanup is written to the server's history with every path.

Deleting is permanent. Keep backups of what matters.

**Who can do what:** whoever can open the page can delete files on every server you added, usually as root through sudo. Keep it on localhost, your tailnet or behind a login. SSH passwords and pasted keys are stored unencrypted in `~/.local/share/diskbroom`, readable only by your user. Prefer SSH config, an agent or Tailscale SSH, which need no stored secret.

## Benchmarks

Real scans, every file on the machine, cold cache on cloud disks:

| Machine | Files | Time | CPU time | Peak memory |
|---|---:|---:|---:|---:|
| arm64, 2 CPUs, 207 GB disk | 2,161,340 | 173 s | 39 s | about 10 MB |
| x86_64, 2 CPUs, 61 GB disk | 1,066,546 | 82 s | not measured | about 6 MB |
| x86_64, 4 CPUs, warm cache | 718,653 | 1.2 s | 1.8 s | 7.3 MB |

The web service itself used 1.8 MB before and after 3,000 requests, which it answered in 0.25 s.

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
cargo run -- --data /tmp/diskbroom   # then: cargo run -- token --data /tmp/diskbroom
```

[`src/rules.rs`](src/rules.rs) holds every cleanup rule. Adding one is a few lines, pull requests are welcome. [`docs/developer_notes`](docs/developer_notes/architecture.md) explains the design.

MIT license.
