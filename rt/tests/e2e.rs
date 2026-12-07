//! End-to-end tests of the local core: real daemon binary, isolated RT_DIR + HOME, dash as the shell.
mod common;

use common::*;
use rt::client;
use rt::proto;
use std::fs;
use std::process::Command;
use std::thread;
use std::time::Duration;

#[test]
fn rt_shell_runs_a_session_with_resize_and_exit() {
    let env = TestEnv::new("shell");
    env.paths.ensure().unwrap();
    fs::write(env.paths.enabled_flag(), "1").unwrap();

    let mut p = PtyProc::spawn(&env, &["shell"], &[]);
    p.send("echo \"id=[$RT_SESSION]\"\r");
    p.out.wait_for("id=[1]");

    p.resize(30, 100);
    p.wait_shell_size("30 100");

    p.send("exit 3\r");
    assert_eq!(p.wait_exit(), 3, "rt shell should exit with the shell's code");
    env.wait_until("session list empty", || env.sessions().is_empty());
    env.wait_until("daemon exits when no sessions are left", || !env.paths.socket().exists());
}

#[test]
fn closing_the_window_detaches_busy_sessions_and_ends_idle_ones() {
    let env = TestEnv::new("hup");
    env.paths.ensure().unwrap();
    fs::write(env.paths.enabled_flag(), "1").unwrap();

    // Window 1 runs a long command, window 2 sits at its prompt.
    let mut busy = PtyProc::spawn(&env, &["shell"], &[]);
    busy.send("echo long-$((1+1)); sleep 30\r");
    busy.out.wait_for("long-2");
    let mut idle = PtyProc::spawn(&env, &["shell"], &[]);
    idle.send("echo idle-$((1+1))\r");
    idle.out.wait_for("idle-2");
    env.wait_until("two sessions, sleep running", || {
        let s = env.sessions();
        s.len() == 2 && s.iter().any(|l| l.contains("\tsleep\t"))
    });

    // Close both windows: the terminal sends SIGHUP to the program in it.
    // (The test's reader thread keeps a copy of the PTY open, so we signal like the kernel does.)
    for p in [&mut busy, &mut idle] {
        unsafe { libc::kill(p.child.id() as i32, libc::SIGHUP) };
        p.wait_exit();
    }

    env.wait_until("idle session ended, busy one kept", || {
        let s = env.sessions();
        s.len() == 1 && s[0].contains("\tsleep\t") && s[0].split('\t').nth(3) == Some("0")
    });

    // A new window can pick the detached session back up.
    let mut again = PtyProc::spawn(&env, &["attach"], &[]);
    again.out.wait_for("long-2");
    again.send("\x03"); // Ctrl-C stops sleep
    again.send("exit 0\r"); // (a bare `exit` would return 130, the status of the interrupted sleep)
    assert_eq!(again.wait_exit(), 0);
    env.wait_until("all sessions gone", || env.sessions().is_empty());
}

#[test]
fn disabled_rt_shell_gives_a_plain_shell() {
    let env = TestEnv::new("off");
    let mut p = PtyProc::spawn(&env, &["shell"], &[]);
    p.send("echo \"id=[$RT_SESSION]\"\r");
    p.out.wait_for("id=[]");
    p.send("exit\r");
    assert_eq!(p.wait_exit(), 0);
    assert!(!env.paths.socket().exists(), "no daemon must be started when disabled");
}

#[test]
fn rt_shell_inside_a_session_does_not_nest() {
    let env = TestEnv::new("nest");
    env.paths.ensure().unwrap();
    fs::write(env.paths.enabled_flag(), "1").unwrap();
    let mut p = PtyProc::spawn(&env, &["shell"], &[("RT_SESSION", "7")]);
    p.send("echo \"id=[$RT_SESSION]\"\r");
    p.out.wait_for("id=[7]"); // plain shell, inherited value untouched
    p.send("exit\r");
    p.wait_exit();
    assert!(!env.paths.socket().exists());
}

#[test]
fn second_client_gets_snapshot_and_smallest_screen_wins() {
    let env = TestEnv::new("snap");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    a.send("echo mark-$((40+2))\n");
    a.wait_for("mark-42");
    a.wait_shell_size("24 80");

    // A phone-sized client attaches: it sees the current screen right away.
    let mut b = Conn::attach(&env, env.req(false, "1", 40, 45));
    b.wait_for("mark-42");

    // Smallest screen wins: 45 columns (from b) x 24 rows (from a).
    a.wait_shell_size("24 45");

    // The phone rotates to landscape.
    b.resize(20, 90);
    a.wait_shell_size("20 80");

    // The phone goes away: the window gets its full size back.
    drop(b);
    a.wait_shell_size("24 80");

    a.send("exit\n");
    a.out.wait_closed();
    assert_eq!(*a.exit.lock().unwrap(), Some(0));
}

#[test]
fn closing_an_idle_window_ends_the_session() {
    let env = TestEnv::new("idle");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    a.send("echo ready-$((1+1))\n");
    a.wait_for("ready-2");
    thread::sleep(Duration::from_millis(200));
    drop(a);
    env.wait_until("idle session ended", || env.sessions().is_empty());
}

#[test]
fn closing_a_busy_window_keeps_the_session_detached() {
    let env = TestEnv::new("busy");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    a.send("echo busy-$((1+1)); sleep 30\n");
    a.wait_for("busy-2");
    env.wait_until("sleep in the foreground", || env.sessions().first().is_some_and(|s| s.contains("\tsleep\t")));
    drop(a);
    thread::sleep(Duration::from_millis(800));
    let s = env.sessions();
    assert_eq!(s.len(), 1, "session must survive: {s:?}");
    assert!(s[0].split('\t').nth(3) == Some("0"), "no window attached: {s:?}");

    // Re-attach to the most recent detached session: the screen comes back.
    let mut b = Conn::attach(&env, env.req(false, "", 24, 80));
    b.wait_for("busy-2");
    drop(b);

    assert!(client::request(&env.paths, proto::KILL, "1").is_ok());
    env.wait_until("killed session gone", || env.sessions().is_empty());
}

#[test]
fn screen_and_send_commands_drive_a_session() {
    let env = TestEnv::new("drive");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    a.send("echo up-$((1+1))\n");
    a.wait_for("up-2");

    // Another process types into the session and reads its screen.
    let out = Command::new(BIN)
        .args(["send", "1", r"echo typed-$((3*3))\r"])
        .env("RT_DIR", &env.paths.dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    a.wait_for("typed-9");
    let screen = Command::new(BIN).args(["screen", "1"]).env("RT_DIR", &env.paths.dir).output().unwrap();
    let text = String::from_utf8_lossy(&screen.stdout);
    assert!(text.contains("up-2") && text.contains("typed-9"), "screen was: {text}");

    a.send("exit\n");
    a.out.wait_closed();
}

#[test]
fn a_lagging_client_is_resynced_with_a_snapshot() {
    let env = TestEnv::new("lag");
    let mut a = Conn::attach(&env, env.req(true, "", 24, 80));
    a.send("echo go-$((1+1))\n");
    a.wait_for("go-2");

    // A client that doesn't read for a while (phone in the background).
    let mut slow = env.connect();
    proto::write_frame(&mut slow, proto::ATTACH, &env.req(false, "1", 24, 80).encode()).unwrap();
    assert_eq!(proto::read_frame(&mut slow).unwrap().0, proto::ATTACHED);

    a.send("seq 1 200000; echo done-$((20+1))\n");
    a.wait_for("done-21");
    thread::sleep(Duration::from_millis(300));

    // Now it reads: it must end up with the final screen, not stall or blow up memory.
    slow.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut seen = String::new();
    let mut frames = 0;
    while !seen.contains("done-21") {
        let (ty, data) = proto::read_frame(&mut slow).expect("slow client starved");
        frames += 1;
        if ty == proto::OUTPUT {
            seen.push_str(&String::from_utf8_lossy(&data));
            let keep = seen.len().saturating_sub(4096);
            seen.drain(..keep);
        }
    }
    assert!(frames < 2000, "backlog should have been replaced by a snapshot ({frames} frames)");
    a.send("exit\n");
    a.out.wait_closed();
}

#[test]
fn printing_commands_end_quietly_when_the_reader_goes_away() {
    // `true` exits at once, so rt's output hits a closed pipe (like `rt ls | head`).
    let out = Command::new("/bin/sh").arg("-c").arg(format!("{{ sleep 0.3; '{BIN}' help; }} | true")).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "no panic on a broken pipe: {err}");
}

#[test]
fn a_session_never_inherits_claude_codes_session_markers() {
    let env = TestEnv::new("claude-markers");
    let mut req = env.req(true, "", 24, 80);
    req.env.extend(["CLAUDECODE=1", "CLAUDE_CODE_SESSION_ID=abc", "CLAUDE_CODE_CHILD_SESSION=1", "KEEP_ME=yes"].map(String::from));
    let mut a = Conn::attach(&env, req);
    a.send("echo \"[${CLAUDECODE:-none} ${CLAUDE_CODE_SESSION_ID:-none} ${CLAUDE_CODE_CHILD_SESSION:-none} $KEEP_ME]\"\n");
    a.wait_for("[none none none yes]");
    a.send("exit\n");
    a.out.wait_closed();
}
