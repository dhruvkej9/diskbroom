//! The terminal screen. It talks to the same local API as the web page, so both always show the same thing.

use crate::{hub, smart};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Axis, Block, BorderType, Chart, Clear, Dataset, GraphType, Padding, Paragraph, Wrap};
use ratatui::Frame;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::{Error, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// The 256-color palette works over ssh, where a terminal seldom says that it can do more.
const ACCENT: Color = Color::Indexed(79);
const DIM: Color = Color::Indexed(245);
const FAINT: Color = Color::Indexed(240);
const GOOD: Color = Color::Indexed(35);
const WARN: Color = Color::Indexed(214);
const BAD: Color = Color::Indexed(203);
const CURSOR: Style = Style::new().bg(Color::Indexed(236)).fg(Color::Indexed(255));
const AGES: [(Color, &str); 5] = [
    (Color::Indexed(153), "last 7 days"),
    (Color::Indexed(75), "7-30 days"),
    (Color::Indexed(33), "30-90 days"),
    (Color::Indexed(26), "90 days-1 year"),
    (Color::Indexed(61), "over a year"),
];
const DAYS: [u64; 3] = [7, 30, 90];
const TABS: [&str; 6] = ["Smart pick", "Clean up", "Folders", "Big files", "Charts", "History"];
const SMART: usize = 0;
const CLEAN: usize = 1;
const FOLDERS: usize = 2;
const FILES: usize = 3;
const CHARTS: usize = 4;
const HISTORY: usize = 5;

fn cat(id: &str) -> (Color, &'static str) {
    match id {
        "ai" => (Color::Indexed(33), "AI agents"),
        "dev" => (Color::Indexed(208), "Developer"),
        "docker" => (Color::Indexed(36), "Containers"),
        "models" => (Color::Indexed(214), "AI models"),
        "system" => (Color::Indexed(205), "System"),
        _ => (Color::Indexed(99), "Picked by hand"),
    }
}

fn size(b: u64) -> String {
    let (mut v, mut u) = (b as f64, 0);
    while v >= 999.5 && u < 4 {
        v /= 1000.0;
        u += 1;
    }
    let digits = if u == 0 || v >= 99.95 { 0 } else if v >= 9.995 { 1 } else { 2 };
    format!("{v:.digits$} {}", ["B", "kB", "MB", "GB", "TB"][u])
}

fn count(n: u64) -> String {
    match n {
        0..10_000 => n.to_string(),
        10_000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn ago(t: u64) -> String {
    let s = now().saturating_sub(t);
    match s {
        0..90 => "just now".into(),
        90..5400 => format!("{} min ago", s / 60),
        5400..129_600 => format!("{} h ago", s / 3600),
        _ if s < 60 * 86400 => format!("{} days ago", s / 86400),
        _ if s < 730 * 86400 => format!("{} months ago", s / (30 * 86400)),
        _ => format!("{} years ago", s / (365 * 86400)),
    }
}

/// Cuts from the left, because the end of a path says the most.
fn tail(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n <= width { s.into() } else { std::iter::once('…').chain(s.chars().skip(n + 1 - width.max(1))).collect() }
}

fn level(pct: f64) -> Color {
    if pct >= 90.0 { BAD } else if pct >= 75.0 { WARN } else { GOOD }
}

/// Cuts from the right, or shortens the path when `s` is "title  /path".
fn fit(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.into();
    }
    if let Some((title, path)) = s.split_once("  /") {
        let used = title.chars().count() + 2;
        if used + 8 < width {
            return format!("{title}  {}", tail(&format!("/{path}"), width - used));
        }
    }
    s.chars().take(width.saturating_sub(1)).chain(std::iter::once('…')).collect()
}

/// A bar with eighth-block steps, so small shares stay visible.
fn bar(share: f64, width: usize, color: Color) -> Vec<Span<'static>> {
    let units = (share.clamp(0.0, 1.0) * width as f64 * 8.0).round() as usize;
    let units = if share > 0.0 { units.max(1) } else { 0 };
    let mut s = "█".repeat(units / 8);
    if units % 8 > 0 {
        s.push(['▏', '▎', '▍', '▌', '▋', '▊', '▉'][units % 8 - 1]);
    }
    let rest = width - s.chars().count().min(width);
    vec![Span::styled(s, color), Span::raw(" ".repeat(rest))]
}

fn meter(pct: f64, width: usize) -> Vec<Span<'static>> {
    let on = ((pct / 100.0 * width as f64).round() as usize).min(width);
    vec![Span::styled("━".repeat(on), level(pct)), Span::styled("━".repeat(width - on), Color::Indexed(238))]
}

/* ---- Talking to the hub ---- */

#[derive(Clone)]
struct Client {
    addr: SocketAddr,
    token: String,
}

impl Client {
    fn call(&self, path: &str, body: Option<&Value>) -> Result<Vec<u8>, String> {
        let run = || -> Result<Vec<u8>, Error> {
            let mut c = TcpStream::connect_timeout(&self.addr, Duration::from_secs(3))?;
            c.set_read_timeout(Some(Duration::from_secs(20)))?;
            let (method, body) = body.map_or(("GET", String::new()), |b| ("POST", b.to_string()));
            write!(
                c,
                "{method} /api/{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nX-Diskbroom: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                self.token,
                body.len()
            )?;
            let mut out = Vec::new();
            c.read_to_end(&mut out)?;
            Ok(out)
        };
        let out = run().map_err(|e| format!("No answer from diskbroom: {e}"))?;
        let cut = out.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Bad answer from diskbroom")?;
        let ok = out.starts_with(b"HTTP/1.1 200");
        let body = out[cut + 4..].to_vec();
        if ok {
            return Ok(body);
        }
        let v: Value = serde_json::from_slice(&body).unwrap_or_default();
        Err(v["error"].as_str().unwrap_or("Request failed").into())
    }
    fn get(&self, path: &str) -> Result<Value, String> {
        serde_json::from_slice(&self.call(path, None)?).map_err(|e| e.to_string())
    }
}

/// Uses the hub that already runs for this user, or starts one inside this program.
fn connect(cfg: hub::Config) -> Result<(Client, bool), Error> {
    let token = hub::token(&cfg.data)?;
    let known = std::fs::read_to_string(cfg.data.join(hub::ADDRESS)).ok().and_then(|a| a.trim().parse::<SocketAddr>().ok());
    if let Some(mut addr) = known {
        if addr.ip().is_unspecified() {
            addr.set_ip([127, 0, 0, 1].into());
        }
        let c = Client { addr, token: token.clone() };
        if c.get("state").is_ok() {
            return Ok((c, false));
        }
    }
    let (tx, rx) = channel();
    let own = hub::Config { listen: "127.0.0.1:0".into(), login: true, ..cfg };
    std::thread::spawn(move || hub::serve(own, Some(tx)));
    let addr = rx.recv_timeout(Duration::from_secs(10)).map_err(|_| Error::other("could not start the hub"))?;
    Ok((Client { addr, token }, true))
}

/* ---- Data ---- */

#[derive(Deserialize, Default)]
struct Scan {
    #[serde(default)]
    wsl: bool,
    root: bool,
    groups: Vec<smart::Group>,
    kinds: Vec<Kind>,
    ages: AgeSum,
    top: Vec<Big>,
    trees: Vec<Tree>,
}
#[derive(Deserialize)]
struct Kind {
    name: String,
    size: u64,
}
#[derive(Deserialize, Default)]
struct AgeSum {
    total: u64,
    older: [u64; 4],
}
#[derive(Deserialize)]
struct Big {
    path: String,
    size: u64,
    last: i64,
}
#[derive(Deserialize)]
struct Tree {
    n: String,
    s: u64,
    #[serde(default)]
    m: i64,
    #[serde(default)]
    a: usize,
    c: Option<Vec<Tree>>,
}

struct Loaded {
    key: (String, u64),
    scan: Scan,
    plan: Value,
    history: Vec<Value>,
}

enum Msg {
    Input(Event),
    State(Result<Value, String>),
    Loaded(Result<Box<Loaded>, String>),
    Plan(Value),
    Done(Result<String, String>),
}

/// One thing in the basket.
#[derive(Clone, PartialEq, Debug)]
struct Pick {
    rule: String,
    path: String,
    title: String,
    safe: bool,
    days: u64,
    size: u64,
}

#[derive(Clone)]
enum Act {
    None,
    Pick(Pick),
    Group(usize),
    Dir(String),
    Up,
}

struct Row {
    act: Act,
    indent: usize,
    open: Option<bool>,
    dot: Option<Color>,
    name: String,
    /// Paths are cut from the left, sentences from the right.
    path: bool,
    tag: Option<bool>,
    note: String,
    size: u64,
    share: f64,
}
impl Row {
    fn new(act: Act, name: impl Into<String>, size: u64) -> Self {
        Row { act, indent: 0, open: None, dot: None, name: name.into(), path: false, tag: None, note: String::new(), size, share: 0.0 }
    }
    fn text(name: impl Into<String>) -> Self {
        Row::new(Act::None, name, 0)
    }
}

#[derive(Default)]
struct Form {
    at: usize,
    auth: usize,
    text: [String; 7],
}
const FIELDS: [&str; 7] = ["Name", "Host", "User", "Port", "Key file", "Password", "Sudo password"];
const AUTHS: [(&str, &str); 4] = [
    ("auto", "SSH config, agent or Tailscale"),
    ("password", "Password"),
    ("key", "Private key"),
    ("local", "This machine"),
];
impl Form {
    /// Indexes into FIELDS that matter for the chosen login.
    fn fields(&self) -> Vec<usize> {
        match self.auth {
            1 => vec![0, 1, 2, 3, 5, 6],
            2 => vec![0, 1, 2, 3, 4, 5, 6],
            3 => vec![0, 6],
            _ => vec![0, 1, 2, 3, 6],
        }
    }
    fn body(&self) -> Result<Value, String> {
        let t = |i: usize| self.text[i].trim();
        let port = if t(3).is_empty() { Value::Null } else { json!(t(3).parse::<u16>().map_err(|_| "The port is a number up to 65535.")?) };
        let key = if self.auth == 2 {
            let path = t(4).strip_prefix("~/").map_or(t(4).into(), |r| format!("{}/{r}", std::env::var("HOME").unwrap_or_default()));
            std::fs::read_to_string(&path).map_err(|e| format!("Key file: {e}"))?
        } else {
            String::new()
        };
        let secret = if self.fields().contains(&5) { &self.text[5] } else { "" };
        Ok(json!({"name": t(0), "host": t(1), "user": t(2), "port": port, "auth": AUTHS[self.auth].0, "key": key, "secret": secret, "sudo_password": self.text[6]}))
    }
}

enum Popup {
    Help,
    Confirm,
    Add(Form),
    Leave,
}

struct App {
    client: Client,
    tx: Sender<Msg>,
    wake: Sender<()>,
    /// The hub ends with this program.
    own_hub: bool,
    state: Value,
    server: usize,
    loaded: Option<Box<Loaded>>,
    loading: Option<(String, u64)>,
    tab: usize,
    cursor: [usize; 6],
    offset: usize,
    open: HashSet<String>,
    at: Vec<String>,
    days: usize,
    basket: BTreeMap<(String, String), Pick>,
    popup: Option<Popup>,
    toast: Option<(String, bool, Instant)>,
    rows: Vec<Row>,
    list_area: Rect,
    tab_areas: Vec<Rect>,
    server_areas: Vec<Rect>,
    quit: bool,
}

fn join(path: &str, name: &str) -> String {
    format!("{}/{name}", path.trim_end_matches('/'))
}

/// A folder and something inside it count once.
fn without_nested(basket: &BTreeMap<(String, String), Pick>) -> Vec<Pick> {
    let whole: HashSet<&str> = basket.values().filter(|p| p.days == 0 && !p.path.is_empty()).map(|p| p.path.as_str()).collect();
    let inside = |p: &str| p.match_indices('/').any(|(i, _)| i > 0 && whole.contains(&p[..i]));
    basket.values().filter(|p| !inside(&p.path)).cloned().collect()
}

impl App {
    fn new(client: Client, own_hub: bool, tx: Sender<Msg>, wake: Sender<()>) -> Self {
        App {
            client,
            tx,
            wake,
            own_hub,
            state: Value::Null,
            server: 0,
            loaded: None,
            loading: None,
            tab: SMART,
            cursor: [0; 6],
            offset: 0,
            open: HashSet::new(),
            at: vec![],
            days: 1,
            basket: BTreeMap::new(),
            popup: None,
            toast: None,
            rows: vec![],
            list_area: Rect::default(),
            tab_areas: vec![],
            server_areas: vec![],
            quit: false,
        }
    }

    fn servers(&self) -> &[Value] {
        self.state["servers"].as_array().map_or(&[], |v| v)
    }
    fn current(&self) -> &Value {
        self.servers().get(self.server).unwrap_or(&Value::Null)
    }
    fn id(&self) -> String {
        self.current()["id"].as_str().unwrap_or("").into()
    }
    fn busy(&self) -> bool {
        self.current()["status"]["phase"].as_str().is_some_and(|p| p != "idle")
    }
    fn say(&mut self, text: impl Into<String>, ok: bool) {
        self.toast = Some((text.into(), ok, Instant::now()));
    }

    /// Runs a request on its own thread, so the screen never waits.
    fn spawn(&self, f: impl FnOnce(&Client) -> Msg + Send + 'static) {
        let (c, tx, wake) = (self.client.clone(), self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f(&c));
            let _ = wake.send(());
        });
    }
    fn post(&self, path: String, body: Value, done: impl Into<String>) {
        let done = done.into();
        self.spawn(move |c| Msg::Done(c.call(&path, Some(&body)).map(|_| done)));
    }

    /// Fetches the full scan when a newer one exists.
    fn load(&mut self) {
        let (id, time) = (self.id(), self.current()["summary"]["time"].as_u64().unwrap_or(0));
        if self.loaded.as_ref().is_some_and(|l| l.key.0 != id) {
            (self.loaded, self.at, self.cursor, self.offset) = (None, vec![], [0; 6], 0);
            self.basket.clear();
            self.open.clear();
        }
        let key = (id, time);
        if time == 0 || self.loaded.as_ref().is_some_and(|l| l.key == key) || self.loading.as_ref() == Some(&key) {
            return;
        }
        self.loading = Some(key.clone());
        self.spawn(move |c| {
            let run = || {
                let raw = c.call(&format!("servers/{}/scan", key.0), None)?;
                let scan = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                let plan = c.get(&format!("servers/{}/plan", key.0))?;
                let history = c.get(&format!("servers/{}/history", key.0))?.as_array().cloned().unwrap_or_default();
                Ok(Box::new(Loaded { key: key.clone(), scan, plan, history }))
            };
            Msg::Loaded(run())
        });
    }

    fn take(&mut self, m: Msg) {
        match m {
            Msg::Input(Event::Key(k)) if k.kind != KeyEventKind::Release => self.key(k),
            Msg::Input(Event::Mouse(m)) => self.mouse(m),
            Msg::Input(_) => {}
            Msg::State(Ok(v)) => {
                let id = self.id();
                self.state = v;
                if let Some(i) = self.servers().iter().position(|s| s["id"] == id.as_str()) {
                    self.server = i;
                }
                self.server = self.server.min(self.servers().len().saturating_sub(1));
                self.load();
            }
            Msg::State(Err(e)) => self.say(e, false),
            Msg::Loaded(r) => {
                self.loading = None;
                match r {
                    Ok(l) if l.key.0 == self.id() => {
                        self.basket.clear();
                        self.loaded = Some(l);
                        self.pick_smart();
                    }
                    Ok(_) => self.load(),
                    Err(e) => self.say(e, false),
                }
            }
            Msg::Plan(p) => {
                if let Some(l) = &mut self.loaded {
                    l.plan = p;
                }
                let kept = self.keep();
                self.basket.retain(|_, p| !smart::is_kept(&kept, &p.rule, &p.path));
            }
            Msg::Done(Ok(t)) if t.is_empty() => {}
            Msg::Done(Ok(t)) => self.say(t, true),
            Msg::Done(Err(e)) => self.say(e, false),
        }
    }

    fn keep(&self) -> Vec<String> {
        let list = self.loaded.as_ref().and_then(|l| l.plan["keep"].as_array());
        list.into_iter().flatten().filter_map(|k| Some(k.as_str()?.to_string())).collect()
    }
    fn smart_picks(&self) -> Vec<(Pick, &Value)> {
        let Some(l) = &self.loaded else { return vec![] };
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let one = |p| -> (Pick, &Value) {
            let p: &Value = p;
            let pick = Pick {
                rule: text(&p["rule"]),
                path: text(&p["path"]),
                title: text(&p["title"]),
                safe: p["safe"] == true,
                days: p["days"].as_u64().unwrap_or(0),
                size: p["size"].as_u64().unwrap_or(0),
            };
            (pick, p)
        };
        l.plan["picks"].as_array().into_iter().flatten().map(one).collect()
    }
    /// Starts with the smart selection in the basket.
    fn pick_smart(&mut self) {
        let on: Vec<Pick> = self.smart_picks().into_iter().filter(|(_, v)| v["on"] == true).map(|(p, _)| p).collect();
        self.basket.extend(on.into_iter().map(|p| ((p.rule.clone(), p.path.clone()), p)));
    }

    fn item_pick(&self, g: &smart::Group, i: &smart::Item) -> Option<Pick> {
        let (size, days) = i.older.map_or((i.size, 0), |o| (o[self.days], DAYS[self.days]));
        (i.blocked.is_none() && size > 0 && !smart::is_kept(&self.keep(), &g.id, &i.path)).then(|| Pick {
            rule: g.id.clone(),
            path: i.path.clone(),
            title: g.title.clone(),
            safe: g.safe,
            days,
            size,
        })
    }

    fn build_rows(&self) -> Vec<Row> {
        let Some(l) = &self.loaded else { return vec![] };
        let mut rows = vec![];
        match self.tab {
            SMART => {
                for (p, v) in self.smart_picks() {
                    let why: Vec<&str> = v["reasons"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let name = if p.path.is_empty() { p.title.clone() } else { format!("{}  {}", p.title, p.path) };
                    rows.push(Row { dot: Some(cat(v["cat"].as_str().unwrap_or("")).0), tag: Some(p.safe), note: why.join(", "), ..Row::new(Act::Pick(p.clone()), name, p.size) });
                }
                if rows.is_empty() {
                    rows.push(Row::text("Nothing worth cleaning right now."));
                }
            }
            CLEAN => {
                let mut groups: Vec<(usize, u64)> = l.scan.groups.iter().enumerate()
                    .map(|(n, g)| (n, g.items.iter().filter_map(|i| self.item_pick(g, i)).map(|p| p.size).sum())).collect();
                groups.sort_by_key(|(n, s)| (!l.scan.groups[*n].safe, std::cmp::Reverse(*s)));
                let top = groups.iter().map(|g| g.1).max().unwrap_or(1).max(1);
                for (n, total) in groups {
                    let g = &l.scan.groups[n];
                    let single = g.items.iter().all(|i| i.path.is_empty());
                    let open = self.open.contains(&g.id);
                    rows.push(Row {
                        open: (!single).then_some(open),
                        dot: Some(cat(&g.cat).0),
                        tag: Some(g.safe),
                        note: if single { g.items.first().and_then(|i| i.note.clone()).unwrap_or_default() } else { g.why.clone() },
                        share: total as f64 / top as f64,
                        ..Row::new(Act::Group(n), &g.title, total)
                    });
                    if !open || single {
                        continue;
                    }
                    let mut items: Vec<&smart::Item> = g.items.iter().collect();
                    items.sort_by_key(|i| std::cmp::Reverse(self.item_pick(g, i).map_or(0, |p| p.size)));
                    for i in items {
                        let pick = self.item_pick(g, i);
                        let note = match &i.blocked {
                            Some(b) => format!("kept: {b}"),
                            None if smart::is_kept(&self.keep(), &g.id, &i.path) => "you always keep this".into(),
                            None => ago(i.last.max(0) as u64),
                        };
                        let size = pick.as_ref().map_or(i.size, |p| p.size);
                        rows.push(Row { indent: 2, path: true, note, ..Row::new(pick.map_or(Act::None, Act::Pick), &i.path, size) });
                    }
                }
            }
            FOLDERS => {
                let Some((path, kids)) = self.here() else { return rows };
                if !self.at.is_empty() {
                    rows.push(Row::new(Act::Up, "..", 0));
                }
                let top = kids.iter().map(|k| k.s).max().unwrap_or(1).max(1);
                for k in kids {
                    let full = if path.is_empty() { k.n.clone() } else { join(&path, &k.n) };
                    let act = if k.c.is_some() { Act::Dir(k.n.clone()) } else { Act::Pick(hand(&full, k.s)) };
                    rows.push(Row {
                        open: k.c.as_ref().map(|_| false),
                        dot: Some(AGES[k.a.min(4)].0),
                        note: if k.m > 0 { ago(k.m as u64) } else { String::new() },
                        share: k.s as f64 / top as f64,
                        ..Row::new(act, &k.n, k.s)
                    });
                }
            }
            FILES => {
                let top = l.scan.top.first().map_or(1, |f| f.size.max(1));
                for f in &l.scan.top {
                    rows.push(Row { path: true, note: ago(f.last.max(0) as u64), share: f.size as f64 / top as f64, ..Row::new(Act::Pick(hand(&f.path, f.size)), &f.path, f.size) });
                }
            }
            HISTORY => {
                for h in l.history.iter().rev() {
                    let when = ago(h["time"].as_u64().unwrap_or(0));
                    if h["t"] == "clean" {
                        let items = h["items"].as_array().map_or(0, Vec::len);
                        let row = Row::new(Act::None, format!("Cleaned {items} {}", if items == 1 { "item" } else { "items" }), h["freed"].as_u64().unwrap_or(0));
                        rows.push(Row { dot: Some(GOOD), note: h["error"].as_str().map_or(when, String::from), ..row });
                    } else {
                        let row = Row::new(Act::None, format!("Scan, {} files", count(h["files"].as_u64().unwrap_or(0))), h["used"].as_u64().unwrap_or(0));
                        rows.push(Row { dot: Some(FAINT), note: when, ..row });
                    }
                }
            }
            _ => {}
        }
        rows
    }

    /// The open folder. An empty path means the list of disks.
    fn here(&self) -> Option<(String, &[Tree])> {
        let l = self.loaded.as_ref()?;
        let only = l.scan.trees.len() == 1;
        let (mut path, mut kids) = (String::new(), &l.scan.trees[..]);
        if only {
            (path, kids) = (l.scan.trees[0].n.clone(), l.scan.trees[0].c.as_deref()?);
        }
        for n in &self.at {
            let t = kids.iter().find(|k| k.n == *n)?;
            path = if path.is_empty() { t.n.clone() } else { join(&path, n) };
            kids = t.c.as_deref()?;
        }
        Some((path, kids))
    }

    fn row_picks(&self, act: &Act) -> Vec<Pick> {
        match act {
            Act::Pick(p) => vec![p.clone()],
            Act::Group(n) => {
                let g = &self.loaded.as_ref().unwrap().scan.groups[*n];
                g.items.iter().filter_map(|i| self.item_pick(g, i)).collect()
            }
            Act::Dir(name) => {
                let Some((path, kids)) = self.here() else { return vec![] };
                // A whole disk is not something to delete.
                if path.is_empty() { vec![] } else { kids.iter().filter(|k| k.n == *name).map(|k| hand(&join(&path, name), k.s)).collect() }
            }
            _ => vec![],
        }
    }
    fn marked(&self, act: &Act) -> Option<char> {
        let all = self.row_picks(act);
        let on = all.iter().filter(|p| self.basket.contains_key(&(p.rule.clone(), p.path.clone()))).count();
        match (all.len(), on) {
            (0, _) => None,
            (_, 0) => Some('□'),
            (n, m) if n == m => Some('■'),
            _ => Some('◧'),
        }
    }
    fn toggle(&mut self) {
        let Some(row) = self.rows.get(self.cursor[self.tab]) else { return };
        let picks = self.row_picks(&row.act);
        let kept = self.keep();
        if picks.iter().any(|p| p.rule == "custom" && smart::is_kept(&kept, "custom", &p.path)) {
            return self.say("You always keep something in there.", false);
        }
        let on = self.marked(&row.act) != Some('■');
        for p in picks {
            let key = (p.rule.clone(), p.path.clone());
            if on { self.basket.insert(key, p) } else { self.basket.remove(&key) };
        }
    }
    fn enter(&mut self) {
        let Some(row) = self.rows.get(self.cursor[self.tab]) else { return };
        match row.act.clone() {
            Act::Group(n) if row.open.is_some() => {
                let id = self.loaded.as_ref().unwrap().scan.groups[n].id.clone();
                if !self.open.remove(&id) {
                    self.open.insert(id);
                }
            }
            Act::Dir(n) => {
                self.at.push(n);
                (self.cursor[FOLDERS], self.offset) = (1, 0);
            }
            Act::Up => self.up(),
            _ => self.toggle(),
        }
    }
    fn up(&mut self) {
        if let Some(from) = self.at.pop() {
            let i = self.here().and_then(|(_, k)| k.iter().position(|k| k.n == from)).unwrap_or(0);
            self.cursor[FOLDERS] = i + usize::from(!self.at.is_empty());
        }
    }
    fn go(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1);
        let c = &mut self.cursor[self.tab];
        *c = c.saturating_add_signed(by).min(last);
    }
    fn set_tab(&mut self, t: usize) {
        (self.tab, self.offset) = (t % TABS.len(), 0);
    }
    fn set_server(&mut self, by: isize) {
        let n = self.servers().len().max(1) as isize;
        self.server = (self.server as isize + by).rem_euclid(n) as usize;
        self.load();
    }

    fn key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if self.popup.is_some() {
            return self.popup_key(k);
        }
        match k.code {
            KeyCode::Char('q') => {
                // A cleanup runs inside the hub. Leaving would cut it off when the hub is ours.
                if self.own_hub && self.servers().iter().any(|s| s["status"]["phase"].as_str().is_some_and(|p| p != "idle")) {
                    self.popup = Some(Popup::Leave);
                } else {
                    self.quit = true;
                }
            }
            KeyCode::Char('?') | KeyCode::F(1) => self.popup = Some(Popup::Help),
            KeyCode::Down | KeyCode::Char('j') => self.go(1),
            KeyCode::Up | KeyCode::Char('k') => self.go(-1),
            KeyCode::PageDown => self.go(self.list_area.height as isize - 1),
            KeyCode::PageUp => self.go(1 - self.list_area.height as isize),
            KeyCode::Home | KeyCode::Char('g') => self.go(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.go(isize::MAX / 2),
            KeyCode::Tab => self.set_tab(self.tab + 1),
            KeyCode::BackTab => self.set_tab(self.tab + TABS.len() - 1),
            KeyCode::Char(c @ '1'..='6') => self.set_tab(c as usize - '1' as usize),
            KeyCode::Char(']') => self.set_server(1),
            KeyCode::Char('[') => self.set_server(-1),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter(),
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') if self.tab == FOLDERS => self.up(),
            KeyCode::Char(' ') => {
                self.toggle();
                self.go(1);
            }
            KeyCode::Char('a') => {
                let Some(l) = &self.loaded else { return };
                let safe: Vec<Pick> = l.scan.groups.iter().filter(|g| g.safe).flat_map(|g| g.items.iter().filter_map(|i| self.item_pick(g, i))).collect();
                self.basket.extend(safe.into_iter().map(|p| ((p.rule.clone(), p.path.clone()), p)));
            }
            KeyCode::Char('r') => {
                self.basket.clear();
                self.pick_smart();
                self.say("Back to the smart selection.", true);
            }
            KeyCode::Char('x') | KeyCode::Esc => self.basket.clear(),
            KeyCode::Char('d') => self.next_age(),
            KeyCode::Char('p') => self.protect(),
            KeyCode::Char('n') => self.popup = Some(Popup::Add(Form::default())),
            KeyCode::Char('s') if !self.current().is_null() => {
                if self.busy() {
                    self.post(format!("servers/{}/cancel", self.id()), json!({}), "Stopped.");
                } else {
                    self.post(format!("servers/{}/scan", self.id()), json!({}), "Scan started.");
                }
            }
            KeyCode::Char('S') => {
                for s in self.servers().iter().filter(|s| s["status"]["phase"] == "idle") {
                    self.post(format!("servers/{}/scan", s["id"].as_str().unwrap_or("")), json!({}), "Scanning every server.");
                }
            }
            KeyCode::Char('c') if self.busy() => self.say("This server is busy.", false),
            KeyCode::Char('c') if self.basket.is_empty() => self.say("Nothing selected. Use space to select.", false),
            KeyCode::Char('c') => self.popup = Some(Popup::Confirm),
            _ => {}
        }
    }

    /// Changes the age limit, also for what is already in the basket.
    fn next_age(&mut self) {
        self.days = (self.days + 1) % DAYS.len();
        let Some(l) = &self.loaded else { return };
        let fresh: Vec<Pick> = l.scan.groups.iter().flat_map(|g| g.items.iter().filter(|i| i.older.is_some()).map(move |i| (g, i)))
            .filter(|(g, i)| self.basket.contains_key(&(g.id.clone(), i.path.clone())))
            .filter_map(|(g, i)| self.item_pick(g, i)).collect();
        self.basket.retain(|_, p| p.days == 0);
        self.basket.extend(fresh.into_iter().map(|p| ((p.rule.clone(), p.path.clone()), p)));
        self.say(format!("Chats, logs and temp files count as old after {} days.", DAYS[self.days]), true);
    }

    fn protect(&mut self) {
        let Some(row) = self.rows.get(self.cursor[self.tab]) else { return };
        // A blocked or kept row has no pick, but its path still names it.
        let (rule, path) = match &row.act {
            Act::Pick(p) => (p.rule.clone(), p.path.clone()),
            Act::None if self.tab == CLEAN => (String::new(), row.name.clone()),
            a => match self.row_picks(a).as_slice() {
                [p] => (p.rule.clone(), p.path.clone()),
                _ => return self.say("Pick a single item to keep.", false),
            },
        };
        let on = !self.keep().contains(&smart::keep_key(&rule, &path));
        let id = self.id();
        self.say(if on { "Kept. It will not be suggested or deleted here." } else { "It can be cleaned again." }, true);
        self.spawn(move |c| match c.call(&format!("servers/{id}/keep"), Some(&json!({"rule": rule, "path": path, "on": on}))).and_then(|_| c.get(&format!("servers/{id}/plan"))) {
            Ok(p) => Msg::Plan(p),
            Err(e) => Msg::Done(Err(e)),
        });
    }

    fn popup_key(&mut self, k: KeyEvent) {
        let yes = matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y'));
        match self.popup.as_mut().unwrap() {
            Popup::Confirm => {
                if yes {
                    let items: Vec<Value> = without_nested(&self.basket).iter().map(|p| json!({"rule": p.rule, "path": p.path, "days": p.days})).collect();
                    self.post(format!("servers/{}/clean", self.id()), json!({"items": items}), "Cleaning started.");
                    self.basket.clear();
                }
                self.popup = None;
            }
            Popup::Leave => {
                self.quit = yes;
                self.popup = None;
            }
            Popup::Help => self.popup = None,
            Popup::Add(f) => {
                let fields = f.fields();
                // Row 0 is the login type, the text fields follow.
                match k.code {
                    KeyCode::Esc => self.popup = None,
                    KeyCode::Down | KeyCode::Tab => f.at = (f.at + 1) % (fields.len() + 1),
                    KeyCode::Up | KeyCode::BackTab => f.at = (f.at + fields.len()) % (fields.len() + 1),
                    KeyCode::Left if f.at == 0 => f.auth = (f.auth + AUTHS.len() - 1) % AUTHS.len(),
                    KeyCode::Right | KeyCode::Char(' ') if f.at == 0 => f.auth = (f.auth + 1) % AUTHS.len(),
                    KeyCode::Backspace if f.at > 0 => {
                        f.text[fields[f.at - 1]].pop();
                    }
                    KeyCode::Char(c) if f.at > 0 && !k.modifiers.contains(KeyModifiers::CONTROL) => f.text[fields[f.at - 1]].push(c),
                    KeyCode::Enter => match f.body() {
                        Err(e) => self.say(e, false),
                        Ok(body) => {
                            self.spawn(move |c| {
                                let run = || {
                                    let v: Value = serde_json::from_slice(&c.call("servers", Some(&body))?).unwrap_or_default();
                                    c.call(&format!("servers/{}/scan", v["id"].as_str().unwrap_or("")), Some(&json!({})))
                                };
                                Msg::Done(run().map(|_| "Server added, first scan started.".into()))
                            });
                            self.popup = None;
                        }
                    },
                    _ => {}
                }
            }
        }
    }

    fn mouse(&mut self, m: MouseEvent) {
        if self.popup.is_some() {
            return;
        }
        let at = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollDown => self.go(3),
            MouseEventKind::ScrollUp => self.go(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(t) = self.tab_areas.iter().position(|a| a.contains(at)) {
                    self.set_tab(t);
                } else if let Some(s) = self.server_areas.iter().position(|a| a.contains(at)) {
                    self.server = s;
                    self.load();
                } else if self.list_area.contains(at) {
                    let i = self.offset + (at.y - self.list_area.y) as usize;
                    if i < self.rows.len() {
                        let same = self.cursor[self.tab] == i;
                        self.cursor[self.tab] = i;
                        let box_x = self.list_area.x + 1 + self.rows[i].indent as u16;
                        if (box_x..box_x + 3).contains(&at.x) { self.toggle() } else if same { self.enter() }
                    }
                }
            }
            _ => {}
        }
    }

    /* ---- Drawing ---- */

    fn draw(&mut self, f: &mut Frame) {
        self.rows = self.build_rows();
        let last = self.rows.len().saturating_sub(1);
        self.cursor[self.tab] = self.cursor[self.tab].min(last);
        let area = f.area();
        if area.width < 40 || area.height < 12 {
            return f.render_widget(Paragraph::new("Please make the window larger.").centered(), area);
        }
        let [body, foot] = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(area);
        let wide = area.width >= 96;
        let [side, main] = Layout::horizontal([Constraint::Length(if wide { 28 } else { 0 }), Constraint::Min(0)]).areas(body);
        if wide {
            self.draw_side(f, side);
        } else {
            self.server_areas.clear();
        }
        let [head, tabs, list] = Layout::vertical([Constraint::Length(6), Constraint::Length(2), Constraint::Min(0)])
            .horizontal_margin(1).areas(main);
        self.draw_head(f, head, wide);
        self.draw_tabs(f, tabs);
        if self.loaded.is_none() {
            let text = if self.state.is_null() || self.loading.is_some() { "Loading" } else if self.busy() { "The first scan is running." } else { "Not scanned yet. Press s to scan. A scan changes nothing." };
            f.render_widget(Paragraph::new(text).fg(DIM), list);
        } else if self.tab == CHARTS {
            self.draw_charts(f, list);
        } else {
            self.draw_list(f, list);
        }
        self.draw_foot(f, foot);
        self.draw_popup(f);
    }

    fn draw_side(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::new().borders(ratatui::widgets::Borders::RIGHT).border_style(Style::new().fg(Color::Indexed(238))).padding(Padding::horizontal(1));
        let inner = block.inner(area);
        f.render_widget(block, area);
        f.render_widget(Line::from(vec!["▟▙ ".fg(ACCENT), "diskbroom".bold()]), Rect { height: 1, ..inner });
        let mut areas = vec![];
        for (i, s) in self.servers().iter().enumerate() {
            let r = Rect { y: inner.y + 2 + 3 * i as u16, height: 2, ..inner };
            if r.bottom() > inner.bottom() {
                break;
            }
            let pct = fullest(&s["summary"]).map(|d| d.0);
            let on = i == self.server;
            let right = if s["status"]["phase"] != "idle" { "busy".into() } else { pct.map_or(String::new(), |p| format!("{p:.0}%")) };
            let w = r.width as usize;
            let name: String = s["name"].as_str().unwrap_or("").chars().take(w - right.len() - 3).collect();
            let gap = " ".repeat(w - 2 - name.chars().count() - right.len());
            let style = if on { Style::new().bold() } else { Style::new().fg(DIM) };
            let mut lines = vec![Line::from(vec![Span::styled(if on { "▌ " } else { "  " }, ACCENT), Span::styled(name, style), gap.into(), Span::styled(right, DIM)])];
            if let Some(p) = pct {
                lines.push(Line::from([vec![Span::styled(if on { "▌ " } else { "  " }, ACCENT)], meter(p, w - 2)].concat()));
            }
            f.render_widget(Text::from(lines), r);
            areas.push(r);
        }
        self.server_areas = areas;
    }

    fn draw_head(&self, f: &mut Frame, area: Rect, wide: bool) {
        let s = self.current();
        let m = &s["summary"];
        let mut title = vec![];
        if !wide && self.servers().len() > 1 {
            title.push(Span::styled(format!("[{}/{}] ", self.server + 1, self.servers().len()), ACCENT));
        }
        title.push(s["name"].as_str().unwrap_or("diskbroom").to_string().bold());
        if let Some(t) = m["time"].as_u64() {
            title.push(Span::styled(format!("  {} · {} files, scanned {}", m["os"].as_str().unwrap_or(""), count(m["files"].as_u64().unwrap_or(0)), ago(t)), DIM));
        }
        let mut lines = vec![Line::from(title)];
        if let Some((pct, d)) = fullest(m) {
            let n = |k: &str| d[k].as_u64().unwrap_or(0);
            let text = format!(" {pct:.0}% of {}, {} free", size(n("total")), size(n("avail")));
            let mount = format!("{} ", d["mount"].as_str().unwrap_or(""));
            let w = (area.width as usize).saturating_sub(text.chars().count() + mount.chars().count()).min(60);
            lines.push(Line::from([vec![Span::styled(mount, DIM)], meter(pct, w), vec![text.into()]].concat()));
            let (safe, check) = (m["safe"].as_u64().unwrap_or(0), m["review"].as_u64().unwrap_or(0));
            lines.push(Line::from(vec!["You can free ".into(), size(safe + check).bold().fg(ACCENT), Span::styled(format!(", {} of it is safe", size(safe)), DIM)]));
        }
        let st = &s["status"];
        if self.busy() {
            let (b, used) = (st["bytes"].as_u64().unwrap_or(0), st["used"].as_u64().unwrap_or(0));
            let clean = st["phase"] == "clean";
            let note = st["note"].as_str().unwrap_or("");
            let text = if !note.is_empty() { format!(" {note}") } else { format!(" {} files, {}", count(st["files"].as_u64().unwrap_or(0)), size(b)) };
            let share = if used > 0 && !clean { b as f64 / used as f64 } else { 0.0 };
            lines.push(Line::from([vec![Span::styled(if clean { "Cleaning " } else { "Scanning " }, Style::new().bold().fg(ACCENT))], bar(share, 24, ACCENT), vec![Span::styled(text, DIM)]].concat()));
        } else if let Some(e) = st["error"].as_str() {
            lines.push(Line::styled(e.to_string(), BAD));
        } else if let Some(l) = &self.loaded {
            let mut facts = vec![];
            if let Some(d) = l.plan["full_in_days"].as_u64().filter(|d| *d < 730) {
                facts.push(format!("full in about {d} {} at {} a day", if d == 1 { "day" } else { "days" }, size(l.plan["per_day"].as_u64().unwrap_or(0))));
            }
            if let Some(g) = l.plan["growing"].get(0) {
                facts.push(format!("{} grows {} a day", g["title"].as_str().unwrap_or(""), size(g["per_day"].as_u64().unwrap_or(0))));
            }
            if l.scan.wsl {
                facts.push("WSL: Windows drives are never scanned".into());
            }
            if !l.scan.root {
                facts.push("no root access, partial view".into());
            }
            if facts.is_empty() {
                let tools: Vec<&str> = l.plan["tools"].as_array().into_iter().flatten().filter(|t| t["state"] == "active").filter_map(|t| t["name"].as_str()).take(4).collect();
                if !tools.is_empty() {
                    facts.push(format!("in use here: {}", tools.join(", ")));
                }
            }
            lines.push(Line::styled(facts.join(" · "), DIM));
        }
        f.render_widget(Text::from(lines), area);
    }

    fn draw_tabs(&mut self, f: &mut Frame, area: Rect) {
        let short = area.width < 72;
        let mut x = area.x;
        self.tab_areas.clear();
        for (i, t) in TABS.iter().enumerate() {
            let t = if short { t.split(' ').next().unwrap() } else { t };
            let text = format!("{} {t}", i + 1);
            let r = Rect { x, y: area.y, width: (text.len() as u16).min(area.right().saturating_sub(x)), height: 1 };
            let style = if i == self.tab { Style::new().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED) } else { Style::new().fg(DIM) };
            f.render_widget(Span::styled(text, style), r);
            self.tab_areas.push(r);
            x += r.width + if short { 1 } else { 3 };
        }
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect) {
        let mut area = area;
        if self.tab == FOLDERS && let Some((path, _)) = self.here() {
            let [top, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
            let mut line = vec![Span::styled(tail(if path.is_empty() { "All disks" } else { &path }, 40), Style::new().bold()), "  ".into()];
            if area.width > 100 {
                line.push(Span::styled("last changed: ", DIM));
                line.extend(AGES.iter().flat_map(|(c, l)| [Span::styled("■ ", *c), Span::styled(format!("{l} "), DIM)]));
            }
            f.render_widget(Line::from(line), top);
            area = rest;
        }
        // The full reasons of the current row, which the list itself may cut.
        let note = self.rows.get(self.cursor[self.tab]).filter(|_| self.tab <= CLEAN).map(|r| if r.path || r.note.is_empty() { r.name.clone() } else { format!("{}\n{}", r.name, r.note) });
        if let Some(note) = note.filter(|_| area.height > 9) {
            let [rest, info] = Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(area);
            let block = Block::new().borders(ratatui::widgets::Borders::TOP).border_style(Color::Indexed(238));
            f.render_widget(Paragraph::new(note).fg(DIM).wrap(Wrap { trim: true }).block(block), info);
            area = rest;
        }
        self.list_area = area;
        let (cur, h) = (self.cursor[self.tab], area.height as usize);
        self.offset = self.offset.min(cur).max((cur + 1).saturating_sub(h)).min(self.rows.len().saturating_sub(h));
        let w = area.width as usize;
        let marks = !matches!(self.tab, HISTORY);
        for (n, r) in self.rows.iter().enumerate().skip(self.offset).take(h) {
            let on = n == cur;
            let mut l: Vec<Span> = vec![Span::styled(if on { "▌" } else { " " }, ACCENT), " ".repeat(r.indent).into()];
            if marks {
                let m = self.marked(&r.act);
                l.push(Span::styled(format!("{} ", m.unwrap_or(' ')), if m == Some('□') { DIM } else { ACCENT }));
            }
            if let Some(o) = r.open {
                l.push(Span::styled(if o { "▾ " } else { "▸ " }, DIM));
            } else if self.tab == CLEAN && r.indent == 0 || self.tab == FOLDERS {
                l.push("  ".into());
            }
            if let Some(c) = r.dot {
                l.push(Span::styled("■ ", c));
            }
            let right = if r.size > 0 { format!("{:>8}", size(r.size)) } else { String::new() };
            let barw = if r.share > 0.0 && w > 70 { (w / 7).min(18) } else { 0 };
            let tag = match r.tag {
                Some(true) => ("safe ", GOOD),
                Some(false) => ("check ", WARN),
                None => ("", DIM),
            };
            let left: usize = l.iter().map(|s| s.content.chars().count()).sum();
            let room = w.saturating_sub(left + right.len() + tag.0.len() + if barw > 0 { barw + 3 } else { 2 });
            let name = if r.path { tail(&r.name, room) } else { fit(&r.name, room) };
            let used = name.chars().count();
            l.push(Span::styled(name, if matches!(r.act, Act::None) && marks { Style::new().fg(DIM) } else if on { Style::new().bold() } else { Style::new() }));
            // Notes fill whatever room the name leaves.
            let free = room - used;
            let note: String = if free > 8 { fit(&format!("  {}", r.note), free) } else { String::new() };
            let pad = free - note.chars().count();
            l.push(Span::styled(note, if on { Color::Indexed(250) } else { FAINT }));
            l.push(" ".repeat(pad + 1).into());
            l.push(Span::styled(tag.0, tag.1));
            if barw > 0 {
                l.extend(bar(r.share, barw, r.dot.unwrap_or(ACCENT)));
                l.push(" ".into());
            }
            l.push(Span::styled(right, Style::new().bold()));
            let line = Line::from(l);
            let row = Rect { y: area.y + (n - self.offset) as u16, height: 1, ..area };
            f.render_widget(if on { line.style(CURSOR) } else { line }, row);
        }
        if self.rows.len() > h && h > 0 {
            let at = area.y + (self.offset * (h - 1) / (self.rows.len() - h)) as u16;
            f.render_widget(Span::styled("▐", FAINT), Rect { x: area.right(), y: at, width: 1, height: 1 }.intersection(f.area()));
        }
    }

    fn draw_charts(&self, f: &mut Frame, area: Rect) {
        let l = self.loaded.as_ref().unwrap();
        let [top, bottom] = Layout::vertical([Constraint::Length(12), Constraint::Min(6)]).areas(area);
        let [left, right] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).spacing(3).areas(top);
        let bars = |title: &str, rows: Vec<(String, u64, Color)>, width: u16| -> Text<'static> {
            let max = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1) as f64;
            let w = (width as usize).saturating_sub(31);
            let mut t = vec![Line::from(title.to_string().bold())];
            t.extend(rows.into_iter().map(|(n, v, c)| Line::from([vec![Span::styled(format!("{n:<21.20}"), DIM)], bar(v as f64 / max, w, c), vec![format!(" {:>8}", size(v)).into()]].concat())));
            t.into()
        };
        let cats = self.current()["summary"]["cats"].as_object().cloned().unwrap_or_default();
        let mut c: Vec<_> = cats.iter().map(|(k, v)| (cat(k).1.to_string(), v.as_u64().unwrap_or(0), cat(k).0)).collect();
        c.sort_by_key(|c| std::cmp::Reverse(c.1));
        f.render_widget(bars("What can go", c, left.width), left);
        let mut k: Vec<_> = l.scan.kinds.iter().map(|k| (k.name.clone(), k.size, ACCENT)).collect();
        k.sort_by_key(|k| std::cmp::Reverse(k.1));
        f.render_widget(bars("File types on disk", k, right.width), right);
        // One bar for everything, split by how long ago it changed.
        let a = &l.scan.ages;
        let steps = [a.total - a.older[0].min(a.total), a.older[0] - a.older[1], a.older[1] - a.older[2], a.older[2] - a.older[3], a.older[3]];
        let [_, title, strip, key] = Layout::vertical([Constraint::Min(0), Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)]).areas(left);
        f.render_widget("When files last changed".bold(), title);
        let spans: Vec<Span> = steps.iter().zip(AGES).map(|(v, (c, _))| Span::styled("█".repeat((v * strip.width as u64 / a.total.max(1)) as usize), c)).collect();
        f.render_widget(Line::from(spans), strip);
        let legend = AGES.iter().flat_map(|(c, n)| [Span::styled("■", *c), Span::styled(format!("{} ", n.replace("last ", "").replace("over a year", "older").replace("90 days-1 year", "90 d-1 y").replace(" days", " d")), DIM)]);
        f.render_widget(Line::from(legend.collect::<Vec<_>>()), key);

        let pts: Vec<(f64, f64)> = l.history.iter().filter(|h| h["t"] == "scan").filter_map(|h| Some((h["time"].as_u64()? as f64, h["used"].as_u64()? as f64 / 1e9))).collect();
        if pts.len() < 2 {
            return f.render_widget(Paragraph::new("Used space over time appears here after the second scan.").fg(DIM), bottom);
        }
        let (x0, x1) = (pts[0].0, pts[pts.len() - 1].0);
        let (lo, hi) = pts.iter().fold((f64::MAX, 0f64), |a, p| (a.0.min(p.1), a.1.max(p.1)));
        let pad = ((hi - lo) * 0.15).max(hi * 0.01);
        let (lo, hi) = ((lo - pad).max(0.0), hi + pad);
        let gb = |v: f64| Line::from(size((v * 1e9) as u64)).fg(DIM);
        let line = Dataset::default().marker(Marker::Braille).graph_type(GraphType::Line).style(ACCENT).data(&pts);
        let chart = Chart::new(vec![line])
            .block(Block::new().title("Used space over time".bold()))
            .x_axis(Axis::default().style(Color::Indexed(238)).bounds([x0, x1]).labels([Line::from(ago(x0 as u64)).fg(DIM), Line::from(ago(x1 as u64)).fg(DIM)]))
            .y_axis(Axis::default().style(Color::Indexed(238)).bounds([lo, hi]).labels([gb(lo), gb((lo + hi) / 2.0), gb(hi)]))
            .legend_position(None);
        f.render_widget(chart, bottom);
    }

    fn draw_foot(&self, f: &mut Frame, area: Rect) {
        let [status, keys] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).horizontal_margin(1).areas(area);
        if let Some((t, ok, at)) = &self.toast && at.elapsed() < Duration::from_secs(5) {
            f.render_widget(Line::styled(t.clone(), Style::new().fg(if *ok { GOOD } else { BAD }).bold()), status);
        } else if !self.basket.is_empty() {
            let sel = without_nested(&self.basket);
            let total: u64 = sel.iter().map(|p| p.size).sum();
            f.render_widget(Line::from(vec![size(total).bold().fg(ACCENT), format!(" selected, {} {}. ", sel.len(), if sel.len() == 1 { "item" } else { "items" }).into(), "Press c to clean.".bold()]), status);
        }
        let hints: &[(&str, &str)] = match self.tab {
            FOLDERS => &[("space", "select"), ("enter", "open"), ("←", "back"), ("c", "clean"), ("p", "keep"), ("s", "scan"), ("tab", "next"), ("?", "help"), ("q", "quit")],
            CLEAN => &[("space", "select"), ("enter", "expand"), ("a", "all safe"), ("d", "age"), ("c", "clean"), ("p", "keep"), ("s", "scan"), ("tab", "next"), ("?", "help"), ("q", "quit")],
            _ => &[("space", "select"), ("c", "clean"), ("p", "keep"), ("s", "scan"), ("n", "add server"), ("[ ]", "server"), ("tab", "next"), ("?", "help"), ("q", "quit")],
        };
        let mut l = vec![];
        let mut used = 0;
        for (k, t) in hints {
            used += k.chars().count() + t.len() + 3;
            if used > keys.width as usize {
                break;
            }
            l.push(Span::styled(*k, Style::new().fg(ACCENT).bold()));
            l.push(Span::styled(format!(" {t}  "), DIM));
        }
        f.render_widget(Line::from(l), keys);
    }

    fn draw_popup(&self, f: &mut Frame) {
        let Some(p) = &self.popup else { return };
        let (title, lines, width): (&str, Vec<Line>, u16) = match p {
            Popup::Help => {
                let keys = [
                    ("↑ ↓  j k", "move"), ("space", "select or unselect"), ("enter  →", "open a group or folder"), ("←  backspace", "folder up"),
                    ("tab  1-6", "switch view"), ("[  ]", "switch server"), ("a", "select everything safe"), ("r", "back to the smart selection"), ("x  esc", "clear the selection"),
                    ("d", "age limit: 7, 30 or 90 days"), ("p", "always keep this, or allow it again"), ("c", "clean what is selected"),
                    ("s", "scan this server, or stop the scan"), ("S", "scan every server"), ("n", "add a server"), ("q", "quit"), ("mouse", "click, click again to open, scroll"),
                ];
                ("Keys", keys.iter().map(|(k, t)| Line::from(vec![Span::styled(format!("{k:<15}"), Style::new().fg(ACCENT).bold()), Span::raw(*t)])).collect(), 58)
            }
            Popup::Leave => ("Leave now?", vec!["A scan or cleanup is still running and would stop.".into(), "".into(), Line::from(vec!["y".bold().fg(BAD), " leave   ".into(), "any other key".bold(), " stay".into()])], 56),
            Popup::Confirm => {
                let sel = without_nested(&self.basket);
                let mut groups: BTreeMap<(&str, u64), (usize, u64, bool)> = BTreeMap::new();
                for p in &sel {
                    let title = if p.rule == "custom" { p.path.as_str() } else { p.title.as_str() };
                    let e = groups.entry((title, p.days)).or_insert((0, 0, p.safe));
                    (e.0, e.1) = (e.0 + 1, e.1 + p.size);
                }
                let mut g: Vec<_> = groups.into_iter().collect();
                g.sort_by_key(|x| std::cmp::Reverse(x.1.1));
                let total: u64 = sel.iter().map(|p| p.size).sum();
                let room = (f.area().height as usize).saturating_sub(12).max(1);
                let mut l = vec![Line::from(vec!["Free ".into(), size(total).bold().fg(ACCENT), format!(" on {}? ", self.current()["name"].as_str().unwrap_or("")).into(), "There is no trash to restore from.".fg(DIM)]), "".into()];
                let more = g.len().saturating_sub(room);
                for ((t, days), (n, v, safe)) in g.into_iter().take(room) {
                    let extra = if days > 0 { format!(", older than {days} days") } else if n > 1 { format!(", {n} items") } else { String::new() };
                    l.push(Line::from(vec![format!("{:>8}  ", size(v)).bold(), Span::styled(if safe { "safe  " } else { "check " }, if safe { GOOD } else { WARN }), tail(t, 44).into(), Span::styled(extra, DIM)]));
                }
                if more > 0 {
                    l.push(Line::styled(format!("and {more} more"), DIM));
                }
                if sel.iter().any(|p| !p.safe) {
                    l.push("".into());
                    l.push(Line::styled("Items marked check may not come back by themselves.", WARN));
                }
                l.push("".into());
                l.push(Line::from(vec!["y".bold().fg(BAD), " delete   ".into(), "any other key".bold(), " go back".into()]));
                ("Clean up", l, 92)
            }
            Popup::Add(form) => {
                let mark = |on: bool| Span::styled(if on { "▌ " } else { "  " }, ACCENT);
                let mut l = vec![Line::from(vec![mark(form.at == 0), format!("{:<15}", "Login").fg(DIM), format!("‹ {} ›", AUTHS[form.auth].1).bold()])];
                for (i, n) in form.fields().into_iter().enumerate() {
                    let on = form.at == i + 1;
                    let shown = if n >= 5 { "•".repeat(form.text[n].chars().count()) } else { tail(&form.text[n], 40) };
                    let hint = match n {
                        _ if !shown.is_empty() || on => "",
                        2 => "your ssh default",
                        3 => "22",
                        4 => "~/.ssh/id_ed25519",
                        5 if form.auth == 2 => "passphrase, if the key has one",
                        6 => "only if sudo asks for one",
                        _ => "",
                    };
                    l.push(Line::from(vec![mark(on), format!("{:<15}", FIELDS[n]).fg(DIM), shown.into(), Span::styled(if on { "█" } else { "" }, ACCENT), Span::styled(hint, FAINT)]));
                }
                l.push("".into());
                l.push(Line::from(vec!["enter".bold().fg(ACCENT), " save and scan   ".into(), "esc".bold(), " cancel".into()]));
                ("Add a server", l, 66)
            }
        };
        let area = f.area();
        let (w, h) = ((width + 4).min(area.width), (lines.len() as u16 + 4).min(area.height));
        let r = Rect { x: (area.width - w) / 2, y: (area.height - h) / 2, width: w, height: h };
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(ACCENT).title(format!(" {title} ").bold()).title_alignment(Alignment::Left).padding(Padding::uniform(1));
        f.render_widget(Clear, r);
        f.render_widget(Paragraph::new(lines).block(block), r);
    }
}

fn hand(path: &str, size: u64) -> Pick {
    Pick { rule: "custom".into(), path: path.into(), title: "Picked by hand".into(), safe: false, days: 0, size }
}

/// The disk with the least room, as (percent, disk). Partitions such as /boot only count when nothing else is there.
fn fullest(summary: &Value) -> Option<(f64, &Value)> {
    let all = summary["disks"].as_array()?;
    let pct = |d: &Value| {
        let n = |k: &str| d[k].as_f64().unwrap_or(0.0);
        100.0 * n("used") / (n("used") + n("avail")).max(1.0)
    };
    let big: Vec<&Value> = all.iter().filter(|d| d["total"].as_u64() >= Some(5_000_000_000)).collect();
    let list = if big.is_empty() { all.iter().collect() } else { big };
    list.into_iter().map(|d| (pct(d), d)).max_by(|a, b| a.0.total_cmp(&b.0))
}

pub fn run(cfg: hub::Config) -> Result<(), Error> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        return Err(Error::other("the terminal screen needs a terminal, for example: ssh -t host diskbroom tui"));
    }
    let (client, own) = connect(cfg)?;
    let (tx, rx) = channel();
    let (wake, woken) = channel();
    let mut app = App::new(client.clone(), own, tx.clone(), wake);
    let keys = tx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if keys.send(Msg::Input(e)).is_err() {
                return;
            }
        }
    });
    std::thread::spawn(move || poll(&client, &tx, &woken));

    let mut term = ratatui::try_init()?;
    let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    let mut r = Ok(());
    while !app.quit && r.is_ok() {
        r = term.draw(|f| app.draw(f)).map(|_| ());
        // Nothing is drawn until something happens. A message on screen needs one more frame to go away.
        let first = if app.toast.is_some() { rx.recv_timeout(Duration::from_secs(5)).ok() } else { rx.recv().ok() };
        if app.toast.as_ref().is_some_and(|t| t.2.elapsed() >= Duration::from_secs(5)) {
            app.toast = None;
        }
        first.into_iter().chain(rx.try_iter()).for_each(|m| app.take(m));
    }
    let _ = execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();
    r
}

/// Asks for the state often while something runs, and seldom otherwise.
fn poll(client: &Client, tx: &Sender<Msg>, woken: &Receiver<()>) {
    let mut before = Value::Null;
    loop {
        let r = client.get("state");
        let busy = r.as_ref().is_ok_and(|v| v["servers"].as_array().into_iter().flatten().any(|s| s["status"]["phase"] != "idle"));
        let same = r.as_ref().is_ok_and(|v| *v == before);
        if !same {
            before = r.clone().unwrap_or_default();
            if tx.send(Msg::State(r)).is_err() {
                return;
            }
        }
        let _ = woken.recv_timeout(Duration::from_secs(if busy { 1 } else { 10 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app() -> (App, Receiver<Msg>) {
        let (tx, rx) = channel();
        let client = Client { addr: ([127, 0, 0, 1], 9).into(), token: String::new() };
        let mut app = App::new(client, true, tx, channel().0);
        let t = now();
        let disk = json!({"mount": "/", "total": 100_000_000_000u64, "used": 90_000_000_000u64, "avail": 10_000_000_000u64});
        app.state = json!({"servers": [{"id": "a", "name": "web", "status": {"phase": "idle"},
            "summary": {"time": t, "os": "Ubuntu", "files": 5, "safe": 5, "review": 6, "cats": {"dev": 5}, "disks": [disk]}}]});
        let scan = json!({"root": true, "wsl": true, "ages": {"total": 100, "older": [80, 60, 40, 20]}, "kinds": [{"name": "Logs", "size": 5}],
            "groups": [
                {"id": "dev-caches", "cat": "dev", "title": "Caches", "why": "w", "safe": true, "items": [{"path": "/home/u/.npm", "size": 5_000_000, "last": t}]},
                {"id": "ai-logs", "cat": "ai", "title": "Logs", "why": "w", "safe": true, "items": [{"path": "/tmp/claude-1", "size": 9, "last": t, "older": [8, 6, 0]}]},
                {"id": "ai-worktrees", "cat": "ai", "title": "Trees", "why": "w", "safe": false, "items": [{"path": "/home/u/w", "size": 7, "last": 0, "blocked": "has uncommitted changes"}]}],
            "top": [{"path": "/home/u/big", "size": 7, "last": t}],
            "trees": [{"n": "/", "s": 100, "c": [{"n": "home", "s": 90, "m": t, "a": 1, "c": [{"n": "ü\u{1b}[31m文件", "s": 9, "c": []}]}, {"n": "f", "s": 3}]}]});
        let pick = json!({"rule": "dev-caches", "cat": "dev", "path": "/home/u/.npm", "title": "Caches", "safe": true, "days": 0, "size": 5_000_000, "on": true, "reasons": ["large"]});
        let history = vec![json!({"t": "scan", "time": t - 9999, "used": 80_000_000_000u64}), json!({"t": "clean", "time": t - 99, "freed": 5, "items": [1]}), json!({"t": "scan", "time": t, "used": 90_000_000_000u64})];
        let loaded = Loaded { key: ("a".into(), t), scan: serde_json::from_value(scan).unwrap(), plan: json!({"picks": [pick], "keep": [], "growing": []}), history };
        app.take(Msg::Loaded(Ok(Box::new(loaded))));
        (app, rx)
    }
    fn press(a: &mut App, keys: &str) {
        for c in keys.chars() {
            a.rows = a.build_rows();
            a.take(Msg::Input(Event::Key(KeyEvent::new(if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) }, KeyModifiers::NONE))));
        }
    }
    fn screen(a: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| a.draw(f)).unwrap();
        t.backend().to_string()
    }

    #[test]
    fn every_view_draws_at_every_size() {
        let (mut a, _rx) = app();
        for popup in ["", "?", "n", "c"] {
            for tab in "123456".chars() {
                press(&mut a, &tab.to_string());
                press(&mut a, popup);
                for (w, h) in [(1, 1), (40, 12), (60, 24), (96, 20), (130, 40), (300, 90)] {
                    screen(&mut a, w, h);
                }
                a.popup = None;
            }
        }
        press(&mut a, "3\n");
        assert!(!screen(&mut a, 130, 40).contains('\u{1b}'), "file names cannot send terminal codes");
        assert_eq!(a.here().unwrap().0, "/home");
        press(&mut a, "1");
        let s = screen(&mut a, 130, 40);
        assert!(s.contains("Caches  /home/u/.npm") && s.contains("5.00 MB selected") && s.contains("Windows drives"), "{s}");
    }

    #[test]
    fn selects_ages_and_never_what_is_blocked() {
        let (mut a, _rx) = app();
        assert_eq!(a.basket.len(), 1);
        press(&mut a, "xa");
        assert_eq!(a.basket.values().map(|p| (p.days, p.size)).collect::<Vec<_>>(), [(30, 6), (0, 5_000_000)]);
        press(&mut a, "d");
        assert!(a.basket.values().all(|p| p.days == 0), "nothing is older than 90 days");
        // The last group holds only a blocked worktree.
        press(&mut a, "x2G ");
        assert!(a.basket.is_empty());
        press(&mut a, "3g ");
        assert_eq!(a.basket.values().next().unwrap().path, "/home");
    }

    #[test]
    fn deletes_only_after_y() {
        let (mut a, rx) = app();
        press(&mut a, "c\n");
        assert!(a.popup.is_none() && !a.basket.is_empty());
        press(&mut a, "cy");
        // Nobody listens on that port, so the request fails, which shows that one was sent.
        assert!(a.basket.is_empty() && matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(Msg::Done(Err(_)))));
    }

    #[test]
    fn a_folder_and_its_content_count_once() {
        let b = ["/a", "/a/b", "/ab"].map(|p| (("custom".to_string(), p.to_string()), hand(p, 1)));
        assert_eq!(without_nested(&b.into()).iter().map(|p| p.path.as_str()).collect::<Vec<_>>(), ["/a", "/ab"]);
    }

    #[test]
    fn talks_to_its_own_hub_and_then_to_a_running_one() {
        let data = std::env::temp_dir().join(format!("diskbroom-tui-{}", std::process::id()));
        let cfg = hub::Config { listen: "127.0.0.1:0".into(), data: data.clone(), login: true, hosts: vec![] };
        let (c, own) = connect(cfg.clone()).unwrap();
        assert!(own && c.get("state").unwrap()["servers"][0]["auth"] == "local");
        assert_eq!(c.call("servers", Some(&json!({"name": "x", "host": "-bad"}))).unwrap_err(), "The host may contain letters, digits, dots, dashes and colons.");
        std::fs::write(data.join(hub::ADDRESS), c.addr.to_string()).unwrap();
        assert!(!connect(cfg).unwrap().1);
        std::fs::remove_dir_all(data).unwrap();
    }
}
