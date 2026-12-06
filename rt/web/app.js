// rt remote page: pair once, list sessions, attach to one with xterm.js.
// Protocol (WebSocket /ws): text commands to the server (`auth`, `pair`, `list`, `attach`,
// `new`, `resize`, `detach`), JSON text back, terminal output as binary frames, keyboard
// input as binary frames.
'use strict';

const $ = (id) => document.getElementById(id);
const store = {
  get(k) { try { return localStorage.getItem(k); } catch { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch { /* private mode: pairing lasts this visit */ } },
  del(k) { try { localStorage.removeItem(k); } catch { /* ignore */ } },
};
const isTouch = matchMedia('(pointer: coarse)').matches;
const encoder = new TextEncoder();

const state = {
  ws: null,
  ready: false,
  token: store.get('rt.token'),
  pairCode: null,
  session: null,       // id of the session shown
  want: null,          // id to (re)attach after connecting
  lastSent: '',        // last "rows cols" sent
  retry: 0,
  retryTimer: null,
  sessions: [],
  device: '',
  ctrl: false,
  view: null,
  skew: 0,             // Mac clock minus ours, in seconds (times in messages are the Mac's)
  prevStates: null,    // session id -> Claude state, to alert on changes
  banner: null,        // { id, kind } of the alert banner shown
  suppressApproval: 0, // hide the approval bar until then (just answered)
};

// ---------------------------------------------------------------------------------------------
// Terminal

let fontSize = Number(store.get('rt.font')) || (window.innerWidth < 500 ? 12 : 14);
const term = new Terminal({
  fontFamily: 'Menlo, ui-monospace, "SF Mono", monospace',
  fontSize,
  scrollback: 5000,
  cursorBlink: false,
  macOptionIsMeta: true,
  theme: { background: '#000000', foreground: '#e6e8ec', cursor: '#e6e8ec', selectionBackground: '#3a4a6b' },
});
const fit = new FitAddon.FitAddon();
term.loadAddon(fit);
term.open($('term'));

term.onData((d) => {
  if (state.ctrl && d.length === 1) {
    d = ctrlChar(d);
    setCtrl(false);
  }
  sendInput(d);
});
term.onBinary((d) => sendBytes(Uint8Array.from(d, (c) => c.charCodeAt(0) & 255)));

function ctrlChar(c) {
  const code = c.toUpperCase().charCodeAt(0);
  if (code >= 64 && code <= 95) return String.fromCharCode(code - 64); // @ A-Z [ \ ] ^ _
  if (c === ' ') return '\x00';
  if (c === '?') return '\x7f';
  return c;
}

function measure() {
  const d = fit.proposeDimensions();
  if (!d || !isFinite(d.cols) || d.cols < 1) return null;
  return { rows: Math.max(4, d.rows), cols: Math.max(20, d.cols) };
}

// Ask the Mac for our size; the session takes the smallest screen and tells us (`size`).
function sendSize(force) {
  if (state.session === null || !state.ready) return;
  const m = measure();
  if (!m) return;
  const key = `${m.rows} ${m.cols}`;
  if (force || key !== state.lastSent) {
    state.lastSent = key;
    send(`resize ${key}`);
  }
}

let fitTimer = null;
function scheduleFit() {
  clearTimeout(fitTimer);
  fitTimer = setTimeout(() => sendSize(false), 150);
}

// Touch scrolling (xterm.js 6 doesn't scroll on touch by itself). In full-screen apps
// (alternate screen) a swipe sends arrow keys, like a mouse wheel does.
(() => {
  const wrap = $('term-wrap');
  let lastY = null, acc = 0, moved = false;
  const cellH = () => {
    const el = $('term').querySelector('.xterm-screen');
    return el && term.rows ? el.getBoundingClientRect().height / term.rows : 16;
  };
  wrap.addEventListener('touchstart', (e) => {
    if (e.touches.length === 1) { lastY = e.touches[0].clientY; acc = 0; moved = false; }
    e.preventDefault(); // no synthetic mouse events: a tap doesn't pop the keyboard up
  }, { passive: false });
  wrap.addEventListener('touchmove', (e) => {
    if (lastY === null) return;
    const y = e.touches[0].clientY;
    acc += lastY - y;
    lastY = y;
    const h = cellH();
    const lines = Math.trunc(acc / h);
    if (lines) {
      moved = true;
      acc -= lines * h;
      if (term.buffer.active.type === 'alternate') {
        const app = term.modes.applicationCursorKeysMode;
        const key = lines > 0 ? (app ? '\x1bOB' : '\x1b[B') : (app ? '\x1bOA' : '\x1b[A');
        sendInput(key.repeat(Math.min(Math.abs(lines), 10)));
      } else {
        term.scrollLines(lines);
      }
    }
    e.preventDefault();
  }, { passive: false });
  wrap.addEventListener('touchend', () => { lastY = null; if (!moved) closeMenu(); });
})();

// ---------------------------------------------------------------------------------------------
// Connection

function deviceName() {
  const ua = navigator.userAgent;
  const ipad = /iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1);
  const dev = /iPhone/.test(ua) ? 'iPhone' : ipad ? 'iPad' : /Android/.test(ua) ? 'Android'
    : /Macintosh/.test(ua) ? 'Mac' : /Windows/.test(ua) ? 'Windows' : /Linux/.test(ua) ? 'Linux' : 'Device';
  const br = /Edg/.test(ua) ? 'Edge' : /CriOS|Chrome/.test(ua) ? 'Chrome' : /FxiOS|Firefox/.test(ua) ? 'Firefox'
    : /Safari/.test(ua) ? 'Safari' : 'Browser';
  const home = (navigator.standalone || matchMedia('(display-mode: standalone)').matches) ? ' (home screen)' : '';
  return `${dev} ${br}${home}`;
}

function setConn(s) {
  const el = $('conn');
  el.className = 'conn' + (s === 'up' ? ' up' : s === 'down' ? ' down' : '');
  el.setAttribute('aria-label', s === 'up' ? 'connected' : s === 'down' ? 'disconnected' : 'connecting');
}

function connect() {
  clearTimeout(state.retryTimer);
  if (state.ws && state.ws.readyState <= 1) return;
  setConn('connecting');
  const ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
  ws.binaryType = 'arraybuffer';
  state.ws = ws;
  ws.onopen = () => {
    if (state.pairCode) {
      ws.send(`pair ${state.pairCode} ${deviceName()}`);
      state.pairCode = null;
    } else if (state.token) {
      ws.send(`auth ${state.token}`);
    } else {
      setConn('up');
      show('pair');
    }
  };
  ws.onmessage = (ev) => {
    if (typeof ev.data !== 'string') {
      if (state.session !== null) term.write(new Uint8Array(ev.data));
      return;
    }
    let m;
    try { m = JSON.parse(ev.data); } catch { return; }
    onMessage(m);
  };
  ws.onclose = () => {
    if (state.ws !== ws) return;
    state.ws = null;
    state.ready = false;
    state.session = null;
    setConn('down');
    if (document.hidden) return; // reconnect when visible again
    const delay = Math.min(1000 * 2 ** state.retry, 8000);
    state.retry++;
    if (state.retry > 3) {
      $('off-msg').textContent = `Can't reach ${location.host}. Remote access may be off, or this device isn't on the same Wi-Fi. On the Mac: rt remote on. Retrying…`;
      show('off');
    }
    state.retryTimer = setTimeout(connect, delay);
  };
}

function send(text) {
  if (state.ws && state.ws.readyState === 1) state.ws.send(text);
}
function sendBytes(bytes) {
  if (state.ws && state.ws.readyState === 1 && state.session !== null) state.ws.send(bytes);
}
function sendInput(str) {
  sendBytes(encoder.encode(str));
}

function onMessage(m) {
  switch (m.t) {
    case 'paired':
      state.token = m.token;
      store.set('rt.token', m.token);
      break;
    case 'ready':
      state.ready = true;
      state.retry = 0;
      state.device = m.device || '';
      $('menu-device').textContent = state.device ? `Paired as “${state.device}”${m.host ? ` with ${m.host}` : ''}.` : '';
      state.skew = m.now ? m.now - Date.now() / 1000 : 0;
      state.prevStates = null; // no alerts for what happened while disconnected
      setConn('up');
      if (state.want !== null) attach(state.want); else show('list');
      break;
    case 'denied':
      if (state.token && !state.ready) {
        // Our token was refused (device forgotten on the Mac): pair again.
        state.token = null;
        store.del('rt.token');
      }
      show('pair');
      pairMessage(m.reason || 'Not paired.', true);
      break;
    case 'sessions':
      state.sessions = m.list || [];
      notifyChanges();
      if (state.view === 'term' && state.session !== null) setTitle({ id: state.session });
      renderList();
      updateApproval();
      updateDocTitle();
      break;
    case 'attached':
      state.session = m.id;
      state.want = m.id;
      state.lastSent = '';
      term.reset();
      setTitle(m);
      sendSize(true);
      break;
    case 'size':
      if (m.rows > 0 && m.cols > 0 && (m.rows !== term.rows || m.cols !== term.cols)) term.resize(m.cols, m.rows);
      break;
    case 'exit':
      if (m.id === state.session) {
        toast(`Session ${m.id} ended${m.code ? ` (exit ${m.code})` : ''}`);
        leaveSession();
      }
      break;
    case 'detached':
      if (m.id === state.session) {
        toast('The session closed');
        leaveSession();
      }
      break;
    case 'error':
      toast(m.msg || 'Error');
      if (state.view === 'term' && state.session === null) leaveSession();
      break;
  }
}

// ---------------------------------------------------------------------------------------------
// Views

function show(view) {
  state.view = view;
  for (const v of ['pair', 'list', 'term', 'off']) $(`view-${v}`).hidden = v !== view;
  const inTerm = view === 'term';
  $('keys').hidden = !inTerm;
  $('compose').hidden = !inTerm || !$('compose-btn').classList.contains('on');
  $('back').hidden = !inTerm;
  if (!inTerm) {
    setTitle(null);
    term.blur();
  }
  // The server pushes the session list whenever it changes; ask once to be sure it's fresh.
  if (view === 'list') { renderList(); if (state.ready) send('list'); }
  updateApproval();
  if (view === 'pair') setTimeout(() => $('pair-code').focus(), 50);
  closeMenu();
}

function setTitle(m) {
  if (!m) {
    $('title-main').textContent = 'rt';
    $('title-sub').textContent = state.view === 'list' && state.device ? 'sessions' : '';
    return;
  }
  const s = state.sessions.find((x) => x.id === m.id);
  const c = s && s.claude;
  $('title-main').textContent = c ? 'claude' : s && s.running ? s.running : `session ${m.id}`;
  $('title-sub').textContent = `#${m.id}${c ? ' · ' + (CLAUDE_LABEL[c.state] || c.state) : ''}${s ? ' · ' + s.cwd : ''}`;
}

const SHELLS = new Set(['zsh', 'bash', 'sh', 'fish', 'dash', 'ksh', 'tcsh', 'csh', '-zsh', '-bash', '-sh', 'login']);
function age(s) {
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}`;
  return `${Math.floor(s / 86400)}d`;
}

// ---------------------------------------------------------------------------------------------
// Claude: dashboard, alerts, approval bar

const CLAUDE_LABEL = { needs: 'needs you', working: 'working', done: 'done', idle: 'ready' };
const PRIORITY = { needs: 0, done: 1, working: 2, idle: 3 };
const nowSec = () => Date.now() / 1000 + state.skew;
const ago = (since) => age(Math.max(0, Math.round(nowSec() - since)));

function sortedSessions() {
  const rank = (s) => (s.claude ? PRIORITY[s.claude.state] ?? 4 : 5);
  return [...state.sessions].sort((a, b) => rank(a) - rank(b) || a.id - b.id);
}

function timeSpan(since, prefix) {
  const span = document.createElement('span');
  span.className = 't';
  span.dataset.since = String(since);
  span.dataset.prefix = prefix || '';
  span.textContent = (prefix || '') + ago(since);
  return span;
}

// Durations tick without re-rendering the list (re-rendering could swallow a tap).
setInterval(() => {
  for (const el of document.querySelectorAll('[data-since]')) el.textContent = el.dataset.prefix + ago(Number(el.dataset.since));
}, 5000);

function renderList() {
  if (state.view !== 'list') return;
  const ul = $('sessions');
  ul.textContent = '';
  $('empty').hidden = state.sessions.length > 0;
  for (const s of sortedSessions()) {
    const c = s.claude;
    const li = document.createElement('li');
    const b = document.createElement('button');
    b.className = 'session' + (c ? ` st-${c.state}` : '');
    b.innerHTML = '<div class="line1"><span class="prog"></span><span class="id"></span></div><div class="what"></div><div class="cwd"></div><div class="meta"></div>';
    const prog = b.querySelector('.prog');
    if (c) {
      const badge = document.createElement('span');
      badge.className = `badge ${c.state}`;
      badge.textContent = CLAUDE_LABEL[c.state] || c.state;
      if (c.state !== 'idle') badge.appendChild(timeSpan(c.since, ' · '));
      prog.textContent = 'claude ';
      prog.appendChild(badge);
      const what = c.state === 'done' || !c.activity ? c.detail : c.activity;
      b.querySelector('.what').textContent = what || '';
    } else {
      const idle = !s.running || SHELLS.has(s.running);
      prog.textContent = idle ? `${s.running || 'shell'} (idle)` : s.running;
      if (idle) prog.classList.add('idle');
    }
    b.querySelector('.what').hidden = !b.querySelector('.what').textContent;
    b.querySelector('.id').textContent = s.name === String(s.id) ? `#${s.id}` : `${s.name} · #${s.id}`;
    b.querySelector('.cwd').textContent = s.cwd;
    const meta = [];
    if (s.windows) meta.push(`${s.windows} window${s.windows > 1 ? 's' : ''}`);
    if (s.remote) meta.push(`${s.remote} remote`);
    if (!meta.length) meta.push('detached');
    meta.push(`${s.cols}×${s.rows}`);
    if (c && c.mode) meta.push(`${c.mode} mode`);
    const metaEl = b.querySelector('.meta');
    metaEl.textContent = meta.join(' · ') + ' · ';
    metaEl.appendChild(timeSpan(s.created, 'started '));
    b.addEventListener('click', () => attach(s.id));
    li.appendChild(b);
    ul.appendChild(li);
  }
}

// Alert when a Claude starts waiting for you (needs you) or finishes (done).
function notifyChanges() {
  const prev = state.prevStates;
  const next = new Map(state.sessions.map((s) => [s.id, s.claude ? s.claude.state : '']));
  state.prevStates = next;
  if (state.banner && next.get(state.banner.id) !== state.banner.kind) hideBanner();
  if (!prev) return; // first list after (re)connecting
  for (const s of state.sessions) {
    const was = prev.get(s.id) || '';
    const now = s.claude ? s.claude.state : '';
    if (now === was) continue;
    const watching = state.view === 'term' && state.session === s.id && !document.hidden;
    if (now === 'needs') {
      beep('needs');
      if (!watching) showBanner(s, 'needs');
    } else if (now === 'done' && was === 'working' && !watching) {
      beep('done');
      showBanner(s, 'done');
    }
  }
}

let bannerTimer = null;
function showBanner(s, kind) {
  const c = s.claude || {};
  const where = `#${s.id} ${s.cwd.split('/').pop() || s.cwd}`;
  $('banner-title').textContent = kind === 'needs' ? `Claude needs you · ${where}` : `Claude is done · ${where}`;
  $('banner-text').textContent = (kind === 'needs' ? c.activity || c.detail : c.detail) || '';
  $('banner').className = kind;
  $('banner').hidden = false;
  state.banner = { id: s.id, kind };
  clearTimeout(bannerTimer);
  if (kind === 'done') bannerTimer = setTimeout(hideBanner, 10000);
}
function hideBanner() {
  $('banner').hidden = true;
  state.banner = null;
}
$('banner').addEventListener('click', () => {
  const b = state.banner;
  hideBanner();
  if (b) attach(b.id);
});

function updateDocTitle() {
  const n = state.sessions.filter((s) => s.claude && s.claude.state === 'needs').length;
  document.title = n ? `(${n}) rt` : 'rt';
}

// Sounds: iOS only lets a page play audio after a tap, so the context is created on the first one.
let audio = null;
document.addEventListener('pointerdown', () => {
  try {
    if (!audio) audio = new (window.AudioContext || window.webkitAudioContext)();
    if (audio.state === 'suspended') audio.resume();
  } catch { /* no audio */ }
}, { capture: true });
function beep(kind) {
  if (!audio || audio.state !== 'running') return;
  let t = audio.currentTime;
  for (const f of kind === 'needs' ? [880, 660, 880] : [660, 990]) {
    const o = audio.createOscillator();
    const g = audio.createGain();
    o.frequency.value = f;
    g.gain.setValueAtTime(0.0001, t);
    g.gain.exponentialRampToValueAtTime(0.25, t + 0.02);
    g.gain.exponentialRampToValueAtTime(0.0001, t + 0.18);
    o.connect(g).connect(audio.destination);
    o.start(t);
    o.stop(t + 0.2);
    t += 0.22;
  }
}

// The choice menu Claude is showing (permission, question, plan approval), read from the screen:
// the highlighted line is drawn "❯ 1. Yes". Returns [{ key: '1', label: 'Yes' }, …] or [].
function menuOptions() {
  const b = term.buffer.active;
  let opts = [];
  let marked = false;
  for (let y = b.baseY; y < b.baseY + term.rows; y++) {
    const line = b.getLine(y);
    const m = line && line.translateToString(true).match(/^[\s│|]*(❯|>)?\s*(\d)\.\s+(.*?)[\s│|]*$/);
    if (!m) continue;
    if (m[2] === '1') { opts = []; marked = false; } // a new menu starts: keep the last one
    if (m[1]) marked = true;
    opts.push({ key: m[2], label: m[3] });
  }
  return marked ? opts : [];
}

function updateApproval() {
  const s = state.view === 'term' ? state.sessions.find((x) => x.id === state.session) : null;
  const c = s && s.claude;
  const bar = $('approve');
  const show = !!c && c.state === 'needs' && Date.now() > state.suppressApproval;
  if (show) {
    $('approve-what').textContent = c.activity || c.detail || 'Claude is waiting for your answer';
    const opts = menuOptions();
    const list = opts.length ? opts : [{ key: '1', label: '' }, { key: '2', label: '' }, { key: '3', label: '' }];
    const box = $('approve-options');
    const sig = JSON.stringify(list);
    if (box.dataset.sig !== sig) {
      box.dataset.sig = sig;
      box.textContent = '';
      for (const o of [...list, { key: '\x1b', label: 'Esc' }]) {
        const btn = document.createElement('button');
        btn.className = o.key === '1' ? 'yes' : o.key === '\x1b' ? 'esc' : '';
        btn.textContent = o.key === '\x1b' ? 'Esc' : o.label ? `${o.key} · ${o.label}` : o.key;
        btn.addEventListener('pointerdown', (e) => {
          e.preventDefault();
          sendInput(o.key);
          resetDirect();
          state.suppressApproval = Date.now() + 4000; // until Claude's state catches up
          updateApproval();
        });
        box.appendChild(btn);
      }
    }
  }
  if (bar.hidden === show) {
    bar.hidden = !show;
    scheduleFit();
  }
}

// Re-read the menu when the screen changes while Claude is asking.
let approvalTimer = null;
term.onWriteParsed(() => {
  if ($('approve').hidden && !(state.sessions.find((x) => x.id === state.session) || {}).claude) return;
  clearTimeout(approvalTimer);
  approvalTimer = setTimeout(updateApproval, 250);
});

function attach(id) {
  show('term');
  state.want = id === 'new' ? null : id; // never re-create a session on reconnect
  requestAnimationFrame(() => {
    const m = measure() || { rows: 24, cols: 80 };
    send(id === 'new' ? `new ${m.rows} ${m.cols}` : `attach ${id} ${m.rows} ${m.cols}`);
  });
}

function leaveSession() {
  if (state.session !== null) send('detach');
  state.session = null;
  state.want = null;
  setCtrl(false);
  show(state.ready ? 'list' : 'off');
}

function pairMessage(text, bad) {
  const el = $('pair-msg');
  el.textContent = text;
  el.classList.toggle('bad', !!bad);
}

let toastTimer = null;
function toast(text) {
  const el = $('toast');
  el.textContent = text;
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.hidden = true; }, 3500);
}

// ---------------------------------------------------------------------------------------------
// Key bar, compose, menu

const KEYS = [
  ['Esc', '\x1b'], ['⏎', '\r'], ['↑', 'up'], ['↓', 'down'], ['1', '1'], ['2', '2'], ['3', '3'],
  ['⇧Tab', '\x1b[Z'], ['^C', '\x03'], ['Tab', '\t'], ['Ctrl', 'ctrl'], ['←', 'left'], ['→', 'right'],
  ['/', '/'], ['|', '|'], ['~', '~'], ['-', '-'], ['^D', '\x04'], ['^R', '\x12'], ['PgUp', '\x1b[5~'], ['PgDn', '\x1b[6~'],
];
const ARROWS = { up: 'A', down: 'B', right: 'C', left: 'D' };

for (const [label, value] of KEYS) {
  const b = document.createElement('button');
  b.textContent = label;
  if (label.length > 2) b.classList.add('wide');
  if (value === 'ctrl') b.id = 'ctrl';
  // pointerdown + preventDefault: the terminal keeps focus (and the keyboard stays up).
  b.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    if (value === 'ctrl') return setCtrl(!state.ctrl);
    let seq = value;
    if (ARROWS[value]) seq = arrow(ARROWS[value]);
    else if (state.ctrl && seq.length === 1) { seq = ctrlChar(seq); setCtrl(false); }
    sendInput(seq);
    resetDirect(); // the terminal line changed under the typing field
  });
  $('keyrow').appendChild(b);
}

function arrow(letter) {
  return (term.modes.applicationCursorKeysMode ? '\x1bO' : '\x1b[') + letter;
}

function setCtrl(on) {
  state.ctrl = on;
  const b = $('ctrl');
  if (b) b.classList.toggle('on', on);
}

// Typing on touch devices goes through our own hidden field, not xterm's. iOS dictation (and
// autocorrect, predictive text) keep rewriting text they already inserted: "hello" becomes
// "hello world", then "Hello world." xterm.js forwards each rewrite as new keystrokes, so words
// pile up. Here the field keeps what was typed on the current line; on every change we send
// backspaces for what differs from what we already sent, then the new text. The field is
// emptied whenever the terminal line changes some other way (Enter, a key-bar key, compose).
const direct = $('direct');
let directSent = '';

function resetDirect() {
  direct.value = '';
  directSent = '';
}

function syncDirect(value) {
  const before = Array.from(directSent);
  const after = Array.from(value); // code points, like the terminal's backspace
  let same = 0;
  while (same < before.length && same < after.length && before[same] === after[same]) same++;
  const added = after.slice(same).join('');
  if (state.ctrl && before.length === same && after.length === same + 1) {
    // Sticky Ctrl applies to the next typed character.
    sendInput(ctrlChar(added));
    setCtrl(false);
    resetDirect();
    return;
  }
  const out = '\x7f'.repeat(before.length - same) + added;
  if (out) sendInput(out);
  directSent = value;
}

direct.addEventListener('input', () => {
  const value = direct.value;
  const nl = value.indexOf('\n');
  if (nl < 0) return syncDirect(value);
  syncDirect(value.slice(0, nl)); // a dictated or pasted newline submits the line
  sendInput('\r');
  resetDirect();
});

direct.addEventListener('keydown', (e) => {
  if (e.isComposing) return;
  const arrows = { ArrowUp: 'A', ArrowDown: 'B', ArrowRight: 'C', ArrowLeft: 'D' };
  let seq = null;
  if (arrows[e.key]) seq = arrow(arrows[e.key]);
  else if (e.key === 'Escape') seq = '\x1b';
  else if (e.key === 'Tab') seq = e.shiftKey ? '\x1b[Z' : '\t';
  else if (e.ctrlKey && e.key.length === 1) seq = ctrlChar(e.key);
  else if (e.key === 'Enter') { syncDirect(direct.value); seq = '\r'; }
  else if (e.key === 'Backspace' && direct.value === '') seq = '\x7f'; // nothing left in the field
  if (seq === null) return;
  e.preventDefault();
  sendInput(seq);
  resetDirect();
});

const typingField = () => (isTouch ? direct : term.textarea);

$('kbd').addEventListener('pointerdown', (e) => {
  e.preventDefault();
  const el = typingField();
  if (!el) return;
  if (document.activeElement === el) el.blur();
  else { resetDirect(); el.focus(); }
});
for (const el of [direct, term.textarea]) {
  if (!el) continue;
  el.addEventListener('focus', () => { $('kbd').classList.add('on'); $('kbd').setAttribute('aria-pressed', 'true'); });
  el.addEventListener('blur', () => { $('kbd').classList.remove('on'); $('kbd').setAttribute('aria-pressed', 'false'); });
}

$('compose-btn').addEventListener('click', () => {
  const on = !$('compose-btn').classList.contains('on');
  $('compose-btn').classList.toggle('on', on);
  $('compose-btn').setAttribute('aria-pressed', String(on));
  $('compose').hidden = !on;
  if (on) $('compose-text').focus();
  scheduleFit();
});

function autosize() {
  const ta = $('compose-text');
  ta.style.height = 'auto';
  ta.style.height = Math.min(ta.scrollHeight, window.innerHeight * 0.3) + 'px';
}
$('compose-text').addEventListener('input', () => { autosize(); scheduleFit(); });
$('compose-text').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey && !isTouch) { e.preventDefault(); sendCompose(); }
});
$('compose-send').addEventListener('click', sendCompose);

// Text first, then Enter as a separate keystroke (TUIs like Claude Code treat a single chunk
// ending in Enter as a paste). Multi-line text goes as a bracketed paste when the app asks for it.
function sendCompose() {
  const ta = $('compose-text');
  const text = ta.value.replace(/\r\n?/g, '\n');
  if (text) {
    if (text.includes('\n')) sendInput(term.modes.bracketedPasteMode ? `\x1b[200~${text}\x1b[201~` : text.replace(/\n/g, '\r'));
    else sendInput(text);
    setTimeout(() => sendInput('\r'), 120);
  } else {
    sendInput('\r');
  }
  resetDirect();
  ta.value = '';
  autosize();
  ta.focus();
}

function closeMenu() { $('menu').hidden = true; }
$('menu-btn').addEventListener('click', (e) => { e.stopPropagation(); $('menu').hidden = !$('menu').hidden; });
document.addEventListener('click', (e) => { if (!$('menu').contains(e.target) && e.target !== $('menu-btn')) closeMenu(); });

function setFont(size) {
  fontSize = Math.max(8, Math.min(22, size));
  store.set('rt.font', String(fontSize));
  term.options.fontSize = fontSize;
  scheduleFit();
}
$('font-down').addEventListener('click', () => setFont(fontSize - 1));
$('font-up').addEventListener('click', () => setFont(fontSize + 1));
$('menu-forget').addEventListener('click', () => {
  if (!confirm('Forget this device? You will need a new pairing code from the Mac (rt remote pair).')) return;
  store.del('rt.token');
  state.token = null;
  location.reload();
});

$('back').addEventListener('click', leaveSession);
$('new').addEventListener('click', () => attach('new'));
$('retry').addEventListener('click', () => { state.retry = 0; connect(); });
$('pair-form').addEventListener('submit', (e) => {
  e.preventDefault();
  const code = $('pair-code').value.replace(/[^A-Za-z0-9]/g, '');
  if (code.length < 6) return pairMessage('Type the 8-character code shown on the Mac.', true);
  pairMessage('Pairing…');
  if (state.ws && state.ws.readyState === 1) state.ws.send(`pair ${code} ${deviceName()}`);
  else { state.pairCode = code; connect(); }
});

// ---------------------------------------------------------------------------------------------
// Layout: follow the visible viewport (iOS keyboard), background/foreground

function layout() {
  const vv = window.visualViewport;
  const app = $('app');
  app.style.height = `${vv ? vv.height : window.innerHeight}px`;
  app.style.transform = vv && vv.offsetTop ? `translateY(${vv.offsetTop}px)` : '';
  scheduleFit();
}
if (window.visualViewport) {
  visualViewport.addEventListener('resize', layout);
  visualViewport.addEventListener('scroll', layout);
}
window.addEventListener('resize', layout);
window.addEventListener('orientationchange', () => setTimeout(layout, 300));

// In the background the page stops counting for the session size, so the Mac window gets
// its full size back. Back in the foreground: reconnect if needed and send our size again.
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    if (state.session !== null) { send('resize 0 0'); state.lastSent = ''; }
    return;
  }
  if (!state.ws) { state.retry = 0; connect(); return; }
  if (state.session !== null) sendSize(true);
  else if (state.view === 'list') send('list');
});

// ---------------------------------------------------------------------------------------------
// Start

(() => {
  const m = location.hash.match(/pair=([A-Za-z0-9-]+)/);
  if (m) {
    state.pairCode = m[1].replace(/-/g, '');
    history.replaceState(null, '', location.pathname); // the code is single-use: keep it out of history
  }
  layout();
  connect();
})();
