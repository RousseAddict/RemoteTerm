//! M0 check 0.3: PTY + vt100 on macOS 11.
//! Spawns a shell on a fresh PTY, mirrors its output into a vt100 screen model,
//! and checks the macOS-specific bits we rely on (controlling tty, tcgetpgrp on the master,
//! proc_name, resize via TIOCSWINSZ, alternate screen tracking, snapshot generation).
use std::fs::File;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn openpty(rows: u16, cols: u16) -> (OwnedFd, OwnedFd) {
    let (mut m, mut s) = (0, 0);
    let mut ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    let rc = unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
    unsafe {
        libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC);
        (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s))
    }
}

fn proc_name(pid: i32) -> String {
    let mut buf = [0u8; 256];
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
}

fn main() {
    let (master, slave) = openpty(24, 80);
    let script = r#"printf '\033[31mred\033[0m hello\n'; stty size; tty >/dev/null && echo has-tty; read line; echo "got:$line"; stty size; printf '\033[?1049h'; echo in-alt-screen; sleep 1"#;
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(script);
    cmd.stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()));
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 { return Err(std::io::Error::last_os_error()); }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn");
    drop(slave);
    let pid = child.id() as i32;

    let mut reader = File::from(master.try_clone().unwrap());
    let mut writer = File::from(master.try_clone().unwrap());
    let mut parser = vt100::Parser::new(NonZeroU16::new(24).unwrap(), NonZeroU16::new(80).unwrap(), 1000);

    // Reader thread: macOS select/poll are unreliable on ptys, so plain blocking reads in a thread.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break, // EOF / EIO when the slave side closes
                Ok(n) => { if tx.send(buf[..n].to_vec()).is_err() { break; } }
            }
        }
    });

    let pump = |parser: &mut vt100::Parser, wait: Duration| {
        let end = Instant::now() + wait;
        while let Ok(chunk) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            parser.process(&chunk);
        }
    };

    pump(&mut parser, Duration::from_millis(400));
    let fg = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    println!("tcgetpgrp(master) = {fg}, child pid = {pid}, proc_name(fg) = {:?}", proc_name(fg));

    // Resize to a phone-like size while the program runs, then send a line of input.
    let ws = libc::winsize { ws_row: 40, ws_col: 45, ws_xpixel: 0, ws_ypixel: 0 };
    let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
    parser.set_size(NonZeroU16::new(40).unwrap(), NonZeroU16::new(45).unwrap());
    println!("TIOCSWINSZ rc = {rc}");
    writer.write_all(b"ping\r").unwrap();

    pump(&mut parser, Duration::from_millis(700));
    let screen = parser.screen();
    println!("alternate_screen = {}", screen.alternate_screen());
    println!("snapshot (state_formatted) = {} bytes", screen.state_formatted().len());

    let status = child.wait().unwrap();
    pump(&mut parser, Duration::from_millis(200));
    // Leave alt screen in the model to show the primary grid contents we kept.
    parser.process(b"\x1b[?1049l");
    println!("child exit = {status}");
    println!("--- primary screen contents ---");
    for line in parser.screen().contents().lines().filter(|l| !l.trim().is_empty()) {
        println!("| {line}");
    }
}
