//! Client side: connect to (or start) the daemon, attach a terminal, simple requests.
use crate::paths::Paths;
use crate::proto::{self, AttachReq, ClientKind, Dec};
use crate::{lock, pty, term};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

pub fn connect(paths: &Paths) -> io::Result<UnixStream> {
    let sock = UnixStream::connect(paths.socket())?;
    // Writing to a daemon that went away must be an error, not a SIGPIPE (some commands restore
    // the default SIGPIPE so that `rt ls | head` ends quietly).
    #[cfg(target_os = "macos")]
    unsafe {
        use std::os::fd::AsRawFd;
        let on: libc::c_int = 1;
        libc::setsockopt(sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE, (&on as *const libc::c_int).cast(), std::mem::size_of::<libc::c_int>() as libc::socklen_t);
    }
    Ok(sock)
}

/// Connect to the daemon, starting it (as `<exe> daemon`) if it isn't running.
pub fn connect_or_start(paths: &Paths, exe: &Path) -> io::Result<UnixStream> {
    if let Ok(s) = connect(paths) {
        return Ok(s);
    }
    paths.ensure()?;
    let log = OpenOptions::new().create(true).append(true).open(paths.log())?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .env("RT_DIR", &paths.dir)
        .env_remove("RT_SESSION")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // `rt daemon` forks and its parent exits right away, so this wait is short.
    cmd.spawn()?.wait()?;
    for _ in 0..250 {
        if let Ok(s) = connect(paths) {
            return Ok(s);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(other(format!("the rt daemon did not start (see {})", paths.log().display())))
}

/// One-shot request (`LIST`, `KILL`, `SCREEN`). Never starts the daemon.
pub fn request(paths: &Paths, ty: u8, arg: &str) -> io::Result<String> {
    request_raw(paths, ty, &proto::simple_request(arg))
}

pub fn request_raw(paths: &Paths, ty: u8, payload: &[u8]) -> io::Result<String> {
    let mut sock = connect(paths)?;
    proto::write_frame(&mut sock, ty, payload)?;
    let (rty, payload) = proto::read_frame(&mut sock)?;
    let text = String::from_utf8_lossy(&payload).into_owned();
    match rty {
        proto::REPLY => Ok(text),
        _ => Err(other(text)),
    }
}

/// Environment handed to new shells.
pub fn current_env() -> Vec<String> {
    std::env::vars_os()
        .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
        .collect()
}

pub fn attach_request(create: bool, target: &str, name: &str) -> AttachReq {
    let (rows, cols) = term::window_size(0).or_else(|| term::window_size(1)).unwrap_or((24, 80));
    AttachReq {
        create,
        kind: ClientKind::Local,
        rows,
        cols,
        target: target.to_string(),
        name: name.to_string(),
        cwd: std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        shell: pty::default_shell(),
        env: current_env(),
    }
}

static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: libc::c_int) {
    let fd = SIGNAL_PIPE.load(Ordering::Relaxed);
    if fd >= 0 {
        let b: u8 = if sig == libc::SIGWINCH { b'w' } else { b'q' };
        unsafe { libc::write(fd, (&b as *const u8).cast(), 1) };
    }
}

/// Bytes that put a terminal back into a sane state after detaching (no cursor movement).
const RESET: &[u8] = b"\x1b[0m\x1b[?25h\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l";

pub enum AttachEnd {
    /// The session's shell exited with this code.
    Exited(i32),
    /// The connection to the daemon was lost.
    Lost,
}

/// Attach this terminal to a session (new or existing) until the session ends or the window closes.
pub fn attach(mut sock: UnixStream, req: &AttachReq) -> io::Result<AttachEnd> {
    proto::write_frame(&mut sock, proto::ATTACH, &req.encode())?;
    let (ty, payload) = proto::read_frame(&mut sock)?;
    match ty {
        proto::ATTACHED => {}
        proto::ERROR => return Err(other(String::from_utf8_lossy(&payload))),
        _ => return Err(other("unexpected reply from daemon")),
    }
    let _ = Dec::new(&payload).u32()?;

    let raw = term::RawMode::enable(0)?;
    let writer = Arc::new(Mutex::new(sock.try_clone()?));

    // Signals (window resize, termination) are turned into bytes on a pipe.
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    SIGNAL_PIPE.store(fds[1], Ordering::Relaxed);
    unsafe {
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGWINCH, handler);
        libc::signal(libc::SIGTERM, handler);
    }
    {
        let w = writer.clone();
        let mut pipe = unsafe { File::from_raw_fd(fds[0]) };
        thread::spawn(move || {
            let mut b = [0u8; 1];
            while let Ok(1) = pipe.read(&mut b) {
                if b[0] == b'w' {
                    if let Some((rows, cols)) = term::window_size(0) {
                        let _ = proto::write_frame(&mut *lock(&w), proto::RESIZE, &proto::resize_payload(rows, cols));
                    }
                } else {
                    // SIGTERM: closing the socket ends the main loop, which restores the terminal.
                    let _ = lock(&w).shutdown(std::net::Shutdown::Both);
                }
            }
        });
    }
    {
        let w = writer.clone();
        thread::spawn(move || {
            let mut stdin = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if proto::write_frame(&mut *lock(&w), proto::INPUT, &buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
    }

    let mut stdout = ManuallyDrop::new(unsafe { File::from_raw_fd(1) });
    let end = loop {
        match proto::read_frame(&mut sock) {
            Ok((proto::OUTPUT, data)) => {
                if stdout.write_all(&data).is_err() {
                    break AttachEnd::Lost; // terminal gone (window closed)
                }
            }
            Ok((proto::EXIT, p)) => break AttachEnd::Exited(Dec::new(&p).i32().unwrap_or(0)),
            Ok(_) => {}
            Err(_) => break AttachEnd::Lost,
        }
    };
    drop(raw);
    let _ = stdout.write_all(RESET);
    Ok(end)
}
