//! End-to-end tests: real daemon binary, isolated RT_DIR + HOME, /bin/sh as the shell.
use rt::client;
use rt::paths::Paths;
use rt::proto::{self, AttachReq, ClientKind};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_rt");
const TIMEOUT: Duration = Duration::from_secs(10);

struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    paths: Paths,
}

impl TestEnv {
    fn new(tag: &str) -> TestEnv {
        let mut base = std::env::temp_dir();
        if base.as_os_str().len() > 60 {
            base = PathBuf::from("/tmp"); // Unix socket paths are limited to ~104 bytes
        }
        let root = base.join(format!("rt-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        TestEnv { paths: Paths::new(root.join("rt")), home: root.join("home"), root }
    }

    fn env(&self) -> Vec<String> {
        vec![
            format!("HOME={}", self.home.display()),
            "SHELL=/bin/sh".into(),
            "TERM=xterm-256color".into(),
            "PATH=/usr/bin:/bin:/usr/sbin:/sbin".into(),
            "PS1=$ ".into(),
            format!("RT_DIR={}", self.paths.dir.display()),
        ]
    }

    fn req(&self, create: bool, target: &str, rows: u16, cols: u16) -> AttachReq {
        AttachReq {
            create,
            kind: ClientKind::Local,
            rows,
            cols,
            target: target.into(),
            name: String::new(),
            cwd: self.home.display().to_string(),
            shell: "/bin/sh".into(),
            env: self.env(),
        }
    }

    fn connect(&self) -> UnixStream {
        client::connect_or_start(&self.paths, Path::new(BIN)).expect("daemon")
    }

    fn sessions(&self) -> Vec<String> {
        client::request(&self.paths, proto::LIST, "")
            .map(|r| r.lines().filter(|l| l.starts_with("session\t")).map(String::from).collect())
            .unwrap_or_default()
    }

    fn wait_until(&self, what: &str, cond: impl Fn() -> bool) {
        let end = Instant::now() + TIMEOUT;
        while !cond() {
            assert!(Instant::now() < end, "timeout waiting for: {what}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        if let Ok(r) = client::request(&self.paths, proto::LIST, "") {
            if let Some(pid) = r.lines().next().and_then(|l| l.split('\t').nth(1)).and_then(|p| p.parse::<i32>().ok()) {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Accumulates text from a byte channel and waits for needles.
struct Output {
    rx: Receiver<Vec<u8>>,
    text: String,
    closed: bool,
}

impl Output {
    fn wait_for(&mut self, needle: &str) -> String {
        let end = Instant::now() + TIMEOUT;
        loop {
            if let Some(i) = self.text.find(needle) {
                let seen = self.text[..i + needle.len()].to_string();
                self.text.drain(..i + needle.len());
                return seen;
            }
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(d) => self.text.push_str(&String::from_utf8_lossy(&d)),
                Err(_) => panic!("timeout/closed waiting for {needle:?}; got: {:?}", self.text),
            }
        }
    }
    fn wait_closed(&mut self) {
        let end = Instant::now() + TIMEOUT;
        while !self.closed {
            match self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(d) => self.text.push_str(&String::from_utf8_lossy(&d)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => self.closed = true,
                Err(_) => panic!("timeout waiting for close; got: {:?}", self.text),
            }
        }
    }
}

/// A protocol-level client (stands in for a terminal window or a phone).
struct Conn {
    sock: UnixStream,
    out: Output,
    exit: std::sync::Arc<std::sync::Mutex<Option<i32>>>,
}

impl Conn {
    fn attach(env: &TestEnv, req: AttachReq) -> Conn {
        let mut sock = env.connect();
        proto::write_frame(&mut sock, proto::ATTACH, &req.encode()).unwrap();
        let (ty, p) = proto::read_frame(&mut sock).unwrap();
        assert_eq!(ty, proto::ATTACHED, "attach failed: {}", String::from_utf8_lossy(&p));
        let mut r = sock.try_clone().unwrap();
        let (tx, rx) = channel();
        let exit = std::sync::Arc::new(std::sync::Mutex::new(None));
        let exit2 = exit.clone();
        thread::spawn(move || {
            while let Ok((ty, data)) = proto::read_frame(&mut r) {
                match ty {
                    proto::OUTPUT => {
                        if tx.send(data).is_err() {
                            break;
                        }
                    }
                    proto::EXIT => {
                        *exit2.lock().unwrap() = Some(i32::from_be_bytes(data[..4].try_into().unwrap()));
                    }
                    _ => {}
                }
            }
        });
        Conn { sock, out: Output { rx, text: String::new(), closed: false }, exit }
    }
    fn send(&mut self, s: &str) {
        proto::write_frame(&mut self.sock, proto::INPUT, s.as_bytes()).unwrap();
    }
    fn resize(&mut self, rows: u16, cols: u16) {
        proto::write_frame(&mut self.sock, proto::RESIZE, &proto::resize_payload(rows, cols)).unwrap();
    }
    fn wait_for(&mut self, needle: &str) -> String {
        self.out.wait_for(needle)
    }
}

impl Drop for Conn {
    /// Like a window closing: the socket goes away even though the reader thread holds a clone.
    fn drop(&mut self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

/// `rt` running inside a real PTY, like in a Terminal.app window.
struct PtyProc {
    master: OwnedFd,
    child: Child,
    out: Output,
}

impl PtyProc {
    fn spawn(env: &TestEnv, args: &[&str], extra: &[(&str, &str)]) -> PtyProc {
        let (mut m, mut s) = (0, 0);
        let mut ws = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        assert_eq!(unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) }, 0);
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        unsafe { libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC) };
        let mut cmd = Command::new(BIN);
        cmd.args(args).env_clear().current_dir(&env.home);
        for kv in env.env() {
            let (k, v) = kv.split_once('=').unwrap();
            cmd.env(k, v);
        }
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        let mut reader = File::from(master.try_clone().unwrap());
        let (tx, rx) = channel();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        PtyProc { master, child, out: Output { rx, text: String::new(), closed: false } }
    }
    fn send(&mut self, s: &str) {
        File::from(self.master.try_clone().unwrap()).write_all(s.as_bytes()).unwrap();
    }
    /// Like resizing the window: the kernel sends SIGWINCH to the program in the PTY.
    fn resize(&self, rows: u16, cols: u16) {
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        assert_eq!(unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) }, 0);
    }
    fn wait_exit(&mut self) -> i32 {
        let end = Instant::now() + TIMEOUT;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            assert!(Instant::now() < end, "rt did not exit; output: {:?}", self.out.text);
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn rt_shell_runs_a_session_with_resize_and_exit() {
    let env = TestEnv::new("shell");
    env.paths.ensure().unwrap();
    fs::write(env.paths.enabled_flag(), "1").unwrap();

    let mut p = PtyProc::spawn(&env, &["shell"], &[]);
    p.send("echo \"id=[$RT_SESSION]\"\r");
    p.out.wait_for("id=[1]");

    p.resize(30, 100);
    thread::sleep(Duration::from_millis(300));
    p.send("echo \"S1:$(stty size):E\"\r");
    p.out.wait_for("S1:30 100:E");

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
    a.send("echo \"S1:$(stty size):E\"\n");
    a.wait_for("S1:24 80:E");

    // A phone-sized client attaches: it sees the current screen right away.
    let mut b = Conn::attach(&env, env.req(false, "1", 40, 45));
    b.wait_for("mark-42");

    // Smallest screen wins: 45 columns (from b) x 24 rows (from a).
    a.send("echo \"S2:$(stty size):E\"\n");
    a.wait_for("S2:24 45:E");

    // The phone rotates to landscape.
    b.resize(20, 90);
    thread::sleep(Duration::from_millis(200));
    a.send("echo \"S3:$(stty size):E\"\n");
    a.wait_for("S3:20 80:E");

    // The phone goes away: the window gets its full size back.
    drop(b);
    thread::sleep(Duration::from_millis(300));
    a.send("echo \"S4:$(stty size):E\"\n");
    a.wait_for("S4:24 80:E");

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
