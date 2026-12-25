//! Suggestions that fit one server: how full it is, which tools are in use there, and what its owner cleaned or
//! skipped before. Plain rules with a reason for each point, so every suggestion can explain itself.

use crate::rules;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

const DAY: u64 = 86400;
const MIN_PICK: u64 = 10 << 20;
const MAX_PICKS: usize = 60;
const LARGE: u64 = 500 << 20;
/// Limits for things no rule knows.
const MIN_UNKNOWN: u64 = 50 << 20;
const MAX_UNKNOWN: usize = 25;
/// Points below the limit at which something is still worth showing, but not selected.
const MAYBE: i32 = 25;

#[derive(Deserialize)]
pub struct Scan {
    pub time: u64,
    /// True when the times also count opening a file, not only changing it.
    #[serde(default)]
    pub tracks_use: bool,
    pub disks: Vec<Disk>,
    pub groups: Vec<Group>,
    #[serde(default)]
    trees: Vec<Node>,
}
/// A folder or large file, as the scan writes it.
#[derive(Deserialize)]
struct Node {
    n: String,
    s: u64,
    #[serde(default)]
    m: i64,
    #[serde(default)]
    u: i64,
    c: Option<Vec<Node>>,
}
#[derive(Deserialize)]
pub struct Disk {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
}
#[derive(Deserialize)]
pub struct Group {
    pub id: String,
    pub cat: String,
    pub title: String,
    #[serde(default)]
    pub why: String,
    pub safe: bool,
    pub items: Vec<Item>,
}
#[derive(Deserialize)]
pub struct Item {
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub last: i64,
    pub older: Option<[u64; 3]>,
    pub blocked: Option<String>,
    pub note: Option<String>,
    /// Access dates say nothing here, so `last` is the last change.
    #[serde(default)]
    pub swept: bool,
}

#[derive(Serialize, Debug)]
pub struct Pick {
    pub rule: String,
    pub cat: String,
    pub title: String,
    pub safe: bool,
    pub path: String,
    pub days: u64,
    pub size: u64,
    pub score: i32,
    /// Selected from the start.
    pub on: bool,
    pub reasons: Vec<String>,
}

#[derive(Serialize)]
pub struct Tool {
    name: &'static str,
    size: u64,
    last: i64,
    /// active, quiet, idle, or empty when nothing tells
    state: &'static str,
}

#[derive(Serialize)]
pub struct Growth {
    rule: String,
    title: String,
    per_day: u64,
    size: u64,
}

#[derive(Serialize)]
pub struct Plan {
    pub full: u64,
    /// calm, watch or urgent
    pub level: &'static str,
    pub total: u64,
    pub picks: Vec<Pick>,
    pub tools: Vec<Tool>,
    pub growing: Vec<Growth>,
    /// Used space per day, from the scans since the last cleanup.
    pub per_day: Option<i64>,
    pub full_in_days: Option<u64>,
    pub cleanups: usize,
    pub keep: Vec<String>,
}

/// Which tool a path belongs to. The first match wins.
const TOOLS: &[(&str, &str)] = &[
    ("/.claude", "Claude Code"),
    ("/share/claude", "Claude Code"),
    ("/claude-cli", "Claude Code"),
    ("/tmp/claude-", "Claude Code"),
    ("codex", "Codex"),
    ("opencode", "OpenCode"),
    ("cursor", "Cursor"),
    ("/.gemini", "Gemini CLI"),
    ("/.hermes", "Hermes"),
    ("/.openclaw", "OpenClaw"),
    ("/.t3/", "T3 Code"),
    ("/t3code", "T3 Code"),
    ("/.copilot", "Copilot"),
    ("/.qwen", "Qwen Code"),
    ("/.kimi", "Kimi"),
    ("/.grok", "Grok"),
    ("/.kiro", "Kiro"),
    ("/.factory", "Factory Droid"),
    ("/.openhands", "OpenHands"),
    ("roo-cline", "Roo Code"),
    ("kilo-code", "Kilo Code"),
    ("claude-dev", "Cline"),
    ("/.cline", "Cline"),
    ("/goose", "Goose"),
    ("vscode", "VS Code"),
    ("huggingface", "Hugging Face"),
    ("ollama", "Ollama"),
    ("playwright", "Playwright"),
    ("puppeteer", "Puppeteer"),
    ("/.cargo", "Rust"),
    ("/target", "Rust"),
    ("/go/", "Go"),
    ("go-build", "Go"),
    ("/uv", "Python"),
    ("/pip", "Python"),
    ("venv", "Python"),
    ("conda", "Python"),
    ("node_modules", "Node.js"),
    ("npm", "Node.js"),
    ("yarn", "Node.js"),
    ("/.bun", "Node.js"),
    ("/.next", "Node.js"),
];

fn tool(rule: &str, path: &str) -> Option<&'static str> {
    if rule.starts_with("docker-") {
        return Some("Docker");
    }
    // Only the end of a path names the tool: a project folder may be called anything.
    let tail = path.char_indices().rev().filter(|(_, c)| *c == '/').nth(3).map_or(path, |(i, _)| &path[i..]);
    TOOLS.iter().find(|(p, _)| tail.contains(p)).map(|t| t.1)
}

/// What "always keep" stores: the path, or the rule for things without one, such as Docker images.
pub fn keep_key(rule: &str, path: &str) -> String {
    if path.is_empty() { format!("rule:{rule}") } else { path.into() }
}

/// Deleting a parent of a kept folder would delete it too, so both directions count.
pub fn is_kept(keep: &[String], rule: &str, path: &str) -> bool {
    let inside = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.is_empty() || r.starts_with('/'));
    let key = keep_key(rule, path);
    keep.iter().any(|k| *k == key || !path.is_empty() && k.starts_with('/') && (inside(path, k) || inside(k, path)))
}

/// What a cleanup could free: the safe part, all of it, and all of it by category.
pub struct Totals<'a> {
    pub safe: u64,
    pub all: u64,
    pub cats: BTreeMap<&'a str, u64>,
}

/// Adds up what can be picked. Blocked and kept things do not count, and something inside a folder that would go as a
/// whole counts once. The page has the same rule in `totals` of app.js.
pub fn totals<'a>(groups: &'a [Group], keep: &[String]) -> Totals<'a> {
    // Age-based groups count what is older than 30 days, the choice the page starts with.
    let free: Vec<(&Group, &Item, u64)> = groups.iter().flat_map(|g| g.items.iter().map(move |i| (g, i, i.older.map_or(i.size, |o| o[1]))))
        .filter(|(g, i, v)| *v > 0 && i.blocked.is_none() && !is_kept(keep, &g.id, &i.path)).collect();
    let once = |safe_only: bool| {
        let list: Vec<_> = free.iter().filter(|(g, ..)| g.safe || !safe_only).collect();
        let whole: HashSet<&str> = list.iter().filter(|(_, i, _)| i.older.is_none() && !i.path.is_empty()).map(|(_, i, _)| i.path.as_str()).collect();
        let mut seen = HashSet::new();
        list.into_iter().filter(move |(_, i, _)| {
            !i.path.match_indices('/').any(|(n, _)| n > 0 && whole.contains(&i.path[..n]))
                && (i.path.is_empty() || seen.insert(i.path.as_str()))
        })
    };
    let mut cats: BTreeMap<&str, u64> = BTreeMap::new();
    once(false).for_each(|(g, _, v)| *cats.entry(&g.cat).or_default() += v);
    Totals { safe: once(true).map(|x| x.2).sum(), all: cats.values().sum(), cats }
}

#[derive(Default)]
struct Habit {
    cleaned: u32,
    skipped: u32,
    /// Days it took to grow back after the last cleanup.
    back_in: Option<u64>,
}

/// Reads past cleanups: what was picked, what was offered and left, and what came straight back.
fn habits(history: &[Value]) -> (HashMap<String, Habit>, usize) {
    let mut out: HashMap<String, Habit> = HashMap::new();
    let mut offered: &Value = &Value::Null;
    let mut cleaned_at: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut count = 0;
    for h in history {
        let time = h["time"].as_u64().unwrap_or(0);
        if h["t"] == "scan" {
            for (rule, (at, before)) in &cleaned_at {
                let now = h["groups"][*rule].as_u64().unwrap_or(0);
                let days = time.saturating_sub(*at) / DAY;
                let habit = out.entry(rule.to_string()).or_default();
                if habit.back_in.is_none() && days <= 7 && time > at + 3600 && now * 10 >= before * 7 {
                    habit.back_in = Some(days.max(1));
                }
            }
            offered = &h["groups"];
        } else if h["t"] == "clean" {
            let items = h["items"].as_array().map_or(&[][..], |v| v);
            let done: HashSet<&str> = items.iter().filter(|i| i["freed"].as_u64() > Some(0)).filter_map(|i| i["rule"].as_str()).collect();
            if done.is_empty() {
                continue;
            }
            count += 1;
            for (rule, size) in offered.as_object().into_iter().flatten() {
                let size = size.as_u64().unwrap_or(0);
                let habit = out.entry(rule.clone()).or_default();
                if done.contains(rule.as_str()) {
                    cleaned_at.insert(rule, (time, size));
                    habit.back_in = None;
                } else if size >= 50 << 20 {
                    habit.skipped += 1;
                }
            }
            for rule in done {
                out.entry(rule.into()).or_default().cleaned += 1;
            }
        }
    }
    (out, count)
}

/// Bytes per day as a least-squares line through (time, bytes).
fn slope(points: &[(u64, u64)]) -> Option<f64> {
    let (first, last) = (points.first()?.0, points.last()?.0);
    if points.len() < 3 || last - first < DAY {
        return None;
    }
    let n = points.len() as f64;
    let xy: Vec<(f64, f64)> = points.iter().map(|p| ((p.0 - first) as f64 / DAY as f64, p.1 as f64)).collect();
    let (mx, my) = (xy.iter().map(|p| p.0).sum::<f64>() / n, xy.iter().map(|p| p.1).sum::<f64>() / n);
    let var: f64 = xy.iter().map(|p| (p.0 - mx).powi(2)).sum();
    Some(xy.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / var)
}

fn ago(days: u64) -> String {
    match days {
        0 => "today".into(),
        1 => "yesterday".into(),
        n => format!("{n} days ago"),
    }
}

/// What can go from `item`, and the age limit that fits this server.
fn worth(item: &Item, rule: &str, safe: bool, urgent: bool) -> (u64, u64) {
    match item.older {
        _ if item.blocked.is_some() => (0, 0),
        None => (item.size, 0),
        // Chats cannot come back, so they stay longer than logs.
        Some(o) => match urgent {
            true if safe => (o[0], 7),
            false if rule == "ai-sessions" => (o[2], 90),
            _ => (o[1], 30),
        },
    }
}

/// Big things no rule knows that nobody opened for a while, the topmost folder of each.
/// A folder called `very_important` or `keep-me` says for itself that it should stay.
fn named_keep(path: &str) -> bool {
    path.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| ["important", "keep", "precious"].iter().any(|k| w.eq_ignore_ascii_case(k)))
}

fn unknown(scan: &Scan, keep: &[String]) -> Vec<Pick> {
    // Without access times a folder that is only read looks unused, so it gets more time.
    let (min_days, word) = if scan.tracks_use { (30, "used") } else { (90, "changed") };
    let homes: Vec<String> = scan
        .trees
        .iter()
        .flat_map(|t| t.c.iter().flatten().filter(|k| t.n == "/" && k.n == "home").flat_map(|k| k.c.iter().flatten()))
        .map(|u| format!("/home/{}", u.n))
        .chain(["/root".into()])
        .collect();
    let known: HashSet<&str> = scan.groups.iter().flat_map(|g| g.items.iter().map(|i| i.path.as_str())).collect();
    let mut out = vec![];
    let mut todo: Vec<(&Node, String)> =
        scan.trees.iter().flat_map(|t| t.c.iter().flatten().map(|k| (k, format!("{}/{}", t.n.trim_end_matches('/'), k.n)))).collect();
    while let Some((node, path)) = todo.pop() {
        if node.s < MIN_UNKNOWN || known.contains(path.as_str()) || node.n == ".git" || path.starts_with("/swap") {
            continue;
        }
        let (last, min_days, word) = if node.u > 0 { (node.u, min_days, word) } else { (node.m, 90, "changed") };
        let days = scan.time.saturating_sub(last.max(0) as u64) / DAY;
        let system = ["/var/lib/", "/var/cache/", "/var/log/"].iter().any(|p| path.starts_with(p));
        let free = !system && rules::protected(std::path::Path::new(&path), &homes).is_none();
        if free && last > 0 && days >= min_days && !is_kept(keep, "custom", &path) {
            let mut reasons = vec![format!("last {word} {}", ago(days))];
            if rules::program(&path) {
                reasons.push("may belong to an installed app".into());
            }
            let title = if node.c.is_some() { "Unused folder" } else { "Unused file" };
            let (size, score) = (node.s, 25 + (days / 3).min(30) as i32);
            out.push(Pick { rule: "custom".into(), cat: "custom".into(), title: title.into(), safe: false, path, days: 0, size, score, on: false, reasons });
            continue;
        }
        todo.extend(node.c.iter().flatten().map(|k| (k, format!("{path}/{}", k.n))));
    }
    out.retain(|p| !named_keep(&p.path));
    out.sort_by_key(|p| std::cmp::Reverse(p.size));
    out.truncate(MAX_UNKNOWN);
    out
}

pub fn plan(scan: &Scan, history: &[Value], keep: Vec<String>) -> Plan {
    let now = scan.time;
    // Small partitions such as /boot say nothing about how urgent a cleanup is.
    let full = |d: &&Disk| 100 * d.used / (d.used + d.avail).max(1);
    let worst = scan.disks.iter().filter(|d| d.total >= 5_000_000_000).map(|d| full(&d)).max();
    let worst = worst.or_else(|| scan.disks.iter().map(|d| full(&d)).max()).unwrap_or(0);
    let (level, limit) = match worst {
        86.. => ("urgent", 40),
        70.. => ("watch", 50),
        _ => ("calm", 60),
    };
    let urgent = level == "urgent";

    let mut tools: BTreeMap<&str, (u64, i64)> = BTreeMap::new();
    // A program can run every day and never change, so a change date does not show that its tool is unused.
    let mut unsure: HashSet<&str> = HashSet::new();
    for g in &scan.groups {
        for i in &g.items {
            if let Some(t) = tool(&g.id, &i.path) {
                let e = tools.entry(t).or_default();
                *e = (e.0 + i.size, e.1.max(i.last));
                if i.swept {
                    unsure.insert(t);
                }
            }
        }
    }
    let used_word = if scan.tracks_use { "used" } else { "changed" };
    let idle = |last: i64| now.saturating_sub(last.max(0) as u64) / DAY;

    let (habits, cleanups) = habits(history);
    let mut picks = Vec::new();
    for g in &scan.groups {
        let habit = habits.get(&g.id);
        for i in &g.items {
            let (size, days) = worth(i, &g.id, g.safe, urgent);
            if size < MIN_PICK || is_kept(&keep, &g.id, &i.path) {
                continue;
            }
            let mut score = if g.safe { 60 } else { 25 };
            let mut reasons: Vec<String> = vec![];
            let used_word = if i.swept { "changed" } else { used_word };
            if days > 0 {
                score += 20;
                let when = if i.last > 0 { format!("folder {used_word} {}, ", ago(idle(i.last))) } else { String::new() };
                reasons.push(format!("{when}only files untouched for {days} days go"));
            } else if i.last > 0 {
                let d = idle(i.last);
                score += (d / 3).min(30) as i32;
                if d < 2 {
                    score -= 15;
                    reasons.push(format!("{used_word} {}", ago(d)));
                } else if d >= 7 {
                    reasons.push(format!("last {used_word} {}", ago(d)));
                }
            }
            if let Some(name) = tool(&g.id, &i.path)
                && let Some((_, last)) = tools.get(name).filter(|t| t.1 > 0)
            {
                let d = idle(*last);
                if d > 30 && !unsure.contains(name) {
                    score += 10;
                    reasons.push(format!("{name} looks unused here for {d} days"));
                } else if d < 2 && days == 0 && idle(i.last) >= 2 {
                    score -= 5;
                    reasons.push(format!("{name} is in daily use here"));
                }
            }
            if g.id == "sys-apps" {
                score += 10;
            }
            if urgent && size >= 1 << 30 {
                score += 10;
                reasons.push("large".into());
            }
            if let Some(h) = habit {
                if h.cleaned > 0 {
                    score += (8 * h.cleaned).min(24) as i32;
                    reasons.push(format!("you cleaned this {}", if h.cleaned == 1 { "before".into() } else { format!("{} times", h.cleaned) }));
                }
                // One skip can be chance, two are a habit.
                if h.skipped >= 2 && h.skipped > h.cleaned {
                    score -= (10 * (h.skipped - h.cleaned)).min(30) as i32;
                    reasons.push(format!("you left it out of {} cleanups", h.skipped));
                }
                if let Some(d) = h.back_in {
                    score -= 15;
                    reasons.push(format!("grew back within {d} {} last time", if d == 1 { "day" } else { "days" }));
                }
            }
            if reasons.is_empty() {
                reasons.push(if g.safe { "comes back by itself or has no further use" } else { "no sign of recent use" }.into());
            }
            // Large things are worth a look even when they are in use. They do not get selected for that.
            let look = if size >= LARGE { 20 } else { 0 };
            if score + look >= limit - MAYBE {
                picks.push(Pick {
                    rule: g.id.clone(),
                    cat: g.cat.clone(),
                    title: g.title.clone(),
                    safe: g.safe,
                    path: i.path.clone(),
                    days,
                    size,
                    score,
                    // What may not come back is never selected for anybody, however often that kind was cleaned.
                    on: score >= limit && g.safe,
                    reasons,
                });
            }
        }
    }
    // Something inside a folder that goes as a whole must not count twice.
    let whole: HashSet<String> = picks.iter().filter(|p| p.on && p.days == 0 && !p.path.is_empty()).map(|p| p.path.clone()).collect();
    picks.retain(|p| !p.path.match_indices('/').any(|(i, _)| i > 0 && whole.contains(&p.path[..i])));
    picks.extend(unknown(scan, &keep));
    picks.retain(|p| !named_keep(&p.path));
    picks.sort_by_key(|p| (!p.on, std::cmp::Reverse(p.size)));
    picks.truncate(MAX_PICKS);

    let scans: Vec<&Value> = {
        let from = history.iter().rposition(|h| h["t"] == "clean" && h["freed"].as_u64() > Some(0)).map_or(0, |i| i + 1);
        history[from..].iter().filter(|h| h["t"] == "scan" && h["time"].as_u64() > Some(now.saturating_sub(30 * DAY))).collect()
    };
    let line = |f: &dyn Fn(&Value) -> Option<u64>| -> Option<f64> {
        slope(&scans.iter().filter_map(|h| Some((h["time"].as_u64()?, f(h)?))).collect::<Vec<_>>())
    };
    let per_day = line(&|h| h["used"].as_u64());
    let avail: u64 = scan.disks.iter().map(|d| d.avail).sum();
    let mut growing: Vec<Growth> = scan
        .groups
        .iter()
        .filter_map(|g| {
            let rate = line(&|h| h["groups"][&g.id].as_u64())?;
            let size = g.items.iter().map(|i| i.size).sum();
            (rate >= 5e6).then(|| Growth { rule: g.id.clone(), title: g.title.clone(), per_day: rate as u64, size })
        })
        .collect();
    growing.sort_by_key(|g| std::cmp::Reverse(g.per_day));
    growing.truncate(5);

    let mut tools: Vec<Tool> = tools
        .into_iter()
        .filter(|t| t.1.0 >= MIN_PICK)
        .map(|(name, (size, last))| {
            let state = match idle(last) {
                _ if last <= 0 => "",
                0..7 => "active",
                7..=30 => "quiet",
                _ => "idle",
            };
            Tool { name, size, last, state }
        })
        .collect();
    tools.sort_by_key(|t| std::cmp::Reverse(t.size));
    tools.truncate(8);

    Plan {
        full: worst,
        level,
        total: picks.iter().filter(|p| p.on).map(|p| p.size).sum(),
        picks,
        tools,
        growing,
        per_day: per_day.map(|r| r as i64),
        full_in_days: per_day.filter(|r| *r > 1e6).map(|r| (avail as f64 / r) as u64),
        cleanups,
        keep,
    }
}

/// Bytes per rule for the history, the memory that habits and growth are read from.
pub fn sizes(groups: &[Group]) -> BTreeMap<&str, u64> {
    groups.iter().map(|g| (g.id.as_str(), g.items.iter().filter(|i| i.blocked.is_none()).map(|i| i.size).sum())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 100 * DAY;
    const GB: u64 = 1 << 30;

    fn scan(used: u64) -> Scan {
        let at = |days: u64| NOW - days * DAY;
        serde_json::from_value(json!({"time": NOW, "disks": [{"total": 100 * GB, "used": used * GB, "avail": (100 - used) * GB}], "groups": [
            {"id": "dev-caches", "cat": "dev", "title": "Package manager caches", "safe": true, "items": [
                {"path": "/home/u/.npm", "size": 2 * GB, "last": at(0)}, {"path": "/home/u/.cache/uv", "size": GB, "last": at(60)}]},
            {"id": "dev-node-modules", "cat": "dev", "title": "node_modules", "safe": false, "items": [
                {"path": "/home/u/old/node_modules", "size": GB, "last": at(95)},
                {"path": "/home/u/busy/node_modules", "size": GB, "last": at(0), "blocked": "in use by node"}]},
            {"id": "ai-sessions", "cat": "ai", "title": "Agent chat transcripts", "safe": false, "items": [
                {"path": "/home/u/.claude/projects", "size": 5 * GB, "last": at(0), "older": [4 * GB, 3 * GB, GB]}]},
        ]})).unwrap()
    }
    fn on(p: &Plan) -> Vec<&str> {
        p.picks.iter().filter(|p| p.on).map(|p| p.path.as_str()).collect()
    }

    #[test]
    fn a_fuller_disk_gets_bolder_suggestions() {
        let (calm, urgent) = (plan(&scan(40), &[], vec![]), plan(&scan(90), &[], vec![]));
        assert_eq!(on(&calm), ["/home/u/.cache/uv"]);
        assert_eq!(urgent.level, "urgent");
        assert_eq!(on(&urgent), ["/home/u/.npm", "/home/u/.cache/uv"]);
        let chats = urgent.picks.iter().find(|p| p.rule == "ai-sessions").unwrap();
        assert_eq!((chats.days, chats.size, chats.on), (30, 3 * GB, false));
        assert!(calm.picks.iter().chain(&urgent.picks).all(|p| !p.reasons.is_empty() && p.path != "/home/u/busy/node_modules"));
    }

    #[test]
    fn learns_from_cleanups_and_from_what_was_left_out() {
        let groups = json!({"dev-caches": 3 * GB, "dev-node-modules": GB, "ai-sessions": 5 * GB});
        let mut history = vec![];
        for d in [40, 30, 20] {
            history.push(json!({"t": "scan", "time": NOW - d * DAY, "used": 1, "groups": groups}));
            history.push(json!({"t": "clean", "time": NOW - d * DAY + 60, "freed": GB, "items": [{"rule": "dev-node-modules", "path": "/x", "freed": GB}]}));
        }
        let score = |p: &Plan, rule: &str| p.picks.iter().find(|x| x.rule == rule).map_or(-1, |x| x.score);
        let (fresh, taught) = (plan(&scan(75), &[], vec![]), plan(&scan(75), &history, vec![]));
        assert!(score(&taught, "dev-node-modules") > score(&fresh, "dev-node-modules"));
        assert!(score(&taught, "dev-caches") < score(&fresh, "dev-caches"));
        assert_eq!(taught.cleanups, 3);
        // Even a kind that was cleaned three times is only suggested, not selected, when it has to be checked first.
        assert_eq!((on(&fresh), on(&taught)), (vec!["/home/u/.cache/uv"], vec!["/home/u/.cache/uv"]));
        assert!(taught.picks.iter().all(|p| p.safe || !p.on));
    }

    #[test]
    fn finds_big_unused_things_without_a_rule() {
        let at = |days: u64| NOW - days * DAY;
        let dir = |n: &str, days: u64, c: Value| json!({"n": n, "s": GB, "m": at(95), "u": at(days), "c": c});
        let mut s = scan(40);
        s.tracks_use = true;
        s.trees = serde_json::from_value(json!([dir("/", 0, json!([
            dir("usr", 98, json!([dir("lib", 98, json!([]))])),
            dir("var", 0, json!([dir("lib", 0, json!([dir("mysql-old", 98, json!([]))]))])),
            dir("srv", 0, json!([dir("dump", 45, json!([dir("inner", 60, json!([]))]))])),
            dir("home", 0, json!([dir("u", 50, json!([
                dir("old", 50, json!([dir("node_modules", 95, json!([]))])), dir(".ssh", 90, json!([])), dir("fresh", 3, json!([])),
                {"n": "movie.mkv", "s": GB, "m": at(90), "u": at(80)}, dir(".tool", 90, json!([])),
            ]))])),
        ]))])).unwrap();
        let p = plan(&s, &[], vec!["/home/u/.tool".into()]);
        let mut found: Vec<&str> = p.picks.iter().filter(|p| p.rule == "custom").map(|p| p.path.as_str()).collect();
        found.sort();
        assert_eq!(found, ["/home/u/movie.mkv", "/home/u/old", "/srv/dump"]);
        assert!(p.picks.iter().all(|p| p.rule != "custom" || !p.on));
    }

    #[test]
    fn a_change_date_does_not_make_a_tool_unused() {
        let why = |swept: bool| {
            let mut s = scan(40);
            let path = "/home/u/.local/share/cursor-agent/versions/1";
            s.groups = serde_json::from_value(json!([{"id": "ai-versions", "cat": "ai", "title": "Old versions", "safe": true,
                "items": [{"path": path, "size": GB, "last": NOW - 40 * DAY, "swept": swept}]}])).unwrap();
            s.tracks_use = true;
            plan(&s, &[], vec![]).picks[0].reasons.join(", ")
        };
        assert!(why(false).contains("last used") && why(false).contains("looks unused"));
        assert!(why(true).contains("last changed") && !why(true).contains("unused"));
    }

    #[test]
    fn totals_count_each_thing_once_and_nothing_that_stays() {
        let groups: Vec<Group> = serde_json::from_value(json!([
            {"id": "a", "cat": "ai", "title": "", "safe": false, "items": [{"path": "/w", "size": 100}, {"path": "/chats", "size": 50, "older": [9, 5, 1]}]},
            {"id": "b", "cat": "dev", "title": "", "safe": true, "items": [{"path": "/w/target", "size": 40}, {"path": "/w/target/x", "size": 3}, {"path": "/wide", "size": 7},
                {"path": "/k/in", "size": 1000}, {"path": "/busy", "size": 2000, "blocked": "in use"}, {"path": "", "size": 10}]},
        ])).unwrap();
        let t = totals(&groups, &["/k".into()]);
        assert_eq!((t.safe, t.all), (57, 122));
        assert_eq!((t.cats["ai"], t.cats["dev"]), (105, 17));
        assert_eq!(totals(&groups, &["/k".into(), "rule:b".into()]).safe, 47);
    }

    #[test]
    fn kept_paths_cover_parents_and_children() {
        let keep = vec!["/home/u/.cache/uv".to_string(), "rule:docker-images".into()];
        assert!(is_kept(&keep, "custom", "/home/u/.cache/uv/x") && is_kept(&keep, "custom", "/home/u/.cache"));
        assert!(!is_kept(&keep, "custom", "/home/u/.cache/uv2") && is_kept(&keep, "docker-images", ""));
        assert!(!is_kept(&keep, "docker-builder", ""));
        assert!(on(&plan(&scan(40), &[], keep)).is_empty());
    }

    #[test]
    fn forecast_needs_a_day_of_scans_and_restarts_after_a_cleanup() {
        let at = |d: u64, used: u64| json!({"t": "scan", "time": NOW - d * DAY, "used": used * GB, "groups": {"dev-caches": used * GB / 10}});
        let mut h = vec![at(3, 60), at(2, 70), at(1, 80), at(0, 90)];
        let p = plan(&scan(90), &h, vec![]);
        assert_eq!((p.per_day, p.full_in_days), (Some(10 * GB as i64), Some(1)));
        assert_eq!(p.growing[0].rule, "dev-caches");
        h.insert(3, json!({"t": "clean", "time": NOW - DAY + 9, "freed": 5, "items": []}));
        assert_eq!(plan(&scan(90), &h, vec![]).per_day, None);
    }

    #[test]
    fn names_that_ask_to_be_kept_are_not_suggested() {
        for p in ["/home/me/very_important", "/home/me/ffup-keep/x.bin", "/srv/IMPORTANT stuff"] {
            assert!(named_keep(p), "{p}");
        }
        for p in ["/home/me/keeper", "/home/me/unimportant", "/home/me/.cache/uv"] {
            assert!(!named_keep(p), "{p}");
        }
    }

    #[test]
    fn names_the_tool_behind_a_path() {
        assert_eq!(tool("x", "/home/u/.codex/sessions"), Some("Codex"));
        assert_eq!(tool("x", "/home/codex-user/a/b/c/node_modules"), Some("Node.js"));
        assert_eq!(tool("docker-images", ""), Some("Docker"));
        assert_eq!(tool("sys-apt", ""), None);
    }
}
