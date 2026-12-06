//! End-to-end tests of the Claude Code support: `rt hook` driving session states, and
//! `rt claude install/uninstall` editing Claude's settings.
mod common;

use common::*;
use std::fs;
use std::thread;
use std::time::{Duration, Instant};

/// The Claude fields of a session in `LIST`: state, since, activity, detail, mode.
fn claude_of(env: &TestEnv, id: &str) -> Vec<String> {
    env.sessions()
        .into_iter()
        .find(|l| l.split('\t').nth(1) == Some(id))
        .map(|l| l.split('\t').skip(9).take(5).map(String::from).collect())
        .unwrap_or_default()
}

fn state_of(env: &TestEnv, id: &str) -> String {
    claude_of(env, id).first().cloned().unwrap_or_default()
}

/// Run `rt hook` like Claude Code does, inside rt session `id`.
fn hook(env: &TestEnv, id: &str, payload: &str) {
    let start = Instant::now();
    let out = env.rt_with(&["hook"], payload, &[("RT_SESSION", id)]);
    assert!(out.status.success());
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "rt hook must print nothing (Claude would read it)");
    assert!(start.elapsed() < Duration::from_secs(2), "rt hook must be quick");
}

#[test]
fn hook_does_nothing_outside_rt_or_without_the_daemon() {
    let env = TestEnv::new("hook-noop");
    let payload = r#"{"hook_event_name":"Stop","last_assistant_message":"hi"}"#;
    for extra in [vec![], vec![("RT_SESSION", "1")]] {
        let out = env.rt_with(&["hook"], payload, &extra);
        assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    }
    let out = env.rt_with(&["hook"], "not json", &[("RT_SESSION", "1")]);
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(!env.paths.socket().exists(), "rt hook never starts the daemon");
}

#[test]
fn hook_events_drive_the_claude_state() {
    let env = TestEnv::new("hook-states");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    // Stand-in for Claude: something in the foreground, with a permission menu on screen.
    a.send("printf 'Do you want to create one.txt?\\n \\342\\235\\257 1. Yes\\n   2. No\\n'; sleep 60\n");
    a.wait_for("2. No");
    assert_eq!(state_of(&env, "1"), "", "no Claude yet");

    hook(&env, "1", r#"{"hook_event_name":"SessionStart","source":"startup"}"#);
    assert_eq!(state_of(&env, "1"), "idle");

    hook(&env, "1", r#"{"hook_event_name":"UserPromptSubmit","permission_mode":"default","prompt":"create one.txt\nplease"}"#);
    let c = claude_of(&env, "1");
    assert_eq!((c[0].as_str(), c[3].as_str(), c[4].as_str()), ("working", "create one.txt please", "default"));

    hook(&env, "1", r#"{"hook_event_name":"PreToolUse","cwd":"/w","tool_name":"Bash","tool_input":{"command":"npm test"}}"#);
    assert_eq!(claude_of(&env, "1")[2], "Bash: npm test");

    hook(
        &env,
        "1",
        r#"{"hook_event_name":"PermissionRequest","cwd":"/w","tool_name":"Write","tool_input":{"file_path":"/w/one.txt","content":"1"}}"#,
    );
    let c = claude_of(&env, "1");
    assert_eq!((c[0].as_str(), c[2].as_str()), ("needs", "Write: one.txt"));
    let ls = String::from_utf8_lossy(&env.rt(&["ls"]).stdout).into_owned();
    assert!(ls.contains("NEEDS YOU"), "{ls}");

    // A few seconds later the screen still shows the menu: still waiting for the user.
    thread::sleep(Duration::from_millis(3600));
    assert_eq!(state_of(&env, "1"), "needs");

    hook(&env, "1", r#"{"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{"file_path":"/w/one.txt"}}"#);
    assert_eq!(state_of(&env, "1"), "working");
    hook(&env, "1", r#"{"hook_event_name":"Stop","last_assistant_message":"I created one.txt."}"#);
    let c = claude_of(&env, "1");
    assert_eq!((c[0].as_str(), c[3].as_str()), ("done", "I created one.txt."));

    hook(&env, "1", r#"{"hook_event_name":"SessionEnd","reason":"prompt_input_exit"}"#);
    assert_eq!(state_of(&env, "1"), "");

    // Claude exiting without SessionEnd (killed): once the shell is back at its prompt, the
    // state goes away by itself.
    hook(&env, "1", r#"{"hook_event_name":"UserPromptSubmit","prompt":"x"}"#);
    assert_eq!(state_of(&env, "1"), "working");
    a.send("\x03");
    env.wait_until("state cleared after Claude is gone", || state_of(&env, "1").is_empty());
    a.send("exit\n");
    a.out.wait_closed();
}

#[test]
fn a_turn_interrupted_without_hooks_settles_to_idle() {
    let env = TestEnv::new("hook-settle");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    a.send("echo plain-$((1+1)); sleep 60\n"); // no menu, no "esc to interrupt" on screen
    a.wait_for("plain-2");
    hook(&env, "1", r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf build"}}"#);
    assert_eq!(state_of(&env, "1"), "needs");
    // The user pressed Esc on the Mac: Claude sends no hook, the dialog is gone from the screen.
    env.wait_until("needs -> idle from the screen", || state_of(&env, "1") == "idle");
    // Questions from Claude count as "needs you" too.
    hook(&env, "1", r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which DB?"}]}}"#);
    let c = claude_of(&env, "1");
    assert_eq!((c[0].as_str(), c[2].as_str()), ("needs", "AskUserQuestion: Which DB?"));
    a.send("\x03");
    a.send("exit\n");
    a.out.wait_closed();
}

#[test]
fn claude_install_and_uninstall_edit_only_rts_hooks() {
    let env = TestEnv::new("hook-install");
    let settings = env.home.join(".claude").join("settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let original = "{\n  \"model\": \"opus\",\n  \"permissions\": {\n    \"allow\": [\"Bash(ls:*)\"]\n  }\n}\n";
    fs::write(&settings, original).unwrap();

    let out = env.rt(&["claude", "install"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success() && text.contains("Added rt's hook to 9 events"), "{text}");
    let installed = fs::read_to_string(&settings).unwrap();
    assert!(installed.contains("\"PermissionRequest\"") && installed.contains(" hook\""), "{installed}");
    assert!(installed.contains("\"model\": \"opus\"") && installed.contains("Bash(ls:*)"), "other settings kept");
    assert_eq!(fs::read_to_string(settings.with_file_name("settings.json.rt-backup")).unwrap(), original);
    assert!(String::from_utf8_lossy(&env.rt(&["claude", "install"]).stdout).contains("already"));
    assert!(String::from_utf8_lossy(&env.rt(&["claude", "status"]).stdout).contains("9/9"));
    assert!(String::from_utf8_lossy(&env.rt(&["status"]).stdout).contains("claude hooks      : installed"));

    let out = env.rt(&["claude", "uninstall"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Removed 9"));
    let after = fs::read_to_string(&settings).unwrap();
    assert!(!after.contains("hooks") && after.contains("\"model\": \"opus\"") && after.contains("Bash(ls:*)"), "{after}");
}
