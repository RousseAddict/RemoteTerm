// rt remote page: pair once, list sessions, attach to one with xterm.js.
// Protocol (WebSocket /ws): text commands to the server (`auth`, `pair`, `list`, `attach`,
// `new`, `resize`, `detach`, agent actions, `time add SECS|none`, `order KEY…`), JSON text back (including
// `alert` when a Claude session needs you or is done), terminal output as binary frames,
// keyboard input as binary frames.
'use strict';

const $ = (id) => document.getElementById(id);
const store = {
  get(k) { try { return localStorage.getItem(k); } catch { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch { /* private mode: pairing lasts this visit */ } },
  del(k) { try { localStorage.removeItem(k); } catch { /* ignore */ } },
};
const isTouch = matchMedia('(pointer: coarse)').matches;
const pointerEvents = 'PointerEvent' in window; // LEGACY(ios12): iOS 13+; iOS 12 (the iPhone 5s app) has touch events only
const encoder = new TextEncoder();

// Inside the iPhone app (ios/): `window.rtApp` says what it can do, messages go to it through
// WebKit. The app notifies alerts while it runs in the background, so it gets the device token
// (to ask the Mac for alerts itself) and the sessions muted here.
const rtApp = window.rtApp || null;
function tellApp(kind, message) {
  if (!rtApp) return; // an older app logs every message: never hand it the token
  try { window.webkit.messageHandlers.rt.postMessage({ kind, message: String(message) }); } catch { /* not in the app */ }
}

const state = {
  ws: null,
  ready: false,
  token: store.get('rt.token'),
  pairCode: null,
  session: null,       // id of the session whose terminal is attached
  open: null,          // session shown in the session view (id, or 'new' while it starts)
  tab: 'agent',        // on a phone: 'agent' or 'term' (a wide screen shows both)
  attaching: false,    // an attach request is on its way
  layoutKey: '',       // what the session view last showed (to redo it only when it changes)
  agent: null,         // Agent tab: { id, file, title, version, past, more, items: Map n -> item }
  agentAsked: null,    // session whose conversation was asked for
  agentError: '',      // why the conversation can't be shown
  agentErrorSince: 0,  // Claude's state time when that was said (asked again once it changes)
  lastSent: '',        // last "rows cols" sent
  retry: 0,
  retryTimer: null,
  sessions: [],
  device: '',
  ctrl: false,
  view: null,
  skew: 0,             // Mac clock minus ours, in seconds (times in messages are the Mac's)
  banner: null,        // { id, kind } of the alert banner shown
  answeredSig: '',     // menu just answered (hidden until another one shows)
  answerNote: null,    // { id, text }: a question's answer in its own words, for the toast
  given: null,         // { key: 'id|since', list: [[question, answer]] }: for Claude's review
  peek: null,          // session id shown in the peek sheet
  sent: null,          // last message sent from the peek sheet: { id, at, busy }
  seen: new Set(),     // results already looked at (no longer sorted first)
  until: null,         // when the Mac turns remote access off (Unix time), null: no limit
  order: [],           // session keys as arranged on a device (kept by the Mac), empty: by status
  reorder: false,      // the list is in reorder mode
};
let drag = null;       // reorder mode: { li, y0, clientY, frame } while a card is moved

// ---------------------------------------------------------------------------------------------
// Terminal

let fontSize = Number(store.get('rt.font')) || (window.innerWidth < 500 ? 12 : 14);
const terminal = new Terminal({
  fontFamily: 'Menlo, ui-monospace, "SF Mono", monospace',
  fontSize,
  scrollback: 5000,
  cursorBlink: false,
  macOptionIsMeta: true,
  theme: { background: '#000000', foreground: '#e6e8ec', cursor: '#e6e8ec', selectionBackground: '#3a4a6b' },
});
const fit = new FitAddon.FitAddon();
terminal.loadAddon(fit);
terminal.open($('term'));

terminal.onData((d) => {
  if (state.ctrl && d.length === 1) {
    d = ctrlChar(d);
    setCtrl(false);
  }
  sendInput(d);
});
terminal.onBinary((d) => sendBytes(Uint8Array.from(d, (c) => c.charCodeAt(0) & 255)));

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
    return el && terminal.rows ? el.getBoundingClientRect().height / terminal.rows : 16;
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
      if (terminal.buffer.active.type === 'alternate') {
        const app = terminal.modes.applicationCursorKeysMode;
        const key = lines > 0 ? (app ? '\x1bOB' : '\x1b[B') : (app ? '\x1bOA' : '\x1b[A');
        sendInput(key.repeat(Math.min(Math.abs(lines), 10)));
      } else {
        terminal.scrollLines(lines);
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
  const br = /rtapp\//.test(ua) ? 'app' : /Edg/.test(ua) ? 'Edge' : /CriOS|Chrome/.test(ua) ? 'Chrome' : /FxiOS|Firefox/.test(ua) ? 'Firefox'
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
      if (state.session !== null) terminal.write(new Uint8Array(ev.data));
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
    state.attaching = false;
    setConn('down');
    renderTimer();
    if (document.hidden) return; // reconnect when visible again
    const delay = Math.min(1000 * 2 ** state.retry, 8000);
    state.retry++;
    if (state.until && macNow() >= state.until - 5) {
      $('off-msg').textContent = `Remote access turned off at ${clockTime(state.until)}: its time limit was reached. To use it again, on the Mac: rt remote on. Retrying…`;
      show('off');
    } else if (state.retry > 3) {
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
      tellApp('auth', state.token);
      tellApp('mute', JSON.stringify([...muted]));
      if (m.addrs) tellApp('addrs', JSON.stringify(m.addrs)); // the app tries the others when one doesn't answer (VPN)
      setConn('up');
      if (state.agent) state.agent.stale = true; // the server forgot our view: ask again
      state.agentAsked = null;
      if (state.open !== null && state.open !== 'new') show('session'); else { state.open = null; show('list'); }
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
      if ('until' in m) state.until = m.until;
      if (Array.isArray(m.order)) state.order = m.order;
      renderTimer();
      bannerStillTrue();
      pruneMuted();
      openPending();
      if (state.view === 'session') sessionChanged();
      renderList();
      renderPeek();
      updateApproval();
      updateDocTitle();
      break;
    case 'alert':
      onAlert(m);
      break;
    case 'answered':
      showToast(`Answered: ${state.answerNote && state.answerNote.id === String(m.id) ? state.answerNote.text : m.label}`);
      state.answerNote = null;
      break;
    case 'said':
      if (state.sent && state.sent.id === String(m.id)) state.sent.at = m.at;
      renderReceipt();
      break;
    case 'stopped':
      showToast('Stop sent (Esc)');
      break;
    case 'mode_changed':
      showToast('Mode switched: the chip updates in a moment');
      break;
    case 'killed':
      showToast(`Session ${m.id} ended`);
      if (String(state.open) === String(m.id)) leaveSession();
      break;
    case 'time':
      state.until = m.until;
      renderTimer();
      showToast(m.until ? `Remote access stays on until ${clockTime(m.until)}` : 'Remote access: no time limit');
      break;
    case 'attached':
      state.session = m.id;
      state.attaching = false;
      if (state.open === 'new') state.open = m.id;
      state.lastSent = '';
      terminal.reset();
      setTitle(m);
      sendSize(true);
      break;
    case 'size':
      if (m.rows > 0 && m.cols > 0 && (m.rows !== terminal.rows || m.cols !== terminal.cols)) terminal.resize(m.cols, m.rows);
      break;
    case 'exit':
      if (m.id === state.session) {
        showToast(`Session ${m.id} ended${m.code ? ` (exit ${m.code})` : ''}`);
        leaveSession();
      }
      break;
    case 'detached':
      if (m.id === state.session) {
        showToast('The session closed');
        leaveSession();
      }
      break;
    case 'error':
      showToast(m.msg || 'Error');
      renderReceipt(); // clears "Sending the photo…" if that failed
      if (state.attaching) { state.attaching = false; leaveSession(); } // the terminal couldn't be attached
      break;
    case 'agent': onAgent(m); break;
    case 'agent_items': onAgentItems(m); break;
    case 'agent_error': onAgentError(m); break;
    case 'step': onStep(m); break;
    case 'commands': onCommands(m); break;
    case 'uploaded': onUploaded(m); break;
    case 'history': onHistory(m); break;
  }
}

// ---------------------------------------------------------------------------------------------
// Views

// The session view has two panes: Agent (Claude's conversation) and Terminal. A phone shows one
// at a time (tabs), a wide screen both. The terminal is attached only while it's visible, so
// reading the Agent tab never shrinks the Mac window (smallest screen wins).
const wideScreen = matchMedia('(min-width: 900px)');
function sessionLayout() {
  const id = state.open;
  const s = id === null || id === 'new' ? null : findSession(id);
  const agent = !!(s && s.claude) || (!!state.agent && String(state.agent.id) === String(id));
  const split = agent && wideScreen.matches;
  const termShown = !agent || split || state.tab === 'term';
  return { agent, split, termShown, agentShown: agent && (split || state.tab === 'agent') };
}
const termVisible = () => state.view === 'session' && !$('view-term').hidden;

function openSession(id, tab) {
  closePeek();
  if (state.banner && String(state.banner.id) === String(id)) hideBanner(); // you're looking at it now
  if (state.open !== null && String(state.open) !== String(id)) leaveSession(true);
  state.open = id;
  const s = findSession(id);
  state.tab = tab || (s && s.claude ? 'agent' : 'term');
  show('session');
}

// Attach the terminal or detach it, and ask for the conversation, to match what is shown.
function syncSession() {
  const L = sessionLayout();
  const id = state.open;
  if (L.termShown) {
    if (!state.attaching && (state.session === null || String(state.session) !== String(id))) attachTerm(id);
  } else if (state.session !== null) {
    send('detach');
    state.session = null;
    setCtrl(false);
  }
  const a = state.agent;
  const s = findSession(id);
  const since = s && s.claude ? s.claude.since : 0;
  // Not available yet (Claude writes its transcript at the first prompt): ask again when
  // Claude's state changes.
  const retry = !state.agentError || state.agentErrorSince !== since;
  if (L.agentShown && (!a || a.stale || String(a.id) !== String(id)) && state.agentAsked !== String(id) && retry) {
    state.agentAsked = String(id);
    state.agentError = '';
    send(`agent ${id}`);
  }
}

// A new session list while the session view is open.
function sessionChanged() {
  if (state.open !== 'new' && !findSession(state.open)) {
    showToast('The session ended');
    leaveSession();
    return;
  }
  setTitle({ id: state.open });
  const L = sessionLayout();
  if (JSON.stringify(L) !== state.layoutKey) show('session');
  else {
    if (state.agentError) syncSession();
    renderAgentLive();
  }
}

function show(view) {
  if (view !== 'list' && state.reorder) setReorder(false);
  state.view = view;
  const inSession = view === 'session';
  const L = inSession ? sessionLayout() : { agent: false, split: false, termShown: false, agentShown: false };
  state.layoutKey = inSession ? JSON.stringify(L) : '';
  for (const v of ['pair', 'list', 'off']) $(`view-${v}`).hidden = v !== view;
  $('view-term').hidden = !L.termShown;
  $('view-agent').hidden = !L.agentShown;
  $('app').classList.toggle('split', L.split);
  $('tabs').hidden = !(L.agent && !L.split);
  for (const b of document.querySelectorAll('#tabs button')) b.classList.toggle('on', b.dataset.tab === (L.termShown ? 'term' : 'agent'));
  $('keys').hidden = !L.termShown;
  $('compose').hidden = !L.termShown || !$('compose-btn').classList.contains('on');
  $('back').hidden = !inSession;
  $('menu-btn').hidden = view === 'pair'; // nothing in it before pairing
  if (!inSession) {
    setTitle(null);
    terminal.blur();
  } else {
    setTitle({ id: state.open });
    syncSession();
    renderAgent();
    scheduleFit();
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
  const s = findSession(m.id);
  const c = s && s.claude;
  $('title-main').textContent = c ? 'claude' : s && s.running ? s.running : `session ${m.id}`;
  $('title-sub').textContent = `#${m.id}${c ? ' · ' + stateLabel(c) : ''}${s ? ' · ' + (c ? project(s) : s.cwd) : ''}`;
}

const SHELLS = new Set(['zsh', 'bash', 'sh', 'fish', 'dash', 'ksh', 'tcsh', 'csh', '-zsh', '-bash', '-sh', 'login']);
function age(s) {
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}`;
  return `${Math.floor(s / 86400)}d`;
}

// ---------------------------------------------------------------------------------------------
// Agents: home list, peek sheet, alerts, approval bar.
// The server sends each Claude session's state (from its hooks), the full pending request and
// the choice menu read from its screen. Answers carry the menu's signature: the server types the
// key only if that exact menu is still on screen.

const CLAUDE_LABEL = { needs: 'needs you', working: 'working', done: 'done', idle: 'ready', error: 'error' };
const NEED_LABEL = { permission: 'permission', question: 'question', plan: 'plan to approve' };
const QUIET_AFTER = 120;  // a working agent silent this long shows "quiet"
// Claude's internal mode names, as its status line words them.
const MODE_NAME = { default: 'manual mode', acceptEdits: 'accept edits', plan: 'plan mode', auto: 'auto mode', bypassPermissions: 'bypass permissions' };
const modeName = (c) => c.screen_mode || MODE_NAME[c.mode] || c.mode || '';
const QUICK = ['Continue', 'Yes, go ahead', 'Run the tests', 'Explain what you changed'];
const DANGER = /\brm\s+-[a-z]*(rf|fr)|\brm\s+-[a-z]*r[a-z]*\s+-[a-z]*f|git\s+push\b.*(--force|\s-f\b)|git\s+reset\s+--hard|git\s+clean\s+-[a-z]*f|(curl|wget)\b[^|]*\|\s*(sudo\s+)?(ba|z)?sh\b|\bdrop\s+(table|database)\b|\bmkfs|\bdd\s+if=|chmod\s+-R\s+777|\bsudo\b/i;

const nowSec = () => Date.now() / 1000 + state.skew;
const ago = (since) => age(Math.max(0, Math.round(nowSec() - since)));
const findSession = (id) => state.sessions.find((x) => String(x.id) === String(id));
const doneKey = (s) => `${s.id}:${s.claude && s.claude.since}`;
const firstLine = (t) => (t || '').split('\n').find((l) => l.trim()) || '';

function stateLabel(c) {
  if (!c) return '';
  return c.state === 'needs' ? NEED_LABEL[c.need] || 'needs you' : CLAUDE_LABEL[c.state] || c.state;
}

function isDangerous(c) {
  return !!c && c.need === 'permission' && c.tool === 'Bash' && !!c.request && DANGER.test(c.request.command || '');
}

// One line, no model call: what it does, what it asks, or what it answered.
function statusLine(s) {
  const c = s.claude;
  const r = c.request || {};
  if (c.state === 'needs') {
    if (c.need === 'question') return ((r.questions || [])[0] || {}).question || 'Claude has a question';
    if (c.need === 'plan') return 'Plan: ' + firstLine((r.plan || '').replace(/^#+\s*/gm, ''));
    if (c.tool === 'Bash' && r.command) return r.command;
    return c.activity || c.detail || 'Claude is waiting for you';
  }
  if (c.state === 'working') return c.activity || (c.detail ? `“${c.detail}”` : 'Thinking…');
  if (c.state === 'done') return c.detail || 'Finished';
  if (c.state === 'error') return c.error || 'The turn failed';
  return 'Ready for a prompt';
}

// Attention order: needs you, errors, unseen results, working, ready; plain terminals last.
function rank(s) {
  const c = s.claude;
  if (!c) return 9;
  if (c.state === 'done') return state.seen.has(doneKey(s)) ? 4 : 2;
  const rank = { needs: 0, error: 1, working: 3, idle: 5 }[c.state];
  return rank === undefined ? 6 : rank;
}
// Once arranged on a device: that order, Claude sessions still before terminals, and the sessions
// arranged since after the others, by status.
function sortedSessions() {
  const byStatus = (a, b) => rank(a) - rank(b) || (a.claude && b.claude ? a.claude.since - b.claude.since : 0) || a.id - b.id;
  if (!state.order.length) return [...state.sessions].sort(byStatus);
  const pos = (s) => {
    const i = state.order.indexOf(sessionKey(s.id, s.created));
    return i < 0 ? state.order.length : i;
  };
  return [...state.sessions].sort((a, b) => (a.claude ? 0 : 1) - (b.claude ? 0 : 1) || pos(a) - pos(b) || byStatus(a, b));
}

function timeSpan(since, prefix) {
  const span = document.createElement('span');
  span.className = 't';
  span.dataset.since = String(since);
  span.dataset.prefix = prefix || '';
  span.textContent = (prefix || '') + ago(since);
  return span;
}

// Durations tick without re-rendering (re-rendering could swallow a tap).
setInterval(() => {
  for (const el of document.querySelectorAll('[data-since]')) el.textContent = el.dataset.prefix + ago(Number(el.dataset.since));
}, 5000);

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

function project(s) {
  const c = s.claude;
  const dir = (c && c.cwd) || s.cwd || '';
  return dir.split('/').filter(Boolean).pop() || dir || '~';
}

function renderList() {
  if (state.view !== 'list' || drag) return; // a card being moved: redone when it is dropped
  const ul = $('sessions');
  ul.textContent = '';
  ul.classList.toggle('reorder', state.reorder);
  $('summary').hidden = state.reorder;
  $('arrange').hidden = !state.reorder;
  $('arrange-auto').hidden = !state.order.length;
  const agents = state.sessions.filter((s) => s.claude);
  const count = (st) => agents.filter((s) => s.claude.state === st).length;
  const parts = [];
  if (count('needs')) parts.push(`${count('needs')} need${count('needs') > 1 ? '' : 's'} you`);
  if (count('error')) parts.push(`${count('error')} error${count('error') > 1 ? 's' : ''}`);
  if (count('working')) parts.push(`${count('working')} working`);
  if (count('done')) parts.push(`${count('done')} done`);
  $('summary').textContent = agents.length ? parts.join(' · ') || `${agents.length} ready` : 'No Claude running';
  $('summary').className = count('needs') || count('error') ? 'attn' : '';
  $('empty').hidden = state.sessions.length > 0;
  let terminalsHeader = false;
  for (const s of sortedSessions()) {
    const c = s.claude;
    const li = document.createElement('li');
    const b = el('button', c ? `agent st-${c.state}` : 'session');
    if (c) {
      const top = el('div', 'a-top');
      const badge = el('span', `badge ${c.state} ${c.need || ''}`, stateLabel(c));
      if (c.state !== 'idle') badge.appendChild(timeSpan(c.since, ' · '));
      top.appendChild(badge);
      if (c.state === 'working' && s.quiet && nowSec() - s.quiet >= QUIET_AFTER) top.appendChild(timeSpan(s.quiet, 'quiet '));
      if (c.state === 'done' && c.background) top.appendChild(el('span', 'chip', `${c.background} in background`));
      top.appendChild(el('span', 'a-where', `${project(s)} · #${s.id}`));
      b.appendChild(top);
      b.appendChild(el('div', 'a-line', statusLine(s)));
      const mode = modeName(c);
      if (mode && mode !== 'manual mode') b.appendChild(el('div', 'a-meta', mode));
      // Needs you: the sheet answers fastest. Otherwise its conversation (long press: terminal).
      if (!state.reorder) {
        b.addEventListener('click', () => (c.state === 'needs' ? openPeek(s.id) : openSession(s.id, 'agent')));
        onLongPress(b, () => openSession(s.id, 'term'));
      }
    } else {
      if (!terminalsHeader) {
        terminalsHeader = true;
        ul.appendChild(el('li', 'section', 'Terminals'));
      }
      const idle = !s.running || SHELLS.has(s.running);
      const top = el('div', 'line1');
      top.appendChild(el('span', idle ? 'prog idle' : 'prog', idle ? `${s.running || 'shell'} (idle)` : s.running));
      top.appendChild(el('span', 'id', s.name === String(s.id) ? `#${s.id}` : `${s.name} · #${s.id}`));
      b.appendChild(top);
      b.appendChild(el('div', 'cwd', s.cwd));
      const meta = [];
      if (s.windows) meta.push(`${s.windows} window${s.windows > 1 ? 's' : ''}`);
      if (s.remote) meta.push(`${s.remote} remote`);
      if (!meta.length) meta.push('detached');
      meta.push(`${s.cols}×${s.rows}`);
      const metaEl = el('div', 'meta', meta.join(' · ') + ' · ');
      metaEl.appendChild(timeSpan(s.created, 'started '));
      b.appendChild(metaEl);
      if (!state.reorder) b.addEventListener('click', () => openSession(s.id, 'term'));
    }
    li.appendChild(b);
    li.dataset.key = sessionKey(s.id, s.created);
    li.dataset.group = c ? 'agent' : 'term';
    if (state.reorder) {
      b.tabIndex = -1;
      li.appendChild(grip(li));
    }
    ul.appendChild(li);
  }
}

// --- Reorder mode: a card follows its grip and passes the cards of its group (Claude sessions or
// terminals); dropping it saves the whole list on the Mac, for every device.

function grip(li) {
  const g = el('span', 'grip');
  g.setAttribute('aria-hidden', 'true');
  g.innerHTML = '<svg viewBox="0 0 24 24" width="22" height="22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 8h14M5 12h14M5 16h14"/></svg>';
  if (pointerEvents) {
    g.addEventListener('pointerdown', (e) => {
      e.preventDefault();
      g.setPointerCapture(e.pointerId);
      dragStart(li, e.clientY);
    });
    const moved = (e) => { if (drag) drag.clientY = e.clientY; };
    for (const [ev, fn] of [['pointermove', moved], ['pointerup', dragEnd], ['pointercancel', dragEnd]]) g.addEventListener(ev, fn);
  } else {
    // Not passive: preventDefault keeps the list from scrolling under the finger.
    g.addEventListener('touchstart', (e) => {
      e.preventDefault();
      dragStart(li, e.touches[0].clientY);
    }, { passive: false });
    g.addEventListener('touchmove', (e) => {
      e.preventDefault();
      if (drag) drag.clientY = e.touches[0].clientY;
    }, { passive: false });
    for (const ev of ['touchend', 'touchcancel']) g.addEventListener(ev, dragEnd);
  }
  return g;
}

function dragStart(li, clientY) {
  if (drag) return;
  const view = $('view-list');
  drag = { li, y0: clientY + view.scrollTop, clientY, frame: 0 };
  li.classList.add('dragging');
  drag.frame = requestAnimationFrame(dragFrame);
}

// Each frame: scroll when the finger rests near an edge, follow it, and swap with the neighbour
// whose middle the card passed. The neighbour moves, never the card: moving the card out of the
// page would end its touch (or pointer capture).
function dragFrame() {
  if (!drag) return;
  const view = $('view-list');
  const box = view.getBoundingClientRect();
  const edge = 56;
  if (drag.clientY < box.top + edge) view.scrollTop -= Math.ceil((box.top + edge - drag.clientY) / 6);
  else if (drag.clientY > box.bottom - edge) view.scrollTop += Math.ceil((drag.clientY - box.bottom + edge) / 6);
  const li = drag.li;
  const ul = li.parentNode;
  const same = (n) => n && n.dataset.group === li.dataset.group;
  const mid = (n) => n.offsetTop + n.offsetHeight / 2;
  const y = drag.clientY + view.scrollTop;
  for (let i = 0; i < 50; i++) {
    const top = li.offsetTop + y - drag.y0;
    const prev = li.previousElementSibling, next = li.nextElementSibling;
    const before = li.offsetTop;
    if (same(prev) && top < mid(prev)) ul.insertBefore(prev, li.nextSibling);
    else if (same(next) && top + li.offsetHeight > mid(next)) ul.insertBefore(next, li);
    else break;
    drag.y0 += li.offsetTop - before;
  }
  li.style.transform = `translateY(${y - drag.y0}px)`;
  drag.frame = requestAnimationFrame(dragFrame);
}

function dragEnd() {
  if (!drag) return;
  cancelAnimationFrame(drag.frame);
  drag.li.classList.remove('dragging');
  drag.li.style.transform = '';
  drag = null;
  const keys = [...$('sessions').querySelectorAll('li[data-key]')].map((li) => li.dataset.key);
  const shown = sortedSessions().map((s) => sessionKey(s.id, s.created));
  if (keys.join(' ') !== shown.join(' ')) {
    state.order = keys;
    send(`order ${keys.join(' ')}`);
  }
  renderList();
}

function setReorder(on) {
  if (drag) dragEnd();
  state.reorder = on;
  renderList();
}

function onLongPress(target, fn) {
  let timer = null;
  let fired = false;
  let x0 = 0, y0 = 0;
  const start = () => { fired = false; timer = setTimeout(() => { fired = true; fn(); }, 550); };
  const cancel = () => clearTimeout(timer);
  if (pointerEvents) {
    target.addEventListener('pointerdown', start);
    for (const ev of ['pointerup', 'pointerleave', 'pointercancel']) target.addEventListener(ev, cancel);
  } else {
    // A scroll that starts on the target cancels it, as pointercancel does.
    target.addEventListener('touchstart', (e) => { x0 = e.touches[0].clientX; y0 = e.touches[0].clientY; start(); }, { passive: true });
    target.addEventListener('touchmove', (e) => {
      const t = e.touches[0];
      if (Math.abs(t.clientX - x0) > 10 || Math.abs(t.clientY - y0) > 10) cancel();
    }, { passive: true });
    for (const ev of ['touchend', 'touchcancel']) target.addEventListener(ev, cancel);
  }
  target.addEventListener('click', (e) => { if (fired) { e.stopImmediatePropagation(); e.preventDefault(); } }, true);
}

// A press that acts at once; handlers call preventDefault so the focus (and the keyboard) stays
// where it is. Without pointer events a press is a touchend that didn't move: a row of buttons
// can still be scrolled sideways, and preventDefault there also cancels the click and the blur.
function onPress(target, fn) {
  if (pointerEvents) return target.addEventListener('pointerdown', fn);
  let x0 = 0, y0 = 0;
  target.addEventListener('touchstart', (e) => { x0 = e.touches[0].clientX; y0 = e.touches[0].clientY; }, { passive: true });
  target.addEventListener('touchend', (e) => {
    const t = e.changedTouches[0];
    if (Math.abs(t.clientX - x0) < 10 && Math.abs(t.clientY - y0) < 10) fn(e);
  });
}

// --- Answer buttons (peek sheet and the approval bar in the terminal view)

// `textBox`: where you type your own answer to a question (the reply box next to the menu).
function renderMenu(box, s, textBox) {
  const c = s.claude;
  const m = c && c.state === 'needs' ? c.menu : null;
  const sig = m && m.sig !== state.answeredSig ? m.sig : '';
  if (box.dataset.sig === sig) return !!sig;
  box.dataset.sig = sig;
  box.textContent = '';
  box.submit = null;
  box.picked = null;
  if (!sig) return false;
  const q = questionOf(c, m);
  if (q) {
    renderChoices(box, s, m, q, textBox);
    return true;
  }
  const danger = isDangerous(c);
  for (const [key, label] of [...m.options, ['esc', 'Esc']]) {
    const btn = el('button', key === '1' ? 'yes' : key === 'esc' ? 'esc' : '', key === 'esc' ? 'Esc' : `${key} · ${label}`);
    const risky = danger && key !== 'esc' && /^yes/i.test(label);
    onPress(btn, (e) => {
      e.preventDefault();
      if (risky && btn.dataset.armed !== '1') {
        btn.dataset.armed = '1';
        btn.textContent = 'Tap again to allow it';
        btn.classList.add('armed');
        setTimeout(() => { if (btn.isConnected) { btn.dataset.armed = ''; btn.classList.remove('armed'); btn.textContent = `${key} · ${label}`; } }, 4000);
        return;
      }
      send(`answer ${s.id} ${m.sig} ${key}`);
      answered(m.sig);
    });
    box.appendChild(btn);
  }
  return true;
}

function answered(sig) {
  state.answeredSig = sig; // hidden until the screen shows another menu
  resetDirect();
  renderPeek();
  updateApproval();
  renderAgentLive();
}

// The question (AskUserQuestion) whose options are the menu on screen. Claude asks them one
// after the other; its review ("Submit answers / Cancel") is an ordinary menu.
function questionOf(c, m) {
  if (c.need !== 'question') return null;
  const labels = m.options.map((o) => o[1]);
  const qs = (c.request && c.request.questions) || [];
  for (let i = 0; i < qs.length; i++) {
    const opts = qs[i].options || [];
    if (opts.length && opts.every((o) => labels.some((l) => l.indexOf(optLabel(o)) === 0))) return { q: qs[i], n: i + 1, of: qs.length };
  }
  return (m.boxes || []).length ? { q: null, n: 0, of: qs.length } : null;
}
const optLabel = (o) => String(o && o.label !== undefined ? o.label : o);

// A question's options: a tap picks (ticks, for a multi-select question), Send answers, as on
// the Mac. Picks are kept per menu across redraws. Your own words come from the reply box.
const picks = new Map();
function renderChoices(box, s, m, info, textBox) {
  const pickKey = `${s.id}|${m.sig}`;
  const boxes = m.boxes || [];
  if (!picks.has(pickKey)) {
    if (picks.size > 30) picks.clear(); // menus answered on the Mac
    picks.set(pickKey, (m.ticked || []).slice());
  }
  const picked = () => picks.get(pickKey) || [];
  const setPicked = (keys) => picks.set(pickKey, keys);
  const multi = boxes.length > 0;
  const buttons = [];
  for (const [key, label] of m.options) {
    if (key === m.free && !textBox) continue; // in the terminal view, type it in the terminal
    const ro = info.q && (info.q.options || []).find((o) => label.indexOf(optLabel(o)) === 0);
    const boxed = boxes.indexOf(key) >= 0;
    const b = el('button', `choice${boxed ? ' box' : ''}`);
    b.appendChild(el('span', 'mark'));
    const t = el('span', 'txt');
    t.appendChild(el('span', 'name', key === m.free ? 'My own answer…' : ro ? optLabel(ro) : label));
    const desc = key === m.free ? 'Type it in the box below' : ro && ro.description;
    if (desc) t.appendChild(el('span', 'desc', desc));
    b.appendChild(t);
    onPress(b, (e) => {
      e.preventDefault();
      const was = picked();
      if (boxed) setPicked(was.indexOf(key) >= 0 ? was.filter((k) => k !== key) : was.filter((k) => boxes.indexOf(k) >= 0).concat(key));
      else setPicked([key]);
      paint();
      if (key === m.free && picked().indexOf(key) >= 0) textBox.focus();
    });
    buttons.push([key, b]);
    box.appendChild(b);
  }
  const go = el('button', 'yes send', 'Send');
  onPress(go, (e) => { e.preventDefault(); submit(false); });
  const esc = el('button', 'esc', 'Esc');
  onPress(esc, (e) => {
    e.preventDefault();
    send(`answer ${s.id} ${m.sig} esc`);
    picks.delete(pickKey);
    answered(m.sig);
  });
  box.appendChild(go);
  box.appendChild(esc);

  function paint() {
    const p = picked();
    for (const [key, b] of buttons) b.classList.toggle('on', p.indexOf(key) >= 0);
    go.disabled = !p.length;
    if (typeof syncSendButton === 'function') syncSendButton();
  }
  // From Send here, or from the reply box's send button (`fromBox`): words typed there answer
  // as "Type something". Says whether it answered (or explained why not).
  function submit(fromBox) {
    const text = textBox ? textBox.value.replace(/\s+/g, ' ').trim() : '';
    let keys = picked();
    if (fromBox && text) {
      if (!m.free) { showToast('Pick one of the choices, or answer in the terminal'); return true; }
      keys = multi && keys.every((k) => boxes.indexOf(k) >= 0) ? keys.filter((k) => k !== m.free).concat(m.free) : [m.free];
    }
    if (!keys.length) {
      if (fromBox) return false;
      showToast(multi ? 'Tick at least one choice' : 'Pick a choice first');
      return true;
    }
    const own = m.free && keys.indexOf(m.free) >= 0;
    if (own && !text) {
      showToast('Type your answer in the box below, then Send');
      textBox.focus();
      return true;
    }
    send(`answer ${s.id} ${m.sig} ${keys.join(',')}${own ? ` ${text}` : ''}`);
    const names = new Map(buttons.map(([k, b]) => [k, b.querySelector('.name').textContent]));
    state.answerNote = { id: String(s.id), text: keys.map((k) => (k === m.free ? `“${text}”` : names.get(k) || k)).join(', ') };
    const given = `${s.id}|${s.claude.since}`;
    if (!state.given || state.given.key !== given) state.given = { key: given, list: [] };
    state.given.list.push([info.q ? info.q.question : '', state.answerNote.text]);
    if (own) {
      textBox.value = '';
      textBox.dispatchEvent(new Event('input'));
    }
    picks.delete(pickKey);
    answered(m.sig);
    return true;
  }
  box.submit = submit;
  box.picked = () => picked().length > 0;
  paint();
}

function updateApproval() {
  // On a wide screen the Agent pane shows the request: no second copy under the terminal.
  const s = termVisible() && !$('app').classList.contains('split') ? findSession(state.session) : null;
  const c = s && s.claude;
  const box = $('approve-options');
  const shown = !!s && renderMenu(box, s);
  if (shown) $('approve-what').textContent = c.tool === 'Bash' && c.request ? c.request.command : c.activity || c.detail || 'Claude is waiting for your answer';
  if ($('approve').hidden === shown) {
    $('approve').hidden = !shown;
    scheduleFit();
  }
}

// --- Peek sheet: answer and talk to an agent without opening its terminal

function openPeek(id) {
  if (state.banner && String(state.banner.id) === String(id)) hideBanner();
  state.peek = String(id);
  state.sent = null;
  $('peek-text').value = '';
  $('peek').hidden = false;
  renderPeek();
}
function closePeek() {
  state.peek = null;
  $('peek').hidden = true;
}

function diffBlock(oldText, newText) {
  const pre = el('pre', 'diff');
  const add = (text, cls, mark) => {
    const lines = (text || '').split('\n');
    for (const line of lines.slice(0, 80)) pre.appendChild(el('span', cls, `${mark} ${line}\n`));
    if (lines.length > 80) pre.appendChild(el('span', 'more', `  … ${lines.length - 80} more lines\n`));
  };
  add(oldText, 'del', '−');
  add(newText, 'add', '+');
  return pre;
}

function relPath(c, path) {
  const base = (c.cwd || '').replace(/\/$/, '');
  return path && base && path.startsWith(base + '/') ? path.slice(base.length + 1) : path || '';
}

function renderRequest(box, s) {
  const c = s.claude;
  const r = c.request || {};
  const p = (text, cls) => box.appendChild(el('p', cls || '', text));
  const code = (text) => box.appendChild(el('pre', 'code', text));
  if (c.need === 'question') {
    const info = c.menu && c.menu.sig !== state.answeredSig ? questionOf(c, c.menu) : null;
    if (info && info.q) {
      if (info.of > 1) p(`Question ${info.n} of ${info.of}`, 'muted');
      p(info.q.question || '', 'q');
      if (info.q.multiSelect) p('Tick all that apply, then Send.', 'muted');
      return;
    }
    // Claude's review of several answers: what this device answered, if it did.
    if (c.menu && c.menu.options.some((o) => o[1] === 'Submit answers')) {
      p('Review your answers', 'q');
      const given = state.given && state.given.key === `${s.id}|${c.since}` ? state.given.list : [];
      for (const [q, a] of given) p(q ? `${q} → ${a}` : `→ ${a}`, 'opt');
      p('Send them to Claude?', 'muted');
      return;
    }
    for (const q of r.questions || []) {
      p(q.question || '', 'q');
      for (const o of q.options || []) p(`• ${o.label || o}${o.description ? ' — ' + o.description : ''}`, 'opt');
    }
    return;
  }
  if (c.need === 'plan') {
    p('Claude proposes this plan:');
    code(r.plan || '(plan not available)');
    return;
  }
  switch (c.tool) {
    case 'Bash':
      p('Claude wants to run:');
      code(r.command || '');
      if (r.description) p(r.description, 'muted');
      break;
    case 'Edit':
      p(`Edit ${relPath(c, r.file_path)}`);
      box.appendChild(diffBlock(r.old_string, r.new_string));
      break;
    case 'MultiEdit':
      p(`Edit ${relPath(c, r.file_path)} (${(r.edits || []).length} changes)`);
      for (const e of (r.edits || []).slice(0, 5)) box.appendChild(diffBlock(e.old_string, e.new_string));
      break;
    case 'Write':
      p(`Write ${relPath(c, r.file_path)}`);
      code((r.content || '').split('\n').slice(0, 40).join('\n'));
      break;
    case 'WebFetch':
      p('Claude wants to fetch:');
      code(r.url || '');
      break;
    default:
      p(c.activity || c.tool || 'Claude is waiting for your answer');
      if (c.request) code(JSON.stringify(c.request, null, 2).slice(0, 4000));
  }
  if (isDangerous(c)) box.appendChild(el('p', 'risk', '⚠ This can delete or overwrite things: allowing needs a second tap'));
}

function renderPeek() {
  if (!state.peek) return;
  const s = findSession(state.peek);
  if (!s || !s.claude) {
    if (s) { closePeek(); return; }
    $('peek-body').textContent = 'This session has ended.';
    $('peek-menu').textContent = '';
    return;
  }
  const c = s.claude;
  if (c.state === 'done') state.seen.add(doneKey(s));
  $('peek-where').textContent = `${project(s)} · #${s.id}`;
  const badge = $('peek-state');
  badge.className = `badge ${c.state} ${c.need || ''}`;
  badge.textContent = stateLabel(c);
  if (c.state !== 'idle') badge.appendChild(timeSpan(c.since, ' · '));
  const body = $('peek-body');
  body.textContent = '';
  if (c.state === 'needs') renderRequest(body, s);
  else if (c.state === 'working') {
    body.appendChild(el('p', '', c.activity ? `Now: ${c.activity}` : 'Thinking…'));
    if (s.quiet && nowSec() - s.quiet >= QUIET_AFTER) body.appendChild(el('p', 'risk', `No output for ${ago(s.quiet)}: it may be stuck. Open the terminal to check.`));
    if (c.detail) body.appendChild(el('p', 'muted', `You asked: ${c.detail}`));
  } else if (c.state === 'done') {
    body.appendChild(el('p', 'reply', c.detail || 'Finished.'));
    if (c.background) body.appendChild(el('p', 'muted', `${c.background} background task(s) still running.`));
  } else if (c.state === 'error') {
    body.appendChild(el('p', 'risk', `The turn failed: ${c.error || 'API error'}`));
  } else body.appendChild(el('p', 'muted', 'Claude is ready for a prompt.'));
  renderMenu($('peek-menu'), s, $('peek-text'));
  $('peek-stop').hidden = !(c.state === 'working' || c.state === 'needs');
  $('peek-mode').textContent = modeName(c) || 'mode';
  renderReceipt();
}

// Quick replies, in the peek sheet and the Agent tab (`target()` gives the session).
function renderQuick() {
  renderQuickInto($('peek-quick'), $('peek-text'), () => state.peek);
  renderQuickInto($('agent-quick'), $('agent-text'), () => state.open);
}
function renderQuickInto(box, textarea, target) {
  box.textContent = '';
  let custom = [];
  try { custom = JSON.parse(store.get('rt.quick') || '[]'); } catch { custom = []; }
  for (const text of [...QUICK, ...custom]) {
    const chip = el('button', 'chip', text);
    chip.addEventListener('click', () => sayTo(target(), text));
    if (custom.includes(text)) onLongPress(chip, () => {
      if (!confirm(`Remove the quick reply “${text}”?`)) return;
      store.set('rt.quick', JSON.stringify(custom.filter((t) => t !== text)));
      renderQuick();
    });
    box.appendChild(chip);
  }
  const add = el('button', 'chip add', '＋');
  add.setAttribute('aria-label', 'Save the text as a quick reply');
  add.addEventListener('click', () => {
    const text = textarea.value.trim();
    if (!text) return showToast('Type a reply first, then ＋ saves it');
    if (!custom.includes(text)) store.set('rt.quick', JSON.stringify([...custom, text]));
    renderQuick();
  });
  box.appendChild(add);
}

// Type a message into Claude's session as the user (the server pastes it, then presses Enter).
function sayTo(id, text) {
  if (id === null || id === undefined || !text.trim()) return;
  const s = findSession(id);
  state.sent = { id: String(id), at: 0, busy: !!(s && s.claude && s.claude.state === 'working') };
  send(`say ${id} ${text}`);
  renderReceipt();
}

// "Sending… / Sent · … / ✓ Claude received it", in the peek sheet and the Agent tab.
function renderReceipt() {
  const targets = [['peek-receipt', state.peek], ['agent-receipt', state.view === 'session' ? state.open : null]];
  for (const [box, id] of targets) {
    const r = $(box);
    const sent = state.sent;
    const s = id === null ? null : findSession(id);
    if (!sent || !s || sent.id !== String(s.id)) { r.textContent = ''; continue; }
    const c = s.claude || {};
    if (sent.at && c.turn >= sent.at) r.textContent = '✓ Claude received it';
    else if (sent.at) r.textContent = sent.busy ? 'Sent · Claude will read it after the current step' : 'Sent · waiting for Claude…';
    else r.textContent = 'Sending…';
  }
}

function confirmMode(id) {
  if (confirm("Switch Claude's permission mode (like Shift+Tab on the Mac)?")) send(`mode ${id}`);
}

$('peek-send').addEventListener('click', () => {
  const t = $('peek-text');
  const box = $('peek-menu');
  if (box.submit && box.submit(true)) return; // a question is open: this answers it
  if (!t.value.trim()) return;
  sayTo(state.peek, t.value);
  t.value = '';
});
$('peek-stop').addEventListener('click', () => { if (state.peek) send(`stop ${state.peek}`); });
$('peek-mode').addEventListener('click', () => { if (state.peek) confirmMode(state.peek); });
$('peek-open').addEventListener('click', () => { const id = state.peek; closePeek(); openSession(Number(id), 'agent'); });
$('peek-close').addEventListener('click', closePeek);
$('peek-backdrop').addEventListener('click', closePeek);
renderQuick();

// --- Alerts: the Mac decides when (src/alerts.rs: needs you, error, done after a long turn, not
// while someone types on the Mac); the page shows them unless you're looking at that session or
// muted it here. In the background the page is asleep: the iPhone app notifies instead.

const sessionKey = (id, created) => `${id}@${created}`; // session numbers are reused
const muted = new Set((() => { try { return JSON.parse(store.get('rt.mute')) || []; } catch { return []; } })());
const isMuted = (s) => muted.has(sessionKey(s.id, s.created));
function setMuted(s, on) {
  const key = sessionKey(s.id, s.created);
  if (on) muted.add(key); else muted.delete(key);
  saveMuted();
}
function saveMuted() {
  store.set('rt.mute', JSON.stringify([...muted]));
  tellApp('mute', JSON.stringify([...muted]));
}
// Forget sessions that ended (only from a list that has sessions: an empty one may be a restart).
function pruneMuted() {
  if (!state.sessions.length) return;
  const live = new Set(state.sessions.map((s) => sessionKey(s.id, s.created)));
  const before = muted.size;
  for (const k of [...muted]) if (!live.has(k)) muted.delete(k);
  if (muted.size !== before) saveMuted();
}

function onAlert(a) {
  if (document.hidden || muted.has(sessionKey(a.session, a.created))) return;
  const id = String(a.session);
  const watching = (state.view === 'session' && String(state.open) === id && !(state.agent && state.agent.past)) || String(state.peek) === id;
  if (watching) return;
  beep(a.kind === 'done' ? 'done' : 'needs');
  showBanner(a);
}

// A banner goes away once its session moved on (answered at the Mac, new turn…).
function bannerStillTrue() {
  const b = state.banner;
  if (!b) return;
  const s = findSession(b.id);
  if (!s || !s.claude || s.claude.state !== b.kind) hideBanner();
}

// The app opens the session of a tapped notification (the page may still be loading).
let pendingOpen = null;
window.rtOpen = (id) => { pendingOpen = String(id); openPending(); };
function openPending() {
  if (pendingOpen === null || !state.ready || !findSession(pendingOpen)) return;
  const id = pendingOpen;
  pendingOpen = null;
  if (state.view !== 'session' || String(state.open) !== id) openPeek(id);
}

let bannerTimer = null;
function showBanner(a) {
  $('banner-title').textContent = a.title;
  $('banner-text').textContent = a.body;
  $('banner').className = a.kind;
  $('banner').hidden = false;
  state.banner = { id: a.session, kind: a.kind };
  clearTimeout(bannerTimer);
  if (a.kind === 'done') bannerTimer = setTimeout(hideBanner, 10000);
}
function hideBanner() {
  $('banner').hidden = true;
  state.banner = null;
}
$('banner').addEventListener('click', () => {
  const b = state.banner;
  hideBanner();
  if (b) openPeek(b.id);
});

// --- Remote access time limit: a banner when it's about to end, controls in the ⋯ menu

const TIMER_WARN = 10 * 60; // banner when less than this is left (seconds)
function macNow() { return Date.now() / 1000 + state.skew; }
// Mac time `t` for people: the time today, "tomorrow" and the time, else with the date (and the
// year when it's more than half a year away), as `rt remote on --for 250h` can set.
function clockTime(t) {
  const d = new Date((t - state.skew) * 1000);
  const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  const now = new Date();
  const midnight = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((midnight(d) - midnight(now)) / 86400000);
  if (days === 0) return time;
  if (days === 1) return `tomorrow ${time}`;
  const date = { weekday: 'short', month: 'short', day: 'numeric' };
  if (Math.abs(days) > 183) date.year = 'numeric';
  return `${d.toLocaleDateString([], date)}, ${time}`;
}
function timeLeft(secs) {
  if (secs < 60) return `${Math.max(0, Math.round(secs))} s`;
  const mins = Math.ceil(secs / 60);
  if (mins < 60) return `${mins} min`;
  if (mins < 24 * 60) {
    const h = Math.floor(mins / 60);
    const m = mins % 60;
    return m ? `${h} h ${m} min` : `${h} h`;
  }
  const hours = Math.round(mins / 60);
  const d = Math.floor(hours / 24);
  const h = hours % 24;
  return h ? `${d} d ${h} h` : `${d} d`;
}
function renderTimer() {
  const u = state.until;
  const rest = u ? u - macNow() : Infinity;
  $('menu-time').textContent = u ? `until ${clockTime(u)} (${timeLeft(rest)} left)` : 'no time limit';
  for (const b of document.querySelectorAll('#menu .timer-add, #menu .timer-none')) b.hidden = !u;
  $('menu-limit').hidden = !!u;
  const show = state.ready && !!u && rest <= TIMER_WARN;
  $('timer').hidden = !show;
  if (show) {
    $('timer-left').textContent = `Remote access ends in ${timeLeft(rest)}`;
    $('timer-at').textContent = `at ${clockTime(u)}`;
    $('timer').classList.toggle('soon', rest <= 120);
  }
}
setInterval(renderTimer, 5000);
for (const b of document.querySelectorAll('.timer-add')) b.addEventListener('click', () => send('time add 3600'));
for (const b of document.querySelectorAll('.timer-none')) {
  b.addEventListener('click', () => {
    if (confirm('Keep remote access on with no time limit?\n\nIt stays on until you run rt remote off on the Mac (or set a limit again in this menu), and the Mac won\'t go to sleep by itself meanwhile.')) send('time none');
  });
}
$('menu-limit').addEventListener('click', () => send('time add 3600'));

function updateDocTitle() {
  const n = state.sessions.filter((s) => s.claude && (s.claude.state === 'needs' || s.claude.state === 'error')).length;
  document.title = n ? `(${n}) rt` : 'rt';
}

// Sounds: iOS only lets a page play audio after a tap, so the context is created on the first one.
let audio = null;
document.addEventListener(pointerEvents ? 'pointerdown' : 'touchend', () => {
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

// Attach the terminal of session `id` ('new' starts one). The size is measured once the
// terminal pane is laid out.
function attachTerm(id) {
  state.attaching = true;
  requestAnimationFrame(() => {
    const m = measure() || { rows: 24, cols: 80 };
    send(id === 'new' ? `new ${m.rows} ${m.cols}` : `attach ${id} ${m.rows} ${m.cols}`);
  });
}

// Close the session view (`stay`: another session is about to open).
function leaveSession(stay) {
  if (state.session !== null) send('detach');
  if (state.agent || state.agentAsked) send('agent_close');
  state.session = null;
  state.open = null;
  state.attaching = false;
  state.agent = null;
  state.agentAsked = null;
  closeStep();
  setCtrl(false);
  if (!stay) show(state.ready ? 'list' : 'off');
}

function pairMessage(text, bad) {
  const el = $('pair-msg');
  el.textContent = text;
  el.classList.toggle('bad', !!bad);
}

let toastTimer = null;
function showToast(text) {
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
  // A press + preventDefault: the terminal keeps focus (and the keyboard stays up).
  onPress(b, (e) => {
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
  return (terminal.modes.applicationCursorKeysMode ? '\x1bO' : '\x1b[') + letter;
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
const directInput = $('direct');
let directSent = '';

function resetDirect() {
  directInput.value = '';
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

directInput.addEventListener('input', () => {
  const value = directInput.value;
  const nl = value.indexOf('\n');
  if (nl < 0) return syncDirect(value);
  syncDirect(value.slice(0, nl)); // a dictated or pasted newline submits the line
  sendInput('\r');
  resetDirect();
});

directInput.addEventListener('keydown', (e) => {
  if (e.isComposing) return;
  const arrows = { ArrowUp: 'A', ArrowDown: 'B', ArrowRight: 'C', ArrowLeft: 'D' };
  let seq = null;
  if (arrows[e.key]) seq = arrow(arrows[e.key]);
  else if (e.key === 'Escape') seq = '\x1b';
  else if (e.key === 'Tab') seq = e.shiftKey ? '\x1b[Z' : '\t';
  else if (e.ctrlKey && e.key.length === 1) seq = ctrlChar(e.key);
  else if (e.key === 'Enter') { syncDirect(directInput.value); seq = '\r'; }
  else if (e.key === 'Backspace' && directInput.value === '') seq = '\x7f'; // nothing left in the field
  if (seq === null) return;
  e.preventDefault();
  sendInput(seq);
  resetDirect();
});

const typingField = () => (isTouch ? directInput : terminal.textarea);

// The keyboard button shows whether the keyboard is up. A browser only knows the focus; the iPhone
// app (ios/) says when the keyboard really shows or hides (window.rtKeyboard), because a field can
// keep the focus with the keyboard gone: after an app switch or a dialog, or when iOS refused a
// focus() that no tap asked for.
let nativeKeyboard = null; // true/false from the app, null in a browser
const typingFocused = () => document.activeElement === directInput || document.activeElement === terminal.textarea;
const keyboardUp = () => typingFocused() && nativeKeyboard !== false;
function syncKbdButton() {
  const on = keyboardUp();
  $('kbd').classList.toggle('on', on);
  $('kbd').setAttribute('aria-pressed', String(on));
}
window.rtKeyboard = (shown) => {
  nativeKeyboard = !!shown;
  syncKbdButton();
  layout(); // the app has just resized the page
};

onPress($('kbd'), (e) => {
  e.preventDefault();
  const el = typingField();
  if (!el) return;
  if (keyboardUp()) { document.activeElement.blur(); return; }
  if (document.activeElement === el) el.blur(); // focused but no keyboard: a fresh focus brings it up
  resetDirect();
  el.focus();
});
for (const el of [directInput, terminal.textarea]) {
  if (!el) continue;
  el.addEventListener('focus', syncKbdButton);
  el.addEventListener('blur', syncKbdButton);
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
    if (text.includes('\n')) sendInput(terminal.modes.bracketedPasteMode ? `\x1b[200~${text}\x1b[201~` : text.replace(/\n/g, '\r'));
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
function syncMenu() {
  const inSession = state.view === 'session';
  const s = inSession ? findSession(state.open) : null;
  const shown = {
    main: !inSession, session: !!s, term: inSession && !$('view-term').hidden, claude: !!(s && s.claude), files: !!(s && rtApp && rtApp.files),
    reorder: !inSession && state.sessions.length > 1 && !state.reorder,
  };
  for (const el of $('menu').querySelectorAll('[data-in]')) el.hidden = !shown[el.dataset.in];
  if (!state.ready) $('menu-remote').hidden = true; // nothing to change while not connected
  if (s && s.claude) $('menu-notify').setAttribute('aria-checked', String(!isMuted(s)));
}
$('menu-btn').addEventListener('click', (e) => {
  e.stopPropagation();
  if ($('menu').hidden) syncMenu();
  $('menu').hidden = !$('menu').hidden;
});
// Ends this session only (its shell and what runs in it), after a confirmation.
$('menu-kill').addEventListener('click', () => {
  const s = findSession(state.open);
  closeMenu();
  if (!s) return;
  const busy = s.claude && (s.claude.state === 'working' || s.claude.state === 'needs');
  const what = busy ? 'Claude is working in it: it stops now, with the terminal.' : 'Its terminal closes and whatever runs in it stops.';
  const label = s.claude ? `claude · ${project(s)}` : s.running ? `${s.running} · ${s.cwd}` : s.cwd;
  if (!confirm(`End session #${s.id} (${label})? ${what}`)) return;
  send(`kill ${s.id} ${s.created}`);
});
$('menu-reorder').addEventListener('click', () => {
  closeMenu();
  setReorder(true);
});
$('arrange-done').addEventListener('click', () => setReorder(false));
$('arrange-auto').addEventListener('click', () => {
  state.order = [];
  send('order');
  renderList();
  showToast('Sorted by status again: what needs you comes first.');
});
// The session's folder, in the iPhone app's own file browser (it asks the Mac with its token).
$('menu-files').addEventListener('click', () => {
  const s = findSession(state.open);
  closeMenu();
  if (s) tellApp('files', sessionKey(s.id, s.created));
});
$('menu-notify').addEventListener('click', () => {
  const s = findSession(state.open);
  if (!s) return;
  setMuted(s, !isMuted(s));
  syncMenu();
});
document.addEventListener('click', (e) => { if (!$('menu').contains(e.target) && e.target !== $('menu-btn')) closeMenu(); });

function setFont(size) {
  fontSize = Math.max(8, Math.min(22, size));
  store.set('rt.font', String(fontSize));
  terminal.options.fontSize = fontSize;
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

$('back').addEventListener('click', () => leaveSession());
$('new').addEventListener('click', () => openSession('new', 'term'));
for (const b of document.querySelectorAll('#tabs button')) {
  b.addEventListener('click', () => { state.tab = b.dataset.tab; show('session'); });
}
const onWide = () => { if (state.view === 'session') show('session'); };
if (wideScreen.addEventListener) wideScreen.addEventListener('change', onWide); else wideScreen.addListener(onWide);
$('retry').addEventListener('click', () => { state.retry = 0; connect(); });
// In the app, the pairing QR code is scanned right here (the Camera app would open Safari).
if (rtApp && rtApp.scan) {
  $('pair-help').innerHTML = 'On the Mac, run <code>rt remote pair</code>, then scan the QR code it shows, or type its code:';
  $('pair-scan').hidden = false;
  $('pair-scan').addEventListener('click', () => tellApp('scan', ''));
}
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

// A pairing link (`#pair=CODE`, from the QR code), when the page loads or is already open.
function pairFromLink() {
  const m = location.hash.match(/pair=([A-Za-z0-9-]+)/);
  if (!m) return false;
  state.pairCode = m[1].replace(/-/g, '');
  history.replaceState(null, '', location.pathname); // the code is single-use: keep it out of history
  return true;
}
window.addEventListener('hashchange', () => {
  if (!pairFromLink()) return;
  if (state.ws) { const ws = state.ws; state.ws = null; ws.close(); } // pair on a fresh connection
  state.retry = 0;
  connect();
});

(() => {
  pairFromLink();
  layout();
  connect();
})();
