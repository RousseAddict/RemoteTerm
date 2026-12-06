//! Shared helpers for the end-to-end tests: real `rt` binary, isolated RT_DIR + HOME,
//! dash as the shell (see `test_shell`).
#![allow(dead_code)]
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

pub const BIN: &str = env!("CARGO_BIN_EXE_rt");
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The shell sessions run in tests. Not macOS's /bin/sh: that is bash 3.2, whose SIGWINCH handler
/// allocates memory and crashes (SIGILL, "recursively lock an os_unfair_lock") when a resize
/// lands while it is busy, which resize tests hit now and then. dash ignores SIGWINCH.
pub fn test_shell() -> &'static str {
    if std::path::Path::new("/bin/dash").exists() { "/bin/dash" } else { "/bin/sh" }
}

static MARK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1000);

/// Wait until the shell itself (`stty size`) reports `want` ("ROWS COLS"). Polls, because a
/// resize can be briefly undone by the shell (see `enforce_size` in the daemon).
pub fn wait_shell_size(send: &mut dyn FnMut(&str), out: &mut Output, want: &str) {
    let end = Instant::now() + TIMEOUT;
    loop {
        let n = MARK.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        send(&format!("echo \"Q$(({n}+0)):$(stty size):Z\"\r"));
        out.wait_for(&format!("Q{n}:"));
        let got = out.wait_for(":Z").trim_end_matches(":Z").to_string();
        if got == want {
            return;
        }
        assert!(Instant::now() < end, "the shell sees {got:?}, expected {want:?}");
        thread::sleep(Duration::from_millis(100));
    }
}

pub struct TestEnv {
    pub root: PathBuf,
    pub home: PathBuf,
    pub paths: Paths,
}

impl TestEnv {
    pub fn new(tag: &str) -> TestEnv {
        let mut base = std::env::temp_dir();
        if base.as_os_str().len() > 60 {
            base = PathBuf::from("/tmp"); // Unix socket paths are limited to ~104 bytes
        }
        let root = base.join(format!("rt-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        TestEnv { paths: Paths::new(root.join("rt")), home: root.join("home"), root }
    }

    pub fn env(&self) -> Vec<String> {
        vec![
            format!("HOME={}", self.home.display()),
            format!("SHELL={}", test_shell()),
            "TERM=xterm-256color".into(),
            "PATH=/usr/bin:/bin:/usr/sbin:/sbin".into(),
            "PS1=$ ".into(),
            format!("RT_DIR={}", self.paths.dir.display()),
        ]
    }

    pub fn req(&self, create: bool, target: &str, rows: u16, cols: u16) -> AttachReq {
        AttachReq {
            create,
            kind: ClientKind::Local,
            rows,
            cols,
            target: target.into(),
            name: String::new(),
            cwd: self.home.display().to_string(),
            shell: test_shell().into(),
            env: self.env(),
        }
    }

    pub fn connect(&self) -> UnixStream {
        client::connect_or_start(&self.paths, Path::new(BIN)).expect("daemon")
    }

    pub fn sessions(&self) -> Vec<String> {
        client::request(&self.paths, proto::LIST, "")
            .map(|r| r.lines().filter(|l| l.starts_with("session\t")).map(String::from).collect())
            .unwrap_or_default()
    }

    /// Run the `rt` CLI with some stdin and extra environment variables.
    pub fn rt_with(&self, args: &[&str], stdin: &str, extra: &[(&str, &str)]) -> std::process::Output {
        let mut cmd = Command::new(BIN);
        cmd.args(args).env_clear().current_dir(&self.home).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for kv in self.env() {
            let (k, v) = kv.split_once('=').unwrap();
            cmd.env(k, v);
        }
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("run rt");
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().expect("rt output")
    }

    /// Run the `rt` CLI in this environment.
    pub fn rt(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new(BIN);
        cmd.args(args).env_clear().current_dir(&self.home);
        for kv in self.env() {
            let (k, v) = kv.split_once('=').unwrap();
            cmd.env(k, v);
        }
        cmd.output().expect("run rt")
    }

    pub fn wait_until(&self, what: &str, cond: impl Fn() -> bool) {
        let end = Instant::now() + TIMEOUT;
        while !cond() {
            assert!(Instant::now() < end, "timeout waiting for: {what}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        if let Ok(r) = client::request(&self.paths, proto::LIST, "")
            && let Some(pid) = r.lines().next().and_then(|l| l.split('\t').nth(1)).and_then(|p| p.parse::<i32>().ok())
        {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        if std::thread::panicking() {
            // Keep the files (daemon.log…) of a failed test for diagnosis.
            eprintln!("KEPT {}", self.root.display());
            return;
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Accumulates text from a byte channel and waits for needles.
pub struct Output {
    pub rx: Receiver<Vec<u8>>,
    pub text: String,
    pub closed: bool,
}

impl Output {
    pub fn wait_for(&mut self, needle: &str) -> String {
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
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("timeout waiting for {needle:?}; got: {:?}", self.text),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("output closed while waiting for {needle:?}; got: {:?}", self.text)
                }
            }
        }
    }
    pub fn wait_closed(&mut self) {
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
pub struct Conn {
    pub sock: UnixStream,
    pub out: Output,
    pub exit: std::sync::Arc<std::sync::Mutex<Option<i32>>>,
}

impl Conn {
    pub fn attach(env: &TestEnv, req: AttachReq) -> Conn {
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
    pub fn send(&mut self, s: &str) {
        proto::write_frame(&mut self.sock, proto::INPUT, s.as_bytes()).unwrap();
    }
    pub fn resize(&mut self, rows: u16, cols: u16) {
        proto::write_frame(&mut self.sock, proto::RESIZE, &proto::resize_payload(rows, cols)).unwrap();
    }
    pub fn wait_for(&mut self, needle: &str) -> String {
        self.out.wait_for(needle)
    }
    pub fn wait_shell_size(&mut self, want: &str) {
        let sock = &mut self.sock;
        wait_shell_size(&mut |t| proto::write_frame(sock, proto::INPUT, t.as_bytes()).unwrap(), &mut self.out, want);
    }
}

impl Drop for Conn {
    /// Like a window closing: the socket goes away even though the reader thread holds a clone.
    fn drop(&mut self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

/// `rt` running inside a real PTY, like in a Terminal.app window.
pub struct PtyProc {
    pub master: OwnedFd,
    pub child: Child,
    pub out: Output,
}

impl PtyProc {
    pub fn spawn(env: &TestEnv, args: &[&str], extra: &[(&str, &str)]) -> PtyProc {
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
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    // A signal interrupting the read is not the end of the output.
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        // EIO once the program in the PTY is gone; anything else is worth seeing.
                        let _ = tx.send(format!("[pty reader stopped: {e}]").into_bytes());
                        break;
                    }
                }
            }
        });
        PtyProc { master, child, out: Output { rx, text: String::new(), closed: false } }
    }
    pub fn send(&mut self, s: &str) {
        File::from(self.master.try_clone().unwrap()).write_all(s.as_bytes()).unwrap();
    }
    pub fn wait_shell_size(&mut self, want: &str) {
        let master = &self.master;
        wait_shell_size(&mut |t| File::from(master.try_clone().unwrap()).write_all(t.as_bytes()).unwrap(), &mut self.out, want);
    }
    /// Like resizing the window: the kernel sends SIGWINCH to the program in the PTY.
    pub fn resize(&self, rows: u16, cols: u16) {
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        assert_eq!(unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) }, 0);
    }
    pub fn wait_exit(&mut self) -> i32 {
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
