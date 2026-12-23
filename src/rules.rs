//! The list of known space hogs. A path can only be cleaned "by rule" if it matches a pattern here.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    /// Delete the whole path.
    Remove,
    /// Delete what is inside, keep the directory.
    Empty,
    /// Delete only files untouched for N days.
    Older,
    /// Cut a live log file to zero bytes.
    Truncate,
    /// Run a fixed command such as `apt-get clean`.
    Command,
}

impl How {
    pub fn name(self) -> &'static str {
        match self {
            How::Remove => "remove",
            How::Empty => "empty",
            How::Older => "older",
            How::Truncate => "truncate",
            How::Command => "command",
        }
    }
}

pub struct Rule {
    pub id: &'static str,
    pub cat: &'static str,
    pub title: &'static str,
    pub why: &'static str,
    /// Safe means the data comes back by itself or has no further use.
    pub safe: bool,
    pub how: How,
    /// `~/x` is any user's home, `**/x` any depth, `*` matches inside one path component.
    pub pats: &'static [&'static str],
    /// Offer everything except the most recent sibling.
    pub keep_newest: bool,
    /// Build output of a project: one of these files must sit next to it.
    pub beside: &'static [&'static str],
    /// Ignore smaller matches.
    pub min: u64,
    pub worktree: bool,
}

const MB: u64 = 1 << 20;
const BASE: Rule = Rule {
    id: "",
    cat: "",
    title: "",
    why: "",
    safe: true,
    how: How::Empty,
    pats: &[],
    keep_newest: false,
    beside: &[],
    min: MB,
    worktree: false,
};

const NODE_LOCKS: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"];

pub static RULES: &[Rule] = &[
    // ---- AI agents ----
    Rule {
        id: "ai-worktrees", cat: "ai", title: "Agent git worktrees", safe: false, how: How::Remove, worktree: true,
        why: "Full repo copies agents made for parallel tasks. Only offered when git shows no uncommitted or unreachable work. Ignored files such as .env go too.",
        pats: &["**/.claude/worktrees/*", "**/.worktrees/*", "~/.codex/worktrees/*/*", "~/.cursor/worktrees/*/*", "~/.t3/worktrees/*/*"],
        ..BASE
    },
    Rule {
        id: "ai-sessions", cat: "ai", title: "Agent chat transcripts", safe: false, how: How::Older,
        why: "Saved conversations and undo history. Old chats can no longer be resumed or searched once removed.",
        pats: &[
            "~/.claude/projects", "~/.claude/file-history", "~/.codex/sessions", "~/.codex/archived_sessions",
            "~/.gemini/tmp", "~/.gemini/antigravity/browser_recordings", "~/.qwen/tmp", "~/.cursor/projects",
            "~/.copilot/session-state", "~/.factory/sessions", "~/.hermes/sessions", "~/.openclaw/agents/*/sessions",
            "~/.pi/agent/sessions", "~/.omp/agent/sessions", "~/.continue/sessions", "~/.local/share/amp/threads",
            "~/.local/share/goose/sessions", "~/.local/share/opencode/storage", "~/.local/share/opencode/tool-output",
        ],
        ..BASE
    },
    Rule {
        id: "ai-logs", cat: "ai", title: "Agent logs and scratch files", how: How::Older,
        why: "Debug logs, shell snapshots, pasted images and temp output that agents never read again.",
        pats: &[
            "~/.claude/debug", "~/.claude/shell-snapshots", "~/.claude/paste-cache", "~/.claude/image-cache",
            "~/.claude/telemetry", "~/.claude/statsig", "~/.codex/log", "~/.codex/tmp", "~/.codex/.tmp",
            "~/.cache/claude-cli-nodejs", "~/.local/share/opencode/log", "~/.cursor-server/data/logs",
            "~/.vscode-server/data/logs", "~/.hermes/logs", "/tmp/claude-*", "/tmp/codex-*", "/tmp/cursor-*",
        ],
        ..BASE
    },
    Rule {
        id: "ai-versions", cat: "ai", title: "Old agent and editor versions", how: How::Remove, keep_newest: true,
        why: "Auto-updates leave every past version behind. The newest one stays.",
        pats: &[
            "~/.local/share/claude/versions/*", "~/.codex/packages/standalone/releases/*", "~/.local/share/cursor-agent/versions/*",
            "~/.cursor-server/bin/linux-*/*", "~/.vscode-server/bin/*", "~/.vscode-server/cli/servers/Stable-*",
            "~/.windsurf-server/bin/*",
        ],
        ..BASE
    },
    Rule {
        id: "ai-snapshots", cat: "ai", title: "OpenCode undo snapshots", safe: false, how: How::Remove,
        why: "Hidden git copies used to undo agent edits. Removing them only disables undo for past sessions.",
        pats: &["~/.local/share/opencode/snapshot/*"],
        ..BASE
    },
    Rule {
        id: "ai-backups", cat: "ai", title: "Old agent state backups", safe: false, how: How::Remove, keep_newest: true,
        why: "Copies of an agent's memory and settings made before each update. The newest one stays.",
        pats: &["~/.hermes/state-snapshots/*"],
        ..BASE
    },
    Rule {
        id: "ai-browsers", cat: "ai", title: "Automation browsers", safe: false,
        why: "Chromium and Firefox builds for Playwright and Puppeteer. Reinstall with npx playwright install when needed.",
        pats: &["~/.cache/ms-playwright", "~/.cache/ms-playwright-go", "~/.cache/puppeteer", "~/.agent-browser/browsers"],
        ..BASE
    },
    // ---- Models ----
    Rule {
        id: "models-hf", cat: "models", title: "Hugging Face downloads", safe: false, how: How::Remove,
        why: "Models and datasets kept after download. They download again on next use.",
        pats: &["~/.cache/huggingface/hub/models--*", "~/.cache/huggingface/hub/datasets--*", "~/.cache/huggingface/hub/blobs", "~/.cache/huggingface/xet"],
        ..BASE
    },
    Rule {
        id: "models-local", cat: "models", title: "Local model stores", safe: false,
        why: "Weights for Ollama, LM Studio, Whisper, Torch and llama.cpp. Pull them again if you still use them.",
        pats: &[
            "~/.ollama/models", "/usr/share/ollama/.ollama/models", "~/.lmstudio/models", "~/.cache/lm-studio/models",
            "~/.cache/whisper", "~/.cache/torch", "~/.cache/llama.cpp",
        ],
        ..BASE
    },
    // ---- Containers ----
    Rule {
        id: "docker-builder", cat: "docker", title: "Docker build cache", how: How::Command,
        why: "Layers from past builds. The next build is slower once, nothing else changes.",
        ..BASE
    },
    Rule {
        id: "docker-dangling", cat: "docker", title: "Untagged Docker images", how: How::Command,
        why: "Leftovers of rebuilt images. No tag or container points at them.",
        ..BASE
    },
    Rule {
        id: "docker-images", cat: "docker", title: "Unused Docker images", safe: false, how: How::Command,
        why: "Every image without a container. Locally built images that were never pushed are gone for good.",
        ..BASE
    },
    Rule {
        id: "docker-containers", cat: "docker", title: "Stopped containers", safe: false, how: How::Command,
        why: "Files written inside stopped containers. Volumes are never touched.",
        ..BASE
    },
    Rule {
        id: "docker-logs", cat: "docker", title: "Container logs", safe: false, how: How::Truncate, min: 20 * MB,
        why: "Docker keeps container output forever unless log rotation is set. The file is emptied, the container keeps running.",
        pats: &["/var/lib/docker/containers/*/*-json.log"],
        ..BASE
    },
    // ---- Developer ----
    Rule {
        id: "dev-caches", cat: "dev", title: "Package manager caches",
        why: "Downloads kept by npm, pip, uv, Go, Cargo and friends. They fill again on demand.",
        pats: &[
            "~/.npm/_cacache", "~/.npm/_npx", "~/.npm/_logs", "~/.cache/yarn", "~/.yarn/berry/cache", "~/.cache/pnpm",
            "~/.bun/install/cache", "~/.cache/pip", "~/.cache/uv", "~/.cache/pypoetry/cache", "~/.cache/pypoetry/artifacts",
            "~/.cache/go-build", "~/go/pkg/mod", "~/.cargo/registry/cache", "~/.cargo/registry/src", "~/.cargo/git/checkouts",
            "~/.gradle/caches", "~/.nuget/packages", "~/.local/share/NuGet/v3-cache", "~/.cache/deno", "~/.cache/node-gyp",
            "~/.cache/electron", "~/.cache/electron-builder", "~/.cache/typescript", "~/.cache/ccache", "~/.cache/sccache",
            "~/.cache/composer", "~/.cache/pre-commit", "~/.cache/node/corepack", "~/.cache/zig",
        ],
        ..BASE
    },
    Rule {
        id: "dev-stores", cat: "dev", title: "Shared package stores", safe: false,
        why: "pnpm, Maven and Conda stores. Projects may share these files, so less space than shown can come back.",
        pats: &["~/.local/share/pnpm/store", "~/.m2/repository", "~/miniconda3/pkgs", "~/anaconda3/pkgs", "~/miniforge3/pkgs"],
        ..BASE
    },
    Rule {
        id: "dev-node-modules", cat: "dev", title: "node_modules", safe: false, how: How::Remove, beside: NODE_LOCKS,
        why: "Installed packages of projects that have a lockfile. Run your package manager's install to restore them.",
        pats: &["**/node_modules"],
        ..BASE
    },
    Rule {
        id: "dev-cargo-target", cat: "dev", title: "Rust build output", how: How::Remove, beside: &["Cargo.toml"], safe: false,
        why: "Cargo target directories. cargo build makes them again. Check that no service runs a binary from here.",
        pats: &["**/target"],
        ..BASE
    },
    Rule {
        id: "dev-venv", cat: "dev", title: "Python virtual environments", safe: false, how: How::Remove,
        beside: &["pyproject.toml", "requirements.txt", "uv.lock", "Pipfile", "setup.py"],
        why: "Can be rebuilt from the project's requirements. Packages installed by hand are lost.",
        pats: &["**/.venv", "**/venv"],
        ..BASE
    },
    Rule {
        id: "dev-build", cat: "dev", title: "Web build caches", safe: false, how: How::Remove, beside: &["package.json"],
        why: "Output of Next.js, Nuxt, Turbo and similar tools. Rebuild before you serve the project again.",
        pats: &["**/.next", "**/.nuxt", "**/.turbo", "**/.parcel-cache", "**/.svelte-kit", "**/.angular"],
        ..BASE
    },
    // ---- System ----
    Rule {
        id: "sys-apt", cat: "system", title: "APT download cache", how: How::Command,
        why: "Package files that are already installed.",
        ..BASE
    },
    Rule {
        id: "sys-autoremove", cat: "system", title: "Old kernels and unused packages", safe: false, how: How::Command,
        why: "What apt autoremove --purge would take out. The running kernel always stays.",
        ..BASE
    },
    Rule {
        id: "sys-journal", cat: "system", title: "System journal", how: How::Command,
        why: "Trims systemd logs to the latest 200 MB.",
        ..BASE
    },
    Rule {
        id: "sys-snap", cat: "system", title: "Old snap revisions", how: How::Command,
        why: "Disabled versions kept for rollback. The active version stays.",
        ..BASE
    },
    Rule {
        id: "sys-logs", cat: "system", title: "Rotated logs", how: How::Remove,
        why: "Archived log files that nothing writes to any more.",
        pats: &["/var/log/*.gz", "/var/log/*/*.gz", "/var/log/*.1", "/var/log/*/*.1", "/var/log/*.old", "/var/log/*/*.old", "/var/log/*.xz"],
        ..BASE
    },
    Rule {
        id: "sys-live-logs", cat: "system", title: "Oversized live logs", safe: false, how: How::Truncate, min: 50 * MB,
        why: "Active logs above 50 MB. The file is emptied, the service keeps writing.",
        pats: &["/var/log/syslog", "/var/log/*.log", "/var/log/*/*.log", "/var/log/btmp"],
        ..BASE
    },
    Rule {
        id: "sys-crash", cat: "system", title: "Crash dumps", how: How::Remove,
        why: "Memory dumps of crashed programs. Only useful if you plan to debug them.",
        pats: &["/var/crash/*", "/var/lib/systemd/coredump/*", "/var/lib/apport/coredump/*"],
        ..BASE
    },
    Rule {
        id: "sys-snap-cache", cat: "system", title: "Snap download cache",
        why: "Copies of snaps that are already installed.",
        pats: &["/var/lib/snapd/cache"],
        ..BASE
    },
    Rule {
        id: "sys-trash", cat: "system", title: "Desktop trash", safe: false,
        why: "Files someone already moved to the trash.",
        pats: &["~/.local/share/Trash"],
        ..BASE
    },
    Rule {
        id: "sys-browser-cache", cat: "system", title: "Browser and thumbnail caches",
        why: "Web pages and previews cached by desktop programs.",
        pats: &["~/.cache/google-chrome", "~/.cache/chromium", "~/.cache/mozilla", "~/.cache/BraveSoftware", "~/.cache/thumbnails"],
        ..BASE
    },
    Rule {
        id: "sys-tmp", cat: "system", title: "Old temp files", safe: false, how: How::Older,
        why: "Files in /tmp and /var/tmp that nothing changed for a while. People also park backups there, so look first.",
        pats: &["/tmp/*", "/var/tmp/*"],
        ..BASE
    },
];

pub fn find(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.id == id)
}

/// `*` wildcard match for one path component.
fn glob(pat: &str, s: &str) -> bool {
    let Some((head, rest)) = pat.split_once('*') else { return pat == s };
    let Some(mut s) = s.strip_prefix(head) else { return false };
    if !rest.contains('*') {
        return s.ends_with(rest);
    }
    loop {
        if glob(rest, s) {
            return true;
        }
        let mut c = s.chars();
        if c.next().is_none() {
            return false;
        }
        s = c.as_str();
    }
}

/// Compares from the last component backwards, so most paths fail on the first step.
fn tail_match(pat: &str, path: &str) -> Option<usize> {
    let mut end = path.len();
    for p in pat.rsplit('/') {
        let start = path[..end].rfind('/')?;
        if !glob(p, &path[start + 1..end]) {
            return None;
        }
        end = start;
    }
    Some(end)
}

const WORKTREE_DIRS: &[&str] = &["/.claude/worktrees/", "/.worktrees/", "/.codex/worktrees/", "/.cursor/worktrees/", "/.t3/worktrees/"];

pub struct Matcher {
    pub homes: Vec<String>,
}

impl Matcher {
    /// Homes of root and of people (uid 1000 and up), from /etc/passwd.
    pub fn load() -> Self {
        let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        let mut homes: Vec<String> = passwd
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                let uid: u32 = f.get(2)?.parse().ok()?;
                let home = std::fs::canonicalize(f.get(5)?).ok()?;
                let own = uid == 0 || (1000..65534).contains(&uid);
                (own && home.components().count() > 1).then(|| home.to_str().map(String::from))?
            })
            .collect();
        homes.sort();
        homes.dedup();
        Matcher { homes }
    }

    fn pat_matches(&self, pat: &str, path: &str) -> bool {
        if let Some(p) = pat.strip_prefix("~/") {
            tail_match(p, path).is_some_and(|end| self.homes.iter().any(|h| *h == path[..end]))
        } else if let Some(p) = pat.strip_prefix("**/") {
            tail_match(p, path).is_some()
        } else {
            tail_match(&pat[1..], path) == Some(0)
        }
    }

    /// Project output is only trusted in places where people keep projects, not in installed apps.
    fn in_project_area(&self, path: &str) -> bool {
        let Some(root) = self.homes.iter().map(String::as_str).chain(["/srv", "/var/www"]).find(|h| {
            path.strip_prefix(*h).is_some_and(|r| r.starts_with('/'))
        }) else {
            return false;
        };
        let mut rel = &path[root.len()..];
        for w in WORKTREE_DIRS {
            if let Some(i) = rel.find(w) {
                rel = &rel[i + w.len() - 1..];
            }
        }
        let parent = rel.rsplit_once('/').map_or("", |x| x.0);
        !parent.contains("/.")
    }

    pub fn check(&self, rule: &Rule, path: &Path) -> bool {
        let Some(s) = path.to_str() else { return false };
        rule.pats.iter().any(|p| self.pat_matches(p, s))
            && !(rule.id == "sys-tmp" && s.contains("/systemd-private-"))
            && (rule.beside.is_empty()
                || self.in_project_area(s)
                    && path.parent().is_some_and(|d| rule.beside.iter().any(|b| d.join(b).is_file())))
    }

    pub fn find(&self, path: &Path) -> Option<&'static Rule> {
        RULES.iter().find(|r| self.check(r, path))
    }
}

const SYSTEM: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/run", "/sbin", "/snap", "/sys", "/usr",
    "/var/lib/apt", "/var/lib/containerd", "/var/lib/docker", "/var/lib/dpkg", "/var/lib/mysql", "/var/lib/postgresql",
    "/var/lib/snapd", "/var/lib/systemd",
];
const ROOTS: &[&str] = &[
    "/", "/home", "/root", "/opt", "/srv", "/mnt", "/media", "/tmp", "/var", "/var/cache", "/var/lib", "/var/log", "/var/tmp",
    "/var/www", "/var/spool",
];

/// Why a hand-picked path must not be deleted, or None if it may be.
pub fn protected(path: &Path, homes: &[String]) -> Option<&'static str> {
    let clean: PathBuf = path.components().collect();
    if !path.is_absolute() || clean.as_os_str() != path.as_os_str() || path.components().any(|c| c.as_os_str() == "..") {
        return Some("not a plain absolute path");
    }
    if SYSTEM.iter().any(|s| path.starts_with(s)) || SYSTEM.iter().any(|s| Path::new(s).starts_with(path)) {
        return Some("the system needs this path");
    }
    if ROOTS.iter().any(|s| path == Path::new(s)) {
        return Some("this top-level folder is protected");
    }
    for h in homes.iter().map(Path::new) {
        if h.starts_with(path) || [".config", ".local", ".local/share", ".cache"].iter().any(|d| path == h.join(d)) {
            return Some("this holds a user's whole setup");
        }
        if [".ssh", ".gnupg"].iter().any(|d| path.starts_with(h.join(d))) {
            return Some("this holds login keys");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> Matcher {
        Matcher { homes: vec!["/home/u".into(), "/root".into()] }
    }
    fn id(p: &str) -> Option<&'static str> {
        m().find(Path::new(p)).map(|r| r.id)
    }

    #[test]
    fn patterns_hit_only_what_they_name() {
        assert_eq!(id("/home/u/.claude/projects"), Some("ai-sessions"));
        assert_eq!(id("/root/.cache/pip"), Some("dev-caches"));
        assert_eq!(id("/srv/x/.cache/pip"), None);
        assert_eq!(id("/home/u/work/.cache/pip"), None);
        assert_eq!(id("/home/u/a/b/.claude/worktrees/fix"), Some("ai-worktrees"));
        assert_eq!(id("/tmp/claude-1000"), Some("ai-logs"));
        assert_eq!(id("/tmp/other"), Some("sys-tmp"));
        assert!(!find("sys-tmp").unwrap().safe, "a temp folder can hold somebody's backup");
        assert_eq!(id("/tmp/systemd-private-abc"), None);
        assert_eq!(id("/data/tmp/other"), None);
        assert_eq!(id("/var/log/nginx/access.log.2.gz"), Some("sys-logs"));
        assert_eq!(id("/usr/lib/node_modules"), None);
        assert!(glob("a*c*e", "abcde") && !glob("a*c*e", "abcd"));
    }

    #[test]
    fn app_internals_are_not_projects() {
        assert!(m().in_project_area("/home/u/work/app/node_modules"));
        assert!(m().in_project_area("/home/u/app/.claude/worktrees/x/node_modules"));
        assert!(!m().in_project_area("/home/u/.vscode-server/extensions/x/node_modules"));
        assert!(!m().in_project_area("/usr/lib/app/node_modules"));
    }

    #[test]
    fn protects_system_and_homes() {
        let h = m().homes;
        for p in ["/", "/etc/passwd", "/usr", "/home", "/home/u", "/home/u/.ssh/id", "/var", "/var/lib/docker/x", "/home/u/../v/a", "rel/x", "/home/u/x/", "/home/u/.config"] {
            assert!(protected(Path::new(p), &h).is_some(), "{p}");
        }
        for p in ["/home/u/video.mkv", "/opt/app/old", "/var/www/site/dump.sql"] {
            assert!(protected(Path::new(p), &h).is_none(), "{p}");
        }
    }
}
