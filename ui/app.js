'use strict';
/* Small DOM helper. Text always goes in as text nodes, because file names can contain anything. */
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'style') Object.assign(el.style, v);
    else if (k in el && k !== 'list' && !k.includes('-')) el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...kids.flat(9).filter(k => k != null && k !== false));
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
const took = ms => ms < 1000 ? ms + ' ms' : ms < 90000 ? (ms / 1000).toFixed(1) + ' s' : Math.round(ms / 60000) + ' min';
const when = t => new Date(t * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
const pct = d => d.total ? 100 * d.used / (d.used + d.avail || d.total) : 0;
const level = p => p >= 90 ? 'bad' : p >= 80 ? 'warn' : '';

/* ---- State ---- */
let state = null, view = null, needLogin = false, timer = 0;
let scan = null, plan = null, scanKey = '', history = [];
const ui = { cat: null, days: +localStorage.days || 30, open: new Set(), picked: new Map(), smart: new Map(), more: false, at: [], find: '' };
const app = document.getElementById('app'), bar = document.getElementById('bar'), tipBox = document.getElementById('tip');

async function api(path, body, method) {
  const r = await fetch('/api/' + path, {
    method: method || (body === undefined ? 'GET' : 'POST'),
    headers: { 'X-Diskbroom': '1', ...(body !== undefined && { 'Content-Type': 'application/json' }) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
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
  const [, id, tab] = location.hash.split('/');
  return { id: id || null, tab: tab || 'clean' };
}
const current = () => state?.servers.find(x => x.id === view.id);

async function refresh() {
  clearTimeout(timer);
  try {
    const next = await api('state');
    const shape = v => JSON.stringify(v && v.servers.map(x => [x, x.status.phase, x.status.error].map((y, i) => i ? y : { ...y, status: 0 })));
    const same = shape(next) === shape(state);
    state = next;
    needLogin = false;
    await loadScan();
    same && app.querySelector('.shell') ? tick() : render();
  } catch (e) {
    if (!needLogin) { if (!state) app.replaceChildren(h('div', { className: 'login' }, h('p', {}, e.message))); else toast(e.message); }
  }
  const busy = state?.servers.some(x => x.status.phase !== 'idle');
  if (!needLogin) timer = setTimeout(refresh, document.hidden ? 60000 : busy ? 1000 : 20000);
}
/* The full scan is fetched only when a new one exists. */
async function loadScan() {
  const sv = current(), key = sv?.summary ? sv.id + sv.summary.time : '';
  if (key === scanKey) return;
  if (scan && sv && scanKey.startsWith(sv.id)) ui.picked.clear();
  else { ui.picked.clear(); ui.open.clear(); ui.at = []; ui.cat = null; ui.find = ''; }
  scan = plan = null; history = []; ui.smart.clear(); scanKey = key;
  if (!key) return;
  [scan, history, plan] = await Promise.all(['scan', 'history', 'plan'].map(x => api(`servers/${sv.id}/${x}`)));
  markKept();
}

/* Things marked "always keep" cannot be picked anywhere. The hub refuses them too. */
function markKept() {
  const keys = new Set(plan.keep);
  for (const g of scan.groups) for (const i of g.items) {
    if (keys.has(i.path || 'rule:' + g.id)) { i.was ??= i.blocked || ''; i.blocked = 'you always keep this'; i.kept = true; ui.picked.delete(keyOf(g.id, i.path)); }
    else if (i.kept) { i.blocked = i.was || undefined; i.kept = false; }
  }
}
const setKeep = (rule, path, on) => attempt(async () => {
  const id = view.id;
  await api(`servers/${id}/keep`, { rule, path, on });
  plan = await api(`servers/${id}/plan`);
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

function donut(parts, mid, sub, label) {
  const total = parts.reduce((a, p) => a + p.value, 0) || 1, R = 50, r = 34;
  let a = -Math.PI / 2;
  const pt = (rad, ang) => `${(rad * Math.cos(ang)).toFixed(3)} ${(rad * Math.sin(ang)).toFixed(3)}`;
  const svg = s('svg', { viewBox: '-53 -53 106 106', role: 'img', 'aria-label': `${label}: ` + parts.map(p => `${p.name} ${size(p.value)}`).join(', ') });
  for (const p of parts.filter(p => p.value > 0)) {
    const part = Math.min(p.value / total, .99999), b = a + part * 2 * Math.PI, big = part > .5 ? 1 : 0;
    svg.append(s('path', { d: `M${pt(R, a)}A${R} ${R} 0 ${big} 1 ${pt(R, b)}L${pt(r, b)}A${r} ${r} 0 ${big} 0 ${pt(r, a)}Z`, style: `fill:${p.color}`, ...hover(size(p.value), `${p.name}, ${Math.round(part * 100)}%`) }));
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
const value = it => it.blocked ? 0 : it.older ? it.older[dayIndex()] : it.size;
const keyOf = (rule, path) => rule + '|' + path;
function pick(g, it, on) {
  const k = keyOf(g.id, it.path);
  on && value(it) > 0 ? ui.picked.set(k, { g, it }) : ui.picked.delete(k);
}
/* A folder and something inside it count once. */
function selection() {
  const all = [...ui.picked.values()].filter(p => value(p.it) > 0);
  const whole = new Set(all.filter(p => p.it.path && !p.it.older).map(p => p.it.path));
  return all.filter(({ it }) => {
    for (let i = it.path.lastIndexOf('/'); i > 0; i = it.path.lastIndexOf('/', i - 1)) if (whole.has(it.path.slice(0, i))) return false;
    return true;
  });
}
const CUSTOM = { id: 'custom', cat: 'custom', title: 'Picked by hand', safe: false };

function drawBar() {
  const sel = selection(), total = sel.reduce((a, p) => a + value(p.it), 0), sv = current();
  bar.hidden = !sel.length || !scan || !sv || !scanKey.startsWith(sv.id) || sv?.status.phase !== 'idle';
  bar.replaceChildren(
    h('div', { className: 'grow' }, h('b', { className: 'big' }, size(total)), h('div', { className: 'small' }, `${sel.length} ${sel.length === 1 ? 'item' : 'items'} selected`)),
    h('button', { className: 'btn flat', onclick: () => { ui.picked.clear(); render(); } }, 'Clear'),
    h('button', { className: 'btn kill', onclick: () => confirmClean(sel, total) }, icon('trash'), 'Clean up'));
}
/* `v` and `days` are set for smart picks, which carry their own age limit. */
const bytesOf = p => p.v ?? value(p.it), daysOf = p => p.days ?? (p.it.older ? ui.days : 0);
function confirmClean(sel, total) {
  const groups = new Map();
  for (const p of sel) { const g = groups.get(p.g.id) || { g: p.g, n: 0, v: 0, days: daysOf(p) }; g.n++; g.v += bytesOf(p); groups.set(p.g.id, g); }
  const risky = [...groups.values()].some(x => !x.g.safe), sv = current();
  dialog(close => [
    h('h2', {}, `Free ${size(total)} on ${sv.name}?`),
    h('p', { className: 'dim' }, 'This deletes for good. There is no trash to restore from.'),
    h('ul', { className: 'sum' }, [...groups.values()].sort((a, b) => b.v - a.v).map(x => h('li', {},
      h('span', { className: 'grow' }, x.g.title, h('span', { className: 'dim small' }, x.days ? ` · older than ${x.days} days` : x.n > 1 ? ` · ${x.n} items` : '',
        x.g.id === 'custom' && h('div', { className: 'mono' }, sel.filter(p => p.g.id === 'custom').slice(0, 20).map(p => h('div', {}, p.it.path))))),
      x.g.safe ? null : tag(false), h('span', { className: 'num' }, size(x.v))))),
    risky && h('div', { className: 'note warn' }, 'Items marked “Check first” may not come back by themselves. Go back if you are unsure about one.'),
    h('div', { className: 'btns' }, h('button', { className: 'btn', onclick: close }, 'Go back'),
      h('button', { className: 'btn kill', onclick: attempt(async () => {
        await api(`servers/${sv.id}/clean`, { items: sel.map(p => ({ rule: p.g.id, path: p.it.path, days: daysOf(p) })) });
        ui.picked.clear(); ui.smart.clear(); close(); toast('Cleaning started'); refresh();
      }) }, `Delete ${size(total)}`))]);
}
function dialog(build) {
  const d = h('dialog', { onclose: () => d.remove() });
  d.append(...build(() => d.close()).filter(Boolean));
  document.body.append(d);
  d.showModal();
  return d;
}

/* ---- Pages ---- */
const tag = safe => safe ? h('span', { className: 'tag good' }, icon('ok'), 'Safe') : h('span', { className: 'tag warn' }, icon('eye'), 'Check first');
const main = d => [...d.disks].sort((a, b) => pct(b) - pct(a))[0];

function render() {
  view = route();
  untip();
  if (needLogin) { bar.hidden = true; return app.replaceChildren(loginPage()); }
  if (!state) return;
  const keep = document.activeElement?.dataset?.k, sv = current();
  document.title = sv ? `${sv.name} · diskbroom` : 'diskbroom';
  app.replaceChildren(h('div', { className: 'shell' }, sidebar(), h('main', {}, sv ? serverPage(sv) : homePage())));
  drawBar();
  if (keep) app.querySelector(`[data-k="${CSS.escape(keep)}"]`)?.focus({ preventScroll: true });
  if (sv && view.tab === 'folders' && scan) drawMap();
  tick();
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
  return [h('b', {}, t.phase === 'clean' ? 'Cleaning' : 'Scanning'), ' ', h('span', { className: 'dim' }, text),
    h('div', { className: 'meter' }, h('i', { style: { width: (t.phase === 'clean' ? 0 : share) + '%', background: 'var(--ai)' } }))];
}
function sidebar() {
  return h('nav', { className: 'side', 'aria-label': 'Servers' },
    h('a', { className: 'brand', href: '#/' }, h('img', { src: '/icon.svg', alt: 'All servers' }), h('span', {}, 'diskbroom')),
    h('a', { className: `nav home ${view.id ? '' : 'on'}`, href: '#/' }, h('b', {}, 'All servers')),
    state.servers.map(sv => {
      const d = sv.summary && main(sv.summary);
      return h('a', { className: `nav ${view.id === sv.id ? 'on' : ''}`, href: `#/${sv.id}`, 'aria-current': view.id === sv.id && 'page' },
        h('div', { className: 'row' }, h('b', { className: 'grow' }, sv.name), h('span', { className: 'dim small' }, sv.status.phase !== 'idle' ? '…' : d ? Math.round(pct(d)) + '%' : '')), d && meter(d));
    }),
    h('button', { className: 'btn flat add', 'aria-label': 'Add server', onclick: () => serverForm() }, icon('plus'), h('span', {}, 'Add server')),
    h('div', { className: 'foot' },
      h('button', { className: 'btn flat icon', title: 'Light or dark', 'aria-label': 'Switch light or dark', onclick: () => { localStorage.theme = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark'; theme(); } }, icon('sun')),
      h('a', { className: 'dim small grow', href: 'https://github.com/dhruvkej9/diskbroom', target: '_blank', rel: 'noopener' }, 'v' + state.version)));
}
function theme() {
  document.documentElement.dataset.theme = localStorage.theme || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
}
const startScan = sv => attempt(async () => { await api(`servers/${sv.id}/scan`, {}); await refresh(); });
const jobBox = sv => h('div', { className: 'panel job', 'aria-live': 'off' }, h('div', { className: 'grow', 'data-job': sv.id }),
  sv.status.phase === 'scan' && h('button', { className: 'btn', onclick: attempt(async () => { await api(`servers/${sv.id}/cancel`, {}); refresh(); }) }, 'Stop'));

function homePage() {
  const list = state.servers, done = list.filter(x => x.summary), idle = list.filter(x => x.status.phase === 'idle');
  const can = done.reduce((a, x) => a + x.summary.safe + x.summary.review, 0);
  return [
    h('div', { className: 'head' },
      h('div', { className: 'grow' }, h('h1', {}, can ? `${size(can)} can go` : 'All servers'), h('p', { className: 'dim' }, done.length ? `across ${done.length} scanned ${done.length === 1 ? 'server' : 'servers'}` : 'Scan a server to see what fills it. Scanning never changes a file.')),
      h('div', { className: 'btns' }, h('button', { className: 'btn', onclick: () => serverForm() }, icon('plus'), 'Add server'),
        h('button', { className: 'btn main', disabled: !idle.length, onclick: attempt(async () => { await Promise.all(idle.map(x => api(`servers/${x.id}/scan`, {}))); refresh(); }) }, icon('scan'), 'Scan all'))),
    h('div', { className: 'panel' }, list.map(sv => {
      const m = sv.summary, d = m && main(m);
      return h('div', { className: 'card' },
        h('div', {}, h('a', { href: `#/${sv.id}` }, sv.name), h('div', { className: 'dim small' }, m ? `scanned ${ago(m.time)}` : sv.auth === 'local' ? 'this machine' : sv.host)),
        h('div', { className: 'use' }, sv.status.phase !== 'idle' ? h('div', { 'data-job': sv.id }) : sv.status.error ? h('span', { className: 'small', style: { color: 'var(--bad)' } }, sv.status.error)
          : d ? [h('div', { className: 'small' }, `${size(d.used)} of ${size(d.total)} · `, h('b', {}, `${size(d.avail)} free`)), meter(d, true), flags(m)] : h('span', { className: 'dim' }, 'Not scanned yet')),
        h('div', { className: 'can' }, m && [h('div', { className: 'big' }, size(m.safe + m.review)), h('div', { className: 'dim small' }, 'can go')]),
        h('div', { className: 'btns' }, h('button', { className: 'btn', disabled: sv.status.phase !== 'idle', 'aria-label': `Scan ${sv.name}`, onclick: startScan(sv) }, 'Scan')));
    }))];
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
  const busy = sv.status.phase !== 'idle', m = sv.summary, ready = scan && scanKey.startsWith(sv.id);
  const last = ready && history.at(-1)?.t === 'scan' && history.at(-2)?.t === 'clean' ? history.at(-2) : null;
  return [
    h('div', { className: 'head' },
      h('div', { className: 'grow' }, h('h1', {}, sv.name), h('p', { className: 'dim small' }, m ? `${m.os} · ${count(m.files)} files scanned ${ago(m.time)} in ${took(m.ms)}` : sv.auth === 'local' ? 'This machine' : [sv.user, sv.host].filter(Boolean).join('@'))),
      h('div', { className: 'btns' },
        h('button', { className: 'btn icon', title: 'Edit server', 'aria-label': 'Edit server', onclick: () => serverForm(sv) }, icon('edit')),
        h('button', { className: 'btn main', disabled: busy, onclick: startScan(sv) }, icon('scan'), m ? 'Scan again' : 'Scan'))),
    busy && jobBox(sv),
    sv.status.error && h('div', { className: 'note bad', role: 'alert' }, sv.status.error),
    last && cleaned(last),
    m && ready && !m.root && h('div', { className: 'note warn' }, `This scan ran without root, so ${count(scan.unreadable)} folders stayed closed. Allow passwordless sudo or add a sudo password to see and clean everything.`),
    m && ready && scan.wsl && h('div', { className: 'note' }, 'This is WSL. Windows drives such as /mnt/c are never scanned. Linux reuses the space you free. To give it back to Windows, run ', h('span', { className: 'mono' }, 'wsl --shutdown'), ' and then compact the virtual disk.'),
    m && !ready ? h('p', { className: 'dim' }, 'Loading the last scan') : !m ? !busy && h('div', { className: 'panel empty' }, h('h2', {}, 'Not scanned yet'), h('p', { className: 'dim' }, 'A scan reads file sizes at the lowest priority. It changes nothing.'), h('button', { className: 'btn main', onclick: startScan(sv) }, icon('scan'), 'Scan now'))
      : [summaryPanel(),
        h('div', { className: 'tabs' }, Object.entries(TABS).map(([k, t]) => h('a', { href: `#/${sv.id}/${k}`, className: view.tab === k ? 'on' : '', 'aria-current': view.tab === k && 'page' }, t))),
        ({ clean: cleanTab, folders: folderTab, files: filesTab, charts: chartsTab, log: logTab }[view.tab] || cleanTab)()]];
}
function cleaned(c) {
  const bad = c.items.filter(i => i.error);
  return h('div', { className: `note ${bad.length || c.error ? 'warn' : 'good'}` }, h('b', {}, `Freed ${size(c.freed)}`), bad.length ? `. ${bad.length} ${bad.length === 1 ? 'item was' : 'items were'} left alone:` : ' in the last cleanup.',
    bad.length > 0 && h('ul', { className: 'small' }, bad.slice(0, 6).map(i => h('li', {}, h('span', { className: 'mono' }, i.path || i.rule), ' ', i.error))));
}
const live = () => scan.groups.map(g => ({ ...g, v: g.items.reduce((a, i) => a + value(i), 0) })).filter(g => g.v > 0 || g.items.some(i => i.blocked));
function catTotals() {
  const t = {};
  for (const g of live()) t[g.cat] = (t[g.cat] || 0) + g.v;
  return Object.keys(CATS).filter(c => t[c]).map(c => ({ id: c, name: CATS[c], value: t[c], color: `var(--${c})` }));
}
const diskRow = d => h('div', { className: 'disk' }, h('div', { className: 'row small' }, h('span', { className: 'mono' }, d.mount), h('span', {}, h('b', {}, size(d.avail)), ` free of ${size(d.total)}`)), meter(d, true));
function summaryPanel() {
  const disks = [...scan.disks].sort((a, b) => b.total - a.total);
  const cats = catTotals(), can = cats.reduce((a, c) => a + c.value, 0), safe = live().filter(g => g.safe).reduce((a, g) => a + g.v, 0);
  return h('section', { className: 'panel top' },
    h('div', {}, h('div', { className: 'dim' }, 'You can free'), h('div', { className: 'hero' }, size(can)), h('div', {}, h('b', {}, size(safe)), h('span', { className: 'dim' }, ' of it is safe to remove right away')),
      h('div', { className: 'disks' }, disks.slice(0, 3).map(diskRow), disks.length > 3 && h('details', { style: { marginTop: '12px' } }, h('summary', { className: 'dim small' }, `${disks.length - 3} smaller disks`), disks.slice(3).map(diskRow))),
      h('div', { style: { marginTop: '12px' } }, flags({ ...scan, root: true }))),
    h('div', { className: 'pie' }, donut(cats, size(can), 'to clean', 'Cleanable space'),
      h('ul', { className: 'legend' }, cats.map(c => h('li', {}, h('button', { 'aria-pressed': String(ui.cat === c.id), 'data-k': 'cat' + c.id, title: 'Show only this',
        onclick: () => { ui.cat = ui.cat === c.id ? null : c.id; if (view.tab !== 'clean') location.hash = `#/${view.id}/clean`; render(); } },
        h('span', { className: 'dot', style: { background: c.color } }), h('span', { className: 'grow' }, c.name), h('span', { className: 'num' }, size(c.value))))))));
}

/* Large things nobody changed for 90 days. Only a hint: the program cannot know if they matter. */
const SYSTEM = /^\/(bin|boot|dev|etc|lib\w*|proc|run|sbin|snap|sys|usr|var\/(lib|cache|log)|swap[^/]*)(\/|$)/;
function untouched() {
  const out = [], limit = scan.time - 90 * 86400;
  const go = (n, path, depth) => {
    for (const c of n.c || []) {
      const p = (path === '/' ? '' : path) + '/' + c.n;
      if (c.s < 100e6 || SYSTEM.test(p) || /\/\.(ssh|gnupg)$/.test(p)) continue;
      depth > 0 && c.m && c.m < limit ? out.push({ path: p, size: c.s, last: c.m }) : go(c, p, depth + 1);
    }
  };
  scan.trees.forEach(t => go(t, t.n, t.n === '/' ? 0 : 1));
  const known = new Set(scan.groups.flatMap(g => g.items.map(i => i.path)));
  return out.filter(x => !known.has(x.path)).sort((a, b) => b.size - a.size).slice(0, 25);
}
const FULL = { calm: 'There is plenty of room, so only clear cases are selected.', watch: 'The disk is filling up, so more is selected.', urgent: 'The disk is almost full, so everything safe is selected.' };
const isOn = p => ui.smart.get(keyOf(p.rule, p.path)) ?? p.on;
function smartPanel() {
  const all = plan.picks, on = all.filter(isOn), total = on.reduce((a, p) => a + p.size, 0), show = ui.more ? all : all.slice(0, 6), busy = current()?.status.phase !== 'idle';
  const facts = [
    plan.full_in_days != null && plan.full_in_days < 730 ? [h('b', {}, plan.full_in_days < 1 ? 'Full within a day' : `Full in about ${plan.full_in_days} ${plan.full_in_days === 1 ? 'day' : 'days'}`), ` at ${size(plan.per_day)} a day`] : plan.per_day != null && ['Used space is steady'],
    plan.growing[0] && [h('b', {}, plan.growing[0].title), ` grows ${size(plan.growing[0].per_day)} a day`],
    [plan.cleanups ? `Learned from ${plan.cleanups} past ${plan.cleanups === 1 ? 'cleanup' : 'cleanups'}` : 'Learns from what you clean and what you skip'],
  ].filter(Boolean);
  return h('section', { className: 'panel smart' },
    h('div', { className: 'smhead' }, h('div', { className: 'grow' }, h('h2', {}, 'Smart pick for this server'), h('p', { className: 'dim small' }, all.length ? FULL[plan.level] : 'Nothing worth cleaning right now.')),
      all.length > 0 && h('button', { className: 'btn main', 'data-k': 'smartgo', disabled: !on.length || busy, onclick: () => confirmClean(on.map(p => ({ g: { id: p.rule, title: p.title, safe: p.safe }, it: { path: p.path }, v: p.size, days: p.days })), total) }, icon('trash'), `Clean ${size(total)}`)),
    h('ul', {}, show.map(p => {
      const k = keyOf(p.rule, p.path);
      return h('li', { className: isOn(p) ? '' : 'off' }, h('label', {},
        h('input', { type: 'checkbox', 'data-k': 's' + k, checked: isOn(p), onchange: e => { ui.smart.set(k, e.target.checked); render(); } }),
        h('span', { className: 'body' }, h('span', { className: 'ttl' }, h('span', { className: 'dot', style: { background: `var(--${p.cat})` } }), p.title, tag(p.safe)),
          p.path && h('span', { className: 'mono small' }, p.path), h('span', { className: 'dim small' }, p.reasons.join(' · '))),
        h('span', { className: 'num' }, size(p.size))),
        h('button', { className: 'btn flat small', 'aria-label': `Always keep ${p.path || p.title}`, title: 'Never suggest or delete this here', onclick: setKeep(p.rule, p.path, true) }, 'Keep'));
    })),
    all.length > 6 && h('button', { className: 'btn flat', 'data-k': 'more', onclick: () => { ui.more = !ui.more; render(); } }, ui.more ? 'Show fewer' : `Show ${all.length - 6} more`),
    h('div', { className: 'facts small' }, facts.map(f => h('span', {}, f))),
    plan.tools.length > 0 && h('div', { className: 'facts small' }, plan.tools.map(t => h('span', { className: `use-${t.state}` }, h('b', {}, t.name), ` ${size(t.size)}`, h('span', { className: 'dim' }, { active: ' in use', quiet: ' quiet', idle: ' unused for a month' }[t.state] || '')))),
    plan.keep.length > 0 && h('details', { className: 'small' }, h('summary', {}, `${plan.keep.length} always kept`), h('ul', {}, plan.keep.map(k => h('li', {}, h('span', { className: 'mono grow' }, k.replace(/^rule:/, '')), h('button', { className: 'btn flat small', onclick: setKeep(k.startsWith('rule:') ? k.slice(5) : '', k.startsWith('rule:') ? '' : k, false) }, 'Allow again'))))));
}
function cleanTab() {
  const groups = live().filter(g => !ui.cat || g.cat === ui.cat).sort((a, b) => b.v - a.v), top = Math.max(1, ...groups.map(g => g.v));
  const safe = groups.filter(g => g.safe), check = groups.filter(g => !g.safe), sum = l => l.reduce((a, g) => a + g.v, 0);
  const stale = ui.cat ? [] : untouched();
  if (!groups.length && !stale.length) return h('div', { className: 'panel empty' }, h('h2', {}, 'Nothing to clean here'), h('p', { className: 'dim' }, 'No known leftovers above 1 MB. Look at Folders and Big files for the rest.'));
  const section = (title, list, extra) => list.length > 0 && [h('div', { className: 'sect' }, h('h2', { className: 'grow' }, title, h('span', { className: 'dim', style: { fontWeight: 450 } }, ' ' + size(sum(list)))), extra), h('div', { className: 'panel' }, list.map(g => groupRow(g, top)))];
  return [
    !ui.cat && smartPanel(),
    h('div', { className: 'tools' }, h('span', { className: 'dim' }, 'Chats, logs and temp files count as old after'),
      h('div', { className: 'seg', role: 'group', 'aria-label': 'Age limit' }, DAYS.map(d => h('button', { 'data-k': 'd' + d, 'aria-pressed': String(ui.days === d), onclick: () => { ui.days = localStorage.days = d; render(); } }, `${d} days`))),
      ui.cat && h('button', { className: 'btn flat', onclick: () => { ui.cat = null; render(); } }, `Show all, not only ${CATS[ui.cat]}`)),
    section('Safe to remove', safe, h('button', { className: 'btn', 'data-k': 'allsafe', onclick: () => { for (const g of safe) for (const i of g.items) pick(g, i, true); render(); } }, icon('ok'), 'Select all safe')),
    section('Check first', check),
    stale.length > 0 && [h('div', { className: 'sect' }, h('h2', {}, 'Big and untouched for 90 days'), h('span', { className: 'dim small' }, 'Not counted above. Only you know if these still matter.')),
      h('div', { className: 'panel rows' }, stale.map(f => h('div', { className: 'line' }, pickBox(f.path, f.size), h('span', { className: 'mono' }, f.path), h('span', { className: 'dim small age' }, ago(f.last)), h('span', { className: 'num' }, size(f.size)))))]];
}
function groupRow(g, top) {
  const free = g.items.filter(i => value(i) > 0), on = free.filter(i => ui.picked.has(keyOf(g.id, i.path))), open = ui.open.has(g.id), single = g.how === 'command';
  const toggle = () => { open ? ui.open.delete(g.id) : ui.open.add(g.id); render(); };
  return h('div', { className: 'group' },
    h('div', { className: 'ghead' },
      h('input', { type: 'checkbox', 'data-k': 'g' + g.id, 'aria-label': `Select ${g.title}`, disabled: !free.length, checked: free.length > 0 && on.length === free.length, indeterminate: on.length > 0 && on.length < free.length, onchange: e => { for (const i of free) pick(g, i, e.target.checked); render(); } }),
      h(single ? 'div' : 'button', { className: 'name', onclick: !single && toggle }, h('span', { className: 'dot', title: CATS[g.cat], style: { background: `var(--${g.cat})` } }), h('span', {}, g.title), !single && h('span', { className: 'dim small num', style: { fontWeight: 450, flex: 'none' } }, g.items.length)),
      h('div', { className: 'size num' }, size(g.v)),
      !single && h('button', { className: 'open', 'data-k': 'o' + g.id, 'aria-expanded': String(open), 'aria-label': `Show items of ${g.title}`, onclick: toggle }, icon('chev')),
      h('div', { className: 'why' }, g.why, single && g.items[0].note && h('div', { className: 'small' }, g.items[0].note)),
      h('div', { className: 'share' }, h('i', { style: { width: 100 * g.v / top + '%', background: `var(--${g.cat})` } }))),
    open && !single && h('ul', { className: 'items' }, [...g.items].sort((a, b) => value(b) - value(a)).map(i => h('li', {}, h('label', { className: value(i) ? '' : 'off' },
      h('input', { type: 'checkbox', 'data-k': 'i' + g.id + i.path, disabled: !value(i), checked: ui.picked.has(keyOf(g.id, i.path)), onchange: e => { pick(g, i, e.target.checked); render(); } }),
      h('span', { className: 'mono' }, i.path, i.blocked && h('div', { className: 'small dim' }, 'Kept: ' + i.blocked)),
      h('span', { className: 'dim small age' }, i.last ? `used ${ago(i.last)}` : ''),
      h('span', { className: 'num', title: i.older ? `${size(i.size)} in total` : '' }, size(i.older ? value(i) : i.size)))))));
}

/* Hand-picked files and folders. The server checks each one again before deleting. */
function pickBox(path, bytes) {
  const k = keyOf('custom', path);
  return h('input', { type: 'checkbox', 'data-k': k, 'aria-label': `Select ${path}`, checked: ui.picked.has(k), onchange: e => { pick(CUSTOM, { path, size: bytes }, e.target.checked); drawBar(); } });
}
function here() {
  let node = scan.trees.find(t => t.n === ui.at[0]) || scan.trees[0], path = node.n;
  for (const n of ui.at.slice(1)) {
    const next = node.c.find(c => c.c && c.n === n);
    if (!next) break;
    node = next; path = (path === '/' ? '' : path) + '/' + n;
  }
  return { node, path };
}
const enter = at => { ui.at = at; render(); };
function folderTab() {
  const { node, path } = here(), at = ui.at.length ? ui.at : [scan.trees[0].n], join = n => (path === '/' ? '' : path) + '/' + n;
  const rest = node.s - node.c.reduce((a, c) => a + c.s, 0);
  return [
    scan.trees.length > 1 && h('label', { className: 'tools' }, 'Disk', h('select', { className: 'find', onchange: e => enter([e.target.value]) }, scan.trees.map(t => h('option', { value: t.n, selected: t.n === at[0] }, `${t.n} (${size(t.s)})`)))),
    h('div', { className: 'crumbs', role: 'navigation', 'aria-label': 'Folder path' }, at.map((n, i) => [i > 1 || (i === 1 && at[0] !== '/') ? '/' : '', h('button', { onclick: () => enter(at.slice(0, i + 1)) }, n)]), h('span', { className: 'dim', style: { marginLeft: 'auto' } }, `${size(node.s)}, ${count(node.f)} files`)),
    h('div', { className: 'map' }),
    h('div', { className: 'key' }, 'Most of it last changed:', AGE_LABELS.map((l, i) => h('span', {}, h('span', { className: `dot a${i}` }), l))),
    h('div', { className: 'panel rows' }, node.c.map(c => h('div', { className: 'line' }, pickBox(join(c.n), c.s),
      h(c.c ? 'button' : 'div', { className: 'go', onclick: c.c && (() => enter([...at, c.n])) }, icon(c.c ? 'dir' : 'file'), h('span', { className: 'mono' }, c.n)),
      h('span', { className: 'dim small age' }, c.m ? ago(c.m) : ''), h('span', { className: 'num' }, size(c.s)))),
      rest > 0 && h('div', { className: 'line dim' }, h('span'), h('span', {}, 'Smaller items'), h('span'), h('span', { className: 'num' }, size(rest))))];
}
function drawMap() {
  const box = app.querySelector('.map');
  if (!box) return;
  const { node } = here(), W = box.clientWidth, H = box.clientHeight, at = ui.at.length ? ui.at : [scan.trees[0].n];
  const items = node.c.slice(0, 40).map(c => ({ v: c.s, c })), rest = node.s - items.reduce((a, i) => a + i.v, 0);
  if (rest > node.s * .002) items.push({ v: rest });
  items.sort((a, b) => b.v - a.v);
  box.replaceChildren(...layout(items, W, H).map(({ it, x, y, w, h: ht }) => {
    const c = it.c, name = c ? c.n : 'Smaller items', text = w > 56 && ht > 30;
    return h(c?.c ? 'button' : 'div', { className: `cell ${c ? 'a' + c.a : 'rest'}`, 'aria-label': `${name}, ${size(it.v)}`, style: { left: x + 'px', top: y + 'px', width: w + 'px', height: ht + 'px', padding: text ? '' : 0 },
      onclick: c?.c && (() => enter([...at, c.n])), ...hover(size(it.v), `${name}${c ? ', changed ' + ago(c.m) : ''}`) }, text && [h('b', {}, name), ht > 46 && size(it.v)]);
  }));
}
function filesTab() {
  const list = h('div', { className: 'panel rows' });
  const draw = () => {
    const q = ui.find.toLowerCase(), found = scan.top.filter(f => f.path.toLowerCase().includes(q));
    list.replaceChildren(...(found.length ? found.map(f => h('div', { className: 'line' }, pickBox(f.path, f.size), h('span', { className: 'mono' }, f.path), h('span', { className: 'dim small age' }, ago(f.last)), h('span', { className: 'num' }, size(f.size)))) : [h('p', { className: 'empty dim' }, 'No big file matches.')]));
  };
  draw();
  return [h('div', { className: 'tools' }, h('input', { className: 'find', type: 'search', placeholder: 'Filter by name or folder', 'aria-label': 'Filter files', value: ui.find, oninput: e => { ui.find = e.target.value; draw(); } }), h('span', { className: 'dim' }, `The ${scan.top.length} largest files`)), list];
}
function chartsTab() {
  const used = scan.disks.reduce((a, d) => a + d.used, 0), free = scan.disks.reduce((a, d) => a + d.avail, 0), can = catTotals().reduce((a, c) => a + c.value, 0);
  const parts = [{ name: 'Can go', value: can, color: 'var(--dev)' }, { name: 'In use', value: Math.max(0, used - can), color: 'var(--ai)' }, { name: 'Free', value: free, color: 'var(--docker)' }];
  const { total, older } = scan.ages, steps = [total, ...older].map((v, i, a) => v - (a[i + 1] || 0));
  const kinds = scan.kinds.filter(k => k.size > 0).sort((a, b) => b.size - a.size), scans = history.filter(x => x.t === 'scan');
  return h('div', { className: 'charts' },
    h('section', { className: 'panel' }, h('h2', {}, 'The whole disk'), h('p', { className: 'dim small' }, 'All disks of this server together'),
      h('div', { className: 'pie' }, donut(parts, Math.round(100 * used / (used + free || 1)) + '%', 'full', 'Disk use'), h('ul', { className: 'legend' }, parts.map(p => h('li', {}, h('span', {}, h('span', { className: 'dot', style: { background: p.color } }), h('span', { className: 'grow' }, p.name), h('span', { className: 'num' }, size(p.value)))))))),
    h('section', { className: 'panel' }, h('h2', {}, 'How old the data is'), h('p', { className: 'dim small' }, 'By last change of each file'),
      h('div', { className: 'stack' }, steps.map((v, i) => v > 0 && h('i', { className: `a${i}`, style: { flex: v }, ...hover(size(v), AGE_LABELS[i]) }))),
      h('ul', { className: 'legend' }, steps.map((v, i) => h('li', {}, h('span', {}, h('span', { className: `dot a${i}` }), h('span', { className: 'grow' }, AGE_LABELS[i]), h('span', { className: 'num' }, size(v))))))),
    h('section', { className: 'panel' }, h('h2', {}, 'What kind of files'), h('p', { className: 'dim small' }, 'By file name ending'),
      kinds.map(k => h('div', { className: 'hbar' }, h('span', { className: 'small' }, k.name), h('div', {}, h('i', { style: { width: 100 * k.size / kinds[0].size + '%' } })), h('span', { className: 'num small' }, size(k.size))))),
    h('section', { className: 'panel' }, h('h2', {}, 'Deleted but still open'), h('p', { className: 'dim small' }, 'A program holds these files, so their space only comes back after it restarts'),
      scan.ghosts.length ? scan.ghosts.sort((a, b) => b.size - a.size).slice(0, 12).map(g => h('div', { className: 'line', style: { gridTemplateColumns: 'minmax(0,1fr) auto' } }, h('span', {}, h('b', {}, g.process), h('span', { className: 'dim small' }, ` pid ${g.pid}`), h('div', { className: 'mono dim' }, g.path)), h('span', { className: 'num' }, size(g.size)))) : h('p', {}, 'None. Every deleted file has really gone.')),
    h('section', { className: 'panel wide' }, h('h2', {}, 'Used space over time'), h('p', { className: 'dim small' }, 'One point per scan'), scans.length > 1 ? trend(scans) : h('p', {}, 'The line starts with the second scan.')));
}
function logTab() {
  return h('div', { className: 'panel' }, [...history].reverse().map(x => h('div', { className: 'log' }, h('div', { className: 'row' }, h('b', { className: 'grow' }, x.t === 'scan' ? `Scan: ${size(x.used)} used` : `Cleanup: ${size(x.freed)} freed`), h('span', { className: 'dim small' }, when(x.time))),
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
  if (!sv) api('discover').then(list => {
    const known = new Set(state.servers.map(x => x.host));
    found.append(...list.filter(x => !known.has(x.host)).slice(0, 12).map(x => h('button', { type: 'button', title: `${x.from}: ${x.host}`, onclick: () => { form.elements.name.value = x.name; form.elements.host.value = x.host; form.elements.auth.value = 'auto'; sync(); } }, x.name, h('span', { className: 'dim' }, ' ' + x.from))));
  }).catch(() => {});
}
function loginPage() {
  const err = h('div', { className: 'note bad', role: 'alert', hidden: true, style: { marginTop: '14px' } });
  return h('div', { className: 'login' }, h('form', { className: 'panel', onsubmit: async e => {
    e.preventDefault();
    try { await api('login', { token: e.target.elements.token.value }); needLogin = false; refresh(); } catch (x) { err.textContent = x.message; err.hidden = false; }
  } }, h('img', { src: '/icon.svg', width: 44, alt: '' }), h('h1', { style: { marginTop: '10px' } }, 'diskbroom'),
    h('label', { className: 'field' }, h('span', {}, 'Access token'), h('input', { name: 'token', type: 'password', autocomplete: 'current-password', required: true, autofocus: true })),
    h('p', { className: 'dim small', style: { margin: '8px 0 16px' } }, 'The installer printed it. ', h('span', { className: 'mono' }, 'diskbroom token'), ' shows it again.'), h('button', { className: 'btn main', style: { width: '100%' } }, 'Open'), err));
}

theme();
matchMedia('(prefers-color-scheme: dark)').addEventListener('change', theme);
addEventListener('hashchange', () => { const before = view?.id; render(); if (view.id !== before) { scrollTo(0, 0); refresh(); } });
addEventListener('resize', () => { if (view?.tab === 'folders' && scan) drawMap(); if (view?.tab === 'charts' && scan) render(); });
document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(); });
view = route();
refresh();
