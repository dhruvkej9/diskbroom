//! The terminal screen. It talks to the same local API as the web page, so both always show the same thing.

use crate::{hub, rules, smart};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{self, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Axis, Block, BorderType, Chart, Clear, Dataset, GraphType, Padding, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Error, IsTerminal, Read, Write};
use std::mem::ManuallyDrop;
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// The 256-color palette works over ssh, where a terminal seldom says that it can do more.
// These read on dark and on light backgrounds.
const ACCENT: Color = Color::Indexed(36);
const DIM: Color = Color::Indexed(245);
const FAINT: Color = Color::Indexed(243);
const GOOD: Color = Color::Indexed(35);
const WARN: Color = Color::Indexed(172);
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
        5400..172_800 => format!("{} h ago", s / 3600),
        _ if s < 60 * 86400 => format!("{} days ago", s / 86400),
        _ if s < 730 * 86400 => format!("{} months ago", s / (30 * 86400)),
        _ => format!("{} years ago", s / (365 * 86400)),
    }
}

fn took(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms} ms"),
        1000..90_000 => format!("{:.1} s", ms as f64 / 1000.0),
        _ => format!("{} min {} s", ms / 60_000, ms / 1000 % 60),
    }
}

/// What kind of scan it was, its time from the request to the answer, and why everything was read.
fn how_scanned(v: &Value) -> String {
    let Some(quick) = v["quick"].as_bool() else { return String::new() };
    let time = v["total_ms"].as_u64().or(v["ms"].as_u64()).map_or(String::new(), |ms| format!(" in {}", took(ms)));
    let why = v["why"].as_str().filter(|w| !w.is_empty()).map_or(String::new(), |w| format!(", because {}", plain(w)));
    format!("{} scan{time}{why}", if quick { "quick" } else { "full" })
}

/// Columns a text takes on screen. Chinese letters and emoji take two.
fn width(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { Span::raw(s).width() }
}

/// Control characters never reach the terminal, and nothing may turn the direction of a name.
fn plain(s: &str) -> Cow<'_, str> {
    let odd = |c: char| c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    // Terminals disagree on the width of joined emoji, so their parts stand side by side.
    let joint = |c: char| matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}');
    if s.contains(|c| odd(c) || joint(c)) { s.replace(joint, "").replace(odd, "?").into() } else { s.into() }
}

fn cut(s: &str, room: usize, keep_end: bool) -> String {
    let s = plain(s);
    if width(&s) <= room {
        return s.into_owned();
    }
    let span = Span::raw(&*s);
    let parts: Vec<&str> = span.styled_graphemes(Style::new()).map(|g| g.symbol).collect();
    let mut used = 1;
    let mut fits = |g: &&&str| {
        used += width(g);
        used <= room
    };
    match keep_end {
        _ if room == 0 => String::new(),
        true => {
            let n = parts.iter().rev().take_while(&mut fits).count();
            format!("…{}", parts[parts.len() - n..].concat())
        }
        false => {
            let n = parts.iter().take_while(&mut fits).count();
            format!("{}…", parts[..n].concat())
        }
    }
}

/// Cuts from the left, because the end of a path says the most.
fn tail(s: &str, room: usize) -> String {
    cut(s, room, true)
}

fn level(pct: f64) -> Color {
    if pct >= 90.0 { BAD } else if pct >= 75.0 { WARN } else { GOOD }
}

/// Cuts from the right, or shortens the path when `s` is "title  /path".
fn fit(s: &str, room: usize) -> String {
    if let Some((title, path)) = s.split_once("  /") {
        let used = width(title) + 2;
        if used + 8 < room {
            return format!("{title}  {}", tail(&format!("/{path}"), room - used));
        }
    }
    cut(s, room, false)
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
    vec![Span::styled("━".repeat(on), level(pct)), Span::styled("─".repeat(width - on), Color::Indexed(238))]
}

/* ---- Talking to the hub ---- */

#[derive(Clone)]
struct Client {
    addr: SocketAddr,
    token: String,
}

impl Client {
    fn call(&self, path: &str, body: Option<&Value>) -> Result<Vec<u8>, String> {
        self.ask(if body.is_some() { "POST" } else { "GET" }, path, body, 20)
    }
    fn ask(&self, method: &str, path: &str, body: Option<&Value>, timeout_secs: u64) -> Result<Vec<u8>, String> {
        let run = || -> Result<Vec<u8>, Error> {
            let mut c = TcpStream::connect_timeout(&self.addr, Duration::from_secs(3))?;
            c.set_read_timeout(Some(Duration::from_secs(timeout_secs)))?;
            let body = body.map_or(String::new(), Value::to_string);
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
    fn get_timeout(&self, path: &str, timeout_secs: u64) -> Result<Value, String> {
        serde_json::from_slice(&self.ask("GET", path, None, timeout_secs)?).map_err(|e| e.to_string())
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
    let hub = std::thread::spawn(move || hub::serve(own, Some(tx)));
    let Ok(addr) = rx.recv_timeout(Duration::from_secs(10)) else {
        let why = if hub.is_finished() { hub.join().ok().and_then(Result::err) } else { None };
        return Err(why.unwrap_or_else(|| Error::other("could not start the hub")));
    };
    Ok((Client { addr, token }, true))
}

/* ---- Data ---- */

#[derive(Deserialize, Default)]
struct Scan {
    #[serde(default)]
    wsl: bool,
    root: bool,
    #[serde(default)]
    unreadable: u64,
    #[serde(default)]
    closed: Vec<String>,
    #[serde(default)]
    tracks_use: bool,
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
    u: i64,
    #[serde(default)]
    a: usize,
    #[serde(default)]
    f: u64,
    c: Option<Vec<Tree>>,
}

/// A server and the name of its scan result.
type Key = (String, String);

struct Loaded {
    key: Key,
    scan: Scan,
    plan: Value,
    history: Vec<Value>,
}

enum Msg {
    Input(Event),
    State(Result<Value, String>),
    Loaded(Key, Result<Box<Loaded>, String>),
    /// Suggestions of one server, by its id.
    Plan(String, Value),
    /// A close look at one folder: the scan it belongs to, path, content and how many folders in it stayed closed.
    Look(Key, String, Result<(Vec<Tree>, u64), String>),
    Hosts(Vec<Value>),
    /// The id of a new server.
    Added(Result<String, String>),
    /// The history of a server after a cleanup.
    Cleaned(String, Vec<Value>),
    Done(Result<String, String>),
    Signal(i32),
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
    /// Servers from the SSH config and Tailscale that are not added yet.
    hosts: Vec<Value>,
    /// Sent and not answered yet.
    sent: bool,
    error: String,
}
const FIELDS: [&str; 7] = ["Name", "Host", "User", "Port", "Key file", "Password", "Sudo password"];
const AUTHS: [(&str, &str); 4] = [
    ("auto", "SSH config, agent or Tailscale"),
    ("password", "Password"),
    ("key", "Private key"),
    ("local", "This machine"),
];
impl Form {
    /// Rows the cursor can stand on: the login type, the text fields, the known servers.
    fn len(&self) -> usize {
        1 + self.fields().len() + self.hosts.len()
    }
    /// The text the cursor is in.
    fn field(&mut self) -> Option<&mut String> {
        let n = *self.fields().get(self.at.checked_sub(1)?)?;
        Some(&mut self.text[n])
    }
    /// Fills the form when the cursor is on a known server.
    fn take_host(&mut self) -> bool {
        let Some(h) = self.at.checked_sub(1 + self.fields().len()).and_then(|i| self.hosts.get(i)) else { return false };
        for (i, k) in [(0, "name"), (1, "host")] {
            self.text[i] = h[k].as_str().unwrap_or("").into();
        }
        (self.auth, self.at) = (0, 1);
        true
    }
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
    Add(Box<Form>),
    Leave,
    /// Id and name of the server to take off the list.
    Remove(String, String),
}

/// A yes counts only after the question was on screen this long, so typed or pasted text such as "cycle" never answers it.
const READ: Duration = Duration::from_millis(400);

/// Everything the rows depend on: tab, filter, folder order, age, open folder and a counter for the data.
type View = (usize, String, bool, usize, Vec<String>, u64);

struct App {
    client: Client,
    tx: Sender<Msg>,
    wake: Sender<()>,
    /// The hub ends with this program.
    own_hub: bool,
    state: Value,
    server: usize,
    loaded: Option<Box<Loaded>>,
    loading: Option<Key>,
    tab: usize,
    cursor: [usize; 6],
    offset: usize,
    opened: HashSet<String>,
    at: Vec<String>,
    days: usize,
    basket: BTreeMap<(String, String), Pick>,
    popup: Option<Popup>,
    /// When the popup was first on screen, and how far it is scrolled.
    shown: Option<Instant>,
    scroll: usize,
    /// A message, whether it is good news, and when it goes away.
    toast: Option<(String, bool, Instant)>,
    rows: Vec<Row>,
    view: Option<View>,
    data: u64,
    /// Paths cleaned since the last scan of this server.
    gone: HashSet<String>,
    kept: Vec<String>,
    /// The server to go to once it is in the list.
    want: Option<String>,
    /// Server and time of a cleanup whose result was not shown yet.
    cleaning: Option<(String, u64)>,
    /// The window is too small to show anything.
    hidden: bool,
    suspend: bool,
    list_area: Rect,
    tab_areas: Vec<Rect>,
    server_areas: Vec<Rect>,
    /// The server at the top of the side list.
    first_server: usize,
    /// Places that act like a key when clicked.
    buttons: Vec<(Rect, KeyEvent)>,
    /// Rows of the form, and the frame of the open popup.
    form_areas: Vec<(Rect, usize)>,
    popup_area: Rect,
    crumbs: Vec<(Rect, usize)>,
    mouse: Position,
    drag: Option<Drag>,
    /// Text that rows must contain, and whether it is being typed.
    filter: String,
    typing: bool,
    by_count: bool,
    looks: HashMap<String, Vec<Tree>>,
    looking: Option<String>,
    quit: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Scrollbar,
    /// Every row passed gets this mark.
    Mark(bool),
}

fn join(path: &str, name: &str) -> String {
    format!("{}/{name}", path.trim_end_matches('/'))
}

/// A folder and something inside it count once.
fn without_nested(basket: &BTreeMap<(String, String), Pick>) -> Vec<&Pick> {
    let whole: HashSet<&str> = basket.values().filter(|p| p.days == 0 && !p.path.is_empty()).map(|p| p.path.as_str()).collect();
    let inside = |p: &str| p.match_indices('/').any(|(i, _)| i > 0 && whole.contains(&p[..i]));
    basket.values().filter(|p| !inside(&p.path)).collect()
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
            opened: HashSet::new(),
            at: vec![],
            days: 1,
            basket: BTreeMap::new(),
            popup: None,
            shown: None,
            scroll: 0,
            toast: None,
            rows: vec![],
            view: None,
            data: 0,
            gone: HashSet::new(),
            kept: vec![],
            want: None,
            cleaning: None,
            hidden: false,
            suspend: false,
            list_area: Rect::default(),
            tab_areas: vec![],
            server_areas: vec![],
            first_server: 0,
            buttons: vec![],
            form_areas: vec![],
            popup_area: Rect::default(),
            crumbs: vec![],
            mouse: Position::default(),
            drag: None,
            filter: String::new(),
            typing: false,
            by_count: false,
            looks: HashMap::new(),
            looking: None,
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
        self.toast = Some((text.into(), ok, Instant::now() + Duration::from_secs(if ok { 5 } else { 10 })));
    }
    fn open(&mut self, p: Popup) {
        (self.popup, self.shown, self.scroll) = (Some(p), None, 0);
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
        let (id, summary) = (self.id(), &self.current()["summary"]);
        // A hub before 1.0.1 only tells the time.
        let rev = summary["rev"].as_str().map_or_else(|| summary["time"].as_u64().map_or(String::new(), |t| t.to_string()), Into::into);
        if self.loaded.as_ref().is_some_and(|l| l.key.0 != id) {
            (self.loaded, self.at, self.cursor, self.offset) = (None, vec![], [0; 6], 0);
            self.basket.clear();
            self.opened.clear();
            self.filter.clear();
            self.looks.clear();
            (self.kept, self.looking) = (vec![], None);
            self.data += 1;
            // The question was about the other server.
            if matches!(self.popup, Some(Popup::Confirm)) {
                self.popup = None;
            }
        }
        let gone: HashSet<String> = self.current()["gone"].as_array().into_iter().flatten().filter_map(|g| Some(g.as_str()?.to_string())).collect();
        if gone != self.gone {
            self.gone = gone;
            self.data += 1;
        }
        let key = (id, rev);
        if key.1.is_empty() {
            // An answer about the server that was open before must not appear here.
            self.loading = None;
            return;
        }
        if self.loaded.as_ref().is_some_and(|l| l.key == key) || self.loading.as_ref() == Some(&key) {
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
            Msg::Loaded(key.clone(), run())
        });
    }

    fn take(&mut self, m: Msg) {
        match m {
            Msg::Input(Event::Key(k)) if k.kind != KeyEventKind::Release => self.key(k),
            Msg::Input(Event::Mouse(m)) => self.mouse(m),
            Msg::Input(Event::Paste(t)) => {
                let t = t.chars().filter(|c| !c.is_control());
                match &mut self.popup {
                    Some(Popup::Add(f)) => f.field().into_iter().for_each(|s| s.extend(t.clone())),
                    None if self.typing => self.filter.extend(t),
                    _ => {}
                }
            }
            Msg::Input(_) => {}
            // The same path exists on other servers too, and an older scan may have seen it differently.
            Msg::Look(key, ..) if self.loaded.as_ref().is_none_or(|l| l.key != key) => {}
            Msg::Look(_, path, r) => {
                if self.looking.as_ref() == Some(&path) {
                    self.looking = None;
                }
                self.data += 1;
                match r {
                    Ok((kids, closed)) => {
                        if closed > 0 {
                            self.say(format!("{} folders in {path} could not be read, so its totals are not complete", count(closed)), false);
                        }
                        self.looks.insert(path, kids);
                    }
                    Err(e) => {
                        self.looks.insert(path, vec![]);
                        self.say(e, false);
                    }
                }
                self.look();
            }
            Msg::Hosts(all) => {
                let known: Vec<String> = self.servers().iter().filter_map(|s| Some(s["host"].as_str()?.to_string())).collect();
                if let Some(Popup::Add(f)) = &mut self.popup {
                    f.hosts = all.into_iter().filter(|h| !known.iter().any(|k| h["host"] == k.as_str())).collect();
                }
            }
            Msg::Added(r) => match (r, &mut self.popup) {
                (Ok(id), p) => {
                    if matches!(p, Some(Popup::Add(_))) {
                        *p = None;
                    }
                    self.want = Some(id);
                    self.find_server(&self.id());
                    self.say("Server added, first scan started.", true);
                }
                // What was typed stays, to be corrected.
                (Err(e), Some(Popup::Add(f))) => (f.sent, f.error) = (false, e),
                (Err(e), _) => self.say(e, false),
            },
            Msg::Cleaned(id, history) => self.cleaned(&id, history),
            Msg::State(Ok(v)) => {
                let id = self.id();
                self.state = v;
                self.find_server(&id);
                if let Some((id, _)) = &self.cleaning
                    && self.servers().iter().any(|s| s["id"] == id.as_str() && s["status"]["phase"] != "clean")
                {
                    let id = id.clone();
                    self.spawn(move |c| {
                        let h = c.get(&format!("servers/{id}/history")).ok().and_then(|h| h.as_array().cloned());
                        Msg::Cleaned(id, h.unwrap_or_default())
                    });
                }
            }
            Msg::State(Err(e)) => self.say(e, false),
            // A slow answer about another server or an older scan.
            Msg::Loaded(key, _) if self.loading.as_ref() != Some(&key) => {}
            Msg::Loaded(_, r) => {
                self.loading = None;
                match r {
                    Ok(l) => {
                        // A new scan of the same server keeps what was selected by hand.
                        let again = self.loaded.replace(l).is_some();
                        self.looks.clear();
                        self.looking = None;
                        // The question was about the older scan.
                        if matches!(self.popup, Some(Popup::Confirm)) {
                            self.popup = None;
                            self.say("There is a newer scan. Look at the selection again.", false);
                        }
                        self.keep();
                        if again { self.refresh_basket() } else { self.pick_smart() }
                        // The open folder can be gone. What the scan left out is read again.
                        while self.here().is_none() && self.at.pop().is_some() {}
                        self.look();
                    }
                    Err(e) => self.say(e, false),
                }
            }
            Msg::Plan(id, p) => {
                if let Some(l) = self.loaded.as_mut().filter(|l| l.key.0 == id) {
                    l.plan = p;
                    self.keep();
                    self.basket.retain(|_, p| !smart::is_kept(&self.kept, &p.rule, &p.path));
                }
            }
            Msg::Signal(_) => {}
            Msg::Done(Ok(t)) if t.is_empty() => {}
            Msg::Done(Ok(t)) => self.say(t, true),
            Msg::Done(Err(e)) => self.say(e, false),
        }
    }

    /// Goes to the wanted server once it is in the list. Until then `now` stays open, or what takes its place.
    fn find_server(&mut self, now: &str) {
        let at = |id: &str| self.servers().iter().position(|s| s["id"] == id);
        let wanted = self.want.as_deref().and_then(at);
        self.server = wanted.or_else(|| at(now)).unwrap_or(self.server.min(self.servers().len().saturating_sub(1)));
        if wanted.is_some() {
            self.want = None;
        }
        self.load();
    }

    /// Says what a cleanup did, and why something stayed.
    fn cleaned(&mut self, id: &str, history: Vec<Value>) {
        let Some(start) = self.cleaning.as_ref().filter(|c| c.0 == id).map(|c| c.1) else { return };
        // Without an entry the cleanup still runs, and the next change of state asks again.
        let Some(h) = history.iter().rev().find(|h| h["t"] == "clean" && h["time"].as_u64() >= Some(start)) else { return };
        self.cleaning = None;
        let (text, ok) = outcome(h);
        self.say(text, ok);
        if let Some(l) = self.loaded.as_mut().filter(|l| l.key.0 == id) {
            l.history = history;
            self.data += 1;
        }
    }

    /// Reads the "always keep" list out of new suggestions.
    fn keep(&mut self) {
        let list = self.loaded.as_ref().and_then(|l| l.plan["keep"].as_array());
        self.kept = list.into_iter().flatten().filter_map(|k| Some(k.as_str()?.to_string())).collect();
        self.data += 1;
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
        l.plan["picks"].as_array().into_iter().flatten().map(one).filter(|(p, _)| !self.gone(&p.rule, &p.path)).collect()
    }
    /// Starts with the smart selection in the basket.
    fn pick_smart(&mut self) {
        let on: Vec<Pick> = self.smart_picks().into_iter().filter(|(_, v)| v["on"] == true).map(|(p, _)| p).collect();
        self.basket.extend(on.into_iter().map(|p| ((p.rule.clone(), p.path.clone()), p)));
    }

    /// Drops what a new scan no longer offers and updates the sizes of the rest. The age limit somebody chose stays.
    fn refresh_basket(&mut self) {
        let old = std::mem::take(&mut self.basket);
        let l = self.loaded.as_ref().unwrap();
        let mut now: HashMap<(&str, &str), (&smart::Group, &smart::Item)> = HashMap::new();
        now.extend(l.scan.groups.iter().flat_map(|g| g.items.iter().map(move |i| ((g.id.as_str(), i.path.as_str()), (g, i)))));
        let smart: HashMap<_, _> = self.smart_picks().into_iter().map(|(p, _)| ((p.rule.clone(), p.path.clone()), p)).collect();
        self.basket = old.into_iter().filter_map(|(k, p)| {
            let fresh = match now.get(&(k.0.as_str(), k.1.as_str())) {
                // The scan has no check for these: the file can be another one by now, so it has to be picked again.
                _ if k.0 == "custom" => None,
                Some((g, i)) => self.item_pick(g, i, DAYS.iter().position(|d| *d == p.days).unwrap_or(self.days)),
                None => smart.get(&k).cloned(),
            };
            Some((k, fresh?))
        }).collect();
    }

    /// Cleaned since the last scan.
    fn gone(&self, rule: &str, path: &str) -> bool {
        if self.gone.is_empty() {
            return false;
        }
        if path.is_empty() {
            return self.gone.contains(&format!("rule:{rule}"));
        }
        self.gone.contains(path) || path.match_indices('/').any(|(i, _)| self.gone.contains(&path[..i]))
    }

    fn item_pick(&self, g: &smart::Group, i: &smart::Item, age: usize) -> Option<Pick> {
        let (size, days) = i.older.map_or((i.size, 0), |o| (o[age], DAYS[age]));
        (i.blocked.is_none() && size > 0 && !self.gone(&g.id, &i.path) && !smart::is_kept(&self.kept, &g.id, &i.path)).then(|| Pick {
            rule: g.id.clone(),
            path: i.path.clone(),
            title: g.title.clone(),
            safe: g.safe,
            days,
            size,
        })
    }

    /// Makes the rows fit the current view. Moving the cursor alone builds nothing.
    fn sync(&mut self) {
        let view = (self.tab, self.filter.clone(), self.by_count, self.days, self.at.clone(), self.data);
        if self.view.as_ref() != Some(&view) {
            self.rows = self.build_rows();
            self.view = Some(view);
        }
        self.cursor[self.tab] = self.cursor[self.tab].min(self.rows.len().saturating_sub(1));
    }

    fn build_rows(&self) -> Vec<Row> {
        let mut rows = self.all_rows();
        if !self.filter.is_empty() {
            let want = self.filter.to_lowercase();
            rows.retain(|r| r.name.to_lowercase().contains(&want));
        }
        rows
    }

    fn all_rows(&self) -> Vec<Row> {
        let used = |t: i64, swept: bool| match (t, self.loaded.as_ref().is_some_and(|l| l.scan.tracks_use) && !swept) {
            (..=0, _) => String::new(),
            (t, true) => format!("used {}", ago(t as u64)),
            (t, false) => format!("changed {}", ago(t as u64)),
        };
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
                    .map(|(n, g)| (n, g.items.iter().filter_map(|i| self.item_pick(g, i, self.days)).map(|p| p.size).sum())).collect();
                groups.sort_unstable_by_key(|(n, s)| (!l.scan.groups[*n].safe, std::cmp::Reverse(*s)));
                let top = groups.iter().map(|g| g.1).max().unwrap_or(1).max(1);
                for (n, total) in groups {
                    let g = &l.scan.groups[n];
                    let single = g.items.iter().all(|i| i.path.is_empty());
                    let open = self.opened.contains(&g.id);
                    rows.push(Row {
                        open: (!single).then_some(open),
                        dot: Some(cat(&g.cat).0),
                        tag: Some(g.safe),
                        note: if single { g.items.first().and_then(|i| i.note.clone()).unwrap_or_default() } else { g.why.clone() },
                        share: total as f64 / top as f64,
                        ..Row::new(Act::Group(n), &g.title, total)
                    });
                    if !(open || !self.filter.is_empty()) || single {
                        continue;
                    }
                    let mut items: Vec<(&smart::Item, Option<Pick>)> = g.items.iter()
                        .filter(|i| !self.gone(&g.id, &i.path))
                        .map(|i| (i, self.item_pick(g, i, self.days)))
                        .collect();
                    items.sort_unstable_by_key(|(_, p)| std::cmp::Reverse(p.as_ref().map_or(0, |x| x.size)));
                    for (i, pick) in items {
                        let note = match &i.blocked {
                            Some(b) => format!("kept: {b}"),
                            None if smart::is_kept(&self.kept, &g.id, &i.path) => "you always keep this".into(),
                            None if i.older.is_some() && pick.is_none() => format!("nothing older than {} days", DAYS[self.days]),
                            None => used(i.last, i.swept),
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
                let weight = |k: &Tree| if self.by_count { k.f.max(1) } else { k.s };
                let mut kids: Vec<&Tree> = kids.iter().collect();
                kids.sort_by_key(|k| std::cmp::Reverse(weight(k)));
                let top = kids.first().map_or(1, |k| weight(k)).max(1);
                for k in kids {
                    let full = if path.is_empty() { k.n.clone() } else { join(&path, &k.n) };
                    if self.gone("custom", &full) {
                        continue;
                    }
                    let act = if k.c.is_some() { Act::Dir(k.n.clone()) } else { Act::Pick(hand(&full, k.s)) };
                    rows.push(Row {
                        open: k.c.as_ref().map(|_| false),
                        dot: Some(AGES[k.a.min(4)].0),
                        note: [if k.f > 0 { format!("{} {}  ", count(k.f), if k.f == 1 { "file" } else { "files" }) } else { String::new() }, used(if k.u > 0 { k.u } else { k.m }, k.u == 0)].concat(),
                        share: weight(k) as f64 / top as f64,
                        ..Row::new(act, &k.n, k.s)
                    });
                }
            }
            FILES => {
                let top = l.scan.top.first().map_or(1, |f| f.size.max(1));
                for f in l.scan.top.iter().filter(|f| !self.gone("custom", &f.path)) {
                    rows.push(Row { path: true, note: used(f.last, false), share: f.size as f64 / top as f64, ..Row::new(Act::Pick(hand(&f.path, f.size)), &f.path, f.size) });
                }
            }
            HISTORY => {
                for h in l.history.iter().rev() {
                    let when = ago(h["time"].as_u64().unwrap_or(0));
                    if h["t"] == "clean" {
                        let items = h["items"].as_array().map_or(0, Vec::len);
                        let row = Row::new(Act::None, format!("Cleaned {items} {}", if items == 1 { "item" } else { "items" }), h["freed"].as_u64().unwrap_or(0));
                        let (text, ok) = outcome(h);
                        rows.push(Row { dot: Some(if ok { GOOD } else { WARN }), note: if ok { when } else { format!("{when}. {text}") }, ..row });
                    } else {
                        let row = Row::new(Act::None, format!("Scan, {} files", count(h["files"].as_u64().unwrap_or(0))), h["used"].as_u64().unwrap_or(0));
                        let how = how_scanned(h);
                        rows.push(Row { dot: Some(FAINT), note: if how.is_empty() { when } else { format!("{when}. {how}") }, ..row });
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
            path = if path.is_empty() { n.clone() } else { join(&path, n) };
            let below = kids.iter().find(|k| k.n == *n).and_then(|t| t.c.as_deref());
            kids = self.looks.get(&path).filter(|k| !k.is_empty()).map(Vec::as_slice).or(below)?;
        }
        Some((path, kids))
    }

    /// The scan keeps only larger things. This reads everything in the open folder.
    fn look(&mut self) {
        let Some((path, _)) = self.here().filter(|_| !self.at.is_empty()) else { return };
        if path.is_empty() || self.looks.contains_key(&path) || self.looking.is_some() {
            return;
        }
        #[derive(Deserialize)]
        struct Found {
            node: Option<Tree>,
            #[serde(default)]
            unreadable: u64,
            error: Option<String>,
        }
        self.looking = Some(path.clone());
        let Some(key) = self.loaded.as_ref().map(|l| l.key.clone()) else { return };
        self.data += 1;
        self.spawn(move |c| {
            let run = || {
                let raw = c.call(&format!("servers/{}/folder", key.0), Some(&json!({"path": path})))?;
                let f: Found = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                f.node.and_then(|n| n.c).map(|c| (c, f.unreadable)).ok_or(f.error.unwrap_or_default())
            };
            Msg::Look(key.clone(), path.clone(), run())
        });
    }

    fn row_picks(&self, act: &Act) -> Vec<Pick> {
        match act {
            Act::Pick(p) => vec![p.clone()],
            Act::Group(n) => {
                let g = &self.loaded.as_ref().unwrap().scan.groups[*n];
                g.items.iter().filter_map(|i| self.item_pick(g, i, self.days)).collect()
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
        match self.marked(&row.act) {
            None if !row.note.is_empty() && self.tab == CLEAN => self.say(format!("Not selected, {}.", row.note), false),
            m => self.mark(self.cursor[self.tab], m != Some('■')),
        }
    }
    fn mark(&mut self, row: usize, on: bool) {
        let Some(row) = self.rows.get(row) else { return };
        let picks = self.row_picks(&row.act);
        if picks.iter().any(|p| p.rule == "custom" && smart::is_kept(&self.kept, "custom", &p.path)) {
            return self.say("You always keep something in there.", false);
        }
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
                if !self.opened.remove(&id) {
                    self.opened.insert(id);
                }
                self.data += 1;
            }
            Act::Dir(n) => {
                self.at.push(n);
                self.filter.clear();
                self.look();
                (self.cursor[FOLDERS], self.offset) = (1, 0);
            }
            Act::Up => self.up(),
            _ => self.toggle(),
        }
    }
    fn up(&mut self) {
        if let Some(from) = self.at.pop() {
            self.filter.clear();
            self.sync();
            self.cursor[FOLDERS] = self.rows.iter().position(|r| matches!(&r.act, Act::Dir(n) if *n == from)).unwrap_or(0);
        }
    }
    fn go(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1);
        let c = &mut self.cursor[self.tab];
        *c = c.saturating_add_signed(by).min(last);
    }
    fn set_tab(&mut self, t: usize) {
        (self.tab, self.offset) = (t % TABS.len(), 0);
        (self.typing, self.filter) = (false, String::new());
    }
    fn set_server(&mut self, by: isize) {
        let n = self.servers().len().max(1) as isize;
        self.server = (self.server as isize + by).rem_euclid(n) as usize;
        self.load();
    }

    /// A cleanup runs inside the hub. Leaving would cut it off when the hub is ours.
    fn leave(&mut self) {
        if self.own_hub && self.servers().iter().any(|s| s["status"]["phase"].as_str().is_some_and(|p| p != "idle")) {
            self.open(Popup::Leave);
        } else {
            self.quit = true;
        }
    }

    fn key(&mut self, k: KeyEvent) {
        let (ctrl, shift) = (k.modifiers.contains(KeyModifiers::CONTROL), k.modifiers.contains(KeyModifiers::SHIFT));
        match k.code {
            KeyCode::Char('c') if ctrl && matches!(self.popup, Some(Popup::Leave)) => return self.quit = true,
            KeyCode::Char('c') if ctrl => return self.leave(),
            KeyCode::Char('z') if ctrl => return self.suspend = true,
            KeyCode::Char('q') if self.hidden => return self.quit = true,
            _ if self.hidden => return,
            _ => {}
        }
        self.sync();
        if self.popup.is_some() {
            return self.popup_key(k);
        }
        if self.typing {
            match k.code {
                KeyCode::Esc => (self.typing, self.filter) = (false, String::new()),
                KeyCode::Enter => self.typing = false,
                KeyCode::Backspace => _ = self.filter.pop(),
                KeyCode::Down | KeyCode::Up => {
                    self.typing = false;
                    self.go(if k.code == KeyCode::Down { 1 } else { -1 });
                }
                KeyCode::Char('u') if ctrl => self.filter.clear(),
                KeyCode::Char(c) if !ctrl => self.filter.push(c),
                _ => {}
            }
            return;
        }
        let half = self.list_area.height as isize / 2;
        match k.code {
            KeyCode::Char('d') if ctrl => self.go(half),
            KeyCode::Char('u') if ctrl => self.go(-half),
            // Everything in this list, or nothing when all of it is selected already.
            KeyCode::Char('a') if ctrl => {
                let marks: Vec<_> = self.rows.iter().map(|r| self.marked(&r.act)).collect();
                let on = marks.iter().any(|m| m.is_some_and(|m| m != '■'));
                marks.iter().enumerate().filter(|(_, m)| m.is_some()).for_each(|(i, _)| self.mark(i, on));
            }
            // Other shortcuts are not the plain letter.
            KeyCode::Char(_) if ctrl || k.modifiers.contains(KeyModifiers::ALT) => {}
            KeyCode::Down | KeyCode::Up if shift => {
                self.mark(self.cursor[self.tab], true);
                self.go(if k.code == KeyCode::Down { 1 } else { -1 });
                self.mark(self.cursor[self.tab], true);
            }
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Esc if !self.filter.is_empty() => self.filter.clear(),
            KeyCode::Char('o') if self.tab == FOLDERS => self.by_count = !self.by_count,
            KeyCode::Char('q') => self.leave(),
            KeyCode::Char('?') | KeyCode::F(1) => self.open(Popup::Help),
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
                let safe: Vec<Pick> = l.scan.groups.iter().filter(|g| g.safe).flat_map(|g| g.items.iter().filter_map(|i| self.item_pick(g, i, self.days))).collect();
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
            KeyCode::Char('n') => {
                self.open(Popup::Add(Box::default()));
                self.spawn(|c| Msg::Hosts(c.get("discover").ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()));
            }
            KeyCode::Char('R') if !self.current().is_null() => {
                self.open(Popup::Remove(self.id(), self.current()["name"].as_str().unwrap_or("").into()));
            }
            KeyCode::Char('s') if !self.current().is_null() => {
                if self.busy() {
                    self.post(format!("servers/{}/cancel", self.id()), json!({}), "Stopped.");
                } else {
                    self.post(format!("servers/{}/scan", self.id()), json!({}), "Scan started.");
                }
            }
            KeyCode::Char('f') if !self.current().is_null() && !self.busy() => {
                self.post(format!("servers/{}/scan", self.id()), json!({"full": true}), "Full scan started.");
            }
            KeyCode::Char('S') => {
                for s in self.servers().iter().filter(|s| s["status"]["phase"] == "idle") {
                    self.post(format!("servers/{}/scan", s["id"].as_str().unwrap_or("")), json!({}), "Scanning every server.");
                }
            }
            KeyCode::Char('c') if self.current()["status"]["phase"] == "clean" => self.say("A cleanup is already running.", false),
            KeyCode::Char('c') if self.basket.is_empty() => self.say("Nothing selected. Use space to select.", false),
            KeyCode::Char('c') => self.open(Popup::Confirm),
            _ => {}
        }
    }

    /// Changes the age limit, also for what is already in the basket.
    fn next_age(&mut self) {
        self.days = (self.days + 1) % DAYS.len();
        let Some(l) = &self.loaded else { return };
        let fresh: Vec<Pick> = l.scan.groups.iter().flat_map(|g| g.items.iter().filter(|i| i.older.is_some()).map(move |i| (g, i)))
            .filter(|(g, i)| self.basket.contains_key(&(g.id.clone(), i.path.clone())))
            .filter_map(|(g, i)| self.item_pick(g, i, self.days)).collect();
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
        let on = !self.kept.contains(&smart::keep_key(&rule, &path));
        let id = self.id();
        self.say(if on { "Kept. It will not be suggested or deleted here." } else { "It can be cleaned again." }, true);
        self.spawn(move |c| match c.call(&format!("servers/{id}/keep"), Some(&json!({"rule": rule, "path": path, "on": on}))).and_then(|_| c.get(&format!("servers/{id}/plan"))) {
            Ok(p) => Msg::Plan(id, p),
            Err(e) => Msg::Done(Err(e)),
        });
    }

    fn popup_key(&mut self, k: KeyEvent) {
        let yes = matches!(k.code, KeyCode::Char('y' | 'Y')) && (k.modifiers - KeyModifiers::SHIFT).is_empty();
        if yes && self.shown.is_none_or(|t| t.elapsed() < READ) && !matches!(self.popup, Some(Popup::Add(_))) {
            return;
        }
        let page = self.popup_area.height.saturating_sub(6).max(1) as usize;
        match (self.popup.as_mut().unwrap(), k.code) {
            (Popup::Add(_), _) => {}
            (_, KeyCode::Down | KeyCode::Char('j')) => return self.scroll += 1,
            (_, KeyCode::Up | KeyCode::Char('k')) => return self.scroll = self.scroll.saturating_sub(1),
            (_, KeyCode::PageDown) => return self.scroll += page,
            (_, KeyCode::PageUp) => return self.scroll = self.scroll.saturating_sub(page),
            _ => {}
        }
        match self.popup.as_mut().unwrap() {
            Popup::Confirm => {
                if yes && !self.basket.is_empty() {
                    let items: Vec<Value> = without_nested(&self.basket).iter().map(|p| json!({"rule": p.rule, "path": p.path, "days": p.days})).collect();
                    self.cleaning = Some((self.id(), now()));
                    self.post(format!("servers/{}/clean", self.id()), json!({"items": items, "rev": self.loaded.as_ref().map(|l| &l.key.1)}), "Cleaning started.");
                    self.basket.clear();
                }
                self.popup = None;
            }
            Popup::Leave => {
                self.quit = yes;
                self.popup = None;
            }
            Popup::Remove(id, name) => {
                if yes {
                    let (path, done) = (format!("servers/{id}"), format!("{name} is off the list."));
                    self.spawn(move |c| Msg::Done(c.ask("DELETE", &path, None, 20).map(|_| done)));
                }
                self.popup = None;
            }
            Popup::Help => self.popup = None,
            Popup::Add(f) => {
                if k.code == KeyCode::Esc {
                    self.popup = None;
                    return;
                }
                if f.sent {
                    return;
                }
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                // Row 0 is the login type, the text fields follow.
                match k.code {
                    KeyCode::Down | KeyCode::Tab => f.at = (f.at + 1) % f.len(),
                    KeyCode::Up | KeyCode::BackTab => f.at = (f.at + f.len() - 1) % f.len(),
                    KeyCode::Left if f.at == 0 => f.auth = (f.auth + AUTHS.len() - 1) % AUTHS.len(),
                    KeyCode::Right | KeyCode::Char(' ') if f.at == 0 => f.auth = (f.auth + 1) % AUTHS.len(),
                    KeyCode::Backspace => _ = f.field().and_then(String::pop),
                    KeyCode::Char('u') if ctrl => f.field().into_iter().for_each(String::clear),
                    KeyCode::Char(c) if !ctrl => f.field().into_iter().for_each(|s| s.push(c)),
                    KeyCode::Enter if f.take_host() => {}
                    KeyCode::Enter => match f.body() {
                        Err(e) => f.error = e,
                        Ok(body) => {
                            (f.sent, f.error) = (true, String::new());
                            self.spawn(move |c| {
                                let run = || {
                                    let v: Value = serde_json::from_slice(&c.call("servers", Some(&body))?).unwrap_or_default();
                                    let id = v["id"].as_str().unwrap_or("").to_string();
                                    // The server is saved by now. Trouble with the scan shows up as its state.
                                    let _ = c.call(&format!("servers/{id}/scan"), Some(&json!({})));
                                    Ok(id)
                                };
                                Msg::Added(run())
                            });
                        }
                    },
                    _ => {}
                }
            }
        }
    }

    fn mouse(&mut self, m: MouseEvent) {
        let at = Position::new(m.column, m.row);
        self.mouse = at;
        self.sync();
        let button = self.buttons.iter().find(|b| b.0.contains(at)).map(|b| b.1);
        let left = m.kind == MouseEventKind::Down(MouseButton::Left);
        if self.popup.is_some() {
            let row = self.form_areas.iter().find(|a| a.0.contains(at)).map(|a| a.1);
            match (&mut self.popup, row) {
                (Some(Popup::Add(_)), _) if !left => {}
                _ if m.kind == MouseEventKind::ScrollDown => self.scroll += 3,
                _ if m.kind == MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(3),
                _ if !left => {}
                (_, _) if button.is_some() => self.key(button.unwrap()),
                (Some(Popup::Add(f)), Some(row)) if !f.sent => {
                    let again = f.at == row;
                    f.at = row;
                    if row == 0 && again {
                        f.auth = (f.auth + 1) % AUTHS.len();
                    }
                    f.take_host();
                }
                _ if !self.popup_area.contains(at) => self.popup = None,
                _ => {}
            }
            return;
        }
        let row = self.offset + at.y.saturating_sub(self.list_area.y) as usize;
        let on_row = self.list_area.contains(at) && row < self.rows.len();
        match m.kind {
            MouseEventKind::ScrollDown => self.go(3),
            MouseEventKind::ScrollUp => self.go(-3),
            MouseEventKind::Up(_) => self.drag = None,
            MouseEventKind::Drag(MouseButton::Left) => match self.drag {
                Some(Drag::Scrollbar) => self.scroll_to(at.y),
                Some(Drag::Mark(on)) if on_row => {
                    // A fast hand skips rows, so the ones in between count too.
                    let from = self.cursor[self.tab];
                    (from.min(row)..=from.max(row)).for_each(|r| self.mark(r, on));
                    self.cursor[self.tab] = row;
                }
                _ => {}
            },
            // The right button selects anywhere on the row.
            MouseEventKind::Down(MouseButton::Right) if on_row => {
                self.cursor[self.tab] = row;
                self.toggle();
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(k) = button {
                    // The button means its key, not a letter of the filter.
                    self.typing = false;
                    self.key(k);
                } else if let Some(t) = self.tab_areas.iter().position(|a| a.contains(at)) {
                    self.set_tab(t);
                } else if let Some(s) = self.server_areas.iter().position(|a| a.contains(at)) {
                    self.server = self.first_server + s;
                    self.load();
                } else if let Some((_, n)) = self.crumbs.iter().find(|c| c.0.contains(at)) {
                    self.at.truncate(*n);
                    self.filter.clear();
                    (self.cursor[FOLDERS], self.offset) = (0, 0);
                } else if at.x >= self.list_area.right() && self.rows.len() > self.list_area.height as usize && (self.list_area.y..self.list_area.bottom()).contains(&at.y) {
                    self.drag = Some(Drag::Scrollbar);
                    self.scroll_to(at.y);
                } else if on_row {
                    let same = self.cursor[self.tab] == row;
                    self.cursor[self.tab] = row;
                    let r = &self.rows[row];
                    let arrow = r.open.is_some() && self.tab == CLEAN;
                    let box_x = self.list_area.x + 1 + r.indent as u16;
                    if at.x < box_x + 2 {
                        self.toggle();
                        self.drag = Some(Drag::Mark(self.marked(&self.rows[row].act) == Some('■')));
                    } else if same || arrow && at.x < box_x + 4 {
                        self.enter();
                    }
                }
            }
            _ => {}
        }
    }
    fn scroll_to(&mut self, y: u16) {
        let (a, n) = (self.list_area, self.rows.len());
        let part = f64::from(y.clamp(a.y, a.bottom().saturating_sub(1)) - a.y) / f64::from(a.height.saturating_sub(1).max(1));
        self.cursor[self.tab] = (part * n.saturating_sub(1) as f64) as usize;
    }
    /// The thing under the mouse, to know when a move needs a new drawing.
    fn hovered(&self) -> Option<Rect> {
        let on = |r: &Rect| r.contains(self.mouse);
        if let Some(b) = self.buttons.iter().map(|b| b.0).chain(self.form_areas.iter().map(|a| a.0)).find(on) {
            return Some(b);
        }
        if self.popup.is_some() {
            return None;
        }
        let row = Rect { y: self.mouse.y, height: 1, ..self.list_area };
        self.tab_areas.iter().chain(&self.server_areas).chain(self.crumbs.iter().map(|c| &c.0)).copied().find(on)
            .or_else(|| (self.list_area.contains(self.mouse) && ((self.mouse.y - self.list_area.y) as usize + self.offset) < self.rows.len()).then_some(row))
    }

    /* ---- Drawing ---- */

    fn draw(&mut self, f: &mut Frame) {
        self.sync();
        (self.buttons, self.form_areas, self.crumbs) = (vec![], vec![], vec![]);
        (self.tab_areas, self.server_areas, self.list_area) = (vec![], vec![], Rect::default());
        let area = f.area();
        self.hidden = area.width < 40 || area.height < 12;
        if self.hidden {
            self.shown = None;
            return f.render_widget(Paragraph::new("Please make the window larger.").centered().wrap(Wrap { trim: true }), area);
        }
        let [body, foot] = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(area);
        let wide = area.width >= 96;
        let [side, main] = Layout::horizontal([Constraint::Length(if wide { 28 } else { 0 }), Constraint::Min(0)]).areas(body);
        if wide {
            self.draw_side(f, side);
        }
        let [head, tabs, list] = Layout::vertical([Constraint::Length(if area.height < 20 { 4 } else { 6 }), Constraint::Length(2), Constraint::Min(0)])
            .horizontal_margin(1).areas(main);
        self.draw_head(f, head, wide);
        self.draw_tabs(f, tabs);
        if self.loaded.is_none() {
            let text = if self.state["servers"].as_array().is_some_and(Vec::is_empty) { "No servers. Press n to add one." } else if self.state.is_null() || self.loading.is_some() { "Loading" } else if self.busy() { "The first scan is running." } else { "Not scanned yet. Press s to scan. A scan changes nothing." };
            f.render_widget(Paragraph::new(text).fg(DIM), list);
        } else if self.tab == CHARTS {
            self.draw_charts(f, list);
        } else {
            self.draw_list(f, list);
        }
        self.draw_foot(f, foot);
        self.draw_popup(f);
        if let Some(r) = self.hovered() {
            let buf = f.buffer_mut();
            for p in r.intersection(buf.area).positions() {
                let c = &mut buf[p];
                c.bg = Color::Indexed(237);
                // The terminal's own text color can be black.
                if c.fg == Color::Reset {
                    c.fg = Color::Indexed(255);
                }
            }
        }
    }

    fn draw_side(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::new().borders(ratatui::widgets::Borders::RIGHT).border_style(Style::new().fg(Color::Indexed(238))).padding(Padding::horizontal(1));
        let inner = block.inner(area);
        f.render_widget(block, area);
        f.render_widget(Line::from(vec!["▟▙ ".fg(ACCENT), "diskbroom".bold()]), Rect { height: 1, ..inner });
        let mut areas = vec![];
        let fit = (inner.height as usize).saturating_sub(1) / 3;
        self.first_server = self.first_server.min(self.server).max((self.server + 1).saturating_sub(fit));
        for (i, s) in self.servers().iter().enumerate().skip(self.first_server).take(fit) {
            let r = Rect { y: inner.y + 2 + 3 * (i - self.first_server) as u16, height: 2, ..inner };
            let pct = fullest(&s["summary"]).map(|d| d.0);
            let on = i == self.server;
            let right = if s["status"]["phase"] != "idle" { "busy".into() } else { pct.map_or(String::new(), |p| format!("{p:.0}%")) };
            let w = r.width as usize;
            let name = cut(s["name"].as_str().unwrap_or(""), w - right.len() - 3, false);
            let gap = " ".repeat(w - 2 - width(&name) - right.len());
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
        title.push(plain(s["name"].as_str().unwrap_or("diskbroom")).into_owned().bold());
        if let Some(t) = m["time"].as_u64() {
            title.push(Span::styled(format!("  {} · {} files, scanned {}{}", m["os"].as_str().unwrap_or(""), count(m["files"].as_u64().unwrap_or(0)), ago(t), Some(how_scanned(m)).filter(|h| !h.is_empty()).map_or(String::new(), |h| format!(", {h}"))), DIM));
        }
        let mut lines = vec![Line::from(title)];
        if let Some((pct, d)) = fullest(m) {
            let n = |k: &str| d[k].as_u64().unwrap_or(0);
            let text = format!(" {pct:.0}% of {}, {} free", size(n("total")), size(n("avail")));
            let mount = format!("{} ", tail(d["mount"].as_str().unwrap_or(""), 20));
            let w = (area.width as usize).saturating_sub(width(&text) + width(&mount)).min(60);
            lines.push(Line::from([vec![Span::styled(mount, DIM)], meter(pct, w), vec![text.into()]].concat()));
            let (safe, check) = (m["safe"].as_u64().unwrap_or(0), m["review"].as_u64().unwrap_or(0));
            lines.push(Line::from(vec!["You can free ".into(), size(safe + check).bold().fg(ACCENT), Span::styled(format!(": {} safe (a selects it), {} to check first", size(safe), size(check)), DIM)]));
        }
        let top = area.height.min(lines.len() as u16);
        f.render_widget(Text::from(std::mem::take(&mut lines)), area);
        let st = &s["status"];
        if self.busy() {
            let (b, used) = (st["bytes"].as_u64().unwrap_or(0), st["used"].as_u64().unwrap_or(0));
            let clean = st["phase"] == "clean";
            let note = st["note"].as_str().unwrap_or("");
            let text = if !note.is_empty() { format!(" {note}") } else { format!(" {} files, {}", count(st["files"].as_u64().unwrap_or(0)), size(b)) };
            let text = s["elapsed"].as_u64().filter(|e| *e >= 1000).map_or(text.clone(), |e| format!("{text}, {}", took(e)));
            let share = if used > 0 && !clean { b as f64 / used as f64 } else { 0.0 };
            lines.push(Line::from([vec![Span::styled(if clean { "Cleaning " } else { "Scanning " }, Style::new().bold().fg(ACCENT))], bar(share, 24, ACCENT), vec![Span::styled(text, DIM)]].concat()));
        } else if let Some(e) = st["error"].as_str() {
            lines.push(Line::styled(plain(e).into_owned(), BAD));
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
                let home = if l.scan.closed.is_empty() { String::new() } else { format!(", only your home on {}", l.scan.closed.join(", ")) };
                facts.push(format!("no root access, partial view, {} folders closed{home}", count(l.scan.unreadable)));
            } else if l.scan.unreadable > 0 {
                facts.push(format!("not complete, {} folders could not be read", count(l.scan.unreadable)));
            }
            if facts.is_empty() {
                let tools: Vec<&str> = l.plan["tools"].as_array().into_iter().flatten().filter(|t| t["state"] == "active").filter_map(|t| t["name"].as_str()).take(4).collect();
                if !tools.is_empty() {
                    facts.push(format!("in use here: {}", tools.join(", ")));
                }
            }
            lines.push(Line::styled(facts.join(" · "), DIM));
        }
        // This one may be long, such as an error of ssh.
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), Rect { y: area.y + top, height: area.height - top, ..area });
    }

    fn draw_tabs(&mut self, f: &mut Frame, area: Rect) {
        let short = area.width < 72;
        let mut x = area.x;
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
        if self.typing || !self.filter.is_empty() {
            let [top, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
            let hint = format!("  {} found, esc ends the filter", self.rows.len());
            f.render_widget(Line::from(vec!["Filter ".fg(ACCENT).bold(), plain(&self.filter).into_owned().into(), if self.typing { "█" } else { "" }.fg(ACCENT), hint.fg(DIM)]), top);
            self.buttons.push((top, KeyEvent::from(KeyCode::Char('/'))));
            area = rest;
        }
        if self.tab == FOLDERS && self.here().is_some() {
            let [top, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
            // Each part of the path can be clicked.
            let root = match self.loaded.as_ref().map(|l| &l.scan.trees[..]) {
                Some([only]) => only.n.clone(),
                _ => "All disks".into(),
            };
            let (mut line, mut x) = (Vec::<Span>::new(), top.x);
            // Of a deep path only the end is shown, as much as leaves room for the order.
            let mut room = (top.width as usize).saturating_sub(20);
            let deep = self.at.iter().rev().take_while(|p| {
                let w = width(p) + 1;
                let ok = w <= room;
                room = room.saturating_sub(w);
                ok
            }).count().max(1);
            let hide = self.at.len().saturating_sub(deep);
            for (n, part) in std::iter::once(root).chain(self.at.iter().cloned()).enumerate() {
                if n > 0 && n <= hide {
                    if n == hide {
                        line.push("/…".fg(DIM));
                        x += 2;
                    }
                    continue;
                }
                let part = cut(&part, (top.width as usize).saturating_sub(24), false);
                // A disk such as "/" already ends with the slash.
                let text = match line.last() {
                    None => part,
                    Some(_) if n == 1 && self.loaded.as_ref().is_some_and(|l| l.scan.trees.len() > 1) => format!("  {part}"),
                    Some(s) if s.content.ends_with('/') => part,
                    Some(_) => format!("/{part}"),
                };
                let text = plain(&text).into_owned();
                let w = width(&text) as u16;
                self.crumbs.push((Rect { x, width: w.min(top.right().saturating_sub(x)), ..top }, n));
                x = x.saturating_add(w);
                line.push(Span::styled(text, Style::new().bold()));
            }
            if self.looking.is_some() {
                line.push(Span::styled("  reading every item", FAINT));
            } else {
                let text = if self.by_count { "  most files first" } else { "  largest first" };
                let r = Rect { x, width: (text.len() as u16).min(top.right().saturating_sub(x)), ..top };
                self.buttons.push((r, KeyEvent::from(KeyCode::Char('o'))));
                x += r.width;
                line.push(Span::styled(text, DIM));
            }
            if top.right().saturating_sub(x) > 80 {
                line.push("  ".into());
                line.extend(AGES.iter().flat_map(|(c, l)| [Span::styled("■ ", *c), Span::styled(format!("{l} "), DIM)]));
            }
            f.render_widget(Line::from(line), top);
            area = rest;
        }
        // The full reasons of the current row, which the list itself may cut.
        let note = self.rows.get(self.cursor[self.tab]).filter(|_| self.tab <= CLEAN || self.tab == HISTORY).map(|r| {
            let name = cut(&r.name, 2 * area.width.saturating_sub(4) as usize, true);
            if r.path && !matches!(r.act, Act::None) || r.note.is_empty() { name } else { format!("{}\n{}", tail(&name, area.width as usize), plain(&r.note)) }
        });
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
            let left: usize = l.iter().map(Span::width).sum();
            let room = w.saturating_sub(left + right.len() + tag.0.len() + if barw > 0 { barw + 3 } else { 2 });
            let name = if r.path { tail(&r.name, room) } else { fit(&r.name, room) };
            let used = width(&name);
            l.push(Span::styled(name, if matches!(r.act, Act::None) && marks { Style::new().fg(DIM) } else if on { Style::new().bold() } else { Style::new() }));
            // Notes fill whatever room the name leaves.
            let free = room - used;
            let note: String = if free > 8 { fit(&format!("  {}", r.note), free) } else { String::new() };
            let pad = free - width(&note);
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
        let [top, bottom] = Layout::vertical([Constraint::Length(12), Constraint::Min(if area.height < 18 { 0 } else { 6 })]).areas(area);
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
        let less = |x: u64, y: u64| x.saturating_sub(y);
        let steps = [less(a.total, a.older[0]), less(a.older[0], a.older[1]), less(a.older[1], a.older[2]), less(a.older[2], a.older[3]), a.older[3]];
        let [_, title, strip, key] = Layout::vertical([Constraint::Min(0), Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)]).areas(left);
        f.render_widget("When files last changed".bold(), title);
        let spans: Vec<Span> = steps.iter().zip(AGES).map(|(v, (c, _))| Span::styled("█".repeat((*v as f64 / a.total.max(1) as f64 * f64::from(strip.width)) as usize), c)).collect();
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

    fn draw_foot(&mut self, f: &mut Frame, area: Rect) {
        let [status, keys] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).horizontal_margin(1).areas(area);
        if let Some((t, ok, at)) = &self.toast && *at > Instant::now() {
            f.render_widget(Line::styled(cut(t, status.width as usize, false), Style::new().fg(if *ok { GOOD } else { BAD }).bold()), status);
        } else if !self.basket.is_empty() {
            let sel = without_nested(&self.basket);
            let total: u64 = sel.iter().map(|p| p.size).sum();
            f.render_widget(Line::from(vec![size(total).bold().fg(ACCENT), format!(" selected, {} {}. ", sel.len(), if sel.len() == 1 { "item" } else { "items" }).into(), "[ Clean ]".fg(ACCENT).bold(), " press c".fg(DIM)]), status);
            self.buttons.push((status, KeyEvent::from(KeyCode::Char('c'))));
        }
        let hints: &[(&str, &str)] = match self.tab {
            FOLDERS => &[("space", "select"), ("enter", "open"), ("←", "back"), ("c", "clean"), ("?", "help"), ("q", "quit"), ("s", "scan"), ("/", "filter"), ("o", "order"), ("p", "keep"), ("tab", "next")],
            CLEAN => &[("space", "select"), ("enter", "expand"), ("c", "clean"), ("?", "help"), ("q", "quit"), ("s", "scan"), ("/", "filter"), ("a", "all safe"), ("d", "age"), ("p", "keep"), ("tab", "next")],
            _ => &[("space", "select"), ("c", "clean"), ("?", "help"), ("q", "quit"), ("s", "scan"), ("n", "add server"), ("[ ]", "server"), ("p", "keep"), ("tab", "next")],
        };
        let mut l = vec![];
        let mut used = 0;
        for (k, t) in hints {
            let key = match *k {
                "space" => KeyCode::Char(' '),
                "enter" => KeyCode::Enter,
                "←" => KeyCode::Backspace,
                "tab" => KeyCode::Tab,
                "[ ]" => KeyCode::Char(']'),
                k => KeyCode::Char(k.chars().next().unwrap()),
            };
            let x = keys.x + used as u16;
            used += k.chars().count() + t.len() + 3;
            if used > keys.width as usize + 2 {
                break;
            }
            self.buttons.push((Rect { x, width: keys.x + used as u16 - x - 2, ..keys }, KeyEvent::from(key)));
            l.push(Span::styled(*k, Style::new().fg(ACCENT).bold()));
            l.push(Span::styled(format!(" {t}  "), DIM));
        }
        f.render_widget(Line::from(l), keys);
    }

    fn draw_popup(&mut self, f: &mut Frame) {
        let Some(p) = &self.popup else { return };
        // Buttons on the last line, as (text, key).
        let mut ends: Vec<(&str, KeyCode)> = vec![("esc close", KeyCode::Esc)];
        let mut form_rows = 0;
        let mut problem = (String::new(), BAD);
        let (title, lines, width): (&str, Vec<Line>, u16) = match p {
            Popup::Help => {
                let keys = [
                    ("↑ ↓  j k", "move"), ("space", "select or unselect"), ("enter  →", "open a group or folder"), ("←  backspace", "folder up"),
                    ("tab  1-6", "switch view"), ("[  ]", "switch server"), ("a", "select everything safe"), ("r", "back to the smart selection"), ("x  esc", "clear the selection"),
                    ("d", "age limit: 7, 30 or 90 days"), ("p", "always keep this, or allow it again"), ("c", "clean what is selected"),
                    ("s", "scan this server, or stop the scan"), ("f", "full scan, reads every file again"), ("S", "scan every server"), ("n", "add a server"), ("R", "take this server off the list"), ("q", "quit"), ("ctrl+z", "back to the shell, fg returns"), ("shift ↑ ↓", "select a range"), ("ctrl+a", "select the whole list"), ("/", "filter the list"), ("o", "folders by size or number of files"),
                    ("mouse", "click, drag over boxes, right click selects"),
                ];
                let mut l: Vec<Line> = keys.iter().map(|(k, t)| Line::from(vec![Span::styled(format!("{k:<15}"), Style::new().fg(ACCENT).bold()), Span::raw(*t)])).collect();
                let auto = match self.state["update"]["auto"].as_bool() {
                    Some(true) => "automatic, stop: diskbroom update off",
                    Some(false) => "off, start: diskbroom update on",
                    None => "not set up, see the README",
                };
                l.push(Line::from(vec![Span::styled(format!("{:<15}", "updates"), DIM), auto.into()]));
                ("Keys", l, 58)
            }
            Popup::Leave => ("Leave now?", {
                ends = vec![("y leave", KeyCode::Char('y')), ("esc stay", KeyCode::Esc)];
                vec!["A scan or cleanup is still running and would stop.".into()]
            }, 56),
            Popup::Remove(_, name) => {
                ends = vec![("y take off", KeyCode::Char('y')), ("esc go back", KeyCode::Esc)];
                ("Take a server off the list", vec![vec![cut(name, 54, false).bold()].into(), "Its scans, history and saved login are forgotten here.".into(), "Nothing on the server itself changes.".into()], 56)
            }
            Popup::Confirm => {
                let sel = without_nested(&self.basket);
                // Title or path, age limit; then number, size, safe, and the path of the first.
                let mut groups: BTreeMap<(&str, u64), (usize, u64, bool, &str)> = BTreeMap::new();
                for p in &sel {
                    let title = if p.rule == "custom" { p.path.as_str() } else { p.title.as_str() };
                    let e = groups.entry((title, p.days)).or_insert((0, 0, p.safe, if p.rule == "custom" { "" } else { &p.path }));
                    (e.0, e.1) = (e.0 + 1, e.1 + p.size);
                }
                let mut g: Vec<_> = groups.into_iter().collect();
                g.sort_by_key(|x| std::cmp::Reverse(x.1.1));
                let total: u64 = sel.iter().map(|p| p.size).sum();
                let mut l = vec![Line::from(vec!["Free ".into(), size(total).bold().fg(ACCENT), format!(" on {}?", plain(self.current()["name"].as_str().unwrap_or(""))).into()]), "There is no trash to restore from.".fg(DIM).into()];
                if sel.iter().any(|p| p.rule == "custom" && rules::program(&p.path)) {
                    l.push(Line::styled("Some of these belong to a program and may break it.", BAD));
                }
                if sel.iter().any(|p| !p.safe) {
                    l.push(Line::styled("What is marked check may not come back.", WARN));
                }
                l.push("".into());
                let room = (f.area().width.min(96) as usize).saturating_sub(20);
                for ((t, days), (n, v, safe, path)) in g {
                    let extra = if days > 0 { format!(", older than {days} days") } else if n > 1 { format!(", {n} items") } else { String::new() };
                    let name = if n == 1 && !path.is_empty() { fit(&format!("{t}  {path}"), room.saturating_sub(extra.len())) } else { tail(t, room.saturating_sub(extra.len())) };
                    l.push(Line::from(vec![format!("{:>8}  ", size(v)).bold(), Span::styled(if safe { "safe  " } else { "check " }, if safe { GOOD } else { WARN }), name.into(), Span::styled(extra, DIM)]));
                    // What may not come back is named one by one.
                    if !safe && n > 1 {
                        l.extend(sel.iter().filter(|p| p.title == t && p.days == days).map(|p| Line::styled(format!("{:>8}  {:6}{}", "", "", fit(&p.path, room)), DIM)));
                    }
                }
                ends = vec![("y delete", KeyCode::Char('y')), ("esc go back", KeyCode::Esc)];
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
                form_rows = l.len();
                if !form.hosts.is_empty() {
                    l.push("".into());
                    l.push(Line::styled("Known servers, pick one to fill the form", DIM));
                }
                for (i, h) in form.hosts.iter().enumerate() {
                    let t = |k: &str| h[k].as_str().unwrap_or("");
                    l.push(Line::from(vec![mark(form.at == form_rows + i), tail(t("name"), 30).bold(), Span::styled(format!("  {}", t("from")), DIM)]));
                }
                problem = if form.sent { ("Saving".into(), DIM) } else { (form.error.clone(), BAD) };
                ends = vec![("enter save and scan", KeyCode::Enter), ("esc cancel", KeyCode::Esc)];
                ("Add a server", l, 66)
            }
        };
        // The message line below stays readable.
        let area = Rect { height: f.area().height - 2, ..f.area() };
        let (w, h) = ((width + 4).min(area.width), (lines.len() as u16).saturating_add(6).min(area.height));
        let r = Rect { x: (area.width - w) / 2, y: (area.height - h) / 2, width: w, height: h };
        let space = if h < area.height { Padding::uniform(1) } else { Padding::horizontal(1) };
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(ACCENT).title(format!(" {title} ").bold()).title_alignment(Alignment::Left).padding(space);
        f.render_widget(Clear, r);
        let inner = block.inner(r);
        f.render_widget(block, r);
        let [text, note, foot] = Layout::vertical([Constraint::Min(0), Constraint::Length(1), Constraint::Length(1)]).areas(inner);
        let (all, room) = (lines.len(), text.height as usize);
        if let Popup::Add(form) = p {
            // The known servers stand two lines below the fields. The cursor stays in view.
            let line = if form.at < form_rows { form.at } else { form.at + 2 };
            self.scroll = self.scroll.min(line).max((line + 1).saturating_sub(room));
            let at = |n: usize| if n < form_rows { n } else { n - 2 };
            let rows = (self.scroll..all).take(room).enumerate().filter(|(_, n)| *n < form_rows || *n >= form_rows + 2);
            self.form_areas = rows.map(|(y, n)| (Rect { y: text.y + y as u16, height: 1, ..text }, at(n))).collect();
        }
        self.scroll = self.scroll.min(all.saturating_sub(room));
        f.render_widget(Paragraph::new(lines).scroll((self.scroll as u16, 0)), text);
        if problem.0.is_empty() && all > room {
            problem = (format!("↑ ↓ lines {}-{} of {all}", self.scroll + 1, self.scroll + room), DIM);
        }
        f.render_widget(Span::styled(cut(&problem.0, note.width as usize, false), problem.1), note);
        self.shown.get_or_insert_with(Instant::now);
        let mut x = foot.x;
        self.buttons.clear();
        for (i, (t, key)) in ends.into_iter().enumerate() {
            let label = format!("[ {t} ]");
            let b = Rect { x, width: (label.len() as u16).min(foot.right().saturating_sub(x)), ..foot };
            let color = if key == KeyCode::Char('y') { BAD } else if i == 0 { ACCENT } else { DIM };
            f.render_widget(Span::styled(label, Style::new().fg(color).bold()), b);
            self.buttons.push((b, KeyEvent::from(key)));
            x = b.right() + 2;
        }
        self.popup_area = r;
    }
}

/// What a cleanup did, for its entry in the history, and whether all of it went well.
fn outcome(h: &Value) -> (String, bool) {
    let items = h["items"].as_array().map_or(&[][..], |v| v);
    let left: Vec<&Value> = items.iter().filter(|i| !i["error"].is_null()).collect();
    let mut text = format!("Freed {}.", size(h["freed"].as_u64().unwrap_or(0)));
    if let Some(i) = left.first() {
        let name = i["path"].as_str().filter(|p| !p.is_empty()).or(i["rule"].as_str()).unwrap_or("");
        text += &format!(" {} of {} not fully removed: {}, {name}", left.len(), items.len(), i["error"].as_str().unwrap_or(""));
    }
    if let Some(e) = h["error"].as_str() {
        text += &format!(" {e}");
    }
    (text, left.is_empty() && h["error"].is_null())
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

fn enter() -> Result<(), Error> {
    enable_raw_mode()?;
    execute!(std::io::stdout(), EnterAlternateScreen, terminal::Clear(ClearType::All), event::EnableMouseCapture, event::EnableBracketedPaste)
}
/// Gives the terminal back as it was.
fn restore() {
    let _ = execute!(std::io::stdout(), event::DisableBracketedPaste, event::DisableMouseCapture, LeaveAlternateScreen, Show);
    let _ = disable_raw_mode();
}

fn signals(list: &[i32]) -> libc::sigset_t {
    // SAFETY: `set` is made valid by sigemptyset before it is used.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        list.iter().for_each(|s| _ = libc::sigaddset(&mut set, *s));
        set
    }
}

/// Stops this program like any other in the shell. Where no shell could wake it again, the kernel ignores the stop.
fn suspend() {
    let stop = signals(&[libc::SIGTSTP]);
    // SAFETY: the set is valid, and the signal goes to this thread only.
    unsafe {
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &stop, std::ptr::null_mut());
        libc::raise(libc::SIGTSTP);
        libc::pthread_sigmask(libc::SIG_BLOCK, &stop, std::ptr::null_mut());
    }
}

pub fn run(cfg: hub::Config) -> Result<(), Error> {
    if !std::io::stdout().is_terminal() {
        return Err(Error::other("the terminal screen needs a terminal, for example: ssh -t host diskbroom tui"));
    }
    if std::env::var("TERM").is_ok_and(|t| t == "dumb") {
        return Err(Error::other("this terminal (TERM=dumb) cannot show a screen, the web page can: diskbroom serve"));
    }
    // Blocked here and so in every thread, these signals arrive as messages, and the terminal is given back first.
    let caught = signals(&[libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGCONT]);
    // SAFETY: the set is valid, and no other thread runs yet.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &caught, std::ptr::null_mut()) };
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
        // The terminal is gone.
        let _ = keys.send(Msg::Signal(libc::SIGHUP));
    });
    let sent = tx.clone();
    std::thread::spawn(move || {
        loop {
            let mut n = 0;
            // SAFETY: both pointers are valid.
            unsafe { libc::sigwait(&caught, &mut n) };
            let _ = sent.send(Msg::Signal(n));
            if ![libc::SIGTSTP, libc::SIGCONT].contains(&n) {
                // A terminal that takes no output must not keep the program alive.
                std::thread::sleep(Duration::from_secs(2));
                std::process::exit(128 + n);
            }
        }
    });
    std::thread::spawn(move || poll(&client, &tx, &woken));

    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    let r = enter().and_then(|()| screen(&mut app, &rx));
    restore();
    if let Ok(Some(n)) = r {
        std::process::exit(128 + n);
    }
    r.map(|_| ())
}

/// Draws and waits until somebody leaves. Returns the signal that ended it, if one did.
fn screen(app: &mut App, rx: &Receiver<Msg>) -> Result<Option<i32>, Error> {
    // A new one draws everything. Its own `clear` would ask the terminal for the cursor, and wait for the answer in vain.
    // It is never dropped either: that prints an error when the terminal is gone, which would crash. `restore` shows the cursor.
    let new = || Terminal::new(CrosstermBackend::new(std::io::stdout())).map(ManuallyDrop::new);
    let mut term = new()?;
    let mut held = None;
    while !app.quit {
        term.draw(|f| app.draw(f))?;
        // Nothing is drawn until something happens. A message on screen needs one more frame to go away.
        let wait = |app: &App| match &app.toast {
            Some(t) => rx.recv_timeout(t.2.saturating_duration_since(Instant::now())).ok(),
            None => rx.recv().ok(),
        };
        let mut next = held.take().or_else(|| wait(app));
        // A mouse that only moves inside one row changes nothing on screen.
        while let Some(Msg::Input(Event::Mouse(m))) = &next && m.kind == MouseEventKind::Moved {
            let before = app.hovered();
            app.mouse = Position::new(m.column, m.row);
            if app.hovered() != before {
                break;
            }
            next = wait(app);
        }
        app.toast.take_if(|t| t.2 <= Instant::now());
        let mut first = true;
        while let Some(m) = next {
            // A click means what is on screen, so what came before it is drawn first.
            if !first && matches!(&m, Msg::Input(Event::Mouse(e)) if matches!(e.kind, MouseEventKind::Down(_))) {
                held = Some(m);
                break;
            }
            first = false;
            match m {
                Msg::Signal(libc::SIGTSTP) => app.suspend = true,
                Msg::Signal(libc::SIGCONT) => {
                    // The shell may have changed the terminal meanwhile.
                    restore();
                    enter()?;
                    term = new()?;
                }
                Msg::Signal(n) => return Ok(Some(n)),
                m => app.take(m),
            }
            next = rx.try_recv().ok();
        }
        if std::mem::take(&mut app.suspend) {
            restore();
            suspend();
            enter()?;
            term = new()?;
        }
    }
    Ok(None)
}

/// Waits on /api/events for instant push updates with zero idle polling, falling back to timers on error.
fn poll(client: &Client, tx: &Sender<Msg>, woken: &Receiver<()>) {
    let mut before = Value::Null;
    loop {
        let r = client.get("state");
        let seq = r.as_ref().ok().and_then(|v| v["seq"].as_u64()).unwrap_or(0);
        let busy = r.as_ref().is_ok_and(|v| v["servers"].as_array().into_iter().flatten().any(|s| s["status"]["phase"] != "idle"));
        let same = r.as_ref().is_ok_and(|v| *v == before);
        if !same {
            before = r.clone().unwrap_or_default();
            if tx.send(Msg::State(r)).is_err() {
                return;
            }
        }
        while woken.try_recv().is_ok() {}
        if seq > 0 && client.get_timeout(&format!("events?since={seq}"), 30).is_ok() {
            std::thread::sleep(Duration::from_millis(if busy { 300 } else { 0 }));
            continue;
        }
        let _ = woken.recv_timeout(Duration::from_secs(if busy { 1 } else { 10 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let loaded = Loaded { key: ("a".into(), t.to_string()), scan: serde_json::from_value(scan).unwrap(), plan: json!({"picks": [pick], "keep": [], "growing": []}), history };
        arrive(&mut app, Box::new(loaded));
        (app, rx)
    }
    fn arrive(a: &mut App, l: Box<Loaded>) {
        a.loading = Some(l.key.clone());
        a.take(Msg::Loaded(l.key.clone(), Ok(l)));
    }
    fn press(a: &mut App, keys: &str) {
        for c in keys.chars() {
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
    fn says_what_stayed_closed() {
        let (mut a, _rx) = app();
        let s = &mut a.loaded.as_mut().unwrap().scan;
        (s.wsl, s.unreadable) = (false, 3);
        assert!(screen(&mut a, 160, 40).contains("not complete, 3 folders could not be read"));
        let s = &mut a.loaded.as_mut().unwrap().scan;
        (s.root, s.closed) = (false, vec!["/".into(), "/data".into()]);
        let text = screen(&mut a, 160, 40);
        assert!(text.contains("partial view, 3 folders closed, only your home on /, /data"), "{text}");
        let key = a.loaded.as_ref().unwrap().key.clone();
        a.take(Msg::Look(key, "/home".into(), Ok((vec![], 2))));
        assert!(screen(&mut a, 160, 40).contains("2 folders in /home could not be read"));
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

    fn click(a: &mut App, kind: MouseEventKind, x: u16, y: u16) {
        a.take(Msg::Input(Event::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE })));
        screen(a, 100, 30);
    }
    /// Column and row of the first `text` on a 100x30 screen.
    fn spot(a: &mut App, text: &str) -> (u16, u16) {
        let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
        t.draw(|f| a.draw(f)).unwrap();
        let b = t.backend().buffer();
        let row = |y: u16| (0..100).map(|x| b[(x, y)].symbol().chars().next().unwrap_or(' ')).collect::<Vec<_>>();
        let want: Vec<char> = text.chars().collect();
        (0..30).find_map(|y| row(y).windows(want.len()).position(|w| w == want).map(|x| (x as u16, y))).unwrap_or_else(|| panic!("no {text}"))
    }

    #[test]
    fn the_mouse_reaches_everything() {
        let left = MouseEventKind::Down(MouseButton::Left);
        let (mut a, _rx) = app();
        let (x, y) = spot(&mut a, "2 Clean");
        click(&mut a, left, x, y);
        assert_eq!(a.tab, CLEAN);
        // One click on the arrow opens a group.
        let (x, y) = spot(&mut a, "▸");
        click(&mut a, left, x, y);
        assert_eq!(a.opened.len(), 1);
        a.basket.clear();
        let (x, y) = spot(&mut a, "□");
        click(&mut a, left, x, y);
        click(&mut a, MouseEventKind::Drag(MouseButton::Left), x, y + 2);
        assert_eq!(a.basket.len(), 2, "dragging over boxes selects every row passed");
        click(&mut a, MouseEventKind::Up(MouseButton::Left), x, y + 2);
        click(&mut a, MouseEventKind::Down(MouseButton::Right), x + 20, y);
        assert_eq!(a.basket.len(), 1);
        let (x, y) = spot(&mut a, "[ Clean ]");
        click(&mut a, left, x, y);
        assert!(matches!(a.popup, Some(Popup::Confirm)));
        let (x, y) = spot(&mut a, "[ esc go back ]");
        click(&mut a, left, x, y);
        assert!(a.popup.is_none());
        press(&mut a, "3\n");
        let (x, y) = spot(&mut a, "/home");
        click(&mut a, left, x, y);
        assert!(a.at.is_empty(), "a click on the first path part goes to the top");
        press(&mut a, "n");
        a.take(Msg::Hosts(vec![json!({"name": "lab", "host": "lab", "from": "SSH config"})]));
        let (x, y) = spot(&mut a, "lab");
        click(&mut a, left, x, y);
        assert!(matches!(&a.popup, Some(Popup::Add(f)) if f.text[1] == "lab"));
    }

    #[test]
    fn filters_and_selects_a_whole_list() {
        let (mut a, _rx) = app();
        press(&mut a, "2/npm");
        assert!(a.build_rows().iter().any(|r| r.name.ends_with(".npm")) && a.build_rows().len() == 1);
        press(&mut a, "\nx");
        a.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(a.basket.len(), 1);
        a.key(KeyEvent::from(KeyCode::Esc));
        assert!(a.filter.is_empty() && a.basket.len() == 1);
        a.state["servers"][0]["gone"] = json!(["/home/u/.npm"]);
        a.load();
        assert!(a.smart_picks().is_empty(), "what was cleaned is not offered again");
    }

    #[test]
    fn random_input_never_crashes_it() {
        let (mut a, _rx) = app();
        let mut seed = 7u64;
        let mut roll = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let codes = [KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right, KeyCode::Enter, KeyCode::Esc, KeyCode::Tab, KeyCode::BackTab, KeyCode::Backspace, KeyCode::Home, KeyCode::End, KeyCode::PageUp, KeyCode::PageDown];
        for _ in 0..4_000 {
            let (w, h) = [(100, 30), (40, 12), (70, 18), (5, 3)][roll(12).min(3) as usize];
            let mods = [KeyModifiers::NONE, KeyModifiers::SHIFT, KeyModifiers::CONTROL][roll(8).min(2) as usize];
            let e = match roll(4) {
                0 => Event::Key(KeyEvent::new(codes[roll(13) as usize], mods)),
                1 => match char::from(32 + roll(95) as u8) {
                    // Both would start real requests or end the program.
                    'y' | 'Y' | 'q' | 's' | 'S' | 'f' | 'p' | 'n' => Event::Key(KeyEvent::from(KeyCode::Down)),
                    c => Event::Key(KeyEvent::new(KeyCode::Char(c), if c == 'c' { KeyModifiers::NONE } else { mods })),
                },
                _ => {
                    let left = MouseButton::Left;
                    let kind = [MouseEventKind::Down(left), MouseEventKind::Drag(left), MouseEventKind::Up(left), MouseEventKind::Down(MouseButton::Right), MouseEventKind::ScrollDown, MouseEventKind::ScrollUp][roll(6) as usize];
                    let (x, y) = (roll(110) as u16, roll(35) as u16);
                    // The delete button is left out for the same reason.
                    if a.buttons.iter().any(|b| b.0.contains(Position::new(x, y)) && matches!(b.1.code, KeyCode::Char('y' | 's' | 'p' | 'q' | 'n'))) {
                        continue;
                    }
                    Event::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE })
                }
            };
            a.take(Msg::Input(e));
            screen(&mut a, w, h);
        }
    }

    #[test]
    fn deletes_only_after_y() {
        let (mut a, rx) = app();
        press(&mut a, "c\n");
        assert!(a.popup.is_none() && !a.basket.is_empty());
        // A fast "cy" is typed text, not an answer.
        press(&mut a, "cy");
        assert!(a.popup.is_some() && !a.basket.is_empty());
        a.shown = Instant::now().checked_sub(READ);
        press(&mut a, "y");
        // Nobody listens on that port, so the request fails, which shows that one was sent.
        assert!(a.basket.is_empty() && matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(Msg::Done(Err(_)))));
    }

    #[test]
    fn names_fit_their_column_and_hide_nothing() {
        assert_eq!((fit("文件夹", 5), tail("文件夹", 5), fit("文件夹", 6)), ("文件…".into(), "…件夹".into(), "文件夹".into()));
        assert_eq!(fit("a\u{202e}gpj\u{1b}[2J\nb", 50), "a?gpj?[2J?b");
    }

    #[test]
    fn answers_about_another_server_change_nothing() {
        let (mut a, _rx) = app();
        a.take(Msg::Look(("b".into(), a.loaded.as_ref().unwrap().key.1.clone()), "/home".into(), Ok((vec![], 0))));
        a.take(Msg::Look(("a".into(), "older".into()), "/home".into(), Ok((vec![], 0))));
        a.take(Msg::Plan("b".into(), json!({"picks": [], "keep": ["/home/u/.npm"]})));
        assert!(a.looks.is_empty() && a.kept.is_empty() && a.basket.len() == 1);
    }

    #[test]
    fn a_scan_in_the_same_second_is_loaded_and_ends_an_open_question() {
        let (mut a, _rx) = app();
        a.load();
        assert!(a.loading.is_none());
        press(&mut a, "c");
        assert!(matches!(a.popup, Some(Popup::Confirm)));
        a.state["servers"][0]["summary"]["rev"] = json!("r2");
        a.load();
        assert_eq!(a.loading, Some(("a".into(), "r2".into())));
        let mut l = app().0.loaded.take().unwrap();
        l.key.1 = "r2".into();
        a.basket.insert(("custom".into(), "/home/u/big".into()), hand("/home/u/big", 7));
        // The older answer comes last, or fails late.
        a.take(Msg::Loaded(("a".into(), "r1".into()), Err("late".into())));
        assert!(a.loading.is_some() && a.toast.is_none());
        a.take(Msg::Loaded(l.key.clone(), Ok(l)));
        a.take(Msg::Loaded(("a".into(), "r1".into()), Ok(app().0.loaded.take().unwrap())));
        assert_eq!(a.loaded.as_ref().unwrap().key.1, "r2");
        a.load();
        assert!(a.popup.is_none() && a.loading.is_none() && a.basket.len() == 1);
    }

    #[test]
    fn a_late_scan_does_not_appear_under_a_server_without_one() {
        let (mut a, _rx) = app();
        let l = a.loaded.take().unwrap();
        a.basket.clear();
        a.state["servers"].as_array_mut().unwrap().push(json!({"id": "c", "name": "new", "status": {"phase": "idle"}, "summary": null}));
        a.load();
        assert_eq!(a.loading, Some(l.key.clone()));
        a.server = 1;
        a.load();
        a.take(Msg::Loaded(l.key.clone(), Ok(l)));
        assert!(a.loaded.is_none() && a.basket.is_empty());
        a.server = 0;
        a.load();
        assert!(a.loading.is_some());
    }

    #[test]
    fn a_new_scan_keeps_the_age_somebody_chose() {
        let (mut a, _rx) = app();
        let (mut b, _rx) = app();
        press(&mut a, "xdda");
        let days = |a: &App| a.basket.values().find(|p| p.rule == "ai-logs").map(|p| (p.days, p.size));
        assert_eq!(days(&a), Some((7, 8)));
        let mut l = b.loaded.take().unwrap();
        l.plan["picks"] = json!([{"rule": "ai-logs", "cat": "ai", "path": "/tmp/claude-1", "title": "Logs", "safe": true, "days": 30, "size": 6, "on": true, "reasons": []}]);
        arrive(&mut a, l);
        assert_eq!(days(&a), Some((7, 8)));
    }

    #[test]
    fn a_folder_and_its_content_count_once() {
        let b = ["/a", "/a/b", "/ab"].map(|p| (("custom".to_string(), p.to_string()), hand(p, 1))).into();
        assert_eq!(without_nested(&b).iter().map(|p| p.path.as_str()).collect::<Vec<_>>(), ["/a", "/ab"]);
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
