//! Claude Code support (M3).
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
    HookEvent {
        target: target.to_string(),
        event: event.to_string(),
        kind: v.str_of("notification_type").to_string(),
        activity,
        detail: snippet(detail, 300),
        mode: v.str_of("permission_mode").to_string(),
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
/// plan approval): the highlighted option is drawn as `❯ 1. Yes`.
pub fn shows_choice_menu(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let tail = &lines[lines.len().saturating_sub(20)..];
    tail.iter().any(|l| {
        let t = l.trim_start().trim_start_matches(['│', '|']).trim_start();
        t.strip_prefix('❯').is_some_and(|r| {
            let r = r.trim_start();
            r.chars().next().is_some_and(|c| c.is_ascii_digit()) && r.contains(". ")
        })
    })
}

/// True if Claude's status line says it is busy ("… esc to interrupt").
pub fn shows_busy(screen: &str) -> bool {
    screen.contains("to interrupt")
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

/// Write the new settings safely: check it reads back identically, back up the old file next to
/// it (`settings.json.rt-backup`), keep its permissions, replace atomically.
fn write_settings(path: &Path, v: &Value, original: Option<&str>) -> io::Result<()> {
    let text = v.to_pretty() + "\n";
    if json::parse(&text).as_ref() != Ok(v) {
        return Err(io::Error::other("internal error: the new settings don't read back the same (nothing changed)"));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mode = fs::metadata(path).map(|m| m.permissions().mode()).unwrap_or(0o644);
    if let Some(orig) = original {
        fs::write(path.with_file_name("settings.json.rt-backup"), orig)?;
    }
    let tmp = path.with_file_name("settings.json.rt-tmp");
    fs::write(&tmp, &text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)
}

/// Install rt's hooks. Returns the events added (empty if already installed).
pub fn install(path: &Path, command: &str) -> io::Result<Vec<&'static str>> {
    let (mut v, original) = read_settings(path)?;
    let added = add_hooks(&mut v, command).map_err(|e| io::Error::other(format!("{}: {e} (nothing changed)", path.display())))?;
    if !added.is_empty() {
        write_settings(path, &v, original.as_deref())?;
    }
    Ok(added)
}

/// Remove rt's hooks. Returns how many were removed.
pub fn uninstall(path: &Path) -> io::Result<usize> {
    let (mut v, original) = read_settings(path)?;
    let n = remove_hooks(&mut v);
    if n > 0 {
        write_settings(path, &v, original.as_deref())?;
    }
    Ok(n)
}

pub fn status(path: &Path) -> io::Result<Vec<&'static str>> {
    read_settings(path).map(|(v, _)| installed_events(&v))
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
            r#"{"hook_event_name":"PermissionRequest","cwd":"/p","permission_mode":"default",
                "tool_name":"Write","tool_input":{"file_path":"/p/one.txt","content":"secret"}}"#,
        )
        .unwrap();
        let ev = event_from_json("3", &v);
        assert_eq!((ev.target.as_str(), ev.event.as_str(), ev.activity.as_str(), ev.mode.as_str()), ("3", "PermissionRequest", "Write: one.txt", "default"));
        assert!(!format!("{ev:?}").contains("secret"), "file contents never leave the hook");
    }

    #[test]
    fn choice_menu_detection() {
        let dialog = "Do you want to create one.txt?\n ❯ 1. Yes\n   2. Yes, allow all edits\n   3. No, and tell Claude what to do differently (esc)\n";
        assert!(shows_choice_menu(dialog));
        assert!(!shows_choice_menu("Steps:\n1. Install\n2. Test\n❯ Create a file five.txt\n"), "plain lists and the prompt are not menus");
        assert!(shows_busy("✻ Thinking… (3s · esc to interrupt)"));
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
    fn install_writes_a_backup_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("rt-claude-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{\n  \"model\": \"opus\",\n  \"x\": [1, 2.50]\n}\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(install(&path, "/r/rt hook").unwrap().len(), EVENTS.len());
        assert!(install(&path, "/r/rt hook").unwrap().is_empty());
        let after = json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after.str_of("model"), "opus");
        assert_eq!(after.get("x"), Some(&Value::Arr(vec![Value::Num("1".into()), Value::Num("2.50".into())])));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "permissions kept");
        assert!(fs::read_to_string(dir.join("settings.json.rt-backup")).unwrap().contains("opus"));
        assert_eq!(uninstall(&path).unwrap(), EVENTS.len());
        assert_eq!(status(&path).unwrap().len(), 0);
        let restored = json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(restored, json::parse("{\"model\": \"opus\", \"x\": [1, 2.50]}").unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
