//! PTY helpers (macOS / Linux): spawn a login shell on a fresh PTY, resize, inspect.
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Variables the new shell must set itself.
/// Never passed on to a new session: rt's own, the shell's, and the markers of a Claude Code
/// session (a terminal session is never Claude's child; inherited, they turn off its
/// transcript and point it at the wrong session).
const DROPPED_ENV: &[&str] = &[
    "RT_SESSION",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
];

fn openpty(rows: u16, cols: u16) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut m, mut s) = (0, 0);
    let mut ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    let rc = unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        // Don't leak PTY fds into other sessions' shells.
        libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC);
        Ok((OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)))
    }
}

/// argv[0] with a leading '-' makes the shell a login shell (what Terminal.app does), so
/// /etc/zprofile, ~/.zprofile etc. run and PATH is complete.
fn login_argv0(shell: &str) -> String {
    let base = Path::new(shell).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "sh".into());
    format!("-{base}")
}

pub fn default_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into())
}

/// Spawn `shell` as a login shell on a new PTY. Returns the master side and the child.
pub fn spawn(shell: &str, cwd: &str, env: &[String], rows: u16, cols: u16, session_id: u32) -> io::Result<(OwnedFd, Child)> {
    let (master, slave) = openpty(rows.max(1), cols.max(1))?;
    let shell = if shell.is_empty() { default_shell() } else { shell.to_string() };

    let mut cmd = Command::new(&shell);
    cmd.arg0(login_argv0(&shell)).env_clear();
    let mut has_term = false;
    for kv in env {
        if let Some((k, v)) = kv.split_once('=') {
            if k.is_empty() || DROPPED_ENV.contains(&k) {
                continue;
            }
            has_term |= k == "TERM";
            cmd.env(k, v);
        }
    }
    if !has_term {
        cmd.env("TERM", "xterm-256color");
    }
    cmd.env("RT_SESSION", session_id.to_string());

    let home = env.iter().find_map(|kv| kv.strip_prefix("HOME=")).unwrap_or("/");
    let dir = if !cwd.is_empty() && Path::new(cwd).is_dir() { cwd } else { home };
    cmd.current_dir(dir);

    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    unsafe {
        cmd.pre_exec(|| {
            // New session with the PTY as controlling terminal (async-signal-safe calls only).
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            // The daemon ignores SIGHUP, and an ignored signal stays ignored across exec: give the
            // session the default, so closing its window can end it (bash and zsh reset it
            // themselves, dash and most programs don't).
            libc::signal(libc::SIGHUP, libc::SIG_DFL);
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    Ok((master, child))
}

pub fn set_size(fd: RawFd, rows: u16, cols: u16) -> io::Result<()> {
    let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &ws) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Process group currently in the foreground of the PTY (the shell itself when idle at its prompt).
pub fn foreground_pgrp(master: RawFd) -> Option<i32> {
    let pg = unsafe { libc::tcgetpgrp(master) };
    (pg > 0).then_some(pg)
}

/// Short name of a process (e.g. "zsh", "claude", "vim").
pub fn proc_name(pid: i32) -> String {
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 256];
        let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
    }
}

/// Current folder of a process (it follows the shell's `cd`). None if it can't be read.
pub fn proc_cwd(pid: i32) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&raw mut info).cast(), size) };
        if n != size {
            return None;
        }
        // `vip_path` is a C string of MAXPATHLEN bytes (declared as 32 × 32 by the libc crate).
        let raw = &info.pvi_cdir.vip_path;
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), std::mem::size_of_val(raw)) };
        let end = bytes.iter().position(|&b| b == 0)?;
        (end > 0).then(|| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..end])))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
}

/// Replace the current process with a plain login shell. Used whenever rt is disabled or fails,
/// so a terminal window always ends up with a working shell.
pub fn exec_login_shell() -> ! {
    let shell = default_shell();
    let err = Command::new(&shell).arg0(login_argv0(&shell)).exec();
    eprintln!("rt: cannot start {shell}: {err}");
    let err = Command::new("/bin/sh").arg0("-sh").exec();
    eprintln!("rt: cannot start /bin/sh: {err}");
    std::process::exit(127);
}
