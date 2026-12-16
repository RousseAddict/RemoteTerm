//! Claude Code support.
//!
//! - `rt hook`: Claude Code's hooks run it for each event. Inside an rt session it reports what
//!   Claude is doing to the daemon (summarised: which tool, on what; never file contents or tool
//!   output). It prints nothing and always exits 0 quickly, so Claude behaves exactly as without
//!   rt; outside rt sessions, or when the daemon isn't running, it does nothing at all.
//! - `rt claude install / uninstall / status`: add or remove those hooks in the user's
//!   `~/.claude/settings.json`. Only the `hooks` entries rt owns are touched; the file is backed
//!   up first and the result is checked before it replaces the original.
use crate::client;
use crate::json::{self, Value};
use crate::paths::Paths;
use crate::proto::{self, HookEvent};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The hook events rt listens to (all exist in Claude Code 2.1, checked in its binary).
pub const EVENTS: &[&str] = &[
    "SessionStart",
    "StopFailure",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "Notification",
    "Stop",
    "SessionEnd",
];
/// Claude waits at most this long for `rt hook` (it normally takes a few milliseconds).
const HOOK_TIMEOUT: &str = "5";
/// Tools that stop and wait for the user even without a permission prompt.
pub const ASKING_TOOLS: &[&str] = &["AskUserQuestion", "ExitPlanMode"];
/// Longest string kept in a request shown on the phone (a Write's content, an Edit's text…).
const REQUEST_STRING_MAX: usize = 8000;
/// Largest request sent at all; beyond that only the summary is shown.
const REQUEST_MAX: usize = 64 * 1024;

// ---------------------------------------------------------------------------------------------
// rt hook

/// `rt hook`: report one hook event (JSON on stdin) to the daemon. Always returns 0.
pub fn run_hook(paths: &Paths) -> i32 {
    // Read the payload even when not needed, so Claude never writes into a closed pipe.
    let mut input = Vec::new();
    let _ = io::stdin().take(16 << 20).read_to_end(&mut input);
    let Some(target) = std::env::var("RT_SESSION").ok().filter(|s| !s.is_empty()) else { return 0 };
    let Ok(v) = json::parse(&String::from_utf8_lossy(&input)) else { return 0 };
    let ev = event_from_json(&target, &v);
    if ev.event.is_empty() {
        return 0;
    }
    if let Ok(mut sock) = client::connect(paths) {
        let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
        // Wait for the daemon's answer so successive events are processed in order.
        if proto::write_frame(&mut sock, proto::HOOK, &ev.encode()).is_ok() {
            let _ = proto::read_frame(&mut sock);
        }
    }
    0
}

pub fn event_from_json(target: &str, v: &Value) -> HookEvent {
    let event = v.str_of("hook_event_name");
    let activity = match v.get("tool_input") {
        Some(input) => tool_summary(v.str_of("tool_name"), input, v.str_of("cwd")),
        None if !v.str_of("tool_name").is_empty() => v.str_of("tool_name").to_string(),
        None => String::new(),
    };
    let detail = match event {
        "UserPromptSubmit" => v.str_of("prompt"),
        "Notification" => v.str_of("message"),
        "Stop" => v.str_of("last_assistant_message"),
        _ => "",
    };
    let tool = v.str_of("tool_name");
    // The full request is only needed when Claude waits for the user about it.
    let waits = event == "PermissionRequest" || (event == "PreToolUse" && ASKING_TOOLS.contains(&tool));
    let request = match (waits, v.get("tool_input")) {
        (true, Some(input)) => {
            let mut input = input.clone();
            input.cap_strings(REQUEST_STRING_MAX);
            let text = input.to_compact();
            if text.len() <= REQUEST_MAX { text } else { String::new() }
        }
        _ => String::new(),
    };
    let error = ["error", "error_type", "reason", "message"].iter().map(|k| v.str_of(k)).find(|s| !s.is_empty()).unwrap_or("");
    HookEvent {
        target: target.to_string(),
        event: event.to_string(),
        kind: v.str_of("notification_type").to_string(),
        activity,
        detail: snippet(detail, 300),
        mode: v.str_of("permission_mode").to_string(),
        cwd: v.str_of("cwd").to_string(),
        transcript: v.str_of("transcript_path").to_string(),
        tool: tool.to_string(),
        request,
        background: match v.get("background_tasks") {
            Some(Value::Arr(tasks)) => tasks.len() as u32,
            _ => 0,
        },
        error: if event == "StopFailure" { snippet(error, 200) } else { String::new() },
    }
}

/// One line of at most `max` characters.
pub fn snippet(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        flat.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
    }
}

/// `Bash: npm test`, `Edit: src/app.ts` (paths relative to Claude's folder), `WebFetch: https://…`.
pub fn tool_summary(tool: &str, input: &Value, cwd: &str) -> String {
    let path = |key: &str| {
        let p = input.str_of(key);
        match p.strip_prefix(cwd).and_then(|r| r.strip_prefix('/')) {
            Some(rel) if !cwd.is_empty() && !rel.is_empty() => rel.to_string(),
            _ => p.to_string(),
        }
    };
    let detail = match tool {
        "Bash" => input.str_of("command").to_string(),
        "Read" | "Write" | "Edit" | "MultiEdit" => path("file_path"),
        "NotebookEdit" => path("notebook_path"),
        "Glob" | "Grep" => input.str_of("pattern").to_string(),
        "WebFetch" => input.str_of("url").to_string(),
        "WebSearch" => input.str_of("query").to_string(),
        "Task" | "Agent" => input.str_of("description").to_string(),
        "AskUserQuestion" => match input.get("questions") {
            Some(Value::Arr(qs)) => qs.first().map(|q| q.str_of("question").to_string()).unwrap_or_default(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    let detail = snippet(&detail, 160);
    if detail.is_empty() { tool.to_string() } else { format!("{tool}: {detail}") }
}

/// True if the screen shows one of Claude's numbered choice menus (permission prompt, question,
/// plan approval): the highlighted option is drawn as `❯ 1. Yes`, or the cursor is on the Submit
/// line of a multi-select question.
pub fn shows_choice_menu(screen: &str) -> bool {
    choice_menu(screen).is_some()
}

/// True if Claude is busy: "esc to interrupt" in its status bar, or its spinner line. A narrow
/// screen (the phone sets the size) cuts the status bar to "· e…", so the spinner counts too.
pub fn shows_busy(screen: &str) -> bool {
    screen.contains("to interrupt") || screen.lines().any(is_spinner)
}

/// Claude's spinner line, at the left edge: "✶ Envisioning… (37s · ↓ 3.0k tokens)", "✻ Mulling…",
/// "✻ Compacting conversation…". A finished turn reads "✻ Sautéed for 1m 59s" (no "…" after
/// words only), and Claude's replies and tool output are indented, so they never match.
fn is_spinner(line: &str) -> bool {
    let mut chars = line.chars();
    if !matches!(chars.next(), Some('·' | '✢' | '✳' | '✶' | '✻' | '✽' | '*')) || chars.next() != Some(' ') {
        return false;
    }
    let rest = chars.as_str();
    let label = rest.split(" (").next().unwrap_or("").trim_end();
    let Some(words) = label.strip_suffix('…') else { return false };
    words.chars().next().is_some_and(char::is_alphabetic) && words.chars().all(|c| c.is_alphabetic() || c == ' ')
}

/// One of Claude's choice menus as shown on screen: the options and a signature of them. An
/// answer carries the signature it was made for, and is typed only if the same menu is still
/// on screen (a late tap must never answer a newer question).
///
/// A multi-select question (AskUserQuestion) draws check boxes: a digit ticks or unticks its
/// option without moving the cursor, and the answer goes with Enter on the "Submit" (or "Next")
/// line under the options. Its "Type something" option takes your own words once the cursor is
/// on it. Rows count the options and that line, top to bottom, to move the cursor with arrows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Menu {
    /// (key, label), the label without its check box.
    pub options: Vec<(String, String)>,
    pub sig: String,
    /// Same order as `options`: None without a check box, Some(ticked) with one.
    pub boxes: Vec<Option<bool>>,
    /// The option for your own words ("Type something."), while it is still empty.
    pub free: Option<String>,
    /// Same order as `options`: the row of each.
    pub rows: Vec<usize>,
    pub cursor: usize,
    /// The row of the "Submit"/"Next" line of a multi-select question.
    pub submit: Option<usize>,
}

impl Menu {
    pub fn multi(&self) -> bool {
        self.boxes.iter().any(Option::is_some)
    }

    fn index(&self, key: &str) -> Option<usize> {
        self.options.iter().position(|(k, _)| k == key)
    }

    pub fn label(&self, key: &str) -> Option<&str> {
        self.index(key).map(|i| self.options[i].1.as_str())
    }

    /// Some(ticked) for an option with a check box, None otherwise (or no such option).
    pub fn ticked(&self, key: &str) -> Option<bool> {
        self.index(key).and_then(|i| self.boxes[i])
    }

    pub fn row(&self, key: &str) -> Option<usize> {
        self.index(key).map(|i| self.rows[i])
    }
}

/// "[ ] Cheese" → ("Cheese", Some(false)), "[✔] Cheese" → ("Cheese", Some(true)).
fn check_box(label: &str) -> (String, Option<bool>) {
    for (mark, on) in [("[ ] ", false), ("[✔] ", true), ("[✓] ", true), ("[x] ", true), ("[X] ", true)] {
        if let Some(rest) = label.strip_prefix(mark) {
            return (rest.trim().to_string(), Some(on));
        }
    }
    (label.to_string(), None)
}

fn parse_option(t: &str) -> Option<(String, String)> {
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let label = t[digits.len()..].strip_prefix(". ")?.trim();
    (!label.is_empty()).then(|| (digits, label.to_string()))
}

/// The last choice menu on screen (needs the "❯" highlight), wrapped option lines joined.
pub fn choice_menu(screen: &str) -> Option<Menu> {
    let lines: Vec<&str> = screen.lines().collect();
    let mut m = Menu::default();
    let mut marked = false;
    let mut in_run = false;
    for line in &lines[lines.len().saturating_sub(25)..] {
        let t = line.trim_start().trim_start_matches(['│', '|']).trim_start().trim_end_matches(['│', '|']).trim_end();
        let (selected, rest) = match t.strip_prefix('❯') {
            Some(r) => (true, r.trim_start()),
            None => (false, t),
        };
        let row = m.rows.len() + usize::from(m.submit.is_some());
        if let Some((key, label)) = parse_option(rest) {
            if key == "1" {
                m = Menu::default();
                marked = false;
            }
            let row = m.rows.len() + usize::from(m.submit.is_some());
            if selected {
                marked = true;
                m.cursor = row;
            }
            let (label, ticked) = check_box(&label);
            m.options.push((key, label));
            m.boxes.push(ticked);
            m.rows.push(row);
            in_run = true;
        } else if in_run && m.multi() && m.submit.is_none() && matches!(rest, "Submit" | "Next") {
            if selected {
                marked = true;
                m.cursor = row;
            }
            m.submit = Some(row);
            in_run = false;
        } else if in_run && !t.is_empty() && line.starts_with("     ") && !t.starts_with("Esc") {
            if let Some(last) = m.options.last_mut() {
                last.1.push(' ');
                last.1.push_str(t);
            }
        } else {
            in_run = false;
        }
    }
    if !marked || m.options.is_empty() {
        return None;
    }
    m.free = m.options.iter().find(|(_, l)| l == "Type something." || l == "Type something").map(|(k, _)| k.clone());
    // FNV-1a over the options (not their ticks: ticking is part of answering): cheap and stable.
    let mut h: u64 = 0xcbf29ce484222325;
    for (k, l) in &m.options {
        for b in k.bytes().chain([b':']).chain(l.bytes()).chain([b'\n']) {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
    }
    m.sig = format!("{h:016x}");
    Some(m)
}

/// The permission mode shown in Claude's status line ("manual mode", "auto mode",
/// "accept edits", "plan mode", "bypass permissions"), if visible.
pub fn screen_mode(screen: &str) -> Option<String> {
    screen.lines().rev().take(6).find_map(|l| {
        let t = l.trim();
        let end = t.find(" on")?;
        let head = &t[..end];
        let phrase: String = head.trim_start_matches(|c: char| !c.is_ascii_alphabetic()).to_string();
        let ok = ["mode", "edits", "permissions"].iter().any(|w| phrase.ends_with(w));
        (ok && phrase.len() < 30).then_some(phrase)
    })
}

// ---------------------------------------------------------------------------------------------
// rt claude install / uninstall / status

pub fn settings_path() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    home.join(".claude").join("settings.json")
}

/// The command written into Claude's settings: the installed rt if present.
pub fn hook_command(paths: &Paths, exe: &Path) -> String {
    let bin = if paths.installed_bin().exists() { paths.installed_bin() } else { exe.to_path_buf() };
    let bin = bin.display().to_string();
    if bin.contains([' ', '\'', '"', '$', '\\']) { format!("'{}' hook", bin.replace('\'', "'\\''")) } else { format!("{bin} hook") }
}

fn is_ours(hook: &Value) -> bool {
    let c = hook.str_of("command").trim();
    c == "rt hook" || c.ends_with("/rt hook") || c.ends_with("/rt' hook")
}

fn obj_entry<'a>(v: &'a mut Value, key: &str, default: Value) -> Option<&'a mut Value> {
    let Value::Obj(items) = v else { return None };
    if !items.iter().any(|(k, _)| k == key) {
        items.push((key.to_string(), default));
    }
    items.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Events (from [`EVENTS`]) that already run rt's hook.
pub fn installed_events(settings: &Value) -> Vec<&'static str> {
    EVENTS
        .iter()
        .copied()
        .filter(|ev| match settings.get("hooks").and_then(|h| h.get(ev)) {
            Some(Value::Arr(groups)) => groups.iter().any(|g| matches!(g.get("hooks"), Some(Value::Arr(hs)) if hs.iter().any(is_ours))),
            _ => false,
        })
        .collect()
}

/// Add rt's hook to every event that doesn't have it yet. Returns the events added.
pub fn add_hooks(settings: &mut Value, command: &str) -> Result<Vec<&'static str>, String> {
    let missing: Vec<&'static str> = EVENTS.iter().copied().filter(|ev| !installed_events(settings).contains(ev)).collect();
    if missing.is_empty() {
        return Ok(missing);
    }
    let hooks = obj_entry(settings, "hooks", Value::Obj(Vec::new())).ok_or("the settings file is not a JSON object")?;
    if !matches!(hooks, Value::Obj(_)) {
        return Err("\"hooks\" in the settings file is not an object".into());
    }
    for ev in &missing {
        let groups = obj_entry(hooks, ev, Value::Arr(Vec::new())).ok_or("bad hooks object")?;
        let Value::Arr(groups) = groups else { return Err(format!("\"hooks.{ev}\" is not a list")) };
        groups.push(Value::Obj(vec![(
            "hooks".into(),
            Value::Arr(vec![Value::Obj(vec![
                ("type".into(), Value::Str("command".into())),
                ("command".into(), Value::Str(command.into())),
                ("timeout".into(), Value::Num(HOOK_TIMEOUT.into())),
            ])]),
        )]));
    }
    Ok(missing)
}

/// The permission rule that lets Claude read the photos sent from a phone without asking each
/// time: `Read(~/.rt/uploads/**)` (Claude Code's syntax: `~/` is the home folder, `//` the root).
pub fn uploads_rule(uploads: &Path, home: &str) -> String {
    let dir = uploads.to_string_lossy();
    match dir.strip_prefix(home.trim_end_matches('/')) {
        Some(rel) if !home.is_empty() && rel.starts_with('/') => format!("Read(~{rel}/**)"),
        _ => format!("Read(/{dir}/**)"),
    }
}

fn allow_list(settings: &Value) -> Option<&Vec<Value>> {
    match settings.get("permissions").and_then(|p| p.get("allow")) {
        Some(Value::Arr(list)) => Some(list),
        _ => None,
    }
}

pub fn has_allow(settings: &Value, rule: &str) -> bool {
    allow_list(settings).is_some_and(|l| l.iter().any(|v| v.as_str() == Some(rule)))
}

/// Add `rule` to `permissions.allow`. Returns false if it was already there.
pub fn add_allow(settings: &mut Value, rule: &str) -> Result<bool, String> {
    if has_allow(settings, rule) {
        return Ok(false);
    }
    let perms = obj_entry(settings, "permissions", Value::Obj(Vec::new())).ok_or("the settings file is not a JSON object")?;
    if !matches!(perms, Value::Obj(_)) {
        return Err("\"permissions\" in the settings file is not an object".into());
    }
    match obj_entry(perms, "allow", Value::Arr(Vec::new())) {
        Some(Value::Arr(list)) => list.push(Value::Str(rule.into())),
        _ => return Err("\"permissions.allow\" in the settings file is not a list".into()),
    }
    Ok(true)
}

/// Remove `rule` from `permissions.allow` (and the list or `permissions` if that empties them).
pub fn remove_allow(settings: &mut Value, rule: &str) -> bool {
    let Some(perms) = settings.get_mut("permissions") else { return false };
    let Some(Value::Arr(list)) = perms.get_mut("allow") else { return false };
    let before = list.len();
    list.retain(|v| v.as_str() != Some(rule));
    let removed = list.len() < before;
    if removed && list.is_empty()
        && let Value::Obj(items) = perms
    {
        items.retain(|(k, _)| k != "allow");
    }
    if matches!(settings.get("permissions"), Some(Value::Obj(items)) if items.is_empty())
        && let Value::Obj(items) = settings
    {
        items.retain(|(k, _)| k != "permissions");
    }
    removed
}

/// Remove rt's hooks (and only them). Returns how many were removed.
pub fn remove_hooks(settings: &mut Value) -> usize {
    let mut removed = 0;
    let Some(Value::Obj(events)) = settings.get_mut("hooks") else { return 0 };
    for (_, groups) in events.iter_mut() {
        let Value::Arr(groups) = groups else { continue };
        for g in groups.iter_mut() {
            if let Some(Value::Arr(hs)) = g.get_mut("hooks") {
                let before = hs.len();
                hs.retain(|h| !is_ours(h));
                removed += before - hs.len();
            }
        }
        // Drop the groups rt emptied (and only those).
        groups.retain(|g| !matches!(g.get("hooks"), Some(Value::Arr(hs)) if hs.is_empty()));
    }
    events.retain(|(_, groups)| !matches!(groups, Value::Arr(g) if g.is_empty()));
    if events.is_empty()
        && let Value::Obj(items) = settings
    {
        items.retain(|(k, _)| k != "hooks");
    }
    removed
}

fn read_settings(path: &Path) -> io::Result<(Value, Option<String>)> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let v = json::parse(&text).map_err(|e| io::Error::other(format!("{}: {e} (nothing changed)", path.display())))?;
            if !matches!(v, Value::Obj(_)) {
                return Err(io::Error::other(format!("{} is not a JSON object (nothing changed)", path.display())));
            }
            Ok((v, Some(text)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((Value::Obj(Vec::new()), None)),
        Err(e) => Err(e),
    }
}

/// Write the new settings safely: check it reads back identically, keep a backup of the file as
/// it was before rt's first change (`settings.json.rt-backup`), keep its permissions, replace
/// atomically.
fn write_settings(path: &Path, v: &Value, original: Option<&str>) -> io::Result<()> {
    let text = v.to_pretty() + "\n";
    if json::parse(&text).as_ref() != Ok(v) {
        return Err(io::Error::other("internal error: the new settings don't read back the same (nothing changed)"));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mode = fs::metadata(path).map(|m| m.permissions().mode()).unwrap_or(0o644);
    // The backup is the file as it was before rt first touched it: never overwritten.
    let backup = path.with_file_name("settings.json.rt-backup");
    if let Some(orig) = original
        && !backup.exists()
    {
        fs::write(&backup, orig)?;
    }
    let tmp = path.with_file_name("settings.json.rt-tmp");
    fs::write(&tmp, &text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)
}

/// Install rt's hooks and the photo rule (`rule`, see [`uploads_rule`]). Returns the events added
/// (empty if already installed) and whether the rule was added.
pub fn install(path: &Path, command: &str, rule: &str) -> io::Result<(Vec<&'static str>, bool)> {
    let (mut v, original) = read_settings(path)?;
    let nothing = |e: String| io::Error::other(format!("{}: {e} (nothing changed)", path.display()));
    let added = add_hooks(&mut v, command).map_err(nothing)?;
    let rule_added = add_allow(&mut v, rule).map_err(nothing)?;
    if !added.is_empty() || rule_added {
        write_settings(path, &v, original.as_deref())?;
    }
    Ok((added, rule_added))
}

/// Remove rt's hooks and its photo rule. Returns how many hooks were removed and whether the
/// rule was.
pub fn uninstall(path: &Path, rule: &str) -> io::Result<(usize, bool)> {
    let (mut v, original) = read_settings(path)?;
    let n = remove_hooks(&mut v);
    let rule_removed = remove_allow(&mut v, rule);
    if n > 0 || rule_removed {
        write_settings(path, &v, original.as_deref())?;
    }
    Ok((n, rule_removed))
}

/// Events with rt's hook, and whether the photo rule is there.
pub fn status(path: &Path, rule: &str) -> io::Result<(Vec<&'static str>, bool)> {
    read_settings(path).map(|(v, _)| (installed_events(&v), has_allow(&v, rule)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries() {
        let input = json::parse(r#"{"command": "npm   test\n--watch", "file_path": "/p/src/a.rs"}"#).unwrap();
        assert_eq!(tool_summary("Bash", &input, "/p"), "Bash: npm test --watch");
        assert_eq!(tool_summary("Edit", &input, "/p"), "Edit: src/a.rs");
        assert_eq!(tool_summary("Edit", &input, "/other"), "Edit: /p/src/a.rs");
        assert_eq!(tool_summary("mcp__x__y", &input, "/p"), "mcp__x__y");
        assert_eq!(snippet("a\n b", 10), "a b");
        assert_eq!(snippet("abcdef", 4), "abc…");
    }

    #[test]
    fn hook_payload_to_event() {
        let v = json::parse(
            r#"{"hook_event_name":"PostToolUse","cwd":"/p","permission_mode":"default",
                "tool_name":"Write","tool_input":{"file_path":"/p/one.txt","content":"secret"},"tool_response":{"x":"output"}}"#,
        )
        .unwrap();
        let ev = event_from_json("3", &v);
        assert_eq!((ev.target.as_str(), ev.event.as_str(), ev.activity.as_str(), ev.mode.as_str()), ("3", "PostToolUse", "Write: one.txt", "default"));
        let dbg = format!("{ev:?}");
        assert!(!dbg.contains("secret") && !dbg.contains("output"), "contents and tool output never leave the hook outside a pending request");
    }

    #[test]
    fn menus_from_the_real_dialog() {
        // As drawn by Claude Code 2.1.322 at 100 columns.
        let screen = " Do you want to create six.txt?\n ❯ 1. Yes\n   2. Yes, and switch to accept edits (auto-approve file edits and common file commands) for this\n      session (shift+tab)\n   3. No\n\n Esc to cancel · Tab to amend\n";
        let m = choice_menu(screen).unwrap();
        assert_eq!(m.options.len(), 3);
        assert_eq!(m.options[0], ("1".to_string(), "Yes".to_string()));
        assert!(m.options[1].1.ends_with("for this session (shift+tab)"), "{:?}", m.options[1]);
        assert_eq!(m.options[2].1, "No");
        let other = choice_menu(&screen.replace("six.txt", "seven.txt")).unwrap();
        assert_eq!(m.sig, other.sig, "same options, same signature");
        let changed = choice_menu(&screen.replace("3. No", "3. No, stop")).unwrap();
        assert_ne!(m.sig, changed.sig);
        assert!(choice_menu("1. Install\n2. Test\n❯ Create a file\n").is_none());
        assert_eq!(screen_mode("──────\n  ⏸ manual mode on · ? for shortcuts\n").as_deref(), Some("manual mode"));
        assert_eq!(screen_mode("  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents").as_deref(), Some("auto mode"));
        assert_eq!(screen_mode("  ⏵⏵ accept edits on (shift+tab to cycle)").as_deref(), Some("accept edits"));
        assert_eq!(screen_mode("plain shell $ echo turn it on"), None);
    }

    #[test]
    fn question_menus_from_the_real_dialog() {
        // AskUserQuestion as drawn by Claude Code 2.1.322 at 110 columns.
        let single = "☐ Color\nPick a color\n❯ 1. Red\n     A bold, warm color that stands out.\n  2. Green\n     A calm, natural color.\n  3. Blue\n     A cool, steady color.\n  4. Type something.                     \n──────────\n  5. Chat about this\nEnter to select · ↑/↓ to navigate · Esc to cancel\n";
        let m = choice_menu(single).unwrap();
        assert_eq!(m.options.len(), 5);
        assert_eq!(m.options[0].1, "Red A bold, warm color that stands out.");
        assert!(!m.multi());
        assert_eq!((m.free.as_deref(), m.submit, m.cursor), (Some("4"), None, 0));

        let multi = "←  ☒ Color  ☐ Toppings  ✔ Submit  →\nWhich toppings?\n❯ 1. [✔] Cheese\n         Melted mozzarella.\n  2. [ ] Olives\n         Briny, salty bites.\n  3. [✔] Basil\n         Fresh herb.\n  4. [ ] Type something\n     Submit                     \n──────────\n  5. Chat about this\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel\n";
        let m = choice_menu(multi).unwrap();
        assert!(m.multi());
        assert_eq!(m.options.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["1", "2", "3", "4", "5"]);
        assert_eq!(m.options[3].1, "Type something", "the Submit line is not part of the last option");
        assert_eq!(m.boxes, [Some(true), Some(false), Some(true), Some(false), None]);
        assert_eq!((m.free.as_deref(), m.submit, m.row("5"), m.cursor), (Some("4"), Some(4), Some(5), 0));
        let unticked = choice_menu(&multi.replace("[✔]", "[ ]")).unwrap();
        assert_eq!(m.sig, unticked.sig, "ticking is answering, not a new question");
        assert_ne!(m.sig, choice_menu(single).unwrap().sig);

        let on_submit = multi.replace("❯ 1.", "  1.").replace("     Submit", "❯    Submit");
        let m = choice_menu(&on_submit).expect("the cursor on Submit is still the menu");
        assert_eq!(m.cursor, 4);
        assert!(shows_choice_menu(&on_submit), "Claude still waits while the cursor is on Submit");

        let typed = multi.replace("4. [ ] Type something", "4. [✔] Mushrooms");
        assert_eq!(choice_menu(&typed).unwrap().free, None, "your words are already there");
        assert!(choice_menu("Pick one\n  1. Red\n  2. Blue\n     Submit\n").is_none(), "no cursor, no menu");
    }

    #[test]
    fn requests_travel_only_when_claude_waits() {
        let perm = json::parse(r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf build"}}"#).unwrap();
        assert_eq!(event_from_json("1", &perm).request, r#"{"command":"rm -rf build"}"#);
        let pre = json::parse(r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#).unwrap();
        assert_eq!(event_from_json("1", &pre).request, "", "ordinary tool calls stay summarised");
        let ask = json::parse(r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[]}}"#).unwrap();
        assert!(!event_from_json("1", &ask).request.is_empty());
        let fail = json::parse(r#"{"hook_event_name":"StopFailure","error":"rate_limit"}"#).unwrap();
        assert_eq!(event_from_json("1", &fail).error, "rate_limit");
    }

    #[test]
    fn choice_menu_detection() {
        let dialog = "Do you want to create one.txt?\n ❯ 1. Yes\n   2. Yes, allow all edits\n   3. No, and tell Claude what to do differently (esc)\n";
        assert!(shows_choice_menu(dialog));
        assert!(!shows_choice_menu("Steps:\n1. Install\n2. Test\n❯ Create a file five.txt\n"), "plain lists and the prompt are not menus");
        assert!(shows_busy("✻ Thinking… (3s · esc to interrupt)"));
    }

    #[test]
    fn busy_detection_survives_a_narrow_screen() {
        let phone = "✻ Mulling… (thinking with xhigh effort)\n\n─────\n❯ \n─────\n  ⏵⏵ auto mode on (shift+tab to cycle) · e…\n";
        assert!(shows_busy(phone), "the status bar is cut before \"esc to interrupt\"");
        assert!(shows_busy("✶ Envisioning… (37s · ↓ 3.0k tokens · thought for 2s)\n"));
        assert!(shows_busy("✢ Compacting conversation…\n"));
        assert!(shows_busy("· Envisioni…\n"), "the verb itself cut short");
        assert!(!shows_busy("✻ Sautéed for 1m 59s · done 11:45 PM\n❯ \n  ⏵⏵ auto mode on (shift+tab to cycle)\n"), "a finished turn");
        assert!(!shows_busy("✻ Worked for 1m…\n"), "a finished turn cut short");
        assert!(!shows_busy("⏺ Done.\n  ✻ Mulling… (thinking)\n"), "quoted in Claude's reply (indented)");
        assert!(!shows_busy("※ recap: Next, tick App Privacy…\n"));
    }

    #[test]
    fn install_and_uninstall_touch_only_our_hooks() {
        let original = r#"{"env": {"A": "1"}, "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}, "n": 1.0}"#;
        let mut v = json::parse(original).unwrap();
        let added = add_hooks(&mut v, "/Users/x/.rt/bin/rt hook").unwrap();
        assert_eq!(added.len(), EVENTS.len());
        assert_eq!(installed_events(&v).len(), EVENTS.len());
        assert!(add_hooks(&mut v, "/Users/x/.rt/bin/rt hook").unwrap().is_empty(), "idempotent");
        let stop = v.get("hooks").unwrap().get("Stop").unwrap();
        assert!(matches!(stop, Value::Arr(g) if g.len() == 2), "the user's own Stop hook is kept");

        assert_eq!(remove_hooks(&mut v), EVENTS.len());
        assert_eq!(v, json::parse(original).unwrap(), "uninstall restores the original exactly");

        let mut empty = json::parse("{}").unwrap();
        add_hooks(&mut empty, "rt hook").unwrap();
        remove_hooks(&mut empty);
        assert_eq!(empty, json::parse("{}").unwrap());
    }

    #[test]
    fn the_photo_rule_follows_claude_codes_path_syntax() {
        assert_eq!(uploads_rule(Path::new("/Users/me/.rt/uploads"), "/Users/me"), "Read(~/.rt/uploads/**)");
        assert_eq!(uploads_rule(Path::new("/tmp/rt/uploads"), "/Users/me"), "Read(//tmp/rt/uploads/**)");
        assert_eq!(uploads_rule(Path::new("/Users/meme/x"), "/Users/me"), "Read(//Users/meme/x/**)");
        // Other allow rules stay; rt's goes away cleanly.
        let mut v = json::parse(r#"{"permissions":{"allow":["Bash(ls:*)"],"deny":[]}}"#).unwrap();
        assert!(add_allow(&mut v, "Read(~/.rt/uploads/**)").unwrap());
        assert!(!add_allow(&mut v, "Read(~/.rt/uploads/**)").unwrap());
        assert!(remove_allow(&mut v, "Read(~/.rt/uploads/**)"));
        assert_eq!(v, json::parse(r#"{"permissions":{"allow":["Bash(ls:*)"],"deny":[]}}"#).unwrap());
        assert!(add_allow(&mut json::parse(r#"{"permissions":{"allow":"x"}}"#).unwrap(), "r").is_err());
    }

    #[test]
    fn install_writes_a_backup_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("rt-claude-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{\n  \"model\": \"opus\",\n  \"x\": [1, 2.50]\n}\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        const RULE: &str = "Read(~/.rt/uploads/**)";
        let (added, rule) = install(&path, "/r/rt hook", RULE).unwrap();
        assert_eq!((added.len(), rule), (EVENTS.len(), true));
        assert_eq!(install(&path, "/r/rt hook", RULE).unwrap(), (vec![], false), "already installed");
        let after = json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after.str_of("model"), "opus");
        assert_eq!(after.get("x"), Some(&Value::Arr(vec![Value::Num("1".into()), Value::Num("2.50".into())])));
        assert!(has_allow(&after, RULE));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "permissions kept");
        assert!(fs::read_to_string(dir.join("settings.json.rt-backup")).unwrap().contains("opus"));
        assert_eq!(uninstall(&path, RULE).unwrap(), (EVENTS.len(), true));
        install(&path, "/r/rt hook", RULE).unwrap();
        let backup = fs::read_to_string(dir.join("settings.json.rt-backup")).unwrap();
        assert!(!backup.contains("rt hook"), "the backup stays the pre-rt file: {backup}");
        assert_eq!(uninstall(&path, RULE).unwrap(), (EVENTS.len(), true));
        assert_eq!(status(&path, RULE).unwrap(), (vec![], false));
        let restored = json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(restored, json::parse("{\"model\": \"opus\", \"x\": [1, 2.50]}").unwrap(), "no empty permissions left behind");
        let _ = fs::remove_dir_all(&dir);
    }
}
