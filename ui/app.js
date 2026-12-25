'use strict';
/* Small DOM helper. Text always goes in as text nodes, because file names can contain anything. */
/* A line break or a sign that turns the reading direction around could make a name look like another one. */
const visible = t => typeof t === 'string' ? t.replace(/[\n\r]/g, '↵').replace(/[\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, '�') : t;
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'style') Object.assign(el.style, v);
    else if (k in el && k !== 'list' && !k.includes('-')) el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...kids.flat(9).filter(k => k != null && k !== false).map(visible));
  return el;
}
function s(tag, attrs, ...kids) {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs || {})) k.startsWith('on') ? el.addEventListener(k.slice(2), v) : el.setAttribute(k, v);
  el.append(...kids.flat());
  return el;
}
const PATHS = {
  plus: 'M12 5v14M5 12h14', chev: 'm9 5 7 7-7 7', trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13', scan: 'M20 12a8 8 0 1 1-2.500-5.800M20 3v4.500h-4.500',
  edit: 'M4 20h4L19 9l-4-4L4 16zM13 7l4 4', dir: 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z', file: 'M6 3h8l4 4v14H6zM14 3v4h4',
  ok: 'm5 12.500 4.500 4.500L19 7.500', eye: 'M12 8v5M12 16.500v.1M12 3 2.500 20h19z', sun: 'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8M12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.500 1.500M17.500 17.500 19 19M19 5l-1.500 1.500M6.500 17.500 5 19', grid: 'M4 4h7v7H4zM13 4h7v7h-7zM4 13h7v7H4zM13 13h7v7h-7z',
};
const icon = n => s('svg', { class: 'i', viewBox: '0 0 24 24', 'aria-hidden': 'true' }, s('path', { d: PATHS[n] }));

const CATS = { ai: 'AI agents', dev: 'Developer', docker: 'Containers', models: 'AI models', system: 'System', custom: 'Your picks' };
const AGE_LABELS = ['last 7 days', '7 to 30 days', '30 to 90 days', '90 days to a year', 'over a year'];
const DAYS = [7, 30, 90];

/* ---- Formatting ---- */
function size(b) {
  const u = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
  let i = 0;
  while (b >= 999.5 && i < 5) { b /= 1000; i++; }
  return (i && b < 99.95 ? b.toFixed(b < 9.995 && i > 2 ? 2 : 1) : Math.round(b)) + ' ' + u[i];
}
const count = n => n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e4 ? Math.round(n / 1e3) + 'k' : n.toLocaleString('en');
function ago(t) {
  const d = Date.now() / 1000 - t;
  if (d < 60) return 'just now';
  for (const [n, u] of [[31536000, 'y'], [2592000, 'mo'], [86400, 'd'], [3600, 'h'], [60, 'min']]) if (d >= n) return Math.floor(d / n) + ' ' + u + ' ago';
}
const took = ms => ms < 1000 ? ms + ' ms' : ms < 90000 ? (ms / 1000).toFixed(1) + ' s' : ms < 600000 ? `${Math.floor(ms / 60000)} min ${Math.floor(ms / 1000) % 60} s` : Math.round(ms / 60000) + ' min';
/* The time from the tap to the answer. A slow login is named, because the scan is not to blame for it. */
const howScanned = m => { const all = m.total_ms ?? m.ms, wait = all - m.ms; return `${m.quick ? 'quick' : 'full'} scan ${ago(m.time)} in ${took(all)}${wait >= 1000 ? `, ${took(wait)} of it to connect` : ''}`; };
const whyScanned = m => m.why ? `Everything was read, because ${m.why}.` : m.again ? `${count(m.again)} ${m.again === 1 ? 'folder was' : 'folders were'} read again, because files in them got another name.` : '';
const when = t => new Date(t * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
const pct = d => d.total ? 100 * d.used / (d.used + d.avail || d.total) : 0;
const level = p => p >= 90 ? 'bad' : p >= 80 ? 'warn' : '';

/* ---- State ---- */
let born = null, state = null, view = null, needLogin = false, timer = 0;
let scan = null, plan = null, scanKey = '', history = [];
const ui = { cat: null, days: +localStorage.days || 30, open: new Set(), picked: new Map(), smart: new Map(), more: false, at: [], find: '', by: localStorage.by || 'hue', unit: 's' };
const app = document.getElementById('app'), bar = document.getElementById('bar'), tipBox = document.getElementById('tip');

async function api(path, body, method, signal) {
  const r = await fetch('/api/' + path, {
    method: method || (body === undefined ? 'GET' : 'POST'),
    headers: { 'X-Diskbroom': '1', ...(body !== undefined && { 'Content-Type': 'application/json' }) },
    body: body === undefined ? undefined : JSON.stringify(body),
    /* A request that hangs on a bad mobile connection must not stop the page. */
    signal: signal || AbortSignal.timeout(20000),
  }).catch(() => { throw new Error('No connection to diskbroom. Trying again.'); });
  const type = r.headers.get('content-type') || '';
  /* A login page of a proxy in front answers with HTML or a redirect to another site. */
  if (!type.includes('json')) throw new Error('No answer from diskbroom. Reload the page to sign in again.');
  const v = await r.json();
  if (r.status === 401 && path !== 'login') { needLogin = true; render(); }
  if (!r.ok) throw new Error(v.error || 'Request failed');
  return v;
}
function toast(msg) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.classList.add('on');
  clearTimeout(toast.t);
  toast.t = setTimeout(() => t.classList.remove('on'), 4500);
}
const attempt = f => async (...a) => { try { await f(...a); } catch (e) { toast(e.message); } };

function route() {
  const [, id, tab, ...at] = location.hash.split('/');
  let place = [];
  try { place = at.map(decodeURIComponent); } catch { /* a damaged link opens the first folder */ }
  return { id: id || null, tab: tab || 'clean', at: place };
}
/* The open folder is part of the address, so the back button and a reload work inside folders too. */
const ZOOM = ['folders', 'charts'], linkTo = (tab, at = ui.at) => ['#', view.id, tab, ...(ZOOM.includes(tab) ? at.map(encodeURIComponent) : [])].join('/');
const current = () => state?.servers.find(x => x.id === view.id);

/* Which scan the page was last drawn with. */
let shown = null, eventSeq = 0, watchCtl = null;

function stopWatch() {
  if (watchCtl) { watchCtl.abort(); watchCtl = null; }
}
async function watchEvents() {
  if (watchCtl || needLogin || document.hidden) return;
  const ctl = watchCtl = new AbortController();
  try {
    while (!needLogin && !document.hidden && watchCtl === ctl) {
      const ev = await api(`events?since=${eventSeq}`, undefined, 'GET', AbortSignal.any([ctl.signal, AbortSignal.timeout(35000)]));
      if (watchCtl !== ctl) return;
      if (ev.changed || (ev.seq && ev.seq !== eventSeq)) {
        eventSeq = ev.seq || eventSeq;
        await refresh();
        /* A running job reports often. Twice a second is enough to look live. */
        await new Promise(r => setTimeout(r, 500));
      }
    }
  } catch {
    if (watchCtl === ctl) {
      watchCtl = null;
      if (!needLogin && !document.hidden) { clearTimeout(timer); timer = setTimeout(refresh, 3000); }
    }
  }
}

async function refresh() {
  clearTimeout(timer);
  let failed = false;
  try {
    const next = await api('state');
    const shape = v => JSON.stringify(v && v.servers.map(x => [x, x.status.phase, x.status.error].map((y, i) => i ? y : { ...y, status: 0, elapsed: 0 })));
    const same = shape(next) === shape(state);
    /* The hub was updated. This page belongs to the old one, so it loads again unless something is selected or open. */
    born ??= next.version;
    if (next.version !== born && !ui.picked.size && !document.querySelector('dialog[open]')) return location.reload();
    state = next;
    if (next.seq) eventSeq = next.seq;
    needLogin = false;
    await loadScan();
    same && shown === scanKey && app.querySelector('.shell') ? tick() : render();
  } catch (e) {
    failed = true;
    if (!needLogin) { if (!state) app.replaceChildren(h('div', { className: 'login' }, h('p', {}, e.message))); else toast(e.message); }
  }
  const busy = state?.servers.some(x => x.status.phase !== 'idle');
  clearTimeout(timer);
  if (needLogin) stopWatch();
  else if (failed) timer = setTimeout(refresh, 3000);
  else if (!document.hidden) watchEvents();
  if (!failed && !needLogin && !busy) warm();
}
/* A full scan is fetched once and kept, so changing servers needs no wait. */
const loaded = new Map();
/* The server and its scan result. A hub before 1.0.1 only tells the time of the scan. */
const keyFor = sv => sv?.summary ? `${sv.id} ${sv.summary.rev ?? sv.summary.time}` : '';
const drawnFor = sv => scanKey.startsWith(sv.id + ' ');
async function fetchScan(sv) {
  const key = keyFor(sv), old = loaded.get(sv.id);
  if (old?.key === key) return old;
  const [scan, history, plan] = await Promise.all(['scan', 'history', 'plan'].map(x => api(`servers/${sv.id}/${x}`)));
  const got = { key, scan, history, plan };
  /* A slow answer must not replace that of a newer scan. */
  if (keyFor(state.servers.find(x => x.id === sv.id)) === key) loaded.set(sv.id, got);
  return got;
}
/* Shows the old result until the new one is here. A failed request is tried again by the next refresh. */
async function loadScan() {
  const sv = current(), key = keyFor(sv);
  if (key === scanKey) return;
  const got = key ? await fetchScan(sv) : { scan: null, plan: null, history: [] };
  if (keyFor(current()) !== key) return;
  if (!scan || !sv || !drawnFor(sv)) { ui.open.clear(); ui.at = []; ui.cat = null; ui.find = ''; }
  const same = scan && sv && drawnFor(sv), before = [...ui.picked.values()];
  ui.picked.clear();
  if (!same) ui.smart.clear();
  ({ scan, history, plan } = got); scanKey = key; looks.clear();
  /* An open question was about the older scan. */
  const asked = document.querySelector('dialog.clean[open]');
  if (asked) { asked.close(); toast('There is a newer scan. Look at the selection again.'); }
  /* A selection made while a scan was running stays, with the new sizes. What was picked by hand has no check in the
     scan and can be another file by now, so it has to be picked again. */
  if (same) for (const { g, it } of before) {
    const group = scan.groups.find(x => x.id === g.id), item = group?.items.find(x => x.path === it.path);
    if (item) pick(group, item, true);
  }
  if (same && !asked && before.some(p => p.g.id === 'custom')) toast('There is a newer scan. Pick single files and folders again.');
  if (key) markKept();
  if (same && history.at(-2)?.t === 'clean') toast(`Cleanup done, freed ${size(history.at(-2).freed)}`);
}
async function warm() {
  for (const sv of state.servers) if (keyFor(sv)) try { await fetchScan(sv); } catch { return; }
}

/* Things marked "always keep" cannot be picked anywhere. The hub refuses them too. */
function markKept() {
  const keys = new Set(plan.keep);
  for (const g of scan.groups) for (const i of g.items) {
    i.rule = g.id;
    if (keys.has(i.path || 'rule:' + g.id)) { i.was ??= i.blocked || ''; i.blocked = 'you always keep this'; i.kept = true; ui.picked.delete(keyOf(g.id, i.path)); }
    else if (i.kept) { i.blocked = i.was || undefined; i.kept = false; }
  }
}
const setKeep = (rule, path, on) => attempt(async () => {
  const id = view.id;
  await api(`servers/${id}/keep`, { rule, path, on });
  const next = await api(`servers/${id}/plan`), got = loaded.get(id);
  if (got) got.plan = next;
  if (view.id !== id) return;
  plan = next;
  markKept(); render();
  toast(on ? 'Kept. It will not be suggested or deleted here.' : 'It can be cleaned again.');
});

/* ---- Charts ---- */
function tip(ev, title, text) {
  tipBox.replaceChildren(h('b', {}, title), text);
  tipBox.hidden = false;
  const r = tipBox.getBoundingClientRect();
  tipBox.style.left = Math.max(8, Math.min(innerWidth - r.width - 8, ev.clientX + 14)) + 'px';
  tipBox.style.top = (ev.clientY + r.height + 24 > innerHeight ? ev.clientY - r.height - 12 : ev.clientY + 16) + 'px';
}
const untip = () => { tipBox.hidden = true; };
const hover = (title, text) => ({ onpointermove: e => tip(e, title, text), onpointerleave: untip });

const pt = (rad, ang) => `${(rad * Math.cos(ang)).toFixed(3)} ${(rad * Math.sin(ang)).toFixed(3)}`;
function ring(r, R, a, b) {
  const big = b - a > Math.PI ? 1 : 0;
  return `M${pt(R, a)}A${R} ${R} 0 ${big} 1 ${pt(R, b)}L${pt(r, b)}A${r} ${r} 0 ${big} 0 ${pt(r, a)}Z`;
}
function donut(parts, mid, sub, label) {
  const total = parts.reduce((a, p) => a + p.value, 0) || 1, R = 50, r = 34;
  let a = -Math.PI / 2;
  const svg = s('svg', { viewBox: '-53 -53 106 106', role: 'img', 'aria-label': `${label}: ` + parts.map(p => `${p.name} ${size(p.value)}`).join(', ') });
  for (const p of parts.filter(p => p.value > 0)) {
    const part = Math.min(p.value / total, .99999), b = a + part * 2 * Math.PI;
    svg.append(s('path', { d: ring(r, R, a, b), style: `fill:${p.color}`, ...hover(size(p.value), `${p.name}, ${Math.round(part * 100)}%`) }));
    a = b;
  }
  svg.append(s('text', { class: 'mid', y: 3 }, mid), s('text', { class: 'sub', y: 17 }, sub));
  return svg;
}
function meter(d, big) {
  const p = pct(d);
  return h('div', { className: `meter ${level(p)} ${big ? 'big' : ''}`, role: 'img', 'aria-label': `${Math.round(p)}% full` }, h('i', { style: { width: p + '%' } }));
}
function trend(points) {
  const W = Math.min(1050, innerWidth - (innerWidth > 900 ? 400 : 80)), H = 190, L = 58, B = 24, T = 8;
  const x0 = points[0].time, x1 = points.at(-1).time, vs = points.map(p => p.used);
  let lo = Math.min(...vs), hi = Math.max(...vs);
  const pad = Math.max((hi - lo) * .15, hi * .01); lo = Math.max(0, lo - pad); hi += pad;
  const X = t => L + (W - L - 10) * (t - x0) / (x1 - x0 || 1), Y = v => T + (H - T - B) * (1 - (v - lo) / (hi - lo || 1));
  const line = points.map((p, i) => (i ? 'L' : 'M') + X(p.time).toFixed(1) + ' ' + Y(p.used).toFixed(1)).join('');
  const cx = s('line', { class: 'cx', y1: T, y2: H - B, visibility: 'hidden' }), dot = s('circle', { r: 5, visibility: 'hidden' });
  const svg = s('svg', { class: 'trend', viewBox: `0 0 ${W} ${H}`, preserveAspectRatio: 'none', role: 'img', 'aria-label': `Used space from ${size(points[0].used)} to ${size(points.at(-1).used)}` });
  for (const v of [lo, (lo + hi) / 2, hi]) svg.append(s('line', { class: 'grid', x1: L, x2: W, y1: Y(v), y2: Y(v) }), s('text', { x: 0, y: Y(v) + 4 }, size(v)));
  const day = t => new Date(t * 1000).toLocaleDateString([], { day: 'numeric', month: 'short' });
  svg.append(s('text', { x: L, y: H - 5 }, day(x0)), s('text', { x: W, y: H - 5, 'text-anchor': 'end' }, day(x1)));
  svg.append(s('path', { class: 'ar', d: `${line}L${X(x1)} ${H - B}L${X(x0)} ${H - B}Z` }), s('path', { class: 'ln', d: line }), cx, dot);
  svg.removeAttribute('preserveAspectRatio');
  svg.addEventListener('pointermove', e => {
    const box = svg.getBoundingClientRect(), k = Math.min(box.width / W, box.height / H), x = (e.clientX - box.left - (box.width - W * k) / 2) / k;
    const p = points.reduce((a, b) => Math.abs(X(b.time) - x) < Math.abs(X(a.time) - x) ? b : a);
    for (const [n, v] of [['x1', X(p.time)], ['x2', X(p.time)], ['visibility', 'visible']]) cx.setAttribute(n, v);
    for (const [n, v] of [['cx', X(p.time)], ['cy', Y(p.used)], ['visibility', 'visible']]) dot.setAttribute(n, v);
    tip(e, size(p.used), when(p.time));
  });
  svg.addEventListener('pointerleave', () => { untip(); cx.setAttribute('visibility', 'hidden'); dot.setAttribute('visibility', 'hidden'); });
  return svg;
}
/* Squarified treemap: rows are filled while the cells keep getting closer to squares. */
function layout(items, W, H) {
  const out = [], total = items.reduce((a, i) => a + i.v, 0), k = W * H / total;
  let x = 0, y = 0, w = W, ht = H, i = 0;
  while (i < items.length) {
    const side = Math.min(w, ht), row = [];
    let sum = 0, worst = Infinity;
    while (i < items.length) {
      const v = Math.max(items[i].v * k, .01), n = sum + v, all = [...row, v];
      const bad = Math.max(...all.map(q => Math.max(side * side * q / (n * n), n * n / (side * side * q))));
      if (bad > worst) break;
      row.push(v); sum = n; worst = bad; i++;
    }
    const thick = sum / side;
    let p = 0;
    row.forEach((v, j) => {
      const len = v / thick, it = items[i - row.length + j];
      out.push(w >= ht ? { it, x, y: y + p, w: thick, h: len } : { it, x: x + p, y, w: len, h: thick });
      p += len;
    });
    if (w >= ht) { x += thick; w -= thick; } else { y += thick; ht -= thick; }
  }
  return out;
}

/* ---- Selection ---- */
const dayIndex = () => DAYS.indexOf(ui.days);
/* What a cleanup already took away stays hidden until the next scan is done. */
let goneRef = null, goneExact = null, goneDirs = [];
function isGone(path, rule) {
  const list = current()?.gone;
  if (!list || !list.length) return false;
  if (list !== goneRef) {
    goneRef = list;
    goneExact = new Set(list);
    goneDirs = list.filter(k => !k.startsWith('rule:')).map(k => k + '/');
  }
  if (!path) return goneExact.has('rule:' + rule);
  if (goneExact.has(path)) return true;
  for (let i = 0; i < goneDirs.length; i++) if (path.startsWith(goneDirs[i])) return true;
  return false;
}
const value = it => it.blocked || isGone(it.path, it.rule) ? 0 : it.older ? it.older[dayIndex()] : it.size;
const keyOf = (rule, path) => rule + '|' + path;
function pick(g, it, on) {
  const k = keyOf(g.id, it.path);
  on && value(it) > 0 ? ui.picked.set(k, { g, it }) : ui.picked.delete(k);
}
/* A folder and something inside it count once. */
const selection = () => once([...ui.picked.values()]);
function once(list) {
  const all = list.filter(p => value(p.it) > 0);
  const whole = new Set(all.filter(p => p.it.path && !p.it.older).map(p => p.it.path));
  return all.filter(({ it }) => {
    if (!it.path) return true;
    for (let i = it.path.lastIndexOf('/'); i > 0; i = it.path.lastIndexOf('/', i - 1)) if (whole.has(it.path.slice(0, i))) return false;
    return true;
  });
}
const bytes = list => list.reduce((a, p) => a + bytesOf(p), 0);
/* What can go: the safe part, all of it, and what that is by category. The hub has the same rule in smart.rs. */
function totals() {
  const all = scan.groups.flatMap(g => g.items.map(it => ({ g, it }))), whole = once(all), safe = bytes(once(all.filter(p => p.g.safe))), can = bytes(whole), cats = {};
  for (const p of whole) cats[p.g.cat] = (cats[p.g.cat] || 0) + value(p.it);
  return { safe, can, check: Math.max(0, can - safe), cats };
}
const safePicks = () => scan.groups.filter(g => g.safe).flatMap(g => g.items.filter(i => value(i) > 0).map(it => ({ g, it })));
function pickSafe() {
  const list = safePicks(), on = !list.every(p => ui.picked.has(keyOf(p.g.id, p.it.path)));
  for (const p of list) pick(p.g, p.it, on);
  render();
}
/* Leads to a list on the clean up page. The largest group of it is opened, so its paths are there at once. */
function jump(part) {
  const groups = live().filter(g => g.safe === (part === 'safe') && g.v > 0).sort((a, b) => b.v - a.v), first = groups.find(g => g.how !== 'command');
  ui.cat = null;
  if (first) ui.open.add(first.id);
  if (view.tab !== 'clean') window.history.pushState(null, '', linkTo('clean'));
  render();
  const at = document.getElementById(part);
  at?.scrollIntoView({ block: 'start' });
  at?.focus({ preventScroll: true });
}

/* Folders of installed programs and hidden app folders. The terminal screen has the same rule. */
const PROGRAM = /^\/(opt|usr|var\/lib|snap)\/|\/\.(?!cache\/|Trash)[^/]+\/|\/node_modules\//;
const inUse = path => PROGRAM.test(path + '/') && h('div', {}, h('span', { className: 'tag warn' }, icon('eye'), 'May break an installed app'));
const verb = it => scan.tracks_use && !it?.swept ? 'used' : 'changed';
const CUSTOM = { id: 'custom', cat: 'custom', title: 'Picked by hand', safe: false };

/* Always there on a scanned server, also while nothing is selected. */
function drawBar() {
  const sv = current();
  bar.hidden = !scan || !sv || !drawnFor(sv);
  if (bar.hidden) return;
  const sel = selection(), total = bytes(sel), cleaning = sv.status.phase === 'clean', t = totals(), risky = sel.filter(p => !p.g.safe).length;
  bar.replaceChildren(
    h('div', { className: 'grow', role: 'status' }, h('b', { className: 'big' }, size(total)), h('div', { className: 'small' }, sel.length ? `${sel.length} ${sel.length === 1 ? 'item' : 'items'} selected${risky ? `, ${risky} to check first` : ''}` : `Nothing selected of ${size(t.can)}`)),
    sel.length > 0 && h('button', { className: 'btn flat', onclick: () => { ui.picked.clear(); render(); } }, 'Clear') || '',
    sel.length ? h('button', { className: 'btn kill', disabled: cleaning, onclick: () => confirmClean(sel, total) }, icon('trash'), cleaning ? 'Cleaning' : 'Review')
      : h('button', { className: 'btn', disabled: !t.can, onclick: () => jump(t.safe ? 'safe' : 'check') }, 'Choose items'));
}
/* `v` and `days` are set for smart picks, which carry their own age limit. */
const bytesOf = p => p.v ?? value(p.it), daysOf = p => p.days ?? (p.it.older ? ui.days : 0);
function confirmClean(sel, total) {
  const groups = new Map();
  for (const p of sel) { const g = groups.get(p.g.id) || { g: p.g, n: 0, v: 0, days: daysOf(p) }; g.n++; g.v += bytesOf(p); groups.set(p.g.id, g); }
  const risky = [...groups.values()].some(x => !x.g.safe), sv = current(), rev = sv.summary?.rev, key = scanKey;
  /* Exactly what is listed here is sent, whatever happens to the page meanwhile. */
  const items = sel.map(p => ({ rule: p.g.id, path: p.it.path, days: daysOf(p) })), fresh = () => keyFor(current()) === key && scanKey === key;
  if (!fresh()) return toast('There is a newer scan. Look at the selection again.');
  const paths = x => sel.filter(p => p.g.id === x.g.id && p.it.path).map(p => h('div', {}, p.it.path, x.g.id === 'custom' && inUse(p.it.path)));
  dialog(close => [
    h('h2', {}, `Free ${size(total)} on ${sv.name}?`),
    h('p', { className: 'dim' }, 'This deletes for good. There is no trash to restore from.'),
    h('ul', { className: 'sum' }, [...groups.values()].sort((a, b) => b.v - a.v).map(x => h('li', {},
      h('span', { className: 'grow' }, x.g.title, h('span', { className: 'dim small' }, x.days ? ` · older than ${x.days} days` : x.n > 1 ? ` · ${x.n} items` : '',
        paths(x).length > 0 && h('details', { open: !x.g.safe }, h('summary', {}, x.n > 1 ? `All ${x.n} paths` : 'Path'), h('div', { className: 'mono' }, paths(x))))),
      x.g.safe ? null : tag(false), h('span', { className: 'num' }, size(x.v))))),
    risky && h('div', { className: 'note warn' }, 'Items marked “Check first” may not come back by themselves. Go back if you are unsure about one.',
      h('label', { className: 'seen' }, h('input', { type: 'checkbox', onchange: e => { e.target.closest('dialog').querySelector('.kill').disabled = !e.target.checked; } }), 'I looked at every path above')),
    h('p', { className: 'dim small' }, 'Sizes are estimates. Data that is also linked from elsewhere frees nothing until its last link is gone.'),
    h('div', { className: 'btns' }, h('button', { className: 'btn', onclick: close }, 'Go back'),
      h('button', { className: 'btn kill', disabled: risky, onclick: async e => {
        const button = e.currentTarget;
        if (button.disabled) return;
        button.disabled = true;
        if (!fresh()) { close(); return toast('There is a newer scan. Look at the selection again.'); }
        /* Without an answer nobody knows if the cleanup started, so the question is not left open to be sent again. */
        try { await api(`servers/${sv.id}/clean`, { items, rev }); } catch (x) { close(); toast(x.message); return refresh(); }
        if (view.id === sv.id) { ui.picked.clear(); ui.smart.clear(); }
        close(); toast('Cleaning started'); refresh();
      } }, `Delete ${size(total)}`))]).classList.add('clean');
}
function dialog(build) {
  const d = h('dialog', { onclose: () => d.remove() });
  d.append(...build(() => d.close()).filter(Boolean));
  d.setAttribute('aria-label', d.querySelector('h2').textContent);
  document.body.append(d);
  d.showModal();
  return d;
}

/* ---- Pages ---- */
const tag = safe => safe ? h('span', { className: 'tag good' }, icon('ok'), 'Safe') : h('span', { className: 'tag warn' }, icon('eye'), 'Check first');
const main = d => [...d.disks].sort((a, b) => pct(b) - pct(a))[0];

function render() {
  view = route();
  if (ZOOM.includes(view.tab)) ui.at = view.at;
  shown = scanKey;
  untip();
  if (needLogin) {
    bar.hidden = true;
    /* Coming back from a password manager must not empty the field. */
    if (!app.querySelector('.login form')) app.replaceChildren(loginPage());
    return;
  }
  if (!state) return;
  const was = document.activeElement, inside = app.contains(was), sv = current();
  document.title = sv ? `${sv.name} · diskbroom` : 'diskbroom';
  app.replaceChildren(h('div', { className: 'shell' }, sidebar(), h('main', { tabIndex: -1 }, sv ? serverPage(sv) : homePage())));
  drawBar();
  if (inside) refocus(was);
  if (sv && view.tab === 'folders' && scan) drawMap();
  tick();
}
/* Everything is drawn anew, so the keyboard has to be put back where it was, with what was typed. */
function refocus(was) {
  const k = was.dataset.k, like = e => e.textContent === was.textContent && e.ariaLabel === was.ariaLabel;
  const now = k ? app.querySelector(`[data-k="${CSS.escape(k)}"]`) : [...app.querySelectorAll(was.tagName)].find(like);
  (now && !now.disabled ? now : app.querySelector('main')).focus({ preventScroll: true });
  if (now?.classList.contains('find') && now.tagName === 'INPUT') { now.value = was.value; now.setSelectionRange(was.selectionStart, was.selectionEnd); }
}
/* Updates running jobs in place, so open lists and scroll position stay as they are. */
function tick() {
  for (const el of app.querySelectorAll('[data-job]')) {
    const sv = state.servers.find(x => x.id === el.dataset.job);
    if (sv) el.replaceChildren(...jobText(sv));
  }
}
function jobText(sv) {
  const t = sv.status, share = t.used ? Math.min(99, 100 * t.bytes / t.used) : 0;
  const text = t.phase === 'clean' ? `${t.note}${t.bytes ? ', ' + size(t.bytes) + ' freed so far' : ''}`
    : t.note || `${count(t.files)} files, ${size(t.bytes)}${t.used ? ' of ' + size(t.used) : ''}`;
  return [h('b', {}, t.phase === 'clean' ? 'Cleaning' : 'Scanning'), ' ', h('span', { className: 'dim' }, text + (sv.elapsed >= 1000 ? `, ${took(sv.elapsed)}` : '')),
    h('div', { className: 'meter' }, h('i', { style: { width: (t.phase === 'clean' ? 0 : share) + '%', background: 'var(--ai)' } }))];
}
function sidebar() {
  return h('nav', { className: 'side', 'aria-label': 'Servers' },
    h('a', { className: 'brand', href: '#/' }, h('img', { src: `/icon.svg?v=${state?.version || ''}`, alt: 'All servers' }), h('span', {}, 'diskbroom')),
    h('a', { className: `nav home ${view.id ? '' : 'on'}`, href: '#/' }, h('b', {}, 'All servers')),
    state.servers.map(sv => {
      const d = sv.summary && main(sv.summary);
      return h('a', { className: `nav ${view.id === sv.id ? 'on' : ''}`, href: `#/${sv.id}`, 'aria-current': view.id === sv.id && 'page' },
        h('div', { className: 'row' }, h('b', { className: 'grow' }, sv.name), h('span', { className: 'dim small' }, sv.status.phase !== 'idle' ? '…' : d ? Math.round(pct(d)) + '%' : '')), d && meter(d));
    }),
    h('button', { className: 'btn flat add', 'aria-label': 'Add server', onclick: () => serverForm() }, icon('plus'), h('span', {}, 'Add server')),
    h('div', { className: 'foot' },
      h('button', { className: 'btn flat icon', title: 'Light or dark', 'aria-label': 'Switch light or dark', onclick: () => { localStorage.theme = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark'; theme(); } }, icon('sun')),
      h('a', { className: 'dim small grow', href: 'https://github.com/dhruvkej9/diskbroom', target: '_blank', rel: 'noopener' }, 'v' + state.version),
      state.login && h('button', { className: 'btn flat small', onclick: attempt(async () => { await api('logout', {}); stopWatch(); location.hash = '#/'; location.reload(); }) }, 'Sign out')));
}
function theme() {
  document.documentElement.dataset.theme = localStorage.theme || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
}
const startScan = (sv, full) => attempt(async () => { await api(`servers/${sv.id}/scan`, { full: !!full }); await refresh(); });
const jobBox = sv => h('div', { className: 'panel job', 'aria-live': 'off' }, h('div', { className: 'grow', 'data-job': sv.id }),
  sv.status.phase === 'scan' && h('button', { className: 'btn', onclick: attempt(async () => { await api(`servers/${sv.id}/cancel`, {}); refresh(); }) }, 'Stop'));

const parts = (safe, check) => `${size(safe)} safe, ${size(check)} to check first`;
function homePage() {
  const list = state.servers, done = list.filter(x => x.summary), idle = list.filter(x => x.status.phase === 'idle');
  const can = done.reduce((a, x) => a + x.summary.safe + x.summary.review, 0);
  const cats = {};
  for (const x of done) for (const [c, v] of Object.entries(x.summary.cats)) cats[c] = (cats[c] || 0) + v;
  return [
    h('div', { className: 'panel total' },
      h('div', { className: 'grow' }, can ? [h('div', { className: 'hero' }, size(can)), h('p', { className: 'dim' }, `can go at most, on ${done.length} scanned ${done.length === 1 ? 'server' : 'servers'}: ${parts(done.reduce((a, x) => a + x.summary.safe, 0), done.reduce((a, x) => a + x.summary.review, 0))}`)]
        : [h('h1', {}, 'All servers'), h('p', { className: 'dim' }, done.length ? 'Nothing to clean right now.' : 'Scan a server to see what fills it. Scanning never changes a file.')]),
      h('div', { className: 'btns' }, h('button', { className: 'btn', onclick: () => serverForm() }, icon('plus'), 'Add server'),
        h('button', { className: 'btn main', disabled: !idle.length, onclick: attempt(async () => {
          /* Each server on its own: one that cannot start must not hide the others. */
          const asked = await Promise.allSettled(idle.map(x => api(`servers/${x.id}/scan`, {}))), failed = asked.find(x => x.status === 'rejected');
          await refresh();
          if (failed) throw failed.reason;
        }) }, icon('scan'), 'Scan all')),
      can > 0 && split(cats, true)),
    h('div', { className: 'fleet' }, list.map(sv => {
      const m = sv.summary, d = m && main(m);
      return h('div', { className: 'panel card' },
        h('div', {}, h('a', { href: `#/${sv.id}` }, sv.name), h('div', { className: 'dim small' }, m ? howScanned(m) : sv.auth === 'local' ? 'this machine' : sv.host), m?.why && h('div', { className: 'dim small' }, whyScanned(m))),
        h('div', { className: 'use' }, sv.status.phase !== 'idle' ? h('div', { 'data-job': sv.id }) : sv.status.error ? h('span', { className: 'small', style: { color: 'var(--bad)' } }, sv.status.error)
          : d ? [h('div', { className: 'small' }, `${size(d.used)} of ${size(d.total)} · `, h('b', {}, `${size(d.avail)} free`)), meter(d, true), flags(m)] : h('span', { className: 'dim' }, 'Not scanned yet')),
        m && m.safe + m.review > 0 && h('div', { className: 'can' }, h('div', {}, h('b', { className: 'big' }, size(m.safe + m.review)), h('span', { className: 'dim small' }, ' can go'), h('div', { className: 'dim small' }, parts(m.safe, m.review))), split(m.cats)),
        h('div', { className: 'btns' }, h('button', { className: 'btn', disabled: sv.status.phase !== 'idle', 'aria-label': `Scan ${sv.name}`, onclick: startScan(sv) }, 'Scan'),
          m && h('a', { className: 'btn tint', href: `#/${sv.id}`, 'aria-label': `Clean up ${sv.name}` }, 'Clean up')));
    })), updates()];
}
function updates() {
  const u = state.update;
  if (!u) return null;
  const text = { true: ['Updates install by themselves. To stop them: ', 'sudo diskbroom update off'], false: ['Automatic updates are off. To start them: ', 'sudo diskbroom update on'] }[u.auto] || ['Automatic updates are not set up. Run the install command from the README once.', ''];
  return h('p', { className: `small updates ${u.time && !u.ok ? 'bad' : 'dim'}` }, `diskbroom ${state.version}. `, text[0], text[1] && h('span', { className: 'mono' }, text[1]), u.time > 0 && ` Last check ${ago(u.time)}: ${u.text}.`);
}
/* What kinds of data can go, as one bar in the colours of the kinds. */
function split(cats, names) {
  const list = Object.keys(CATS).filter(c => cats[c] > 0);
  return h('div', { className: 'split' },
    h('div', { className: 'stack', role: 'img', 'aria-label': list.map(c => `${CATS[c]} ${size(cats[c])}`).join(', ') }, list.map(c => h('i', { style: { flex: cats[c], background: `var(--${c})` }, ...hover(size(cats[c]), CATS[c]) }))),
    names && h('div', { className: 'key' }, list.map(c => h('span', {}, h('i', { className: 'dot', style: { background: `var(--${c})` } }), CATS[c], h('b', {}, size(cats[c]))))));
}
function flags(m) {
  const out = [];
  for (const d of m.disks) {
    const p = pct(d), i = d.inodes ? 100 * d.inodes_used / d.inodes : 0;
    if (level(p)) out.push(h('span', { className: `tag ${level(p)}` }, icon('eye'), `${d.mount} ${p >= 90 ? 'almost full' : 'filling up'}`));
    if (i >= 80) out.push(h('span', { className: 'tag bad' }, icon('eye'), `${d.mount} out of file slots soon`));
  }
  if (!m.root) out.push(h('span', { className: 'tag warn' }, 'no root access, partial view'));
  return out.length ? h('div', { style: { display: 'flex', gap: '6px', flexWrap: 'wrap' } }, out) : null;
}

const TABS = { clean: 'Clean up', folders: 'Folders', files: 'Big files', charts: 'Charts', log: 'History' };
function serverPage(sv) {
  const busy = sv.status.phase !== 'idle', m = sv.summary, ready = scan && drawnFor(sv);
  const last = ready && history.at(-1)?.t === 'scan' && history.at(-2)?.t === 'clean' ? history.at(-2) : null;
  return [
    h('div', { className: 'head' },
      h('div', { className: 'grow' }, h('h1', {}, sv.name), h('p', { className: 'dim small' }, m ? `${m.os} · ${count(m.files)} files · ${howScanned(m)}` : sv.auth === 'local' ? 'This machine' : [sv.user, sv.host].filter(Boolean).join('@')), m && whyScanned(m) && h('p', { className: 'dim small' }, whyScanned(m))),
      h('div', { className: 'btns' },
        h('button', { className: 'btn icon', title: 'Edit server', 'aria-label': 'Edit server', onclick: () => serverForm(sv) }, icon('edit')),
        h('button', { className: 'btn main', disabled: busy, onclick: startScan(sv) }, icon('scan'), m ? 'Scan again' : 'Scan'),
        m && h('button', { className: 'btn', disabled: busy, title: 'Reads every file again. Happens by itself once a day.', onclick: startScan(sv, true) }, 'Full scan'))),
    busy && jobBox(sv),
    sv.status.error && h('div', { className: 'note bad', role: 'alert' }, sv.status.error),
    last && cleaned(last),
    m && ready && !m.root && h('div', { className: 'note warn' }, `This scan is not complete. It ran without root, so ${count(scan.unreadable)} folders stayed closed${scan.closed?.length ? ', and at most your own home was read on ' + scan.closed.join(', ') : ''}. Reading folders of others would change when they were last used. Allow passwordless sudo or add a sudo password to see and clean everything.`),
    m && ready && m.root && scan.unreadable > 0 && h('div', { className: 'note warn' }, `${count(scan.unreadable)} folders could not be read, so the totals are not complete.`),
    m && ready && scan.wsl && h('div', { className: 'note' }, 'This is WSL. Windows drives such as /mnt/c are never scanned. Linux reuses the space you free. To give it back to Windows, run ', h('span', { className: 'mono' }, 'wsl --shutdown'), ' and then compact the virtual disk.'),
    m && !ready ? h('p', { className: 'dim' }, 'Loading the last scan') : !m ? !busy && h('div', { className: 'panel empty' }, h('h2', {}, 'Not scanned yet'), h('p', { className: 'dim' }, 'A scan reads file sizes at the lowest priority. It changes nothing.'), h('button', { className: 'btn main', onclick: startScan(sv) }, icon('scan'), 'Scan now'))
      : [summaryPanel(),
        h('div', { className: 'tabs' }, Object.entries(TABS).map(([k, t]) => h('a', { href: linkTo(k), className: view.tab === k ? 'on' : '', 'aria-current': view.tab === k && 'page' }, t))),
        ({ clean: cleanTab, folders: folderTab, files: filesTab, charts: chartsTab, log: logTab }[view.tab] || cleanTab)()]];
}
function cleaned(c) {
  const bad = c.items.filter(i => i.error);
  return h('div', { className: `note ${bad.length || c.error ? 'warn' : 'good'}` }, h('b', {}, `Freed ${size(c.freed)}`), bad.length ? `. ${bad.length} ${bad.length === 1 ? 'item was' : 'items were'} left alone:` : ' in the last cleanup.',
    bad.length > 0 && h('ul', { className: 'small' }, bad.slice(0, 6).map(i => h('li', {}, h('span', { className: 'mono' }, i.path || i.rule), ' ', i.error))));
}
const live = () => scan.groups.map(g => ({ ...g, v: g.items.reduce((a, i) => a + value(i), 0) })).filter(g => g.v > 0 || g.items.some(i => i.blocked));
const catTotals = t => Object.keys(CATS).filter(c => t[c]).map(c => ({ id: c, name: CATS[c], value: t[c], color: `var(--${c})` }));
const diskRow = d => h('div', { className: 'disk' }, h('div', { className: 'row small' }, h('span', { className: 'mono' }, d.mount), h('span', {}, h('b', {}, size(d.avail)), ` free of ${size(d.total)}`)), meter(d, true));
function summaryPanel() {
  const disks = [...scan.disks].sort((a, b) => b.total - a.total);
  const { can, safe, check, cats: byCat } = totals(), cats = catTotals(byCat), list = safePicks(), all = list.length > 0 && list.every(p => ui.picked.has(keyOf(p.g.id, p.it.path)));
  const smart = plan.picks.filter(p => p.on && !isGone(p.path, p.rule)), ways = (k, name, v, text, button) => h('li', { 'data-way': k }, h('div', { className: 'grow' }, h('div', { className: 'row' }, name, h('b', { className: 'num' }, size(v))), h('div', { className: 'dim small' }, text)), button);
  return h('section', { className: 'panel top' },
    h('div', {}, h('div', { className: 'dim' }, 'Up to this much can go'), h('div', { className: 'hero' }, size(can)),
      h('ul', { className: 'ways' },
        ways('safe', tag(true), safe, 'Comes back by itself or has no further use.', h('button', { className: 'btn main', 'data-k': 'waysafe', disabled: !safe, 'aria-pressed': String(all), onclick: pickSafe }, all ? 'Unselect' : 'Select safe')),
        ways('check', tag(false), check, 'May not come back. Look at the paths, then pick.', h('button', { className: 'btn', 'data-k': 'waycheck', disabled: !check, onclick: () => jump('check') }, 'See paths'))),
      smart.length > 0 && h('p', { className: 'dim small' }, `Smart pick, ${size(smart.reduce((a, p) => a + p.size, 0))}, is the part of the safe items that fits this server best. `, h('button', { className: 'link', 'data-k': 'waysmart', onclick: () => jump('smart') }, 'See it')),
      h('details', { className: 'small how' }, h('summary', { className: 'dim' }, 'How this is counted'),
        h('p', { className: 'dim' }, `These are estimates from the last scan. Chats, logs and temp files count when they are older than ${ui.days} days. What is in use, always kept or already removed is left out, and something inside a folder that can go counts once. A file with several names (hard links, as in pnpm or uv) counts at one of them, but its space is free only when the last name is gone, so a cleanup can free less.`)),
      h('div', { className: 'disks' }, disks.slice(0, 3).map(diskRow), disks.length > 3 && h('details', { style: { marginTop: '12px' } }, h('summary', { className: 'dim small' }, `${disks.length - 3} smaller disks`), disks.slice(3).map(diskRow))),
      h('div', { style: { marginTop: '12px' } }, flags({ ...scan, root: true }))),
    h('div', { className: 'pie' }, donut(cats, size(can), 'to clean', 'Cleanable space'),
      h('ul', { className: 'legend' }, cats.map(c => h('li', {}, h('button', { 'aria-pressed': String(ui.cat === c.id), 'data-k': 'cat' + c.id, title: 'Show only this',
        onclick: () => { ui.cat = ui.cat === c.id ? null : c.id; if (view.tab !== 'clean') location.hash = `#/${view.id}/clean`; render(); } },
        h('span', { className: 'dot', style: { background: c.color } }), h('span', { className: 'grow' }, c.name), h('span', { className: 'num' }, size(c.value))))))));
}

const FULL = { calm: 'There is plenty of room, so only clear cases are selected.', watch: 'The disk is filling up, so more is selected.', urgent: 'The disk is almost full, so everything safe is selected.' };
const isOn = p => ui.smart.get(keyOf(p.rule, p.path)) ?? p.on;
function smartPanel() {
  const all = plan.picks.filter(p => !isGone(p.path, p.rule)), show = ui.more ? all : all.slice(0, 6), busy = current()?.status.phase === 'clean';
  const calc = () => {
    const chosen = all.filter(isOn), whole = chosen.filter(p => p.path && !p.days).map(p => p.path + '/');
    /* Something inside a chosen folder goes with it. */
    const on = chosen.filter(p => !whole.some(w => p.path.startsWith(w)));
    return { on, total: on.reduce((a, p) => a + p.size, 0) };
  };
  let cur = calc();
  const goText = () => cur.on.length ? `Review ${size(cur.total)}` : 'Nothing selected';
  const goBtn = all.length > 0 && h('button', { className: 'btn main', 'data-k': 'smartgo', disabled: !cur.on.length || busy,
    onclick: () => confirmClean(cur.on.map(p => ({ g: { id: p.rule, title: p.title, safe: p.safe }, it: { path: p.path }, v: p.size, days: p.days })), cur.total) }, icon('trash'), goText());
  const facts = [
    plan.full_in_days != null && plan.full_in_days < 730 ? [h('b', {}, plan.full_in_days < 1 ? 'Full within a day' : `Full in about ${plan.full_in_days} ${plan.full_in_days === 1 ? 'day' : 'days'}`), ` at ${size(plan.per_day)} a day`] : plan.per_day != null && ['Used space is steady'],
    plan.growing[0] && [h('b', {}, plan.growing[0].title), ` grows ${size(plan.growing[0].per_day)} a day`],
    [plan.cleanups ? `Learned from ${plan.cleanups} past ${plan.cleanups === 1 ? 'cleanup' : 'cleanups'}` : 'Learns from what you clean and what you skip'],
  ].filter(Boolean);
  return h('section', { className: 'panel smart', id: 'smart', tabIndex: -1 },
    h('div', { className: 'smhead' }, h('div', { className: 'grow' }, h('h2', {}, 'Smart pick for this server'), h('p', { className: 'dim small' }, 'Its own selection, apart from the lists below. ', !all.length ? 'Nothing worth cleaning right now.' : all.some(p => p.on) ? FULL[plan.level] : 'Nothing is selected for you, because all of it was used lately or needs a look first.')), goBtn),
    h('ul', {}, show.map(p => {
      const k = keyOf(p.rule, p.path);
      const li = h('li', { className: isOn(p) ? '' : 'off' }, h('label', {},
        h('input', { type: 'checkbox', 'data-k': 's' + k, checked: isOn(p), onchange: e => {
          ui.smart.set(k, e.target.checked);
          li.className = e.target.checked ? '' : 'off';
          cur = calc();
          if (goBtn) { goBtn.disabled = !cur.on.length || busy; goBtn.lastChild.textContent = goText(); }
        } }),
        h('span', { className: 'body' }, h('span', { className: 'ttl' }, h('span', { className: 'dot', style: { background: `var(--${p.cat})` } }), p.title, tag(p.safe)),
          p.path && h('span', { className: 'mono small' }, p.path), h('span', { className: 'dim small' }, p.reasons.join(' · '))),
        h('span', { className: 'num' }, size(p.size))),
        h('button', { className: 'btn flat small', 'aria-label': `Always keep ${p.path || p.title}`, title: 'Never suggest or delete this here', onclick: setKeep(p.rule, p.path, true) }, 'Keep'));
      return li;
    })),
    all.length > 6 && h('button', { className: 'btn flat', 'data-k': 'more', onclick: () => { ui.more = !ui.more; render(); } }, ui.more ? 'Show fewer' : `Show ${all.length - 6} more`),
    h('div', { className: 'facts small' }, facts.map(f => h('span', {}, f))),
    plan.tools.length > 0 && h('div', { className: 'facts small' }, plan.tools.map(t => h('span', { className: `use-${t.state}` }, h('b', {}, t.name), ` ${size(t.size)}`, h('span', { className: 'dim' }, { active: ' in use', quiet: ' quiet', idle: ' unused for a month' }[t.state] || '')))),
    plan.keep.length > 0 && h('details', { className: 'small' }, h('summary', {}, `${plan.keep.length} always kept`), h('ul', {}, plan.keep.map(k => h('li', {}, h('span', { className: 'mono grow' }, k.replace(/^rule:/, '')), h('button', { className: 'btn flat small', onclick: setKeep(k.startsWith('rule:') ? k.slice(5) : '', k.startsWith('rule:') ? '' : k, false) }, 'Allow again'))))));
}
function cleanTab() {
  const groups = live().filter(g => (!ui.cat || g.cat === ui.cat)).sort((a, b) => b.v - a.v), top = Math.max(1, ...groups.map(g => g.v));
  const safe = groups.filter(g => g.safe), check = groups.filter(g => !g.safe), sum = l => bytes(once(l.flatMap(g => g.items.map(it => ({ g, it })))));
  if (!groups.length && !plan.picks.length) return h('div', { className: 'panel empty' }, h('h2', {}, 'Nothing to clean here'), h('p', { className: 'dim' }, 'No known leftovers above 1 MB. Look at Folders and Big files for the rest.'));
  const section = (id, title, list, extra) => list.length > 0 && [h('div', { className: 'sect', id, tabIndex: -1 }, h('h2', { className: 'grow' }, title, h('span', { className: 'dim', style: { fontWeight: 450 } }, ' ' + size(sum(list)))), extra), h('div', { className: 'panel' }, list.map(g => groupRow(g, top)))];
  return [
    !ui.cat && smartPanel(),
    h('div', { className: 'tools' }, h('span', { className: 'dim' }, 'Chats, logs and temp files count as old after'),
      h('div', { className: 'seg', role: 'group', 'aria-label': 'Age limit' }, DAYS.map(d => h('button', { 'data-k': 'd' + d, 'aria-pressed': String(ui.days === d), onclick: () => { ui.days = localStorage.days = d; render(); } }, `${d} days`))),
      ui.cat && h('button', { className: 'btn flat', onclick: () => { ui.cat = null; render(); } }, `Show all, not only ${CATS[ui.cat]}`)),
    section('safe', 'Safe to remove', safe, h('button', { className: 'btn', 'data-k': 'allsafe', onclick: () => { for (const g of safe) for (const i of g.items) pick(g, i, true); render(); } }, icon('ok'), 'Select all safe')),
    section('check', 'Check first', check),
    !ui.cat && crowdPanel()];
}
/* The folders that hold the most files: the deepest ones, or a known one such as node_modules as a whole. */
const SYSTEM = /^\/(bin|boot|dev|etc|lib\w*|proc|run|sbin|snap|sys|usr|var\/(lib|cache|log))(\/|$)/, BUNDLE = /^(node_modules|\.git|site-packages|\.venv|venv|target)$/;
function crowded() {
  const known = new Map(scan.groups.flatMap(g => g.items.filter(i => i.path).map(i => [i.path, { g, it: i }]))), out = [], many = c => c.f >= 5000;
  const go = (n, path) => {
    for (const c of n.c || []) {
      const p = (path === '/' ? '' : path) + '/' + c.n;
      if (!c.c || !many(c) || SYSTEM.test(p) || isGone(p)) continue;
      const hit = known.get(p);
      hit || BUNDLE.test(c.n) || !c.c.some(many) ? out.push({ path: p, node: c, ...hit }) : go(c, p);
    }
  };
  scan.trees.forEach(t => go(t, t.n));
  return out.sort((a, b) => b.node.f - a.node.f).slice(0, 15);
}
function crowdPanel() {
  const list = crowded();
  if (!list.length) return null;
  return [h('div', { className: 'sect' }, h('h2', {}, 'Too many files'), h('span', { className: 'dim small' }, 'Small in size, but they make folders messy and slow down backups and searches.')),
    h('div', { className: 'panel' },
      h('div', { className: 'rows' }, list.map(({ path, node, g, it }) => {
        const kept = it?.blocked, part = it?.older;
        return h('label', { className: 'line' }, kept ? h('input', { type: 'checkbox', disabled: true, 'aria-label': `${path} is kept` }) : g ? h('input', { type: 'checkbox', 'data-k': 'c' + path, 'aria-label': `Select ${path}`, checked: ui.picked.has(keyOf(g.id, path)), disabled: !value(it), onchange: e => { pick(g, it, e.target.checked); render(); } }) : pickBox(path, node.s),
          h('span', {}, h('span', { className: 'mono' }, path), h('div', { className: 'dim small' }, [g ? g.title : 'No rule knows this folder', kept ? 'kept: ' + kept : part && `only files older than ${ui.days} days go`, size(node.s)].filter(Boolean).join(' · ')), !g && inUse(path)),
          h('button', { className: 'btn flat small', onclick: e => { e.preventDefault(); goTo(path, 'folders'); } }, 'Look inside'), h('span', { className: 'num' }, `${count(node.f)} files`));
      })))];
}
/* Loose files are easier to judge by kind than one by one. */
const LOOSE = [['Images', /\.(png|jpe?g|gif|webp|svg|heic|avif)$/i], ['Scripts', /\.(py|sh|js|mjs|cjs|ts|ipynb|rb|pl)$/i], ['Documents', /\.(pdf|md|txt|docx?|xlsx?|csv|pptx?|html?)$/i], ['Logs', /\.(log|out|err)$|\.log\./i], ['Archives', /\.(zip|t?gz|tar|xz|7z|bz2|zst)$/i]];
function looseTools(g) {
  const free = g.items.filter(i => value(i) > 0), kindOf = i => LOOSE.find(([, re]) => re.test(i.path))?.[0] || 'Other', old = scan.time - 30 * 86400;
  const sets = [['Not changed for 30 days', free.filter(i => i.changed < old)], ...[...LOOSE.map(l => l[0]), 'Other'].map(n => [n, free.filter(i => kindOf(i) === n)])].filter(s => s[1].length);
  return h('div', { className: 'chips', role: 'group', 'aria-label': 'Select by kind' }, sets.map(([name, items]) => {
    const all = items.every(i => ui.picked.has(keyOf(g.id, i.path)));
    return h('button', { 'data-k': 'l' + name, 'aria-pressed': String(all), onclick: () => { for (const i of items) pick(g, i, !all); render(); } }, `${name} ${items.length}`);
  }));
}
function syncGroup(g, free, headBox, ul) {
  const n = free.reduce((a, i) => a + (ui.picked.has(keyOf(g.id, i.path)) ? 1 : 0), 0);
  headBox.checked = free.length > 0 && n === free.length;
  headBox.indeterminate = n > 0 && n < free.length;
  if (ul) for (const cb of ul.querySelectorAll('input[type="checkbox"]')) if (!cb.disabled) cb.checked = ui.picked.has(cb.dataset.p);
  drawBar();
}
function groupRow(g, top) {
  const free = g.items.filter(i => value(i) > 0), on = free.filter(i => ui.picked.has(keyOf(g.id, i.path))), open = ui.open.has(g.id), single = g.how === 'command';
  const toggle = () => { open ? ui.open.delete(g.id) : ui.open.add(g.id); render(); };
  let ul = null;
  const headBox = h('input', { type: 'checkbox', 'data-k': 'g' + g.id, 'aria-label': `Select ${g.title}`, disabled: !free.length, checked: free.length > 0 && on.length === free.length, indeterminate: on.length > 0 && on.length < free.length,
    onchange: e => { for (const i of free) pick(g, i, e.target.checked); if (g.id === 'home-loose') return render(); syncGroup(g, free, headBox, ul); for (const i of free) { const c = app.querySelector(`[data-k="${CSS.escape('c' + i.path)}"]`); if (c) c.checked = e.target.checked; } } });
  ul = open && !single && h('ul', { className: 'items' }, [...g.items].sort((a, b) => value(b) - value(a)).map(i => h('li', {}, h('label', { className: value(i) ? '' : 'off' },
      h('input', { type: 'checkbox', 'data-k': 'i' + g.id + i.path, 'data-p': keyOf(g.id, i.path), disabled: !value(i), checked: ui.picked.has(keyOf(g.id, i.path)), onchange: e => { pick(g, i, e.target.checked); if (g.id === 'home-loose') return render(); syncGroup(g, free, headBox, null); const c = app.querySelector(`[data-k="${CSS.escape('c' + i.path)}"]`); if (c) c.checked = e.target.checked; } }),
      h('span', { className: 'mono' }, i.path, i.blocked && h('div', { className: 'small dim' }, 'Kept: ' + i.blocked)),
      h('span', { className: 'dim small age' }, i.last ? `${verb(i)} ${ago(i.last)}` : ''),
      h('span', { className: 'num', title: i.older ? `${size(i.size)} in total` : '' }, size(i.older ? value(i) : i.size))))));
  return h('div', { className: 'group' },
    h('div', { className: 'ghead' }, headBox,
      h(single ? 'div' : 'button', { className: 'name', onclick: !single && toggle }, h('span', { className: 'dot', title: CATS[g.cat], style: { background: `var(--${g.cat})` } }), h('span', {}, g.title), !single && h('span', { className: 'dim small num', style: { fontWeight: 450, flex: 'none' } }, g.items.length)),
      h('div', { className: 'size num' }, size(g.v)),
      !single && h('button', { className: 'open', 'data-k': 'o' + g.id, 'aria-expanded': String(open), 'aria-label': `Show items of ${g.title}`, onclick: toggle }, icon('chev')),
      h('div', { className: 'why' }, g.why, single && g.items[0].note && h('div', { className: 'small' }, g.items[0].note)),
      h('div', { className: 'share' }, h('i', { style: { width: 100 * g.v / top + '%', background: `var(--${g.cat})` } }))),
    g.id === 'home-loose' && looseTools(g), ul);
}

/* Folders every system needs. The server refuses these and more. */
const NEVER = /^\/((bin|boot|dev|etc|lib\w*|proc|run|sbin|snap|sys|usr)(\/.*)?|home|root|home\/[^/]+|opt|srv|mnt|media|tmp|var|var\/(cache|lib|log|tmp))$/;
/* Hand-picked files and folders. The server checks each one again before deleting. */
function pickBox(path, bytes) {
  const k = keyOf('custom', path), never = NEVER.test(path);
  return h('input', { type: 'checkbox', 'data-k': k, disabled: never, title: never ? 'The system needs this, so it cannot be deleted' : '', 'aria-label': `Select ${path}`, checked: ui.picked.has(k), onchange: e => { pick(CUSTOM, { path, size: bytes }, e.target.checked); drawBar(); } });
}
/* The scan keeps only larger things. A close look at the open folder brings the rest. */
const looks = new Map();
/* Folders can be measured by size or by number of files. Each visit starts with size, or large files would seem to be missing. */
const of = c => ui.unit === 'f' ? c.f ?? 1 : c.s;
const amount = v => ui.unit === 'f' ? `${count(v)} ${v === 1 ? 'file' : 'files'}` : size(v);
const show = c => amount(of(c));
const switcher = (label, key, options) => h('div', { className: 'seg', role: 'group', 'aria-label': label }, options.map(([k, t]) => h('button', { type: 'button', 'data-k': key + k, 'aria-pressed': String(ui[key] === k), onclick: () => { ui[key] = k; if (key === 'by') localStorage.by = k; render(); } }, t)));
let looking = null;
const spot = () => ui.at.length ? ui.at : [scan.trees[0]?.n ?? '/'];
const pathOf = at => at.length === 1 ? at[0] : (at[0] === '/' ? '' : at[0]) + '/' + at.slice(1).join('/');
function here() {
  const at = spot(), path = pathOf(at);
  const join = n => (path === '/' ? '' : path) + '/' + n;
  let node = scan.trees.find(t => t.n === at[0]);
  /* An old link can name a disk that is no longer mounted. Nothing of another disk may appear under its path. */
  if (!node) return { at, path, node: null, look: { error: 'Mount unavailable' }, kids: [], join, lost: true };
  for (let i = 1; i < at.length; i++) node = looks.get(pathOf(at.slice(0, i + 1)))?.node || node?.c?.find(c => c.c && c.n === at[i]);
  const look = looks.get(path), kids = (node?.c || []).filter(c => !isGone(join(c.n))).sort((a, b) => of(b) - of(a));
  if (at.length > 1 && !look) lookAt(path);
  return { at, path, node, look, kids, join };
}
function lookAt(path) {
  const id = view.id, key = scanKey;
  if (looking?.path === path && looking.key === key) return;
  stopLook();
  const ctl = new AbortController(), mine = looking = { path, key, ctl };
  /* Waits a moment, so tapping fast through folders asks only for the last one. */
  mine.t = setTimeout(async () => {
    mine.t = setTimeout(() => ctl.abort(), 95000);
    const got = await api(`servers/${id}/folder`, { path }, 'POST', ctl.signal).catch(e => ({ error: e.message }));
    clearTimeout(mine.t);
    if (looking !== mine) return;
    looking = null;
    if (scanKey !== key || view.id !== id) return;
    looks.set(path, got);
    if (ZOOM.includes(view.tab)) render();
  }, 200);
}
function stopLook() {
  if (looking) { clearTimeout(looking.t); looking.ctl.abort(); looking = null; }
}
function enter(at, tab = view.tab) {
  const to = linkTo(tab, at);
  if (location.hash === to) render(); else location.hash = to;
}
function goTo(text, tab) {
  const parts = text.trim().replace(/\/+$/, '').split('/').filter(Boolean), path = '/' + parts.join('/');
  const root = scan.trees.map(t => t.n).filter(n => n === '/' || path === n || path.startsWith(n + '/')).sort((a, b) => b.length - a.length)[0];
  if (!text.trim().startsWith('/') || !root) return toast('Type a full path, such as /home');
  enter([root, ...path.slice(root === '/' ? 1 : root.length + 1).split('/').filter(Boolean)], tab);
}
function placeBar({ at, node, look, lost }) {
  const input = h('input', { className: 'find', name: 'path', placeholder: 'Go to any folder, such as /var/log', 'aria-label': 'Folder path', autocomplete: 'off', autocapitalize: 'off', spellcheck: false });
  return [
    h('form', { className: 'tools', onsubmit: e => { e.preventDefault(); goTo(input.value); } },
      !lost && scan.trees.length > 1 && h('label', {}, 'Disk ', h('select', { className: 'find', onchange: e => enter([e.target.value]) }, scan.trees.map(t => h('option', { value: t.n, selected: t.n === at[0] }, `${t.n} (${size(t.s)})`)))),
      input, h('button', { className: 'btn' }, 'Open'), switcher('Measure by', 'unit', [['s', 'Size'], ['f', 'Number of files']]), at.length > 1 && h('button', { type: 'button', className: 'btn', 'data-k': 'up', onclick: () => enter(at.slice(0, -1)) }, 'Up one level')),
    h('div', { className: 'crumbs', role: 'navigation', 'aria-label': 'Folder path' }, at.map((n, i) => [i > 1 || (i === 1 && at[0] !== '/') ? '/' : '', h('button', { onclick: () => enter(at.slice(0, i + 1)) }, n)]), node && h('span', { className: 'dim', style: { marginLeft: 'auto' } }, `${size(node.s)}, ${count(node.f)} files`)),
    lost ? h('div', { className: 'note warn' }, `${look.error}: ${at[0]} is not part of the last scan. `, scan.trees.map(t => h('button', { className: 'btn small', 'data-k': 'disk' + t.n, onclick: () => enter([t.n]) }, `Open ${t.n}`)))
      : look?.error ? h('div', { className: 'note warn' }, look.error, ' ', h('button', { className: 'btn small', onclick: () => { looks.delete(pathOf(at)); render(); } }, 'Try again'))
      : look?.unreadable > 0 ? h('div', { className: 'note warn' }, `${count(look.unreadable)} folders in here could not be read, so the totals are not complete.${scan.root ? '' : ' With sudo everything can be read.'}`)
      : at.length > 1 && !look && h('p', { className: 'dim small', role: 'status' }, 'Reading every item in this folder')];
}
function folderTab() {
  const place = here(), { at, node, kids, join } = place;
  if (!node) return placeBar(place);
  const rest = of(node) - node.c.reduce((a, c) => a + of(c), 0);
  const big = ui.unit === 'f' && kids.reduce((a, c) => a && a.s >= c.s ? a : c, null);
  return [
    placeBar(place),
    big && big !== kids[0] && h('div', { className: 'note' }, `This view counts files. ${big.n} takes the most space: ${size(big.s)} in ${show(big)}. `, h('button', { className: 'btn small', 'data-k': 'bysize', onclick: () => { ui.unit = 's'; render(); } }, 'Show sizes')),
    h('div', { className: 'map' }),
    h('div', { className: 'tools' }, h('span', { className: 'dim small' }, 'Colour by'), switcher('Colour by', 'by', [['hue', 'Folder'], ['age', 'Age']]),
      ui.by === 'age' && h('div', { className: 'key' }, 'Most of it last changed:', AGE_LABELS.map((l, i) => h('span', {}, h('span', { className: `dot a${i}` }), l)))),
    h('div', { className: 'panel rows' }, kids.map(c => h('label', { className: 'line' }, pickBox(join(c.n), c.s),
      h(c.c ? 'button' : 'div', { className: 'go', onclick: c.c && (e => { e.preventDefault(); enter([...at, c.n]); }) }, icon(c.c ? 'dir' : 'file'), h('span', { className: 'mono' }, c.n)),
      h('span', { className: 'dim small age' }, c.m ? `${verb({ swept: !c.u })} ${ago(c.u || c.m)}` : ''), h('span', { className: 'num' }, show(c), ui.unit === 'f' && h('div', { className: 'dim small' }, size(c.s))))),
      rest > 0 && h('div', { className: 'line dim' }, h('span'), h('span', {}, 'Smaller items'), h('span', { className: 'age' }), h('span', { className: 'num' }, amount(rest))))];
}
const HUES = ['ai', 'dev', 'docker', 'models', 'system', 'custom'].map(c => `var(--${c})`), REST = 'var(--dim)';
function drawMap() {
  const box = app.querySelector('.map');
  if (!box) return;
  const { node, at, kids } = here(), W = box.clientWidth, H = box.clientHeight;
  const items = kids.filter(c => of(c) > 0).slice(0, 40).map(c => ({ v: of(c), c })), rest = of(node) - items.reduce((a, i) => a + i.v, 0);
  if (rest > of(node) * .002) items.push({ v: rest });
  if (!items.length) return box.replaceChildren(h('p', { className: 'dim empty' }, 'Nothing in here takes space.'));
  items.sort((a, b) => b.v - a.v);
  const hue = new Map(kids.slice(0, HUES.length).map((c, i) => [c, HUES[i]]));
  const cell = (c, v, at, label, color, inner, x, y, w, ht) => {
    const text = w > (inner ? 44 : 56) && ht > (inner ? 20 : 30), byAge = ui.by === 'age';
    return h(c?.c ? 'button' : 'div', { className: `cell ${!c ? 'rest' : byAge ? 'a' + c.a : 'hue'} ${inner ? 'in' : ''}`, 'aria-label': `${label}, ${amount(v)}`, style: { left: x + 'px', top: y + 'px', width: w + 'px', height: ht + 'px', ...(!text && { padding: 0 }) },
      onclick: c?.c && (() => enter(at)), ...hover(amount(v), `${label}${c ? ', changed ' + ago(c.m) : ''}`) }, text && [h('b', {}, c ? c.n : label), ht > (inner ? 40 : 46) && amount(v)]);
  };
  const out = [];
  for (const { it, x, y, w, h: ht } of layout(items, W, H)) {
    const c = it.c, color = hue.get(c) || REST, own = [cell(c, it.v, c && [...at, c.n], c ? c.n : 'Smaller items', color, false, x, y, w, ht)];
    /* Large cells show what is inside them. The free part stands for the smaller things. */
    const sub = (c?.c || []).filter(k => of(k) > it.v * .01).sort((a, b) => of(b) - of(a)).slice(0, 14).map(k => ({ v: of(k), k }));
    if (sub.length && w > 110 && ht > 110) {
      const left = it.v - sub.reduce((a, s) => a + s.v, 0);
      if (left > it.v * .01) sub.push({ v: left });
      for (const q of layout(sub, w - 10, ht - 55)) if (q.it.k && q.w > 6 && q.h > 6) own.push(cell(q.it.k, q.it.v, [...at, c.n, q.it.k.n], `${c.n}/${q.it.k.n}`, color, true, x + 5 + q.x, y + 50 + q.y, q.w, q.h));
    }
    for (const el of own) el.style.setProperty('--c', color);
    out.push(...own);
  }
  box.replaceChildren(...out);
}
const fileRow = f => h('label', { className: 'line' }, pickBox(f.path, f.size), h('span', { className: 'mono' }, f.path, inUse(f.path)), h('span', { className: 'dim small age' }, `${verb()} ${ago(f.last)}`), h('span', { className: 'num' }, size(f.size)));
function filesTab() {
  const list = h('div', { className: 'panel rows' });
  const draw = () => {
    const q = ui.find.toLowerCase(), found = scan.top.filter(f => !isGone(f.path) && f.path.toLowerCase().includes(q));
    list.replaceChildren(...(found.length ? found.map(fileRow) : [h('p', { className: 'empty dim' }, 'No big file matches.')]));
  };
  draw();
  return [h('div', { className: 'tools' }, h('input', { className: 'find', type: 'search', placeholder: 'Filter by name or folder', 'aria-label': 'Filter files', value: ui.find, oninput: e => { ui.find = e.target.value; draw(); } }), h('span', { className: 'dim' }, `The ${scan.top.length} largest files`)), list];
}
/* Inner ring: what is in the folder. Outer ring: what is inside those. */
function sunburst(parts, total, at) {
  const svg = s('svg', { viewBox: '-102 -102 204 204', role: 'img', 'aria-label': 'Largest: ' + parts.slice(0, 6).map(p => `${p.name} ${amount(p.v)}`).join(', ') });
  const slice = (r, R, a, v, color, faint, name, open) => {
    const b = a + Math.min(v / total, .99999) * 2 * Math.PI;
    if (b - a > .004) svg.append(s('path', { d: ring(r, R, a, b), class: open ? 'to' : '', style: `fill:${color};fill-opacity:${faint ? .62 : 1}`, onclick: () => open && enter(open), ...hover(amount(v), `${name}, ${(100 * v / total).toFixed(v / total < .1 ? 1 : 0)}%`) }));
    return b;
  };
  let a = -Math.PI / 2;
  for (const p of parts) {
    let q = a;
    for (const k of p.c?.c || []) q = slice(74, 100, q, of(k), p.color, true, `${p.name}/${k.n}`, k.c && [...at, p.name, k.n]);
    a = slice(42, 72, a, p.v, p.color, false, p.name, p.c?.c && [...at, p.name]);
  }
  svg.append(s('circle', { r: 40, class: at.length > 1 ? 'to hole' : 'hole', onclick: () => at.length > 1 && enter(at.slice(0, -1)) }), s('text', { class: 'mid', y: at.length > 1 ? 1 : 6 }, ui.unit === 'f' ? count(total) : size(total)));
  if (at.length > 1) svg.append(s('text', { class: 'sub', y: 17 }, 'zoom out'));
  return svg;
}
function chartsTab() {
  const place = here(), { at, node, look, kids } = place;
  if (place.lost) return placeBar(place);
  const top = at.length === 1, data = top ? scan : look?.error ? null : look, scans = history.filter(x => x.t === 'scan');
  const wait = () => h('p', { className: 'dim' }, look?.error ? 'Not available' : 'Reading');
  const total = node ? of(node) : 0, parts = kids.filter(c => of(c) > 0).slice(0, 14).map((c, i) => ({ name: c.n, v: of(c), color: HUES[i] || REST, c }));
  const rest = total - parts.reduce((x, p) => x + p.v, 0), all = rest > total * .001 ? [...parts, { name: 'Everything else', v: rest, color: REST }] : parts;
  const { total: aged, older } = data?.ages || { total: 0, older: [0, 0, 0, 0] }, steps = [aged, ...older].map((v, i, l) => v - (l[i + 1] || 0));
  const kinds = (data?.kinds || []).filter(k => k.size > 0).sort((x, y) => y.size - x.size), files = (data?.top || []).filter(f => !isGone(f.path)).slice(0, 10);
  const scope = top ? (scan.trees.length > 1 ? 'All disks of this server' : 'The whole disk') : 'Only this folder';
  return [placeBar(place), h('div', { className: 'charts' },
    h('section', { className: 'panel wide' }, h('h2', {}, 'What takes the space'), h('p', { className: 'dim small' }, 'Tap a folder to zoom in, or the middle to zoom out. The outer ring shows what is inside each folder.'),
      all.length ? h('div', { className: 'sun' }, sunburst(all, total, at), h('ul', { className: 'legend' }, all.map(p => h('li', {}, h(p.c?.c ? 'button' : 'span', { 'data-k': 'z' + p.name, onclick: p.c?.c && (() => enter([...at, p.name])) },
        h('span', { className: 'dot', style: { background: p.color } }), h('span', { className: 'grow' }, h('span', { className: 'mono' }, p.name), h('span', { className: 'bar' }, h('i', { style: { width: 100 * p.v / total + '%', background: p.color } }))),
        h('span', { className: 'num' }, amount(p.v)), h('span', { className: 'dim small num share-of' }, (100 * p.v / total).toFixed(p.v / total < .1 ? 1 : 0) + '%')))))) : node && (look || top) ? h('p', {}, 'Nothing in here takes space.') : wait()),
    h('section', { className: 'panel' }, h('h2', {}, 'How old the data is'), h('p', { className: 'dim small' }, scope + ', by last change of each file'),
      data ? [h('div', { className: 'stack' }, steps.map((v, i) => v > 0 && h('i', { className: `a${i}`, style: { flex: v }, ...hover(size(v), AGE_LABELS[i]) }))),
        h('ul', { className: 'legend' }, steps.map((v, i) => h('li', {}, h('span', {}, h('span', { className: `dot a${i}` }), h('span', { className: 'grow' }, AGE_LABELS[i]), h('span', { className: 'num' }, size(v))))))] : wait()),
    h('section', { className: 'panel' }, h('h2', {}, 'What kind of files'), h('p', { className: 'dim small' }, scope + ', by file name ending'),
      data ? kinds.map(k => h('div', { className: 'hbar' }, h('span', { className: 'small' }, k.name), h('div', {}, h('i', { style: { width: 100 * k.size / kinds[0].size + '%' } })), h('span', { className: 'num small' }, size(k.size)))) : wait()),
    h('section', { className: 'panel wide' }, h('h2', {}, 'Largest files'), h('p', { className: 'dim small' }, scope + ', files above 1 MB'),
      data ? files.length ? h('div', { className: 'rows' }, files.map(fileRow)) : h('p', {}, 'No file above 1 MB.') : wait()),
    top && h('section', { className: 'panel wide' }, h('h2', {}, 'Used space over time'), h('p', { className: 'dim small' }, 'One point per scan'), scans.length > 1 ? trend(scans) : h('p', {}, 'The line starts with the second scan.')),
    top && h('section', { className: 'panel wide' }, h('h2', {}, 'Deleted but still open'), h('p', { className: 'dim small' }, 'A program holds these files, so their space only comes back after it restarts'),
      scan.ghosts.length ? scan.ghosts.sort((a, b) => b.size - a.size).slice(0, 12).map(g => h('div', { className: 'line', style: { gridTemplateColumns: 'minmax(0,1fr) auto' } }, h('span', {}, h('b', {}, g.process), h('span', { className: 'dim small' }, ` pid ${g.pid}`), h('div', { className: 'mono dim' }, g.path)), h('span', { className: 'num' }, size(g.size)))) : h('p', {}, 'None. Every deleted file has really gone.')))];
}
function logTab() {
  return h('div', { className: 'panel' }, [...history].reverse().map(x => h('div', { className: 'log' }, h('div', { className: 'row' }, h('b', { className: 'grow' }, x.t === 'scan' ? `Scan: ${size(x.used)} used` : `Cleanup: ${size(x.freed)} freed`), h('span', { className: 'dim small' }, when(x.time))),
    x.quick !== undefined && h('div', { className: 'dim small' }, `${x.quick ? 'Quick' : 'Full'}, ${took(x.total_ms)}${x.why ? `, because ${x.why}` : ''}`),
    x.error && h('div', { className: 'small', style: { color: 'var(--bad)' } }, x.error),
    x.items && h('details', {}, h('summary', { className: 'dim small' }, `${x.items.length} ${x.items.length === 1 ? 'item' : 'items'}`), h('ul', {}, x.items.map(i => h('li', { className: 'small' }, h('span', { className: 'mono grow' }, i.path || i.rule, i.error && h('div', { className: 'dim' }, i.error)), h('span', { className: 'num' }, size(i.freed)))))))));
}

/* ---- Forms ---- */
const AUTH = { auto: ['Automatic', 'SSH config, agent, default keys or Tailscale SSH'], key: ['Private key', 'Paste a key for this server'], password: ['Password', 'Login with user and password'], local: ['This machine', 'No SSH needed'] };
function serverForm(sv) {
  const old = sv || { auth: 'auto', name: '', host: '', user: '', port: '' };
  const field = (label, name, props, hint) => h('label', { className: 'field' }, h('span', {}, label), h('input', { name, autocomplete: 'off', autocapitalize: 'off', spellcheck: false, ...props }), hint && h('div', { className: 'dim small' }, hint));
  const found = h('div', { className: 'found' }), err = h('div', { className: 'note bad', role: 'alert', hidden: true, style: { marginTop: '16px' } });
  const name = field('Name', 'name', { required: true, value: old.name, maxLength: 60, placeholder: 'web-1' });
  const net = h('div', {}, h('div', { className: 'pair' }, field('Host', 'host', { value: old.host, placeholder: 'IP, Tailscale name or SSH alias' }), field('Port', 'port', { type: 'number', min: 1, max: 65535, value: old.port || '', placeholder: '22' })), field('User', 'user', { value: old.user, placeholder: 'taken from SSH config when empty' }));
  const key = h('label', { className: 'field' }, h('span', {}, 'Private key'), h('textarea', { name: 'key', spellcheck: false, autocomplete: 'off', placeholder: old.auth === 'key' ? 'Saved. Paste a new one to replace it.' : '-----BEGIN OPENSSH PRIVATE KEY-----' }));
  const secret = field('Password', 'secret', { type: 'password', autocomplete: 'new-password', placeholder: old.has_secret ? 'saved' : '' });
  const sudo = field('sudo password (optional)', 'sudo_password', { type: 'password', autocomplete: 'new-password', placeholder: old.has_sudo_password ? 'saved' : '' }, 'Only if sudo asks for one. Root access is needed to see and clean the whole disk.');
  const form = h('form', { onsubmit: async e => {
    e.preventDefault();
    const f = Object.fromEntries(new FormData(form));
    try {
      const { id } = await api('servers', { ...f, id: sv?.id || '', port: f.port ? +f.port : null });
      d.close(); await refresh(); location.hash = `#/${id}`;
      if (!sv) await api(`servers/${id}/scan`, {});
      refresh();
    } catch (x) { err.textContent = x.message; err.hidden = false; }
  } },
    h('h2', {}, sv ? 'Edit server' : 'Add a server'), !sv && h('p', { className: 'dim' }, 'Nothing to install there. diskbroom copies its small helper over SSH.'), found, name,
    h('fieldset', { className: 'choice', onchange: () => sync() }, Object.entries(AUTH).map(([k, [t, sub]]) => h('label', {}, h('input', { type: 'radio', name: 'auth', value: k, checked: old.auth === k }), h('b', {}, t), h('span', { className: 'dim small' }, sub)))),
    net, key, secret, sudo, err,
    h('div', { className: 'btns' }, sv && h('button', { type: 'button', className: 'btn flat', style: { marginRight: 'auto', color: 'var(--bad)' }, onclick: attempt(async () => { if (!confirm(`Remove ${sv.name} from diskbroom? Files on the server stay.`)) return; await api('servers/' + sv.id, undefined, 'DELETE'); d.close(); location.hash = '#/'; refresh(); }) }, 'Remove'),
      h('button', { type: 'button', className: 'btn', onclick: () => d.close() }, 'Cancel'), h('button', { className: 'btn main' }, sv ? 'Save' : 'Add and scan')));
  const sync = () => {
    const a = form.elements.auth.value;
    net.hidden = a === 'local'; key.hidden = a !== 'key'; secret.hidden = a !== 'key' && a !== 'password';
    secret.firstChild.textContent = a === 'key' ? 'Key passphrase (if it has one)' : 'Password';
    form.elements.host.required = a !== 'local';
  };
  sync();
  const d = dialog(() => [form]);
  if (!sv) quickAdd(found, x => { form.elements.name.value = x.name; form.elements.host.value = x.host; form.elements.user.value = x.user || ''; form.elements.port.value = x.port || ''; form.elements.auth.value = 'auto'; sync(); });
}
/* Host blocks of a pasted SSH config. Patterns and Git hosts are not servers. */
function sshBlocks(text) {
  const out = [];
  let open = [];
  for (const line of text.split('\n')) {
    const [, k, v] = line.trim().match(/^(\w+)\s*[=\s]\s*(.+?)\s*(?:\s#.*)?$/) || [];
    if (!k) continue;
    const key = k.toLowerCase();
    if (key === 'match') open = [];
    if (key === 'host') out.push(...open = v.split(/\s+/).map(n => n.replace(/"/g, '')).filter(n => !/[*?!]|github|gitlab/.test(n)).map(n => ({ name: n, host: n })));
    for (const o of open) {
      if (key === 'hostname') o.host = v;
      if (key === 'user') o.user = v;
      if (key === 'port') o.port = +v || '';
    }
  }
  return out;
}
/* Servers the hub already knows from its SSH config or Tailscale, each added with one tap. */
function quickAdd(box, fill) {
  const known = () => new Set(state.servers.map(x => x.host));
  const row = x => {
    const add = h('button', { type: 'button', className: 'btn', 'aria-label': `Add ${x.name}`, onclick: attempt(async () => {
      add.disabled = true; add.textContent = 'Adding';
      try {
        const { id } = await api('servers', { id: '', name: x.name, host: x.host, user: x.user || '', port: x.port || null, auth: 'auto', key: '', secret: '', sudo_password: '' });
        add.textContent = 'Added'; await api(`servers/${id}/scan`, {}); refresh();
      } catch (e) { add.disabled = false; add.textContent = 'Add'; throw e; }
    }) }, 'Add');
    return h('li', {}, h('button', { type: 'button', className: 'grow', title: 'Fill the form below', onclick: () => fill(x) }, h('b', {}, x.name), h('span', { className: 'dim small' }, [x.as || x.user, x.at || (x.host !== x.name && x.host)].filter(Boolean).join('@'), x.online === false ? ' offline' : '')), add);
  };
  const list = (title, items) => items.length > 0 && h('details', { open: true }, h('summary', {}, `${title} (${items.length})`), h('ul', { className: 'hosts' }, items.map(row)));
  const pasted = h('div'), text = h('textarea', { spellcheck: false, autocomplete: 'off', 'aria-label': 'SSH config', placeholder: 'Host web-1\n  HostName 10.0.0.5\n  User ubuntu', oninput: () => { const l = sshBlocks(text.value); pasted.replaceChildren(...[list('Found', l)].filter(Boolean)); } });
  const paste = h('details', {}, h('summary', {}, 'Paste an SSH config from another computer'), h('div', { className: 'field' }, text, h('div', { className: 'dim small' }, 'Key files named in it stay on that computer. This hub needs its own access, or paste the key below.')), pasted);
  box.append(paste);
  api('discover').then(all => {
    const have = known(), fresh = all.filter(x => !have.has(x.host));
    box.prepend(...[list('From the SSH config of this hub', fresh.filter(x => x.from === 'SSH config')), list('From Tailscale', fresh.filter(x => x.from !== 'SSH config').sort((a, b) => b.online - a.online))].filter(Boolean));
  }).catch(() => {});
}
function loginPage() {
  const err = h('div', { className: 'note bad', role: 'alert', hidden: true, style: { marginTop: '14px' } });
  return h('div', { className: 'login' }, h('form', { className: 'panel', onsubmit: async e => {
    e.preventDefault();
    try { await api('login', { token: e.target.elements.token.value }); needLogin = false; refresh(); } catch (x) { err.textContent = x.message; err.hidden = false; }
  } }, h('img', { src: `/icon.svg?v=${state?.version || ''}`, width: 44, height: 44, alt: '' }), h('h1', { style: { marginTop: '10px' } }, 'diskbroom'),
    h('label', { className: 'field' }, h('span', {}, 'Access token'), h('input', { name: 'token', type: 'password', autocomplete: 'current-password', required: true, autofocus: true })),
    h('p', { className: 'dim small', style: { margin: '8px 0 16px' } }, 'To see it, run ', h('span', { className: 'mono' }, 'diskbroom token'), ' on the machine this runs on.'), h('button', { className: 'btn main', style: { width: '100%' } }, 'Open'), err));
}

theme();
matchMedia('(prefers-color-scheme: dark)').addEventListener('change', theme);
addEventListener('hashchange', () => { const before = view?.id; render(); if (view.id !== before) { document.querySelector('dialog.clean[open]')?.close(); scrollTo(0, 0); refresh(); } });
let resizeRaf = 0;
addEventListener('resize', () => { cancelAnimationFrame(resizeRaf); resizeRaf = requestAnimationFrame(() => { if (view?.tab === 'folders' && scan) drawMap(); if (view?.tab === 'charts' && scan) render(); }); });
document.addEventListener('visibilitychange', () => { if (document.hidden) stopWatch(); else refresh(); });
view = route();
refresh();
