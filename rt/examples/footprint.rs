//! Measures the daemon's memory: N sessions, each with output in scrollback and one client attached.
//! Usage: cargo run --release --example footprint -- <path to rt binary> [sessions]
use rt::client;
use rt::paths::Paths;
use rt::proto::{self, AttachReq, ClientKind};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

fn rss_kb(pid: &str) -> String {
    let out = Command::new("ps").args(["-o", "rss=", "-p", pid]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bin = Path::new(&args[1]);
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
    let dir = std::env::temp_dir().join(format!("rt-fp-{}", std::process::id()));
    let paths = Paths::new(dir.join("rt"));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let env = vec![format!("HOME={}", home.display()), "PATH=/usr/bin:/bin".into(), "TERM=xterm-256color".into()];

    let pid = |paths: &Paths| client::request(paths, proto::LIST, "").unwrap().lines().next().unwrap().split('\t').nth(1).unwrap().to_string();
    let mut conns: Vec<UnixStream> = Vec::new();
    for i in 0..n {
        let mut s = client::connect_or_start(&paths, bin).unwrap();
        let req = AttachReq { create: true, kind: ClientKind::Local, rows: 50, cols: 160, target: String::new(), name: String::new(),
            cwd: home.display().to_string(), shell: "/bin/sh".into(), env: env.clone() };
        proto::write_frame(&mut s, proto::ATTACH, &req.encode()).unwrap();
        assert_eq!(proto::read_frame(&mut s).unwrap().0, proto::ATTACHED);
        if i == 0 {
            println!("daemon idle with 1 session : {} KB", rss_kb(&pid(&paths)));
        }
        let mut r = s.try_clone().unwrap();
        thread::spawn(move || while proto::read_frame(&mut r).is_ok() {});
        proto::write_frame(&mut s, proto::INPUT, b"seq 1 5000 | sed 's/$/ some longer line of output to fill the scrollback/'\n").unwrap();
        conns.push(s);
    }
    thread::sleep(Duration::from_secs(4));
    let p = pid(&paths);
    println!("daemon with {n} sessions (5000 lines each, 160x50): {} KB", rss_kb(&p));
    unsafe { libc::kill(p.parse().unwrap(), libc::SIGTERM) };
    let _ = std::fs::remove_dir_all(&dir);
}
