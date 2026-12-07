//! Claude Code transcripts (`~/.claude/projects/<folder>/<session>.jsonl`) turned into a short,
//! stable timeline for the page's Agent tab.
//!
//! The format is internal to Claude Code and changes without notice (checked on 2.1.322, see
//! docs/AGENT-PAGE.md §9.7). So everything here is tolerant: unknown records are skipped, a line
//! that doesn't parse is ignored, and the page only ever sees the normalised items below, never
//! Claude's own records. Big values (file contents, images, command output) never go into the
//! timeline; [`tool_detail`] gives them, capped, when a step is tapped.

use crate::claude::{snippet, tool_summary};
use crate::json::{self, Value};
use std::collections::{BTreeSet, HashMap};

/// Longest prompt or reply text kept in the timeline (characters).
pub const TEXT_MAX: usize = 20_000;
/// Lines longer than this are skipped without parsing (bytes).
pub const LINE_MAX: usize = 4 << 20;
/// Caps for a step's details.
const DETAIL_TEXT_MAX: usize = 16_000;
const DETAIL_LINES_MAX: usize = 400;
const DETAIL_INPUT_STR_MAX: usize = 4_000;

/// Record kinds that never show in the timeline. The record's `"type"` comes in its first bytes
/// (first key, or after a few short ones), so these are skipped without parsing: most of a
/// transcript's bytes are `api-request*` records, prompt snapshots and attachments.
const SKIPPED_KINDS: &[&str] = &[
    "attachment",
    "api-request",
    "api-request-blob",
    "api-request-shape",
    "file-history-snapshot",
    "file-history-delta",
    "mode",
    "permission-mode",
    "session-owner",
    "atis-latch",
    "tools-used",
    "last-prompt",
    "cost-state",
    "queue-operation",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Ok,
    Error,
    /// Refused by the user, or interrupted while running (Claude Code records both the same way).
    Stopped,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Ok => "ok",
            Status::Error => "error",
            Status::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    /// Claude's `tool_use` id (`toolu_…`).
    pub id: String,
    pub name: String,
    /// What it acts on: `npm test`, `src/app.ts` (relative to the project), `~/notes.txt`.
    pub what: String,
    pub status: Status,
    /// Lines added and removed (Edit/Write).
    pub added: u32,
    pub removed: u32,
    /// The user approved it in a permission dialog.
    pub approved: bool,
    /// One line under the row: the error, the answer to a question, a sub-agent's result.
    pub note: String,
    /// When the result came (Claude's timestamp), and how long a sub-agent took.
    pub end: String,
    pub ms: Option<u64>,
    /// A background sub-agent's id (its log and metadata are in `<session>/subagents/`).
    pub agent: String,
    /// Byte offsets of the lines holding the call and its result (for [`tool_detail`]).
    pub use_at: u64,
    pub result_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    You { text: String, queued: bool },
    Claude { text: String, msg: String },
    Tool(Tool),
    /// A slash command (`/compact`) and what it printed.
    Command { name: String, out: String },
    Note { text: String },
    /// End of a turn and its length.
    Turn { ms: u64 },
    /// Claude Code's own recap after the user was away.
    Recap { text: String },
    /// An API error shown in place of a reply.
    Error { text: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Position in the timeline (stable: items are only appended or updated in place).
    pub n: usize,
    /// Claude's timestamp (ISO 8601), as written in the transcript.
    pub at: String,
    pub kind: Kind,
}

/// The timeline of one transcript, built line by line. Feed it complete lines in file order;
/// [`Timeline::take_changes`] says which items are new or changed since the last call, so only
/// those are sent to the page.
#[derive(Default)]
pub struct Timeline {
    pub items: Vec<Item>,
    /// Claude Code's title for the conversation (`ai-title`).
    pub title: String,
    /// Claude Code version that wrote the last record.
    pub version: String,
    /// Lines that were records of a known kind (shown or deliberately hidden).
    pub recognised: usize,
    cwd: String,
    home: String,
    tools: HashMap<String, usize>,
    changed: BTreeSet<usize>,
}

impl Timeline {
    /// `cwd`: Claude's folder (paths under it are shown relative); `home`: shown as `~`.
    pub fn new(cwd: &str, home: &str) -> Timeline {
        Timeline { cwd: cwd.trim_end_matches('/').to_string(), home: home.trim_end_matches('/').to_string(), ..Default::default() }
    }

    /// Add one line of the transcript; `offset` is where it starts in the file.
    pub fn push_line(&mut self, line: &str, offset: u64) {
        if line.len() > LINE_MAX || !wanted(line) {
            if line.len() <= LINE_MAX && record_kind(line).is_some() {
                self.recognised += 1;
            }
            return;
        }
        let Ok(r) = json::parse(line) else { return };
        self.push_record(&r, offset);
    }

    /// Indexes of the items added or changed since the last call.
    pub fn take_changes(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.changed).into_iter().collect()
    }

    /// The items at `indexes` as a JSON array.
    pub fn items_json(&self, indexes: impl IntoIterator<Item = usize>) -> String {
        let parts: Vec<String> = indexes.into_iter().filter_map(|i| self.items.get(i)).map(item_json).collect();
        format!("[{}]", parts.join(","))
    }

    /// The tool call with this id, if it is in the timeline.
    pub fn tool(&self, id: &str) -> Option<&Tool> {
        match self.tools.get(id).and_then(|&i| self.items.get(i)).map(|it| &it.kind) {
            Some(Kind::Tool(t)) => Some(t),
            _ => None,
        }
    }

    fn add(&mut self, at: &str, kind: Kind) -> usize {
        let n = self.items.len();
        self.items.push(Item { n, at: at.to_string(), kind });
        self.changed.insert(n);
        n
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut Tool> {
        let i = *self.tools.get(id)?;
        self.changed.insert(i);
        match &mut self.items[i].kind {
            Kind::Tool(t) => Some(t),
            _ => None,
        }
    }

    fn push_record(&mut self, r: &Value, offset: u64) {
        if r.get("isSidechain") == Some(&Value::Bool(true)) {
            return; // a sub-agent's own records: its row shows its outcome
        }
        let version = r.str_of("version");
        if !version.is_empty() {
            self.version = version.to_string();
        }
        let at = r.str_of("timestamp").to_string();
        match r.str_of("type") {
            "ai-title" => {
                self.title = snippet(r.str_of("aiTitle"), 200);
            }
            "user" => self.user(r, &at, offset),
            "assistant" => self.assistant(r, &at, offset),
            "system" => match r.str_of("subtype") {
                "turn_duration" => {
                    if let Some(ms) = num(r.get("durationMs")) {
                        self.add(&at, Kind::Turn { ms });
                    }
                }
                "compact_boundary" => {
                    self.add(&at, Kind::Note { text: "Conversation compacted".into() });
                }
                "away_summary" => {
                    let text = content_text(r.get("content"));
                    if !text.trim().is_empty() {
                        self.add(&at, Kind::Recap { text: cap(&text, TEXT_MAX) });
                    }
                }
                _ => {}
            },
            _ => return,
        }
        self.recognised += 1;
    }

    fn user(&mut self, r: &Value, at: &str, offset: u64) {
        if r.get("isMeta") == Some(&Value::Bool(true)) || r.get("isCompactSummary") == Some(&Value::Bool(true)) {
            return;
        }
        let source = r.str_of("promptSource");
        let human = matches!(source, "typed" | "queued") || r.get("origin").map(|o| o.str_of("kind")) == Some("human");
        let Some(content) = r.get("message").and_then(|m| m.get("content")) else { return };
        match content {
            Value::Str(text) => {
                let t = text.trim_start();
                if human {
                    self.add(at, Kind::You { text: cap(text, TEXT_MAX), queued: source == "queued" });
                } else if t.starts_with("<command-name>") {
                    let name = tag(t, "command-name").unwrap_or_default();
                    let args = tag(t, "command-args").unwrap_or_default();
                    let name = if args.trim().is_empty() { name } else { format!("{name} {}", args.trim()) };
                    self.add(at, Kind::Command { name: snippet(&name, 200), out: String::new() });
                } else if t.starts_with("<local-command-stdout>") {
                    let out = strip_ansi(&tag(t, "local-command-stdout").unwrap_or_default());
                    if let Some(Item { kind: Kind::Command { out: o, .. }, .. }) = self.items.last_mut() {
                        *o = snippet(&out, 300);
                        let n = self.items.len() - 1;
                        self.changed.insert(n);
                    }
                } else if t.starts_with("<task-notification>") {
                    self.task_notification(t);
                } else if source.is_empty() && !t.starts_with('<') {
                    // Older Claude Code versions have no promptSource: plain text is a prompt.
                    self.add(at, Kind::You { text: cap(text, TEXT_MAX), queued: false });
                }
            }
            Value::Arr(blocks) => {
                let tur = r.get("toolUseResult");
                let results = blocks.iter().filter(|b| b.str_of("type") == "tool_result").count();
                let mut texts = Vec::new();
                let mut images = 0;
                for b in blocks {
                    match b.str_of("type") {
                        "tool_result" => self.tool_result(r, b, if results == 1 { tur } else { None }, at, offset),
                        "text" => texts.push(b.str_of("text").to_string()),
                        "image" => images += 1,
                        _ => {}
                    }
                }
                let text = texts.join("\n");
                if text.trim() == "[Request interrupted by user]" {
                    self.add(at, Kind::Note { text: "Interrupted".into() });
                } else if human && (!text.trim().is_empty() || images > 0) {
                    let marks = if images > 0 { format!("{}[{} image{}]", if text.is_empty() { "" } else { "\n" }, images, if images > 1 { "s" } else { "" }) } else { String::new() };
                    self.add(at, Kind::You { text: cap(&format!("{text}{marks}"), TEXT_MAX), queued: source == "queued" });
                }
                // "[Request interrupted by user for tool use]" follows a refused or stopped tool,
                // which already shows as stopped.
            }
            _ => {}
        }
    }

    fn assistant(&mut self, r: &Value, at: &str, offset: u64) {
        let Some(m) = r.get("message") else { return };
        let msg = m.str_of("id").to_string();
        let Some(Value::Arr(blocks)) = m.get("content") else { return };
        if r.get("isApiErrorMessage") == Some(&Value::Bool(true)) {
            let text = blocks.iter().map(|b| b.str_of("text")).collect::<Vec<_>>().join("\n");
            self.add(at, Kind::Error { text: snippet(&text, 500) });
            return;
        }
        for b in blocks {
            match b.str_of("type") {
                "text" => {
                    let text = b.str_of("text");
                    if text.trim().is_empty() {
                        continue;
                    }
                    let n = self.items.len();
                    match self.items.last_mut() {
                        Some(Item { kind: Kind::Claude { text: t, msg: m }, .. }) if !msg.is_empty() && *m == msg => {
                            *t = cap(&format!("{t}\n\n{text}"), TEXT_MAX);
                            self.changed.insert(n - 1);
                        }
                        _ => {
                            self.add(at, Kind::Claude { text: cap(text, TEXT_MAX), msg: msg.clone() });
                        }
                    }
                }
                "tool_use" => {
                    let id = b.str_of("id").to_string();
                    let name = b.str_of("name").to_string();
                    if id.is_empty() || self.tools.contains_key(&id) {
                        continue;
                    }
                    let what = self.what(&name, b.get("input").unwrap_or(&Value::Null));
                    let tool = Tool {
                        id: id.clone(),
                        name,
                        what,
                        status: Status::Running,
                        added: 0,
                        removed: 0,
                        approved: false,
                        note: String::new(),
                        end: String::new(),
                        ms: None,
                        agent: String::new(),
                        use_at: offset,
                        result_at: None,
                    };
                    let i = self.add(at, Kind::Tool(tool));
                    self.tools.insert(id, i);
                }
                _ => {} // thinking (hidden, as in Claude Code), server tools…
            }
        }
    }

    /// What a tool acts on, short: paths relative to the project, or with `~` for home.
    fn what(&self, name: &str, input: &Value) -> String {
        let summary = tool_summary(name, input, &self.cwd);
        let what = summary.strip_prefix(name).and_then(|s| s.strip_prefix(": ")).unwrap_or("").to_string();
        match what.strip_prefix(&self.home) {
            Some(rest) if !self.home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
            _ => what,
        }
    }

    fn tool_result(&mut self, r: &Value, block: &Value, tur: Option<&Value>, at: &str, offset: u64) {
        let id = block.str_of("tool_use_id").to_string();
        let is_error = block.get("is_error") == Some(&Value::Bool(true));
        let text = content_text(block.get("content"));
        let denied = !r.str_of("toolDenialKind").is_empty()
            || tur.and_then(Value::as_str) == Some("User rejected tool use")
            || text.starts_with("The user doesn't want to proceed");
        let decision = r.get("permissionDecision");
        let approved = decision.is_some_and(|d| d.str_of("decision") == "accept" && d.str_of("source").starts_with("user"));
        let Some(t) = self.tool_mut(&id) else { return }; // its call is before the part we read
        t.result_at = Some(offset);
        t.end = at.to_string();
        t.approved = approved && t.name != "AskUserQuestion"; // answering a question isn't approving
        let obj = tur.filter(|v| matches!(v, Value::Obj(_)));
        t.status = if denied {
            Status::Stopped
        } else if is_error {
            t.note = snippet(&strip_tags(first_line(&text)), 200);
            Status::Error
        } else if obj.is_some_and(|o| o.get("interrupted") == Some(&Value::Bool(true))) {
            Status::Stopped
        } else if let Some(o) = obj.filter(|o| o.str_of("status") == "async_launched") {
            t.note = "Running in the background".into();
            t.agent = o.str_of("agentId").to_string();
            Status::Running
        } else {
            Status::Ok
        };
        let Some(o) = obj else { return };
        if let Some(Value::Arr(hunks)) = o.get("structuredPatch") {
            let (add, del) = patch_counts(hunks);
            t.added = add;
            t.removed = del;
        }
        if o.str_of("type") == "create" && t.added == 0 {
            t.added = o.str_of("content").lines().count() as u32;
        }
        if let Some(Value::Obj(answers)) = o.get("answers") {
            let list: Vec<&str> = answers.iter().filter_map(|(_, v)| v.as_str()).collect();
            t.note = snippet(&list.join("; "), 200);
        }
        if t.name == "Agent" || t.name == "Task" {
            // A sub-agent that ran in the foreground returns its result directly.
            if let Some(ms) = num(o.get("totalDurationMs")) {
                t.ms = Some(ms);
            }
            let result = content_text(o.get("content"));
            if !result.trim().is_empty() && t.status == Status::Ok {
                t.note = snippet(&result, 300);
            }
        }
    }

    /// Background sub-agents still shown as running: `(tool id, agent id)`. Claude Code doesn't
    /// always log a notification when one ends, but its metadata file says `"finished": true`.
    pub fn running_agents(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter_map(|it| match &it.kind {
                Kind::Tool(t) if t.status == Status::Running && !t.agent.is_empty() => Some((t.id.clone(), t.agent.clone())),
                _ => None,
            })
            .collect()
    }

    /// Mark a background sub-agent as finished (from its metadata file).
    pub fn agent_finished(&mut self, tool_id: &str) {
        if self.tool(tool_id).is_some_and(|t| t.status == Status::Running)
            && let Some(t) = self.tool_mut(tool_id)
        {
            t.status = Status::Ok;
            t.note = "Finished".into();
        }
    }

    /// A background sub-agent finished: update its row from the notification.
    fn task_notification(&mut self, text: &str) {
        let id = tag(text, "tool-use-id").unwrap_or_default();
        let status = tag(text, "status").unwrap_or_default();
        let result = tag(text, "result").or_else(|| tag(text, "summary")).unwrap_or_default();
        let ms = tag(text, "duration_ms").and_then(|v| v.trim().parse().ok());
        let Some(t) = self.tool_mut(id.trim()) else { return };
        t.status = match status.trim() {
            "completed" => Status::Ok,
            "killed" | "stopped" | "cancelled" => Status::Stopped,
            _ => Status::Error,
        };
        t.note = snippet(&result, 300);
        if ms.is_some() {
            t.ms = ms;
        }
    }
}

/// False for lines that are records of a kind the timeline never shows (decided from the first
/// bytes, without parsing).
pub fn wanted(line: &str) -> bool {
    !record_kind(line).is_some_and(|k| SKIPPED_KINDS.contains(&k))
}

/// The record kind: the first `"type"` value within the line's first bytes. (A nested `"type"`
/// found first only means the line gets parsed, never that a wanted record is skipped.)
fn record_kind(line: &str) -> Option<&str> {
    const KEY: &str = "\"type\":\"";
    let mut end = line.len().min(320);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    let start = line[..end].find(KEY)? + KEY.len();
    line[start..].split('"').next()
}

fn item_json(it: &Item) -> String {
    let q = json::quote;
    let head = format!(r#""n":{},"at":{}"#, it.n, q(&it.at));
    match &it.kind {
        Kind::You { text, queued } => format!(r#"{{{head},"k":"you","text":{},"queued":{queued}}}"#, q(text)),
        Kind::Claude { text, .. } => format!(r#"{{{head},"k":"claude","text":{}}}"#, q(text)),
        Kind::Tool(t) => format!(
            r#"{{{head},"k":"tool","id":{},"name":{},"what":{},"st":"{}","add":{},"del":{},"approved":{},"note":{},"end":{},"ms":{}}}"#,
            q(&t.id),
            q(&t.name),
            q(&t.what),
            t.status.as_str(),
            t.added,
            t.removed,
            t.approved,
            q(&t.note),
            q(&t.end),
            t.ms.map(|m| m.to_string()).unwrap_or_else(|| "null".into())
        ),
        Kind::Command { name, out } => format!(r#"{{{head},"k":"cmd","name":{},"out":{}}}"#, q(name), q(out)),
        Kind::Note { text } => format!(r#"{{{head},"k":"note","text":{}}}"#, q(text)),
        Kind::Turn { ms } => format!(r#"{{{head},"k":"turn","ms":{ms}}}"#),
        Kind::Recap { text } => format!(r#"{{{head},"k":"recap","text":{}}}"#, q(text)),
        Kind::Error { text } => format!(r#"{{{head},"k":"error","text":{}}}"#, q(text)),
    }
}

/// A step's details, as the page's `step` message: the call's input (strings capped), the
/// diff hunks of an edit, the output (tail for commands, start otherwise), whether it failed,
/// and an image's size (never the image itself). `use_line` holds the call, `result_line` its
/// result (None while it runs).
pub fn tool_detail(use_line: &str, result_line: Option<&str>, tool_id: &str) -> Option<String> {
    let r = json::parse(use_line).ok()?;
    let Some(Value::Arr(blocks)) = r.get("message").and_then(|m| m.get("content")) else { return None };
    let call = blocks.iter().find(|b| b.str_of("type") == "tool_use" && b.str_of("id") == tool_id)?;
    let name = call.str_of("name").to_string();
    let mut input = call.get("input").cloned().unwrap_or(Value::Null);
    input.cap_strings(DETAIL_INPUT_STR_MAX);

    let (mut out, mut err, mut error, mut patch, mut image) = (None, None, false, None, None);
    if let Some(res) = result_line.and_then(|l| json::parse(l).ok()) {
        let tur = res.get("toolUseResult");
        if let Some(Value::Arr(rblocks)) = res.get("message").and_then(|m| m.get("content"))
            && let Some(b) = rblocks.iter().find(|b| b.str_of("type") == "tool_result" && b.str_of("tool_use_id") == tool_id)
        {
            error = b.get("is_error") == Some(&Value::Bool(true));
            let text = content_text(b.get("content"));
            out = Some(if name == "Bash" { tail(&text) } else { head(&text) });
        }
        if let Some(o) = tur.filter(|v| matches!(v, Value::Obj(_))) {
            if name == "Bash" {
                if o.get("stdout").is_some() {
                    out = Some(tail(o.str_of("stdout")));
                }
                if !o.str_of("stderr").is_empty() {
                    err = Some(tail(o.str_of("stderr")));
                }
            }
            if let Some(Value::Arr(hunks)) = o.get("structuredPatch")
                && !hunks.is_empty()
            {
                patch = Some(patch_json(hunks));
            }
            if o.str_of("type") == "image" {
                let d = o.get("file").and_then(|f| f.get("dimensions"));
                let w = d.and_then(|d| num(d.get("originalWidth"))).unwrap_or(0);
                let h = d.and_then(|d| num(d.get("originalHeight"))).unwrap_or(0);
                image = Some(format!(r#"{{"w":{w},"h":{h}}}"#));
                out = None;
            }
        }
    }
    let opt = |v: Option<String>| v.map(|s| json::quote(&s)).unwrap_or_else(|| "null".into());
    Some(format!(
        r#"{{"t":"step","id":{},"name":{},"input":{},"out":{},"err":{},"error":{error},"patch":{},"image":{}}}"#,
        json::quote(tool_id),
        json::quote(&name),
        input.to_compact(),
        opt(out),
        opt(err),
        patch.unwrap_or_else(|| "null".into()),
        image.unwrap_or_else(|| "null".into())
    ))
}

// ---------------------------------------------------------------------------------------------
// Small helpers

fn num(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Num(n)) => n.split('.').next()?.parse().ok(),
        _ => None,
    }
}

/// The text of a `content` value: a string, or the `text` of its blocks (images as `[image]`).
fn content_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::Str(s)) => s.clone(),
        Some(Value::Arr(blocks)) => blocks
            .iter()
            .map(|b| match b.str_of("type") {
                "image" => "[image]".to_string(),
                _ => b.str_of("text").to_string(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The text between `<name>` and `</name>`.
fn tag(text: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].to_string())
}

fn first_line(s: &str) -> &str {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

/// Remove `<tag>` markers such as `<tool_use_error>`.
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        match rest[i..].find('>') {
            Some(j) if rest[i + 1..i + j].chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '/') => rest = &rest[i + j + 1..],
            _ => {
                out.push('<');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Remove terminal colour codes (`ESC [ … m`).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// At most `max` characters (ending with "…" when cut).
fn cap(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max).collect::<String>() + "…" }
}

/// The last lines of a command's output, within the caps.
fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let mut kept = lines[lines.len().saturating_sub(DETAIL_LINES_MAX)..].join("\n");
    if kept.len() > DETAIL_TEXT_MAX {
        let mut cut = kept.len() - DETAIL_TEXT_MAX;
        while !kept.is_char_boundary(cut) {
            cut += 1;
        }
        kept = format!("…{}", &kept[cut..]);
    } else if lines.len() > DETAIL_LINES_MAX {
        kept = format!("…\n{kept}");
    }
    kept
}

/// The first lines of a text, within the caps.
fn head(s: &str) -> String {
    let lines: Vec<&str> = s.lines().take(DETAIL_LINES_MAX).collect();
    let mut kept = cap(&lines.join("\n"), DETAIL_TEXT_MAX);
    if s.lines().nth(DETAIL_LINES_MAX).is_some() && !kept.ends_with('…') {
        kept.push_str("\n…");
    }
    kept
}

fn patch_counts(hunks: &[Value]) -> (u32, u32) {
    let (mut add, mut del) = (0, 0);
    for h in hunks {
        if let Some(Value::Arr(lines)) = h.get("lines") {
            for l in lines.iter().filter_map(Value::as_str) {
                if l.starts_with('+') {
                    add += 1;
                } else if l.starts_with('-') {
                    del += 1;
                }
            }
        }
    }
    (add, del)
}

/// Hunks as `[{"old":N,"new":N,"lines":[…]}]`, at most DETAIL_LINES_MAX lines in all.
fn patch_json(hunks: &[Value]) -> String {
    let mut budget = DETAIL_LINES_MAX;
    let mut parts = Vec::new();
    for h in hunks {
        if budget == 0 {
            break;
        }
        let Some(Value::Arr(lines)) = h.get("lines") else { continue };
        let kept: Vec<String> = lines.iter().filter_map(Value::as_str).take(budget).map(|l| json::quote(&cap(l, 500))).collect();
        budget -= kept.len();
        parts.push(format!(
            r#"{{"old":{},"new":{},"lines":[{}]}}"#,
            num(h.get("oldStart")).unwrap_or(0),
            num(h.get("newStart")).unwrap_or(0),
            kept.join(",")
        ));
    }
    format!("[{}]", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORDED: &str = include_str!("../tests/fixtures/transcript-2.1.322.jsonl");
    const AFTER_CLEAR: &str = include_str!("../tests/fixtures/transcript-2.1.322-after-clear.jsonl");

    fn feed(text: &str) -> Timeline {
        let mut t = Timeline::new("/work/spike", "/Users/me");
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            t.push_line(line.trim_end_matches('\n'), offset);
            offset += line.len() as u64;
        }
        t
    }

    /// One short line per item, to compare with what the recording shows.
    fn outline(t: &Timeline) -> Vec<String> {
        t.items
            .iter()
            .map(|it| match &it.kind {
                Kind::You { text, queued } => format!("you{}: {}", if *queued { " (queued)" } else { "" }, snippet(text, 30)),
                Kind::Claude { text, .. } => format!("claude: {}", snippet(text, 30)),
                Kind::Tool(t) => {
                    let mut s = format!("{} {} [{}]", t.name, snippet(&t.what, 40), t.status.as_str());
                    if t.added > 0 {
                        s += &format!(" +{}", t.added);
                    }
                    if t.removed > 0 {
                        s += &format!(" -{}", t.removed);
                    }
                    if t.approved {
                        s += " approved";
                    }
                    if !t.note.is_empty() {
                        s += &format!(" | {}", snippet(&t.note, 40));
                    }
                    s
                }
                Kind::Command { name, out } => format!("cmd {name} | {out}"),
                Kind::Note { text } => format!("note: {text}"),
                Kind::Turn { ms } => format!("turn {ms}"),
                Kind::Recap { text } => format!("recap: {}", snippet(text, 30)),
                Kind::Error { text } => format!("error: {}", snippet(text, 30)),
            })
            .collect()
    }

    #[test]
    fn the_recorded_session_becomes_a_readable_timeline() {
        let t = feed(RECORDED);
        assert_eq!(t.title, "Calc.py test failure fix");
        assert_eq!(t.version, "2.1.322");
        let expected = [
            "you: Read calc.py, README.md and n…",
            "Bash cat calc.py && echo ---README--- && cat… [ok]",
            "claude: The bug is `add` returning `a…",
            "Edit calc.py [ok] +1 -1 approved",
            "Bash python3 test_calc.py; echo \"exit=$?\" [ok]",
            "claude: The test failed on `add`, whi…",
            "turn 8684",
            "you: Create a file CHANGELOG.md co…",
            "Write CHANGELOG.md [stopped]",
            "turn 1247",
            "you: Use the AskUserQuestion tool …",
            "AskUserQuestion Should the new function in calc.py be n… [ok] | subtract (Recommended)",
            "Edit calc.py [ok] +4 approved",
            "Bash python3 test_calc.py; echo \"exit=$?\"; p… [ok]",
            "claude: I added `subtract(a, b)` to `…",
            "turn 4663",
            "you: Use a sub-agent (the Agent to…",
            "Agent Summarize project folder in one sentence [ok] | The project is a tiny Python calculator…",
            "claude: I've started a sub-agent to r…",
            "turn 3361",
            "claude: The sub-agent's summary: \"The…",
            "turn 147832",
            "you: Run this exact shell command …",
            "Bash sleep 25 && echo slept [error] | Blocked: sleep 25 followed by: echo sle…",
            "claude: The shell blocked `sleep 25 &…",
            "turn 1900",
            "you: Run this exact shell command …",
            "Bash python3 -c \"import time; time.sleep(40)… [stopped]",
            "you (queued): Also, what is 2+2?",
            "claude: 2 + 2 = 4. The `python3 -c \"i…",
            "turn 955",
            "you: Look at ~/.rt/uploads/spike-t…",
            "Read ~/.rt/uploads/spike-test.png [ok] approved", // the permission prompt answered Yes
            "claude: The image is a small square w…",
            "turn 1832",
            "you: Now look at ~/.rt/uploads/spi…",
            "Read ~/.rt/uploads/spike-test-2.png [ok]", // allowed by the rule: no prompt
            "claude: Yes, it looks like the same p…",
            "turn 1642",
            "note: Conversation compacted",
            "cmd /compact | Compacted (ctrl+o to see full summary)",
        ];
        assert_eq!(outline(&t), expected);
        // The background sub-agent got its duration from the notification.
        let agent = t.items.iter().find_map(|it| match &it.kind {
            Kind::Tool(tool) if tool.name == "Agent" => Some(tool.clone()),
            _ => None,
        });
        assert_eq!(agent.unwrap().ms, Some(143_922));
    }

    #[test]
    fn a_new_conversation_after_clear() {
        let t = feed(AFTER_CLEAR);
        assert_eq!(t.title, "Ready for more");
        assert_eq!(
            outline(&t),
            [
                "cmd /clear | ",
                "you: Reply with exactly three word…",
                "claude: ready for more",
                "turn 1468",
                "you: Look at ~/.rt/uploads/spike-t…",
                "Read ~/.rt/uploads/spike-test-3.png [ok]",
                "claude: The image is a small square w…",
                "turn 2339",
            ]
        );
    }

    #[test]
    fn changes_name_new_items_and_updated_older_ones() {
        let mut t = Timeline::new("/work/spike", "/Users/me");
        let lines: Vec<&str> = RECORDED.lines().collect();
        let launch = lines.iter().position(|l| l.contains("Async agent launched")).unwrap();
        let notify = lines.iter().position(|l| l.contains("\"task-notification\"")).unwrap();
        for (i, l) in lines.iter().enumerate().take(launch + 1) {
            t.push_line(l, i as u64);
        }
        let agent = t.tools["toolu_01F9LYASTgWNhspvWZ5EKThp"];
        assert!(t.take_changes().contains(&agent));
        assert_eq!(t.tool("toolu_01F9LYASTgWNhspvWZ5EKThp").unwrap().status, Status::Running);
        assert_eq!(t.running_agents(), [("toolu_01F9LYASTgWNhspvWZ5EKThp".to_string(), "a0919da7b478e1877".to_string())]);
        for (i, l) in lines.iter().enumerate().take(notify).skip(launch + 1) {
            t.push_line(l, i as u64);
        }
        let before = t.take_changes();
        assert!(!before.contains(&agent), "unchanged until the notification");
        t.push_line(lines[notify], notify as u64);
        assert_eq!(t.take_changes(), vec![agent], "only the agent's row changed");
        assert_eq!(t.tool("toolu_01F9LYASTgWNhspvWZ5EKThp").unwrap().status, Status::Ok);
        assert!(t.take_changes().is_empty());
        assert!(t.running_agents().is_empty());
    }

    #[test]
    fn a_background_agent_without_notification_is_closed_from_its_metadata() {
        let mut t = Timeline::new("/w", "/home/me");
        let lines: Vec<&str> = RECORDED.lines().collect();
        let launch = lines.iter().position(|l| l.contains("Async agent launched")).unwrap();
        for (i, l) in lines.iter().enumerate().take(launch + 1) {
            t.push_line(l, i as u64);
        }
        t.take_changes();
        t.agent_finished("toolu_01F9LYASTgWNhspvWZ5EKThp");
        let tool = t.tool("toolu_01F9LYASTgWNhspvWZ5EKThp").unwrap();
        assert_eq!((tool.status, tool.note.as_str()), (Status::Ok, "Finished"));
        assert_eq!(t.take_changes().len(), 1);
        t.agent_finished("toolu_01F9LYASTgWNhspvWZ5EKThp"); // already done: nothing changes
        assert!(t.take_changes().is_empty());
    }

    #[test]
    fn items_are_valid_json_without_big_values() {
        let t = feed(RECORDED);
        let all = t.items_json(0..t.items.len());
        let v = json::parse(&all).expect("valid JSON");
        let Value::Arr(items) = v else { panic!("array") };
        assert_eq!(items.len(), t.items.len());
        assert_eq!(items[3].str_of("k"), "tool");
        assert_eq!(items[3].str_of("st"), "ok");
        assert!(!all.contains("originalFile") && !all.contains("iVBORw0KGgo") && !all.contains("def mul"), "no file contents");
        assert!(!all.contains("(thinking removed)"), "thinking stays hidden");
    }

    #[test]
    fn step_details_on_tap() {
        let lines: Vec<&str> = RECORDED.lines().collect();
        let t = feed(RECORDED);
        let line_of = |offset: u64| {
            let mut pos = 0u64;
            RECORDED.split_inclusive('\n').find(|l| {
                let here = pos;
                pos += l.len() as u64;
                here == offset
            })
        };
        let detail = |id: &str| {
            let tool = t.tool(id).unwrap();
            let d = tool_detail(line_of(tool.use_at).unwrap(), tool.result_at.and_then(line_of), id).unwrap();
            json::parse(&d).unwrap()
        };
        // Edit: the diff hunks.
        let edit = detail("toolu_011qywfUZFt6vbERU4NopfWz");
        assert_eq!(edit.str_of("name"), "Edit");
        let patch = edit.get("patch").unwrap().to_compact();
        assert!(patch.contains(r#""-    return a - b","+    return a + b""#), "{patch}");
        // Bash: the output.
        let bash = detail("toolu_01VctrfwT2QQFEfLRd6MsZti");
        assert!(bash.str_of("out").contains("all tests passed"), "{}", bash.to_compact());
        assert_eq!(bash.get("input").unwrap().str_of("command"), "python3 test_calc.py; echo \"exit=$?\"");
        // Blocked command: an error.
        let blocked = detail("toolu_01KSKGK62YA67Xkh7HXhgBzt");
        assert_eq!(blocked.get("error"), Some(&Value::Bool(true)));
        // Image read: its size, never the image.
        let img = detail("toolu_01BFEHY6qETeJgBUPyFGZGVk");
        assert_eq!(img.get("image").unwrap().to_compact(), r#"{"w":96,"h":96}"#);
        assert_eq!(img.get("out"), Some(&Value::Null));
        // A call without its result yet.
        let use_line = lines.iter().find(|l| l.contains("toolu_011qywfUZFt6vbERU4NopfWz") && l.contains("\"assistant\"")).unwrap();
        let running = json::parse(&tool_detail(use_line, None, "toolu_011qywfUZFt6vbERU4NopfWz").unwrap()).unwrap();
        assert_eq!(running.get("out"), Some(&Value::Null));
        assert!(tool_detail(use_line, None, "toolu_nope").is_none());
    }

    /// `RT_TRANSCRIPT=/path/to/session.jsonl cargo test --release -- --ignored --nocapture real_transcript`:
    /// how a real transcript reads (speed, item kinds, unrecognised lines).
    #[test]
    #[ignore]
    fn real_transcript() {
        let Ok(path) = std::env::var("RT_TRANSCRIPT") else { return };
        let text = std::fs::read_to_string(&path).unwrap();
        let start = std::time::Instant::now();
        let t = feed(&text);
        let full = start.elapsed();
        let last_mb = &text[text.len().saturating_sub(1 << 20)..];
        let last_mb = &last_mb[last_mb.find('\n').map(|i| i + 1).unwrap_or(0)..];
        let start = std::time::Instant::now();
        let tail = feed(last_mb);
        let tail_time = start.elapsed();
        let mut kinds = std::collections::BTreeMap::new();
        for it in &t.items {
            let k = match &it.kind {
                Kind::Tool(tool) => format!("tool:{}", tool.status.as_str()),
                other => format!("{other:?}").split([' ', '{', '(']).next().unwrap().to_string(),
            };
            *kinds.entry(k).or_insert(0) += 1;
        }
        let lines = text.lines().count();
        println!("{} MB, {lines} lines, {} recognised, {} items in {full:?}; last MB: {} items in {tail_time:?}", text.len() >> 20, t.recognised, t.items.len(), tail.items.len());
        println!("title {:?}, version {}, kinds {kinds:?}", t.title, t.version);
    }

    #[test]
    fn hidden_kinds_are_skipped_without_parsing() {
        assert!(!wanted(r#"{"type":"api-request-blob","sessionId":"x","content":"#)); // not even valid JSON
        assert!(!wanted(r#"{"type":"attachment","attachment":{}}"#));
        assert!(!wanted(r#"{"parentUuid":"0e1f","isSidechain":false,"type":"attachment","attachment":{"type":"skill_listing"}}"#));
        assert!(wanted(r#"{"parentUuid":null,"type":"user"}"#));
        assert!(wanted(r#"{"parentUuid":null,"isSidechain":false,"promptId":"p","type":"assistant","message":{}}"#));
        assert!(wanted(r#"{"type":"ai-title","aiTitle":"x"}"#));
    }

    #[test]
    fn odd_input_never_breaks_the_timeline() {
        let mut t = Timeline::new("/w", "/home/me");
        for line in [
            "",
            "not json",
            "{\"type\":\"user\"",
            r#"{"type":"user","message":{"content":42}}"#,
            r#"{"type":"user","promptSource":"typed","message":{"content":[{"type":"image"}]}}"#,
            r#"{"type":"assistant","message":{"content":"text instead of blocks"}}"#,
            r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"never-seen","content":"x"}]}}"#,
            r#"{"type":"something-new","payload":[1,2,3]}"#,
            r#"{"type":"system","subtype":"turn_duration","durationMs":"soon"}"#,
            r#"{"type":"user","message":{"content":"<task-notification><tool-use-id>missing</tool-use-id></task-notification>"}}"#,
        ] {
            t.push_line(line, 0);
        }
        assert_eq!(outline(&t), ["you: [1 image]"]);
    }

    #[test]
    fn written_files_count_their_lines_and_api_errors_show() {
        let mut t = Timeline::new("/w", "/home/me");
        t.push_line(r#"{"type":"assistant","timestamp":"t1","message":{"id":"m1","content":[{"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"/w/notes/a.md","content":"one\ntwo\nthree\n"}}]}}"#, 0);
        t.push_line(r#"{"type":"user","timestamp":"t2","message":{"content":[{"type":"tool_result","tool_use_id":"w1","content":"File created"}]},"toolUseResult":{"type":"create","filePath":"/w/notes/a.md","content":"one\ntwo\nthree\n","structuredPatch":[]}}"#, 100);
        t.push_line(r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"API Error: 529 overloaded"}]}}"#, 200);
        t.push_line(r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#, 300);
        t.push_line(r#"{"type":"system","subtype":"away_summary","content":"You fixed the tests."}"#, 400);
        assert_eq!(outline(&t), ["Write notes/a.md [ok] +3", "error: API Error: 529 overloaded", "note: Interrupted", "recap: You fixed the tests."]);
        assert_eq!(t.tool("w1").unwrap().end, "t2");
    }
}
