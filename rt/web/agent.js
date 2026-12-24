// rt remote page, Agent tab: a Claude session's conversation as a timeline, with the details of
// each step on tap, Claude's pending question inline, and a composer.
// The server reads Claude Code's transcript and sends normalised items (rt/src/transcript.rs):
//   you {text, queued} · claude {text} · tool {id, name, what, st, add, del, approved, note, end, ms}
//   cmd {name, out} · note {text} · turn {ms} · recap {text} · error {text}
// Messages: `agent` (everything), `agent_items` (new or changed items), `agent_error`, `step`,
// `commands` (the session's skills, for the slash-command picker), `uploaded` (a photo saved on
// the Mac: its path goes into the reply box), `history` (the project's conversations).
// Loaded after app.js, whose helpers it uses ($, el, send, state, findSession…).
'use strict';

// Runs of these are folded into one row ("Read 3 files").
const FOLDED = { Read: ['file', 'files'], Grep: ['search', 'searches'], Glob: ['file search', 'file searches'], LS: ['folder', 'folders'] };
const STATUS_MARK = { ok: '✓', error: '✗', stopped: '⊘', running: '' };
const STATUS_WORD = { ok: 'done', error: 'failed', stopped: 'stopped or refused', running: 'running' };
const openGroups = new Set(); // folded runs opened by the user (key: first item's n)
let drawQueued = false;
// Rows already built, kept while their item is unchanged: a redraw comes with every update while
// Claude works, and rebuilding the whole timeline took 20–100 ms on an A7. Key: the item's n, or
// "f" + n for a folded run; sig: the item's JSON (plus the run's open state).
let rows = new Map();
let rowsFor = '';               // conversation the rows belong to
const itemSigs = new WeakMap(); // item -> its JSON, computed once per item object
const sigOf = (it) => {
  let sig = itemSigs.get(it);
  if (sig === undefined) { sig = JSON.stringify(it); itemSigs.set(it, sig); }
  return sig;
};
let stepFor = null;           // tool id whose details are shown

// ---------------------------------------------------------------------------------------------
// Messages

function onAgent(m) {
  if (String(m.id) !== String(state.open)) return; // an answer for a session we left
  const old = state.agent;
  const same = old && !old.stale && old.file === m.file && String(old.id) === String(m.id);
  const scroller = $('agent-scroll');
  const fromBottom = scroller.scrollHeight - scroller.scrollTop;
  state.agent = { id: String(m.id), file: m.file, title: m.title, version: m.version, past: m.past, more: m.more, items: new Map() };
  for (const it of m.items || []) state.agent.items.set(it.n, it);
  state.agentAsked = null;
  state.agentError = '';
  if (!same) openGroups.clear();
  if (state.view !== 'session') return;
  if (JSON.stringify(sessionLayout()) !== state.layoutKey) show('session');
  drawAgent(same ? { fromBottom } : { bottom: true });
}

function onAgentItems(m) {
  const a = state.agent;
  if (!a || a.id !== String(m.id) || a.file !== m.file) return;
  a.title = m.title;
  a.version = m.version;
  for (const it of m.items || []) a.items.set(it.n, it);
  renderAgent();
  if (stepFor && (m.items || []).some((it) => it.id === stepFor)) send(`step ${stepFor}`); // its result came
}

function onAgentError(m) {
  if (String(m.id) !== String(state.open)) return;
  const s = findSession(m.id);
  state.agentAsked = null;
  state.agentError = m.msg || 'The conversation is not available.';
  state.agentErrorSince = s && s.claude ? s.claude.since : 0;
  renderAgent();
}

// ---------------------------------------------------------------------------------------------
// Timeline

function renderAgent() {
  if (drawQueued) return;
  drawQueued = true;
  requestAnimationFrame(() => { drawQueued = false; drawAgent(); });
}

// Redraw the timeline. Keeps the reader's place: follows the bottom when they're at the bottom,
// otherwise stays put (or keeps the distance from the bottom when earlier items were loaded).
function drawAgent(opts = {}) {
  if ($('view-agent').hidden) return;
  const a = state.agent && state.agent.id === String(state.open) ? state.agent : null;
  const scroller = $('agent-scroll');
  const atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 60;
  const box = $('agent-items');
  const before = Number(box.dataset.count || 0);
  const conversation = a ? `${a.id}|${a.file}|${a.past ? 1 : 0}` : '';
  if (conversation !== rowsFor) { rows = new Map(); rowsFor = conversation; box.textContent = ''; }
  $('agent-title').textContent = a ? `${a.past ? 'Past conversation · ' : ''}${a.title || 'Conversation'}` : '';
  $('agent-history').hidden = !a;
  $('agent-more').hidden = !(a && a.more);
  let count = 0;
  const items = a ? [...a.items.values()].sort((x, y) => x.n - y.n) : [];
  if (!items.length) {
    rows = new Map();
    box.textContent = '';
    box.appendChild(el('p', 'agent-empty', !a ? state.agentError || 'Loading the conversation…' : 'Nothing yet: send Claude a prompt below.'));
  } else {
    count = items.length;
    const next = new Map();
    const nodes = [];
    const use = (key, sig, make) => {
      const old = rows.get(key);
      const node = old && old.sig === sig ? old.node : make();
      next.set(key, { sig, node });
      nodes.push(node);
    };
    for (let i = 0; i < items.length; i++) {
      const it = items[i];
      if (foldable(it)) {
        let j = i;
        while (j + 1 < items.length && foldable(items[j + 1])) j++;
        if (j > i) {
          const run = items.slice(i, j + 1);
          use(`f${it.n}`, `${openGroups.has(it.n) ? 1 : 0}${run.map(sigOf).join('\n')}`, () => foldedRun(run));
          i = j;
          continue;
        }
      }
      use(it.n, sigOf(it), () => itemEl(it));
    }
    rows = next;
    placeRows(box, nodes);
  }
  box.dataset.count = String(count);
  renderAgentLive();
  if (opts.bottom || (atBottom && !opts.fromBottom)) {
    scroller.scrollTop = scroller.scrollHeight;
    $('agent-new').hidden = true;
  } else if (opts.fromBottom) {
    scroller.scrollTop = scroller.scrollHeight - opts.fromBottom;
  } else if (count > before) {
    $('agent-new').hidden = false;
  }
}

// Put `nodes` in `box` in this order, moving only what isn't already in place.
function placeRows(box, nodes) {
  nodes.forEach((node, i) => {
    const at = box.childNodes[i];
    if (at !== node) box.insertBefore(node, at || null);
  });
  while (box.childNodes.length > nodes.length) box.removeChild(box.lastChild);
}

const foldable = (it) => it.k === 'tool' && FOLDED[it.name] && it.st === 'ok';

function foldedRun(items) {
  const key = items[0].n;
  const wrap = el('div', 'fold');
  const counts = new Map();
  for (const it of items) counts.set(it.name, (counts.get(it.name) || 0) + 1);
  const label = [...counts].map(([name, n]) => `${name} ${n} ${FOLDED[name][n > 1 ? 1 : 0]}`).join(' · ');
  const open = openGroups.has(key);
  const head = el('button', 'tool fold-head');
  const line = el('div', 'tl');
  line.appendChild(el('span', 'tn', `${open ? '▾' : '▸'} ${label}`));
  line.appendChild(el('span', 'ts', '✓'));
  head.appendChild(line);
  head.addEventListener('click', () => {
    if (open) openGroups.delete(key); else openGroups.add(key);
    drawAgent({ fromBottom: $('agent-scroll').scrollHeight - $('agent-scroll').scrollTop });
  });
  wrap.appendChild(head);
  if (open) for (const it of items) wrap.appendChild(toolRow(it, true));
  return wrap;
}

function itemEl(it) {
  switch (it.k) {
    case 'you': {
      const d = el('div', 'msg you');
      d.appendChild(el('div', 'who', it.queued ? 'you · sent while Claude was busy' : 'you'));
      d.appendChild(el('div', 'text', it.text));
      return d;
    }
    case 'claude': {
      const d = el('div', 'msg claude');
      d.appendChild(markdown(it.text));
      return d;
    }
    case 'tool': return toolRow(it, false);
    case 'cmd': return el('div', 'cmd', it.out ? `${it.name} · ${it.out}` : it.name);
    case 'note': return el('div', 'divider', it.text);
    case 'turn': return el('div', 'divider turn', `turn ${duration(it.ms / 1000)}`);
    case 'recap': {
      const d = el('div', 'recap');
      d.appendChild(el('div', 'who', 'Recap'));
      d.appendChild(el('div', 'text', it.text));
      return d;
    }
    case 'error': return el('div', 'msg error', it.text);
    default: return el('div', 'divider', it.k);
  }
}

function toolRow(it, inner) {
  const b = el('button', `tool st-${it.st}${inner ? ' inner' : ''}`);
  b.setAttribute('aria-label', `${it.name} ${it.what}, ${STATUS_WORD[it.st] || it.st}`);
  const line = el('div', 'tl');
  line.appendChild(el('span', 'tn', it.name));
  line.appendChild(el('span', 'tw', it.what));
  if (it.add || it.del) {
    const c = el('span', 'tc');
    if (it.add) c.appendChild(el('span', 'add', `+${it.add}`));
    if (it.del) c.appendChild(el('span', 'del', ` −${it.del}`));
    line.appendChild(c);
  }
  const took = stepTime(it);
  if (took) line.appendChild(el('span', 'td', took));
  line.appendChild(el('span', 'ts', STATUS_MARK[it.st] || ''));
  b.appendChild(line);
  const notes = [];
  if (it.approved) notes.push('approved by you');
  if (it.note) notes.push(it.note);
  if (notes.length) b.appendChild(el('div', 'tnote', notes.join(' · ')));
  b.addEventListener('click', () => openStep(it));
  return b;
}

// Only sub-agents have a real duration in the transcript: for other steps the gap between call
// and result also counts the time spent waiting for an approval (or for a parallel step).
function stepTime(it) {
  return it.ms ? duration(it.ms / 1000) : '';
}

function duration(secs) {
  const s = Math.round(secs);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
  return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
}

// Claude's replies: a little Markdown (paragraphs, headings, lists, code, bold, tables as text).
// Built as DOM nodes, never as HTML, and links are shown as text (nothing navigates away).
function markdown(text) {
  const root = el('div', 'md');
  const lines = text.split('\n');
  let para = [];
  const flush = () => {
    if (!para.length) return;
    const p = el('p');
    inline(p, para.join('\n'));
    root.appendChild(p);
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (/^\s*```/.test(line)) {
      flush();
      const code = [];
      while (i + 1 < lines.length && !/^\s*```/.test(lines[i + 1])) code.push(lines[++i]);
      i++;
      root.appendChild(el('pre', 'code', code.join('\n')));
      continue;
    }
    if (!line.trim()) { flush(); continue; }
    const h = line.match(/^#{1,4}\s+(.*)/);
    if (h) {
      flush();
      const p = el('p', 'h');
      inline(p, h[1]);
      root.appendChild(p);
      continue;
    }
    const li = line.match(/^(\s*)([-*•]|\d+[.)])\s+(.*)/);
    if (li) {
      flush();
      const row = el('div', 'li');
      row.style.marginLeft = `${Math.min(li[1].length, 8) * 6}px`;
      row.appendChild(el('span', 'mk', /\d/.test(li[2]) ? li[2] : '•'));
      const body = el('span');
      inline(body, li[3]);
      row.appendChild(body);
      root.appendChild(row);
      continue;
    }
    if (/^\s*\|.*\|\s*$/.test(line)) {
      flush();
      const rows = [line];
      while (i + 1 < lines.length && /^\s*\|.*\|\s*$/.test(lines[i + 1])) rows.push(lines[++i]);
      root.appendChild(el('pre', 'table', rows.filter((r) => !/^\s*\|[\s:|-]+\|\s*$/.test(r)).join('\n')));
      continue;
    }
    para.push(line);
  }
  flush();
  return root;
}

function inline(parent, text) {
  const re = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|\[([^\]\n]+)\]\(([^)\s]+)\)/g;
  let last = 0;
  let m;
  while ((m = re.exec(text))) {
    if (m.index > last) parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    if (m[1]) parent.appendChild(el('code', '', m[1].slice(1, -1)));
    else if (m[2]) parent.appendChild(el('strong', '', m[2].slice(2, -2)));
    else parent.appendChild(document.createTextNode(m[3]));
    last = re.lastIndex;
  }
  if (last < text.length) parent.appendChild(document.createTextNode(text.slice(last)));
}

// ---------------------------------------------------------------------------------------------
// Live part (from the session state, not the transcript): what Claude does right now, and the
// question it waits on, with Claude's own options. Also the composer's state.

function renderAgentLive() {
  if ($('view-agent').hidden) return;
  const s = findSession(state.open);
  const c = s && s.claude;
  const a = state.agent;
  const past = !!(a && a.past);
  const live = $('agent-live');
  const scroller = $('agent-scroll');
  const atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 60;
  const hadCard = !!live.querySelector('.live-card');
  live.textContent = '';
  if (c && !past) {
    if (c.state === 'done') state.seen.add(doneKey(s));
    if (c.state === 'working') {
      const w = el('div', 'live-working');
      w.appendChild(el('span', 'dot'));
      w.appendChild(el('span', '', c.activity ? `Working · ${c.activity}` : 'Thinking…'));
      w.appendChild(timeSpan(c.since, ''));
      live.appendChild(w);
      if (s.quiet && nowSec() - s.quiet >= QUIET_AFTER) live.appendChild(el('p', 'risk', `No output for ${ago(s.quiet)}: it may be stuck. Check the terminal.`));
    } else if (c.state === 'needs') {
      const card = el('div', 'live-card');
      const body = el('div', 'live-body');
      renderRequest(body, s);
      card.appendChild(body);
      const menu = el('div', 'answers');
      if (!renderMenu(menu, s, $('agent-text'))) card.appendChild(el('p', 'muted', 'Answer in the Terminal tab (no choices read from the screen).'));
      card.appendChild(menu);
      live.appendChild(card);
    } else if (c.state === 'error') {
      live.appendChild(el('p', 'risk', `The turn failed: ${c.error || 'API error'}`));
    }
  }
  // Follow the bottom, and always bring a new question into view.
  if (atBottom || (!hadCard && live.querySelector('.live-card'))) {
    scroller.scrollTop = scroller.scrollHeight;
    $('agent-new').hidden = true;
  }
  const canTalk = !!c && !past;
  $('agent-compose').hidden = !canTalk;
  if (!canTalk) openPlus(false);
  $('agent-readonly').hidden = canTalk;
  $('agent-readonly-text').textContent = past ? 'A past conversation (read-only).' : 'Claude is not running in this session.';
  $('agent-back').hidden = !past || !c;
  claudeBusy = canTalk && (c.state === 'working' || c.state === 'needs');
  syncSendButton();
  if (canTalk) {
    $('agent-mode-name').textContent = modeName(c) || 'Permission mode';
    $('agent-text').placeholder = c.state === 'working' ? 'Reply (after this step)…' : 'Reply to Claude…';
    renderReceipt();
  }
}

// ---------------------------------------------------------------------------------------------
// Step details

function openStep(it) {
  stepFor = it.id;
  $('step-title').textContent = `${it.name} · ${STATUS_WORD[it.st] || it.st}`;
  $('step-title').className = `st-${it.st}`;
  const body = $('step-body');
  body.textContent = '';
  if (it.what) body.appendChild(el('p', 'what', it.what));
  if (it.note) body.appendChild(el('p', it.st === 'error' ? 'risk' : 'muted', it.note));
  body.appendChild(el('p', 'muted', 'Loading…'));
  $('step').hidden = false;
  send(`step ${it.id}`);
}

function closeStep() {
  stepFor = null;
  $('step').hidden = true;
}

function onStep(m) {
  if (m.id !== stepFor || $('step').hidden) return;
  const a = state.agent;
  const it = a ? [...a.items.values()].find((x) => x.id === m.id) : null;
  const input = m.input || {};
  const body = $('step-body');
  body.textContent = '';
  const p = (text, cls) => body.appendChild(el('p', cls || '', text));
  const pre = (text, cls) => body.appendChild(el('pre', cls || 'code', text));
  const label = (text) => body.appendChild(el('div', 'label', text));
  if (m.error) p(it && it.note ? it.note : 'This step failed.', 'risk');
  else if (it && it.note) p(it.note, 'muted');
  if (it && it.approved) p('You approved it.', 'muted');
  switch (m.name) {
    case 'Bash':
      pre(input.command || '');
      if (input.description) p(input.description, 'muted');
      break;
    case 'Edit':
    case 'MultiEdit':
    case 'Write':
    case 'NotebookEdit':
      p(it ? it.what : input.file_path || '', 'what');
      if (m.patch) body.appendChild(patchBlock(m.patch));
      else if (m.name === 'Write') pre((input.content || '').split('\n').slice(0, 60).join('\n'));
      else if (m.name === 'Edit') body.appendChild(diffBlock(input.old_string, input.new_string));
      else for (const e of (input.edits || []).slice(0, 5)) body.appendChild(diffBlock(e.old_string, e.new_string));
      break;
    case 'Read':
      p(`${it ? it.what : input.file_path || ''}${input.offset ? ` from line ${input.offset}` : ''}`, 'what');
      break;
    case 'AskUserQuestion':
      for (const q of input.questions || []) {
        p(q.question || '', 'q');
        for (const o of q.options || []) p(`• ${o.label || o}${o.description ? ' — ' + o.description : ''}`, 'opt');
      }
      break;
    case 'Agent':
    case 'Task':
      p(input.description || '', 'what');
      if (input.prompt) { label('Its instructions'); pre(input.prompt); }
      break;
    default:
      if (Object.keys(input).length) { label('Input'); pre(JSON.stringify(input, null, 2)); }
  }
  if (m.image) p(`An image, ${m.image.w}×${m.image.h} (not shown here).`, 'muted');
  if (m.out) { label(m.name === 'Bash' ? 'Output' : 'Result'); pre(m.out, 'out'); }
  if (m.err) { label('Errors'); pre(m.err, 'out err'); }
  if (!m.out && !m.err && !m.image && it && it.st === 'running') p('Still running: the result shows up here when it comes.', 'muted');
  if (a && a.version) p(`From Claude Code ${a.version}'s transcript.`, 'foot');
}

function patchBlock(hunks) {
  const pre = el('pre', 'diff');
  for (const h of hunks) {
    pre.appendChild(el('span', 'more', `@@ line ${h.new}\n`));
    for (const line of h.lines) {
      const mark = line[0];
      pre.appendChild(el('span', mark === '+' ? 'add' : mark === '-' ? 'del' : 'ctx', `${mark === '-' ? '−' : mark || ' '} ${line.slice(1)}\n`));
    }
  }
  return pre;
}

// ---------------------------------------------------------------------------------------------
// Slash-command picker: Claude Code's built-ins worth having on a phone (checked in 2.1.322, with
// its own descriptions) and the skills this session's Claude offers (from its transcript).
// `term`: it opens a dialog in Claude Code, so the Terminal tab is shown after sending.
// `args`: it takes optional text, so it goes into the reply box instead of being sent.

const BUILTINS = [
  { name: 'compact', desc: 'Free up context by summarizing the conversation so far (add instructions after it)', args: true },
  { name: 'clear', desc: 'Start a new conversation (the current one stays on disk and can be resumed)', confirm: 'Start a new conversation with Claude? The current one is kept and can be resumed.' },
  { name: 'init', desc: 'Ask Claude to write a CLAUDE.md about this project' },
  { name: 'context', desc: 'See how much of the context window is used', term: true },
  { name: 'usage', desc: 'Session cost, plan usage and activity stats', term: true },
  { name: 'model', desc: 'Choose the AI model', term: true },
  { name: 'resume', desc: 'Resume a previous conversation', term: true },
  { name: 'rewind', desc: 'Go back to an earlier point of the conversation', term: true },
  { name: 'status', desc: 'Version, model, account and connectivity', term: true },
  { name: 'export', desc: 'Export the conversation to a file or the clipboard', term: true },
  { name: 'permissions', desc: 'Manage the allow and deny rules for tools', term: true },
];
let skills = null;   // [[name, description]] of the session in skillsFor, null while loading
let skillsFor = null;
let cmdsFromReply = false; // opened while typing a reply: closing it goes back to the reply box

// The search field takes the focus when the keyboard is up already ("/" typed in the reply box),
// so the next letters search; opened by a tap on a phone, the keyboard would only hide the list.
function openCommands() {
  if (state.open === null) return;
  cmdsFromReply = document.activeElement === $('agent-text') && nativeKeyboard !== false;
  $('cmds-search').value = '';
  $('cmds').hidden = false;
  if (skillsFor !== String(state.open)) {
    skills = null;
    skillsFor = String(state.open);
    send(`commands ${state.open}`);
  }
  drawCommands();
  if (!isTouch || cmdsFromReply) $('cmds-search').focus();
}

function closeCommands() {
  $('cmds').hidden = true;
}

function dismissCommands() {
  closeCommands();
  if (cmdsFromReply) $('agent-text').focus();
}

function onCommands(m) {
  if (String(m.id) !== skillsFor) return;
  skills = m.skills || [];
  if (!$('cmds').hidden) drawCommands();
}

function drawCommands() {
  const q = $('cmds-search').value.trim().replace(/^\//, '').toLowerCase();
  const list = $('cmds-list');
  list.textContent = '';
  const match = (name, desc) => !q || name.toLowerCase().includes(q) || (desc || '').toLowerCase().includes(q);
  const section = (title) => list.appendChild(el('div', 'cmds-section', title));
  const row = (name, desc, tag, pick) => {
    const b = el('button', 'cmd-row');
    const top = el('div', 'cmd-top');
    top.appendChild(el('span', 'cmd-name', `/${name}`));
    if (tag) top.appendChild(el('span', 'cmd-tag', tag));
    b.appendChild(top);
    if (desc) b.appendChild(el('div', 'cmd-desc', desc));
    b.addEventListener('click', pick);
    list.appendChild(b);
  };
  const builtins = BUILTINS.filter((c) => match(c.name, c.desc));
  if (builtins.length) section('Claude Code');
  for (const c of builtins) row(c.name, c.desc, c.term ? 'opens in the terminal' : '', () => pickBuiltin(c));
  const found = (skills || []).filter(([n, d]) => match(n, d));
  if (skills === null || found.length || !q) section('Your skills');
  if (skills === null) list.appendChild(el('p', 'muted', 'Loading…'));
  else if (!skills.length && !q) list.appendChild(el('p', 'muted', 'None found: Claude lists them when a conversation starts.'));
  for (const [n, d] of found) row(n, d, '', () => pickText(`/${n} `));
  const known = BUILTINS.some((c) => c.name === q) || (skills || []).some(([n]) => n.toLowerCase() === q);
  if (q && !known && !builtins.length && !found.length && /^[\w:.-]+$/.test(q)) {
    section('Other');
    row(q, 'Put this command in the reply box as typed', '', () => pickText(`/${q} `));
  }
}

function pickBuiltin(c) {
  if (c.confirm && !confirm(c.confirm)) return;
  if (c.args) { pickText(`/${c.name} `); return; }
  closeCommands();
  sayTo(state.open, `/${c.name}`);
  if (c.term) {
    state.tab = 'term';
    show('session');
    showToast(`/${c.name} opens a dialog: answer it in the terminal`);
  }
}

// Put a command in the reply box, ready for arguments, then Send.
function pickText(text) {
  closeCommands();
  const t = $('agent-text');
  t.value = text;
  agentAutosize();
  t.focus();
  t.setSelectionRange(text.length, text.length);
}

$('agent-slash').addEventListener('click', openCommands);
$('cmds-search').addEventListener('input', drawCommands);
$('cmds-search').addEventListener('keydown', (e) => {
  if (e.key === 'Escape') { e.preventDefault(); dismissCommands(); return; }
  if (e.key !== 'Enter') return;
  e.preventDefault(); // Return picks the first match
  const first = $('cmds-search').value.trim() && $('cmds-list').querySelector('.cmd-row');
  if (first) first.click();
});
$('cmds-close').addEventListener('click', dismissCommands);
$('cmds-backdrop').addEventListener('click', dismissCommands);

// ---------------------------------------------------------------------------------------------
// Photos for Claude: shrunk here to a JPEG of at most 2000 px (quicker to send, and Claude scales
// big images down anyway), saved on the Mac by the server, then referred to by path in the
// message, so Claude opens it with its Read tool.

const PHOTO_MAX_SIDE = 2000;

// LEGACY(ios12): before iOS 13.4 a canvas ignored a JPEG's EXIF rotation, so a photo taken upright on the iPhone
// 5s (iOS 12) arrived sideways: read the tag (it sits in the first 64 KB) and turn it ourselves.
const canvasFollowsExif = !!(window.CSS && CSS.supports && CSS.supports('image-orientation', 'from-image'));
const EXIF_TURNS = { // orientation -> canvas transform for a w x h drawing
  2: (w) => [-1, 0, 0, 1, w, 0], 3: (w, h) => [-1, 0, 0, -1, w, h], 4: (w, h) => [1, 0, 0, -1, 0, h],
  5: () => [0, 1, 1, 0, 0, 0], 6: (w, h) => [0, 1, -1, 0, h, 0], 7: (w, h) => [0, -1, -1, 0, h, w], 8: (w) => [0, -1, 1, 0, 0, w],
};

async function exifOrientation(file) {
  if (canvasFollowsExif || !/jpe?g/i.test(file.type)) return 1;
  try {
    const v = new DataView(await new Promise((ok, bad) => {
      const r = new FileReader();
      r.onload = () => ok(r.result);
      r.onerror = bad;
      r.readAsArrayBuffer(file.slice(0, 65536));
    }));
    if (v.getUint16(0) !== 0xffd8) return 1;
    for (let p = 2; p + 10 < v.byteLength && v.getUint8(p) === 0xff; p += 2 + v.getUint16(p + 2)) {
      if (v.getUint16(p) !== 0xffe1 || v.getUint32(p + 4) !== 0x45786966) continue; // APP1 "Exif"
      const tiff = p + 10;
      const little = v.getUint16(tiff) === 0x4949;
      const ifd = tiff + v.getUint32(tiff + 4, little);
      for (let i = 0, n = v.getUint16(ifd, little); i < n; i++) {
        const entry = ifd + 2 + i * 12;
        if (v.getUint16(entry, little) === 0x0112) return v.getUint16(entry + 8, little);
      }
      return 1;
    }
  } catch { /* truncated or odd file: draw it as it is */ }
  return 1;
}

async function photoBase64(file) {
  try {
    const turn = await exifOrientation(file);
    const url = URL.createObjectURL(file);
    const img = await new Promise((ok, bad) => { const i = new Image(); i.onload = () => ok(i); i.onerror = bad; i.src = url; });
    URL.revokeObjectURL(url);
    const scale = Math.min(1, PHOTO_MAX_SIDE / Math.max(img.naturalWidth, img.naturalHeight));
    const w = Math.max(1, Math.round(img.naturalWidth * scale));
    const h = Math.max(1, Math.round(img.naturalHeight * scale));
    const canvas = document.createElement('canvas');
    canvas.width = turn >= 5 ? h : w;
    canvas.height = turn >= 5 ? w : h;
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#fff'; // transparent screenshots stay readable as JPEG
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    if (EXIF_TURNS[turn]) ctx.setTransform(...EXIF_TURNS[turn](w, h));
    ctx.drawImage(img, 0, 0, w, h);
    const blob = await new Promise((ok) => canvas.toBlob(ok, 'image/jpeg', 0.85));
    if (blob) return blobBase64(blob);
  } catch { /* not decodable here: send the file as it is (the Mac checks it) */ }
  return blobBase64(file);
}

function blobBase64(blob) {
  return new Promise((ok, bad) => {
    const r = new FileReader();
    r.onload = () => ok(String(r.result).split(',')[1] || '');
    r.onerror = bad;
    r.readAsDataURL(blob);
  });
}

function onUploaded(m) {
  if (String(m.id) !== String(state.open)) return;
  const t = $('agent-text');
  const text = t.value.trim();
  t.value = text ? `${text} (photo: ${m.path})` : `Look at ${m.path}: `;
  agentAutosize();
  t.focus();
  t.setSelectionRange(t.value.length, t.value.length);
  $('agent-receipt').textContent = 'Photo saved on the Mac: write your message, then Send';
}

$('agent-photo').addEventListener('click', () => $('photo-input').click());
$('photo-input').addEventListener('change', async () => {
  const input = $('photo-input');
  const file = input.files && input.files[0];
  input.value = '';
  if (!file || state.open === null) return;
  const id = state.open;
  $('agent-receipt').textContent = 'Preparing the photo…';
  try {
    const b64 = await photoBase64(file);
    if (!b64 || b64.length > 11 * 1024 * 1024) throw new Error('too big');
    $('agent-receipt').textContent = 'Sending the photo…';
    send(`upload ${id} ${b64}`);
  } catch {
    renderReceipt();
    showToast("This photo can't be sent (images only, 8 MB at most).");
  }
});

// ---------------------------------------------------------------------------------------------
// Past conversations of the project (the transcripts next to the current one), read-only.

function openHistory() {
  if (state.open === null) return;
  const list = $('hist-list');
  list.textContent = '';
  list.appendChild(el('p', 'muted', 'Loading…'));
  $('hist').hidden = false;
  send(`history ${state.open}`);
}

function closeHistory() {
  $('hist').hidden = true;
}

function onHistory(m) {
  if (String(m.id) !== String(state.open) || $('hist').hidden) return;
  const list = $('hist-list');
  list.textContent = '';
  const shown = state.agent ? state.agent.file : '';
  for (const c of m.list || []) {
    const current = c.file === m.current;
    const b = el('button', `cmd-row hist-row${c.file === shown ? ' on' : ''}`);
    b.appendChild(el('div', 'hist-name', c.title || 'Untitled conversation'));
    const meta = [whenText(c.at), sizeText(c.size)];
    if (current) meta.push('current');
    if (c.file === shown) meta.push('shown');
    b.appendChild(el('div', 'cmd-desc', meta.join(' · ')));
    b.addEventListener('click', () => {
      closeHistory();
      if (c.file === shown) return;
      if (current) backToCurrent();
      else send(`past ${state.open} ${c.file}.jsonl`);
    });
    list.appendChild(b);
  }
  if (!(m.list || []).length) list.appendChild(el('p', 'muted', 'No conversations found.'));
}

function backToCurrent() {
  if (state.open === null) return;
  state.agentAsked = String(state.open);
  send(`agent ${state.open}`);
}

// "today 7:46 PM", "yesterday 9:02 AM", "Dec 3, 4:10 PM" (times from the Mac's clock).
function whenText(unix) {
  const d = new Date((unix - state.skew) * 1000);
  const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  const day = new Date(d); day.setHours(0, 0, 0, 0);
  const today = new Date(); today.setHours(0, 0, 0, 0);
  const days = Math.round((today - day) / 86400000);
  if (days === 0) return `today ${time}`;
  if (days === 1) return `yesterday ${time}`;
  return `${d.toLocaleDateString([], { month: 'short', day: 'numeric' })}, ${time}`;
}

function sizeText(bytes) {
  return bytes < 1 << 20 ? `${Math.max(1, Math.round(bytes / 1024))} KB` : `${(bytes / (1 << 20)).toFixed(1)} MB`;
}

$('agent-history').addEventListener('click', openHistory);
$('agent-back').addEventListener('click', backToCurrent);
$('hist-close').addEventListener('click', closeHistory);
$('hist-backdrop').addEventListener('click', closeHistory);

// ---------------------------------------------------------------------------------------------
// Controls

$('agent-more').addEventListener('click', () => { send('agent_more'); $('agent-more').hidden = true; });
$('agent-new').addEventListener('click', () => {
  const s = $('agent-scroll');
  s.scrollTop = s.scrollHeight;
  $('agent-new').hidden = true;
});
$('agent-scroll').addEventListener('scroll', () => {
  const s = $('agent-scroll');
  if (s.scrollHeight - s.scrollTop - s.clientHeight < 60) $('agent-new').hidden = true;
}, { passive: true });

// The round button is ↑ (send) or, while Claude works and the box is empty, ■ (Stop, i.e. Esc).
// Right after a send it stays ↑ for a moment: Claude starts working then, and a second tap on the
// same spot must not stop it.
let claudeBusy = false;
let sendGraceUntil = 0;
const SEND_GRACE = 2000;
function syncSendButton() {
  const empty = !$('agent-text').value.trim();
  const box = $('agent-live').querySelector('.answers');
  const picked = !!(box && box.picked && box.picked());
  const stop = claudeBusy && empty && !picked && Date.now() >= sendGraceUntil;
  const b = $('agent-send');
  b.classList.toggle('stop', stop);
  b.classList.toggle('primary', !stop);
  b.classList.toggle('empty', empty && !stop && !picked); // a dim arrow: nothing to send yet
  b.setAttribute('aria-label', stop ? 'Stop Claude (Esc)' : 'Send');
}

function agentSend() {
  const t = $('agent-text');
  const box = $('agent-live').querySelector('.answers');
  if (box && box.submit && box.submit(true)) return; // a question is open: this answers it
  if (!t.value.trim()) return;
  sayTo(state.open, t.value);
  sendGraceUntil = Date.now() + SEND_GRACE;
  setTimeout(syncSendButton, SEND_GRACE + 50);
  t.value = '';
  openPlus(false);
  agentAutosize();
  const s = $('agent-scroll');
  s.scrollTop = s.scrollHeight;
}
function agentAutosize() {
  const t = $('agent-text');
  t.style.height = 'auto';
  t.style.height = `${Math.min(t.scrollHeight, window.innerHeight * 0.3)}px`;
  syncSendButton();
}
$('agent-send').addEventListener('click', () => {
  if (!$('agent-send').classList.contains('stop')) { agentSend(); return; }
  if (state.open !== null) send(`stop ${state.open}`);
});
$('agent-text').addEventListener('input', () => {
  const t = $('agent-text');
  if (t.value === '/') { t.value = ''; openCommands(); } // typing "/" first opens the picker
  agentAutosize();
});
$('agent-text').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); agentSend(); }
});
$('agent-mode').addEventListener('click', () => { if (state.open !== null) confirmMode(state.open); });

// The ＋ menu (commands, photo, permission mode, quick replies): kept off the screen so the
// conversation gets the room, a small phone first. A press keeps the keyboard as it is; choosing
// anything, sending, or touching anywhere else closes it.
function openPlus(open) {
  $('agent-plus-menu').hidden = !open;
  $('agent-plus').classList.toggle('open', open);
  $('agent-plus').setAttribute('aria-expanded', String(open));
}
onPress($('agent-plus'), (e) => {
  e.preventDefault();
  openPlus($('agent-plus-menu').hidden);
});
$('agent-plus-menu').addEventListener('click', (e) => { if (e.target.closest('button')) openPlus(false); });
document.addEventListener(pointerEvents ? 'pointerdown' : 'touchstart', (e) => {
  const menu = $('agent-plus-menu');
  if (menu.hidden || menu.contains(e.target) || $('agent-plus').contains(e.target)) return;
  openPlus(false);
}, { capture: true, passive: true });
$('step-close').addEventListener('click', closeStep);
$('step-backdrop').addEventListener('click', closeStep);
